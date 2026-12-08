//! The trusted facts of one proof (10.3), read in one transaction plus the activity of this run.
//!
//! Decision L6 and reading 11.3 W2: `connected` holds every connected account and
//! `calendars` every selected calendar of those accounts, not only the ones the action names.

use fabric_desktop_contracts::RequestState;
use fabric_desktop_contracts::agent::Action;
use fabric_desktop_contracts::common::{CalendarAccess, CalendarRef, ToolName};
use fabric_desktop_contracts::owner::{
    AccountState, Grant, GrantTerm, ProofPurpose, RecipientRule, RecipientSet,
};
use fabric_desktop_contracts::scalar::Id;
use fabric_storage::{OpenEffect, ReadTx, RequestRecord, StoreFault, SystemAction};

use crate::broker::PROOF_WATCHDOG_MS;
use crate::ports::{
    CalendarFact, FactActor, GrantFact, PendingEffect, ProofAction, ProofJob, SessionFact,
    SystemProofJob, TrustedFacts, system_action_digest,
};
use crate::service::grants::{grant_is_valid, origin_terms};
use crate::service::requests::holds_result;
use crate::service::results::result_source;
use crate::service::{Activity, epochs};

/// The grants a proof of `request_id` of `tool` is offered (10.3, B.7.1): the agent's live
/// grants, a one-request grant only for its origin request and, when the request is a result
/// request that names a read holding a result for the agent now, for that read (`released`),
/// and every relied grant even when it ended. A live grant that names only `fabric_calendar_list` and carries no recipient rule is
/// offered only to a list (ruling R5-144): a list holds no result, so a result request never
/// discloses one (VC2), and such a grant can serve no other tool and approves no recipient, so
/// offering it to any other request could change no verdict and would only make the check
/// slower. The rule reads the request's own tool.
#[must_use]
pub(crate) fn offered_grants(
    agents_grants: Vec<Grant>,
    request_id: &Id,
    tool: ToolName,
    released: Option<&Id>,
    relied: &[Id],
) -> Vec<Grant> {
    agents_grants
        .into_iter()
        .filter(|g| {
            if relied.contains(&g.grant_id) {
                return true;
            }
            if tool != ToolName::CalendarList && serves_only_lists(g) {
                return false;
            }
            g.ended.is_none()
                && match g.term {
                    GrantTerm::OneRequest { .. } => {
                        let origin = g.origin.request_id();
                        origin == Some(request_id) || (released.is_some() && origin == released)
                    }
                    GrantTerm::Session { .. } | GrantTerm::UntilRevoked => true,
                }
        })
        .collect()
}

/// True when `grant` names only the tool `fabric_calendar_list` and carries no recipient rule.
fn serves_only_lists(grant: &Grant) -> bool {
    *grant.tools == [ToolName::CalendarList] && grant.scope.recipients.is_none()
}

/// `TrustedFacts.pending_effects` from `ReadTx::open_effects`.
#[must_use]
pub(crate) fn pending_effects(open: Vec<OpenEffect>) -> Vec<PendingEffect> {
    open.into_iter()
        .map(|o| PendingEffect {
            calendar: CalendarRef {
                account_id: o.effect.account_id,
                calendar_id: o.effect.calendar_id,
            },
            provider_event_id: o.event_id,
        })
        .collect()
}

/// The grant facts of the offered grants: `ended` when ended or failing the validity predicate
/// now, `used` as B.7.2 defines it (`grants::origin_terms`): a one-request grant of a read once
/// its result was released, of a change once the change was applied, of a list once the list
/// completed.
pub(crate) fn grant_facts(
    r: &ReadTx<'_>,
    activity: &Activity,
    now_ms: i64,
    grants: Vec<Grant>,
) -> Result<Vec<GrantFact>, StoreFault> {
    let mut facts = Vec::with_capacity(grants.len());
    for grant in grants {
        let (origin_open, used) = origin_terms(r, &grant)?;
        let session = activity.sessions.get(&grant.agent_id);
        let ended = !grant_is_valid(&grant, session, origin_open, now_ms);
        facts.push(GrantFact { grant, used, ended });
    }
    Ok(facts)
}

/// The current recipient sets the grants name, each once.
fn named_sets(r: &ReadTx<'_>, grants: &[GrantFact]) -> Result<Vec<RecipientSet>, StoreFault> {
    let mut ids: Vec<Id> = Vec::new();
    for fact in grants {
        if let Some(RecipientRule::RecipientSets(named)) = &fact.grant.scope.recipients {
            for id in named.iter() {
                if !ids.contains(id) {
                    ids.push(id.clone());
                }
            }
        }
    }
    let mut sets = Vec::with_capacity(ids.len());
    for id in &ids {
        if let Some(set) = r.recipient_set(id)? {
            sets.push(set);
        }
    }
    Ok(sets)
}

/// The connected accounts and every selected calendar of a connected account, with its
/// writable and Agent Drafts marks (decision L6, reading 11.3 W2). A proof's facts and a card's
/// proposed duration (`durations::proposed_duration`) both read them here, so the card is
/// computed from the calendars the proof saw.
pub(crate) fn selected_calendars(
    r: &ReadTx<'_>,
) -> Result<(Vec<Id>, Vec<CalendarFact>), StoreFault> {
    let mut connected = Vec::new();
    let mut calendars = Vec::new();
    for account in r.accounts()? {
        if account.state != AccountState::Connected {
            continue;
        }
        for calendar in account.calendars.iter().filter(|c| c.selected) {
            calendars.push(CalendarFact {
                calendar: CalendarRef {
                    account_id: account.account_id.clone(),
                    calendar_id: calendar.calendar_id.clone(),
                },
                writable: matches!(
                    calendar.access,
                    CalendarAccess::Owner | CalendarAccess::Writer
                ),
                agent_drafts: calendar.agent_drafts,
            });
        }
        connected.push(account.account_id);
    }
    Ok((connected, calendars))
}

/// The proof job of `request` for `purpose`, its facts read in one transaction (`r`). The event
/// and the fence's event revision come from one read of the request's latest observation that
/// found the event (both `None` when it has none). The job id is 0; the core numbers the job
/// when it hands it out, after commit.
///
/// A result request (`fabric_request_result`) proves the release of its target (B.5.2): the
/// action is `Disclose` of the target's action, bound to the target's digest; `result_held`
/// says whether the target holds a result for the agent now (`result_source`, B.5.3); the
/// target's one-request grant is offered when the target is a read that holds a result now. It
/// names no event: a result request has no observation of its own.
pub(crate) fn proof_job(
    r: &ReadTx<'_>,
    activity: &Activity,
    now_ms: i64,
    request: &RequestRecord,
    purpose: ProofPurpose,
) -> Result<ProofJob, StoreFault> {
    let agent_id = &request.row.request.agent_id;
    let request_id = &request.row.request.request_id;
    let agent = r
        .agent(agent_id)?
        .ok_or(crate::service::invariant("the agent exists"))?;
    let relied = match purpose {
        ProofPurpose::Classification => Vec::new(),
        ProofPurpose::FreshPermit => request.relied_grant_ids.clone(),
    };
    let target = match &request.row.action {
        Action::RequestResult(arguments) => Some(r.request(&arguments.request_id)?.ok_or(
            crate::service::invariant("a result request names a request"),
        )?),
        _ => None,
    };
    let result_held = match &target {
        Some(target) => {
            result_source(r, agent_id, &target.row.request.request_id, now_ms)?.is_some()
        }
        None => false,
    };
    let released = target
        .as_ref()
        .filter(|t| result_held && holds_result(t.row.request.tool))
        .map(|t| &t.row.request.request_id);
    let offered = offered_grants(
        r.grants_of_agent(agent_id)?,
        request_id,
        request.row.action.tool(),
        released,
        &relied,
    );
    let grants = grant_facts(r, activity, now_ms, offered)?;
    let recipient_sets = named_sets(r, &grants)?;
    let (connected, calendars) = selected_calendars(r)?;
    let counters = r.counters()?;
    let (event, event_revision) = match r.latest_observation(request_id)? {
        Some(observation) => (observation.facts, observation.revision),
        None => (None, None),
    };
    let facts = TrustedFacts {
        actor: FactActor::Agent(agent_id.clone()),
        paused: agent.paused,
        now_ms,
        session: activity.sessions.get(agent_id).map(|s| SessionFact {
            session_id: s.session_id.clone(),
            last_active_ms: s.last_active_ms,
        }),
        profile: r.active_profile()?.2,
        connected,
        calendars,
        warning_calendars: r.preferences()?.settings.warning_calendars.to_vec(),
        grants,
        recipient_sets,
        event,
        relied,
        result_held,
        pending_effects: pending_effects(r.open_effects()?),
        pause_epoch: counters.pause_epoch,
        revocation_epoch: counters.revocation_epoch,
    };
    let started_at_ms = u64::try_from(now_ms).unwrap_or(0);
    let (action, action_digest) = match target {
        Some(target) => (
            ProofAction::Disclose(target.row.action.clone()),
            target.row.action.digest(),
        ),
        None => (
            ProofAction::Agent(request.row.action.clone()),
            request.row.action.digest(),
        ),
    };
    Ok(ProofJob {
        job_id: 0,
        request_id: request_id.clone(),
        purpose,
        action,
        action_digest,
        facts,
        fence: epochs::fence_now(counters, event_revision),
        started_at_ms,
        deadline_ms: started_at_ms + PROOF_WATCHDOG_MS,
    })
}

/// The system proof job of `action` (B.11.2), its facts read in one transaction (`r`): the
/// actor `System`, not paused, no session, no grant, no recipient set, no relied grant, no held
/// result and no event; the connected accounts, the selected calendars, the warning calendars,
/// the profile in force, the open effects and both epochs as an agent proof reads them. The
/// fence names no event revision. The job id is 0; the core numbers the job when it hands it
/// out, after commit.
pub(crate) fn system_proof_job(
    r: &ReadTx<'_>,
    now_ms: i64,
    action: SystemAction,
    serves: Option<Id>,
    expects: Option<RequestState>,
) -> Result<SystemProofJob, StoreFault> {
    let (connected, calendars) = selected_calendars(r)?;
    let counters = r.counters()?;
    let facts = TrustedFacts {
        actor: FactActor::System,
        paused: false,
        now_ms,
        session: None,
        profile: r.active_profile()?.2,
        connected,
        calendars,
        warning_calendars: r.preferences()?.settings.warning_calendars.to_vec(),
        grants: Vec::new(),
        recipient_sets: Vec::new(),
        event: None,
        relied: Vec::new(),
        result_held: false,
        pending_effects: pending_effects(r.open_effects()?),
        pause_epoch: counters.pause_epoch,
        revocation_epoch: counters.revocation_epoch,
    };
    let started_at_ms = u64::try_from(now_ms).unwrap_or(0);
    Ok(SystemProofJob {
        job_id: 0,
        action_digest: system_action_digest(&action),
        action,
        facts,
        fence: epochs::fence_now(counters, None),
        serves,
        expects,
        started_at_ms,
        deadline_ms: started_at_ms + PROOF_WATCHDOG_MS,
    })
}

#[cfg(test)]
mod tests {
    use fabric_desktop_contracts::owner::Grant;
    use fabric_storage::EffectRow;
    use serde_json::json;

    use super::*;

    const CREATE: ToolName = ToolName::ProposeCreate;

    fn grant(grant_id: &str, term: serde_json::Value, origin: &str, ended: bool) -> Grant {
        grant_of(
            grant_id,
            term,
            origin,
            ended,
            &json!(["fabric_calendar_propose_create"]),
            &json!(null),
        )
    }

    fn grant_of(
        grant_id: &str,
        term: serde_json::Value,
        origin: &str,
        ended: bool,
        tools: &serde_json::Value,
        recipients: &serde_json::Value,
    ) -> Grant {
        let ended =
            ended.then(|| json!({"at": "2026-11-20T16:00:00.000Z", "reason": "revoked_by_owner"}));
        fabric_desktop_contracts::decode_record(
            serde_json::to_string(&json!({
                "grant_id": grant_id,
                "revision": if ended.is_some() { 2 } else { 1 },
                "agent_id": "agent-a",
                "purpose": "Plan the week.",
                "tools": tools,
                "scope": {
                    "calendars": [{"account_id": "acct-1", "calendar_id": "cal-1"}],
                    "window": null, "fields": null, "recipients": recipients,
                    "send_updates": null
                },
                "term": term,
                "origin": {"request_id": origin, "approval_digest": format!("sha256:{}", "c".repeat(64))},
                "policy": {"profile_id": "careful", "version": 1},
                "revocation_epoch": 0,
                "created_at": "2026-11-20T16:00:00.000Z",
                "ended": ended
            }))
            .unwrap()
            .as_bytes(),
        )
        .unwrap()
    }

    fn id(text: &str) -> Id {
        Id::new(text).unwrap()
    }

    fn ids(grants: &[Grant]) -> Vec<&str> {
        grants.iter().map(|g| g.grant_id.as_str()).collect()
    }

    fn one_request() -> serde_json::Value {
        json!({"kind": "one_request", "action_digest": format!("sha256:{}", "d".repeat(64))})
    }

    fn until_revoked() -> serde_json::Value {
        json!({"kind": "until_revoked", "expires_at": null})
    }

    #[test]
    fn a_one_request_grant_is_offered_only_to_its_origin_request() {
        let grants = vec![
            grant("grant-own", one_request(), "request-1", false),
            grant("grant-other", one_request(), "request-2", false),
            grant("grant-kept", until_revoked(), "request-2", false),
        ];
        assert_eq!(
            ids(&offered_grants(
                grants.clone(),
                &id("request-1"),
                CREATE,
                None,
                &[]
            )),
            ["grant-own", "grant-kept"]
        );
        assert_eq!(
            ids(&offered_grants(grants, &id("request-2"), CREATE, None, &[])),
            ["grant-other", "grant-kept"]
        );
    }

    /// B.7.1 (D18): a read's one-request grant is also offered to the result request that
    /// names the read, and to no other request; an ended one is offered to neither.
    #[test]
    fn a_reads_one_request_grant_is_offered_to_the_result_request_that_names_it() {
        let grants = vec![
            grant("grant-read", one_request(), "request-read", false),
            grant("grant-ended", one_request(), "request-read", true),
            grant("grant-other", one_request(), "request-2", false),
            grant("grant-kept", until_revoked(), "request-2", false),
        ];
        let read = id("request-read");
        assert_eq!(
            ids(&offered_grants(
                grants.clone(),
                &id("request-result"),
                ToolName::RequestResult,
                Some(&read),
                &[]
            )),
            ["grant-read", "grant-kept"]
        );
        assert_eq!(
            ids(&offered_grants(
                grants.clone(),
                &id("request-result"),
                ToolName::RequestResult,
                None,
                &[]
            )),
            ["grant-kept"]
        );
        assert_eq!(
            ids(&offered_grants(
                grants,
                &read,
                ToolName::CalendarRead,
                None,
                &[]
            )),
            ["grant-read", "grant-kept"]
        );
    }

    #[test]
    fn a_classification_is_offered_no_ended_grant() {
        let grants = vec![
            grant("grant-live", until_revoked(), "request-1", false),
            grant("grant-ended", until_revoked(), "request-1", true),
        ];
        assert_eq!(
            ids(&offered_grants(grants, &id("request-1"), CREATE, None, &[])),
            ["grant-live"]
        );
    }

    #[test]
    fn a_fresh_proof_is_offered_every_relied_grant_even_ended() {
        let grants = vec![
            grant("grant-live", until_revoked(), "request-1", false),
            grant("grant-relied", until_revoked(), "request-1", true),
            grant("grant-other-ended", until_revoked(), "request-1", true),
        ];
        assert_eq!(
            ids(&offered_grants(
                grants,
                &id("request-1"),
                CREATE,
                None,
                &[id("grant-relied")]
            )),
            ["grant-live", "grant-relied"]
        );
    }

    /// A list-only grant (the seed's list permission has this shape) with no recipient rule.
    fn list_only(grant_id: &str, ended: bool) -> Grant {
        grant_of(
            grant_id,
            until_revoked(),
            "request-9",
            ended,
            &json!(["fabric_calendar_list"]),
            &json!(null),
        )
    }

    #[test]
    fn a_list_only_grant_is_offered_only_to_a_list() {
        // Ruling R5-144.
        let grants = vec![
            list_only("grant-list", false),
            grant("grant-create", until_revoked(), "request-1", false),
        ];
        assert_eq!(
            ids(&offered_grants(
                grants.clone(),
                &id("request-1"),
                ToolName::CalendarList,
                None,
                &[]
            )),
            ["grant-list", "grant-create"]
        );
        for tool in [
            ToolName::ProposeCreate,
            ToolName::ProposeUpdate,
            ToolName::CalendarAvailability,
            ToolName::RequestResult,
        ] {
            assert_eq!(
                ids(&offered_grants(
                    grants.clone(),
                    &id("request-1"),
                    tool,
                    None,
                    &[]
                )),
                ["grant-create"],
                "{tool:?}"
            );
        }
    }

    #[test]
    fn a_grant_naming_the_list_and_another_tool_is_offered_to_both() {
        let grants = vec![grant_of(
            "grant-both",
            until_revoked(),
            "request-9",
            false,
            &json!(["fabric_calendar_list", "fabric_calendar_propose_create"]),
            &json!(null),
        )];
        for tool in [ToolName::CalendarList, ToolName::ProposeCreate] {
            assert_eq!(
                ids(&offered_grants(
                    grants.clone(),
                    &id("request-1"),
                    tool,
                    None,
                    &[]
                )),
                ["grant-both"],
                "{tool:?}"
            );
        }
    }

    #[test]
    fn a_list_only_grant_with_a_recipient_rule_is_offered_to_every_tool() {
        let grants = vec![grant_of(
            "grant-list",
            until_revoked(),
            "request-9",
            false,
            &json!(["fabric_calendar_list"]),
            &json!({"kind": "exact", "addresses": ["ann@example.com"]}),
        )];
        for tool in [
            ToolName::CalendarList,
            ToolName::ProposeCreate,
            ToolName::ProposeUpdate,
            ToolName::CalendarAvailability,
            ToolName::RequestResult,
        ] {
            assert_eq!(
                ids(&offered_grants(
                    grants.clone(),
                    &id("request-1"),
                    tool,
                    None,
                    &[]
                )),
                ["grant-list"],
                "{tool:?}"
            );
        }
    }

    #[test]
    fn a_relied_list_only_grant_is_offered_whatever_the_tool() {
        let grants = vec![
            list_only("grant-live", false),
            list_only("grant-ended", true),
        ];
        let relied = [id("grant-live"), id("grant-ended")];
        for tool in [
            ToolName::CalendarList,
            ToolName::ProposeCreate,
            ToolName::ProposeUpdate,
            ToolName::CalendarAvailability,
            ToolName::RequestResult,
        ] {
            assert_eq!(
                ids(&offered_grants(
                    grants.clone(),
                    &id("request-1"),
                    tool,
                    None,
                    &relied
                )),
                ["grant-live", "grant-ended"],
                "{tool:?}"
            );
        }
    }

    fn effect(tool: &str, provider_event_id: Option<&str>) -> EffectRow {
        serde_json::from_value(json!({
            "effect_id": "effect-1",
            "request_id": "request-1",
            "tool": tool,
            "account_id": "acct-1",
            "calendar_id": "cal-1",
            "action_digest": format!("sha256:{}", "d".repeat(64)),
            "provider_event_id": provider_event_id,
            "created_at_ms": 1,
            "attempts_started": 1,
            "first_attempt_at_ms": 1
        }))
        .unwrap()
    }

    #[test]
    fn a_pending_effect_names_its_calendar_and_its_target_event() {
        // A create targets its reserved id; every other tool the action's event or occurrence,
        // which `ReadTx::open_effects` resolves into `event_id`.
        let open = vec![
            OpenEffect {
                effect: effect("fabric_calendar_propose_create", Some("reserved0id")),
                event_id: "reserved0id".to_owned(),
            },
            OpenEffect {
                effect: effect("fabric_calendar_propose_update", None),
                event_id: "event-7".to_owned(),
            },
            OpenEffect {
                effect: effect("fabric_calendar_propose_response", None),
                event_id: "instance-3".to_owned(),
            },
        ];
        let pending = pending_effects(open);
        let events: Vec<&str> = pending
            .iter()
            .map(|p| p.provider_event_id.as_str())
            .collect();
        assert_eq!(events, ["reserved0id", "event-7", "instance-3"]);
        assert!(pending.iter().all(|p| p.calendar
            == CalendarRef {
                account_id: id("acct-1"),
                calendar_id: id("cal-1")
            }));
    }
}
