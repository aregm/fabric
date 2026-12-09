//! The core: the open store, the clock, the activity of this run, and the one writer (5.1).
//!
//! Every write goes through [`Core::write`]: one store transaction whose closure gets the
//! step's context ([`Cx`]); what the commit changes in memory (sessions, proof jobs in flight)
//! is applied only after it returned. Notices, jobs, agent replies and stderr lines of the
//! service's own steps collect in an outbox the broker drains after each call.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use fabric_desktop_contracts::RequestState;
use fabric_desktop_contracts::owner::{
    AgentChannelHealth, AgentChannelProblem, Change, Health, OwnerNotice, ProofPurpose,
    ProverProblem, StoreHealth,
};
use fabric_desktop_contracts::scalar::{Digest, Id};
use fabric_storage::{
    Actor, AuditEntry, Committed, Fence, Mutation, OpMeta, ProverKind, PurgeCause, ReadTx, Store,
    StoreFault, SystemAction, TxError, WriteTx,
};

use crate::broker::{Attachments, Job, Opener, Settings};
use crate::ports::{AgentReply, ConnectionId, OrderProof, ProverStatus};
use crate::service::clock::Clock;
use crate::service::handshake::Challenge;
use crate::service::held::Held;
use crate::service::limits::{BusyWindows, HandshakeWindows};
use crate::service::link::Link;
use crate::service::lists::Lists;
use crate::service::purge::purge_held;
use crate::service::requests::calendars_of;
use crate::service::{Activity, AfterCommit, Cx, Handed};

/// The most steps one pump takes; each step commits, so this only bounds a fault of the pump.
const PUMP_STEPS: usize = 10_000;

/// Why `Core::open` failed.
pub(crate) enum CoreOpenError {
    Open(fabric_storage::OpenError),
    Halt(StoreFault),
}

/// What the recovery transaction and the first pump produced.
pub(crate) struct Opened {
    pub(crate) notices: Vec<OwnerNotice>,
    pub(crate) jobs: Vec<Job>,
    /// `meta.notice_sequence` before the recovery: the base of this run's notice ring (5.4).
    pub(crate) notice_sequence: u64,
}

/// A proof job handed out and not answered yet (memory only, 5.1).
#[derive(Clone, Debug)]
pub(crate) struct InFlight {
    pub(crate) request_id: Id,
    pub(crate) purpose: ProofPurpose,
    pub(crate) fence: Fence,
    pub(crate) deadline_ms: i64,
    /// The digest of the action the job proves: a report must name it (5.7, PLAN 8).
    pub(crate) action_digest: Digest,
    /// The ids of the job's `facts.grants`: the only ids a result may name (5.7, D17).
    pub(crate) grant_ids: Vec<Id>,
}

/// A system proof job handed out and not answered (memory only, B.11.3). After a restart none
/// is in flight.
#[derive(Clone, Debug)]
pub(crate) struct SystemInFlight {
    /// The request the proof serves, if any.
    pub(crate) serves: Option<Id>,
    /// The state of `serves` when the job started: a result that finds it in another state is
    /// ignored.
    pub(crate) expects: Option<RequestState>,
    /// The action proved.
    pub(crate) action: SystemAction,
    /// Its digest: a result must name it.
    pub(crate) action_digest: Digest,
    /// The versions the job's facts depended on.
    pub(crate) fence: Fence,
    /// The job's deadline on the core clock: the start plus `PROOF_WATCHDOG_MS`.
    pub(crate) deadline_ms: i64,
}

/// The tries of one observe need of a request (memory only, D.6.3, R5-26).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ObserveTries {
    /// The observes of this need that failed or found no answer.
    pub(crate) failed: u32,
    /// When the first observe of this need was sent, on the core clock.
    pub(crate) first_ms: i64,
}

/// The failed reconcile reads of a request (memory only, D.7.4, R5-64).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FailedReads {
    /// The reads that failed.
    pub(crate) failed: u32,
    /// When the first of them failed, on the core clock.
    pub(crate) first_ms: i64,
}

/// The kind of a provider order in flight: an answer is matched by its order id and its kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OrderKind {
    /// A dispatch of a change (`Job::Dispatch`).
    Dispatch,
    /// An observation of the event a request names (`Job::Observe`).
    Observe,
    /// A read back of a change whose outcome is unknown (`Job::Reconcile`).
    Reconcile,
    /// A read of the calendars an agent's read names (`Job::Read`).
    Read,
}

/// A provider order handed out and not answered (memory only, B.13, D.5). After a restart
/// none is in flight.
#[derive(Clone, Debug)]
pub(crate) struct OrderInFlight {
    /// The order's kind.
    pub(crate) kind: OrderKind,
    /// The request the order serves.
    pub(crate) request_id: Id,
    /// The state the request was in when the order was sent: an answer that finds it in
    /// another state is ignored.
    pub(crate) expects: RequestState,
    /// The account the order acts on.
    pub(crate) account_id: Id,
    /// The sending commit's time plus `PROVIDER_CALL_MS`, on the core clock: the watchdog ends
    /// the order at this plus `ORDER_WATCHDOG_MARGIN_MS`.
    pub(crate) deadline_ms: u64,
    /// The system proof that permits an observe or a reconcile; `None` for a dispatch and a
    /// read.
    pub(crate) proof_id: Option<Id>,
    /// The read order's flag, shared with the provider worker: `Some` for a read only. The
    /// core stores `false` into it once a commit raised an epoch (B.13); the provider reads it
    /// before each page. It is a hint that saves pages; the guard is the storing check.
    pub(crate) still_allowed: Option<Arc<AtomicBool>>,
    /// The broker's ids of the calendars a read order reads, from the order's targets; empty
    /// for every other kind. A read's answer may name only these calendars (B.3.4).
    pub(crate) read_targets: Vec<Id>,
}

/// An agent connection of this run and the session it opened.
#[derive(Clone, Debug)]
pub(crate) struct Connection {
    pub(crate) agent_id: Id,
    pub(crate) session_id: Id,
}

/// What the service's own steps produced for the broker's output.
#[derive(Default)]
pub(crate) struct Outbox {
    pub(crate) notices: Vec<OwnerNotice>,
    pub(crate) jobs: Vec<Job>,
    pub(crate) agent: Vec<AgentReply>,
    pub(crate) close: Vec<ConnectionId>,
    /// The connections whose handshake ended `approved` in these steps.
    pub(crate) bound: Vec<ConnectionId>,
    pub(crate) stderr: Vec<String>,
}

/// Whether a run with `attachments` serves the practice calendar: the practice provider is
/// attached (ruling R6-16).
#[cfg(debug_assertions)]
fn practice_of(attachments: &Attachments) -> bool {
    attachments.provider == Some(crate::broker::ProviderKind::Practice)
}

/// A release build has no practice provider, so its runs never serve the practice calendar
/// (ruling R6-16).
#[cfg(not(debug_assertions))]
fn practice_of(_attachments: &Attachments) -> bool {
    false
}

/// The core over an open store.
pub(crate) struct Core {
    pub(in crate::service) store: Store,
    pub(in crate::service) settings: Settings,
    pub(in crate::service) attachments: Attachments,
    pub(in crate::service) run_id: i64,
    pub(in crate::service) clock: Clock,
    pub(in crate::service) activity: Activity,
    /// The step's `now` (D34), set by [`Core::now_ms`].
    pub(in crate::service) now: i64,
    pub(in crate::service) prover_health: ProverStatus,
    /// The state of the agent channel's listener as the shell last fed it: `None` until the
    /// first value of this core, `Ok` while it listens, or the problem that keeps it from
    /// listening.
    pub(in crate::service) agent_channel: Option<Result<(), AgentChannelProblem>>,
    pub(in crate::service) in_flight: HashMap<u64, InFlight>,
    /// The system proof jobs handed out and not answered, by job id (B.11.3).
    pub(in crate::service) system_in_flight: HashMap<u64, SystemInFlight>,
    /// The system proofs started again after a changed fence in this run, per served request
    /// and action kind, the kind by its stored text (B.11.3, R5-12). A reconcile's count covers
    /// one read: it starts at zero with each read (R5-64).
    pub(in crate::service) system_reproofs: HashMap<(Id, &'static str), u32>,
    /// The tries of each request's observe need (D.6.3, R5-26).
    pub(in crate::service) observe_tries: HashMap<Id, ObserveTries>,
    /// The failed reconcile reads of each request (D.7.4, R5-64).
    pub(in crate::service) failed_reads: HashMap<Id, FailedReads>,
    pub(in crate::service) next_job_id: u64,
    /// The id of the last provider order of this run; ids start at 1 (D.5).
    pub(in crate::service) next_order_id: u64,
    /// The provider orders handed out and not answered, by order id (B.13, D.5).
    pub(in crate::service) orders: BTreeMap<u64, OrderInFlight>,
    /// The calendar lists wanted and in flight (R8-14).
    pub(in crate::service) lists: Lists,
    /// The account link of this run: the sign-in under way, the unlinks in flight, the held
    /// `Connect`s, the sign-in watchdogs and the `Forget`s owed (R8-52).
    pub(in crate::service) link: Link,
    /// The bound connections: each carries a session of its agent.
    pub(in crate::service) connections: HashMap<ConnectionId, Connection>,
    /// The connections that sent `agent_hello` and wait to prove it, at most `MAX_HANDSHAKES`.
    pub(in crate::service) handshakes: HashMap<ConnectionId, Challenge>,
    /// The connections the core closed whose `Disconnect` has not come (CD13): a line on one is
    /// dropped.
    pub(in crate::service) closing: HashSet<ConnectionId>,
    /// Per agent, when a proved handshake started a session, oldest first, within the last
    /// `SESSION_START_WINDOW_MS` (CD10). A debug connect is not counted.
    pub(in crate::service) session_starts: HashMap<Id, VecDeque<i64>>,
    /// Whether this run serves the practice calendar, read once at the start from what is
    /// attached (ruling R6-16): the answer to a key proof says it.
    pub(in crate::service) practice: bool,
    /// The answers held for their requests to settle (B.8).
    pub(in crate::service) held: Held,
    pub(in crate::service) busy: BusyWindows,
    /// The open windows of failed handshakes (C.6.5).
    pub(in crate::service) handshake_windows: HandshakeWindows,
    pub(in crate::service) outbox: Outbox,
}

impl Core {
    /// The only constructor (D9, D30): open through `opener`, start the clock, run recovery (5.8) in one
    /// transaction, run the first pump.
    pub(crate) fn open(
        opener: &mut Opener,
        settings: Settings,
        attachments: Attachments,
        raw_now_ms: u64,
    ) -> Result<(Core, Opened), CoreOpenError> {
        let raw = i64::try_from(raw_now_ms).unwrap_or(i64::MAX);
        let store = opener(raw).map_err(CoreOpenError::Open)?;
        let (last_committed, meta) = store
            .read(|r| Ok((r.last_committed_ms()?, r.meta()?)))
            .map_err(CoreOpenError::Halt)?;
        let mut clock = Clock::start(last_committed, raw_now_ms);
        let (now, _) = clock.now(raw_now_ms);
        // A run's id is the ledger sequence its recovery row will take: every earlier run's id
        // is at most the head, so run ids rise (the `RunStarted` guard).
        let run_id = i64::try_from(meta.ledger_head_seq + 1)
            .map_err(|_| CoreOpenError::Halt(super::invariant("a run id fits in 63 bits")))?;
        // A run with no prover attached has none to wait for: unavailable, not configured.
        let prover_health = attachments.prover.as_ref().map_or(
            ProverStatus::Unavailable(Some(ProverProblem::NotConfigured)),
            |p| p.health,
        );
        let practice = practice_of(&attachments);
        let mut core = Core {
            store,
            settings,
            attachments,
            run_id,
            clock,
            activity: Activity::default(),
            now,
            prover_health,
            agent_channel: None,
            in_flight: HashMap::new(),
            system_in_flight: HashMap::new(),
            system_reproofs: HashMap::new(),
            observe_tries: HashMap::new(),
            failed_reads: HashMap::new(),
            next_job_id: 0,
            next_order_id: 0,
            orders: BTreeMap::new(),
            lists: Lists::default(),
            link: Link::default(),
            connections: HashMap::new(),
            handshakes: HashMap::new(),
            closing: HashSet::new(),
            session_starts: HashMap::new(),
            practice,
            held: Held::default(),
            busy: BusyWindows::default(),
            handshake_windows: HandshakeWindows::default(),
            outbox: Outbox::default(),
        };
        core.recover().map_err(CoreOpenError::Halt)?;
        core.pump().map_err(CoreOpenError::Halt)?;
        let outbox = core.take_outbox();
        Ok((
            core,
            Opened {
                notices: outbox.notices,
                jobs: outbox.jobs,
                notice_sequence: meta.notice_sequence,
            },
        ))
    }

    /// One consistent read of the store.
    pub(crate) fn read<T>(
        &self,
        f: impl FnOnce(&ReadTx<'_>) -> Result<T, StoreFault>,
    ) -> Result<T, StoreFault> {
        self.store.read(f)
    }

    /// One write with the step's context. `meta.now_ms` is set to the step's `now`, so every
    /// ledger row carries the core clock (D34). The commit's notices go back to the caller; its
    /// session changes and jobs take effect only after it committed. The store's counters are
    /// read at the start and at the end of the write: when they differ the commit raised an
    /// epoch, and `after_commit` learns it. After a commit that purged a held result, and after
    /// `after_commit`, the store's WAL is checkpointed (AD13): a busy checkpoint is no fault and
    /// is tried again at the next purge and at close; any other fault of it halts like a fault
    /// of the write.
    pub(crate) fn write<T, E>(
        &mut self,
        meta: OpMeta,
        f: impl FnOnce(&mut WriteTx<'_>, &mut Cx<'_>) -> Result<T, TxError<E>>,
    ) -> Result<Committed<T>, TxError<E>> {
        let meta = OpMeta {
            now_ms: self.now,
            ..meta
        };
        let mut after = AfterCommit::default();
        let committed = {
            let Core {
                store,
                activity,
                now,
                run_id,
                ..
            } = self;
            store.write(meta, |tx| {
                let before = tx.read().counters().map_err(TxError::Fault)?;
                let mut cx = Cx {
                    now_ms: *now,
                    run_id: *run_id,
                    activity,
                    after: &mut after,
                };
                let value = f(tx, &mut cx)?;
                let end = tx.read().counters().map_err(TxError::Fault)?;
                cx.after.epoch_raised = end != before;
                Ok(value)
            })?
        };
        let purged = after.purged;
        self.after_commit(after);
        if purged {
            match self.store.checkpoint() {
                Ok(_) | Err(StoreFault::Busy) => {}
                Err(fault) => return Err(TxError::Fault(fault)),
            }
        }
        Ok(committed)
    }

    /// One audit-only transaction.
    pub(crate) fn write_audit(&mut self, entries: Vec<AuditEntry>) -> Result<(), StoreFault> {
        self.store.write_audit(self.now, entries)
    }

    /// The broker's health for the owner, from the prover's status and the listener's state:
    /// the only place a `Health` is built, so `prover_problem` is null unless the prover is
    /// unavailable. A listener state not fed since the core opened shows as not listening with
    /// no problem.
    pub(crate) fn health(&self) -> Health {
        let (agent_channel, agent_channel_problem) = match self.agent_channel {
            Some(Ok(())) => (AgentChannelHealth::Listening, None),
            Some(Err(problem)) => (AgentChannelHealth::NotListening, Some(problem)),
            None => (AgentChannelHealth::NotListening, None),
        };
        Health {
            prover: self.prover_health.health(),
            prover_problem: self.prover_health.problem(),
            store: StoreHealth::Ready,
            agent_channel,
            agent_channel_problem,
        }
    }

    /// The fixed settings.
    pub(crate) fn settings(&self) -> &Settings {
        &self.settings
    }

    /// The activity of this run.
    pub(crate) fn activity(&self) -> &Activity {
        &self.activity
    }

    /// The step's `now` (D34); call once per step.
    pub(crate) fn now_ms(&mut self, raw_now_ms: u64) -> i64 {
        let before = self.clock.offset_ms();
        let (now, grew) = self.clock.now(raw_now_ms);
        if grew {
            self.outbox.stderr.push(format!(
                "the clock went back {} ms; time continues from the last commit",
                self.clock.offset_ms() - before
            ));
        }
        self.now = now;
        now
    }

    /// What the store's due requests and held results to purge, the live sessions' idle
    /// deadlines, the open `busy` and `handshake_failed` windows, the challenges' deadlines, the
    /// held answers' deadlines, the list proofs' deadlines, the list orders' watchdogs, the
    /// times of the wanted lists that are still ahead and the sign-in watchdogs next need, on
    /// the raw wall clock; `None` when nothing waits.
    pub(crate) fn next_due_raw_ms(&self) -> Option<u64> {
        let (stored, purge) = self
            .store
            .read(|r| Ok((r.next_due_ms()?, r.next_purge_due_ms()?)))
            .unwrap_or((None, None));
        [
            stored,
            purge,
            self.activity.next_idle_ms(),
            self.busy.next_end_ms(),
            self.handshake_windows.next_end_ms(),
            self.handshakes.values().map(|c| c.deadline_ms).min(),
            self.held.next_deadline_ms(),
            self.lists.next_due_ms(&self.system_in_flight, self.now),
            self.link.next_due_ms(),
        ]
        .into_iter()
        .flatten()
        .min()
        .map(|due| u64::try_from(due.saturating_sub(self.clock.offset_ms())).unwrap_or(0))
    }

    /// Takes what the service's steps produced since the last call.
    pub(crate) fn take_outbox(&mut self) -> Outbox {
        std::mem::take(&mut self.outbox)
    }

    /// Closes the store (R5-160): one WAL checkpoint when a purge has committed that no
    /// checkpoint followed, then the connection closes and the store's lock is released.
    ///
    /// # Errors
    ///
    /// A [`StoreFault`] when that checkpoint or the close fails; a busy checkpoint is none.
    pub(crate) fn close(self) -> Result<(), StoreFault> {
        self.store.close()
    }

    /// The prover's kind, fixed at start (D13); `None` when no prover is attached.
    pub(in crate::service) fn prover_kind(&self) -> Option<ProverKind> {
        self.attachments.prover.as_ref().map(|p| p.kind)
    }

    /// Whether a call may create a request (B.10): a prover is attached and its status is
    /// `Ready`. In a debug build the synthetic classifier counts as ready: it answers every job
    /// at once and reports its status as unavailable.
    pub(crate) fn prover_ready(&self) -> bool {
        self.attachments.prover.as_ref().is_some_and(|p| {
            self.prover_health == ProverStatus::Ready
                || (cfg!(debug_assertions) && p.kind == ProverKind::Synthetic)
        })
    }

    /// The envelope of one of the service's own writes at the step's `now`.
    pub(in crate::service) fn meta(
        &self,
        operation_type: &'static str,
        actor: Actor,
        correlation_id: Option<&Id>,
        causation_id: Option<String>,
    ) -> OpMeta {
        OpMeta {
            operation_type,
            actor,
            idempotency: None,
            causation_id,
            correlation_id: correlation_id.cloned(),
            now_ms: self.now,
        }
    }

    /// One of the service's own writes: a fault of the store halts; the notices go to the
    /// outbox.
    pub(in crate::service) fn commit<T>(
        &mut self,
        meta: OpMeta,
        f: impl FnOnce(&mut WriteTx<'_>, &mut Cx<'_>) -> Result<T, StoreFault>,
    ) -> Result<T, StoreFault> {
        match self.write::<T, Infallible>(meta, |tx, cx| f(tx, cx).map_err(TxError::Fault)) {
            Ok(committed) => {
                self.outbox.notices.extend(committed.notices);
                Ok(committed.value)
            }
            Err(TxError::Fault(fault)) => Err(fault),
            Err(TxError::Refused(never)) => match never {},
        }
    }

    /// Applies what a commit changed in memory: first the calendar lists it ends, then the asks
    /// for calendar lists, which mark their accounts as wanted, then sessions, then the
    /// connections they leave without a session, whose held answers are dropped with no reply,
    /// then the work of the ended requests, then the released results, kept for the held answers
    /// of this step, then, when the commit raised an epoch, `false` into the flag of every read
    /// order in flight, then the jobs, each proof and system proof numbered and kept in flight,
    /// each dispatch, observe, reconcile and read numbered and kept in flight with the state its
    /// commit handed over, each list order numbered and kept in the lists' state, and each link
    /// job through the account link, which drops it without Google attached (R8-46, R8-52). The
    /// first observe of a need starts its tries. A read order this commit hands out keeps its
    /// flag: its authority was read in this commit.
    fn after_commit(&mut self, after: AfterCommit) {
        // A request that falls due needs no wake list: the pump, which runs after every input
        // (5.1), finds it by its due time in the store.
        let AfterCommit {
            jobs,
            sessions,
            ended,
            released,
            epoch_raised,
            // `Core::write` checkpoints after a purge once this returned.
            purged: _,
            lists,
            lists_dropped,
        } = after;
        for account_id in &lists_dropped {
            self.drop_lists_of(account_id);
        }
        for account_id in lists {
            self.lists.want(account_id, self.now);
        }
        for change in sessions {
            self.activity.apply(change);
        }
        let activity = &self.activity;
        let stale: Vec<ConnectionId> = self
            .connections
            .iter()
            .filter(|(_, c)| {
                activity
                    .sessions
                    .get(&c.agent_id)
                    .is_none_or(|live| live.session_id != c.session_id)
            })
            .map(|(connection, _)| *connection)
            .collect();
        for connection in stale {
            self.connections.remove(&connection);
            self.close_connection(connection);
        }
        for request_id in &ended {
            self.end_work_of(request_id);
        }
        self.held.released.extend(released);
        if epoch_raised {
            for order in self.orders.values() {
                if let Some(flag) = &order.still_allowed {
                    flag.store(false, Ordering::SeqCst);
                }
            }
        }
        for Handed { job, expects } in jobs {
            match job {
                Job::Prove(mut job) => {
                    self.next_job_id += 1;
                    job.job_id = self.next_job_id;
                    self.in_flight.retain(|_, f| f.request_id != job.request_id);
                    self.in_flight.insert(
                        job.job_id,
                        InFlight {
                            request_id: job.request_id.clone(),
                            purpose: job.purpose,
                            fence: job.fence.clone(),
                            deadline_ms: i64::try_from(job.deadline_ms).unwrap_or(i64::MAX),
                            action_digest: job.action_digest.clone(),
                            grant_ids: job
                                .facts
                                .grants
                                .iter()
                                .map(|g| g.grant.grant_id.clone())
                                .collect(),
                        },
                    );
                    self.outbox.jobs.push(Job::Prove(job));
                }
                // One counter numbers agent and system jobs.
                Job::ProveSystem(mut job) => {
                    self.next_job_id += 1;
                    job.job_id = self.next_job_id;
                    if job.serves.is_some() {
                        self.system_in_flight.retain(|_, f| f.serves != job.serves);
                    }
                    self.system_in_flight.insert(
                        job.job_id,
                        SystemInFlight {
                            serves: job.serves.clone(),
                            expects: job.expects,
                            action: job.action.clone(),
                            action_digest: job.action_digest.clone(),
                            fence: job.fence.clone(),
                            deadline_ms: i64::try_from(job.deadline_ms).unwrap_or(i64::MAX),
                        },
                    );
                    self.outbox.jobs.push(Job::ProveSystem(job));
                }
                Job::Dispatch(mut order) => {
                    self.next_order_id += 1;
                    order.order_id = self.next_order_id;
                    if let Some(expects) = expects {
                        self.orders.insert(
                            order.order_id,
                            OrderInFlight {
                                kind: OrderKind::Dispatch,
                                request_id: order.request_id.clone(),
                                expects,
                                account_id: order.target.calendar.account_id.clone(),
                                deadline_ms: order.deadline_ms,
                                proof_id: None,
                                still_allowed: None,
                                read_targets: Vec::new(),
                            },
                        );
                    }
                    self.outbox.jobs.push(Job::Dispatch(order));
                }
                Job::Observe(mut order) => {
                    self.next_order_id += 1;
                    order.order_id = self.next_order_id;
                    if let Some(expects) = expects {
                        let proof_id = match &order.proof {
                            OrderProof::System { proof_id, .. } => Some(proof_id.clone()),
                            OrderProof::Agent(_) => None,
                        };
                        self.orders.insert(
                            order.order_id,
                            OrderInFlight {
                                kind: OrderKind::Observe,
                                request_id: order.request_id.clone(),
                                expects,
                                account_id: order.target.calendar.account_id.clone(),
                                deadline_ms: order.deadline_ms,
                                proof_id,
                                still_allowed: None,
                                read_targets: Vec::new(),
                            },
                        );
                        let now = self.now;
                        self.observe_tries
                            .entry(order.request_id.clone())
                            .or_insert(ObserveTries {
                                failed: 0,
                                first_ms: now,
                            });
                    }
                    self.outbox.jobs.push(Job::Observe(order));
                }
                Job::Reconcile(mut order) => {
                    self.next_order_id += 1;
                    order.order_id = self.next_order_id;
                    if let Some(expects) = expects {
                        let proof_id = match &order.proof {
                            OrderProof::System { proof_id, .. } => Some(proof_id.clone()),
                            OrderProof::Agent(_) => None,
                        };
                        self.orders.insert(
                            order.order_id,
                            OrderInFlight {
                                kind: OrderKind::Reconcile,
                                request_id: order.request_id.clone(),
                                expects,
                                account_id: order.target.calendar.account_id.clone(),
                                deadline_ms: order.deadline_ms,
                                proof_id,
                                still_allowed: None,
                                read_targets: Vec::new(),
                            },
                        );
                    }
                    self.outbox.jobs.push(Job::Reconcile(order));
                }
                Job::Read(mut order) => {
                    self.next_order_id += 1;
                    order.order_id = self.next_order_id;
                    let account_id = calendars_of(&order.action).map(|(account_id, _)| account_id);
                    if let (Some(expects), Some(account_id)) = (expects, account_id) {
                        self.orders.insert(
                            order.order_id,
                            OrderInFlight {
                                kind: OrderKind::Read,
                                request_id: order.request_id.clone(),
                                expects,
                                account_id,
                                deadline_ms: order.deadline_ms,
                                proof_id: None,
                                still_allowed: Some(Arc::clone(&order.still_allowed)),
                                read_targets: order
                                    .targets
                                    .iter()
                                    .map(|t| t.calendar.calendar_id.clone())
                                    .collect(),
                            },
                        );
                    }
                    self.outbox.jobs.push(Job::Read(order));
                }
                Job::List(mut order) => {
                    self.next_order_id += 1;
                    order.order_id = self.next_order_id;
                    self.lists.sent(&order);
                    self.outbox.jobs.push(Job::List(order));
                }
                Job::Connect(order) => self.send_connect(order),
                job @ (Job::Supersede(_) | Job::Forget(_)) => self.send_link_job(job),
                Job::Unlink(order) => self.send_unlink(order),
            }
        }
    }

    /// Drops the work in memory of `request_id` (D.8.3 step 3, R5-102): its proof job, every
    /// order and system job in flight that serves it, its observe tries, its re-proof counts
    /// and its failed reads. A late answer of a dropped order or job then matches nothing and
    /// is ignored.
    fn end_work_of(&mut self, request_id: &Id) {
        self.in_flight.retain(|_, j| &j.request_id != request_id);
        self.orders.retain(|_, o| &o.request_id != request_id);
        self.system_in_flight
            .retain(|_, j| j.serves.as_ref() != Some(request_id));
        self.observe_tries.remove(request_id);
        self.system_reproofs.retain(|(id, _), _| id != request_id);
        self.failed_reads.remove(request_id);
    }

    /// Closes `connection` (C.6.1): its held answers are dropped with no reply, its challenge is
    /// forgotten, it is kept as closing until its `Disconnect` comes, and its close goes out.
    /// A connection already closing gets no second close. A bound connection stays bound, so
    /// its `Disconnect` ends its session. Every close the core makes comes here.
    pub(in crate::service) fn close_connection(&mut self, connection: ConnectionId) {
        let _ = self.held.forget_connection(connection);
        self.handshakes.remove(&connection);
        if self.closing.insert(connection) {
            self.outbox.close.push(connection);
        }
    }

    /// Due work (5.7): idle sessions end, the challenges past their deadline are closed, ended
    /// `busy` and `handshake_failed` windows are written, the held results past their time are
    /// purged, the list proofs and list orders past their watchdogs end and the wanted lists
    /// start, the sign-ins past their watchdog end, then every due request takes one step, one
    /// commit each.
    pub(crate) fn pump(&mut self) -> Result<(), StoreFault> {
        self.end_idle_sessions()?;
        self.close_late_challenges();
        self.flush_windows()?;
        self.purge_due_results()?;
        self.lists_due()?;
        self.link_due()?;
        for _ in 0..PUMP_STEPS {
            let now = self.now;
            let due = self.store.read(|r| r.due_requests(now, 1))?;
            let Some(record) = due.into_iter().next() else {
                return Ok(());
            };
            self.step(record)?;
        }
        Ok(())
    }

    /// Purges every held result whose `purge_due_at_ms` is at or before `now` (B.9): one
    /// `timer.result_purge` commit with no correlation, cause `expired`, each read's one-request
    /// grant ended `result_expired` (V15). Writes nothing when none is due.
    fn purge_due_results(&mut self) -> Result<(), StoreFault> {
        let now = self.now;
        if self.store.read(|r| r.due_purges(now))?.is_empty() {
            return Ok(());
        }
        let meta = self.meta("timer.result_purge", Actor::broker(), None, None);
        self.commit(meta, |tx, cx| {
            for row in tx.read().due_purges(cx.now_ms)? {
                let _ = purge_held(tx, cx, &row, PurgeCause::Expired)?;
            }
            Ok(())
        })
    }

    /// Ends every live session idle at `now` (5.5): one `timer.session_idle` commit each, which
    /// ends its session grants and raises the agent revision.
    fn end_idle_sessions(&mut self) -> Result<(), StoreFault> {
        for (agent_id, session_id) in self.activity.idle(self.now) {
            let meta = self.meta("timer.session_idle", Actor::broker(), None, None);
            self.commit(meta, |tx, cx| {
                let live = tx
                    .read()
                    .live_session(&agent_id)?
                    .is_some_and(|s| s.session_id == session_id);
                if live {
                    crate::service::sessions::end_session(
                        tx,
                        cx,
                        &session_id,
                        fabric_storage::SessionEndReason::IdleTimeout,
                    )?;
                } else {
                    // The store has no such live session: memory only forgets it.
                    cx.after
                        .sessions
                        .push(crate::service::SessionChange::Ended { agent_id });
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    /// Writes the `busy` and `handshake_failed` windows that ended, in one audit write.
    fn flush_windows(&mut self) -> Result<(), StoreFault> {
        let entries = self.take_windows(false);
        if entries.is_empty() {
            return Ok(());
        }
        self.write_audit(entries)
    }

    /// The audit rows of the `busy` windows, then of the `handshake_failed` windows, that ended
    /// (every open one with `all`, at quit), removed from memory.
    pub(in crate::service) fn take_windows(&mut self, all: bool) -> Vec<AuditEntry> {
        let mut entries = self.busy.take(self.now, all);
        entries.extend(self.handshake_windows.take(self.now, all));
        entries
    }

    /// The prover's status changed: a health notice. Only a repeat of the whole status is
    /// dropped, so a change of the problem alone is one notice. When the status becomes
    /// `Ready`, the same commit makes every request in `outcome_unknown` or `reconciling` that
    /// has no due time due now: its read waited for the rule checker (D.7.2, R5-67). A request
    /// that waits for a time is left alone. A commit that makes no request due applies no
    /// mutation and writes no ledger row.
    pub(crate) fn set_prover_health(&mut self, status: ProverStatus) -> Result<(), StoreFault> {
        if status == self.prover_health {
            return Ok(());
        }
        self.prover_health = status;
        let change = Change::Health(self.health());
        let ready = status == ProverStatus::Ready;
        let meta = self.meta("request.advance", Actor::broker(), None, None);
        self.commit(meta, |tx, cx| {
            if ready {
                for record in tx.read().open_requests()? {
                    let parked = matches!(
                        record.row.request.status.state(),
                        RequestState::OutcomeUnknown | RequestState::Reconciling
                    ) && record.due_at_ms.is_none();
                    if parked {
                        tx.apply(Mutation::RequestScheduled {
                            request_id: record.row.request.request_id,
                            due_at_ms: Some(cx.now_ms),
                            reproofs: record.reproofs,
                        })?;
                    }
                }
            }
            tx.notify(change).map(|_| ())
        })
    }

    /// The listener's state changed: a health notice, in a commit that applies no mutation and
    /// writes no ledger row. The same state again sends nothing.
    pub(crate) fn set_agent_channel(
        &mut self,
        state: Result<(), AgentChannelProblem>,
    ) -> Result<(), StoreFault> {
        if self.agent_channel == Some(state) {
            return Ok(());
        }
        self.agent_channel = Some(state);
        let change = Change::Health(self.health());
        // The store takes only an operation type of its list, and a commit with no mutation
        // records none: the name is the prover's health change's.
        let meta = self.meta("request.advance", Actor::broker(), None, None);
        self.commit(meta, |tx, _| tx.notify(change).map(|_| ()))
    }
}

#[cfg(test)]
pub(crate) mod testing {
    //! A core on a test-key store in a temporary directory, for the unit tests of the service.

    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use fabric_storage::{OpenOptions, Store, TestKey};

    use super::{Core, CoreOpenError};
    #[cfg(debug_assertions)]
    use crate::broker::ProviderKind;
    use crate::broker::{Attachments, Opener, Settings};
    use crate::ports::{ConfigurationTexts, ProverIdentity, ProverStatus};
    use fabric_storage::ProverKind;

    /// The test epoch of design 9.
    pub(crate) const T0: u64 = 1_795_190_400_000;

    /// Configuration texts that name no bridge: every answer is null.
    pub(crate) fn no_texts() -> ConfigurationTexts {
        Box::new(|_, _| None)
    }

    /// A directory under the system temporary directory, removed on drop.
    pub(crate) struct TempDir(PathBuf);

    impl TempDir {
        pub(crate) fn new() -> TempDir {
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "fabric-broker-core-unit-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("a temporary directory");
            TempDir(path)
        }

        /// The data directory: a child that does not exist yet.
        pub(crate) fn data(&self) -> PathBuf {
            self.0.join("data")
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// An opener on the directory with the public test key; never the Keychain.
    pub(crate) fn opener(dir: &TempDir) -> Opener {
        let data_dir = dir.data();
        Box::new(move |now_ms| {
            Store::open(OpenOptions {
                data_dir: data_dir.clone(),
                key: Box::new(TestKey),
                now_ms,
            })
        })
    }

    /// An Isabelle prover and the practice provider, which only a debug build has.
    pub(crate) fn isabelle() -> Attachments {
        #[cfg(debug_assertions)]
        let provider = Some(ProviderKind::Practice);
        #[cfg(not(debug_assertions))]
        let provider = None;
        Attachments {
            prover: Some(ProverIdentity {
                kind: ProverKind::Isabelle,
                health: ProverStatus::Ready,
            }),
            provider,
        }
    }

    /// A core opened at `now`.
    pub(crate) fn open(dir: &TempDir, attachments: Attachments, now: u64) -> Core {
        match Core::open(
            &mut opener(dir),
            Settings::cd_w04("test".to_owned()),
            attachments,
            now,
        ) {
            Ok((core, _)) => core,
            Err(CoreOpenError::Open(e)) => panic!("the store does not open: {e}"),
            Err(CoreOpenError::Halt(f)) => panic!("the core halted at open: {f}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use fabric_desktop_contracts::owner::{
        Change, Health, OwnerNotice, ProverHealth, ProverProblem, StoreHealth,
    };
    use fabric_storage::ProverKind;

    use super::testing::{self, T0, TempDir};
    use crate::broker::Attachments;
    use crate::ports::{ProverIdentity, ProverStatus};

    /// The health of each notice a commit sent.
    fn healths(notices: &[OwnerNotice]) -> Vec<Health> {
        notices
            .iter()
            .filter_map(|n| match &n.change {
                Change::Health(health) => Some(*health),
                _ => None,
            })
            .collect()
    }

    /// c32. 10.3: `health()` fills `prover` and `prover_problem` from the status, the problem only while
    /// unavailable with a known cause, and a run with no prover is unavailable, not configured.
    #[test]
    fn health_follows_the_status() {
        let statuses = [
            ProverStatus::Starting,
            ProverStatus::Ready,
            ProverStatus::Unavailable(None),
            ProverStatus::Unavailable(Some(ProverProblem::FailedWillRetry)),
            ProverStatus::Unavailable(Some(ProverProblem::Failed)),
            ProverStatus::Unavailable(Some(ProverProblem::WrongRules)),
        ];
        for status in statuses {
            let dir = TempDir::new();
            let attachments = Attachments {
                prover: Some(ProverIdentity {
                    kind: ProverKind::Isabelle,
                    health: status,
                }),
                provider: testing::isabelle().provider,
            };
            let health = testing::open(&dir, attachments, T0).health();
            assert_eq!(health.prover, status.health(), "{status:?}");
            assert_eq!(health.prover_problem, status.problem(), "{status:?}");
            assert_eq!(health.store, StoreHealth::Ready);
            let text = serde_json::to_vec(&health).unwrap();
            let back: Health = fabric_desktop_contracts::decode_record(&text).unwrap();
            assert_eq!(back, health, "{status:?}");
        }
        let dir = TempDir::new();
        let none = Attachments {
            prover: None,
            provider: None,
        };
        let health = testing::open(&dir, none, T0).health();
        assert_eq!(health.prover, ProverHealth::Unavailable);
        assert_eq!(health.prover_problem, Some(ProverProblem::NotConfigured));
    }

    /// c32. 10.3: the filter drops only a repeat of the whole status, so a change of the problem alone
    /// is one notice.
    #[test]
    fn a_change_of_cause_alone_sends_one_notice() {
        let dir = TempDir::new();
        let mut core = testing::open(&dir, testing::isabelle(), T0);
        let _ = core.take_outbox();
        let mut sent = Vec::new();
        for status in [
            ProverStatus::Unavailable(Some(ProverProblem::FailedWillRetry)),
            ProverStatus::Unavailable(Some(ProverProblem::Failed)),
            ProverStatus::Unavailable(Some(ProverProblem::Failed)),
            ProverStatus::Starting,
        ] {
            core.set_prover_health(status).unwrap();
            sent.extend(healths(&core.take_outbox().notices));
        }
        let problems: Vec<(ProverHealth, Option<ProverProblem>)> =
            sent.iter().map(|h| (h.prover, h.prover_problem)).collect();
        assert_eq!(
            problems,
            vec![
                (
                    ProverHealth::Unavailable,
                    Some(ProverProblem::FailedWillRetry)
                ),
                (ProverHealth::Unavailable, Some(ProverProblem::Failed)),
                (ProverHealth::Starting, None),
            ]
        );
    }

    /// B.10, R5-109: `prover_ready()` holds exactly when a prover is attached and its status is
    /// `Ready`, or its kind is the synthetic classifier and the build is a debug build; a status
    /// change after the start counts.
    #[test]
    fn the_prover_is_ready_when_its_status_is_ready_or_it_is_the_synthetic_classifier() {
        let debug = cfg!(debug_assertions);
        let table = [
            (ProverKind::Isabelle, ProverStatus::Starting, false),
            (ProverKind::Isabelle, ProverStatus::Ready, true),
            (ProverKind::Isabelle, ProverStatus::Unavailable(None), false),
            (
                ProverKind::Isabelle,
                ProverStatus::Unavailable(Some(ProverProblem::Failed)),
                false,
            ),
            (
                ProverKind::Isabelle,
                ProverStatus::Unavailable(Some(ProverProblem::NotConfigured)),
                false,
            ),
            (ProverKind::Synthetic, ProverStatus::Starting, debug),
            (ProverKind::Synthetic, ProverStatus::Ready, true),
            (
                ProverKind::Synthetic,
                ProverStatus::Unavailable(None),
                debug,
            ),
            (
                ProverKind::Synthetic,
                ProverStatus::Unavailable(Some(ProverProblem::Failed)),
                debug,
            ),
            (
                ProverKind::Synthetic,
                ProverStatus::Unavailable(Some(ProverProblem::NotConfigured)),
                debug,
            ),
        ];
        for kind in ProverKind::ALL {
            assert!(table.iter().any(|(k, ..)| *k == kind), "{kind:?}");
        }
        for (kind, status, expected) in table {
            let dir = TempDir::new();
            let attachments = Attachments {
                prover: Some(ProverIdentity {
                    kind,
                    health: status,
                }),
                provider: testing::isabelle().provider,
            };
            let core = testing::open(&dir, attachments, T0);
            assert_eq!(core.prover_ready(), expected, "{kind:?} {status:?}");
        }
        let dir = TempDir::new();
        let none = Attachments {
            prover: None,
            provider: None,
        };
        assert!(!testing::open(&dir, none, T0).prover_ready());

        let dir = TempDir::new();
        let mut core = testing::open(&dir, testing::isabelle(), T0);
        core.set_prover_health(ProverStatus::Starting).unwrap();
        assert!(!core.prover_ready());
        core.set_prover_health(ProverStatus::Ready).unwrap();
        assert!(core.prover_ready());
    }
}
