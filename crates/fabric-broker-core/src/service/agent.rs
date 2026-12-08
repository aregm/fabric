//! The agent inputs: lines, oversized lines, counts of refusals, disconnects, and in a debug
//! build connects and decoded calls (proposals, `fabric_request_status` and `agent_cancel`).
//!
//! The adapter hands the core raw lines as [`AgentInput`]s; `handshake` reads each by the
//! phase of its connection (C.6.2) and passes a bound connection's tool frame to `call`. A
//! proved handshake opens a session, and in a debug build so does the connect of a seeded agent
//! (5.5); a tool call on a connection whose session is the agent's live one is activity (D35);
//! a proposal inserts a request in the only transaction with `agent_call` idempotency, after
//! the limits (5.9), and its answer is held until the request settles or the hold passes
//! (B.8); a repeated call returns its request at once and writes nothing (D25). A cancel drops
//! the held answer of one call of its connection, which is then never answered, and is not
//! activity (B.8.4).

use fabric_desktop_contracts::Frame;
use fabric_desktop_contracts::RequestState;
use fabric_desktop_contracts::agent::{
    Action, AgentCall, AgentCancelResult, AgentDenial, AgentLifecycleStatus, AgentRequest,
    AgentResponse,
};
use fabric_desktop_contracts::common::ToolName;
use fabric_desktop_contracts::error::{AgentError, AgentFault, InvalidParams};
use fabric_desktop_contracts::owner::{Change, LifecycleStatus, Request};
use fabric_desktop_contracts::scalar::{Id, MethodText, PositiveCount, Text};
use fabric_storage::{
    Actor, AuditEntry, IdempotencyScope, Mutation, RequestRow, StoreFault, TxError,
};

use crate::broker::AGENT_ANSWER_HOLD_MS;
use crate::ports::{AgentInput, AgentReply, ConnectionId};
use crate::service::core::{Connection, Core};
use crate::service::handshake::HANDSHAKE_REFUSED_MESSAGE;
use crate::service::held::{HeldAnswer, answer_reply};
use crate::service::limits::{Load, busy};
use crate::service::requests::{record_of, request_digest_of, scope_of};
use crate::service::sessions::end_session;
#[cfg(debug_assertions)]
use crate::service::sessions::{seeded, start_session};
use crate::service::{invariant, plain, timestamp};

/// The agent's view of a request's status: the card's expiry, the bounded denial, the failure
/// code, or the state alone (CR 8).
#[must_use]
pub(crate) fn agent_status(status: &LifecycleStatus) -> AgentLifecycleStatus {
    match status {
        LifecycleStatus::PendingApproval {
            approval_expires_at,
        } => AgentLifecycleStatus::PendingApproval {
            approval_expires_at: approval_expires_at.clone(),
        },
        LifecycleStatus::Blocked { denial } => AgentLifecycleStatus::Blocked {
            denial: AgentDenial {
                rule: denial.rule.clone(),
                explanation: denial.explanation.clone(),
            },
        },
        LifecycleStatus::TerminalFailure { failure } => AgentLifecycleStatus::TerminalFailure {
            failure_code: failure.code,
        },
        LifecycleStatus::Plain(state) => AgentLifecycleStatus::Plain(*state),
    }
}

/// The answer to a call that carries the request's status and no result.
#[must_use]
pub(crate) fn status_reply(
    connection: ConnectionId,
    call_id: Id,
    tool: ToolName,
    request: &Request,
) -> AgentReply {
    answer_reply(connection, call_id, tool, request, None)
}

/// A refusal of a call.
#[must_use]
pub(crate) fn error_reply(
    connection: ConnectionId,
    call_id: Id,
    method: &str,
    fault: AgentFault,
    message: &str,
) -> AgentReply {
    refusal_reply(connection, Some(call_id), Some(method), fault, message)
}

/// A refusal of a frame, with its id and method when they could be read.
#[must_use]
pub(crate) fn refusal_reply(
    connection: ConnectionId,
    id: Option<Id>,
    method: Option<&str>,
    fault: AgentFault,
    message: &str,
) -> AgentReply {
    AgentReply {
        connection,
        frame: Frame::AgentResponse(AgentResponse::Error {
            id,
            method: method.and_then(|m| MethodText::new(m).ok()),
            error: AgentError {
                fault,
                message: Text::new(message)
                    .unwrap_or_else(|_| Text::new("The call was refused.").expect("a message")),
                correlation_id: None,
            },
        }),
    }
}

impl Core {
    /// One input of the agent adapter. A line and an oversized line are read by the phase of
    /// their connection (C.6.2); a count of refusals goes to its audit window; a disconnect
    /// ends the connection's phase, then its binding and its session.
    pub(crate) fn agent(&mut self, input: AgentInput) -> Result<(), StoreFault> {
        match input {
            AgentInput::Line { connection, line } => self.line(connection, &line),
            AgentInput::Oversized { connection } => {
                self.oversized_line(connection);
                Ok(())
            }
            AgentInput::Refused { cause, count } => {
                self.handshake_windows
                    .count(cause, None, u64::from(count), self.now);
                Ok(())
            }
            AgentInput::Disconnect { connection } => self.disconnected(connection),
            #[cfg(debug_assertions)]
            AgentInput::Connect {
                connection,
                agent_id,
            } => self.connect(connection, agent_id),
            #[cfg(debug_assertions)]
            AgentInput::Call {
                connection,
                request,
            } => self.call(connection, request),
        }
    }

    /// The connection closed: it is no longer closing or in a handshake, its held answers are
    /// dropped, its binding is removed, and its session ends when it is the live one.
    fn disconnected(&mut self, connection: ConnectionId) -> Result<(), StoreFault> {
        self.closing.remove(&connection);
        self.handshakes.remove(&connection);
        self.disconnect(connection)
    }

    /// A debug connect: a session for a seeded agent, which has an agents row and no enrollment
    /// (one commit, `agent.connect`). An agent the owner added never gets a session here. The
    /// connection's id first ends what it held as a disconnect does: its phase, its held
    /// answers, its binding, and its session when that is the live one (`agent.disconnect`;
    /// nothing for an id that is not bound, R5-135). For an id that is not a seeded agent's the
    /// connection is then closed and one audit row written (5.5). The connect is not a
    /// handshake: it is not counted among the handshake's session starts and its connection is
    /// not in `Output.bound`.
    #[cfg(debug_assertions)]
    fn connect(&mut self, connection: ConnectionId, agent_id: Id) -> Result<(), StoreFault> {
        self.disconnected(connection)?;
        let is_seeded = self
            .store
            .read(|r| Ok(r.agent_view(&agent_id)?.as_ref().is_some_and(seeded)))?;
        if !is_seeded {
            self.close_connection(connection);
            return self.write_audit(vec![AuditEntry {
                kind: "unknown_agent",
                actor: Actor::broker(),
                request_id: None,
                detail: serde_json::json!({"agent_id": agent_id, "connection": connection.0}),
            }]);
        }
        let meta = self.meta("agent.connect", Actor::agent(agent_id.clone()), None, None);
        let session = self.commit(meta, |tx, cx| start_session(tx, cx, &agent_id))?;
        self.connections.insert(
            connection,
            Connection {
                agent_id,
                session_id: session.session_id,
            },
        );
        Ok(())
    }

    /// A disconnect drops the connection's held answers with no reply, then ends its session
    /// when it is the agent's live one (`agent.disconnect`).
    fn disconnect(&mut self, connection: ConnectionId) -> Result<(), StoreFault> {
        let _ = self.held.forget_connection(connection);
        let Some(bound) = self.connections.remove(&connection) else {
            return Ok(());
        };
        let live = self
            .activity
            .sessions
            .get(&bound.agent_id)
            .is_some_and(|s| s.session_id == bound.session_id);
        if !live {
            return Ok(());
        }
        let meta = self.meta(
            "agent.disconnect",
            Actor::agent(bound.agent_id.clone()),
            None,
            None,
        );
        self.commit(meta, |tx, cx| {
            end_session(
                tx,
                cx,
                &bound.session_id,
                fabric_storage::SessionEndReason::Disconnected,
            )
            .map(|_| ())
        })
    }

    /// One decoded call. A handshake frame is refused `not_permitted` with the handshake's
    /// one message and nothing else changes: the handshake is read from lines only (C.6.2),
    /// and a bound connection's line that holds one never reaches here. A connection with no
    /// live session of its agent is `not_permitted` (audited). On a bound connection a cancel
    /// is answered at once and is not activity; every other call is activity, then a status
    /// read or a proposal.
    pub(in crate::service) fn call(
        &mut self,
        connection: ConnectionId,
        request: AgentRequest,
    ) -> Result<(), StoreFault> {
        let method = request.call.method();
        if matches!(request.call, AgentCall::Hello(_) | AgentCall::Prove(_)) {
            self.outbox.agent.push(error_reply(
                connection,
                request.id,
                method,
                AgentFault::NotPermitted,
                HANDSHAKE_REFUSED_MESSAGE,
            ));
            return Ok(());
        }
        let bound = self.connections.get(&connection).cloned().filter(|c| {
            self.activity
                .sessions
                .get(&c.agent_id)
                .is_some_and(|s| s.session_id == c.session_id)
        });
        let Some(bound) = bound else {
            self.outbox.agent.push(error_reply(
                connection,
                request.id.clone(),
                method,
                AgentFault::NotPermitted,
                "This connection has no live session of an enrolled agent.",
            ));
            return self.write_audit(vec![AuditEntry {
                kind: "not_permitted",
                actor: Actor::broker(),
                request_id: None,
                detail: serde_json::json!({
                    "connection": connection.0,
                    "call_id": request.id,
                    "tool": method,
                }),
            }]);
        };
        let tool = match &request.call {
            AgentCall::Cancel(params) => {
                // A list or a release whose entry this drops is cancelled at the end of the step.
                let held = self.held.cancel(connection, &params.call_id).is_some();
                self.outbox.agent.push(AgentReply {
                    connection,
                    frame: Frame::AgentResponse(AgentResponse::Cancel {
                        id: request.id,
                        result: AgentCancelResult { held },
                    }),
                });
                return Ok(());
            }
            call => call
                .tool()
                .ok_or(invariant("every other call names a tool"))?,
        };
        self.activity.record_call(&bound.agent_id, self.now);
        match request.call {
            AgentCall::RequestStatus(arguments) => {
                let found = self.store.read(|r| r.request(&arguments.request_id))?;
                let reply = match found {
                    Some(record) if record.row.request.agent_id == bound.agent_id => {
                        status_reply(connection, request.id, tool, &record.row.request)
                    }
                    _ => error_reply(
                        connection,
                        request.id,
                        tool.as_str(),
                        AgentFault::NotFound,
                        "No request of this agent has that id.",
                    ),
                };
                self.outbox.agent.push(reply);
                Ok(())
            }
            AgentCall::Action(action) => self.propose(connection, &bound, request.id, action),
            // Answered above.
            AgentCall::Hello(_) | AgentCall::Prove(_) | AgentCall::Cancel(_) => Ok(()),
        }
    }

    /// A proposal (5.7 `(new) -> received`, 5.9, D25). The answer to an inserted request is
    /// held until the request settles or `AGENT_ANSWER_HOLD_MS` passes; when the connection
    /// holds the most answers it may, it is answered at once with its status (B.8.2). A repeated
    /// call id and every refusal are answered at once. While the prover is not ready a call
    /// that would create a request is refused `prover_unavailable` and nothing is recorded
    /// (B.10).
    fn propose(
        &mut self,
        connection: ConnectionId,
        bound: &Connection,
        call_id: Id,
        action: Action,
    ) -> Result<(), StoreFault> {
        let tool = action.tool();
        let agent_id = bound.agent_id.clone();
        let existing = self
            .store
            .read(|r| r.request_by_call(&agent_id, &call_id))?;
        if let Some(existing) = existing {
            let reply = if existing.row.action == action {
                status_reply(connection, call_id, tool, &existing.row.request)
            } else {
                error_reply(
                    connection,
                    call_id,
                    tool.as_str(),
                    AgentFault::InvalidParams(InvalidParams {
                        pointer: Text::new("/params").map_err(|_| invariant("a pointer"))?,
                    }),
                    "This call id was used for another action.",
                )
            };
            self.outbox.agent.push(reply);
            return Ok(());
        }
        if !self.prover_ready() {
            self.outbox.agent.push(error_reply(
                connection,
                call_id,
                tool.as_str(),
                AgentFault::ProverUnavailable,
                "The rule checker is not ready. Nothing was recorded. Try again later.",
            ));
            return Ok(());
        }
        let limits = self.settings.limits;
        let now = self.now;
        let scope = scope_of(&action);
        let request = Request {
            request_id: crate::ids::new_id("request"),
            revision: PositiveCount::of(1),
            agent_id: agent_id.clone(),
            tool,
            account_id: crate::service::requests::calendars_of(&action).map(|(a, _)| a),
            received_at: timestamp(now),
            updated_at: timestamp(now),
            request_digest: request_digest_of(&agent_id, &action, scope.as_ref()),
            status: plain(RequestState::Received)?,
        };
        let row = RequestRow {
            request: request.clone(),
            action,
            scope,
            session_id: Some(bound.session_id.clone()),
            call_id: call_id.clone(),
        };
        let request_id = request.request_id.clone();
        let mut meta = self.meta(
            "agent.call",
            Actor::agent(agent_id.clone()),
            Some(&request_id),
            Some(call_id.as_str().to_owned()),
        );
        meta.idempotency = Some((
            IdempotencyScope::AgentCall,
            format!("{}/{}", agent_id.as_str(), call_id.as_str()),
        ));
        let written = self.write(meta, |tx, _| {
            let load = Load::read(&tx.read(), &agent_id, now)?;
            if let Some(refusal) = busy(&limits, &load, now) {
                return Err(TxError::Refused(refusal));
            }
            tx.apply(Mutation::RequestInserted {
                row,
                due_at_ms: Some(now),
            })?;
            let inserted = record_of(tx, &request_id)?.row.request;
            tx.notify(Change::Request(inserted.clone()))?;
            Ok(inserted)
        });
        match written {
            Ok(committed) => {
                self.outbox.notices.extend(committed.notices);
                let held = self.held.hold(HeldAnswer {
                    seq: 0,
                    connection,
                    session_id: bound.session_id.clone(),
                    call_id: call_id.clone(),
                    tool,
                    request_id,
                    deadline_ms: now.saturating_add(AGENT_ANSWER_HOLD_MS),
                });
                if !held {
                    self.outbox.agent.push(status_reply(
                        connection,
                        call_id,
                        tool,
                        &committed.value,
                    ));
                }
                Ok(())
            }
            Err(TxError::Refused(refusal)) => {
                self.busy.count(&agent_id, refusal.limit, now);
                self.outbox.agent.push(error_reply(
                    connection,
                    call_id,
                    tool.as_str(),
                    AgentFault::Busy(refusal),
                    "Too many requests: wait and try again.",
                ));
                Ok(())
            }
            Err(TxError::Fault(fault)) => {
                self.outbox.agent.push(error_reply(
                    connection,
                    call_id,
                    tool.as_str(),
                    AgentFault::Internal,
                    "The broker could not record the request and stopped.",
                ));
                Err(fault)
            }
        }
    }

    /// Creates the seed's agents and accounts that do not exist yet, in one `broker.seed`
    /// commit; a seed with nothing new writes nothing (debug builds; 5.10). A seed agent whose id
    /// has an agents row or an enrollment is skipped.
    ///
    /// A seeded agent counts as approved and holds the calendar list until revoked (V13): each
    /// seed agent with no enrollment that never had the list grant gets it in the same commit,
    /// after the agents and the accounts: a new agent, and an agent of an older store. An agent
    /// whose list grant was revoked never gets it again from the seed (V22).
    #[cfg(debug_assertions)]
    pub(crate) fn seed(&mut self, seed: &crate::broker::Seed) -> Result<(), StoreFault> {
        use fabric_desktop_contracts::owner::GrantOrigin;
        use fabric_storage::Counter;

        use crate::service::{epochs, grants};

        let meta = self.meta("broker.seed", Actor::broker(), None, None);
        self.commit(meta, |tx, cx| {
            for agent in &seed.agents {
                let id = &agent.agent_id;
                // An id the owner added is never seeded: its agents row comes only from its
                // approval.
                if tx.read().agent_view(id)?.is_none() {
                    put_seed_agent(tx, cx, agent)?;
                }
            }
            let mut added = false;
            for account in &seed.accounts {
                if tx.read().account(&account.account_id)?.is_some() {
                    continue;
                }
                let account = fabric_desktop_contracts::owner::Account {
                    revision: PositiveCount::of(1),
                    ..account.clone()
                };
                tx.apply(Mutation::AccountPut {
                    account: account.clone(),
                })?;
                tx.notify(Change::Account(account))?;
                added = true;
            }
            if added {
                epochs::raise(tx, Counter::RevocationEpoch)?;
            }
            // The list grants come last, so each carries the epoch this commit ends with.
            for agent in &seed.agents {
                let id = &agent.agent_id;
                let unlisted = {
                    let r = tx.read();
                    let listed = r
                        .grants_of_agent(id)?
                        .iter()
                        .any(|g| matches!(g.origin, GrantOrigin::Enrollment { .. }));
                    !listed && r.enrollment(id)?.is_none()
                };
                if unlisted {
                    grants::create_enrollment_grant(tx, cx, id)?;
                }
            }
            Ok(())
        })
    }
}

/// Writes a new seed agent's row and its notice (debug builds; 5.10).
#[cfg(debug_assertions)]
fn put_seed_agent(
    tx: &mut fabric_storage::WriteTx<'_>,
    cx: &mut crate::service::Cx<'_>,
    agent: &crate::broker::SeedAgent,
) -> Result<(), StoreFault> {
    use fabric_storage::AgentRow;

    use crate::service::sessions::agent_view;

    tx.apply(Mutation::AgentPut {
        agent: AgentRow {
            agent_id: agent.agent_id.clone(),
            revision: 1,
            registered_name: agent.registered_name.clone(),
            destination: agent.destination.clone(),
            paused: false,
            enrolled_at_ms: cx.now_ms,
        },
    })?;
    let view = agent_view(&tx.read(), cx.activity, &agent.agent_id)?
        .ok_or(invariant("a seeded agent exists"))?;
    tx.notify(Change::Agent(view))?;
    Ok(())
}
