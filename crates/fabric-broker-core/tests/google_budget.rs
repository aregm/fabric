//! The owner's budget with Google accounts (phase 2 design D.11; rulings R8-9, R8-27): Google
//! accounts at their reserve beside the owner's records at the budget still fit one frame.
//!
//! Every Google account here is made by the broker: `connect_google`, the `Connect` it hands
//! out answered by hand with `Input::Connected`, the list proof permitted and the list order
//! answered by hand. No row is written by hand.

#![cfg(debug_assertions)]

mod common;

use common::*;
use fabric_broker_core::ports::{
    ConnectOrder, ConnectOutcome, ConnectResult, ListAnswer, ListDone, ListOrder,
    ListedCalendarEntry, SystemProofJob,
};
use fabric_broker_core::{
    ACCOUNT_RESERVE_BYTES, Attachments, Input, Job, MAX_CALENDARS_PER_ACCOUNT, Output, ProviderKind,
};
use fabric_desktop_contracts::owner::ProfileRows;
use fabric_desktop_contracts::scalar::{Email, IanaZone};
use fabric_desktop_contracts::{Frame, MAX_FRAME_BYTES};
use fabric_storage::{ListProblem, ProviderAccountRow, SystemAction};
use serde_json::{Value, json};

/// Google's names of the five scopes, in the port's order.
const FIVE: [&str; 5] = [
    "openid",
    "email",
    "https://www.googleapis.com/auth/calendar.calendarlist.readonly",
    "https://www.googleapis.com/auth/calendar.freebusy",
    "https://www.googleapis.com/auth/calendar.events",
];
/// The refusal of a new account past the owner's budget.
const NO_ROOM: &str = "Fabric Calendar has no room left for another account. Disconnecting an account does not make room; deleting a group or taking back a permission can.";
/// The owner's budget: a literal copy of the core's `OWNER_STATE_BUDGET_BYTES` (720 KiB),
/// which is not public. The `const` assertion in the test, which counts seven accounts at
/// `ACCOUNT_RESERVE_BYTES` within it and not eight, is what ties this copy to the reserve.
const OWNER_BUDGET_BYTES: usize = 720 * 1024;
/// The edge of a list: the longest name, in bytes, that all 250 calendars of a list can have
/// and the list still be applied. It moves when the form of an account's record or of a
/// calendar's entry changes, or `ACCOUNT_RESERVE_BYTES` or the growth margin.
const EDGE_NAME_BYTES: usize = 262;
/// At `EDGE_NAME_BYTES`, how many of the 250 names can be one byte longer and the list still be
/// applied; one more is `too_large`. It moves with `EDGE_NAME_BYTES`.
const EDGE_LONGER_NAMES: usize = 145;

/// Attachments with Google as the provider and a ready Isabelle prover.
fn google() -> Attachments {
    Attachments {
        provider: Some(ProviderKind::Google),
        ..isabelle()
    }
}

/// Every owner frame the test saw, with the largest kept with the step that sent it. The
/// broker cuts an owner frame that is too long before the test sees it (a notice becomes a
/// `snapshot_required` change that ends the subscription, a response the `internal` error), so
/// each step is also checked for those two.
#[derive(Default)]
struct Frames {
    largest: usize,
    which: String,
}

impl Frames {
    /// Checks every owner frame of `output`, sent by the step `what`: none was cut, and none is
    /// longer than `MAX_FRAME_BYTES`.
    fn see(&mut self, what: &str, output: &Output) {
        assert!(output.halt.is_none(), "{what} halted the broker");
        assert!(
            notices_of(output, "snapshot_required").is_empty(),
            "{what}: a notice was cut to snapshot_required"
        );
        for frame in &output.owner {
            if matches!(frame, Frame::OwnerResponse(_)) {
                let response = frame.to_value();
                assert_ne!(
                    response["error"]["code"],
                    json!("internal"),
                    "{what}: a response was cut: {response}"
                );
            }
        }
        for frame in &output.owner {
            let bytes = frame.to_line().len() - 1;
            assert!(
                bytes <= MAX_FRAME_BYTES,
                "{what}: a frame of {bytes} bytes, more than {MAX_FRAME_BYTES}"
            );
            if bytes > self.largest {
                self.largest = bytes;
                self.which = what.to_owned();
            }
        }
    }
}

/// An owner request with a fresh id; its frames are checked.
fn owner(h: &mut Harness, frames: &mut Frames, method: &str, params: Value) -> Value {
    let (response, output) = h.owner(method, params);
    frames.see(method, &output);
    response
}

/// The list proofs in `output`.
fn list_proofs(output: &Output) -> Vec<SystemProofJob> {
    system_jobs(output)
        .into_iter()
        .filter(|j| matches!(j.action, SystemAction::ListCalendars { .. }))
        .collect()
}

/// The one list proof of `output`, permitted; returns the one list order that follows.
fn permit(h: &mut Harness, frames: &mut Frames, output: &Output) -> ListOrder {
    let jobs = list_proofs(output);
    assert_eq!(jobs.len(), 1, "one list proof");
    let answered = h.prove_system(system_done(&jobs[0], Outcome::Permit));
    frames.see("the list proof's permit", &answered);
    let orders: Vec<ListOrder> = answered
        .jobs
        .iter()
        .filter_map(|j| match j {
            Job::List(order) => Some(order.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(orders.len(), 1, "one list order");
    orders.into_iter().next().expect("an order")
}

/// A new account made by the broker and connected as `subject`: `connect_google`, the
/// `Connect` it handed out answered with a passing outcome, and the list proof that outcome
/// asked for permitted. Returns the account's list order; `None` when `connect_google` was
/// refused, which must be for the budget.
fn new_account(h: &mut Harness, frames: &mut Frames, subject: &str) -> Option<ListOrder> {
    let (response, output) = h.owner("connect_google", json!({ "account_id": null }));
    frames.see("connect_google", &output);
    if response.get("error").is_some() {
        let refusal = error(&response);
        assert_eq!(refusal["code"], json!("invalid_params"), "{response}");
        assert_eq!(refusal["message"], json!(NO_ROOM), "{response}");
        assert_eq!(refusal["detail"]["pointer"], json!("/params/account_id"));
        assert!(notices(&output).is_empty());
        return None;
    }
    let orders: Vec<ConnectOrder> = output
        .jobs
        .iter()
        .filter_map(|j| match j {
            Job::Connect(order) => Some(order.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(orders.len(), 1, "one Connect");
    let order = &orders[0];
    let connected = h.handle(Input::Connected(ConnectOutcome {
        account_id: order.account_id.clone(),
        generation: order.generation,
        result: ConnectResult::Connected {
            subject: subject.to_owned(),
            email: Email::new(format!("{subject}@example.com")).expect("an address"),
            scopes: FIVE.iter().map(|s| (*s).to_owned()).collect(),
            refresh_token_ends_at_ms: Some(1_800_000_000_000),
            token_ref: format!("refresh-token-v1.{}", order.account_id.as_str()),
        },
    }));
    frames.see("the passing outcome", &connected);
    Some(permit(h, frames, &connected))
}

/// A name of exactly `bytes` bytes and at most 200 code points: three-byte characters, then
/// as many one-byte ones as are left.
fn name_of(bytes: usize) -> String {
    let name = format!("{}{}", "語".repeat(bytes / 3), "n".repeat(bytes % 3));
    assert_eq!(name.len(), bytes);
    assert!(name.chars().count() <= 200, "a name of {bytes} bytes");
    name
}

/// A list of `MAX_CALENDARS_PER_ACCOUNT` entries: the first `longer` names `bytes + 1` bytes
/// long and the others `bytes`; the first entry is the primary calendar.
fn edge_list(bytes: usize, longer: usize) -> Vec<ListedCalendarEntry> {
    (0..MAX_CALENDARS_PER_ACCOUNT)
        .map(|n| ListedCalendarEntry {
            provider_calendar_id: format!("calendar-{n:03}@group.calendar.google.com"),
            name: label(&name_of(if n < longer { bytes + 1 } else { bytes })),
            access_role: if n == 0 { "owner" } else { "reader" }.to_owned(),
            is_primary: n == 0,
            time_zone: IanaZone::new("Europe/Berlin").expect("a zone"),
        })
        .collect()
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

/// The stored revision of `account_id`'s record, read with a second connection.
fn revision(h: &Harness, account_id: &str) -> Value {
    let record: String = h
        .raw()
        .query_row(
            "SELECT record FROM accounts WHERE account_id = ?1",
            [account_id],
            |row| row.get(0),
        )
        .expect("the account");
    serde_json::from_str::<Value>(&record).expect("a JSON record")["revision"].clone()
}

/// Answers the list order `order` with `entries`; true when the list was applied, false when
/// it was answered `too_large`. A list applied that changed the record sent the account's
/// notice, with its calendars, in that step.
fn answer_list(
    h: &mut Harness,
    frames: &mut Frames,
    order: &ListOrder,
    entries: Vec<ListedCalendarEntry>,
) -> bool {
    let before = revision(h, order.account_id.as_str());
    let output = h.handle(Input::Listed(ListDone {
        order_id: order.order_id,
        account_id: order.account_id.clone(),
        answer: ListAnswer::Listed(entries),
        finished_at_ms: h.now,
        account_signal: None,
    }));
    frames.see("the list commit", &output);
    let account_id = order.account_id.as_str();
    match provider(h, account_id).last_list_problem {
        None => {
            if revision(h, account_id) != before {
                assert!(
                    notices_of(&output, "account")
                        .iter()
                        .any(|n| n["change"]["account"]["account_id"] == json!(account_id)),
                    "the account's notice of an applied list"
                );
            }
            true
        }
        Some(ListProblem::TooLarge) => false,
        Some(other) => panic!("the list failed {other:?}"),
    }
}

/// `refresh_calendars` on `account_id`, its list proof permitted; returns the list order.
fn refresh(h: &mut Harness, frames: &mut Frames, account_id: &str) -> ListOrder {
    let (response, output) = h.owner("refresh_calendars", json!({ "account_id": account_id }));
    frames.see("refresh_calendars", &output);
    let _ = result(&response);
    permit(h, frames, &output)
}

/// A recipient set definition of `members` addresses of 320 bytes and `domains` domains of
/// 253 bytes, the schema's longest, all different by `tag`.
fn long_definition(tag: &str, members: usize, domains: usize) -> Value {
    let label = |c: char| c.to_string().repeat(63);
    let domain_of_255 = format!(
        "{}.{}.{}.{}",
        label('d'),
        label('e'),
        label('f'),
        label('g')
    );
    let members: Vec<String> = (0..members)
        .map(|n| format!("{:a>64}@{domain_of_255}", format!("{tag}{n}")))
        .collect();
    let domains: Vec<String> = (0..domains)
        .map(|n| {
            format!(
                "{:h>61}.{}.{}.{}",
                format!("{tag}{n}"),
                label('i'),
                label('j'),
                label('k')
            )
        })
        .collect();
    assert!(members.iter().all(|m| m.len() == 320));
    assert!(domains.iter().all(|d| d.len() == 253));
    json!({"name": format!("{tag:x>200}"), "members": members, "domains": domains})
}

/// `save_group` of a new set with `definition`.
fn save_group(h: &mut Harness, frames: &mut Frames, definition: Value) -> Value {
    owner(
        h,
        frames,
        "save_group",
        json!({"expected_revision": 0,
               "change": {"kind": "save", "recipient_set_id": null, "definition": definition}}),
    )
}

/// Asserts a refusal for the budget at `pointer`.
fn assert_over_budget(response: &Value, pointer: &str) {
    let refusal = error(response);
    assert_eq!(refusal["code"], json!("invalid_params"), "{response}");
    assert_eq!(refusal["detail"]["pointer"], json!(pointer), "{response}");
}

/// D.11, R8-9, R8-27: Google accounts at their reserve beside the owner's records at the budget
/// still fit one frame. The accounts are made by the broker until `connect_google` refuses a new
/// one for the budget. Each is listed to the widest record the list commit allows: 250
/// calendars whose names stand at the edge of the account reserve less the growth margin,
/// found here by lists the broker applies or answers `too_large`, so one more byte of one name
/// is refused: 250 names of `EDGE_NAME_BYTES`, `EDGE_LONGER_NAMES` of them one byte longer.
/// Then two kinds of the owner's own records are filled until the budget refuses each: recipient
/// sets (the schema's largest is refused; then sets of one address and no domain) and custom
/// profiles with the longest names. Grants and agents are not filled here; the test of
/// `tests/limits.rs` refuses a grant at the budget, on the practice account. No owner frame of
/// any step, the list commits' included, is cut by the broker or longer than
/// `MAX_FRAME_BYTES`; each list that
/// changes a record sends the account's notice; the largest owner frame is the answer of the
/// `get_snapshot` at the end; and the owner is still subscribed after it. On 2026-12-09 one run
/// saw 247 owner frames and a largest frame of 723,320 bytes; these are one run's measure and
/// are not asserted.
#[test]
fn google_accounts_at_their_reserve_and_the_owners_records_fit_one_frame() {
    let mut h = Harness::new("budget-google", google());
    h.setup();
    let mut frames = Frames::default();
    let cursor = result(&owner(&mut h, &mut frames, "get_snapshot", json!({})))["cursor"].clone();
    let _ = result(&owner(
        &mut h,
        &mut frames,
        "subscribe",
        json!({ "cursor": cursor }),
    ));

    // The first account finds the edge of a list: the longest name length that every one of
    // the 250 names can have, then how many names can be one byte longer.
    let mut order = new_account(&mut h, &mut frames, "subject-0").expect("a first account");
    let first = order.account_id.as_str().to_owned();
    // Answers the list in flight with `edge_list(bytes, longer)` and asks for the next one.
    let probe = |h: &mut Harness,
                 frames: &mut Frames,
                 order: &mut ListOrder,
                 bytes: usize,
                 longer: usize| {
        let applied = answer_list(h, frames, order, edge_list(bytes, longer));
        *order = refresh(h, frames, &first);
        applied
    };
    let (mut fits, mut over) = (100, 600);
    assert!(
        probe(&mut h, &mut frames, &mut order, fits, 0),
        "names of {fits} bytes"
    );
    assert!(
        !probe(&mut h, &mut frames, &mut order, over, 0),
        "names of {over} bytes"
    );
    while over - fits > 1 {
        let mid = (fits + over) / 2;
        if probe(&mut h, &mut frames, &mut order, mid, 0) {
            fits = mid;
        } else {
            over = mid;
        }
    }
    let bytes = fits;
    assert_eq!(bytes, EDGE_NAME_BYTES, "the edge of a list moved");
    let (mut longer, mut too_many) = (0, MAX_CALENDARS_PER_ACCOUNT);
    while too_many - longer > 1 {
        let mid = (longer + too_many) / 2;
        if probe(&mut h, &mut frames, &mut order, bytes, mid) {
            longer = mid;
        } else {
            too_many = mid;
        }
    }
    assert_eq!(longer, EDGE_LONGER_NAMES, "the edge of a list moved");
    // At the edge: one more byte of one name is refused, and the edge itself is applied.
    assert!(
        !probe(&mut h, &mut frames, &mut order, bytes, longer + 1),
        "one byte more"
    );
    let applied = answer_list(&mut h, &mut frames, &order, edge_list(bytes, longer));
    assert!(applied, "the edge");

    // More accounts, each listed at the edge, until the budget refuses a new one.
    let mut accounts = vec![first];
    loop {
        let subject = format!("subject-{}", accounts.len());
        let Some(order) = new_account(&mut h, &mut frames, &subject) else {
            break;
        };
        let before = revision(&h, order.account_id.as_str());
        let applied = answer_list(&mut h, &mut frames, &order, edge_list(bytes, longer));
        assert!(applied, "{subject} at the edge");
        assert_ne!(
            revision(&h, order.account_id.as_str()),
            before,
            "{subject} listed"
        );
        accounts.push(order.account_id.as_str().to_owned());
        assert!(accounts.len() < 100, "the accounts were never bounded");
    }
    // The budget is 737,280 bytes and each account counts at 98,304: seven take 688,128 and
    // leave 49,152 for the seeded agent, the profiles and the list grant, which take less; an
    // eighth would need 786,432.
    const {
        assert!(7 * ACCOUNT_RESERVE_BYTES <= OWNER_BUDGET_BYTES);
        assert!(8 * ACCOUNT_RESERVE_BYTES > OWNER_BUDGET_BYTES);
    }
    assert_eq!(accounts.len(), 7, "the accounts that fit the budget");

    // The schema's largest recipient set no longer fits.
    let response = save_group(&mut h, &mut frames, long_definition("a", 2000, 50));
    assert_over_budget(&response, "/params/change/definition");

    // Custom profiles with the longest names, until the budget refuses one.
    let rows = serde_json::to_value(ProfileRows::CAREFUL).expect("rows");
    let mut profiles = 0;
    let mut revision =
        result(&owner(&mut h, &mut frames, "get_snapshot", json!({})))["profiles"]["revision"]
            .clone();
    loop {
        let response = owner(
            &mut h,
            &mut frames,
            "save_profile",
            json!({"expected_revision": revision,
                   "change": {"kind": "save_custom",
                              "profile": {"profile_id": null,
                                          "name": format!("{profiles:p>200}"), "rows": rows},
                              "acknowledged_expansion": null}}),
        );
        if response.get("error").is_some() {
            assert_over_budget(&response, "/params/change/profile");
            break;
        }
        revision = result(&response)["profiles"]["revision"].clone();
        profiles += 1;
        assert!(profiles < 2_000, "the profiles were never bounded");
    }
    assert!(profiles > 0, "no custom profile fitted beside the accounts");

    // Sets of one address of 320 bytes, no domain and a name of 200 characters take what is
    // left.
    let mut sets = 0;
    loop {
        let response = save_group(
            &mut h,
            &mut frames,
            long_definition(&format!("s{sets}"), 1, 0),
        );
        if response.get("error").is_some() {
            assert_over_budget(&response, "/params/change/definition");
            break;
        }
        sets += 1;
        assert!(sets < 2_000, "the sets were never bounded");
    }

    let (response, output) = h.owner("get_snapshot", json!({}));
    frames.see("the get_snapshot at the end", &output);
    let snapshot = result(&response);
    let google: Vec<&Value> = snapshot["accounts"]
        .as_array()
        .expect("accounts")
        .iter()
        .filter(|a| accounts.iter().any(|id| a["account_id"] == json!(id)))
        .collect();
    assert_eq!(google.len(), accounts.len());
    for account in google {
        assert_eq!(account["state"], json!("connected"));
        assert_eq!(
            account["calendars"].as_array().map(Vec::len),
            Some(MAX_CALENDARS_PER_ACCOUNT)
        );
    }
    assert_eq!(
        snapshot["provider_accounts"].as_array().map(Vec::len),
        Some(accounts.len())
    );
    assert!(
        frames.largest <= MAX_FRAME_BYTES,
        "{} sent {} bytes",
        frames.which,
        frames.largest
    );
    assert_eq!(
        frames.which, "the get_snapshot at the end",
        "the largest owner frame, of {} bytes",
        frames.largest
    );

    // The owner is still subscribed: a command after the last step still sends its notice.
    let agent = snapshot["agents"]
        .as_array()
        .expect("agents")
        .iter()
        .find(|a| a["agent_id"] == json!(AGENT))
        .cloned()
        .expect("the seeded agent");
    let (response, output) = h.owner(
        "pause_agent",
        json!({"target": {"kind": "agent", "agent_id": AGENT,
                          "expected_revision": agent["revision"]},
               "paused": true}),
    );
    frames.see("pause_agent", &output);
    let _ = result(&response);
    assert!(
        !notices_of(&output, "agent").is_empty(),
        "the owner is no longer subscribed"
    );
    h.verify();
}
