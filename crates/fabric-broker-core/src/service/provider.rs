//! What this run's provider can carry out, and the calendar target of an order (0.5.3, D.3,
//! V17, D.12, ED7).

use fabric_desktop_contracts::common::CalendarRef;
use fabric_desktop_contracts::owner::Account;
#[cfg(debug_assertions)]
use fabric_desktop_contracts::scalar::IanaZone;
use fabric_desktop_contracts::scalar::Id;
use fabric_storage::{ReadTx, StoreFault};

use crate::broker::{Attachments, ProviderKind};
use crate::ports::CalendarTarget;
use crate::service::invariant;

/// The fault of a calendar for which this run has no target.
const NO_TARGET: &str = "a calendar an order names has a target";

/// True when this run can carry out an order on `account` (V17; D.12, ED7). `provider_account`
/// says whether the account has a provider account. The practice provider serves an account
/// without one, Google an account with one; no provider serves none.
#[must_use]
pub(crate) fn can_carry_out(
    attachments: &Attachments,
    _account: &Account,
    provider_account: bool,
) -> bool {
    match attachments.provider {
        #[cfg(debug_assertions)]
        Some(ProviderKind::Practice) => !provider_account,
        Some(ProviderKind::Google) => provider_account,
        None => false,
    }
}

/// True when the account has a provider account. The store holds none yet, so it is false for
/// every account; step P7a gives it the store's reader.
pub(crate) fn has_provider_account(_r: &ReadTx<'_>, _account_id: &Id) -> Result<bool, StoreFault> {
    Ok(false)
}

/// The target of `calendar` for an order of this run (D.3), read in the commit that sends the
/// order. With the practice provider attached, an account with no provider account has the
/// practice calendar's fixed target: Google's id is the broker's calendar id, the zone
/// `Etc/UTC`, and the calendar is primary. Every other case is an invariant fault. No account
/// id is checked here (ED7): the practice provider refuses every calendar but its own.
pub(crate) fn resolve_target(
    r: &ReadTx<'_>,
    calendar: &CalendarRef,
    attachments: &Attachments,
) -> Result<CalendarTarget, StoreFault> {
    if has_provider_account(r, &calendar.account_id)? {
        return Err(invariant(NO_TARGET));
    }
    match attachments.provider {
        #[cfg(debug_assertions)]
        Some(ProviderKind::Practice) => Ok(CalendarTarget {
            calendar: calendar.clone(),
            provider_calendar_id: calendar.calendar_id.as_str().to_owned(),
            time_zone: IanaZone::new("Etc/UTC").map_err(|_| invariant(NO_TARGET))?,
            is_primary: true,
        }),
        Some(ProviderKind::Google) | None => Err(invariant(NO_TARGET)),
    }
}

#[cfg(test)]
mod tests {
    use fabric_desktop_contracts::decode_record;
    use serde_json::json;

    use super::*;
    use crate::service::core::testing::{self, T0, TempDir};

    fn account() -> Account {
        let value = json!({"account_id": "acct-1", "revision": 1, "state": "connected",
                           "email": "owner@example.com", "calendars": []});
        decode_record(&serde_json::to_vec(&value).unwrap()).unwrap()
    }

    fn attached(provider: Option<ProviderKind>) -> Attachments {
        Attachments {
            prover: None,
            provider,
        }
    }

    /// 0.5.3: the six rows of the table. DD13 holds by what is attached: no code outside tests
    /// attaches Google before step P7b, so no run reaches the Google rows yet. A release build has
    /// no practice provider (ED8), so it checks the four other rows.
    #[test]
    fn can_carry_out_is_the_table_of_0_5_3() {
        let rows = [
            (None, false, false),
            (None, true, false),
            #[cfg(debug_assertions)]
            (Some(ProviderKind::Practice), false, true),
            #[cfg(debug_assertions)]
            (Some(ProviderKind::Practice), true, false),
            (Some(ProviderKind::Google), false, false),
            (Some(ProviderKind::Google), true, true),
        ];
        let account = account();
        for (provider, provider_account, expected) in rows {
            assert_eq!(
                can_carry_out(&attached(provider), &account, provider_account),
                expected,
                "{provider:?} {provider_account}"
            );
        }
    }

    fn calendar_ref() -> CalendarRef {
        CalendarRef {
            account_id: Id::new("acct-1").unwrap(),
            calendar_id: Id::new("cal-1").unwrap(),
        }
    }

    /// The target `attachments` resolve for `calendar_ref()` on a fresh store.
    fn target(attachments: Attachments) -> Result<CalendarTarget, StoreFault> {
        let dir = TempDir::new();
        let core = testing::open(&dir, attachments.clone(), T0);
        core.store
            .read(|r| Ok(resolve_target(r, &calendar_ref(), &attachments)))
            .unwrap()
    }

    /// D.3: with no provider attached, or with Google and an account that has no provider
    /// account, a calendar has no target, which is an invariant fault.
    #[test]
    fn resolve_target_is_a_fault_without_a_provider_that_serves_the_account() {
        for provider in [None, Some(ProviderKind::Google)] {
            assert_eq!(
                target(attached(provider)),
                Err(invariant(NO_TARGET)),
                "{provider:?}"
            );
        }
    }

    /// D.3: the practice provider's fixed target, for any calendar (ED7: no account id check).
    #[cfg(debug_assertions)]
    #[test]
    fn resolve_target_gives_the_practice_target_under_the_practice_provider() {
        let resolved = target(attached(Some(ProviderKind::Practice))).unwrap();
        assert_eq!(
            resolved,
            CalendarTarget {
                calendar: calendar_ref(),
                provider_calendar_id: "cal-1".to_owned(),
                time_zone: IanaZone::new("Etc/UTC").unwrap(),
                is_primary: true,
            }
        );
    }
}
