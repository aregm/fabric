//! The agent channel before a session (C.6): one line by the phase of its connection, an
//! oversized line, `agent_hello` and its challenge, the challenges past their deadline, and the
//! refusals of the handshake.
//!
//! A connection is new, challenged (it sent `agent_hello` and holds a challenge), bound (it
//! carries a session) or closing (the core closed it and its `Disconnect` has not come). Every
//! decision is the core's; the adapter passes raw lines in and writes the answers out (CD7).
//!
//! No session starts through the handshake in this core: `agent_prove` is refused with the
//! handshake's one message and a close, and its challenge is forgotten, so its nonce is never
//! used again. Nothing is counted for it, since no cause of a refusal was checked.

use fabric_desktop_contracts::agent::{AgentCall, AgentRequest, AgentResponse};
use fabric_desktop_contracts::error::{
    AgentFault, ErrorCode, InvalidParams, UnsupportedProtocol, UnsupportedSchemaVersion,
};
use fabric_desktop_contracts::handshake::{AgentHelloParams, AgentHelloResult};
use fabric_desktop_contracts::scalar::{Id, Nonce, PositiveCount, Text};
use fabric_desktop_contracts::{
    Entry, Frame, Layer, Refusal, SCHEMA_VERSION, decode, parse_strict,
};
use fabric_storage::StoreFault;
use serde_json::Value;

use crate::broker::{HANDSHAKE_MS, MAX_HANDSHAKES, NONCE_BYTES};
use crate::owner::frames::{MALFORMED_MESSAGE, OVERSIZED_MESSAGE};
use crate::ports::{AgentReply, ConnectionId, HandshakeFailure};
use crate::service::agent::{error_reply, refusal_reply};
use crate::service::core::Core;

/// The message of every `not_permitted` of the handshake, whatever the reason: a peer learns
/// nothing of why it was refused (ruling R6-15).
pub(crate) const HANDSHAKE_REFUSED_MESSAGE: &str = "The broker refused this connection.";
/// The answer to a frame that names another protocol.
const PROTOCOL_MESSAGE: &str = "The frame does not name the protocol fabric-desktop/1.";
/// The answer to a frame whose method the agent channel does not have.
const UNKNOWN_METHOD_MESSAGE: &str = "The method is not an agent method of fabric-desktop/1.";
/// The answer to a frame that does not match the schema of its method.
const SCHEMA_MESSAGE: &str = "The frame does not match the schema of its method.";
/// The answer to an `agent_hello` when the system random source gave no nonce.
const NO_NONCE_MESSAGE: &str = "The broker could not make a challenge; nothing was recorded.";

/// The challenge of a connection that sent `agent_hello` (C.6.1): the nonce the broker made
/// for it, the hello it answers, and its deadline on the core clock.
#[derive(Clone, Debug)]
pub(crate) struct Challenge {
    /// The nonce sent in the answer to the hello.
    #[allow(
        dead_code,
        reason = "only a check of agent_prove's signature reads it, and this core makes none"
    )]
    nonce: [u8; NONCE_BYTES],
    /// The frame id of the hello.
    #[allow(
        dead_code,
        reason = "only a check of agent_prove's signature reads it, and this core makes none"
    )]
    hello_id: Id,
    /// The hello's id, key and schema version.
    #[allow(
        dead_code,
        reason = "only a check of agent_prove's signature reads it, and this core makes none"
    )]
    hello: AgentHelloParams,
    /// The hello's time plus `HANDSHAKE_MS`: the pump closes the connection at it.
    pub(in crate::service) deadline_ms: i64,
}

/// The agent request a line holds, or the answer that refuses it.
fn request_of(connection: ConnectionId, line: &[u8]) -> Result<AgentRequest, Box<AgentReply>> {
    match decode(Entry::AgentRequest, line) {
        Ok(Frame::AgentRequest(request)) => Ok(request),
        // `decode` of `Entry::AgentRequest` gives only `Frame::AgentRequest`, so this arm is
        // never taken. Were it taken, the line is answered as one the broker cannot read.
        Ok(_) => Err(Box::new(refusal_reply(
            connection,
            None,
            None,
            AgentFault::MalformedFrame,
            MALFORMED_MESSAGE,
        ))),
        Err(refusal) => Err(Box::new(layer_answer(connection, line, &refusal))),
    }
}

/// The answer to a line that `decode` refused, by the layer it was refused at (README section
/// 5): `malformed_frame` with no id at the frame layer, otherwise the layer's code with the id
/// and the method when they can be read.
fn layer_answer(connection: ConnectionId, line: &[u8], refusal: &Refusal) -> AgentReply {
    if refusal.layer == Layer::Frame {
        return refusal_reply(
            connection,
            None,
            None,
            AgentFault::MalformedFrame,
            MALFORMED_MESSAGE,
        );
    }
    // The frame layer passed, so the line is one strict JSON object.
    let value = parse_strict(line).ok();
    let member = |name: &str| {
        value
            .as_ref()
            .and_then(|v| v.get(name))
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let id = member("id").and_then(|s| Id::new(s).ok());
    let method = member("method");
    let (fault, message) = match refusal.layer {
        Layer::Protocol => (
            AgentFault::UnsupportedProtocol(UnsupportedProtocol {
                received: member("protocol").and_then(|s| Text::new(s).ok()),
            }),
            PROTOCOL_MESSAGE,
        ),
        _ if refusal.code == ErrorCode::UnknownMethod => {
            (AgentFault::UnknownMethod, UNKNOWN_METHOD_MESSAGE)
        }
        // The contract crate does not say which value failed, so the pointer names the whole
        // of `params`.
        _ => (
            AgentFault::InvalidParams(InvalidParams {
                pointer: Text::new("/params").expect("a fixed pointer"),
            }),
            SCHEMA_MESSAGE,
        ),
    };
    refusal_reply(connection, id, method.as_deref(), fault, message)
}

/// True for `agent_hello` and `agent_prove`.
fn is_handshake(request: &AgentRequest) -> bool {
    matches!(request.call, AgentCall::Hello(_) | AgentCall::Prove(_))
}

impl Core {
    /// One line of `connection`, by its phase (C.6.2). On a closing connection it is dropped. On
    /// a bound one a tool frame or a cancel is a call, a handshake frame is refused and closes
    /// the connection with no count, and a line that does not decode gets the layer's error
    /// and the connection stays open. On a challenged one `agent_prove` is refused (see the
    /// module) and anything else ends the handshake as a frame before the hello. On a new one
    /// `agent_hello` makes a challenge and anything else is a frame before the hello.
    pub(in crate::service) fn line(
        &mut self,
        connection: ConnectionId,
        line: &[u8],
    ) -> Result<(), StoreFault> {
        if self.closing.contains(&connection) {
            return Ok(());
        }
        let decoded = request_of(connection, line);
        if self.connections.contains_key(&connection) {
            return match decoded {
                Ok(request) if is_handshake(&request) => {
                    let method = request.call.method();
                    self.refuse_handshake(connection, request.id, method, None);
                    Ok(())
                }
                Ok(request) => self.call(connection, request),
                Err(answer) => {
                    self.outbox.agent.push(*answer);
                    Ok(())
                }
            };
        }
        let challenged = self.handshakes.contains_key(&connection);
        match decoded {
            Ok(AgentRequest {
                id,
                call: AgentCall::Prove(_),
            }) if challenged => self.refuse_handshake(connection, id, "agent_prove", None),
            Ok(AgentRequest {
                id,
                call: AgentCall::Hello(params),
            }) if !challenged => self.hello(connection, id, params),
            Ok(request) => {
                let method = request.call.method();
                self.refuse_handshake(
                    connection,
                    request.id,
                    method,
                    Some(HandshakeFailure::FrameBeforeHello),
                );
            }
            Err(answer) => {
                self.outbox.agent.push(*answer);
                self.close_connection(connection);
                self.count_failure(HandshakeFailure::FrameBeforeHello);
            }
        }
        Ok(())
    }

    /// A line over the frame bound on `connection` (C.6.2): dropped on a closing connection;
    /// `malformed_frame` with no id on a bound one, which stays open; otherwise a close with no
    /// answer, counted `oversized`.
    pub(in crate::service) fn oversized_line(&mut self, connection: ConnectionId) {
        if self.closing.contains(&connection) {
            return;
        }
        if self.connections.contains_key(&connection) {
            self.outbox.agent.push(refusal_reply(
                connection,
                None,
                None,
                AgentFault::MalformedFrame,
                OVERSIZED_MESSAGE,
            ));
            return;
        }
        self.close_connection(connection);
        self.count_failure(HandshakeFailure::Oversized);
    }

    /// `agent_hello` on a new connection (C.6.3): past `MAX_HANDSHAKES` challenges a close with
    /// no answer, counted `too_many`; another schema version `unsupported_schema_version` and a
    /// close, counted `unsupported_schema`; with no nonce from the system random source
    /// `internal` and a close, not counted. Otherwise a challenge with a fresh nonce of
    /// `NONCE_BYTES` and a deadline `HANDSHAKE_MS` from now, and the answer that carries the
    /// nonce. Nothing is read or written: a hello tells nobody which ids exist.
    fn hello(&mut self, connection: ConnectionId, hello_id: Id, hello: AgentHelloParams) {
        if self.handshakes.len() >= MAX_HANDSHAKES {
            self.close_connection(connection);
            self.count_failure(HandshakeFailure::TooMany);
            return;
        }
        if hello.schema_version.get() != SCHEMA_VERSION {
            self.outbox.agent.push(error_reply(
                connection,
                hello_id,
                "agent_hello",
                AgentFault::UnsupportedSchemaVersion(UnsupportedSchemaVersion {
                    received: hello.schema_version,
                    supported: PositiveCount::of(SCHEMA_VERSION),
                }),
                &format!("The broker speaks schema version {SCHEMA_VERSION} only."),
            ));
            self.close_connection(connection);
            self.count_failure(HandshakeFailure::UnsupportedSchema);
            return;
        }
        let mut nonce = [0_u8; NONCE_BYTES];
        let broker_nonce = getrandom::fill(&mut nonce)
            .ok()
            .and_then(|()| Nonce::new(fabric_desktop_contracts::digest::hex(&nonce)).ok());
        let Some(broker_nonce) = broker_nonce else {
            self.outbox.agent.push(error_reply(
                connection,
                hello_id,
                "agent_hello",
                AgentFault::Internal,
                NO_NONCE_MESSAGE,
            ));
            self.close_connection(connection);
            return;
        };
        self.handshakes.insert(
            connection,
            Challenge {
                nonce,
                hello_id: hello_id.clone(),
                hello,
                deadline_ms: self.now.saturating_add(HANDSHAKE_MS),
            },
        );
        self.outbox.agent.push(AgentReply {
            connection,
            frame: Frame::AgentResponse(AgentResponse::Hello {
                id: hello_id,
                result: AgentHelloResult {
                    schema_version: PositiveCount::of(SCHEMA_VERSION),
                    broker_nonce,
                },
            }),
        });
    }

    /// Refuses a frame of the handshake: `not_permitted` with the handshake's one message, then
    /// the close, then the count of `cause` when there is one.
    fn refuse_handshake(
        &mut self,
        connection: ConnectionId,
        id: Id,
        method: &str,
        cause: Option<HandshakeFailure>,
    ) {
        self.outbox.agent.push(error_reply(
            connection,
            id,
            method,
            AgentFault::NotPermitted,
            HANDSHAKE_REFUSED_MESSAGE,
        ));
        self.close_connection(connection);
        if let Some(cause) = cause {
            self.count_failure(cause);
        }
    }

    /// Counts one failed handshake of `cause` for no known agent.
    fn count_failure(&mut self, cause: HandshakeFailure) {
        self.handshake_windows.count(cause, None, 1, self.now);
    }

    /// Closes and forgets every challenge whose deadline has come (CD14). Nothing is counted:
    /// the adapter's own read deadline counted the connection `timed_out` (ruling R6-15).
    pub(in crate::service) fn close_late_challenges(&mut self) {
        let now = self.now;
        let mut late: Vec<ConnectionId> = self
            .handshakes
            .iter()
            .filter(|(_, challenge)| now >= challenge.deadline_ms)
            .map(|(connection, _)| *connection)
            .collect();
        late.sort_by_key(|connection| connection.0);
        for connection in late {
            self.close_connection(connection);
        }
    }
}
