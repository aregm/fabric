//! `select_calendars` (design D.9.3): which calendars of an account agents may use, and its
//! Agent Drafts calendar. `refresh_calendars` (D.9.5): the owner asks for a Google account's
//! calendar list.

use fabric_desktop_contracts::common::{CalendarAccess, CalendarRef};
use fabric_desktop_contracts::owner::{
    AccountState, Calendar, Change, RefreshCalendarsParams, RefreshCalendarsResult,
    SelectCalendarsParams, SelectCalendarsResult,
};
use fabric_desktop_contracts::scalar::{Id, List, PositiveCount};
use fabric_storage::{Counter, Mutation, TxError, WriteTx};

use super::commands::{conflict, next_revision, not_found, refused};
use super::frames::invalid_params;
use crate::service::grants::end_grants_naming_calendar;
use crate::service::sessions::stale_pending_of_calendars;
use crate::service::{Cx, OwnerRefusal, epochs, invariant};

/// The answer to an Agent Drafts calendar that is not selected or not writable.
pub(crate) const AGENT_DRAFTS_MESSAGE: &str =
    "The Agent Drafts calendar must be selected, and the account must own it or write to it.";

/// The answer to `refresh_calendars` on an account that has no provider account.
pub(crate) const NOT_GOOGLE_MESSAGE: &str = "This account is not a Google account.";

/// The answer to `refresh_calendars` on an account that is not `connected`.
pub(crate) const NOT_CONNECTED_MESSAGE: &str = "This account is not connected.";

/// `select_calendars` (D.9.3). Checks in this order: the account, its revision, every named
/// calendar, then the Agent Drafts calendar. Allowed in any account state. A calendar no longer
/// selected ends the live grants that name it `authority_reduced`. Every pending approval that
/// names a calendar no longer selected, or one whose Agent Drafts flag changed, goes stale once.
/// The revocation epoch rises once when something changed and no grant ended; a grant's end
/// raises it itself. The account's revision rises by one, and its notice is the last.
pub(crate) fn select_calendars(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    p: &SelectCalendarsParams,
) -> Result<SelectCalendarsResult, TxError<OwnerRefusal>> {
    let Some(mut account) = tx.read().account(&p.account_id)? else {
        return not_found("account");
    };
    if account.revision.get() != p.expected_revision.get() {
        return conflict(account.revision.get(), "account");
    }
    let calendar_of = |calendar_id: &Id| {
        account
            .calendars
            .iter()
            .find(|c| &c.calendar_id == calendar_id)
    };
    if p.selected.iter().any(|c| calendar_of(c).is_none()) {
        return not_found("calendar");
    }
    let drafts = match &p.agent_drafts {
        Some(calendar_id) => match calendar_of(calendar_id) {
            Some(calendar) => Some(calendar),
            None => return not_found("calendar"),
        },
        None => None,
    };
    if let Some(calendar) = drafts {
        let writable = matches!(
            calendar.access,
            CalendarAccess::Owner | CalendarAccess::Writer
        );
        if !writable || !p.selected.contains(&calendar.calendar_id) {
            return refused(invalid_params("/params/agent_drafts"), AGENT_DRAFTS_MESSAGE);
        }
    }

    let mut calendars = Vec::with_capacity(account.calendars.len());
    let mut unselected = Vec::new();
    let mut staled = Vec::new();
    let mut changed = false;
    for calendar in account.calendars.iter() {
        let selected = p.selected.contains(&calendar.calendar_id);
        let agent_drafts = p.agent_drafts.as_ref() == Some(&calendar.calendar_id);
        let taken_out = calendar.selected && !selected;
        let drafts_changed = calendar.agent_drafts != agent_drafts;
        changed |= calendar.selected != selected || drafts_changed;
        if taken_out {
            unselected.push(calendar.calendar_id.clone());
        }
        if taken_out || drafts_changed {
            staled.push(calendar.calendar_id.clone());
        }
        calendars.push(Calendar {
            selected,
            agent_drafts,
            ..calendar.clone()
        });
    }
    let mut ended = 0;
    for calendar_id in &unselected {
        let calendar = CalendarRef {
            account_id: p.account_id.clone(),
            calendar_id: calendar_id.clone(),
        };
        ended += end_grants_naming_calendar(tx, cx, &calendar)?.len();
    }
    let _ = stale_pending_of_calendars(tx, cx, &p.account_id, &staled)?;
    if changed && ended == 0 {
        // A fact a proof reads changed, so the revocation epoch rises once.
        epochs::raise(tx, Counter::RevocationEpoch)?;
    }
    account.calendars =
        List::new(calendars).map_err(|_| invariant("the account's calendars, changed"))?;
    account.revision = next_revision(account.revision.get())?;
    tx.apply(Mutation::AccountPut {
        account: account.clone(),
    })?;
    let sequence = tx.notify(Change::Account(account.clone()))?;
    Ok(SelectCalendarsResult {
        commit_sequence: sequence,
        account,
    })
}

/// `refresh_calendars` (D.9.5, R8-24, R8-25), answered only in a run that attached Google.
/// Checks in this order: the account, its provider account, its state `connected`. The commit
/// stores the answer and changes nothing else: no row, no revision, no epoch, no notice. Its
/// `commit_sequence` is the store's notice sequence in this transaction, the last notice the
/// commit follows. After the commit the account's list is wanted; a list of the account in
/// flight serves it, and while the prover is not ready it waits. In a run whose prover is not
/// Isabelle the command is still answered and stored, and the list is dropped (R8-16).
pub(crate) fn refresh_calendars(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    p: &RefreshCalendarsParams,
) -> Result<RefreshCalendarsResult, TxError<OwnerRefusal>> {
    let r = tx.read();
    let Some(account) = r.account(&p.account_id)? else {
        return not_found("account");
    };
    if r.provider_account(&p.account_id)?.is_none() {
        return refused(invalid_params("/params/account_id"), NOT_GOOGLE_MESSAGE);
    }
    if account.state != AccountState::Connected {
        return refused(invalid_params("/params/account_id"), NOT_CONNECTED_MESSAGE);
    }
    let commit_sequence = PositiveCount::new(r.meta()?.notice_sequence)
        .map_err(|_| invariant("a command's commit follows a notice"))?;
    cx.after.list(p.account_id.clone());
    Ok(RefreshCalendarsResult { commit_sequence })
}
