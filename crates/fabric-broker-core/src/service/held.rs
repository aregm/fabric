//! Held answers (B.8): the answer to a call that inserted a request waits in memory until the
//! request settles or its hold passes, then leaves at the end of a step.
//!
//! An entry is valid only while its connection is still bound to the session it was held for
//! and that session is the agent's live one. A step ends with [`Core::wake_held`]: every valid
//! entry whose request settled or whose deadline passed is answered, and every invalid entry is
//! dropped with no reply. Every path that removes a connection drops its entries first, with no
//! reply. No call waits any more for a list or a release whose answer left before its request
//! settled, or whose entry left with no answer: the same end of the step cancels it (BD4).
//! Nothing here is stored: a restart forgets every entry with its connection, and recovery
//! cancels every open list and release except one in `pending_approval`, which keeps its card
//! and is cancelled in the step that approves it (BD5).

use std::collections::{BTreeMap, HashMap};

use fabric_desktop_contracts::Frame;
use fabric_desktop_contracts::RequestState;
use fabric_desktop_contracts::agent::{AgentResponse, RequestStatus, ToolOutcome, ToolResult};
use fabric_desktop_contracts::common::ToolName;
use fabric_desktop_contracts::owner::Request;
use fabric_desktop_contracts::scalar::Id;
use fabric_storage::{Actor, StoreFault};

use crate::ports::{AgentReply, ConnectionId};
use crate::service::Activity;
use crate::service::agent::agent_status;
use crate::service::core::{Connection, Core};
use crate::service::invariant;
use crate::service::pipeline::advance;
use crate::service::reducer::{Event, next};

/// The most answers held on one connection; past it a call is answered at once.
pub(crate) const MAX_HELD_PER_CONNECTION: usize = 16;

/// The answer to one call, held until its request settles or its deadline passes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HeldAnswer {
    /// The order of holding; [`Held::hold`] sets it.
    pub(crate) seq: u64,
    /// The connection the call came on.
    pub(crate) connection: ConnectionId,
    /// The session the connection was bound to: the entry is valid only while it still is.
    pub(crate) session_id: Id,
    /// The call's id, which the answer repeats.
    pub(crate) call_id: Id,
    /// The call's tool.
    pub(crate) tool: ToolName,
    /// The request the call inserted.
    pub(crate) request_id: Id,
    /// When the answer leaves at the latest, on the core clock.
    pub(crate) deadline_ms: i64,
}

impl HeldAnswer {
    /// True while the entry's connection is bound to the session it was held for and that
    /// session is the agent's live one (B.8.1).
    fn valid(&self, connections: &HashMap<ConnectionId, Connection>, activity: &Activity) -> bool {
        connections.get(&self.connection).is_some_and(|c| {
            c.session_id == self.session_id
                && activity
                    .sessions
                    .get(&c.agent_id)
                    .is_some_and(|live| live.session_id == self.session_id)
        })
    }
}

/// True for a tool whose request only a waiting call can use: a list, or a release of a result
/// (`fabric_request_result`). Such a request is cancelled once no call waits for it (BD4).
#[must_use]
pub(crate) fn needs_its_call(tool: ToolName) -> bool {
    matches!(tool, ToolName::CalendarList | ToolName::RequestResult)
}

/// The held answers of this run, in memory only.
#[derive(Default)]
pub(crate) struct Held {
    /// By `seq`.
    answers: BTreeMap<u64, HeldAnswer>,
    next_seq: u64,
    /// The requests of lists and releases whose entry left with no answer, or that were never
    /// held, in that order: the end of the step cancels each (BD4).
    gone: Vec<Id>,
    /// The results released in this step, by releasing request: the release commit hands each
    /// over once it returned, and the wake of the same step takes it for the held answer. Empty
    /// at the end of every wake (B.2 R3).
    pub(crate) released: HashMap<Id, ToolResult>,
}

impl Held {
    /// Holds `answer` and numbers it. False, holding nothing, when its connection already holds
    /// [`MAX_HELD_PER_CONNECTION`] answers; the caller then answers at once, and a list or a
    /// release is kept for the end of the step to cancel.
    pub(crate) fn hold(&mut self, mut answer: HeldAnswer) -> bool {
        let on_connection = self
            .answers
            .values()
            .filter(|a| a.connection == answer.connection)
            .count();
        if on_connection >= MAX_HELD_PER_CONNECTION {
            self.left_unanswered(&answer);
            return false;
        }
        self.next_seq += 1;
        answer.seq = self.next_seq;
        self.answers.insert(answer.seq, answer);
        true
    }

    /// Drops every entry of `connection` with no reply and returns them. A list or a release
    /// among them is kept for the end of the step to cancel.
    pub(crate) fn forget_connection(&mut self, connection: ConnectionId) -> Vec<HeldAnswer> {
        let (dropped, kept): (BTreeMap<_, _>, BTreeMap<_, _>) = std::mem::take(&mut self.answers)
            .into_iter()
            .partition(|(_, a)| a.connection == connection);
        self.answers = kept;
        let dropped: Vec<HeldAnswer> = dropped.into_values().collect();
        for answer in &dropped {
            self.left_unanswered(answer);
        }
        dropped
    }

    /// Drops the entry of `connection` for the call `call_id` with no reply and returns it;
    /// `None` when no such entry is held. A list or a release is kept for the end of the step
    /// to cancel.
    pub(crate) fn cancel(&mut self, connection: ConnectionId, call_id: &Id) -> Option<HeldAnswer> {
        let seq = self
            .answers
            .values()
            .find(|a| a.connection == connection && &a.call_id == call_id)
            .map(|a| a.seq)?;
        let answer = self.answers.remove(&seq)?;
        self.left_unanswered(&answer);
        Some(answer)
    }

    /// Keeps the request of `answer` for the end of the step to cancel when it is a list or a
    /// release.
    fn left_unanswered(&mut self, answer: &HeldAnswer) {
        if needs_its_call(answer.tool) {
            self.gone.push(answer.request_id.clone());
        }
    }

    /// Takes the requests kept for the end of the step to cancel, in the order they left.
    fn take_gone(&mut self) -> Vec<Id> {
        std::mem::take(&mut self.gone)
    }

    /// The entry of the call that still waits for `request_id` at `now_ms` (BD3, B.8.1
    /// `waits_for`): a valid entry for the request whose deadline has not passed. At most one
    /// entry exists for a request, since a repeat is never held.
    pub(crate) fn waiting(
        &self,
        request_id: &Id,
        connections: &HashMap<ConnectionId, Connection>,
        activity: &Activity,
        now_ms: i64,
    ) -> Option<HeldAnswer> {
        self.answers
            .values()
            .find(|a| {
                &a.request_id == request_id
                    && now_ms < a.deadline_ms
                    && a.valid(connections, activity)
            })
            .cloned()
    }

    /// The earliest deadline of an entry, on the core clock.
    pub(crate) fn next_deadline_ms(&self) -> Option<i64> {
        self.answers.values().map(|a| a.deadline_ms).min()
    }

    /// Takes every entry, in `seq` order (quit).
    pub(crate) fn take_all(&mut self) -> Vec<HeldAnswer> {
        std::mem::take(&mut self.answers).into_values().collect()
    }

    /// True when no answer is held and no request waits for the end of the step to be
    /// cancelled.
    pub(crate) fn is_empty(&self) -> bool {
        self.answers.is_empty() && self.gone.is_empty()
    }
}

/// True when a request in `state` settled for its caller: terminal, waiting for the owner's
/// decision or resolution, applied, or with an unknown outcome. A held answer leaves as soon as
/// its request is in one of these states.
#[must_use]
pub(crate) fn settled(state: RequestState) -> bool {
    state.is_terminal()
        || matches!(
            state,
            RequestState::PendingApproval
                | RequestState::Applied
                | RequestState::OutcomeUnknown
                | RequestState::NeedsOwnerResolution
        )
}

/// The answer to a call: the request's status and `result`. Every answer the broker sends for
/// a request is built here, and this is the only function that puts a result in a frame: only
/// [`Core::wake_held`] passes one, the result a release of the same step handed over (B.2 R1).
#[must_use]
pub(crate) fn answer_reply(
    connection: ConnectionId,
    call_id: Id,
    tool: ToolName,
    request: &Request,
    result: Option<ToolResult>,
) -> AgentReply {
    AgentReply {
        connection,
        frame: Frame::AgentResponse(AgentResponse::Result {
            id: call_id,
            method: tool,
            result: ToolOutcome {
                request: RequestStatus {
                    request_id: request.request_id.clone(),
                    updated_at: request.updated_at.clone(),
                    status: agent_status(&request.status),
                },
                result,
            },
        }),
    }
}

impl Core {
    /// Reads the requests of `entries` in one store read, by request id.
    fn held_requests(&self, entries: &[HeldAnswer]) -> Result<HashMap<Id, Request>, StoreFault> {
        self.store.read(|r| {
            let mut requests = HashMap::new();
            for entry in entries {
                let record = r
                    .request(&entry.request_id)?
                    .ok_or(invariant("a held answer's request exists"))?;
                requests.insert(entry.request_id.clone(), record.row.request);
            }
            Ok(requests)
        })
    }

    /// The end of a step (B.8.3, BD4): reads every held request in one store read; in `seq`
    /// order, each valid entry whose request settled or whose deadline passed is answered with
    /// its status and removed, and each invalid entry is removed with no reply. An answer
    /// carries the result its request released in this step, and no other. The results
    /// released in this step are then dropped, so none outlives its step. Then each list or
    /// release answered before its request settled, and each one whose entry left with no
    /// answer in this step, is cancelled, one commit each. The answers carry the state from
    /// before the cancels and reach the outbox, in `seq` order, only once every cancel has
    /// committed: a cancel that faults sends none of them. Runs after every lifecycle move of
    /// the step.
    pub(crate) fn wake_held(&mut self) -> Result<(), StoreFault> {
        let mut released = std::mem::take(&mut self.held.released);
        if self.held.is_empty() {
            return Ok(());
        }
        let entries = self.held.take_all();
        let requests = self.held_requests(&entries)?;
        let now = self.now;
        let mut unsettled = Vec::new();
        let mut answers = Vec::new();
        for entry in entries {
            if !entry.valid(&self.connections, &self.activity) {
                self.held.left_unanswered(&entry);
                continue;
            }
            let request = requests
                .get(&entry.request_id)
                .ok_or(invariant("a held answer's request was read"))?;
            let is_settled = settled(request.status.state());
            if is_settled || now >= entry.deadline_ms {
                if !is_settled && needs_its_call(entry.tool) {
                    unsettled.push(entry.request_id.clone());
                }
                let result = released.remove(&entry.request_id);
                answers.push(answer_reply(
                    entry.connection,
                    entry.call_id,
                    entry.tool,
                    request,
                    result,
                ));
            } else {
                self.held.answers.insert(entry.seq, entry);
            }
        }
        drop(released);
        unsettled.extend(self.held.take_gone());
        for request_id in unsettled {
            self.cancel_call_gone(&request_id)?;
        }
        self.outbox.agent.extend(answers);
        Ok(())
    }

    /// Cancels the list or release `request_id`, for which no call waits any more (BD4): one
    /// `request.advance` commit that moves it by `CallGone` and ends its work in memory, its
    /// proof job in flight included. A request that `CallGone` does not move (it is terminal,
    /// or waits for the owner's card) is left alone and nothing is written.
    fn cancel_call_gone(&mut self, request_id: &Id) -> Result<(), StoreFault> {
        let state = self
            .store
            .read(|r| r.request(request_id))?
            .ok_or(invariant("a cancelled call's request exists"))?
            .row
            .request
            .status
            .state();
        if next(state, Event::CallGone).is_none() {
            return Ok(());
        }
        let meta = self.meta("request.advance", Actor::broker(), Some(request_id), None);
        self.commit(meta, |tx, cx| {
            advance(tx, cx, request_id, Event::CallGone, None, None)?;
            cx.after.end(request_id.clone());
            Ok(())
        })
    }

    /// Takes every held answer still valid, with its request as it is now (quit, B.8.4). The
    /// caller answers them after the quit commit returned, so a fault of that commit answers
    /// nothing.
    pub(crate) fn take_held_for_quit(&mut self) -> Result<Vec<AgentReply>, StoreFault> {
        let entries = self.held.take_all();
        if entries.is_empty() {
            return Ok(Vec::new());
        }
        let requests = self.held_requests(&entries)?;
        let mut replies = Vec::new();
        for entry in entries {
            if !entry.valid(&self.connections, &self.activity) {
                continue;
            }
            let request = requests
                .get(&entry.request_id)
                .ok_or(invariant("a held answer's request was read"))?;
            replies.push(answer_reply(
                entry.connection,
                entry.call_id,
                entry.tool,
                request,
                None,
            ));
        }
        Ok(replies)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(connection: u64, deadline_ms: i64) -> HeldAnswer {
        HeldAnswer {
            seq: 0,
            connection: ConnectionId(connection),
            session_id: Id::new("session-1").unwrap(),
            call_id: Id::new("call-1").unwrap(),
            tool: ToolName::ProposeCreate,
            request_id: Id::new("request-1").unwrap(),
            deadline_ms,
        }
    }

    /// B.8.5: a connection holds at most 16 answers; another connection is not counted.
    #[test]
    fn a_connection_holds_at_most_sixteen_answers() {
        let mut held = Held::default();
        for _ in 0..MAX_HELD_PER_CONNECTION {
            assert!(held.hold(answer(1, 10)));
        }
        assert!(!held.hold(answer(1, 10)));
        assert!(held.hold(answer(2, 10)));
        assert_eq!(held.forget_connection(ConnectionId(1)).len(), 16);
        assert!(held.hold(answer(1, 10)));
    }

    /// B.8.3: the earliest deadline of the entries; none when nothing is held.
    #[test]
    fn the_next_deadline_is_the_earliest() {
        let mut held = Held::default();
        assert_eq!(held.next_deadline_ms(), None);
        assert!(held.hold(answer(1, 30)));
        assert!(held.hold(answer(2, 20)));
        assert_eq!(held.next_deadline_ms(), Some(20));
        let _ = held.forget_connection(ConnectionId(2));
        assert_eq!(held.next_deadline_ms(), Some(30));
        let taken = held.take_all();
        assert_eq!(taken.len(), 1);
        assert!(held.is_empty());
    }

    /// h11. B.2 R5: the answer to `fabric_request_status` carries the request's status and a
    /// null result in each of the 26 states, a completed one included; the bytes of the frame
    /// are checked.
    #[test]
    fn fabric_request_status_never_carries_a_result_in_any_of_26_states() {
        use crate::service::agent::status_reply;
        use fabric_desktop_contracts::canonical;
        use serde_json::json;

        let at = serde_json::to_value(crate::format_timestamp(1_795_190_400_000)).unwrap();
        let mut seen = 0;
        for state in RequestState::ALL {
            let name = state.as_str();
            let (owner, agent) = match state {
                RequestState::PendingApproval => (
                    json!({"state": name, "approval_expires_at": at}),
                    json!({"state": name, "approval_expires_at": at}),
                ),
                RequestState::Blocked => (
                    json!({"state": name, "denial": {"rule": "test_rule",
                           "explanation": "Because.", "proof_id": "proof-1"}}),
                    json!({"state": name, "denial": {"rule": "test_rule",
                           "explanation": "Because."}}),
                ),
                RequestState::TerminalFailure => (
                    json!({"state": name, "failure": {"code": "invalid_arguments",
                           "explanation": "Because."}}),
                    json!({"state": name, "failure_code": "invalid_arguments"}),
                ),
                _ => (json!({"state": name}), json!({"state": name})),
            };
            let request: Request = serde_json::from_value(json!({
                "request_id": "request-1",
                "revision": 3,
                "agent_id": "agent-a",
                "tool": "fabric_calendar_list",
                "account_id": null,
                "received_at": at,
                "updated_at": at,
                "request_digest": format!("sha256:{}", "c".repeat(64)),
                "status": owner
            }))
            .unwrap();
            let reply = status_reply(
                ConnectionId(1),
                Id::new("status-1").unwrap(),
                ToolName::RequestStatus,
                &request,
            );
            let mut line = canonical(&json!({
                "protocol": "fabric-desktop/1",
                "id": "status-1",
                "method": "fabric_request_status",
                "result": {
                    "request": {"request_id": "request-1", "updated_at": at, "status": agent},
                    "result": null
                }
            }));
            line.push('\n');
            assert_eq!(reply.connection, ConnectionId(1));
            assert_eq!(reply.frame.to_line(), line, "{state:?}");
            seen += 1;
        }
        assert_eq!(seen, 26);
    }

    /// 0.5.1: settled holds the terminal states, `pending_approval`, `applied`,
    /// `outcome_unknown` and `needs_owner_resolution`, and no other. The set is written out.
    #[test]
    fn settled_states() {
        let settled_set = [
            RequestState::Blocked,
            RequestState::Undecided,
            RequestState::Denied,
            RequestState::Expired,
            RequestState::Cancelled,
            RequestState::Stale,
            RequestState::Reconciled,
            RequestState::TerminalFailure,
            RequestState::AbsenceConfirmed,
            RequestState::ResolvedAsApplied,
            RequestState::ResolvedAsAbsent,
            RequestState::Completed,
            RequestState::PendingApproval,
            RequestState::Applied,
            RequestState::OutcomeUnknown,
            RequestState::NeedsOwnerResolution,
        ];
        for state in RequestState::ALL {
            assert_eq!(settled(state), settled_set.contains(&state), "{state:?}");
        }
    }
}
