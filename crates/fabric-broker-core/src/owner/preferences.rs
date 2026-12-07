//! `save_preferences` (design 6.1, DD10): the owner's settings, stored now and used by CD-W09.
//! Warning calendars are facts a proof reads, so a changed set raises the revocation epoch.

use fabric_desktop_contracts::common::CalendarRef;
use fabric_desktop_contracts::owner::{
    Change, Preferences, SavePreferencesParams, SavePreferencesResult,
};
use fabric_desktop_contracts::scalar::Count;
use fabric_storage::{Counter, Mutation, TxError, WriteTx};

use super::commands::{conflict, refused};
use super::frames::invalid_params;
use crate::service::{Cx, OwnerRefusal, epochs, invariant};

/// True when the two lists hold the same calendars, in any order. Each list holds distinct
/// calendars.
fn same_calendars(a: &[CalendarRef], b: &[CalendarRef]) -> bool {
    a.len() == b.len() && a.iter().all(|c| b.contains(c))
}

/// `save_preferences`: a revision check, then the whole settings replaced. A warning calendar
/// must name a calendar the store holds. Zones are checked by their pattern only (CD-W09). A
/// changed set of warning calendars raises the revocation epoch once; a reordered list is no
/// change (DD10).
pub(crate) fn save_preferences(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    p: &SavePreferencesParams,
) -> Result<SavePreferencesResult, TxError<OwnerRefusal>> {
    // Preferences end no grant and move no request, so the step's context is not needed.
    let _ = cx;
    let stored = tx.read().preferences()?;
    let revision = stored.revision.get();
    if revision != p.expected_revision.get() {
        return conflict(revision, "preferences");
    }
    let accounts = tx.read().accounts()?;
    for (index, calendar) in p.settings.warning_calendars.iter().enumerate() {
        let stored = accounts.iter().any(|a| {
            a.account_id == calendar.account_id
                && a.calendars
                    .iter()
                    .any(|c| c.calendar_id == calendar.calendar_id)
        });
        if !stored {
            return refused(
                invalid_params(&format!("/params/settings/warning_calendars/{index}")),
                "A warning calendar names no calendar the broker knows.",
            );
        }
    }
    if !same_calendars(
        &stored.settings.warning_calendars,
        &p.settings.warning_calendars,
    ) {
        epochs::raise(tx, Counter::RevocationEpoch)?;
    }
    let preferences = Preferences {
        revision: Count::new(revision + 1)
            .map_err(|_| invariant("a revision is a safe integer"))?,
        settings: p.settings.clone(),
    };
    tx.apply(Mutation::PreferencesPut {
        preferences: preferences.clone(),
    })?;
    let sequence = tx.notify(Change::Preferences(preferences.clone()))?;
    Ok(SavePreferencesResult {
        commit_sequence: sequence,
        preferences,
    })
}

#[cfg(test)]
mod tests {
    use fabric_desktop_contracts::scalar::Id;

    use super::*;

    fn calendar(calendar_id: &str) -> CalendarRef {
        CalendarRef {
            account_id: Id::new("acct-1").unwrap(),
            calendar_id: Id::new(calendar_id).unwrap(),
        }
    }

    #[test]
    fn warning_calendars_compare_as_sets() {
        let (a, b, c) = (calendar("cal-a"), calendar("cal-b"), calendar("cal-c"));
        let ab = [a.clone(), b.clone()];
        assert!(same_calendars(&[], &[]));
        assert!(same_calendars(&ab, &[b.clone(), a.clone()]));
        assert!(!same_calendars(std::slice::from_ref(&a), &ab));
        assert!(!same_calendars(&ab, std::slice::from_ref(&a)));
        assert!(!same_calendars(&ab, &[a, c]));
        assert!(!same_calendars(&[b], &[]));
    }
}
