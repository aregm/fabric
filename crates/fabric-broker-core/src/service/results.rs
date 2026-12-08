//! The release of a result (B.2, B.4): a list's content, its digest, the commit that releases
//! it to the call that waits for it, and the release record the owner's details show.
//!
//! A result leaves the core only in the held answer of the call that released it. The release
//! commit writes the release record and moves the request to `completed`; once the commit
//! returned, the result goes to the held answers of the same step (`AfterCommit::released`),
//! and the end of that step answers the call with it. A list's content is built in the release
//! commit from the broker's own records and never stored: only its digest is.

use fabric_desktop_contracts::agent::{Action, ListedAccount, ListedCalendar, ToolResult};
use fabric_desktop_contracts::digest::sha256_hex;
use fabric_desktop_contracts::owner::{self, AccountState, ReleaseRecord, Request};
use fabric_desktop_contracts::scalar::{Digest, List};
use fabric_desktop_contracts::{MAX_FRAME_BYTES, RequestState, canonical};
use fabric_storage::{
    Mutation, ReadTx, ReleaseKind, ReleaseRow, StoreFault, UndecidedCause, WriteTx,
};

use crate::ports::ProofDone;
use crate::service::core::InFlight;
use crate::service::held::{HeldAnswer, answer_reply};
use crate::service::pipeline::{advance, undecide};
use crate::service::reducer::Event;
use crate::service::requests::record_of;
use crate::service::{Cx, invariant, plain, timestamp};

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

/// The release commit of a list (B.4.1, R5-117), after `ProofRecorded` and `ReliedGrantSet`
/// of its fresh Permit: the list's content is built from this transaction; when the answer to
/// `call` with it would pass the frame bound the list ends `undecided` (`result_too_large`)
/// and nothing is released. Otherwise `ResultReleased` with the proof's authorizing grants and
/// the content's digest, then the move to `completed`, which ends a one-request grant the list
/// made `consumed` before its own move. The result goes to `call`'s held answer once the
/// commit returned.
pub(crate) fn release(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    job: &InFlight,
    done: &ProofDone,
    call: &HeldAnswer,
) -> Result<(), StoreFault> {
    let request_id = &job.request_id;
    let record = record_of(tx, request_id)?;
    if !matches!(record.row.action, Action::CalendarList(_)) {
        return Err(invariant("only a list releases its own result"));
    }
    let report = done
        .report
        .as_ref()
        .ok_or(invariant("a release rests on its report"))?;
    let result = list_result(&tx.read())?;
    let content = canonical_result(&result)?;
    // The answer as it will leave: the request completed now, and the result in place of the
    // `null` an answer with no result carries.
    let mut completed = record.row.request.clone();
    completed.status = plain(RequestState::Completed)?;
    completed.updated_at = timestamp(cx.now_ms);
    if answer_line_len(call, &completed, &content) > MAX_FRAME_BYTES + 1 {
        return undecide(tx, cx, request_id, UndecidedCause::ResultTooLarge);
    }
    tx.apply(Mutation::ResultReleased {
        release: ReleaseRow {
            release_id: crate::ids::new_id("release"),
            request_id: request_id.clone(),
            subject_request_id: request_id.clone(),
            agent_id: record.row.request.agent_id.clone(),
            kind: ReleaseKind::Calendars,
            proof_id: report.proof_id.clone(),
            grant_ids: done.authorizing_grants.clone(),
            held_result_id: None,
            result_digest: Some(result_digest(&result)?),
            released_at_ms: cx.now_ms,
        },
    })?;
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

/// The record the owner's details show of a stored release: no content and no digest.
pub(crate) fn release_record(row: ReleaseRow) -> Result<ReleaseRecord, StoreFault> {
    Ok(ReleaseRecord {
        release_id: row.release_id,
        request_id: row.request_id,
        kind: release_kind(row.kind),
        proof_id: row.proof_id,
        grant_ids: List::new(row.grant_ids)
            .map_err(|_| invariant("a release rests on at most 50 distinct grants"))?,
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

    /// X21: each stored release kind maps to the contract's kind of the same name.
    #[test]
    fn each_stored_release_kind_maps_to_the_contracts() {
        for kind in ReleaseKind::ALL {
            let mapped = serde_json::to_value(release_kind(kind)).unwrap();
            assert_eq!(mapped, serde_json::json!(kind.name()));
        }
    }
}
