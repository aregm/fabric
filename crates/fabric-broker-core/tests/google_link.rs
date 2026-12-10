//! The account link (phase 2 design D.8.1, D.8.2; rulings R8-9, R8-39 to R8-42, R8-46, R8-50,
//! R8-52, R8-54 to R8-56): `connect_google`, the sign-in's outcome, and the link jobs they hand
//! out.
//!
//! Every Google account here is made by the broker: `connect_google`, then the `Connect` it
//! hands out answered by hand with `Input::Connected`. No account is written by hand.

#![cfg(debug_assertions)]

mod common;

use common::*;
use fabric_broker_core::ports::{
    AccountSignal, AccountSignalKind, AttemptReport, AuthLostCause, ConnectOrder, ConnectOutcome,
    ConnectProblem, ConnectResult, FlowName, ListAnswer, ListDone, ListOrder, ListedCalendarEntry,
    ReadBack, ReadFailure, ReconcileDone, RevokeOutcome, SystemProofJob, UnlinkOrder,
};
use fabric_broker_core::{
    Attachments, Input, Job, Output, ProviderKind, RECONCILE_FIRST_READ_DELAY_MS,
};
use fabric_desktop_contracts::owner::AccountState;
use fabric_desktop_contracts::scalar::{Email, IanaZone};
use fabric_storage::{ProviderAccountRow, RevocationState, SystemAction};
use serde_json::{Value, json};

/// Google's names of the five scopes, in the port's order.
const FIVE: [&str; 5] = [
    "openid",
    "email",
    "https://www.googleapis.com/auth/calendar.calendarlist.readonly",
    "https://www.googleapis.com/auth/calendar.freebusy",
    "https://www.googleapis.com/auth/calendar.events",
];
/// The fixed answer to `connect_google` in a run without Google (`frames::CONNECT_GOOGLE_MESSAGE`).
const CONNECT_GOOGLE_TEXT: &str = "This run of Fabric Calendar is not set up for Google, so it cannot start a sign-in. Nothing was changed.";
/// The refusal of an account with no provider account.
const NOT_GOOGLE: &str = "This account is not a Google account.";
/// The refusal of a new account past the owner's budget.
const NO_ROOM: &str = "Fabric Calendar has no room left for another account. Disconnecting an account does not make room; deleting a group or taking back a permission can.";
/// When the refresh token of a passing outcome ends.
const TOKEN_ENDS_MS: i64 = 1_800_000_000_000;

/// Attachments with Google as the provider and a ready Isabelle prover.
fn google() -> Attachments {
    Attachments {
        provider: Some(ProviderKind::Google),
        ..isabelle()
    }
}

/// A Google run with the seeded agent and practice account, subscribed.
fn google_run(label: &str) -> Harness {
    let mut h = Harness::new(label, google());
    h.setup();
    let _ = h.subscribe();
    h
}

/// A link job of an output, as the tests compare it.
#[derive(Debug, PartialEq)]
enum Link {
    Connect(ConnectOrder),
    Supersede(FlowName),
    Forget(String),
    Unlink(UnlinkOrder),
}

/// The link jobs in `output`, in order: all four kinds.
fn link_jobs(output: &Output) -> Vec<Link> {
    output
        .jobs
        .iter()
        .filter_map(|job| match job {
            Job::Connect(order) => Some(Link::Connect(order.clone())),
            Job::Supersede(flow) => Some(Link::Supersede(flow.clone())),
            Job::Forget(account_id) => Some(Link::Forget(account_id.as_str().to_owned())),
            Job::Unlink(order) => Some(Link::Unlink(order.clone())),
            _ => None,
        })
        .collect()
}

/// The one `Connect` of `output`, which hands out no other link job but a `Supersede`.
fn connect_of(output: &Output) -> ConnectOrder {
    let orders: Vec<ConnectOrder> = link_jobs(output)
        .into_iter()
        .filter_map(|job| match job {
            Link::Connect(order) => Some(order),
            Link::Supersede(_) => None,
            Link::Forget(_) => panic!("a connect_google hands out no Forget"),
            Link::Unlink(_) => panic!("a connect_google hands out no Unlink"),
        })
        .collect();
    assert_eq!(orders.len(), 1, "one Connect");
    orders.into_iter().next().expect("a Connect")
}

/// `connect_google` with `account_id`; returns the response and the whole output.
fn connect(h: &mut Harness, account_id: Option<&str>) -> (Value, Output) {
    h.owner("connect_google", json!({ "account_id": account_id }))
}

/// `connect_google` that must be accepted; returns its result and the `Connect` it handed out.
fn connected_google(h: &mut Harness, account_id: Option<&str>) -> (Value, ConnectOrder) {
    let (response, output) = connect(h, account_id);
    assert!(output.halt.is_none());
    (result(&response), connect_of(&output))
}

/// The flow `order` names.
fn flow(order: &ConnectOrder) -> FlowName {
    FlowName {
        account_id: order.account_id.clone(),
        generation: order.generation,
    }
}

/// A sign-in's outcome `result` for `order`.
fn outcome(h: &mut Harness, order: &ConnectOrder, result: ConnectResult) -> Output {
    let output = h.handle(Input::Connected(ConnectOutcome {
        account_id: order.account_id.clone(),
        generation: order.generation,
        result,
    }));
    assert!(output.halt.is_none());
    output
}

/// The address of `subject`.
fn email_of(subject: &str) -> String {
    format!("{subject}@example.com")
}

/// A `Connected` for `order` that passes every check, as `subject`.
fn passing(order: &ConnectOrder, subject: &str) -> ConnectResult {
    ConnectResult::Connected {
        subject: subject.to_owned(),
        email: Email::new(email_of(subject)).expect("an address"),
        scopes: FIVE.iter().map(|s| (*s).to_owned()).collect(),
        refresh_token_ends_at_ms: Some(TOKEN_ENDS_MS),
        token_ref: format!("refresh-token-v1.{}", order.account_id.as_str()),
    }
}

/// A new account made connected as `subject` by the broker; returns its id.
fn connected_account(h: &mut Harness, subject: &str) -> String {
    let (_, order) = connected_google(h, None);
    let _ = outcome(h, &order, passing(&order, subject));
    let account_id = order.account_id.as_str().to_owned();
    assert_eq!(account(h, &account_id)["state"], json!("connected"));
    account_id
}

/// The stored record of `account_id`, read with a second connection.
fn account(h: &Harness, account_id: &str) -> Value {
    let record: String = h
        .raw()
        .query_row(
            "SELECT record FROM accounts WHERE account_id = ?1",
            [account_id],
            |row| row.get(0),
        )
        .expect("the account");
    serde_json::from_str(&record).expect("a JSON record")
}

/// The stored provider account of `account_id`, read with a second connection.
fn provider(h: &Harness, account_id: &str) -> ProviderAccountRow {
    let record: String = h
        .raw()
        .query_row(
            "SELECT record FROM provider_accounts WHERE account_id = ?1",
            [account_id],
            |row| row.get(0),
        )
        .expect("the provider account");
    serde_json::from_str(&record).expect("a provider account record")
}

/// The number of rows of `table`.
fn rows(h: &Harness, table: &str) -> i64 {
    h.raw()
        .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .expect("count the rows")
}

/// The revocation epoch.
fn epoch(h: &Harness) -> i64 {
    h.raw()
        .query_row(
            "SELECT value FROM counters WHERE name = 'revocation_epoch'",
            [],
            |row| row.get(0),
        )
        .expect("the revocation epoch")
}

/// The kinds of the notices in `output`, in order.
fn kinds(output: &Output) -> Vec<String> {
    notices(output)
        .iter()
        .map(|n| n["change"]["kind"].as_str().expect("a kind").to_owned())
        .collect()
}

/// Asserts the notices of an applied commit: the provider account's notice exactly when
/// `provider_notice` (the owner's entry changed), then the account's, which is the last and
/// carries `state`. Returns the account notice.
fn assert_account_last(output: &Output, state: &str, provider_notice: bool) -> Value {
    let kinds = kinds(output);
    if provider_notice {
        assert_eq!(kinds, ["provider_account", "account"]);
    } else {
        assert_eq!(kinds, ["account"]);
    }
    let last = notices(output).pop().expect("a notice");
    assert_eq!(last["change"]["account"]["state"], json!(state));
    last
}

/// The refusal of `response`, with `code` and `message`.
fn refused_with(response: &Value, code: &str, message: &str) -> Value {
    let refusal = error(response);
    assert_eq!(refusal["code"], json!(code), "{response}");
    assert_eq!(refusal["message"], json!(message), "{response}");
    refusal
}

/// The list proofs in `output`.
fn list_proofs(output: &Output) -> Vec<SystemProofJob> {
    system_jobs(output)
        .into_iter()
        .filter(|j| matches!(j.action, SystemAction::ListCalendars { .. }))
        .collect()
}

/// The number of list proofs in `output` that list `account_id`.
fn proofs_of(output: &Output, account_id: &str) -> usize {
    list_proofs(output)
        .iter()
        .filter(|j| {
            j.action
                == SystemAction::ListCalendars {
                    account_id: id(account_id),
                }
        })
        .count()
}

/// The entry of a snapshot member `member` whose `account_id` is `account_id`.
fn snapshot_entry(h: &mut Harness, member: &str, account_id: &str) -> Value {
    h.snapshot()[member]
        .as_array()
        .expect("a list")
        .iter()
        .find(|a| a["account_id"] == json!(account_id))
        .cloned()
        .unwrap_or_else(|| panic!("no {member} entry of {account_id}"))
}

// Without Google.

/// R8-56, R8-6: in a practice run, in a run with no provider, in a run with nothing attached
/// and in the synthetic run, `connect_google` is refused `unknown_method` with its fixed text, with
/// no account id and with one. It is not stored: the same command id is answered the same way
/// again and can then name another command. Nothing is committed and no link job leaves.
#[test]
fn connect_google_without_google_is_unknown_method_and_not_stored() {
    let runs = [
        ("gl-practice", isabelle()),
        ("gl-no-provider", isabelle_without_provider()),
        ("gl-nothing", no_prover()),
        ("gl-synthetic", synthetic()),
    ];
    for (name, attachments) in runs {
        let mut h = Harness::new(name, attachments);
        h.setup();
        let head = h.ledger_head();
        for params in [json!({"account_id": null}), json!({"account_id": ACCOUNT})] {
            let (first, output) = h.send("command-connect", "connect_google", params.clone());
            let refusal = refused_with(&first, "unknown_method", CONNECT_GOOGLE_TEXT);
            assert!(refusal["detail"].is_null(), "{name}: {refusal}");
            assert!(notices(&output).is_empty(), "{name}");
            assert!(link_jobs(&output).is_empty(), "{name}");
            let (again, _) = h.send("command-connect", "connect_google", params);
            assert_eq!(again, first, "{name}: answered the same way again");
            assert_eq!(h.ledger_head(), head, "{name}: nothing is committed");
        }
        assert_eq!(rows(&h, "provider_accounts"), 0, "{name}");
        let (other, _) = h.send(
            "command-connect",
            "save_group",
            json!({"expected_revision": 0, "change": {"kind": "save", "recipient_set_id": null,
                   "definition": {"name": "Team", "members": [], "domains": []}}}),
        );
        let _ = result(&other);
        h.verify();
    }
}

// A new account and the placeholder.

/// R8-39, D.8.1: with no account id and no placeholder, `connect_google` makes one account at
/// revision 1, `awaiting_consent`, with no address and no calendars, and its provider account
/// at revision 1 and generation 1 with no subject and nothing else, in one commit whose account
/// put comes before the provider put. The revocation epoch rises once; the provider account's
/// notice comes first and the account's last, and that is the answer's `commit_sequence`.
/// Exactly one `Connect` leaves, at generation 1, with no subject and the subjects of the other
/// accounts. The snapshot shows the account and its provider account entry.
#[test]
fn a_new_account_is_awaiting_consent_at_revision_1_and_generation_1() {
    let mut h = google_run("gl-new");
    let other = connected_account(&mut h, "subject-other");
    let (epoch_before, head) = (epoch(&h), h.ledger_head());
    let (response, output) = connect(&mut h, None);
    let answer = result(&response);
    let account_id = answer["account"]["account_id"]
        .as_str()
        .expect("an id")
        .to_owned();
    assert_ne!(account_id, other);
    assert_eq!(
        answer["account"],
        json!({"account_id": account_id, "revision": 1, "state": "awaiting_consent",
               "email": null, "calendars": []})
    );
    assert_eq!(account(&h, &account_id), answer["account"]);
    assert_eq!(
        provider(&h, &account_id),
        ProviderAccountRow {
            account_id: id(&account_id),
            revision: 1,
            provider: "google".to_owned(),
            subject: None,
            granted_scopes: Vec::new(),
            token_ref: None,
            connect_generation: 1,
            state_before_connect: None,
            connected_at_ms: None,
            refresh_token_ends_at_ms: None,
            calendars_listed_at_ms: None,
            last_connect_problem: None,
            auth_lost: None,
            revocation: None,
            last_list_problem: None,
            missing_scope: None,
        }
    );
    assert_eq!(epoch(&h), epoch_before + 1, "the epoch rises once");
    assert_eq!(kinds(&output), ["provider_account", "account"]);
    assert_eq!(
        notices(&output)[1]["sequence"],
        answer["commit_sequence"],
        "the account's notice is the answer's commit_sequence"
    );
    assert_eq!(h.ledger_head(), head + 1, "one commit");
    let ledger = h.ledger();
    let row = ledger.last().expect("a row");
    assert_eq!(row.operation_type, "owner.connect_google");
    let operations = h.operations(row.seq);
    let at = |op: &str| operations.iter().position(|o| o == op).expect(op);
    assert!(
        at("account_put") < at("provider_account_put"),
        "{operations:?}"
    );
    assert_eq!(
        link_jobs(&output),
        [Link::Connect(ConnectOrder {
            account_id: id(&account_id),
            generation: 1,
            subject: None,
            known_subjects: vec!["subject-other".to_owned()],
        })]
    );
    assert_eq!(rows(&h, "provider_accounts"), 2);
    assert_eq!(
        snapshot_entry(&mut h, "accounts", &account_id),
        answer["account"]
    );
    assert_eq!(
        snapshot_entry(&mut h, "provider_accounts", &account_id),
        json!({"account_id": account_id, "last_connect_problem": null,
               "last_list_problem": null, "missing_scope": null,
               "refresh_token_ends_at": null, "revocation": "not_requested"})
    );
    h.verify();
}

/// CO2, D.8.1 item 4: a second `connect_google` with no account id while the first account has
/// no subject reuses it: no second account, its generation and revisions rise by one, and the
/// step's jobs are the `Supersede` of the older flow, then the new `Connect`. The stored
/// `state_before_connect` stays null: the account was `awaiting_consent` (R8-40).
#[test]
fn a_second_connect_reuses_the_placeholder_and_supersedes_its_flow() {
    let mut h = google_run("gl-placeholder");
    let (first, order) = connected_google(&mut h, None);
    let (second, output) = connect(&mut h, None);
    let second = result(&second);
    assert_eq!(
        second["account"]["account_id"],
        first["account"]["account_id"]
    );
    assert_eq!(second["account"]["revision"], json!(2));
    assert_eq!(second["account"]["state"], json!("awaiting_consent"));
    assert_eq!(rows(&h, "accounts"), 2, "the practice account and one more");
    assert_eq!(rows(&h, "provider_accounts"), 1);
    let next = ConnectOrder {
        generation: 2,
        ..order.clone()
    };
    assert_eq!(
        link_jobs(&output),
        [Link::Supersede(flow(&order)), Link::Connect(next)]
    );
    let row = provider(&h, order.account_id.as_str());
    assert_eq!((row.revision, row.connect_generation), (2, 2));
    assert_eq!(row.state_before_connect, None);
    h.verify();
}

/// D.8.1 item 4: a `Connect` of one account while another account's sign-in is under way sends
/// that sign-in's `Supersede` to the unlink worker, then its own `Connect` to the sign-in
/// worker, in that order in the step's jobs.
#[test]
fn a_new_connect_sends_a_supersede_job_to_the_unlink_worker_and_its_connect_to_the_sign_in_worker()
{
    let mut h = google_run("gl-supersede");
    let a = connected_account(&mut h, "subject-a");
    let (_, placeholder) = connected_google(&mut h, None);
    assert_eq!(placeholder.known_subjects, ["subject-a"]);
    let (response, output) = connect(&mut h, Some(&a));
    let _ = result(&response);
    assert_eq!(
        link_jobs(&output),
        [
            Link::Supersede(flow(&placeholder)),
            Link::Connect(ConnectOrder {
                account_id: id(&a),
                generation: 2,
                subject: Some("subject-a".to_owned()),
                known_subjects: Vec::new(),
            }),
        ]
    );
    h.verify();
}

// A reconnect.

/// R8-56, D.8.1 item 2: an account id that names no account is `not_found`; the practice
/// account, which has no provider account, is refused at `/params/account_id`. Each refusal is
/// stored by its own row and changes no account, provider account or counter, and no link job
/// leaves.
#[test]
fn a_reconnect_of_no_account_or_of_the_practice_account_is_refused() {
    let mut h = google_run("gl-refused");
    let epoch_before = epoch(&h);
    let (response, output) = connect(&mut h, Some("acct-none"));
    assert_eq!(error(&response)["code"], json!("not_found"));
    assert!(link_jobs(&output).is_empty());
    let (response, output) = connect(&mut h, Some(ACCOUNT));
    let refusal = refused_with(&response, "invalid_params", NOT_GOOGLE);
    assert_eq!(refusal["detail"]["pointer"], json!("/params/account_id"));
    assert!(link_jobs(&output).is_empty());
    assert!(notices(&output).is_empty());
    assert_eq!(epoch(&h), epoch_before);
    assert_eq!(rows(&h, "provider_accounts"), 0);
    let operations: Vec<String> = h
        .ledger()
        .into_iter()
        .rev()
        .take(2)
        .map(|row| row.operation_type)
        .collect();
    assert_eq!(operations, ["owner.refused", "owner.refused"]);
    h.verify();
}

/// D.8.1, R8-40: a reconnect of a connected account stores `connected` as the state before the
/// sign-in, raises the generation and both revisions, and makes the account
/// `awaiting_consent`; a second reconnect while it is `awaiting_consent` keeps the stored
/// `connected` and supersedes the first.
#[test]
fn a_reconnect_keeps_the_state_before_and_a_second_one_keeps_it_again() {
    let mut h = google_run("gl-reconnect");
    let a = connected_account(&mut h, "subject-a");
    let before = provider(&h, &a);
    let revision = account(&h, &a)["revision"].as_u64().expect("a revision");
    let epoch_before = epoch(&h);
    let (answer, first) = connected_google(&mut h, Some(&a));
    assert_eq!(answer["account"]["state"], json!("awaiting_consent"));
    assert_eq!(answer["account"]["revision"], json!(revision + 1));
    assert_eq!(epoch(&h), epoch_before + 1);
    let row = provider(&h, &a);
    assert_eq!(row.revision, before.revision + 1);
    assert_eq!(row.connect_generation, before.connect_generation + 1);
    assert_eq!(
        row.state_before_connect,
        Some(fabric_desktop_contracts::owner::AccountState::Connected)
    );
    assert_eq!(row.token_ref, before.token_ref, "the token is still named");
    assert_eq!(first.subject.as_deref(), Some("subject-a"));

    let (response, output) = connect(&mut h, Some(&a));
    let _ = result(&response);
    let row = provider(&h, &a);
    assert_eq!(row.connect_generation, before.connect_generation + 2);
    assert_eq!(
        row.state_before_connect,
        Some(fabric_desktop_contracts::owner::AccountState::Connected),
        "never awaiting_consent"
    );
    assert_eq!(link_jobs(&output)[0], Link::Supersede(flow(&first)));
    h.verify();
}

/// A list entry of a primary calendar.
fn primary_entry() -> ListedCalendarEntry {
    ListedCalendarEntry {
        provider_calendar_id: "primary@example.com".to_owned(),
        name: label("Primary"),
        access_role: "owner".to_owned(),
        is_primary: true,
        time_zone: IanaZone::new("Europe/Berlin").expect("a zone"),
    }
}

/// R8-50: a reconnect of a `connected` account ends its list order in flight. After the
/// reconnect the new sign-in's passing outcome hands out a list proof, which an order still in
/// flight would swallow; then the late answer of the old order writes nothing.
#[test]
fn a_reconnect_of_a_connected_account_drops_its_list_in_flight() {
    let mut h = google_run("gl-reconnect-list");
    let (_, order) = connected_google(&mut h, None);
    let answered = outcome(&mut h, &order, passing(&order, "subject-a"));
    let proofs = list_proofs(&answered);
    assert_eq!(proofs.len(), 1, "the outcome asks for the list");
    let permitted = h.prove_system(system_done(&proofs[0], Outcome::Permit));
    let lists = list_orders(&permitted);
    assert_eq!(lists.len(), 1, "a list order in flight");

    let (_, again) = connected_google(&mut h, Some(order.account_id.as_str()));
    let answered = outcome(&mut h, &again, passing(&again, "subject-a"));
    assert_eq!(
        list_proofs(&answered).len(),
        1,
        "no list is in flight, so the new connection is listed"
    );

    let head = h.ledger_head();
    let late = h.handle(Input::Listed(ListDone {
        order_id: lists[0].order_id,
        account_id: lists[0].account_id.clone(),
        answer: ListAnswer::Listed(vec![primary_entry()]),
        finished_at_ms: h.now,
        account_signal: None,
    }));
    assert!(late.halt.is_none());
    assert!(notices(&late).is_empty());
    assert!(list_orders(&late).is_empty());
    assert_eq!(
        h.ledger_head(),
        head,
        "the old order's answer changes nothing"
    );
    h.verify();
}

/// The list orders in `output`.
fn list_orders(output: &Output) -> Vec<ListOrder> {
    output
        .jobs
        .iter()
        .filter_map(|j| match j {
            Job::List(order) => Some(order.clone()),
            _ => None,
        })
        .collect()
}

/// R8-50: a reconnect of a `connected` account ends its list proof in flight, job and all. The
/// new sign-in's passing outcome starts a new list proof; the old proof's late Permit then
/// changes nothing: no list order and no new list proof leave, and the new proof is still the
/// one in flight, whose Permit sends the one list order.
#[test]
fn a_reconnect_of_a_connected_account_drops_its_list_proof_in_flight() {
    let mut h = google_run("gl-reconnect-proof");
    let (_, order) = connected_google(&mut h, None);
    let answered = outcome(&mut h, &order, passing(&order, "subject-a"));
    let old = list_proofs(&answered);
    assert_eq!(old.len(), 1, "a list proof in flight");

    let (_, again) = connected_google(&mut h, Some(order.account_id.as_str()));
    let answered = outcome(&mut h, &again, passing(&again, "subject-a"));
    let new = list_proofs(&answered);
    assert_eq!(new.len(), 1, "the new connection's list proof");

    let head = h.ledger_head();
    let late = h.prove_system(system_done(&old[0], Outcome::Permit));
    assert!(late.halt.is_none());
    assert!(list_orders(&late).is_empty(), "the old proof sent an order");
    assert!(
        list_proofs(&late).is_empty(),
        "the old proof restarted the list"
    );
    assert_eq!(
        h.ledger_head(),
        head,
        "the old proof's result is not recorded"
    );

    let permitted = h.prove_system(system_done(&new[0], Outcome::Permit));
    assert_eq!(
        list_orders(&permitted).len(),
        1,
        "the new proof sends the order"
    );
    h.verify();
}

// The budget.

/// A recipient set definition of `members` addresses of 320 bytes, all different by `tag`.
fn long_definition(tag: &str, members: usize) -> Value {
    let label = |c: char| c.to_string().repeat(63);
    let domain = format!(
        "{}.{}.{}.{}",
        label('d'),
        label('e'),
        label('f'),
        label('g')
    );
    let members: Vec<String> = (0..members)
        .map(|n| format!("{:a>64}@{domain}", format!("{tag}{n}")))
        .collect();
    assert!(members.iter().all(|m| m.len() == 320));
    json!({"name": format!("{tag:x>200}"), "members": members, "domains": []})
}

/// Saves new recipient sets of `members` addresses until the budget refuses one.
fn fill(h: &mut Harness, prefix: &str, members: usize) {
    for n in 0.. {
        let (response, _) = h.owner(
            "save_group",
            json!({"expected_revision": 0,
                   "change": {"kind": "save", "recipient_set_id": null,
                              "definition": long_definition(&format!("{prefix}{n}"), members)}}),
        );
        if response.get("error").is_some() {
            assert_eq!(error(&response)["code"], json!("invalid_params"));
            return;
        }
        assert!(n < 2_000, "the sets were never bounded");
    }
}

/// Asserts that a new account is refused for the budget and stores nothing: no account, no
/// provider account, no epoch, no notice and no link job.
fn assert_no_room(h: &mut Harness) {
    let (accounts, providers, epoch_before) =
        (rows(h, "accounts"), rows(h, "provider_accounts"), epoch(h));
    let (response, output) = connect(h, None);
    assert!(output.halt.is_none());
    let refusal = refused_with(&response, "invalid_params", NO_ROOM);
    assert_eq!(refusal["detail"]["pointer"], json!("/params/account_id"));
    assert!(notices(&output).is_empty());
    assert!(link_jobs(&output).is_empty());
    assert_eq!(rows(h, "accounts"), accounts);
    assert_eq!(rows(h, "provider_accounts"), providers);
    assert_eq!(epoch(h), epoch_before);
}

/// D.11, R8-9, R8-56: each account with a provider account counts at the account reserve from
/// the commit that makes it. With the owner's records filled up to the budget beside a
/// placeholder, a reuse of the placeholder is accepted; once it is connected, a new account is
/// refused at `/params/account_id` and stores nothing, while a reconnect is accepted; a
/// disconnected Google account still counts, so a new account is still refused.
#[test]
fn a_connect_past_the_budget_is_refused_and_stores_nothing() {
    let mut h = google_run("gl-budget");
    let (_, first) = connected_google(&mut h, None);
    let account_id = first.account_id.as_str().to_owned();
    // The schema's largest recipient set no longer fits beside the placeholder's reserve.
    let (response, _) = h.owner(
        "save_group",
        json!({"expected_revision": 0,
               "change": {"kind": "save", "recipient_set_id": null,
                          "definition": long_definition("max", 2000)}}),
    );
    assert_eq!(
        error(&response)["code"],
        json!("invalid_params"),
        "the placeholder counts from its commit"
    );
    fill(&mut h, "big", 200);
    fill(&mut h, "small", 1);

    let (_, reuse) = connected_google(&mut h, None);
    assert_eq!(
        reuse.account_id, first.account_id,
        "the placeholder is reused"
    );
    let _ = outcome(&mut h, &reuse, passing(&reuse, "subject-a"));
    assert_eq!(account(&h, &account_id)["state"], json!("connected"));

    assert_no_room(&mut h);
    let (_, reconnect) = connected_google(&mut h, Some(&account_id));
    let _ = outcome(&mut h, &reconnect, ConnectResult::ConsentDenied);
    let revision = account(&h, &account_id)["revision"].clone();
    let _ = h.ok(
        "disconnect_google",
        json!({"account_id": account_id, "expected_revision": revision,
               "revoke_provider_token": false}),
    );
    assert_eq!(account(&h, &account_id)["state"], json!("disconnected"));
    assert_no_room(&mut h);
    h.verify();
}

// The outcomes.

/// One row of R8-54's table.
struct Case {
    name: &'static str,
    /// The order is a reconnect of a connected account; otherwise of a new account.
    reconnect: bool,
    result: fn(&ConnectOrder) -> ConnectResult,
    state: &'static str,
    problem: Option<&'static str>,
    missing_scope: Option<&'static str>,
    forget: bool,
}

/// A passing `Connected` with its scopes replaced by `scopes`.
fn with_scopes(order: &ConnectOrder, scopes: &[&str]) -> ConnectResult {
    match passing(order, "subject-a") {
        ConnectResult::Connected {
            subject,
            email,
            refresh_token_ends_at_ms,
            token_ref,
            ..
        } => ConnectResult::Connected {
            subject,
            email,
            scopes: scopes.iter().map(|s| (*s).to_owned()).collect(),
            refresh_token_ends_at_ms,
            token_ref,
        },
        _ => unreachable!("a passing outcome is Connected"),
    }
}

/// A passing `Connected` as `subject`, with the token named `token_ref`.
fn connected_as(order: &ConnectOrder, subject: &str, token_ref: &str) -> ConnectResult {
    match passing(order, "subject-a") {
        ConnectResult::Connected {
            email,
            scopes,
            refresh_token_ends_at_ms,
            ..
        } => ConnectResult::Connected {
            subject: subject.to_owned(),
            email,
            scopes,
            refresh_token_ends_at_ms,
            token_ref: token_ref.to_owned(),
        },
        _ => unreachable!("a passing outcome is Connected"),
    }
}

/// A partial grant missing `labels`.
fn partial(labels: &[&str]) -> ConnectResult {
    ConnectResult::PartialGrant {
        missing: labels.iter().map(|l| (*l).to_owned()).collect(),
    }
}

/// One row of the table.
fn case(
    name: &'static str,
    reconnect: bool,
    result: fn(&ConnectOrder) -> ConnectResult,
    state: &'static str,
    problem: Option<&'static str>,
    missing_scope: Option<&'static str>,
    forget: bool,
) -> Case {
    Case {
        name,
        reconnect,
        result,
        state,
        problem,
        missing_scope,
        forget,
    }
}

/// Every applied outcome but a passing `Connected` (R8-41, R8-42, R8-54, R8-55).
fn failed_cases() -> Vec<Case> {
    const CALENDAR_LIST: &str = "https://www.googleapis.com/auth/calendar.calendarlist.readonly";
    const FREEBUSY: &str = "https://www.googleapis.com/auth/calendar.freebusy";
    const EVENTS: &str = "https://www.googleapis.com/auth/calendar.events";
    vec![
        case(
            "consent denied",
            false,
            |_| ConnectResult::ConsentDenied,
            "consent_denied",
            None,
            None,
            false,
        ),
        case(
            "consent denied, reconnect",
            true,
            |_| ConnectResult::ConsentDenied,
            "consent_denied",
            None,
            None,
            true,
        ),
        case(
            "partial: address",
            false,
            |_| partial(&["address"]),
            "partial_grant",
            None,
            Some("email"),
            false,
        ),
        case(
            "partial: calendar_list",
            false,
            |_| partial(&["calendar_list"]),
            "partial_grant",
            None,
            Some(CALENDAR_LIST),
            false,
        ),
        case(
            "partial: availability",
            false,
            |_| partial(&["availability"]),
            "partial_grant",
            None,
            Some(FREEBUSY),
            false,
        ),
        case(
            "partial: events",
            false,
            |_| partial(&["events"]),
            "partial_grant",
            None,
            Some(EVENTS),
            false,
        ),
        case(
            "partial: two labels",
            false,
            |_| partial(&["events", "calendar_list"]),
            "partial_grant",
            None,
            Some(CALENDAR_LIST),
            false,
        ),
        case(
            "partial: an unknown label",
            false,
            |_| partial(&["mystery"]),
            "partial_grant",
            None,
            None,
            false,
        ),
        case(
            "partial, reconnect",
            true,
            |_| partial(&["events"]),
            "partial_grant",
            None,
            Some(EVENTS),
            true,
        ),
        case(
            "mismatch, new account",
            false,
            |_| ConnectResult::AccountMismatch,
            "account_mismatch",
            Some("already_an_account"),
            None,
            false,
        ),
        case(
            "mismatch, reconnect",
            true,
            |_| ConnectResult::AccountMismatch,
            "account_mismatch",
            None,
            None,
            true,
        ),
        case(
            "cancelled",
            false,
            |_| ConnectResult::Cancelled(ConnectProblem::Network),
            "cancelled",
            Some("network"),
            None,
            false,
        ),
        case(
            "cancelled, reconnect",
            true,
            |_| ConnectResult::Cancelled(ConnectProblem::TimedOut),
            "cancelled",
            Some("timed_out"),
            None,
            true,
        ),
        case(
            "check: a subject another account has",
            false,
            |o| passing(o, "subject-other"),
            "account_mismatch",
            Some("already_an_account"),
            None,
            true,
        ),
        case(
            "check: another subject on a reconnect",
            true,
            |o| passing(o, "subject-b"),
            "account_mismatch",
            None,
            None,
            true,
        ),
        case(
            "check: a scope too many",
            false,
            |o| {
                with_scopes(
                    o,
                    &[
                        FIVE[0],
                        FIVE[1],
                        FIVE[2],
                        FIVE[3],
                        FIVE[4],
                        "https://www.googleapis.com/auth/drive",
                    ],
                )
            },
            "cancelled",
            Some("unexpected_scope"),
            None,
            true,
        ),
        case(
            "check: a scope missing",
            false,
            |o| with_scopes(o, &[FIVE[0], FIVE[1], FIVE[2], FIVE[4]]),
            "partial_grant",
            None,
            Some(FREEBUSY),
            true,
        ),
        case(
            "check: openid missing",
            false,
            |o| with_scopes(o, &[FIVE[1], FIVE[2], FIVE[3], FIVE[4]]),
            "cancelled",
            Some("identity_check_failed"),
            None,
            true,
        ),
        case(
            "check: openid and a labelled scope missing",
            false,
            |o| with_scopes(o, &[FIVE[1], FIVE[2], FIVE[4]]),
            "cancelled",
            Some("identity_check_failed"),
            None,
            true,
        ),
        case(
            "check: a scope too many and openid missing",
            false,
            |o| {
                with_scopes(
                    o,
                    &[
                        FIVE[1],
                        FIVE[2],
                        FIVE[3],
                        FIVE[4],
                        "https://www.googleapis.com/auth/drive",
                    ],
                )
            },
            "cancelled",
            Some("unexpected_scope"),
            None,
            true,
        ),
        case(
            "check: a scope missing, reconnect",
            true,
            |o| with_scopes(o, &[FIVE[0], FIVE[1], FIVE[3], FIVE[4]]),
            "partial_grant",
            None,
            Some(CALENDAR_LIST),
            true,
        ),
        case(
            "check: a subject of 256 bytes",
            false,
            |o| {
                connected_as(
                    o,
                    &"s".repeat(256),
                    &format!("refresh-token-v1.{}", o.account_id.as_str()),
                )
            },
            "cancelled",
            Some("identity_check_failed"),
            None,
            true,
        ),
        case(
            "check: a subject with a control character",
            false,
            |o| {
                connected_as(
                    o,
                    "subject\u{7}a",
                    &format!("refresh-token-v1.{}", o.account_id.as_str()),
                )
            },
            "cancelled",
            Some("identity_check_failed"),
            None,
            true,
        ),
        case(
            "check: a subject with a space",
            false,
            |o| {
                connected_as(
                    o,
                    "subject a",
                    &format!("refresh-token-v1.{}", o.account_id.as_str()),
                )
            },
            "cancelled",
            Some("identity_check_failed"),
            None,
            true,
        ),
        case(
            "check: a token name of another form",
            false,
            |o| connected_as(o, "subject-a", "refresh-token-v1.acct-else"),
            "cancelled",
            Some("identity_check_failed"),
            None,
            true,
        ),
        case(
            "check: the account id behind a wrong prefix",
            false,
            |o| {
                connected_as(
                    o,
                    "subject-a",
                    &format!("refresh-token-v2.{}", o.account_id.as_str()),
                )
            },
            "cancelled",
            Some("identity_check_failed"),
            None,
            true,
        ),
        case(
            "check: an empty subject",
            false,
            |o| {
                connected_as(
                    o,
                    "",
                    &format!("refresh-token-v1.{}", o.account_id.as_str()),
                )
            },
            "cancelled",
            Some("identity_check_failed"),
            None,
            true,
        ),
    ]
}

/// A Google run with the connected account of `subject-other`, and the order of a sign-in under
/// way: a new account's, or a reconnect's of the connected account of `subject-a`. Also returns
/// the list proof of `subject-other`'s account, which is still in flight: one list proof is in
/// flight at a time (R8-49), so no other list proof leaves until it ends.
fn awaiting(label: &str, reconnect: bool) -> (Harness, ConnectOrder, SystemProofJob) {
    let mut h = google_run(label);
    let (_, other) = connected_google(&mut h, None);
    let connected = outcome(&mut h, &other, passing(&other, "subject-other"));
    let mut proofs = list_proofs(&connected);
    assert_eq!(proofs.len(), 1, "the other account's list proof");
    let order = if reconnect {
        let a = connected_account(&mut h, "subject-a");
        connected_google(&mut h, Some(&a)).1
    } else {
        connected_google(&mut h, None).1
    };
    (h, order, proofs.remove(0))
}

/// R8-54, R8-55: a passing `Connected`, for a new account and for a reconnect. The account is
/// `connected` with the address; the provider account holds the subject, the five scopes, the
/// token's name, the commit's time and the token's end, and no problem, lost authorization,
/// missing scope or state before. The epoch rises once, the account's notice is the last, the
/// list is asked for and no `Forget` follows. The snapshot shows the entry. Under R8-49 one list
/// proof is in flight at a time: the account's list proof leaves once the other account's list
/// proof, in flight since the fixture, ends with its permit.
#[test]
fn a_passing_connected_outcome_connects_the_account() {
    for reconnect in [false, true] {
        let (mut h, order, other) = awaiting(&format!("gl-passing-{reconnect}"), reconnect);
        let account_id = order.account_id.as_str().to_owned();
        let revision = account(&h, &account_id)["revision"]
            .as_u64()
            .expect("a revision");
        let before = provider(&h, &account_id);
        let (epoch_before, head) = (epoch(&h), h.ledger_head());
        let output = outcome(&mut h, &order, passing(&order, "subject-a"));
        assert_eq!(h.ledger_head(), head + 1, "one commit");
        assert_eq!(
            h.ledger().last().map(|r| r.operation_type.clone()),
            Some("provider.connect".to_owned())
        );
        assert_eq!(epoch(&h), epoch_before + 1);
        let record = account(&h, &account_id);
        assert_eq!(record["state"], json!("connected"));
        assert_eq!(record["email"], json!(email_of("subject-a")));
        assert_eq!(record["revision"], json!(revision + 1));
        assert_eq!(
            // A new account's entry gains the token's end; a reconnect's shows the same end.
            assert_account_last(&output, "connected", !reconnect)["change"]["account"],
            record
        );
        assert_eq!(
            provider(&h, &account_id),
            ProviderAccountRow {
                revision: before.revision + 1,
                subject: Some("subject-a".to_owned()),
                granted_scopes: FIVE.iter().map(|s| (*s).to_owned()).collect(),
                token_ref: Some(format!("refresh-token-v1.{account_id}")),
                state_before_connect: None,
                connected_at_ms: Some(i64::try_from(h.now).expect("a time")),
                refresh_token_ends_at_ms: Some(TOKEN_ENDS_MS),
                last_connect_problem: None,
                auth_lost: None,
                missing_scope: None,
                revocation: None,
                ..before
            }
        );
        assert!(link_jobs(&output).is_empty(), "no Forget");
        assert!(
            list_proofs(&output).is_empty(),
            "another list proof is in flight (R8-49)"
        );
        let permitted = h.prove_system(system_done(&other, Outcome::Permit));
        assert_eq!(
            proofs_of(&permitted, &account_id),
            1,
            "the list is asked for"
        );
        let entry = snapshot_entry(&mut h, "provider_accounts", &account_id);
        assert_eq!(entry["last_connect_problem"], Value::Null);
        assert!(entry["refresh_token_ends_at"].is_string());
        h.verify();
    }
}

/// R8-41, R8-42, R8-54, R8-55: every other applied outcome, and each failed check of a
/// `Connected`. The account takes the row's state at the revision plus one; the provider
/// account has no token name, no token's end, no scopes and no state before, the problem and
/// the missing scope of the row, and its subject and `connected_at_ms` unchanged. The epoch
/// rises once, in one `provider.connect` commit; the account's notice is the last. On a
/// reconnect the stored token's end is cleared, so the provider account's notice is sent before
/// it. `Forget` follows exactly when the account had a token (a reconnect) or the outcome was
/// `Connected`. No list is asked for: none leaves when the other account's list proof, in flight
/// since the fixture, ends with its permit (one list proof at a time, R8-49).
#[test]
fn each_failed_outcome_stores_its_row_and_forgets_as_ruled() {
    for case in failed_cases() {
        let name = case.name;
        let (mut h, order, other) = awaiting(
            &format!("gl-{}", name.replace([' ', ':', ','], "-")),
            case.reconnect,
        );
        let account_id = order.account_id.as_str().to_owned();
        let revision = account(&h, &account_id)["revision"]
            .as_u64()
            .expect("a revision");
        let before = provider(&h, &account_id);
        let (epoch_before, head) = (epoch(&h), h.ledger_head());
        let output = outcome(&mut h, &order, (case.result)(&order));
        assert_eq!(h.ledger_head(), head + 1, "{name}: one commit");
        assert_eq!(epoch(&h), epoch_before + 1, "{name}");
        let record = account(&h, &account_id);
        assert_eq!(record["state"], json!(case.state), "{name}");
        assert_eq!(record["revision"], json!(revision + 1), "{name}");
        // The entry changes when the stored token's end is cleared (a reconnect) or a problem
        // or a missing scope is set; a new account's entry starts with every member null.
        let entry_changed =
            case.reconnect || case.problem.is_some() || case.missing_scope.is_some();
        let _ = assert_account_last(&output, case.state, entry_changed);
        if case.reconnect {
            assert_eq!(
                before.refresh_token_ends_at_ms,
                Some(TOKEN_ENDS_MS),
                "{name}: the case is real"
            );
        }
        let row = provider(&h, &account_id);
        assert_eq!(row.refresh_token_ends_at_ms, None, "{name}");
        assert_eq!(row.connected_at_ms, before.connected_at_ms, "{name}");
        assert_eq!(row.revision, before.revision + 1, "{name}");
        assert_eq!(
            row.subject, before.subject,
            "{name}: the subject is unchanged"
        );
        assert_eq!(row.token_ref, None, "{name}");
        assert!(row.granted_scopes.is_empty(), "{name}");
        assert_eq!(row.state_before_connect, None, "{name}");
        assert_eq!(row.connect_generation, before.connect_generation, "{name}");
        let problem = serde_json::to_value(row.last_connect_problem).expect("a problem");
        assert_eq!(problem, json!(case.problem), "{name}");
        assert_eq!(row.missing_scope.as_deref(), case.missing_scope, "{name}");
        let forget = vec![Link::Forget(account_id.clone())];
        if case.forget {
            assert_eq!(link_jobs(&output), forget, "{name}");
        } else {
            assert!(link_jobs(&output).is_empty(), "{name}");
        }
        assert!(list_proofs(&output).is_empty(), "{name}");
        let permitted = h.prove_system(system_done(&other, Outcome::Permit));
        assert_eq!(proofs_of(&permitted, &account_id), 0, "{name}: no list");
        let entry = snapshot_entry(&mut h, "provider_accounts", &account_id);
        assert_eq!(entry["last_connect_problem"], json!(case.problem), "{name}");
        assert_eq!(entry["missing_scope"], json!(case.missing_scope), "{name}");
        assert_eq!(entry["refresh_token_ends_at"], Value::Null, "{name}");
        h.verify();
    }
}

// Outcomes that are not applied.

/// Asserts that `output` wrote nothing since `head`.
fn assert_nothing_written(h: &Harness, output: &Output, head: i64) {
    assert_eq!(h.ledger_head(), head, "nothing is written");
    assert!(notices(output).is_empty());
}

/// R8-41, R8-44, R8-55: an outcome of an older generation is not applied. A `ConsentDenied`
/// of it hands out nothing; a `Connected` of it hands out no `Forget` while the newer sign-in
/// of the account is under way, which owes one. That `Forget` follows the newer outcome when
/// that one is not a passing `Connected`, a new account's included, and does not follow when it
/// is.
#[test]
fn a_stale_connected_owes_a_forget_to_the_newer_outcome() {
    for newer_passes in [false, true] {
        let mut h = google_run(&format!("gl-owed-{newer_passes}"));
        let (_, old) = connected_google(&mut h, None);
        let (_, new) = connected_google(&mut h, None);
        assert_eq!(new.generation, old.generation + 1);
        let head = h.ledger_head();
        let output = outcome(&mut h, &old, ConnectResult::ConsentDenied);
        assert_nothing_written(&h, &output, head);
        assert!(link_jobs(&output).is_empty());
        let output = outcome(&mut h, &old, passing(&old, "subject-a"));
        assert_nothing_written(&h, &output, head);
        assert!(link_jobs(&output).is_empty(), "owed, not sent");

        let result = if newer_passes {
            passing(&new, "subject-a")
        } else {
            ConnectResult::ConsentDenied
        };
        let output = outcome(&mut h, &new, result);
        assert_eq!(h.ledger_head(), head + 1, "the newer outcome is applied");
        let forget = vec![Link::Forget(new.account_id.as_str().to_owned())];
        if newer_passes {
            assert!(link_jobs(&output).is_empty(), "the new token stays");
        } else {
            assert_eq!(link_jobs(&output), forget);
        }
        h.verify();
    }
}

/// R8-41, R8-55: an outcome for an account that does not exist, an outcome for an account that
/// is no longer `awaiting_consent`, the same outcome twice, and a `Connected` of an older
/// generation for an account now `connected` at a newer one, write nothing. A `Connected` for an
/// account that does not exist is followed by `Forget`; one for a `connected` account is not,
/// since the stored token is the one its record names; any other outcome hands out nothing.
#[test]
fn an_outcome_that_is_not_applied_writes_nothing() {
    let mut h = google_run("gl-not-applied");
    let unknown = ConnectOrder {
        account_id: id("acct-unknown"),
        generation: 1,
        subject: None,
        known_subjects: Vec::new(),
    };
    let head = h.ledger_head();
    let output = outcome(&mut h, &unknown, passing(&unknown, "subject-u"));
    assert_nothing_written(&h, &output, head);
    assert_eq!(
        link_jobs(&output),
        [Link::Forget("acct-unknown".to_owned())]
    );
    let output = outcome(&mut h, &unknown, ConnectResult::ConsentDenied);
    assert_nothing_written(&h, &output, head);
    assert!(link_jobs(&output).is_empty());

    let (_, order) = connected_google(&mut h, None);
    let _ = outcome(&mut h, &order, passing(&order, "subject-a"));
    let head = h.ledger_head();
    let output = outcome(&mut h, &order, passing(&order, "subject-a"));
    assert_nothing_written(&h, &output, head);
    assert!(
        link_jobs(&output).is_empty(),
        "the same outcome twice: no Forget"
    );
    let output = outcome(&mut h, &order, ConnectResult::ConsentDenied);
    assert_nothing_written(&h, &output, head);
    assert!(link_jobs(&output).is_empty(), "not awaiting_consent");
    assert_eq!(
        account(&h, order.account_id.as_str())["state"],
        json!("connected")
    );

    // A new account's first sign-in is superseded by a second; the second connects it, then the
    // first one's `Connected` arrives.
    let (_, older) = connected_google(&mut h, None);
    let (_, newer) = connected_google(&mut h, None);
    assert_eq!(newer.generation, older.generation + 1);
    let _ = outcome(&mut h, &newer, passing(&newer, "subject-b"));
    let head = h.ledger_head();
    let output = outcome(&mut h, &older, passing(&older, "subject-b"));
    assert_nothing_written(&h, &output, head);
    assert!(
        link_jobs(&output).is_empty(),
        "an older Connected of a connected account: no Forget"
    );
    h.verify();
}

// The guard of R8-46.

/// R8-46, R8-52: no link job leaves a run without Google, on a store that holds provider
/// accounts. A Google run makes a connected account and a placeholder whose sign-in is under
/// way, then quits; the same store is started with the practice provider, and then with no
/// provider. Each run is driven through what a link job could come from: `connect_google`, with
/// no account id and with each account's, and the outcomes of the placeholder's sign-in, stale
/// and current. No `Connect`, `Supersede`, `Unlink` or `Forget` is in any output, and the
/// outcomes, fed by hand, change nothing: the ledger head and the stored accounts and provider
/// accounts are as before them.
#[test]
fn no_link_job_leaves_a_run_without_google() {
    let mut h = google_run("gl-guard");
    let a = connected_account(&mut h, "subject-a");
    let (_, placeholder) = connected_google(&mut h, None);
    let _ = h.quit();
    for attachments in [isabelle(), isabelle_without_provider()] {
        h.attachments = attachments;
        h.advance(1_000);
        let mut outputs = vec![h.start()];
        outputs.push(connect(&mut h, None).1);
        outputs.push(connect(&mut h, Some(&a)).1);
        outputs.push(connect(&mut h, Some(placeholder.account_id.as_str())).1);
        let stale = ConnectOrder {
            generation: placeholder.generation + 1,
            ..placeholder.clone()
        };
        let p = placeholder.account_id.as_str();
        let stored = |h: &Harness| {
            (
                h.ledger_head(),
                account(h, &a),
                provider(h, &a),
                account(h, p),
                provider(h, p),
            )
        };
        let before = stored(&h);
        outputs.push(outcome(&mut h, &stale, passing(&stale, "subject-p")));
        outputs.push(outcome(&mut h, &placeholder, ConnectResult::ConsentDenied));
        outputs.push(outcome(
            &mut h,
            &placeholder,
            passing(&placeholder, "subject-p"),
        ));
        assert!(
            stored(&h) == before,
            "an outcome without Google changed the store"
        );
        h.advance(1_000);
        outputs.push(h.tick());
        outputs.push(h.quit());
        for output in &outputs {
            assert!(output.halt.is_none());
            assert!(link_jobs(output).is_empty(), "a link job left");
        }
    }
    assert!(
        rows(&h, "provider_accounts") >= 2,
        "the store holds provider accounts"
    );
    let _ = h.start();
    h.verify();
}

// The changes in doubt of a connected account.

/// The stored due time of `request_id`, read with a second connection.
fn due_of(h: &Harness, request_id: &str) -> Option<i64> {
    h.raw()
        .query_row(
            "SELECT due_at_ms FROM requests WHERE request_id = ?1",
            [request_id],
            |row| row.get(0),
        )
        .expect("read the due time")
}

/// The reconcile proofs in `output` that serve `request_id`.
fn reconcile_proofs(output: &Output, request_id: &str) -> usize {
    system_jobs(output)
        .iter()
        .filter(|j| {
            matches!(j.action, SystemAction::Reconcile { .. })
                && j.serves.as_ref().map(|r| r.as_str()) == Some(request_id)
        })
        .count()
}

/// Moves the raw clock to `at` and ticks.
fn tick_at(h: &mut Harness, at: i64) -> Output {
    h.now = u64::try_from(at).expect("a time fits");
    let output = h.tick();
    assert!(output.halt.is_none());
    output
}

/// A new Google account connected as `subject`, listed with one primary calendar whose Google id
/// is `google_id`, and that calendar selected, all by the broker. No other list proof may be in
/// flight. Returns the account and its calendar.
fn listed_and_selected(h: &mut Harness, subject: &str, google_id: &str) -> (String, String) {
    let (_, order) = connected_google(h, None);
    let account_id = order.account_id.as_str().to_owned();
    let answered = outcome(h, &order, passing(&order, subject));
    let proofs = list_proofs(&answered);
    assert_eq!(proofs.len(), 1);
    let permitted = h.prove_system(system_done(&proofs[0], Outcome::Permit));
    let list = permitted
        .jobs
        .iter()
        .find_map(|j| match j {
            Job::List(order) => Some(order.clone()),
            _ => None,
        })
        .expect("a list order");
    let listed = h.handle(Input::Listed(ListDone {
        order_id: list.order_id,
        account_id: list.account_id.clone(),
        answer: ListAnswer::Listed(vec![ListedCalendarEntry {
            provider_calendar_id: google_id.to_owned(),
            ..primary_entry()
        }]),
        finished_at_ms: h.now,
        account_signal: None,
    }));
    assert!(listed.halt.is_none());
    let record = account(h, &account_id);
    let calendar_id = record["calendars"][0]["calendar_id"]
        .as_str()
        .expect("the listed calendar")
        .to_owned();
    let _ = h.ok(
        "select_calendars",
        json!({"account_id": account_id, "expected_revision": record["revision"],
               "selected": [calendar_id], "agent_drafts": null}),
    );
    (account_id, calendar_id)
}

/// A create on `calendar_id` of `account_id`, approved and dispatched, whose answer is lost: the
/// request is `outcome_unknown`, due `RECONCILE_FIRST_READ_DELAY_MS` after the loss. Returns the
/// request and the time of the loss.
fn lost_create(h: &mut Harness, call: &str, account_id: &str, calendar_id: &str) -> (String, i64) {
    let (request_id, grant, fresh) = h.approved_on(1, call, account_id, calendar_id, "one_request");
    let dispatch = h.dispatch(&fresh, &[&grant]);
    let lost_at = i64::try_from(h.now).expect("a time fits");
    let lost = h.attempt(&dispatch, AttemptReport::NoAnswer);
    assert!(lost.halt.is_none());
    assert_eq!(h.state(&request_id), "outcome_unknown");
    assert_eq!(
        due_of(h, &request_id),
        Some(lost_at + RECONCILE_FIRST_READ_DELAY_MS)
    );
    (request_id, lost_at)
}

/// D.7.2, R8-55: the commit of a passing `Connected` makes the account's changes in doubt due
/// `RECONCILE_FIRST_READ_DELAY_MS` after it, those in `outcome_unknown` and those in
/// `reconciling`, and no other account's. A Google account is connected, listed and one of its
/// calendars selected, all by the broker, and a second Google account the same way. A create on
/// the first is lost and read back once, and the read fails, so the request is `reconciling`
/// with nothing in flight; a second create on it is lost, so that request is `outcome_unknown`.
/// A reconnect makes the account `awaiting_consent`: when each read falls due nothing is read
/// and the request is parked with no due time. The second account then loses a create of its
/// own. The passing `Connected`
/// makes both requests of the first account due at the commit's time plus 10,000 ms, leaves the
/// second account's change in doubt at its own due time, and at that time, not before, the
/// first account's reconcile's system proof starts.
#[test]
fn a_passing_connected_makes_the_accounts_changes_in_doubt_due() {
    let mut h = google_run("gl-reads-due");
    let (account_id, calendar_id) = listed_and_selected(&mut h, "subject-a", "primary-a");
    let (other, other_calendar) = listed_and_selected(&mut h, "subject-b", "primary-b");

    let (reconciling, lost_first) = lost_create(&mut h, "call-2", &account_id, &calendar_id);
    let read = tick_at(&mut h, lost_first + RECONCILE_FIRST_READ_DELAY_MS);
    let job = system_jobs(&read)
        .into_iter()
        .find(|j| {
            matches!(j.action, SystemAction::Reconcile { .. })
                && j.serves.as_ref().map(|r| r.as_str()) == Some(reconciling.as_str())
        })
        .expect("the reconcile's system proof");
    let permitted = h.prove_system(system_done(&job, Outcome::Permit));
    let read_order = reconcile_orders(&permitted).remove(0);
    let failed = h.handle(Input::Reconciled(
        ReconcileDone {
            order_id: read_order.order_id,
            read_back: ReadBack::Failed(ReadFailure::Transient {
                retry_after_ms: None,
            }),
            finished_at_ms: h.now,
            account_signal: None,
        },
        None,
    ));
    assert!(failed.halt.is_none());
    assert_eq!(h.state(&reconciling), "reconciling");
    let retry = due_of(&h, &reconciling).expect("a read again");

    let (request_id, lost_at) = lost_create(&mut h, "call-1", &account_id, &calendar_id);

    let (_, again) = connected_google(&mut h, Some(&account_id));
    let parked = tick_at(&mut h, lost_at + RECONCILE_FIRST_READ_DELAY_MS);
    assert_eq!(reconcile_proofs(&parked, &request_id), 0, "nothing is read");
    assert_eq!(h.state(&request_id), "outcome_unknown");
    assert_eq!(due_of(&h, &request_id), None, "the read waits");
    let now = i64::try_from(h.now).expect("a time fits");
    let parked = tick_at(&mut h, retry.max(now));
    assert_eq!(
        reconcile_proofs(&parked, &reconciling),
        0,
        "nothing is read"
    );
    assert_eq!(h.state(&reconciling), "reconciling");
    assert_eq!(due_of(&h, &reconciling), None, "the read waits");

    let (other_request, other_lost) = lost_create(&mut h, "call-3", &other, &other_calendar);
    let other_due = other_lost + RECONCILE_FIRST_READ_DELAY_MS;

    h.advance(5_000);
    let connected_at = i64::try_from(h.now).expect("a time fits");
    let _ = outcome(&mut h, &again, passing(&again, "subject-a"));
    let due = connected_at + RECONCILE_FIRST_READ_DELAY_MS;
    assert_eq!(due_of(&h, &request_id), Some(due));
    assert_eq!(
        due_of(&h, &reconciling),
        Some(due),
        "a request in reconciling is made due too"
    );
    assert_eq!(
        due_of(&h, &other_request),
        Some(other_due),
        "another account's change in doubt keeps its due time"
    );
    let early = tick_at(&mut h, due - 1);
    assert_eq!(
        reconcile_proofs(&early, &request_id),
        0,
        "not before its time"
    );
    let read = tick_at(&mut h, due);
    assert_eq!(reconcile_proofs(&read, &request_id), 1, "the read starts");
    assert_eq!(h.state(&request_id), "reconciling");
    h.verify();
}

// More outcomes that are not applied.

/// R8-44, R8-55: a stale `Connected` owes its `Forget` by what the store holds, not by the
/// sign-in under way. A placeholder A is connected twice (generations 1 and 2), then a connected
/// account C is connected again, so the sign-in under way is C's. A's generation 1 answers
/// `Connected`: A is `awaiting_consent` at generation 2, so no `Forget` leaves; one is owed. When
/// A's generation 2 then passes, no `Forget` leaves (it would delete the token just stored);
/// when it ends `ConsentDenied`, the owed `Forget` leaves then (A never had a token of its own,
/// so only the owed mark sends it).
#[test]
fn a_stale_connected_behind_another_accounts_sign_in_owes_its_forget() {
    for newer_passes in [true, false] {
        let mut h = google_run(&format!("gl-race-{newer_passes}"));
        let c = connected_account(&mut h, "subject-c");
        let (_, a1) = connected_google(&mut h, None);
        let (_, output) = connect(&mut h, Some(a1.account_id.as_str()));
        let a2 = connect_of(&output);
        assert_eq!(link_jobs(&output)[0], Link::Supersede(flow(&a1)));
        let (_, output) = connect(&mut h, Some(&c));
        assert_eq!(link_jobs(&output)[0], Link::Supersede(flow(&a2)));

        let head = h.ledger_head();
        let stale = outcome(&mut h, &a1, passing(&a1, "subject-a"));
        assert_nothing_written(&h, &stale, head);
        assert!(
            link_jobs(&stale).is_empty(),
            "no Forget while A2 is not applied"
        );

        let result = if newer_passes {
            passing(&a2, "subject-a")
        } else {
            ConnectResult::ConsentDenied
        };
        let output = outcome(&mut h, &a2, result);
        assert_eq!(h.ledger_head(), head + 1, "A2 is applied");
        if newer_passes {
            assert!(link_jobs(&output).is_empty(), "A's live token stays");
            assert_eq!(
                account(&h, a2.account_id.as_str())["state"],
                json!("connected")
            );
        } else {
            assert_eq!(
                link_jobs(&output),
                [Link::Forget(a2.account_id.as_str().to_owned())]
            );
        }
        h.verify();
    }
}

/// R8-41, R8-55: an outcome that names the practice account, which has no provider account and
/// is `connected`, writes nothing and hands out nothing. Once `disconnect_google` disconnected
/// it, a `Connected` that names it still writes nothing, and its `Forget` leaves: an account in
/// any state but `connected` or `awaiting_consent` at a newer generation gets one.
#[test]
fn an_outcome_for_the_practice_account_writes_nothing() {
    let mut h = google_run("gl-practice-outcome");
    let practice = ConnectOrder {
        account_id: id(ACCOUNT),
        generation: 1,
        subject: None,
        known_subjects: Vec::new(),
    };
    let head = h.ledger_head();
    for result in [
        passing(&practice, "subject-p"),
        ConnectResult::ConsentDenied,
    ] {
        let output = outcome(&mut h, &practice, result);
        assert_nothing_written(&h, &output, head);
        assert!(link_jobs(&output).is_empty());
    }
    let revision = account(&h, ACCOUNT)["revision"].clone();
    let _ = h.ok(
        "disconnect_google",
        json!({"account_id": ACCOUNT, "expected_revision": revision,
               "revoke_provider_token": false}),
    );
    let head = h.ledger_head();
    let output = outcome(&mut h, &practice, passing(&practice, "subject-p"));
    assert_nothing_written(&h, &output, head);
    assert_eq!(link_jobs(&output), [Link::Forget(ACCOUNT.to_owned())]);
    assert_eq!(rows(&h, "provider_accounts"), 0);
    h.verify();
}

/// D.8.1, R8-40: `known_subjects` holds the subject of every other provider account, whatever
/// its state: one `disconnected` by `disconnect_google`, whose unlink has answered, and one
/// `consent_denied` after a failed reconnect. A reconnect of each stores its state before the
/// sign-in: `disconnected` and `consent_denied`.
#[test]
fn known_subjects_and_the_state_before_cover_every_state() {
    let mut h = google_run("gl-known");
    let a = connected_account(&mut h, "subject-a");
    let revision = account(&h, &a)["revision"].clone();
    let (response, output) = h.owner(
        "disconnect_google",
        json!({"account_id": a, "expected_revision": revision,
               "revoke_provider_token": false}),
    );
    let _ = result(&response);
    assert_eq!(account(&h, &a)["state"], json!("disconnected"));
    // A `Connect` of the account is held while its unlink is in flight (D.8.1 item 4).
    for job in &output.jobs {
        if let Job::Unlink(order) = job {
            let _ = h.handle(Input::Unlinked {
                unlink_id: order.unlink_id,
                account_id: order.account_id.clone(),
                outcome: None,
            });
        }
    }
    let b = connected_account(&mut h, "subject-b");
    let (_, reconnect) = connected_google(&mut h, Some(&b));
    let _ = outcome(&mut h, &reconnect, ConnectResult::ConsentDenied);
    assert_eq!(account(&h, &b)["state"], json!("consent_denied"));

    let (_, new) = connected_google(&mut h, None);
    let mut known = new.known_subjects.clone();
    known.sort();
    assert_eq!(known, ["subject-a", "subject-b"]);

    let _ = connected_google(&mut h, Some(&a));
    assert_eq!(
        provider(&h, &a).state_before_connect,
        Some(fabric_desktop_contracts::owner::AccountState::Disconnected)
    );
    let _ = connected_google(&mut h, Some(&b));
    assert_eq!(
        provider(&h, &b).state_before_connect,
        Some(fabric_desktop_contracts::owner::AccountState::ConsentDenied)
    );
    h.verify();
}

/// D.8.1: a supersede's answer, `ended` true or false, writes nothing and hands out nothing.
#[test]
fn a_superseded_answer_changes_nothing() {
    let mut h = google_run("gl-superseded");
    let (_, order) = connected_google(&mut h, None);
    for ended in [true, false] {
        let head = h.ledger_head();
        let output = h.handle(Input::Superseded {
            flow: flow(&order),
            ended,
        });
        assert!(output.halt.is_none());
        assert!(output.jobs.is_empty(), "ended {ended}");
        assert_nothing_written(&h, &output, head);
    }
    assert_eq!(
        account(&h, order.account_id.as_str())["state"],
        json!("awaiting_consent")
    );
    h.verify();
}

// An outcome at another generation (R8-63).

/// R8-55, R8-63: a `Connected` at a generation above the waiting account's is not applied and
/// owes its `Forget`: none leaves then, and nothing changes. When the account's real outcome
/// passes, the account is `connected` and no `Forget` leaves; when the real outcome is
/// `ConsentDenied` on a new account, which held no token, the owed `Forget` follows it. Each case
/// has its own run.
#[test]
fn a_connected_above_the_accounts_generation_owes_its_forget() {
    for real_passes in [true, false] {
        let mut h = google_run(&format!("gl-above-{real_passes}"));
        let (_, order) = connected_google(&mut h, None);
        let account_id = order.account_id.as_str().to_owned();
        let above = ConnectOrder {
            generation: order.generation + 1,
            ..order.clone()
        };
        let head = h.ledger_head();
        let (record, row) = (account(&h, &account_id), provider(&h, &account_id));
        let output = outcome(&mut h, &above, passing(&above, "subject-a"));
        assert_nothing_written(&h, &output, head);
        assert!(link_jobs(&output).is_empty(), "owed, not sent");
        assert_eq!(account(&h, &account_id), record);
        assert_eq!(provider(&h, &account_id), row);

        let result = if real_passes {
            passing(&order, "subject-a")
        } else {
            ConnectResult::ConsentDenied
        };
        let output = outcome(&mut h, &order, result);
        assert_eq!(h.ledger_head(), head + 1, "the real outcome is applied");
        if real_passes {
            assert_eq!(account(&h, &account_id)["state"], json!("connected"));
            assert!(link_jobs(&output).is_empty(), "no Forget");
        } else {
            assert_eq!(account(&h, &account_id)["state"], json!("consent_denied"));
            assert_eq!(link_jobs(&output), [Link::Forget(account_id.clone())]);
        }
        h.verify();
    }
}

// What a passing `Connected` clears, and what a failed one clears (R8-42, R8-54).

/// What a provider account holds before a reconnect.
#[derive(Clone, Copy, Debug)]
enum Earlier {
    /// A failed outcome set `last_connect_problem`.
    Problem,
    /// A partial grant set `missing_scope`.
    PartialGrant,
    /// An `AuthLost` set `auth_lost`.
    AuthLost,
    /// A disconnect with revoke whose unlink answered `Revoked` set `revocation`.
    Revoked,
}

/// R8-54: a passing `Connected` on a reconnect leaves `last_connect_problem`, `missing_scope`,
/// `auth_lost` and `revocation` null, whatever earlier events stored there. Each case reaches its
/// state through the broker, in a run of its own, and checks that the member was set: a new
/// account's sign-in ends `Cancelled(network)`; a new account's sign-in ends in a partial grant;
/// a connected account loses its authorization (`AuthLost` on a list's answer); a connected
/// account is disconnected with revoke and its unlink answers `Revoked`.
#[test]
fn a_passing_connected_clears_what_earlier_events_left() {
    for earlier in [
        Earlier::Problem,
        Earlier::PartialGrant,
        Earlier::AuthLost,
        Earlier::Revoked,
    ] {
        let mut h = google_run(&format!("gl-clears-{earlier:?}"));
        let (_, order) = connected_google(&mut h, None);
        let a = order.account_id.as_str().to_owned();
        match earlier {
            Earlier::Problem => {
                let _ = outcome(
                    &mut h,
                    &order,
                    ConnectResult::Cancelled(ConnectProblem::Network),
                );
                assert_eq!(
                    provider(&h, &a).last_connect_problem,
                    Some(ConnectProblem::Network)
                );
            }
            Earlier::PartialGrant => {
                let _ = outcome(&mut h, &order, partial(&["events"]));
                assert!(provider(&h, &a).missing_scope.is_some());
            }
            Earlier::AuthLost => {
                let _ = outcome(&mut h, &order, passing(&order, "subject-a"));
                let lost = h.handle(Input::Listed(ListDone {
                    order_id: 999_999,
                    account_id: id(&a),
                    answer: ListAnswer::Failed(ReadFailure::Transient {
                        retry_after_ms: None,
                    }),
                    finished_at_ms: h.now,
                    account_signal: Some(AccountSignal {
                        account_id: id(&a),
                        kind: AccountSignalKind::AuthLost(AuthLostCause::GrantEnded),
                    }),
                }));
                assert!(lost.halt.is_none());
                assert_eq!(account(&h, &a)["state"], json!("reauthentication_required"));
                assert!(provider(&h, &a).auth_lost.is_some());
            }
            Earlier::Revoked => {
                let _ = outcome(&mut h, &order, passing(&order, "subject-a"));
                let revision = account(&h, &a)["revision"].clone();
                let (response, output) = h.owner(
                    "disconnect_google",
                    json!({"account_id": a, "expected_revision": revision,
                           "revoke_provider_token": true}),
                );
                let _ = result(&response);
                let unlinks: Vec<UnlinkOrder> = link_jobs(&output)
                    .into_iter()
                    .filter_map(|job| match job {
                        Link::Unlink(order) => Some(order),
                        _ => None,
                    })
                    .collect();
                assert_eq!(unlinks.len(), 1, "one Unlink");
                assert!(unlinks[0].revoke);
                let answered = h.handle(Input::Unlinked {
                    unlink_id: unlinks[0].unlink_id,
                    account_id: id(&a),
                    outcome: Some(RevokeOutcome::Revoked),
                });
                assert!(answered.halt.is_none());
                assert_eq!(provider(&h, &a).revocation, Some(RevocationState::Revoked));
            }
        }
        let (_, again) = connected_google(&mut h, Some(&a));
        let _ = outcome(&mut h, &again, passing(&again, "subject-a"));
        assert_eq!(account(&h, &a)["state"], json!("connected"), "{earlier:?}");
        let row = provider(&h, &a);
        assert_eq!(row.last_connect_problem, None, "{earlier:?}");
        assert_eq!(row.missing_scope, None, "{earlier:?}");
        assert_eq!(row.auth_lost, None, "{earlier:?}");
        assert_eq!(row.revocation, None, "{earlier:?}");
        h.verify();
    }
}

/// R8-42, R8-54: a failed outcome stores its own problem and missing scope, and clears what an
/// earlier failed outcome left. A new account's sign-in ends `Cancelled(network)`; a reconnect
/// ends in a partial grant, which clears the problem and sets the missing scope; a second
/// reconnect ends `ConsentDenied`, which leaves neither.
#[test]
fn a_failed_outcome_clears_the_problem_and_the_missing_scope_of_an_earlier_one() {
    let mut h = google_run("gl-failed-clears");
    let (_, order) = connected_google(&mut h, None);
    let a = order.account_id.as_str().to_owned();
    let _ = outcome(
        &mut h,
        &order,
        ConnectResult::Cancelled(ConnectProblem::Network),
    );
    let row = provider(&h, &a);
    assert_eq!(row.last_connect_problem, Some(ConnectProblem::Network));
    assert_eq!(row.missing_scope, None);

    let (_, partial_order) = connected_google(&mut h, Some(&a));
    let _ = outcome(&mut h, &partial_order, partial(&["events"]));
    let row = provider(&h, &a);
    assert_eq!(account(&h, &a)["state"], json!("partial_grant"));
    assert_eq!(row.last_connect_problem, None, "the partial grant's own");
    assert_eq!(
        row.missing_scope.as_deref(),
        Some("https://www.googleapis.com/auth/calendar.events")
    );

    let (_, denied) = connected_google(&mut h, Some(&a));
    assert_eq!(
        provider(&h, &a).state_before_connect,
        Some(AccountState::PartialGrant)
    );
    let _ = outcome(&mut h, &denied, ConnectResult::ConsentDenied);
    let row = provider(&h, &a);
    assert_eq!(account(&h, &a)["state"], json!("consent_denied"));
    assert_eq!(row.missing_scope, None, "set only by a partial grant");
    assert_eq!(row.last_connect_problem, None, "what ConsentDenied leaves");
    h.verify();
}

// The bounds of a subject (R8-41).

/// R8-41: a subject of 255 bytes over the whole printable range, `!` to `~`, is at the bounds of
/// the shape the adapter makes: it passes, and the account is `connected` with that subject.
#[test]
fn a_subject_of_255_bytes_over_the_printable_range_passes() {
    let subject: String = (b'!'..=b'~').cycle().take(255).map(char::from).collect();
    assert_eq!(subject.len(), 255);
    assert!(subject.contains('!') && subject.contains('~'));
    let mut h = google_run("gl-subject-bounds");
    let (_, order) = connected_google(&mut h, None);
    let a = order.account_id.as_str().to_owned();
    let output = outcome(
        &mut h,
        &order,
        connected_as(&order, &subject, &format!("refresh-token-v1.{a}")),
    );
    assert_eq!(account(&h, &a)["state"], json!("connected"));
    assert_eq!(provider(&h, &a).subject.as_deref(), Some(subject.as_str()));
    assert!(link_jobs(&output).is_empty(), "no Forget");
    h.verify();
}
