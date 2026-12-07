//! The state machine of the bridge (W06 2.3): calls in flight, their limits, cancellation.
//!
//! `Bridge` does no I/O and has no clock: the process loop hands it events with the time and
//! carries out the effects it returns. One call is one frame out and one answer in; the bridge
//! never polls, retries or keeps a result (A10, A11, A12).

use std::collections::BTreeMap;

use fabric_desktop_contracts::agent::AgentResponse;
use fabric_desktop_contracts::common::ToolName;
use fabric_desktop_contracts::error::{AgentError, AgentFault};
use fabric_desktop_contracts::scalar::{Id, PairingCode};

use crate::broker::frames;
use crate::mcp::jsonrpc::{self, INVALID_REQUEST, RpcId};
use crate::mcp::render::{self, BridgeFault, Rendered};
use crate::mcp::server::{self, Era, Out, Server, ToolCall};
use crate::mcp::tools;

/// Calls in flight at most, waiting calls among them (W06 2.5, 14.2).
pub const MAX_CALLS: usize = 16;
/// How long the bridge waits for the answer to one call (W06 2.5).
pub const ANSWER_LIMIT_MS: u64 = 30_000;
/// How long a call waits for the connection (W06 14.1 B11).
pub const KEY_WAIT_MS: u64 = 20_000;
/// Cancels that wait for their answer at most (W06 14.1 B5).
pub const MAX_CANCELS: usize = 16;
/// How long a waiting cancel is remembered (W06 14.1 B5).
pub const CANCEL_LIMIT_MS: u64 = 30_000;

/// What the loop hands the bridge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// One line from the client, without its line feed.
    McpLine(Vec<u8>),
    /// A line from the client over the 2 MiB bound; its rest was skipped.
    McpLineTooLong,
    /// One line from the broker, without its line feed.
    BrokerFrame(Vec<u8>),
    /// A line from the broker over the frame bound.
    BrokerFrameTooLong,
    /// The broker closed the connection.
    BrokerClosed,
    /// A frame could not be written whole within its limit (W06 2.5); the loop has closed
    /// the connection.
    BrokerWriteFailed,
    /// The outcome of the connection and handshake that `Effect::Connect` asked for, or of a
    /// read of the key that failed.
    Connected(ConnectOutcome),
    /// The key was read and kept (W06 14.2 step 4).
    KeyCame,
    /// Time has passed.
    Tick,
}

/// What the loop is asked to do, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Write this JSON-RPC message, then a line feed, to stdout.
    Stdout(String),
    /// Write this frame line (with its line feed) to the broker.
    SendFrame(String),
    /// Take the next step of W06 14.2. Its outcome comes back as `Event::Connected`, at once
    /// or later; when a read of the key was started or runs, `Event::KeyCame` or
    /// `Event::Connected` comes when it ends.
    Connect,
    /// Drop the connection: its frames can no longer be trusted (W06 2.5).
    Close,
    /// Write this line to stderr. It holds only fixed words, ids, tool names, state names,
    /// error codes and status numbers (A25).
    Log(String),
}

/// How a connection attempt ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnectOutcome {
    /// The handshake ended `approved`: the session has started (W06 14.1 B3: `practice`).
    Approved {
        pairing_code: PairingCode,
        practice: bool,
    },
    /// The handshake ended `pending`; the connection is closed.
    Pending {
        pairing_code: PairingCode,
        practice: bool,
    },
    /// No connection: the error for the waiting calls, the code if a key was had, and a fixed
    /// reason for stderr.
    Refused {
        error: AgentError,
        pairing_code: Option<PairingCode>,
        reason: String,
    },
    /// No connection because of a fault of the bridge itself, with the code if a key was had
    /// and a fixed reason for stderr.
    Fault {
        fault: BridgeFault,
        pairing_code: Option<PairingCode>,
        reason: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Link {
    Down,
    Connecting,
    Up,
}

#[derive(Clone, Debug)]
enum Stage {
    /// Waiting for the connection, with the frame line to send, until `due_ms` (B11).
    Waiting { line: String, due_ms: u64 },
    /// Sent; the answer is due by this time.
    Sent { due_ms: u64 },
}

impl Stage {
    const fn due_ms(&self) -> u64 {
        match self {
            Stage::Waiting { due_ms, .. } | Stage::Sent { due_ms } => *due_ms,
        }
    }
}

#[derive(Clone, Debug)]
struct Call {
    rpc_id: RpcId,
    era: Era,
    tool: ToolName,
    stage: Stage,
}

/// The source of 128-bit random values for call ids.
pub type Ids = Box<dyn FnMut() -> Option<[u8; 16]> + Send>;

/// The bridge's whole state.
pub struct Bridge {
    server: Server,
    calls: BTreeMap<String, Call>,
    link: Link,
    /// Whether the proof of the connection that is up said `practice: true` (B3).
    practice: bool,
    /// The cancels that wait for their answer, by frame id, with the time they are
    /// forgotten (B5).
    cancels: BTreeMap<String, u64>,
    pairing_code: Option<PairingCode>,
    ids: Ids,
}

impl Bridge {
    #[must_use]
    pub fn new(ids: Ids) -> Bridge {
        Bridge {
            server: Server::new(),
            calls: BTreeMap::new(),
            link: Link::Down,
            practice: false,
            cancels: BTreeMap::new(),
            pairing_code: None,
            ids,
        }
    }

    /// The earliest time something is due: a call's answer, a waiting call's 20 s, or a
    /// waiting cancel's 30 s.
    #[must_use]
    pub fn next_deadline(&self) -> Option<u64> {
        self.calls
            .values()
            .map(|c| c.stage.due_ms())
            .chain(self.cancels.values().copied())
            .min()
    }

    /// The number of calls in flight, waiting calls among them.
    #[must_use]
    pub fn calls_in_flight(&self) -> usize {
        self.calls.len()
    }

    /// The number of cancels that wait for their answer.
    #[must_use]
    pub fn cancels_waiting(&self) -> usize {
        self.cancels.len()
    }

    /// Handles one event at time `now_ms` and returns what the loop must do.
    pub fn handle(&mut self, event: Event, now_ms: u64) -> Vec<Effect> {
        let mut out = Vec::new();
        match event {
            Event::McpLine(bytes) => match self.server.handle_line(&bytes) {
                None => {}
                Some(Out::Line(message)) => out.push(stdout(&message)),
                Some(Out::Call(call)) => self.call(call, now_ms, &mut out),
                Some(Out::Cancel(id)) => self.cancel(&id, now_ms, &mut out),
            },
            Event::McpLineTooLong => out.push(stdout(&jsonrpc::error(
                None,
                INVALID_REQUEST,
                "Invalid Request",
                None,
            ))),
            Event::BrokerFrame(bytes) => self.frame(&bytes, &mut out),
            Event::BrokerFrameTooLong => {
                self.drop_connection("broker frame over the bound", &mut out)
            }
            Event::BrokerWriteFailed => {
                self.drop_connection("a write to the broker did not finish", &mut out);
            }
            Event::BrokerClosed => {
                if self.link == Link::Up {
                    out.push(log("the broker closed the connection"));
                    self.down();
                    self.fail_sent(&mut out);
                }
            }
            Event::Connected(outcome) => self.connected(outcome, now_ms, &mut out),
            Event::KeyCame => self.key_came(&mut out),
            Event::Tick => self.expire(now_ms, &mut out),
        }
        out
    }

    /// The link goes down: the practice flag and the waiting cancels go with it.
    fn down(&mut self) {
        self.link = Link::Down;
        self.practice = false;
        self.cancels.clear();
    }

    /// A tool result for the client; while a practice connection is up its first block
    /// begins with the practice sentence (B3).
    fn answer(&self, era: Era, id: &RpcId, rendered: &Rendered) -> Effect {
        if self.link == Link::Up && self.practice {
            stdout(&server::tool_result(era, id, &rendered.clone().practice()))
        } else {
            stdout(&server::tool_result(era, id, rendered))
        }
    }

    fn call(&mut self, call: ToolCall, now_ms: u64, out: &mut Vec<Effect>) {
        let ToolCall {
            id,
            era,
            tool,
            mut arguments,
        } = call;
        if self.calls.len() >= MAX_CALLS {
            out.push(log(&format!(
                "tool {} refused: too many calls",
                tool.as_str()
            )));
            out.push(self.answer(era, &id, &render::too_many_calls()));
            return;
        }
        let Some(random) = (self.ids)() else {
            out.push(log("the random source failed"));
            out.push(self.answer(era, &id, &render::fault(BridgeFault::RandomSource)));
            return;
        };
        let call_id = format!("call-{}", crate::hex(&random));
        tools::fill_nulls(tool, &mut arguments);
        let request = match frames::request(&call_id, tool, arguments) {
            Ok(request) => request,
            Err(refusal) => {
                // The reason can repeat an argument: it goes into the tool result only (A25).
                out.push(log(&format!(
                    "call {call_id} tool {} error invalid_params",
                    tool.as_str()
                )));
                let error = render::invalid_params(&refusal.reason);
                out.push(self.answer(era, &id, &render::error(&error, None)));
                return;
            }
        };
        let line = frames::request_line(&request);
        let waiting = Stage::Waiting {
            line: line.clone(),
            due_ms: now_ms.saturating_add(KEY_WAIT_MS),
        };
        let stage = match self.link {
            Link::Up => {
                out.push(Effect::SendFrame(line));
                Stage::Sent {
                    due_ms: now_ms.saturating_add(ANSWER_LIMIT_MS),
                }
            }
            Link::Down => {
                self.link = Link::Connecting;
                out.push(Effect::Connect);
                waiting
            }
            Link::Connecting => waiting,
        };
        out.push(log(&format!("call {call_id} tool {}", tool.as_str())));
        self.calls.insert(
            call_id,
            Call {
                rpc_id: id,
                era,
                tool,
                stage,
            },
        );
    }

    /// `notifications/cancelled`: the call is removed and gets no response; a late answer
    /// is dropped. A call whose frame was sent is named to the broker with `agent_cancel`,
    /// unless 16 cancels wait or the random source fails (W06 3.9, 14.1 B5).
    fn cancel(&mut self, id: &RpcId, now_ms: u64, out: &mut Vec<Effect>) {
        let found = self
            .calls
            .iter()
            .find(|(_, c)| c.rpc_id == *id)
            .map(|(k, _)| k.clone());
        let Some(call_id) = found else {
            return;
        };
        let Some(call) = self.calls.remove(&call_id) else {
            return;
        };
        out.push(log(&format!("call {call_id} cancelled")));
        if !matches!(call.stage, Stage::Sent { .. }) || self.link != Link::Up {
            return;
        }
        if self.cancels.len() >= MAX_CANCELS {
            out.push(log(&format!(
                "no cancel sent for call {call_id}: 16 cancels wait"
            )));
            return;
        }
        let Some(random) = (self.ids)() else {
            out.push(log(&format!(
                "no cancel sent for call {call_id}: the random source failed"
            )));
            return;
        };
        let cancel_id = format!("cancel-{}", crate::hex(&random));
        let (Ok(frame_id), Ok(named)) = (Id::new(cancel_id.as_str()), Id::new(call_id.as_str()))
        else {
            return;
        };
        out.push(Effect::SendFrame(frames::cancel_line(&frame_id, &named)));
        out.push(log(&format!("cancel {cancel_id} for call {call_id} sent")));
        self.cancels
            .insert(cancel_id, now_ms.saturating_add(CANCEL_LIMIT_MS));
    }

    fn waiting(&self) -> Vec<String> {
        self.calls
            .iter()
            .filter(|(_, c)| matches!(c.stage, Stage::Waiting { .. }))
            .map(|(k, _)| k.clone())
            .collect()
    }

    /// The key was read and kept: the bridge connects if a call waits, else the link is down
    /// again and the next call connects with the key in memory (B11).
    fn key_came(&mut self, out: &mut Vec<Effect>) {
        out.push(log("the key was read"));
        if self.link != Link::Connecting {
            return;
        }
        if self.waiting().is_empty() {
            self.down();
        } else {
            out.push(Effect::Connect);
        }
    }

    fn connected(&mut self, outcome: ConnectOutcome, now_ms: u64, out: &mut Vec<Effect>) {
        let waiting = self.waiting();
        match outcome {
            ConnectOutcome::Approved {
                pairing_code,
                practice,
            } => {
                self.pairing_code = Some(pairing_code);
                self.link = Link::Up;
                self.practice = practice;
                out.push(log(if practice {
                    "connected, practice run"
                } else {
                    "connected"
                }));
                for call_id in waiting {
                    if let Some(call) = self.calls.get_mut(&call_id)
                        && let Stage::Waiting { line, .. } = std::mem::replace(
                            &mut call.stage,
                            Stage::Sent {
                                due_ms: now_ms.saturating_add(ANSWER_LIMIT_MS),
                            },
                        )
                    {
                        out.push(Effect::SendFrame(line));
                    }
                }
            }
            ConnectOutcome::Pending {
                pairing_code,
                practice,
            } => {
                self.down();
                out.push(log("enrollment pending"));
                let mut rendered = render::pending(&pairing_code);
                if practice {
                    rendered = rendered.practice();
                }
                self.pairing_code = Some(pairing_code);
                for call_id in waiting {
                    self.finish(&call_id, &rendered, "error not_permitted", out);
                }
            }
            ConnectOutcome::Refused {
                error,
                pairing_code,
                reason,
            } => {
                self.down();
                if pairing_code.is_some() {
                    self.pairing_code = pairing_code;
                }
                out.push(log(&format!(
                    "no connection: {reason}; {}",
                    error.code().as_str()
                )));
                let rendered = render::handshake_error(&error, self.pairing_code.as_ref());
                let note = format!("error {}", error.code().as_str());
                for call_id in waiting {
                    self.finish(&call_id, &rendered, &note, out);
                }
            }
            ConnectOutcome::Fault {
                fault,
                pairing_code,
                reason,
            } => {
                self.down();
                if pairing_code.is_some() {
                    self.pairing_code = pairing_code;
                }
                out.push(log(&format!("no connection: {reason}; internal")));
                let rendered = render::fault(fault);
                for call_id in waiting {
                    self.finish(&call_id, &rendered, "error internal", out);
                }
            }
        }
    }

    fn frame(&mut self, bytes: &[u8], out: &mut Vec<Effect>) {
        let response = match frames::response(bytes) {
            Ok(response) => response,
            Err(refusal) => {
                let reason = format!("broker frame refused: {}", refusal.code.as_str());
                self.drop_connection(&reason, out);
                return;
            }
        };
        match &response {
            // A handshake answer after the handshake is not a frame the bridge can trust.
            AgentResponse::Hello { .. } | AgentResponse::Prove { .. } => {
                self.drop_connection("broker frame refused: a handshake answer", out);
            }
            // The answer to a cancel is written to stderr and shown to nobody; one for no
            // cancel waiting is dropped and never ends the connection (B5).
            AgentResponse::Cancel { id, result } => {
                if self.cancels.remove(id.as_str()).is_some() {
                    out.push(log(&format!(
                        "cancel {} answered held {}",
                        id.as_str(),
                        result.held
                    )));
                } else {
                    out.push(log("a cancel answer for no cancel waiting was dropped"));
                }
            }
            AgentResponse::Error {
                id: Some(id),
                error,
                ..
            } if self.cancels.contains_key(id.as_str()) => {
                self.cancels.remove(id.as_str());
                out.push(log(&format!(
                    "cancel {} answered error {}",
                    id.as_str(),
                    error.code().as_str()
                )));
            }
            AgentResponse::Error {
                id: None, error, ..
            } => {
                out.push(log(&format!(
                    "a broker error without an id was dropped: {}",
                    error.code().as_str()
                )));
            }
            AgentResponse::Result { id, .. } | AgentResponse::Error { id: Some(id), .. } => {
                let call_id = id.as_str();
                let tool = match self.calls.get(call_id) {
                    Some(call) if matches!(call.stage, Stage::Sent { .. }) => call.tool,
                    _ => {
                        out.push(log("an answer for no call in flight was dropped"));
                        return;
                    }
                };
                let (rendered, note) = match &response {
                    AgentResponse::Result { result, .. } => (
                        render::outcome(result, tool),
                        format!("state {}", result.request.status.state().as_str()),
                    ),
                    AgentResponse::Error { error, .. } => (
                        render::error(error, self.pairing_code.as_ref()),
                        format!("error {}", error.code().as_str()),
                    ),
                    _ => return,
                };
                self.finish(call_id, &rendered, &note, out);
            }
        }
    }

    /// Answers and removes one call.
    fn finish(&mut self, call_id: &str, rendered: &Rendered, note: &str, out: &mut Vec<Effect>) {
        if let Some(call) = self.calls.remove(call_id) {
            out.push(log(&format!(
                "call {call_id} tool {} {note}",
                call.tool.as_str()
            )));
            out.push(self.answer(call.era, &call.rpc_id, rendered));
        }
    }

    fn drop_connection(&mut self, reason: &str, out: &mut Vec<Effect>) {
        out.push(log(reason));
        if self.link == Link::Up {
            out.push(Effect::Close);
            self.down();
            self.fail_sent(out);
        }
    }

    /// Every sent call is answered `broker_not_running`: its connection ended. The link is
    /// down by now, so no answer carries the practice sentence (B3).
    fn fail_sent(&mut self, out: &mut Vec<Effect>) {
        let error = render::bridge_error(
            AgentFault::BrokerNotRunning,
            "The connection to Fabric Calendar ended.",
        );
        let rendered = render::error(&error, self.pairing_code.as_ref());
        let sent: Vec<String> = self
            .calls
            .iter()
            .filter(|(_, c)| matches!(c.stage, Stage::Sent { .. }))
            .map(|(k, _)| k.clone())
            .collect();
        for call_id in sent {
            self.finish(&call_id, &rendered, "error broker_not_running", out);
        }
    }

    /// A call whose answer is overdue is an `internal` tool error; the connection and the
    /// other calls stay (W06 2.5). A call that waited 20 s for the connection is answered
    /// `KeyWait`; the link stays connecting (B11). A cancel waiting 30 s is forgotten (B5).
    fn expire(&mut self, now_ms: u64, out: &mut Vec<Effect>) {
        let overdue: Vec<(String, bool)> = self
            .calls
            .iter()
            .filter(|(_, c)| c.stage.due_ms() <= now_ms)
            .map(|(k, c)| (k.clone(), matches!(c.stage, Stage::Sent { .. })))
            .collect();
        let error = render::bridge_error(
            AgentFault::Internal,
            "Fabric Calendar did not answer within 30 seconds.",
        );
        let no_answer = render::error(&error, None);
        let key_wait = render::fault(BridgeFault::KeyWait);
        for (call_id, sent) in overdue {
            if sent {
                self.finish(&call_id, &no_answer, "error internal (no answer)", out);
            } else {
                self.finish(&call_id, &key_wait, "error internal (key wait)", out);
            }
        }
        let forgotten: Vec<String> = self
            .cancels
            .iter()
            .filter(|(_, due)| **due <= now_ms)
            .map(|(k, _)| k.clone())
            .collect();
        for cancel_id in forgotten {
            self.cancels.remove(&cancel_id);
            out.push(log(&format!("cancel {cancel_id} forgotten")));
        }
    }
}

fn stdout(message: &serde_json::Value) -> Effect {
    Effect::Stdout(jsonrpc::to_line(message))
}

fn log(text: &str) -> Effect {
    Effect::Log(format!("{}: {text}", crate::NAME))
}

/// The bridge's error when no connection can be had: no socket, nothing listening, or no key
/// store on this system.
#[must_use]
pub fn not_running(reason: &str) -> ConnectOutcome {
    ConnectOutcome::Refused {
        error: render::bridge_error(
            AgentFault::BrokerNotRunning,
            "Fabric Calendar is not running.",
        ),
        pairing_code: None,
        reason: reason.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fabric_desktop_contracts::{Entry, Frame, decode};
    use serde_json::{Value, json};

    const MARKER: &str = "MARKER-b09";
    const CODE: &str = "AB12-CD34-EF56";

    fn code() -> PairingCode {
        PairingCode::new(CODE).unwrap()
    }

    fn approved(practice: bool) -> Event {
        Event::Connected(ConnectOutcome::Approved {
            pairing_code: code(),
            practice,
        })
    }

    fn cancel_of(id: i64) -> Event {
        let cancel = json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": id}});
        Event::McpLine(cancel.to_string().into_bytes())
    }

    fn logs_of(effects: &[Effect]) -> Vec<String> {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::Log(l) => Some(l.clone()),
                _ => None,
            })
            .collect()
    }

    fn bridge() -> Bridge {
        let mut n = 0u8;
        Bridge::new(Box::new(move || {
            n = n.wrapping_add(1);
            Some([n; 16])
        }))
    }

    fn call_line(id: Value, tool: &str, arguments: Value) -> Event {
        let message = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {
                "name": tool,
                "arguments": arguments,
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientCapabilities": {},
                },
            },
        });
        Event::McpLine(message.to_string().into_bytes())
    }

    fn status_call(id: i64) -> Event {
        call_line(
            json!(id),
            "fabric_request_status",
            json!({"request_id": "req-1"}),
        )
    }

    fn stdout_of(effects: &[Effect]) -> Vec<Value> {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::Stdout(l) => Some(serde_json::from_str(l).unwrap()),
                _ => None,
            })
            .collect()
    }

    fn frames_of(effects: &[Effect]) -> Vec<String> {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::SendFrame(l) => Some(l.clone()),
                _ => None,
            })
            .collect()
    }

    fn frame_id(line: &str) -> String {
        match decode(Entry::AgentRequest, line.trim_end().as_bytes()).unwrap() {
            Frame::AgentRequest(r) => r.id.as_str().to_owned(),
            _ => unreachable!(),
        }
    }

    /// A bridge with an approved connection.
    fn connected() -> Bridge {
        let mut b = bridge();
        b.link = Link::Up;
        b.pairing_code = Some(code());
        b
    }

    fn outcome_frame(id: &str, state: &str, result: Value) -> Event {
        Event::BrokerFrame(
            json!({
                "protocol": "fabric-desktop/1",
                "id": id,
                "method": "fabric_request_status",
                "result": {
                    "request": {
                        "request_id": "req-1",
                        "updated_at": "2026-11-20T15:00:00.000Z",
                        "status": {"state": state},
                    },
                    "result": result,
                },
            })
            .to_string()
            .into_bytes(),
        )
    }

    fn text(answer: &Value, block: usize) -> String {
        answer["result"]["content"][block]["text"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    // b01: arguments the contract refuses never reach the broker; the answer is
    // invalid_params with the pointer /params.
    #[test]
    fn b01_refused_arguments() {
        let mut b = connected();
        let effects = b.handle(
            call_line(
                json!(1),
                "fabric_calendar_propose_create",
                json!({"account_id": "a", "calendar_id": "c", "task": "t", "event": {"title": ""}}),
            ),
            0,
        );
        assert!(frames_of(&effects).is_empty());
        assert!(!effects.contains(&Effect::Connect));
        let out = stdout_of(&effects);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["result"]["isError"], json!(true));
        let error: Value = serde_json::from_str(&text(&out[0], 1)).unwrap();
        assert_eq!(error["error"]["code"], json!("invalid_params"));
        assert_eq!(error["error"]["detail"], json!({"pointer": "/params"}));
        // The reason is never on stderr: the call's only log line is fixed words, its id,
        // the tool's name and the error code.
        let logs: Vec<&str> = effects
            .iter()
            .filter_map(|e| match e {
                Effect::Log(l) => Some(l.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            logs,
            vec![format!(
                "fabric-mcp-bridge: call call-{} tool fabric_calendar_propose_create error invalid_params",
                "01".repeat(16)
            )]
        );
        assert_eq!(b.calls_in_flight(), 0);
    }

    // b02: an unknown tool name, an owner method's name among them, gets -32602 and sends
    // nothing.
    #[test]
    fn b02_unknown_tool() {
        let mut b = connected();
        for name in [
            "approve_request",
            "hello",
            "fabric_calendar_delete",
            "subscribe",
        ] {
            let effects = b.handle(call_line(json!(name), name, json!({})), 0);
            assert!(frames_of(&effects).is_empty());
            let out = stdout_of(&effects);
            assert_eq!(out[0]["error"]["code"], json!(-32602), "{name}");
            assert_eq!(out[0]["id"], json!(name));
        }
        // Arguments that are not an object.
        let effects = b.handle(call_line(json!(9), "fabric_calendar_list", json!([1])), 0);
        assert_eq!(stdout_of(&effects)[0]["error"]["code"], json!(-32602));
    }

    // b03: a call is answered by the one broker answer with its id; no other frame is sent
    // for it (A10, A11).
    #[test]
    fn b03_one_frame_one_answer() {
        let mut b = bridge();
        let first = b.handle(status_call(1), 0);
        assert_eq!(
            first
                .iter()
                .filter(|e| matches!(e, Effect::Connect))
                .count(),
            1
        );
        assert!(frames_of(&first).is_empty());
        let sent = b.handle(approved(false), 10);
        let lines = frames_of(&sent);
        assert_eq!(lines.len(), 1);
        let id = frame_id(&lines[0]);
        assert!(id.starts_with("call-") && id.len() == 5 + 32);
        let answered = b.handle(outcome_frame(&id, "pending_approval_x", Value::Null), 20);
        // A frame that is not the contract's drops the connection instead.
        assert!(answered.contains(&Effect::Close));
        let mut b = connected();
        let sent = b.handle(status_call(2), 0);
        let id = frame_id(&frames_of(&sent)[0]);
        let answered = b.handle(outcome_frame(&id, "queued", Value::Null), 5);
        assert!(frames_of(&answered).is_empty());
        let out = stdout_of(&answered);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["id"], json!(2));
        assert_eq!(out[0]["result"]["isError"], json!(false));
        assert!(text(&out[0], 0).contains("still working"));
        // Nothing more happens for it: no poll, no retry.
        assert!(b.handle(Event::Tick, 60_000).is_empty());
        assert_eq!(b.calls_in_flight(), 0);
    }

    // b04: after 30 s without an answer that call alone is the tool error of 3.7; the
    // connection and the other calls stay.
    #[test]
    fn b04_answer_limit() {
        let mut b = connected();
        let first = frame_id(&frames_of(&b.handle(status_call(1), 0))[0]);
        let second = frame_id(&frames_of(&b.handle(status_call(2), 10_000))[0]);
        assert_eq!(b.next_deadline(), Some(30_000));
        assert!(b.handle(Event::Tick, 29_999).is_empty());
        let effects = b.handle(Event::Tick, 30_000);
        assert!(!effects.contains(&Effect::Close));
        let out = stdout_of(&effects);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["id"], json!(1));
        assert_eq!(out[0]["result"]["isError"], json!(true));
        assert!(text(&out[0], 1).contains("\"internal\""));
        assert_eq!(b.link, Link::Up);
        // The late answer of the first is dropped; the second is still answered.
        assert!(
            stdout_of(&b.handle(outcome_frame(&first, "queued", Value::Null), 31_000)).is_empty()
        );
        let out = stdout_of(&b.handle(outcome_frame(&second, "queued", Value::Null), 31_000));
        assert_eq!(out[0]["id"], json!(2));
    }

    // b05: a cancelled call gets no response, and its late answer is dropped. (Since phase
    // 2 the cancel of a sent call also reaches the broker: b12.)
    #[test]
    fn b05_cancel() {
        let mut b = connected();
        let id = frame_id(&frames_of(&b.handle(status_call(7), 0))[0]);
        let effects = b.handle(cancel_of(7), 1);
        assert!(stdout_of(&effects).is_empty());
        assert_eq!(frames_of(&effects).len(), 1, "only the agent_cancel");
        assert_eq!(b.calls_in_flight(), 0);
        assert!(stdout_of(&b.handle(outcome_frame(&id, "queued", Value::Null), 2)).is_empty());
        // A call cancelled while waiting for the connection is not sent.
        let mut b = bridge();
        b.handle(status_call(8), 0);
        b.handle(cancel_of(8), 1);
        let effects = b.handle(approved(false), 2);
        assert!(frames_of(&effects).is_empty());
        assert!(stdout_of(&effects).is_empty());
    }

    // b06: a closed connection answers the calls in flight; the next call connects again.
    #[test]
    fn b06_closed_connection() {
        let mut b = connected();
        b.handle(status_call(1), 0);
        b.handle(status_call(2), 0);
        let effects = b.handle(Event::BrokerClosed, 5);
        let out = stdout_of(&effects);
        assert_eq!(out.len(), 2);
        for a in &out {
            assert!(text(a, 1).contains("broker_not_running"));
        }
        assert_eq!(b.calls_in_flight(), 0);
        let effects = b.handle(status_call(3), 6);
        assert!(effects.contains(&Effect::Connect));
        // A pending handshake answers with the pairing code.
        let effects = b.handle(
            Event::Connected(ConnectOutcome::Pending {
                pairing_code: code(),
                practice: false,
            }),
            7,
        );
        let out = stdout_of(&effects);
        assert!(text(&out[0], 0).contains(CODE));
        assert!(text(&out[0], 1).contains("not_permitted"));
        // A refused connection answers broker_not_running, and the next call tries again.
        b.handle(status_call(4), 8);
        let out = stdout_of(&b.handle(Event::Connected(not_running("test")), 9));
        assert!(text(&out[0], 1).contains("broker_not_running"));
        assert!(b.handle(status_call(5), 10).contains(&Effect::Connect));
        // A write that did not finish drops the connection the same way.
        let mut b = connected();
        b.handle(status_call(1), 0);
        let effects = b.handle(Event::BrokerWriteFailed, 1);
        assert!(effects.contains(&Effect::Close));
        let out = stdout_of(&effects);
        assert_eq!(out.len(), 1);
        assert!(text(&out[0], 1).contains("broker_not_running"));
        assert!(b.handle(status_call(2), 2).contains(&Effect::Connect));
        // A fault of the bridge answers with its own wording.
        let effects = b.handle(
            Event::Connected(ConnectOutcome::Fault {
                fault: BridgeFault::Key,
                pairing_code: None,
                reason: "test".to_owned(),
            }),
            3,
        );
        let out = stdout_of(&effects);
        assert_eq!(text(&out[0], 0), BridgeFault::Key.guidance());
        // An oversized frame drops the connection.
        let mut b = connected();
        b.handle(status_call(1), 0);
        let effects = b.handle(Event::BrokerFrameTooLong, 1);
        assert!(effects.contains(&Effect::Close));
        assert_eq!(stdout_of(&effects).len(), 1);
    }

    // b07: answers that come out of order reach their own calls.
    #[test]
    fn b07_out_of_order() {
        let mut b = connected();
        let a = frame_id(&frames_of(&b.handle(status_call(1), 0))[0]);
        let c = frame_id(&frames_of(&b.handle(status_call(2), 0))[0]);
        let out = stdout_of(&b.handle(outcome_frame(&c, "denied", Value::Null), 1));
        assert_eq!(out[0]["id"], json!(2));
        assert!(text(&out[0], 0).contains("denied"));
        let out = stdout_of(&b.handle(outcome_frame(&a, "applied", Value::Null), 2));
        assert_eq!(out[0]["id"], json!(1));
        assert!(text(&out[0], 0).contains("applied"));
    }

    // b08: the seventeenth call in flight is a tool error.
    #[test]
    fn b08_seventeenth_call() {
        let mut b = connected();
        for i in 0..16 {
            assert_eq!(frames_of(&b.handle(status_call(i), 0)).len(), 1);
        }
        let effects = b.handle(status_call(16), 0);
        assert!(frames_of(&effects).is_empty());
        let out = stdout_of(&effects);
        assert_eq!(out[0]["id"], json!(16));
        assert_eq!(out[0]["result"]["isError"], json!(true));
        assert!(text(&out[0], 0).contains("Too many calls"));
        assert_eq!(b.calls_in_flight(), 16);
    }

    // b09: a result shown in one call's answer appears in no later answer (A12).
    #[test]
    fn b09_no_cache() {
        let mut b = connected();
        let id = frame_id(&frames_of(&b.handle(status_call(1), 0))[0]);
        let result = json!({
            "kind": "calendars",
            "accounts": [{"account_id": "acc", "calendars": [{
                "calendar_id": "cal",
                "name": MARKER,
                "access": "owner",
                "agent_drafts": false,
            }]}],
        });
        let out = stdout_of(&b.handle(outcome_frame(&id, "reconciled", result), 1));
        assert!(text(&out[0], 1).contains(MARKER));
        let id = frame_id(&frames_of(&b.handle(status_call(2), 2))[0]);
        let later = b.handle(outcome_frame(&id, "reconciled", Value::Null), 3);
        for e in &later {
            let s = format!("{e:?}");
            assert!(!s.contains(MARKER));
        }
        // A broker that closes, and a call that times out, show nothing of it either.
        b.handle(status_call(3), 4);
        for e in b.handle(Event::BrokerClosed, 5) {
            assert!(!format!("{e:?}").contains(MARKER));
        }
    }

    // b11: a call that waits for the connection has its 20 s in next_deadline; at 20 s it is
    // answered KeyWait; the link stays connecting and no second connect is asked for; a later
    // outcome brings the link up; sixteen waiting calls are the bound and the seventeenth is
    // refused.
    #[test]
    fn b11_key_wait() {
        // A handshake that was running when the 20 s ended: its approved outcome at 21 s
        // sends the call to the broker, and the call is not answered KeyWait (W06 14.2).
        let mut b = bridge();
        assert!(b.handle(status_call(1), 0).contains(&Effect::Connect));
        let up = b.handle(approved(false), 21_000);
        assert_eq!(frames_of(&up).len(), 1);
        assert!(stdout_of(&up).is_empty());
        assert_eq!(b.next_deadline(), Some(51_000));
        assert!(stdout_of(&b.handle(Event::Tick, 21_001)).is_empty());
        assert_eq!(b.calls_in_flight(), 1);

        let mut b = bridge();
        let first = b.handle(status_call(1), 1_000);
        assert!(first.contains(&Effect::Connect));
        // The dialer started a read: no outcome comes now.
        assert_eq!(b.next_deadline(), Some(21_000));
        assert!(stdout_of(&b.handle(Event::Tick, 20_999)).is_empty());
        let effects = b.handle(Event::Tick, 21_000);
        let out = stdout_of(&effects);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["id"], json!(1));
        assert_eq!(out[0]["result"]["isError"], json!(true));
        assert_eq!(text(&out[0], 0), BridgeFault::KeyWait.guidance());
        assert!(text(&out[0], 1).contains("\"internal\""));
        assert!(!effects.contains(&Effect::Connect));
        assert_eq!(b.calls_in_flight(), 0);
        assert_eq!(b.next_deadline(), None);
        // The link stays connecting: a later call waits and asks for no second connect.
        let later = b.handle(status_call(2), 25_000);
        assert!(!later.contains(&Effect::Connect));
        assert!(frames_of(&later).is_empty());
        assert_eq!(b.next_deadline(), Some(45_000));
        // The key comes and a call waits: the bridge connects.
        let came = b.handle(Event::KeyCame, 26_000);
        assert!(came.contains(&Effect::Connect));
        // A later outcome brings the link up and sends the waiting call.
        let up = b.handle(approved(false), 26_001);
        assert_eq!(frames_of(&up).len(), 1);
        assert_eq!(b.next_deadline(), Some(56_001));
        assert_eq!(b.link, Link::Up);
        // A key that comes when no call waits starts no connection; the link is down again.
        let mut b = bridge();
        b.handle(status_call(1), 0);
        b.handle(Event::Tick, 20_000);
        let came = b.handle(Event::KeyCame, 20_001);
        assert!(!came.contains(&Effect::Connect));
        assert_eq!(b.link, Link::Down);
        assert!(b.handle(status_call(2), 20_002).contains(&Effect::Connect));
        // A read that failed answers the waiting calls with its fault.
        let failed = b.handle(
            Event::Connected(ConnectOutcome::Fault {
                fault: BridgeFault::KeyLocked,
                pairing_code: None,
                reason: "the keychain cannot ask the owner now (status -25308)".to_owned(),
            }),
            20_003,
        );
        assert_eq!(
            text(&stdout_of(&failed)[0], 0),
            BridgeFault::KeyLocked.guidance()
        );
        assert!(
            logs_of(&failed).contains(&"fabric-mcp-bridge: no connection: the keychain cannot ask the owner now (status -25308); internal".to_owned())
        );
        // Sixteen waiting calls are the bound; the seventeenth is refused.
        let mut b = bridge();
        for i in 0..16 {
            let effects = b.handle(status_call(i), 0);
            assert_eq!(effects.contains(&Effect::Connect), i == 0);
            assert!(stdout_of(&effects).is_empty());
        }
        let effects = b.handle(status_call(16), 0);
        let out = stdout_of(&effects);
        assert_eq!(out[0]["id"], json!(16));
        assert!(text(&out[0], 0).contains("Too many calls"));
        assert_eq!(b.calls_in_flight(), 16);
        // At 20 s all sixteen are answered KeyWait.
        assert_eq!(stdout_of(&b.handle(Event::Tick, 20_000)).len(), 16);
    }

    fn cancel_frame(effects: &[Effect]) -> (String, String) {
        let lines = frames_of(effects);
        assert_eq!(lines.len(), 1);
        match decode(Entry::AgentRequest, lines[0].trim_end().as_bytes()).unwrap() {
            Frame::AgentRequest(r) => match r.call {
                fabric_desktop_contracts::agent::AgentCall::Cancel(p) => {
                    (r.id.as_str().to_owned(), p.call_id.as_str().to_owned())
                }
                other => panic!("not a cancel: {other:?}"),
            },
            _ => unreachable!(),
        }
    }

    fn error_frame(id: &str, method: &str, code: &str) -> Event {
        let c = fabric_desktop_contracts::error::ErrorCode::from_name(code).unwrap();
        let frame = json!({"protocol": "fabric-desktop/1", "id": id, "method": method,
            "error": {"code": code, "message": "m", "retryable": c.retryable(),
                      "recovery": c.recovery().as_str(), "correlation_id": null, "detail": null}});
        Event::BrokerFrame(frame.to_string().into_bytes())
    }

    fn cancel_answer(id: &str, held: bool) -> Event {
        Event::BrokerFrame(
            json!({"protocol": "fabric-desktop/1", "id": id, "method": "agent_cancel", "result": {"held": held}})
                .to_string()
                .into_bytes(),
        )
    }

    // b12: a cancelled sent call sends agent_cancel with that call's id; {held: true},
    // {held: false} and an error are logged and answer nobody; a cancel answer with an unknown
    // id is dropped and the connection stays; one that comes after its cancel was forgotten is
    // dropped and the connection stays; a cancelled waiting call sends nothing; the
    // seventeenth waiting cancel is not sent; waiting cancels are forgotten when the
    // connection ends, and their 30 s are in next_deadline.
    #[test]
    fn b12_agent_cancel() {
        let mut b = connected();
        let call = frame_id(&frames_of(&b.handle(status_call(1), 0))[0]);
        let effects = b.handle(cancel_of(1), 1_000);
        assert!(stdout_of(&effects).is_empty());
        let (cancel_id, named) = cancel_frame(&effects);
        assert_eq!(named, call);
        assert!(cancel_id.starts_with("cancel-") && cancel_id.len() == 7 + 32);
        assert_ne!(cancel_id, call);
        assert_eq!(b.cancels_waiting(), 1);
        // Its 30 s are in next_deadline.
        assert_eq!(b.next_deadline(), Some(31_000));
        // {held: true} is logged and answers nobody.
        let effects = b.handle(cancel_answer(&cancel_id, true), 1_001);
        assert!(stdout_of(&effects).is_empty());
        assert!(!effects.contains(&Effect::Close));
        assert_eq!(
            logs_of(&effects),
            vec![format!(
                "fabric-mcp-bridge: cancel {cancel_id} answered held true"
            )]
        );
        assert_eq!(b.cancels_waiting(), 0);
        // {held: false} and an error.
        b.handle(status_call(2), 2_000);
        let (second, _) = cancel_frame(&b.handle(cancel_of(2), 2_001));
        let effects = b.handle(cancel_answer(&second, false), 2_002);
        assert!(stdout_of(&effects).is_empty());
        assert!(logs_of(&effects)[0].ends_with("held false"));
        b.handle(status_call(3), 3_000);
        let (third, _) = cancel_frame(&b.handle(cancel_of(3), 3_001));
        let effects = b.handle(error_frame(&third, "agent_cancel", "not_permitted"), 3_002);
        assert!(stdout_of(&effects).is_empty());
        assert!(!effects.contains(&Effect::Close));
        assert_eq!(
            logs_of(&effects),
            vec![format!(
                "fabric-mcp-bridge: cancel {third} answered error not_permitted"
            )]
        );
        // A cancel answer with an unknown id is dropped and the connection stays.
        let effects = b.handle(
            cancel_answer(&format!("cancel-{}", "f".repeat(32)), true),
            4_000,
        );
        assert!(!effects.contains(&Effect::Close));
        assert!(stdout_of(&effects).is_empty());
        assert_eq!(b.link, Link::Up);
        // One that comes after its cancel was forgotten is dropped and the connection stays.
        b.handle(status_call(4), 5_000);
        let (late, _) = cancel_frame(&b.handle(cancel_of(4), 5_000));
        assert_eq!(b.next_deadline(), Some(35_000));
        let forgotten = b.handle(Event::Tick, 35_000);
        assert_eq!(
            logs_of(&forgotten),
            vec![format!("fabric-mcp-bridge: cancel {late} forgotten")]
        );
        assert_eq!(b.cancels_waiting(), 0);
        let effects = b.handle(cancel_answer(&late, true), 36_000);
        assert!(!effects.contains(&Effect::Close));
        assert_eq!(b.link, Link::Up);
        assert_eq!(frames_of(&b.handle(status_call(5), 36_001)).len(), 1);
        // A cancelled waiting call sends nothing.
        let mut w = bridge();
        w.handle(status_call(1), 0);
        let effects = w.handle(cancel_of(1), 1);
        assert!(frames_of(&effects).is_empty());
        assert_eq!(w.cancels_waiting(), 0);
        // The seventeenth waiting cancel is not sent.
        let mut b = connected();
        for i in 0..16 {
            b.handle(status_call(i), 0);
            assert_eq!(frames_of(&b.handle(cancel_of(i), 1)).len(), 1);
        }
        assert_eq!(b.cancels_waiting(), 16);
        b.handle(status_call(16), 2);
        let effects = b.handle(cancel_of(16), 3);
        assert!(frames_of(&effects).is_empty());
        assert!(stdout_of(&effects).is_empty());
        assert!(
            logs_of(&effects)
                .iter()
                .any(|l| l.ends_with(": 16 cancels wait"))
        );
        assert_eq!(b.calls_in_flight(), 0);
        // A random source that fails sends no cancel either.
        let mut n = 0;
        let mut b = Bridge::new(Box::new(move || {
            n += 1;
            (n == 1).then_some([1; 16])
        }));
        b.link = Link::Up;
        b.handle(status_call(1), 0);
        let effects = b.handle(cancel_of(1), 1);
        assert!(frames_of(&effects).is_empty());
        assert_eq!(b.calls_in_flight(), 0);
        // Waiting cancels are forgotten when the connection ends.
        let mut b = connected();
        b.handle(status_call(1), 0);
        b.handle(cancel_of(1), 1);
        assert_eq!(b.next_deadline(), Some(30_001));
        b.handle(Event::BrokerClosed, 2);
        assert_eq!(b.cancels_waiting(), 0);
        assert_eq!(b.next_deadline(), None);
        let mut b = connected();
        b.handle(status_call(1), 0);
        b.handle(cancel_of(1), 1);
        b.handle(Event::BrokerFrameTooLong, 2);
        assert_eq!(b.cancels_waiting(), 0);
    }

    // b13: practice: the first block begins with the sentence while the connection is up, on
    // the pending answer too, and not on the answers given when the connection ended.
    #[test]
    fn b13_practice() {
        let sentence = format!("{} ", render::PRACTICE);
        let mut b = bridge();
        b.handle(status_call(1), 0);
        let up = b.handle(approved(true), 1);
        let id = frame_id(&frames_of(&up)[0]);
        let out = stdout_of(&b.handle(outcome_frame(&id, "queued", Value::Null), 2));
        assert!(
            text(&out[0], 0).starts_with(&sentence),
            "{}",
            text(&out[0], 0)
        );
        assert!(text(&out[0], 0).ends_with("Do not repeat the call."));
        // Every result while it is up: an error, the bridge's own refusal, the 30 s.
        let id = frame_id(&frames_of(&b.handle(status_call(2), 3))[0]);
        let out = stdout_of(&b.handle(error_frame(&id, "fabric_request_status", "not_found"), 4));
        assert!(text(&out[0], 0).starts_with(&sentence));
        let out = stdout_of(&b.handle(
            call_line(json!(3), "fabric_calendar_list", json!({"task": 1})),
            5,
        ));
        assert!(text(&out[0], 0).starts_with(&sentence));
        b.handle(status_call(4), 10);
        let out = stdout_of(&b.handle(Event::Tick, 30_010));
        assert!(text(&out[0], 0).starts_with(&sentence));
        // Not on the answers given when the connection ended.
        b.handle(status_call(5), 31_000);
        b.handle(status_call(6), 31_000);
        let out = stdout_of(&b.handle(Event::BrokerClosed, 31_001));
        assert_eq!(out.len(), 2);
        for a in &out {
            assert!(!text(a, 0).contains("Practice run"));
            assert!(text(a, 1).contains("broker_not_running"));
        }
        // The flag went with the link: a connection with practice: false has no sentence.
        b.handle(status_call(7), 31_002);
        let up = b.handle(approved(false), 31_003);
        let id = frame_id(&frames_of(&up)[0]);
        let out = stdout_of(&b.handle(outcome_frame(&id, "queued", Value::Null), 31_004));
        assert!(!text(&out[0], 0).contains("Practice run"));
        // The pending answer of a practice proof begins with it; without practice it does not.
        for practice in [true, false] {
            let mut b = bridge();
            b.handle(status_call(1), 0);
            let out = stdout_of(&b.handle(
                Event::Connected(ConnectOutcome::Pending {
                    pairing_code: code(),
                    practice,
                }),
                1,
            ));
            let first = text(&out[0], 0);
            assert_eq!(first.starts_with(&sentence), practice, "{first}");
            assert!(first.ends_with(&render::pending(&code()).guidance));
            // An answer made while no connection is up has no sentence.
            b.handle(status_call(2), 2);
            let out = stdout_of(&b.handle(Event::Connected(not_running("test")), 3));
            assert!(!text(&out[0], 0).contains("Practice run"));
        }
    }
}
