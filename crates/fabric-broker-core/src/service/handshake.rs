//! The agent channel before a session (C.6): one line by the phase of its connection, an
//! oversized line, `agent_hello` and its challenge, `agent_prove` and every decision it takes,
//! the challenges past their deadline, and the refusals of the handshake.
//!
//! A connection is new, challenged (it sent `agent_hello` and holds a challenge), bound (it
//! carries a session) or closing (the core closed it and its `Disconnect` has not come). Every
//! decision is the core's; the adapter passes raw lines in and writes the answers out (CD7).
//!
//! `agent_prove` takes the challenge out of memory before anything else, so a nonce serves one
//! proof. The signature is checked by a pure function over the contract's handshake text; only
//! a proof whose signature holds reads the store. A proved key of a waiting agent is stored, and
//! an approved agent that proves its stored key gets a session: in a release build that is the
//! only way to a session (CD12).

use ed25519_dalek::{Signature as Ed25519Signature, VerifyingKey};
use fabric_desktop_contracts::agent::{AgentCall, AgentRequest, AgentResponse};
use fabric_desktop_contracts::common::BusyLimit;
use fabric_desktop_contracts::error::{
    AgentFault, Busy, ErrorCode, InvalidParams, UnsupportedProtocol, UnsupportedSchemaVersion,
};
use fabric_desktop_contracts::handshake::{
    AgentHelloParams, AgentHelloResult, AgentProveResult, ProvedEnrollment, handshake_text,
};
use fabric_desktop_contracts::owner::Change;
use fabric_desktop_contracts::scalar::{
    Count, Id, Nonce, PositiveCount, PublicKey, Signature, Text,
};
use fabric_desktop_contracts::{
    Entry, Frame, Layer, Refusal, SCHEMA_VERSION, decode, parse_strict,
};
use fabric_storage::{
    Actor, AgentRow, EnrollmentRow, EnrollmentState, Mutation, StoreFault, WriteTx,
};
use serde_json::Value;

use crate::broker::{
    HANDSHAKE_MS, KEY_CHANGE_INTERVAL_MS, MAX_HANDSHAKES, MAX_KEY_CHANGES, NONCE_BYTES,
    SESSION_START_WINDOW_MS, SESSIONS_PER_AGENT_WINDOW,
};
use crate::owner::frames::{MALFORMED_MESSAGE, OVERSIZED_MESSAGE};
use crate::ports::{AgentReply, ConnectionId, HandshakeFailure};
use crate::service::agent::{error_reply, refusal_reply};
use crate::service::core::{Connection, Core};
use crate::service::sessions::{agent_view, start_session};
use crate::service::{Cx, invariant};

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
/// The answer to an approved agent past the sessions one window allows (CD10).
const TOO_MANY_SESSIONS_MESSAGE: &str =
    "This agent started too many sessions in a minute: wait and connect again.";
/// The method of the second frame of the handshake.
const PROVE: &str = "agent_prove";
/// The prefix of a public key as the contract writes it.
const KEY_PREFIX: &str = "ed25519:";

/// The challenge of a connection that sent `agent_hello` (C.6.1): the nonce the broker made
/// for it, the hello it answers, and its deadline on the core clock.
#[derive(Clone, Debug)]
pub(crate) struct Challenge {
    /// The nonce sent in the answer to the hello.
    nonce: [u8; NONCE_BYTES],
    /// The hello's id, key and schema version.
    hello: AgentHelloParams,
    /// The hello's time plus `HANDSHAKE_MS`: the pump closes the connection at it.
    pub(in crate::service) deadline_ms: i64,
}

/// What a signature that holds proves: the holder of the key's private half signed the
/// challenge of this connection for this enrollment id. Only [`verify`] makes one, so the
/// store is read only for a proof whose signature holds (CD8).
struct Proven {
    enrollment_id: Id,
    public_key: PublicKey,
}

/// The `N` bytes written as `2 * N` lowercase hexadecimal digits in `text`.
fn bytes_of<const N: usize>(text: &str) -> Option<[u8; N]> {
    let digit = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    };
    let text = text.as_bytes();
    if text.len() != 2 * N {
        return None;
    }
    let mut bytes = [0_u8; N];
    for (byte, pair) in bytes.iter_mut().zip(text.chunks_exact(2)) {
        *byte = (digit(pair[0])? << 4) | digit(pair[1])?;
    }
    Some(bytes)
}

/// Checks `signature` against the challenge (C.6.4 step 2): the Ed25519 signature, by the
/// hello's key, of the contract's handshake text over the hello's schema version, its id and
/// its key as written, and the nonce of the challenge, checked with `verify_strict`. A key
/// that is not a point of the curve, a weak key and a signature that does not hold all give
/// `None`. Pure: it reads nothing.
fn verify(challenge: &Challenge, signature: &Signature) -> Option<Proven> {
    let hello = &challenge.hello;
    let nonce = Nonce::new(fabric_desktop_contracts::digest::hex(&challenge.nonce)).ok()?;
    let text = handshake_text(
        hello.schema_version.get(),
        &hello.enrollment_id,
        &hello.public_key,
        &nonce,
    );
    let key = bytes_of::<32>(hello.public_key.as_str().strip_prefix(KEY_PREFIX)?)?;
    let key = VerifyingKey::from_bytes(&key).ok()?;
    let signature = Ed25519Signature::from_bytes(&bytes_of::<64>(signature.as_str())?);
    key.verify_strict(text.as_bytes(), &signature).ok()?;
    Some(Proven {
        enrollment_id: hello.enrollment_id.clone(),
        public_key: hello.public_key.clone(),
    })
}

/// What the store holds for a proved enrollment id and key (C.6.4 step 3).
struct Found {
    enrollment: Option<EnrollmentRow>,
    agent: Option<AgentRow>,
    /// The enrollment that holds the proved key, removed ones included.
    holder: Option<EnrollmentRow>,
}

/// The decision of a proof (C.6.4 step 4), first match wins.
enum Decision {
    /// Rows a to d, g, i and j: `not_permitted`, a close and the count of the cause, with the
    /// id when the store knows it.
    Refuse(HandshakeFailure, Option<Id>),
    /// Rows e and f: an approved agent that proved its stored key.
    Session,
    /// Row h: a waiting agent proved its current key again: nothing is written.
    Pending,
    /// Row k: a waiting agent proved its first key or a new one, which is stored.
    NewKey(EnrollmentRow),
}

/// Decides a proof of `key` for `id` from what the store holds, at `now_ms`. Rows i and j
/// apply only when a key is stored and differs from the proved one (ruling R6-15), so an
/// enrollment with no key goes straight to row k.
fn decide(id: &Id, key: &PublicKey, found: Found, now_ms: i64) -> Decision {
    let known = Some(id.clone());
    let Some(enrollment) = found.enrollment else {
        // Row a: nothing has the id. Row b: a seeded agent, which has no key.
        let known = found.agent.map(|_| id.clone());
        return Decision::Refuse(HandshakeFailure::UnknownId, known);
    };
    match enrollment.state {
        EnrollmentState::Removed => Decision::Refuse(HandshakeFailure::Removed, known),
        EnrollmentState::Approved if enrollment.public_key.as_ref() != Some(key) => {
            Decision::Refuse(HandshakeFailure::WrongKey, known)
        }
        EnrollmentState::Approved => Decision::Session,
        EnrollmentState::Pending => {
            if found.holder.is_some_and(|h| h.enrollment_id != *id) {
                return Decision::Refuse(HandshakeFailure::KeyInUse, known);
            }
            match &enrollment.public_key {
                Some(stored) if stored == key => Decision::Pending,
                Some(_) => {
                    let too_soon = enrollment
                        .key_proven_at_ms
                        .is_none_or(|at| now_ms.saturating_sub(at) < KEY_CHANGE_INTERVAL_MS);
                    let changes = enrollment.revision.checked_sub(2);
                    if too_soon {
                        Decision::Refuse(HandshakeFailure::KeyChangeTooSoon, known)
                    } else if changes.is_none_or(|n| n >= MAX_KEY_CHANGES) {
                        Decision::Refuse(HandshakeFailure::TooManyKeys, known)
                    } else {
                        Decision::NewKey(enrollment)
                    }
                }
                None => Decision::NewKey(enrollment),
            }
        }
    }
}

/// The `agent.prove_key` write (C.6.4 row k): the waiting enrollment `id` takes `key`, proved
/// at `cx.now_ms`, at the next revision, and its notice shows the pairing code. Every guard the
/// store checks for it is read first in this transaction: the enrollment is still the pending
/// row that was decided on, no other enrollment holds the key (removed ones included), and the
/// agent holds no live grant and no live session.
fn prove_key(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    decided: &EnrollmentRow,
    key: &PublicKey,
) -> Result<(), StoreFault> {
    let id = &decided.enrollment_id;
    {
        let r = tx.read();
        if r.enrollment(id)?.as_ref() != Some(decided)
            || r.enrollment_by_key(key)?.is_some()
            || r.grants_of_agent(id)?.iter().any(|g| g.ended.is_none())
            || r.live_session(id)?.is_some()
        {
            return Err(invariant(
                "a waiting agent's new key is free and its record unchanged",
            ));
        }
    }
    let revision = decided
        .revision
        .checked_add(1)
        .ok_or(invariant("a revision is a safe integer"))?;
    tx.apply(Mutation::EnrollmentPut {
        enrollment: EnrollmentRow {
            revision,
            public_key: Some(key.clone()),
            key_proven_at_ms: Some(cx.now_ms),
            ..decided.clone()
        },
    })?;
    let view = agent_view(&tx.read(), cx.activity, id)?.ok_or(invariant("the agent exists"))?;
    tx.notify(Change::Agent(view))?;
    Ok(())
}

/// The `agent.connect` write of a proof (C.6.4 row f): a session of the approved agent `id`
/// through `start_session`, which ends its older live session `replaced`. The guards of the
/// session are read first in this transaction: the enrollment is approved with `key` and the
/// agents row exists.
fn connect(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    id: &Id,
    key: &PublicKey,
) -> Result<crate::service::LiveSession, StoreFault> {
    {
        let r = tx.read();
        let approved = r.enrollment(id)?.is_some_and(|e| {
            e.state == EnrollmentState::Approved && e.public_key.as_ref() == Some(key)
        });
        if !approved || r.agent(id)?.is_none() {
            return Err(invariant("a session by a proof is an approved agent's"));
        }
    }
    start_session(tx, cx, id)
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
    /// and the connection stays open. On a challenged one the challenge is taken out of memory
    /// first; `agent_prove` is then checked against it (C.6.4) and anything else ends the
    /// handshake as a frame before the hello. On a new one `agent_hello` makes a challenge and
    /// anything else is a frame before the hello.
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
        // The challenge leaves memory before anything else: whatever this line is, the nonce
        // serves no later proof.
        let challenge = self.handshakes.remove(&connection);
        match (decoded, challenge) {
            (
                Ok(AgentRequest {
                    id,
                    call: AgentCall::Prove(params),
                }),
                Some(challenge),
            ) => return self.prove(connection, id, &challenge, &params.signature),
            (
                Ok(AgentRequest {
                    id,
                    call: AgentCall::Hello(params),
                }),
                None,
            ) => self.hello(connection, id, params),
            (Ok(request), _) => {
                let method = request.call.method();
                self.refuse_handshake(
                    connection,
                    request.id,
                    method,
                    Some((HandshakeFailure::FrameBeforeHello, None)),
                );
            }
            (Err(answer), _) => {
                self.outbox.agent.push(*answer);
                self.close_connection(connection);
                self.count_failure(HandshakeFailure::FrameBeforeHello, None);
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
        self.count_failure(HandshakeFailure::Oversized, None);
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
            self.count_failure(HandshakeFailure::TooMany, None);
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
            self.count_failure(HandshakeFailure::UnsupportedSchema, None);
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
    /// the close, then the count of the cause, with the agent id when the store knows it, when
    /// there is one.
    fn refuse_handshake(
        &mut self,
        connection: ConnectionId,
        id: Id,
        method: &str,
        cause: Option<(HandshakeFailure, Option<Id>)>,
    ) {
        self.outbox.agent.push(error_reply(
            connection,
            id,
            method,
            AgentFault::NotPermitted,
            HANDSHAKE_REFUSED_MESSAGE,
        ));
        self.close_connection(connection);
        if let Some((cause, agent_id)) = cause {
            self.count_failure(cause, agent_id.as_ref());
        }
    }

    /// Counts one failed handshake of `cause` for the agent `agent_id` the store knows, or for
    /// no known agent.
    fn count_failure(&mut self, cause: HandshakeFailure, agent_id: Option<&Id>) {
        self.handshake_windows.count(cause, agent_id, 1, self.now);
    }

    /// `agent_prove` on a challenged connection whose challenge is already out of memory
    /// (C.6.4). A signature that does not hold is refused and counted `bad_signature` with no
    /// id, and nothing is read. Otherwise one read of the store decides, first match wins: an
    /// unknown id, a seeded agent, a removed agent, an approved agent with another key, a key
    /// another enrollment holds, and a waiting agent's key change too soon or past the count are
    /// refused, closed and counted; an approved agent past its sessions gets `busy` and a
    /// close; an approved agent with its key gets a session; a waiting agent's current key
    /// writes nothing and a new one is stored, and either is answered `pending` and closed.
    fn prove(
        &mut self,
        connection: ConnectionId,
        frame_id: Id,
        challenge: &Challenge,
        signature: &Signature,
    ) -> Result<(), StoreFault> {
        let Some(proven) = verify(challenge, signature) else {
            self.refuse_handshake(
                connection,
                frame_id,
                PROVE,
                Some((HandshakeFailure::BadSignature, None)),
            );
            return Ok(());
        };
        let Proven {
            enrollment_id: id,
            public_key: key,
        } = proven;
        let found = self.store.read(|r| {
            Ok(Found {
                enrollment: r.enrollment(&id)?,
                agent: r.agent(&id)?,
                holder: r.enrollment_by_key(&key)?,
            })
        })?;
        match decide(&id, &key, found, self.now) {
            Decision::Refuse(cause, known) => {
                self.refuse_handshake(connection, frame_id, PROVE, Some((cause, known)));
                Ok(())
            }
            Decision::Session => self.start_proved_session(connection, frame_id, &id, &key),
            Decision::Pending => {
                self.answer_pending(connection, frame_id);
                Ok(())
            }
            Decision::NewKey(enrollment) => {
                let meta = self.meta("agent.prove_key", Actor::agent(id), None, None);
                self.commit(meta, |tx, cx| prove_key(tx, cx, &enrollment, &key))?;
                self.answer_pending(connection, frame_id);
                Ok(())
            }
        }
    }

    /// The answer `pending` to a waiting agent's proof (C.6.4 rows h and k), then the close.
    fn answer_pending(&mut self, connection: ConnectionId, frame_id: Id) {
        self.answer_proof(connection, frame_id, ProvedEnrollment::Pending);
        self.close_connection(connection);
    }

    /// The answer to a proof that holds, with the run's practice fact (ruling R6-16).
    fn answer_proof(
        &mut self,
        connection: ConnectionId,
        frame_id: Id,
        enrollment: ProvedEnrollment,
    ) {
        self.outbox.agent.push(AgentReply {
            connection,
            frame: Frame::AgentResponse(AgentResponse::Prove {
                id: frame_id,
                result: AgentProveResult {
                    enrollment,
                    practice: self.practice,
                },
            }),
        });
    }

    /// An approved agent proved its stored key (C.6.4 rows e and f). Past
    /// `SESSIONS_PER_AGENT_WINDOW` session starts in the last `SESSION_START_WINDOW_MS` it gets
    /// `busy` with the wait until its oldest start leaves the window, a close and the count
    /// `too_many_sessions`. Otherwise one `agent.connect` commit starts its session, which ends
    /// its older live session `replaced` (that connection closes and its held answers are
    /// dropped once the commit returned); the connection is then bound, listed in
    /// `Output.bound` and answered `approved`, and the start is counted.
    fn start_proved_session(
        &mut self,
        connection: ConnectionId,
        frame_id: Id,
        id: &Id,
        key: &PublicKey,
    ) -> Result<(), StoreFault> {
        let now = self.now;
        let starts = self.session_starts.entry(id.clone()).or_default();
        while starts
            .front()
            .is_some_and(|at| now.saturating_sub(*at) >= SESSION_START_WINDOW_MS)
        {
            starts.pop_front();
        }
        if starts.len() >= SESSIONS_PER_AGENT_WINDOW {
            let wait = starts.front().map_or(SESSION_START_WINDOW_MS, |oldest| {
                oldest
                    .saturating_add(SESSION_START_WINDOW_MS)
                    .saturating_sub(now)
            });
            self.outbox.agent.push(error_reply(
                connection,
                frame_id,
                PROVE,
                AgentFault::Busy(Busy {
                    limit: BusyLimit::SessionsPerMinutePerAgent,
                    maximum: PositiveCount::of(SESSIONS_PER_AGENT_WINDOW as u64),
                    retry_after_ms: Count::of(u64::try_from(wait).unwrap_or(0)),
                }),
                TOO_MANY_SESSIONS_MESSAGE,
            ));
            self.close_connection(connection);
            self.count_failure(HandshakeFailure::TooManySessions, Some(id));
            return Ok(());
        }
        let meta = self.meta("agent.connect", Actor::agent(id.clone()), None, None);
        let session = self.commit(meta, |tx, cx| connect(tx, cx, id, key))?;
        self.connections.insert(
            connection,
            Connection {
                agent_id: id.clone(),
                session_id: session.session_id,
            },
        );
        self.outbox.bound.push(connection);
        self.session_starts
            .entry(id.clone())
            .or_default()
            .push_back(now);
        self.answer_proof(connection, frame_id, ProvedEnrollment::Approved);
        Ok(())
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

#[cfg(test)]
mod tests {
    use fabric_desktop_contracts::handshake::AgentHelloParams;
    use fabric_desktop_contracts::scalar::{Count, Id, PublicKey, Signature};
    use serde_json::Value;

    use super::{Challenge, bytes_of, verify};

    /// The contract's handshake fixtures, which the bridge's signatures match too.
    fn fixtures() -> Vec<Value> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../contracts/desktop/v1/fixtures/handshake.json");
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    /// The challenge of a fixture: its nonce and its hello.
    fn challenge_of(fixture: &Value) -> Challenge {
        let text = |name: &str| fixture[name].as_str().unwrap().to_owned();
        Challenge {
            nonce: bytes_of::<32>(&text("broker_nonce")).unwrap(),
            hello: AgentHelloParams {
                schema_version: Count::of(fixture["schema_version"].as_u64().unwrap()),
                enrollment_id: Id::new(text("enrollment_id")).unwrap(),
                public_key: PublicKey::new(text("public_key")).unwrap(),
            },
            deadline_ms: 0,
        }
    }

    /// CD8: the signature of each fixture holds over the contract's handshake text, so the core
    /// checks the bytes the bridge signs; one flipped bit, another nonce or another id breaks it.
    #[test]
    fn the_fixtures_signatures_hold_and_nothing_else_does() {
        let fixtures = fixtures();
        assert_eq!(fixtures.len(), 3);
        for fixture in &fixtures {
            let challenge = challenge_of(fixture);
            let signature = fixture["signature"].as_str().unwrap();
            let proven = verify(&challenge, &Signature::new(signature).unwrap()).unwrap();
            assert_eq!(proven.enrollment_id, challenge.hello.enrollment_id);
            assert_eq!(proven.public_key, challenge.hello.public_key);

            let flipped = format!(
                "{}{}",
                if signature.starts_with('0') { '1' } else { '0' },
                &signature[1..]
            );
            assert!(verify(&challenge, &Signature::new(flipped).unwrap()).is_none());
            let mut other_nonce = challenge.clone();
            other_nonce.nonce[0] ^= 1;
            assert!(verify(&other_nonce, &Signature::new(signature).unwrap()).is_none());
            let mut other_id = challenge.clone();
            other_id.hello.enrollment_id = Id::new("agent-other").unwrap();
            assert!(verify(&other_id, &Signature::new(signature).unwrap()).is_none());
        }
    }

    /// The hexadecimal reader takes exactly `2 * N` lowercase digits.
    #[test]
    fn bytes_are_read_from_lowercase_hex_of_their_length() {
        assert_eq!(bytes_of::<2>("0aff"), Some([0x0a, 0xff]));
        assert_eq!(bytes_of::<2>("0AFF"), None);
        assert_eq!(bytes_of::<2>("0af"), None);
        assert_eq!(bytes_of::<2>("0aff00"), None);
        assert_eq!(bytes_of::<2>("0g00"), None);
    }
}
