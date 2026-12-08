//! The calendar list's authority (phase 2 design C.4.1, C.4.2, V13, V22, CD21, BD5, X16; the
//! tests ct28 and ct34 to ct38): the seeded agent's list grant, the card of a list that needs
//! approval and its proposed duration, the end of a list approved through a card, and the
//! grant ends that never touch a grant that names no calendar.
//!
//! A list permitted at classification is released at its fresh Permit (B.4); ct35 and ct36
//! release a list under a grant that a card made.

#![cfg(debug_assertions)]

mod common;

use common::*;
use fabric_broker_core::Output;
use fabric_broker_core::ports::ProofJob;
use fabric_desktop_contracts::owner::{GrantEndReason, GrantOrigin, ProofPurpose};
use serde_json::{Value, json};

const LIST: &str = "fabric_calendar_list";

/// The live grant `grant_id` in the snapshot.
fn live_grant(h: &mut Harness, grant_id: &str) -> Value {
    h.snapshot()["grants"]
        .as_array()
        .expect("grants")
        .iter()
        .find(|g| g["grant_id"] == json!(grant_id))
        .cloned()
        .unwrap_or_else(|| panic!("no live grant {grant_id}"))
}

/// How the grant `grant_id` ended, if it did.
fn end_reason(h: &Harness, grant_id: &str) -> Option<String> {
    h.raw()
        .query_row(
            "SELECT json_extract(record, '$.ended.reason') FROM grants WHERE grant_id = ?1 \
             UNION ALL \
             SELECT json_extract(record, '$.ended.reason') FROM enrollment_grants \
             WHERE grant_id = ?1",
            [grant_id],
            |row| row.get(0),
        )
        .unwrap_or_else(|e| panic!("no grant {grant_id}: {e}"))
}

/// The rows of `table`.
fn rows(h: &Harness, table: &str) -> i64 {
    h.raw()
        .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .unwrap_or_else(|e| panic!("count {table}: {e}"))
}

/// The duration the card of `request_id` proposes.
fn proposed(h: &mut Harness, request_id: &str) -> String {
    h.details(request_id)["card"]["proposed_duration"]["kind"]
        .as_str()
        .expect("the request has a card")
        .to_owned()
}

/// Seeds `AGENT` and `ACCOUNT`, connects `AGENT` on connection 1 and revokes its list grant, so
/// a list needs the owner's approval again.
fn without_the_list_grant(label: &str, attachments: fabric_broker_core::Attachments) -> Harness {
    let mut h = Harness::new(label, attachments);
    h.setup();
    let grant = h
        .list_grant(AGENT)
        .expect("the seeded agent holds the list grant");
    let _ = h.revoke(&grant);
    assert_eq!(h.list_grant(AGENT), None);
    h
}

/// A list call of `AGENT` on connection 1; returns its request and the classification job.
fn list(h: &mut Harness, call_id: &str) -> (String, ProofJob) {
    let (request_id, output) = h.propose_call(1, call_id, LIST, json!({}));
    let job = job_for(&output, &request_id, ProofPurpose::Classification);
    (request_id, job)
}

/// A list whose classification asks the owner: its card opens and its held answer leaves
/// with `pending_approval`.
fn pending_list(h: &mut Harness, call_id: &str) -> String {
    let (request_id, job) = list(h, call_id);
    let output = h.prove(&job, Outcome::NeedApproval, &[]);
    assert!(output.halt.is_none());
    assert_eq!(h.state(&request_id), "pending_approval");
    let reply = reply_to(&output, 1, call_id).expect("the held answer leaves");
    assert_eq!(
        reply["result"]["request"]["status"]["state"],
        json!("pending_approval")
    );
    request_id
}

/// Approves the list card `request_id` for `duration`; returns the grant and the output. The
/// list is cancelled in the same step, with no fresh proof.
fn approve_list(h: &mut Harness, request_id: &str, duration: &str) -> (String, Output) {
    let head = h.ledger_head();
    let (response, output) = h.decide(request_id, "approve", json!({"kind": duration}));
    let grant = result(&response)["approval"]["grant_id"]
        .as_str()
        .expect("the approval names its grant")
        .to_owned();
    assert!(output.halt.is_none());
    assert!(output.jobs.is_empty(), "the approval started a proof");
    assert_eq!(h.state(request_id), "cancelled");
    let rows: Vec<_> = h.ledger().into_iter().filter(|r| r.seq > head).collect();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0].operation_type, "owner.decide_request");
    assert_eq!(rows[1].operation_type, "request.advance");
    assert_eq!(rows[1].correlation_id.as_deref(), Some(request_id));
    (grant, output)
}

/// The operations of the last ledger row.
fn last_operations(h: &Harness) -> Vec<String> {
    h.operations(h.ledger_head())
}

/// Plays the fresh Permit of the list `request_id` resting on `grant` and checks its release
/// (B.4): the list completes, exactly one release row exists and names `grant` in the request's
/// details, the held answer to `call_id` carries the calendars and the state `completed`, and
/// the grant is still live.
fn released_under(h: &mut Harness, fresh: &ProofJob, request_id: &str, call_id: &str, grant: &str) {
    let output = h.prove(fresh, Outcome::Permit, &[grant]);
    assert!(output.halt.is_none(), "{:?}", output.halt);
    assert_eq!(h.state(request_id), "completed");
    assert_eq!(rows(h, "releases"), 1);
    let releases = h.details(request_id)["releases"].clone();
    assert_eq!(releases.as_array().map(Vec::len), Some(1), "{releases}");
    assert_eq!(releases[0]["grant_ids"], json!([grant]));
    assert_eq!(releases[0]["kind"], json!("calendars"));
    let reply = reply_to(&output, 1, call_id).expect("the held answer leaves");
    assert_eq!(
        reply["result"]["request"]["status"]["state"],
        json!("completed")
    );
    let result = &reply["result"]["result"];
    assert_eq!(result["kind"], json!("calendars"));
    assert_eq!(result["accounts"][0]["account_id"], json!(ACCOUNT));
    assert!(
        !result["accounts"][0]["calendars"]
            .as_array()
            .expect("calendars")
            .is_empty()
    );
    assert!(h.live_grants().contains(&grant.to_owned()));
}

/// V13, C.4.1, R5-111: a seeded agent holds the calendar list until revoked from the seed's own
/// commit, in `enrollment_grants`, in the shape the store's guard accepts; a seed with nothing
/// new writes nothing.
#[test]
fn a_seeded_agent_holds_the_list_grant_from_its_seed() {
    let mut h = Harness::new("list-seed", isabelle());
    let _ = h.subscribe();
    let head = h.ledger_head();
    let output = h.seed(&[AGENT], vec![account(ACCOUNT, &[CALENDAR])]);
    assert!(output.halt.is_none());
    assert_eq!(h.ledger_head(), head + 1);
    assert_eq!(
        last_operations(&h),
        [
            "agent_put",
            "account_put",
            "counter_raised",
            "enrollment_grant_inserted"
        ]
    );
    let kinds: Vec<Value> = notices(&output)
        .iter()
        .map(|n| n["change"]["kind"].clone())
        .collect();
    assert_eq!(kinds, [json!("agent"), json!("account"), json!("grant")]);

    let grant_id = h.list_grant(AGENT).expect("the list grant");
    let grant = live_grant(&mut h, &grant_id);
    assert_eq!(grant["revision"], json!(1));
    assert_eq!(grant["agent_id"], json!(AGENT));
    assert_eq!(grant["purpose"], json!(""));
    assert_eq!(grant["tools"], json!([LIST]));
    assert_eq!(
        grant["scope"],
        json!({"calendars": [], "window": null, "fields": null, "recipients": null,
               "send_updates": null})
    );
    assert_eq!(
        grant["term"],
        json!({"kind": "until_revoked", "expires_at": null})
    );
    assert_eq!(grant["origin"], json!({"enrollment_id": AGENT}));
    assert_eq!(
        grant["policy"],
        json!({"profile_id": "careful", "version": 1})
    );
    assert_eq!(grant["ended"], Value::Null);
    // The grant carries the epoch the seed's commit ends with.
    let epoch: i64 = h
        .raw()
        .query_row(
            "SELECT value FROM counters WHERE name = 'revocation_epoch'",
            [],
            |row| row.get(0),
        )
        .expect("the epoch");
    assert_eq!(grant["revocation_epoch"], json!(epoch));
    assert_eq!(rows(&h, "enrollment_grants"), 1);
    assert_eq!(rows(&h, "grants"), 0);
    assert!(h.live_grants().is_empty());

    let head = h.ledger_head();
    let output = h.seed(&[AGENT], vec![account(ACCOUNT, &[CALENDAR])]);
    assert!(output.halt.is_none());
    assert!(notices(&output).is_empty());
    assert_eq!(h.ledger_head(), head);
    h.verify();
}

/// C.2.1, V13: an agent a store written before migration 2 holds, with an `agents` row and no
/// enrollment, gets the list grant from its first seed, once.
#[test]
fn an_agent_of_an_older_store_gets_the_list_grant_from_its_seed_once() {
    const OLD: &str = "agent-claude-code";
    let (mut h, output) = Harness::on_frozen(
        "list-older",
        isabelle(),
        "store-v1-20eb2d8.sql",
        1_795_276_990_000 + 60_000,
    );
    assert!(output.halt.is_none());
    assert_eq!(h.list_grant(OLD), None);
    let output = h.seed(&[OLD], vec![]);
    assert!(output.halt.is_none());
    assert_eq!(last_operations(&h), ["enrollment_grant_inserted"]);
    assert!(h.list_grant(OLD).is_some());
    let head = h.ledger_head();
    let _ = h.seed(&[OLD], vec![]);
    assert_eq!(h.ledger_head(), head);
    assert_eq!(rows(&h, "enrollment_grants"), 1);
    h.verify();
}

/// V22, R5-111: the store keeps one list grant per agent ever, so a seeded agent whose list
/// grant the owner revoked gets none back from a later seed, in this run or the next.
#[test]
fn a_revoked_list_grant_is_never_given_again_by_the_seed() {
    let mut h = without_the_list_grant("list-revoked", isabelle());
    let head = h.ledger_head();
    let _ = h.seed(&[AGENT], vec![account(ACCOUNT, &[CALENDAR])]);
    assert_eq!(h.ledger_head(), head);
    let _ = h.restart();
    let head = h.ledger_head();
    let output = h.seed(&[AGENT], vec![]);
    assert!(output.halt.is_none());
    assert_eq!(h.ledger_head(), head);
    assert_eq!(h.list_grant(AGENT), None);
    assert_eq!(rows(&h, "enrollment_grants"), 1);
    h.verify();
}

/// X16, C.4.1: the list grant has no origin request. It is offered live to every proof of a list
/// of its agent and to no proof of a change (R5-144), is never ended by a request's terminal
/// move, and ends only by the owner's revoke.
#[test]
fn the_list_grant_has_no_origin_request() {
    let mut h = Harness::new("list-origin", isabelle());
    h.setup();
    let grant = h.list_grant(AGENT).expect("the list grant");
    let (request_id, output) = h.propose(1, "call-1");
    let job = job_for(&output, &request_id, ProofPurpose::Classification);
    assert!(offered_grants(&job).iter().all(|(g, _)| *g != grant));
    let _ = h.prove(&job, Outcome::Block, &[]);
    assert_eq!(h.state(&request_id), "blocked");
    assert_eq!(h.list_grant(AGENT), Some(grant.clone()));

    let (listed, job) = list(&mut h, "call-2");
    assert!(offered_grants(&job).contains(&(grant.clone(), false)));
    let _ = h.prove(&job, Outcome::Permit, &[&grant]);
    assert_eq!(h.state(&listed), "proving_fresh_permit");
    assert_eq!(h.list_grant(AGENT), Some(grant.clone()));

    let _ = h.revoke(&grant);
    assert_eq!(end_reason(&h, &grant).as_deref(), Some("revoked_by_owner"));
    h.kill();
    let stored = h.read(|r| r.grant(&id(&grant))).expect("the grant");
    assert_eq!(
        stored.origin,
        GrantOrigin::Enrollment {
            enrollment_id: id(AGENT)
        }
    );
    assert_eq!(
        stored.ended.map(|e| e.reason),
        Some(GrantEndReason::RevokedByOwner)
    );
    h.verify();
}

/// R5-144: the list grant is offered to no proof of a change: the classification job and the
/// fresh-permit job of a create carry no grant whose origin is an enrollment, and the
/// classification job of a list carries the list grant.
#[test]
fn the_list_grant_is_offered_to_a_list_and_to_no_change() {
    let mut h = Harness::new("list-offered", isabelle());
    h.setup();
    let enrolled = |job: &ProofJob| -> Vec<String> {
        job.facts
            .grants
            .iter()
            .filter(|f| matches!(f.grant.origin, GrantOrigin::Enrollment { .. }))
            .map(|f| f.grant.grant_id.as_str().to_owned())
            .collect()
    };
    let (created, output) = h.propose(1, "call-1");
    let job = job_for(&output, &created, ProofPurpose::Classification);
    assert!(enrolled(&job).is_empty(), "{:?}", enrolled(&job));
    let (_, approval, fresh) = h.approved(1, "call-2", "until_revoked");
    assert!(offered_grants(&fresh).contains(&(approval, false)));
    assert!(enrolled(&fresh).is_empty(), "{:?}", enrolled(&fresh));

    let grant = h.list_grant(AGENT).expect("the list grant");
    let (_, job) = list(&mut h, "call-3");
    assert_eq!(enrolled(&job), std::slice::from_ref(&grant));
    assert!(offered_grants(&job).contains(&(grant, false)));
    h.verify();
}

/// X16, R5-115: `select_calendars` ends the live grants that name a calendar it leaves out; a
/// grant that names no calendar, the agent's list grant and a list grant from a card, is never
/// ended by it.
#[test]
fn select_calendars_never_ends_a_grant_that_names_no_calendar() {
    let mut h = without_the_list_grant("list-select", isabelle());
    let card = pending_list(&mut h, "call-1");
    let (card_grant, _) = approve_list(&mut h, &card, "until_revoked");
    let _ = h.seed(&[OTHER], vec![]);
    let enrolled = h.list_grant(OTHER).expect("the other agent's list grant");
    let (_, named, _) = h.approved(1, "call-2", "one_request");

    let revision = h.snapshot()["accounts"][0]["revision"].clone();
    let answer = h.ok(
        "select_calendars",
        json!({"account_id": ACCOUNT, "expected_revision": revision, "selected": [DRAFTS],
               "agent_drafts": DRAFTS}),
    );
    assert_eq!(answer["account"]["revision"], json!(2));
    assert_eq!(end_reason(&h, &named).as_deref(), Some("authority_reduced"));
    assert_eq!(end_reason(&h, &card_grant), None);
    assert_eq!(end_reason(&h, &enrolled), None);
    assert!(h.live_grants().contains(&card_grant));
    assert_eq!(h.list_grant(OTHER), Some(enrolled));
    h.verify();
}

/// X16, R5-115: a disconnect ends the account's live grants `account_disconnected`; a grant
/// that names no calendar, the agent's list grant and a list grant from a card, names no
/// account and is never ended by it.
#[test]
fn a_disconnect_never_ends_a_grant_that_names_no_calendar() {
    let mut h = without_the_list_grant("list-disconnect", isabelle());
    let card = pending_list(&mut h, "call-1");
    let (card_grant, _) = approve_list(&mut h, &card, "until_revoked");
    let _ = h.seed(&[OTHER], vec![]);
    let enrolled = h.list_grant(OTHER).expect("the other agent's list grant");
    let (_, named, _) = h.approved(1, "call-2", "until_revoked");

    let revision = h.snapshot()["accounts"][0]["revision"].clone();
    let answer = h.ok(
        "disconnect_google",
        json!({"account_id": ACCOUNT, "expected_revision": revision,
               "revoke_provider_token": false}),
    );
    assert_eq!(answer["ended_grant_ids"], json!([named]));
    assert_eq!(
        end_reason(&h, &named).as_deref(),
        Some("account_disconnected")
    );
    assert_eq!(end_reason(&h, &card_grant), None);
    assert_eq!(end_reason(&h, &enrolled), None);
    assert_eq!(h.list_grant(OTHER), Some(enrolled));
    h.verify();
}

/// ct28. CD21 and the list cell of C.4.2 item 3 (R5-113): a list after the list grant was
/// revoked, under allow, gets a card whose scope names no calendar. It proposes until_revoked
/// with the Isabelle kind, with a provider or without one, and one_request with the synthetic
/// kind. Approving it makes a grant with purpose "" in `grants`, and the broker does not halt.
#[test]
fn a_list_after_its_grant_was_revoked_gets_a_card_that_names_no_calendar() {
    for (label, attachments, ceiling) in [
        ("ct28-isabelle", isabelle(), "until_revoked"),
        (
            "ct28-isabelle-no-provider",
            isabelle_without_provider(),
            "until_revoked",
        ),
        ("ct28-synthetic", synthetic(), "one_request"),
    ] {
        let mut h = without_the_list_grant(label, attachments);
        let request_id = pending_list(&mut h, "call-1");
        let card = h.details(&request_id)["card"].clone();
        assert_eq!(
            card["scope"],
            json!({"calendars": [], "window": null, "fields": null, "recipients": null,
                   "send_updates": null}),
            "{label}"
        );
        assert_eq!(proposed(&mut h, &request_id), ceiling, "{label}");
        let grants_before = rows(&h, "grants");
        let (grant, output) = approve_list(&mut h, &request_id, ceiling);
        assert!(output.halt.is_none(), "{label}");
        assert_eq!(rows(&h, "grants"), grants_before + 1, "{label}");
        let stored: (String, String) = h
            .raw()
            .query_row(
                "SELECT json_extract(record, '$.purpose'), json_extract(record, '$.tools[0]') \
                 FROM grants WHERE grant_id = ?1",
                [&grant],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("the grant is in grants");
        assert_eq!(stored, (String::new(), LIST.to_owned()), "{label}");
        assert!(h.running(), "{label}");
        h.kill();
        let request = h
            .read(|r| r.request(&id(&request_id)))
            .expect("the request");
        assert_eq!(
            request.row.scope.map(|s| s.calendars.len()),
            Some(0),
            "{label}"
        );
        let stored = h.read(|r| r.grant(&id(&grant))).expect("the grant");
        assert_eq!(
            stored.origin.request_id(),
            Some(&id(&request_id)),
            "{label}"
        );
        h.verify();
    }
}

/// ct34. BD5, R5-114: a one-request approval of a list card moves `approved -> cancelled` in
/// the pump of the approval's step, with no `ProofRecorded` and no `releases` row; the grant
/// ends `consumed`; the next list opens a new card.
#[test]
fn a_one_request_approval_of_a_list_cancels_it_and_consumes_the_grant() {
    let mut h = without_the_list_grant("ct34", isabelle());
    let request_id = pending_list(&mut h, "call-1");
    let proofs = rows(&h, "proof_reports");
    let _ = h.subscribe();
    let (grant, output) = approve_list(&mut h, &request_id, "one_request");
    assert_eq!(
        last_operations(&h),
        ["grant_ended", "counter_raised", "request_moved"]
    );
    let states: Vec<Value> = notices_of(&output, "request")
        .iter()
        .map(|n| n["change"]["request"]["status"]["state"].clone())
        .collect();
    assert_eq!(states, [json!("approved"), json!("cancelled")]);
    assert!(output.agent.is_empty(), "the cancel answered a call");
    assert_eq!(rows(&h, "proof_reports"), proofs);
    assert_eq!(rows(&h, "releases"), 0);
    assert_eq!(end_reason(&h, &grant).as_deref(), Some("consumed"));

    let next = pending_list(&mut h, "call-2");
    assert_ne!(next, request_id);
    assert_eq!(proposed(&mut h, &next), "until_revoked");
    h.verify();
}

/// ct35. BD5, C.4.1, V22, B.4: an until-revoked approval of a list card moves `approved ->
/// cancelled` with no fresh proof and keeps the grant live; the next list is offered the grant,
/// permitted at classification and completes with one `releases` row that names the grant,
/// which stays live; after a revoke the next list opens a card proposing until_revoked.
#[test]
fn an_until_revoked_approval_of_a_list_keeps_its_grant_for_the_next_list() {
    let mut h = without_the_list_grant("ct35", isabelle());
    let request_id = pending_list(&mut h, "call-1");
    let proofs = rows(&h, "proof_reports");
    let (grant, _) = approve_list(&mut h, &request_id, "until_revoked");
    assert_eq!(last_operations(&h), ["request_moved"]);
    assert_eq!(rows(&h, "proof_reports"), proofs);
    assert_eq!(rows(&h, "releases"), 0);
    assert!(h.live_grants().contains(&grant));
    assert_eq!(
        live_grant(&mut h, &grant)["term"],
        json!({"kind": "until_revoked", "expires_at": null})
    );

    let (next, job) = list(&mut h, "call-2");
    assert!(offered_grants(&job).contains(&(grant.clone(), false)));
    let output = h.prove(&job, Outcome::Permit, &[&grant]);
    let fresh = job_for(&output, &next, ProofPurpose::FreshPermit);
    assert_eq!(relied(&fresh), std::slice::from_ref(&grant));
    assert!(offered_grants(&fresh).contains(&(grant.clone(), false)));
    assert_eq!(h.state(&next), "proving_fresh_permit");
    let term = live_grant(&mut h, &grant)["term"].clone();
    released_under(&mut h, &fresh, &next, "call-2", &grant);
    assert_eq!(live_grant(&mut h, &grant)["term"], term);

    let _ = h.revoke(&grant);
    let after = pending_list(&mut h, "call-3");
    assert_eq!(proposed(&mut h, &after), "until_revoked");
    h.verify();
}

/// ct36. BD5, CD21, B.4: a session approval of a list card keeps the grant while the session
/// lives, and the next list in the session is permitted at classification and completes with
/// one `releases` row that names the grant, which stays live; after the session
/// ends its grant has ended and the next list opens a card; with no live session at the
/// decision, `session` is refused at `/params/duration`.
#[test]
fn a_session_approval_of_a_list_lives_with_its_session() {
    let mut h = without_the_list_grant("ct36", isabelle());
    let request_id = pending_list(&mut h, "call-1");
    let (grant, _) = approve_list(&mut h, &request_id, "session");
    assert_eq!(live_grant(&mut h, &grant)["term"]["kind"], json!("session"));

    let (next, job) = list(&mut h, "call-2");
    assert!(offered_grants(&job).contains(&(grant.clone(), false)));
    let output = h.prove(&job, Outcome::Permit, &[&grant]);
    let fresh = job_for(&output, &next, ProofPurpose::FreshPermit);
    assert_eq!(h.state(&next), "proving_fresh_permit");
    let term = live_grant(&mut h, &grant)["term"].clone();
    released_under(&mut h, &fresh, &next, "call-2", &grant);
    assert_eq!(live_grant(&mut h, &grant)["term"], term);

    let _ = h.disconnect(1);
    assert_eq!(
        end_reason(&h, &grant).as_deref(),
        Some("session_disconnected")
    );
    let _ = h.connect(1, AGENT);
    let card = pending_list(&mut h, "call-3");
    assert_eq!(proposed(&mut h, &card), "until_revoked");

    let _ = h.disconnect(1);
    let (response, output) = h.decide(&card, "approve", json!({"kind": "session"}));
    let refusal = error(&response);
    assert_eq!(refusal["code"], json!("invalid_params"));
    assert_eq!(refusal["detail"]["pointer"], json!("/params/duration"));
    assert!(output.jobs.is_empty());
    assert_eq!(h.state(&card), "pending_approval");
    h.verify();
}

/// The rows of Careful with `list_and_availability` in `ask`.
fn list_asks() -> Value {
    let mut rows =
        serde_json::to_value(fabric_desktop_contracts::owner::ProfileRows::CAREFUL).expect("rows");
    rows["list_and_availability"] = json!("ask");
    rows
}

/// Saves a custom profile with `rows`, acknowledging its expansion, and activates it.
fn activate_custom(h: &mut Harness, name: &str, rows: &Value) {
    let revision = h.snapshot()["profiles"]["revision"].clone();
    let save = |acknowledged: Value| {
        json!({"expected_revision": revision,
               "change": {"kind": "save_custom",
                          "profile": {"profile_id": null, "name": name, "rows": rows},
                          "acknowledged_expansion": acknowledged}})
    };
    let (response, _) = h.owner("save_profile", save(Value::Null));
    let answer = match response.get("error") {
        Some(refusal) => {
            assert_eq!(refusal["code"], json!("expansion_not_acknowledged"));
            h.ok(
                "save_profile",
                save(refusal["detail"]["expansion_digest"].clone()),
            )
        }
        None => result(&response),
    };
    let profile_id = answer["profiles"]["items"]
        .as_array()
        .expect("profiles")
        .iter()
        .find(|p| p["name"] == json!(name))
        .expect("the saved profile")["profile_id"]
        .as_str()
        .expect("a profile id")
        .to_owned();
    let _ = h.activate(&profile_id);
}

/// Asserts that `duration` is refused for the card `request_id` as longer than it proposes.
fn assert_longer_refused(h: &mut Harness, request_id: &str, duration: &str) {
    let (response, output) = h.decide(request_id, "approve", json!({"kind": duration}));
    let refusal = error(&response);
    assert_eq!(refusal["code"], json!("invalid_params"), "{duration}");
    assert_eq!(
        refusal["detail"]["pointer"],
        json!("/params/duration/kind"),
        "{duration}"
    );
    assert!(output.jobs.is_empty());
    assert_eq!(h.state(request_id), "pending_approval");
}

/// ct37. C.4.2 item 3, BD5, OD24: under a custom profile with `list_and_availability` in
/// `ask` a list card proposes one_request; `session` and `until_revoked` are refused at
/// `/params/duration/kind`; a one-request approval ends `cancelled` and the grant `consumed`.
#[test]
fn a_list_card_under_ask_proposes_one_request_only() {
    let mut h = without_the_list_grant("ct37", isabelle());
    activate_custom(&mut h, "Lists ask", &list_asks());
    let request_id = pending_list(&mut h, "call-1");
    assert_eq!(proposed(&mut h, &request_id), "one_request");
    assert_longer_refused(&mut h, &request_id, "session");
    assert_longer_refused(&mut h, &request_id, "until_revoked");
    let (grant, _) = approve_list(&mut h, &request_id, "one_request");
    assert_eq!(end_reason(&h, &grant).as_deref(), Some("consumed"));
    assert_eq!(rows(&h, "releases"), 0);
    h.verify();
}

/// ct38. BD5, the stale ceiling: a card under allow proposing until_revoked; the custom
/// profile with the list in `ask` is made active before the decision; `until_revoked` is
/// approved under the stored ceiling. The request ends `cancelled` with no fresh proof and no
/// second card, the grant live; the next list opens a card proposing one_request.
#[test]
fn a_stale_until_revoked_list_card_ends_cancelled_with_no_second_card() {
    let mut h = without_the_list_grant("ct38", isabelle());
    let request_id = pending_list(&mut h, "call-1");
    assert_eq!(proposed(&mut h, &request_id), "until_revoked");
    activate_custom(&mut h, "Lists ask", &list_asks());
    let _ = h.subscribe();
    let (grant, output) = approve_list(&mut h, &request_id, "until_revoked");
    assert_eq!(last_operations(&h), ["request_moved"]);
    let states: Vec<Value> = notices_of(&output, "request")
        .iter()
        .map(|n| n["change"]["request"]["status"]["state"].clone())
        .collect();
    assert_eq!(states, [json!("approved"), json!("cancelled")]);
    assert!(h.live_grants().contains(&grant));
    let next = pending_list(&mut h, "call-2");
    assert_eq!(proposed(&mut h, &next), "one_request");
    h.verify();
}
