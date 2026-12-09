//! The application service (design 5): one writer over the store, the reducer, the pipeline,
//! sessions, grants and recovery. Crate-private; the owner channel (`crate::owner`) runs its
//! commands inside the transactions this module opens.

use std::collections::HashMap;

use fabric_desktop_contracts::RequestState;
use fabric_desktop_contracts::agent::ToolResult;
use fabric_desktop_contracts::error::OwnerFault;
use fabric_desktop_contracts::owner::LifecycleStatus;
use fabric_desktop_contracts::scalar::{Id, Timestamp};
use fabric_storage::StoreFault;

pub(crate) mod activity;
pub(crate) mod agent;
pub(crate) mod clock;
pub(crate) mod core;
pub(crate) mod durations;
pub(crate) mod epochs;
pub(crate) mod facts;
pub(crate) mod grants;
pub(crate) mod handshake;
pub(crate) mod held;
pub(crate) mod limits;
pub(crate) mod link;
pub(crate) mod lists;
pub(crate) mod observe;
pub(crate) mod pipeline;
pub(crate) mod provider;
pub(crate) mod purge;
pub(crate) mod reads;
pub(crate) mod reconcile;
pub(crate) mod recovery;
pub(crate) mod reducer;
#[cfg(all(test, not(debug_assertions)))]
mod release_tests;
pub(crate) mod relied;
pub(crate) mod requests;
pub(crate) mod results;
pub(crate) mod sessions;
pub(crate) mod system;
#[cfg(all(test, debug_assertions))]
mod tests;

/// An owner command's refusal: the contract fault and the owner message.
pub(crate) struct OwnerRefusal {
    pub(crate) fault: OwnerFault,
    pub(crate) message: String,
}

/// A live session of this run, in memory (D35). `last_active_ms` starts at `started_at_ms` (connect).
#[derive(Clone, Debug)]
pub(crate) struct LiveSession {
    pub(crate) session_id: Id,
    pub(crate) started_at_ms: i64,
    pub(crate) last_active_ms: i64,
}

/// Agent activity of this run, in memory only.
#[derive(Default)]
pub(crate) struct Activity {
    /// By agent id.
    pub(crate) sessions: HashMap<Id, LiveSession>,
    /// By agent id; absent until the agent's first call.
    pub(crate) last_tool_call_ms: HashMap<Id, i64>,
}

/// What a committed step changes in memory; applied only after commit.
pub(crate) enum SessionChange {
    Started { agent_id: Id, session: LiveSession },
    Ended { agent_id: Id },
}

/// A job a commit hands out, with the state its request is in at that commit.
pub(crate) struct Handed {
    /// The job.
    pub(crate) job: crate::broker::Job,
    /// The state an answer must still find the request in: set for a provider order by the
    /// commit that sends it, `None` for a proof job. An order handed out with no expected state
    /// is not kept in flight, so its request's watchdog ends it.
    pub(crate) expects: Option<RequestState>,
}

/// What a step hands on once its transaction commits.
#[derive(Default)]
pub(crate) struct AfterCommit {
    pub(crate) jobs: Vec<Handed>,
    pub(crate) sessions: Vec<SessionChange>,
    /// The requests whose work in memory ends with this commit: their proof jobs, orders and
    /// system jobs in flight are dropped, with their tries, re-proof counts and failed reads
    /// (D.8.3 step 3, R5-102).
    pub(crate) ended: Vec<Id>,
    /// The results this commit released, by releasing request: handed to the held answers
    /// once the commit returned (B.4.1 step 7).
    pub(crate) released: Vec<(Id, ToolResult)>,
    /// True when the commit raised `pause_epoch` or `revocation_epoch`: set by `Core::write`,
    /// which compares the store's counters at the start and at the end of its write. The read
    /// orders in flight before the commit are then no longer allowed (B.13).
    pub(crate) epoch_raised: bool,
    /// True when the commit purged a held result: `Core::write` then checkpoints the store's
    /// WAL once the commit returned, so no older WAL frame keeps the deleted payload (AD13).
    pub(crate) purged: bool,
    /// The accounts whose calendar list this commit asks for: each is marked as wanted once
    /// the commit is made (R8-15).
    pub(crate) lists: Vec<Id>,
    /// The accounts whose calendar list this commit ends: each leaves the wanted set, and its
    /// list proof, its list order in flight and its re-proof count are forgotten once the
    /// commit is made (R8-50).
    pub(crate) lists_dropped: Vec<Id>,
}

impl AfterCommit {
    /// Hands out a job whose answer is matched by its job id alone.
    pub(crate) fn job(&mut self, job: crate::broker::Job) {
        self.jobs.push(Handed { job, expects: None });
    }

    /// Hands out a provider order whose answer must find its request still in `expects`.
    pub(crate) fn order(&mut self, job: crate::broker::Job, expects: RequestState) {
        self.jobs.push(Handed {
            job,
            expects: Some(expects),
        });
    }

    /// Ends the work in memory of `request_id` once the commit is made.
    pub(crate) fn end(&mut self, request_id: Id) {
        self.ended.push(request_id);
    }

    /// Asks for the calendar list of `account_id` once the commit is made.
    pub(crate) fn list(&mut self, account_id: Id) {
        self.lists.push(account_id);
    }

    /// Ends the calendar list of `account_id`, wanted or in flight, once the commit is made.
    pub(crate) fn drop_list(&mut self, account_id: Id) {
        self.lists_dropped.push(account_id);
    }
}

/// Per-step context.
pub(crate) struct Cx<'a> {
    pub(crate) now_ms: i64,
    pub(crate) run_id: i64,
    pub(crate) activity: &'a Activity,
    pub(crate) after: &'a mut AfterCommit,
}

/// A broken rule of the service: a fault of the store, never a refusal.
pub(crate) const fn invariant(what: &'static str) -> StoreFault {
    StoreFault::Invariant { what }
}

/// The contract timestamp of a core-clock instant; an instant before 1970 is written as 1970.
pub(crate) fn timestamp(ms: i64) -> Timestamp {
    crate::format_timestamp(u64::try_from(ms).unwrap_or(0))
}

/// The status of a state that carries nothing but the state.
///
/// # Errors
///
/// [`StoreFault::Invariant`] for `pending_approval`, `blocked` and `terminal_failure`, which carry more.
pub(crate) fn plain(state: RequestState) -> Result<LifecycleStatus, StoreFault> {
    state
        .plain()
        .map(LifecycleStatus::Plain)
        .ok_or(invariant("a plain status names a plain state"))
}
