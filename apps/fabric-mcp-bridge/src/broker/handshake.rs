//! The handshake (W06 4.4, 14.1 B1 to B3): the two frames the bridge sends, the signature, and
//! how each answer is read.
//!
//! The frames are the contract's `AgentRequest` with `AgentCall::Hello` and `AgentCall::Prove`;
//! an answer is read as the contract's `AgentResponse`; the signed text is
//! `handshake::handshake_text`. The bridge keeps only the Ed25519 signing and the classifier
//! of B2.

use fabric_desktop_contracts::agent::{AgentCall, AgentRequest, AgentResponse};
use fabric_desktop_contracts::error::{AgentError, ErrorCode};
use fabric_desktop_contracts::handshake::{
    AgentHelloParams, AgentProveParams, ProvedEnrollment, handshake_text,
};
use fabric_desktop_contracts::scalar::{Count, Id, Nonce, Signature};
use fabric_desktop_contracts::{Frame, SCHEMA_VERSION};

use super::frames;
use super::key::AgentKey;

/// The method of the first step.
pub const HELLO: &str = "agent_hello";
/// The method of the second step.
pub const PROVE: &str = "agent_prove";

/// The `agent_hello` line, with its line feed.
#[must_use]
pub fn hello_line(frame_id: &Id, enrollment_id: &Id, key: &AgentKey) -> String {
    Frame::AgentRequest(AgentRequest {
        id: frame_id.clone(),
        call: AgentCall::Hello(AgentHelloParams {
            schema_version: Count::of(SCHEMA_VERSION),
            enrollment_id: enrollment_id.clone(),
            public_key: key.public_key(),
        }),
    })
    .to_line()
}

/// The signature of the handshake text for this key, id and nonce, at the bridge's schema
/// version.
#[must_use]
pub fn signature(key: &AgentKey, enrollment_id: &Id, broker_nonce: &Nonce) -> Signature {
    let text = handshake_text(
        SCHEMA_VERSION,
        enrollment_id,
        &key.public_key(),
        broker_nonce,
    );
    key.sign(text.as_bytes())
}

/// The `agent_prove` line, with its line feed.
#[must_use]
pub fn prove_line(frame_id: &Id, signature: Signature) -> String {
    Frame::AgentRequest(AgentRequest {
        id: frame_id.clone(),
        call: AgentCall::Prove(AgentProveParams { signature }),
    })
    .to_line()
}

/// What the answer to `agent_hello` means (W06 14.1 B2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HelloAnswer {
    /// The broker's nonce for this connection.
    Nonce(Nonce),
    /// A hello answer whose schema version is not the bridge's: `unsupported_schema_version`,
    /// with the version received.
    SchemaVersion(u64),
    /// The error `unsupported_schema_version` or `internal`.
    Error(AgentError),
    /// Any other frame: the bridge's fault `HandshakeAnswer`.
    Malformed,
}

/// What the answer to `agent_prove` means (W06 14.1 B2, B3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProveAnswer {
    /// The session has started.
    Approved { practice: bool },
    /// The proven key is now the pending agent's key; the owner has not approved yet.
    Pending { practice: bool },
    /// The error `not_permitted`, `busy` or `internal`.
    Error(AgentError),
    /// Any other frame, and `practice: true` in a release build: the bridge's fault
    /// `HandshakeAnswer`.
    Malformed,
}

/// The fixed words for stderr when an answer is [`HelloAnswer::Malformed`] or
/// [`ProveAnswer::Malformed`].
pub const MALFORMED: &str = "a handshake answer was malformed";

/// The error of an answer that carries `frame_id` and the step's method or none, if it is
/// one of `codes`. `Err(())` for every other error.
fn step_error(
    response: &AgentResponse,
    frame_id: &Id,
    method: &str,
    codes: &[ErrorCode],
) -> Option<Result<AgentError, ()>> {
    let AgentResponse::Error {
        id,
        method: named,
        error,
    } = response
    else {
        return None;
    };
    let ours = id.as_ref() == Some(frame_id)
        && named.as_ref().is_none_or(|m| m.as_str() == method)
        && codes.contains(&error.code());
    Some(if ours { Ok(error.clone()) } else { Err(()) })
}

/// Reads the answer to the `agent_hello` with id `frame_id`.
#[must_use]
pub fn read_hello_answer(bytes: &[u8], frame_id: &Id) -> HelloAnswer {
    let Ok(response) = frames::response(bytes) else {
        return HelloAnswer::Malformed;
    };
    let codes = [ErrorCode::UnsupportedSchemaVersion, ErrorCode::Internal];
    match step_error(&response, frame_id, HELLO, &codes) {
        Some(Ok(error)) => return HelloAnswer::Error(error),
        Some(Err(())) => return HelloAnswer::Malformed,
        None => {}
    }
    match response {
        AgentResponse::Hello { id, result } if id == *frame_id => {
            if result.schema_version.get() == SCHEMA_VERSION {
                HelloAnswer::Nonce(result.broker_nonce)
            } else {
                HelloAnswer::SchemaVersion(result.schema_version.get())
            }
        }
        _ => HelloAnswer::Malformed,
    }
}

/// Reads the answer to the `agent_prove` with id `frame_id`. A release build reads
/// `practice: true` as malformed (W06 14.1 B3); whether this is one is a parameter, so both
/// are tested in one run.
#[must_use]
pub fn read_prove_answer(bytes: &[u8], frame_id: &Id, debug_build: bool) -> ProveAnswer {
    let Ok(response) = frames::response(bytes) else {
        return ProveAnswer::Malformed;
    };
    let codes = [
        ErrorCode::NotPermitted,
        ErrorCode::Busy,
        ErrorCode::Internal,
    ];
    match step_error(&response, frame_id, PROVE, &codes) {
        Some(Ok(error)) => return ProveAnswer::Error(error),
        Some(Err(())) => return ProveAnswer::Malformed,
        None => {}
    }
    match response {
        AgentResponse::Prove { id, result } if id == *frame_id => {
            let practice = result.practice;
            if practice && !debug_build {
                return ProveAnswer::Malformed;
            }
            match result.enrollment {
                ProvedEnrollment::Approved => ProveAnswer::Approved { practice },
                ProvedEnrollment::Pending => ProveAnswer::Pending { practice },
            }
        }
        _ => ProveAnswer::Malformed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signature as Ed25519Signature, VerifyingKey};
    use fabric_desktop_contracts::{Entry, decode};
    use serde_json::{Value, json};

    const NONCE: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

    fn unhex<const N: usize>(text: &str) -> [u8; N] {
        assert_eq!(text.len(), 2 * N);
        let mut out = [0u8; N];
        for (i, b) in out.iter_mut().enumerate() {
            *b = u8::from_str_radix(&text[2 * i..2 * i + 2], 16).unwrap();
        }
        out
    }

    fn id(text: &str) -> Id {
        Id::new(text).unwrap()
    }

    // h01: the two frames are the contract's and round-trip through AgentRequest; the
    // signature over the values of the contract's fixture handshake.json equals the fixture's
    // (k04 and k01's checks move here).
    #[test]
    fn h01_frames_and_fixture() {
        let key = AgentKey::from_seed(&[1u8; 32]);
        let agent = id("agent-test");
        let hello_id = id(&format!("hello-{}", "ab".repeat(16)));
        let hello = hello_line(&hello_id, &agent, &key);
        assert!(hello.ends_with('\n') && !hello.trim_end().contains('\n'));
        let Frame::AgentRequest(read) =
            decode(Entry::AgentRequest, hello.trim_end().as_bytes()).unwrap()
        else {
            unreachable!()
        };
        assert_eq!(read.id, hello_id);
        assert_eq!(
            read.call,
            AgentCall::Hello(AgentHelloParams {
                schema_version: Count::of(SCHEMA_VERSION),
                enrollment_id: agent.clone(),
                public_key: key.public_key(),
            })
        );
        assert_eq!(Frame::AgentRequest(read).to_line(), hello);

        let nonce = Nonce::new(NONCE).unwrap();
        let sig = signature(&key, &agent, &nonce);
        let prove_id = id(&format!("prove-{}", "cd".repeat(16)));
        let prove = prove_line(&prove_id, sig.clone());
        let Frame::AgentRequest(read) =
            decode(Entry::AgentRequest, prove.trim_end().as_bytes()).unwrap()
        else {
            unreachable!()
        };
        assert_eq!(read.id, prove_id);
        assert_eq!(
            read.call,
            AgentCall::Prove(AgentProveParams {
                signature: sig.clone()
            })
        );
        assert_eq!(Frame::AgentRequest(read).to_line(), prove);

        // k01's checks: Ed25519 is deterministic; the signature verifies over exactly the
        // contract's text; a changed nonce changes it.
        assert_eq!(
            sig,
            signature(&AgentKey::from_seed(&[1u8; 32]), &agent, &nonce)
        );
        let verifying = VerifyingKey::from_bytes(&key.public_key_bytes()).unwrap();
        let text = handshake_text(SCHEMA_VERSION, &agent, &key.public_key(), &nonce);
        let parsed = Ed25519Signature::from_bytes(&unhex::<64>(sig.as_str()));
        assert!(verifying.verify_strict(text.as_bytes(), &parsed).is_ok());
        let other = Nonce::new(NONCE.replace("00", "01")).unwrap();
        assert_ne!(sig, signature(&key, &agent, &other));

        // k04's checks: every vector of the contract's fixture.
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../../contracts/desktop/v1/fixtures/handshake.json"
        ))
        .unwrap();
        let vectors = fixture.as_array().unwrap();
        assert!(vectors.len() >= 2);
        for v in vectors {
            let s = |name: &str| v[name].as_str().unwrap().to_owned();
            let key = AgentKey::from_seed(&unhex::<32>(&s("seed")));
            let enrollment = id(&s("enrollment_id"));
            let nonce = Nonce::new(s("broker_nonce")).unwrap();
            let version = v["schema_version"].as_u64().unwrap();
            assert_eq!(key.public_key().as_str(), s("public_key"), "{}", s("name"));
            assert_eq!(key.pairing_code().as_str(), s("pairing_code"));
            let text = handshake_text(version, &enrollment, &key.public_key(), &nonce);
            assert_eq!(text, s("text"));
            assert_eq!(key.sign(text.as_bytes()).as_str(), s("signature"));
            if version == SCHEMA_VERSION {
                assert_eq!(
                    signature(&key, &enrollment, &nonce).as_str(),
                    s("signature")
                );
            }
        }
    }

    fn answer(frame: &Value) -> Vec<u8> {
        frame.to_string().into_bytes()
    }

    fn error_value(code: &str, detail: Value) -> Value {
        let c = ErrorCode::from_name(code).unwrap();
        json!({
            "code": code,
            "message": "m",
            "retryable": c.retryable(),
            "recovery": c.recovery().as_str(),
            "correlation_id": null,
            "detail": detail,
        })
    }

    fn detail(code: &str) -> Value {
        match code {
            "unsupported_schema_version" => json!({"received": 2, "supported": 3}),
            "busy" => {
                json!({"limit": "sessions_per_minute_per_agent", "maximum": 6, "retry_after_ms": 1000})
            }
            "invalid_params" => json!({"pointer": "/params"}),
            "unsupported_protocol" => json!({"received": null, "supported": ["fabric-desktop/1"]}),
            _ => Value::Null,
        }
    }

    const ALL_CODES: [&str; 11] = [
        "malformed_frame",
        "unsupported_protocol",
        "unsupported_schema_version",
        "unknown_method",
        "invalid_params",
        "not_found",
        "internal",
        "busy",
        "not_permitted",
        "broker_not_running",
        "prover_unavailable",
    ];

    // h02: each answer of B2, for the hello and for the proof: the right variant and id;
    // another id; another variant; each accepted error; an error of another kind; an error
    // with no id; a schema version that differs; practice true and false; practice: true in a
    // release build (the build is a parameter).
    #[test]
    fn h02_answers() {
        let hello_id = id("hello-1");
        let prove_id = id("prove-1");
        let nonce = Nonce::new(NONCE).unwrap();
        let hello_ok = |frame_id: &str, version: u64| {
            json!({"protocol": "fabric-desktop/1", "id": frame_id, "method": "agent_hello",
                   "result": {"schema_version": version, "broker_nonce": NONCE}})
        };
        let prove_ok = |frame_id: &str, enrollment: &str, practice: bool| {
            json!({"protocol": "fabric-desktop/1", "id": frame_id, "method": "agent_prove",
                   "result": {"enrollment": enrollment, "practice": practice}})
        };
        let error_frame = |frame_id: Value, method: Value, code: &str| {
            json!({"protocol": "fabric-desktop/1", "id": frame_id, "method": method,
                   "error": error_value(code, detail(code))})
        };

        // The hello: the right variant and id.
        assert_eq!(
            read_hello_answer(&answer(&hello_ok("hello-1", SCHEMA_VERSION)), &hello_id),
            HelloAnswer::Nonce(nonce)
        );
        // Another id.
        assert_eq!(
            read_hello_answer(&answer(&hello_ok("hello-2", SCHEMA_VERSION)), &hello_id),
            HelloAnswer::Malformed
        );
        // A schema version that differs.
        assert_eq!(
            read_hello_answer(&answer(&hello_ok("hello-1", 2)), &hello_id),
            HelloAnswer::SchemaVersion(2)
        );
        assert_eq!(
            read_hello_answer(&answer(&hello_ok("hello-1", 9)), &hello_id),
            HelloAnswer::SchemaVersion(9)
        );
        // Another variant: a proof's answer, a cancel's answer, a tool outcome.
        let cancel = json!({"protocol": "fabric-desktop/1", "id": "hello-1", "method": "agent_cancel", "result": {"held": true}});
        let outcome = json!({"protocol": "fabric-desktop/1", "id": "hello-1", "method": "fabric_request_status",
            "result": {"request": {"request_id": "r", "updated_at": "2026-11-20T15:00:00.000Z", "status": {"state": "queued"}}, "result": null}});
        for other in [
            prove_ok("hello-1", "approved", false),
            cancel.clone(),
            outcome.clone(),
        ] {
            assert_eq!(
                read_hello_answer(&answer(&other), &hello_id),
                HelloAnswer::Malformed,
                "{other}"
            );
        }
        // Not a frame, a nonce of the wrong form, a member too many.
        assert_eq!(
            read_hello_answer(b"not json", &hello_id),
            HelloAnswer::Malformed
        );
        let mut bad = hello_ok("hello-1", SCHEMA_VERSION);
        bad["result"]["broker_nonce"] = json!(NONCE.to_uppercase());
        assert_eq!(
            read_hello_answer(&answer(&bad), &hello_id),
            HelloAnswer::Malformed
        );
        let mut extra = hello_ok("hello-1", SCHEMA_VERSION);
        extra["result"]["extra"] = json!(1);
        assert_eq!(
            read_hello_answer(&answer(&extra), &hello_id),
            HelloAnswer::Malformed
        );
        // Every error code: two accepted, the rest malformed; with no id, or another id,
        // every one is malformed.
        for code in ALL_CODES {
            let accepted = matches!(code, "unsupported_schema_version" | "internal");
            for method in [json!("agent_hello"), Value::Null] {
                let got = read_hello_answer(
                    &answer(&error_frame(json!("hello-1"), method.clone(), code)),
                    &hello_id,
                );
                if accepted {
                    assert!(
                        matches!(&got, HelloAnswer::Error(e) if e.code().as_str() == code),
                        "{code} {got:?}"
                    );
                } else {
                    assert_eq!(got, HelloAnswer::Malformed, "{code}");
                }
            }
            for frame_id in [Value::Null, json!("hello-2")] {
                assert_eq!(
                    read_hello_answer(
                        &answer(&error_frame(frame_id, Value::Null, code)),
                        &hello_id
                    ),
                    HelloAnswer::Malformed,
                    "{code}"
                );
            }
            // An error naming the other step's method.
            assert_eq!(
                read_hello_answer(
                    &answer(&error_frame(json!("hello-1"), json!("agent_prove"), code)),
                    &hello_id
                ),
                HelloAnswer::Malformed
            );
        }

        // The proof: the right variant and id, practice false and true, in both builds.
        for debug in [true, false] {
            for (enrollment, practice) in [
                ("approved", false),
                ("pending", false),
                ("approved", true),
                ("pending", true),
            ] {
                let got = read_prove_answer(
                    &answer(&prove_ok("prove-1", enrollment, practice)),
                    &prove_id,
                    debug,
                );
                let expected = match (practice && !debug, enrollment) {
                    // A release build treats practice: true as HandshakeAnswer.
                    (true, _) => ProveAnswer::Malformed,
                    (false, "approved") => ProveAnswer::Approved { practice },
                    (false, _) => ProveAnswer::Pending { practice },
                };
                assert_eq!(got, expected, "{enrollment} {practice} {debug}");
            }
            // Another id.
            assert_eq!(
                read_prove_answer(
                    &answer(&prove_ok("prove-2", "approved", false)),
                    &prove_id,
                    debug
                ),
                ProveAnswer::Malformed
            );
            // practice missing is not the contract's.
            let mut missing = prove_ok("prove-1", "approved", false);
            missing["result"]
                .as_object_mut()
                .unwrap()
                .remove("practice");
            assert_eq!(
                read_prove_answer(&answer(&missing), &prove_id, debug),
                ProveAnswer::Malformed
            );
            // Another variant.
            let other_cancel = cancel.to_string().replace("hello-1", "prove-1");
            let other_outcome = outcome.to_string().replace("hello-1", "prove-1");
            for other in [
                hello_ok("prove-1", SCHEMA_VERSION).to_string(),
                other_cancel,
                other_outcome,
            ] {
                assert_eq!(
                    read_prove_answer(other.as_bytes(), &prove_id, debug),
                    ProveAnswer::Malformed,
                    "{other}"
                );
            }
            // Every error code: three accepted, the rest malformed; no id or another id is
            // malformed.
            for code in ALL_CODES {
                let accepted = matches!(code, "not_permitted" | "busy" | "internal");
                let got = read_prove_answer(
                    &answer(&error_frame(json!("prove-1"), json!("agent_prove"), code)),
                    &prove_id,
                    debug,
                );
                if accepted {
                    assert!(
                        matches!(&got, ProveAnswer::Error(e) if e.code().as_str() == code),
                        "{code} {got:?}"
                    );
                } else {
                    assert_eq!(got, ProveAnswer::Malformed, "{code}");
                }
                for frame_id in [Value::Null, json!("prove-2")] {
                    assert_eq!(
                        read_prove_answer(
                            &answer(&error_frame(frame_id, Value::Null, code)),
                            &prove_id,
                            debug
                        ),
                        ProveAnswer::Malformed,
                        "{code}"
                    );
                }
            }
        }
    }
}
