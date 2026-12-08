//! The release of a result (B.2, B.4, B.5): a list's content, its digest, where the result a
//! result request names is held, the commit that releases a result to the call that waits for
//! it, and the release record the owner's details show.
//!
//! A result leaves the core only in the held answer of the call that released it. The release
//! commit writes the release record and moves the request to `completed`; once the commit
//! returned, the result goes to the held answers of the same step (`AfterCommit::released`),
//! and the end of that step answers the call with it. A list's content is built in the release
//! commit from the broker's own records and never stored: only its digest is. A read's held
//! result is read from its payload in the release commit and purged in the same commit; a
//! change's outcome is its recorded event, released as often as asked.

use fabric_desktop_contracts::agent::{Action, ListedAccount, ListedCalendar, ToolResult};
use fabric_desktop_contracts::common::{EventRef, ToolName};
use fabric_desktop_contracts::digest::sha256_hex;
use fabric_desktop_contracts::owner::{self, AccountState, ReleaseRecord, Request};
use fabric_desktop_contracts::scalar::{Digest, Id, List};
use fabric_desktop_contracts::{MAX_FRAME_BYTES, RequestState, canonical};
use fabric_storage::{
    Mutation, PurgeCause, ReadTx, ReleaseKind, ReleaseRow, StoreFault, UndecidedCause, WriteTx,
};

use crate::ports::ProofDone;
use crate::service::core::InFlight;
use crate::service::held::{HeldAnswer, answer_reply};
use crate::service::pipeline::{RequestKind, advance, undecide};
use crate::service::purge::purge_held;
use crate::service::reducer::Event;
use crate::service::requests::{holds_result, record_of};
use crate::service::{Cx, invariant, plain, timestamp};

/// The most grant ids a release record shows (D.6.2).
const MAX_RECORD_GRANTS: usize = 50;

/// Where the result a result request names is held for its agent (0.5.3, B.5.3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ResultSource {
    /// The outcome of an applied change: its recorded event, `None` for a delete.
    Effect {
        /// The change's effect.
        effect_id: Id,
        /// The event the change left.
        event: Option<EventRef>,
    },
    /// A read's held result.
    Held {
        /// The held result.
        held_result_id: Id,
        /// Its kind: `availability` or `events`.
        kind: ReleaseKind,
    },
}

/// The result `target` holds for `agent_id` at `now_ms`, or `None` (B.5.3, BD10, R5-166).
///
/// A read (availability or event details) holds one while its held result exists, is the
/// agent's, is of the read's kind, is not purged and `now_ms` is before its purge time. A change
/// holds its outcome when it is the agent's, is `applied` or `reconciled`, and its effect has
/// its event recorded (`effect_event`), which is what the store demands of the release of an
/// effect; the event is set for every change but a delete, and absent for a delete. A list, a
/// result request, an unknown request and another agent's request hold none.
pub(crate) fn result_source(
    r: &ReadTx<'_>,
    agent_id: &Id,
    target: &Id,
    now_ms: i64,
) -> Result<Option<ResultSource>, StoreFault> {
    let Some(record) = r.request(target)? else {
        return Ok(None);
    };
    if &record.row.request.agent_id != agent_id {
        return Ok(None);
    }
    let tool = record.row.request.tool;
    if holds_result(tool) {
        let kind = if tool == ToolName::CalendarAvailability {
            ReleaseKind::Availability
        } else {
            ReleaseKind::Events
        };
        let Some(held) = r.held_result_of(target)? else {
            return Ok(None);
        };
        let holds = &held.row.agent_id == agent_id
            && held.row.kind == kind
            && held.purged.is_none()
            && now_ms < held.row.purge_due_at_ms;
        return Ok(holds.then_some(ResultSource::Held {
            held_result_id: held.row.held_result_id,
            kind,
        }));
    }
    if RequestKind::of(tool) != Some(RequestKind::Change)
        || !matches!(
            record.row.request.status.state(),
            RequestState::Applied | RequestState::Reconciled
        )
    {
        return Ok(None);
    }
    let Some(effect) = r.effect_of(target)? else {
        return Ok(None);
    };
    let Some((event, _)) = r.effect_event(&effect.effect_id)? else {
        return Ok(None);
    };
    if event.is_some() == (tool == ToolName::ProposeDelete) {
        return Ok(None);
    }
    Ok(Some(ResultSource::Effect {
        effect_id: effect.effect_id,
        event,
    }))
}

/// The domain line of a result's digest: the broker's own, not a domain of the contract.
const RESULT_DOMAIN: &str = "fabric-broker-result-v1\n";

/// The calendar list an agent is released (B.4.2): every connected account with at least one
/// selected calendar, in account id order, each with its selected calendars in calendar id
/// order, from the accounts' records. No provider is asked.
pub(crate) fn list_result(r: &ReadTx<'_>) -> Result<ToolResult, StoreFault> {
    let mut accounts = Vec::new();
    // The store reads the accounts in account id order.
    for account in r.accounts()? {
        if account.state != AccountState::Connected {
            continue;
        }
        let mut calendars: Vec<ListedCalendar> = account
            .calendars
            .iter()
            .filter(|c| c.selected)
            .map(|c| ListedCalendar {
                calendar_id: c.calendar_id.clone(),
                name: c.name.clone(),
                access: c.access,
                agent_drafts: c.agent_drafts,
            })
            .collect();
        if calendars.is_empty() {
            continue;
        }
        calendars.sort_by(|a, b| a.calendar_id.as_str().cmp(b.calendar_id.as_str()));
        accounts.push(ListedAccount {
            account_id: account.account_id,
            calendars: List::new(calendars).map_err(|_| invariant("a list of calendars"))?,
        });
    }
    Ok(ToolResult::Calendars {
        accounts: List::new(accounts).map_err(|_| invariant("a list of accounts"))?,
    })
}

/// The canonical form of a result.
fn canonical_result(result: &ToolResult) -> Result<String, StoreFault> {
    serde_json::to_value(result)
        .map(|value| canonical(&value))
        .map_err(|_| invariant("a result serializes"))
}

/// The digest of a canonical result: `sha256:` and the lowercase hex of SHA-256 over the
/// domain line and the canonical result.
fn digest_of(content: &str) -> Result<Digest, StoreFault> {
    Digest::new(format!(
        "sha256:{}",
        sha256_hex(&format!("{RESULT_DOMAIN}{content}"))
    ))
    .map_err(|_| invariant("a SHA-256 in lowercase hex is a digest"))
}

/// The digest of `result` a release record keeps (B.4.3): over the domain line
/// `fabric-broker-result-v1` and the canonical result.
pub(crate) fn result_digest(result: &ToolResult) -> Result<Digest, StoreFault> {
    digest_of(&canonical_result(result)?)
}

/// The length in bytes, line feed included, of the answer to `call` for `request` that carries
/// the result whose canonical form is `content`. The answer is built once with no result; its
/// canonical line holds that absent result as `null`, which the result's canonical form
/// replaces in place.
fn answer_line_len(call: &HeldAnswer, request: &Request, content: &str) -> usize {
    let without = answer_reply(
        call.connection,
        call.call_id.clone(),
        call.tool,
        request,
        None,
    )
    .frame
    .to_line()
    .len();
    without.saturating_sub("null".len()) + content.len()
}

/// What a release commit releases, once its source was read in the commit.
enum Released {
    /// A list's own content.
    List,
    /// A read's held result, purged by the release.
    Held {
        /// The held result.
        held_result_id: Id,
        /// Its kind.
        kind: ReleaseKind,
    },
    /// A change's outcome.
    Effect,
}

/// The result `source` holds, read in this transaction: a read's payload with its digest
/// checked and decoded as the contract's result of the held kind, or a change's outcome.
/// `None` when the payload is gone, its digest does not match, it does not decode, or it
/// decodes to another kind (B.4.1 step 2, R5-169).
fn source_result(
    r: &ReadTx<'_>,
    source: ResultSource,
) -> Result<Option<(ToolResult, Released)>, StoreFault> {
    match source {
        ResultSource::Effect { event, .. } => {
            Ok(Some((ToolResult::Effect { event }, Released::Effect)))
        }
        ResultSource::Held {
            held_result_id,
            kind,
        } => {
            let Some(payload) = r.held_payload(&held_result_id)? else {
                return Ok(None);
            };
            let Ok(result) = serde_json::from_slice::<ToolResult>(&payload) else {
                return Ok(None);
            };
            let fits = matches!(
                (kind, &result),
                (ReleaseKind::Availability, ToolResult::Availability { .. })
                    | (ReleaseKind::Events, ToolResult::Events { .. })
            );
            Ok(fits.then_some((
                result,
                Released::Held {
                    held_result_id,
                    kind,
                },
            )))
        }
    }
}

/// The release commit (B.4.1, R5-117, R5-169), after `ProofRecorded` and `ReliedGrantSet` of
/// the fresh Permit. The result is built in this transaction: a list's content from the
/// broker's records; for a result request, the source of the result it names, read again
/// here, and with no source, or a read's payload gone or not of its kind, the request ends
/// `undecided` (`result_not_held`) and nothing is released. When the answer to `call` with
/// the result would pass the frame bound the request ends `undecided` (`result_too_large`):
/// nothing is released, purged or ended. Otherwise `ResultReleased` with the proof's
/// authorizing grants; for a read's result, then its purge with the cause `released`, which
/// ends the read's own one-request grant `consumed`; then the move to `completed`, which ends
/// a one-request grant a list made `consumed` before its own move. The result goes to
/// `call`'s held answer once the commit returned, and nowhere else.
pub(crate) fn release(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    job: &InFlight,
    done: &ProofDone,
    call: &HeldAnswer,
) -> Result<(), StoreFault> {
    let request_id = &job.request_id;
    let record = record_of(tx, request_id)?;
    let agent_id = record.row.request.agent_id.clone();
    let report = done
        .report
        .as_ref()
        .ok_or(invariant("a release rests on its report"))?;
    let (subject, result, released) = match &record.row.action {
        Action::CalendarList(_) => (request_id.clone(), list_result(&tx.read())?, Released::List),
        Action::RequestResult(arguments) => {
            let target = &arguments.request_id;
            let found = match result_source(&tx.read(), &agent_id, target, cx.now_ms)? {
                Some(source) => source_result(&tx.read(), source)?,
                None => None,
            };
            let Some((result, released)) = found else {
                return undecide(tx, cx, request_id, UndecidedCause::ResultNotHeld);
            };
            (target.clone(), result, released)
        }
        _ => {
            return Err(invariant(
                "only a list or a result request releases a result",
            ));
        }
    };
    let content = canonical_result(&result)?;
    // The answer as it will leave: the request completed now, and the result in place of the
    // `null` an answer with no result carries.
    let mut completed = record.row.request.clone();
    completed.status = plain(RequestState::Completed)?;
    completed.updated_at = timestamp(cx.now_ms);
    if answer_line_len(call, &completed, &content) > MAX_FRAME_BYTES + 1 {
        return undecide(tx, cx, request_id, UndecidedCause::ResultTooLarge);
    }
    let (kind, held_result_id, result_digest) = match &released {
        Released::List => (ReleaseKind::Calendars, None, Some(result_digest(&result)?)),
        Released::Held {
            held_result_id,
            kind,
        } => (*kind, Some(held_result_id.clone()), None),
        Released::Effect => (ReleaseKind::Effect, None, Some(result_digest(&result)?)),
    };
    tx.apply(Mutation::ResultReleased {
        release: ReleaseRow {
            release_id: crate::ids::new_id("release"),
            request_id: request_id.clone(),
            subject_request_id: subject.clone(),
            agent_id,
            kind,
            proof_id: report.proof_id.clone(),
            grant_ids: done.authorizing_grants.clone(),
            held_result_id,
            result_digest,
            released_at_ms: cx.now_ms,
        },
    })?;
    if let Released::Held { .. } = released {
        let held = tx
            .read()
            .held_result_of(&subject)?
            .ok_or(invariant("a released result is held"))?;
        let _ = purge_held(tx, cx, &held.row, PurgeCause::Released)?;
    }
    advance(tx, cx, request_id, Event::Release, None, None)?;
    cx.after.released.push((request_id.clone(), result));
    Ok(())
}

/// The contract's kind of a stored release kind.
#[must_use]
const fn release_kind(kind: ReleaseKind) -> owner::ReleaseKind {
    match kind {
        ReleaseKind::Calendars => owner::ReleaseKind::Calendars,
        ReleaseKind::Availability => owner::ReleaseKind::Availability,
        ReleaseKind::Events => owner::ReleaseKind::Events,
        ReleaseKind::Effect => owner::ReleaseKind::Effect,
    }
}

/// The record the owner's details show of a stored release: no content and no digest. It
/// names the first 50 distinct grants of the release in stored order (D.6.2, R5-171).
pub(crate) fn release_record(row: ReleaseRow) -> Result<ReleaseRecord, StoreFault> {
    let mut grant_ids: Vec<Id> = Vec::new();
    for grant_id in row.grant_ids {
        if grant_ids.len() == MAX_RECORD_GRANTS {
            break;
        }
        if !grant_ids.contains(&grant_id) {
            grant_ids.push(grant_id);
        }
    }
    Ok(ReleaseRecord {
        release_id: row.release_id,
        request_id: row.request_id,
        kind: release_kind(row.kind),
        proof_id: row.proof_id,
        grant_ids: List::new(grant_ids)
            .map_err(|_| invariant("a release record names at most 50 distinct grants"))?,
        released_at: timestamp(row.released_at_ms),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use fabric_desktop_contracts::common::CalendarAccess;
    use fabric_desktop_contracts::scalar::{Id, Label};

    /// B.4.3: the digest of a result is `sha256:` over the domain line and the canonical
    /// result. The canonical form of one list is written out.
    #[test]
    fn a_results_digest_is_over_its_domain_line_and_its_canonical_form() {
        let result = ToolResult::Calendars {
            accounts: List::new(vec![ListedAccount {
                account_id: Id::new("acct-1").unwrap(),
                calendars: List::new(vec![ListedCalendar {
                    calendar_id: Id::new("cal-primary").unwrap(),
                    name: Label::new("Calendar").unwrap(),
                    access: CalendarAccess::Owner,
                    agent_drafts: false,
                }])
                .unwrap(),
            }])
            .unwrap(),
        };
        let content = canonical_result(&result).unwrap();
        assert_eq!(
            content,
            "{\"accounts\":[{\"account_id\":\"acct-1\",\"calendars\":[{\"access\":\"owner\",\
             \"agent_drafts\":false,\"calendar_id\":\"cal-primary\",\"name\":\"Calendar\"}]}],\
             \"kind\":\"calendars\"}"
        );
        let expected = format!(
            "sha256:{}",
            sha256_hex(&format!("fabric-broker-result-v1\n{content}"))
        );
        assert_eq!(result_digest(&result).unwrap().as_str(), expected);
    }

    /// B.4.1 step 3: the length the release commit measures against the frame bound is the
    /// length of the answer that carries the result, line feed included.
    #[test]
    fn the_measured_answer_is_the_answer_that_leaves() {
        use crate::ports::ConnectionId;
        use fabric_desktop_contracts::common::ToolName;
        use serde_json::json;

        let at = serde_json::to_value(crate::format_timestamp(1_795_190_400_000)).unwrap();
        let request: Request = serde_json::from_value(json!({
            "request_id": "request-1",
            "revision": 4,
            "agent_id": "agent-a",
            "tool": "fabric_calendar_list",
            "account_id": null,
            "received_at": at,
            "updated_at": at,
            "request_digest": format!("sha256:{}", "c".repeat(64)),
            "status": {"state": "completed"}
        }))
        .unwrap();
        let call = HeldAnswer {
            seq: 0,
            connection: ConnectionId(1),
            session_id: Id::new("session-1").unwrap(),
            call_id: Id::new("call-1").unwrap(),
            tool: ToolName::CalendarList,
            request_id: Id::new("request-1").unwrap(),
            deadline_ms: 0,
        };
        let calendar = |n: usize| ListedCalendar {
            calendar_id: Id::new(format!("cal-{n}")).unwrap(),
            name: Label::new(format!("Calendar \"{n}\" é")).unwrap(),
            access: CalendarAccess::Writer,
            agent_drafts: n.is_multiple_of(2),
        };
        let empty = ToolResult::Calendars {
            accounts: List::new(Vec::new()).unwrap(),
        };
        let two = ToolResult::Calendars {
            accounts: List::new(vec![
                ListedAccount {
                    account_id: Id::new("acct-1").unwrap(),
                    calendars: List::new(vec![calendar(1), calendar(2)]).unwrap(),
                },
                ListedAccount {
                    account_id: Id::new("acct-2").unwrap(),
                    calendars: List::new(vec![calendar(3)]).unwrap(),
                },
            ])
            .unwrap(),
        };
        for result in [empty, two] {
            let content = canonical_result(&result).unwrap();
            let line = answer_reply(
                call.connection,
                call.call_id.clone(),
                call.tool,
                &request,
                Some(result),
            )
            .frame
            .to_line();
            assert_eq!(answer_line_len(&call, &request, &content), line.len());
        }
    }

    /// R5-170: the answer to a result request that releases the largest result the core
    /// stores (`MAX_READ_RESULT_BYTES` canonical bytes), with ids of the largest length the
    /// contract allows, fits one frame with room to spare. No read the core stores is too
    /// large to release.
    #[test]
    fn the_largest_stored_read_in_the_largest_answer_fits_a_frame() {
        use crate::broker::MAX_READ_RESULT_BYTES;
        use crate::ports::ConnectionId;
        use fabric_desktop_contracts::common::ToolName;
        use serde_json::json;

        let long = |prefix: &str| format!("{prefix}{}", "x".repeat(128 - prefix.len()));
        let at = serde_json::to_value(crate::format_timestamp(1_795_190_400_000)).unwrap();
        let request: Request = serde_json::from_value(json!({
            "request_id": long("request-"),
            "revision": 4,
            "agent_id": long("agent-"),
            "tool": "fabric_request_result",
            "account_id": null,
            "received_at": at,
            "updated_at": at,
            "request_digest": format!("sha256:{}", "c".repeat(64)),
            "status": {"state": "completed"}
        }))
        .unwrap();
        let call = HeldAnswer {
            seq: 0,
            connection: ConnectionId(1),
            session_id: Id::new(long("session-")).unwrap(),
            call_id: Id::new(long("call-")).unwrap(),
            tool: ToolName::RequestResult,
            request_id: Id::new(long("request-")).unwrap(),
            deadline_ms: 0,
        };
        let content = "x".repeat(MAX_READ_RESULT_BYTES);
        let line = answer_line_len(&call, &request, &content);
        assert!(line > MAX_READ_RESULT_BYTES, "{line}");
        assert!(line < MAX_FRAME_BYTES, "{line}");
        assert!(MAX_FRAME_BYTES - line > 200_000, "{line}");
    }

    /// D.6.2, R5-171: a release record names the first 50 distinct grants of its release in
    /// stored order, and a release that rests on more is no fault.
    #[test]
    fn a_release_record_names_the_first_50_grants() {
        let grant = |n: usize| Id::new(format!("grant-{n:02}")).unwrap();
        let mut grant_ids: Vec<Id> = (0..60).map(grant).collect();
        grant_ids.insert(3, grant(1));
        let row = ReleaseRow {
            release_id: Id::new("release-1").unwrap(),
            request_id: Id::new("request-2").unwrap(),
            subject_request_id: Id::new("request-1").unwrap(),
            agent_id: Id::new("agent-a").unwrap(),
            kind: ReleaseKind::Availability,
            proof_id: Id::new("proof-1").unwrap(),
            grant_ids,
            held_result_id: Some(Id::new("held-1").unwrap()),
            result_digest: None,
            released_at_ms: 1_795_190_400_000,
        };
        let record = release_record(row.clone()).unwrap();
        let expected: Vec<Id> = (0..50).map(grant).collect();
        assert_eq!(record.grant_ids.to_vec(), expected);
        let few = ReleaseRow {
            grant_ids: vec![grant(7), grant(3)],
            ..row
        };
        assert_eq!(
            release_record(few).unwrap().grant_ids.to_vec(),
            vec![grant(7), grant(3)]
        );
    }

    /// X21: each stored release kind maps to the contract's kind of the same name.
    #[test]
    fn each_stored_release_kind_maps_to_the_contracts() {
        for kind in ReleaseKind::ALL {
            let mapped = serde_json::to_value(release_kind(kind)).unwrap();
            assert_eq!(mapped, serde_json::json!(kind.name()));
        }
    }
}
