//! What this run's provider can carry out, and the calendar target of an order (0.5.3, D.3,
//! V17, D.12, ED7). An account is a Google account when the store has its provider account; the
//! target of a Google account's calendar is read from the calendar's `provider_calendars` row.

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

/// True when the account has a provider account: the store has its `provider_accounts` row
/// (R8-8). An account with no such row is not a Google account.
pub(crate) fn has_provider_account(r: &ReadTx<'_>, account_id: &Id) -> Result<bool, StoreFault> {
    Ok(r.provider_account(account_id)?.is_some())
}

/// The target of `calendar` for an order of this run (D.3, R8-11), read in the commit that sends
/// the order. With Google attached, an account with a provider account has the target of the
/// calendar's `provider_calendars` row: its Google id, its zone and its primary flag, whatever
/// `listed` says. With the practice provider attached, an account with no provider account has
/// the practice calendar's fixed target: Google's id is the broker's calendar id, the zone
/// `Etc/UTC`, and the calendar is primary. Every other case, and a Google account's calendar
/// with no row, is an invariant fault. No account id is checked for the practice target (ED7):
/// the practice provider refuses every calendar but its own.
pub(crate) fn resolve_target(
    r: &ReadTx<'_>,
    calendar: &CalendarRef,
    attachments: &Attachments,
) -> Result<CalendarTarget, StoreFault> {
    if has_provider_account(r, &calendar.account_id)? {
        if attachments.provider != Some(ProviderKind::Google) {
            return Err(invariant(NO_TARGET));
        }
        let row = r
            .provider_calendar(calendar)?
            .ok_or_else(|| invariant(NO_TARGET))?;
        return Ok(CalendarTarget {
            calendar: calendar.clone(),
            provider_calendar_id: row.provider_calendar_id,
            time_zone: row.time_zone,
            is_primary: row.is_primary,
        });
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
    use fabric_desktop_contracts::scalar::IanaZone;
    use fabric_storage::{Actor, Mutation, ProviderAccountRow, ProviderCalendarRow};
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
    /// attaches Google, so no run reaches the Google rows. A release build has no practice
    /// provider (ED8), so it checks the four other rows.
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

    /// The Google account of the tests below and its one calendar that has a provider row.
    const GOOGLE: &str = "acct-g";
    const WITH_ROW: &str = "cal-row";
    const WITHOUT_ROW: &str = "cal-no-row";

    /// The target `attachments` resolve for `calendar_id` of `GOOGLE`, on a store where
    /// `GOOGLE` is a connected Google account whose record names `WITH_ROW` only, with its
    /// `provider_calendars` row (Google id `primary-owner@example.com`, zone `Europe/Berlin`,
    /// primary). `WITHOUT_ROW` has no row; the record cannot name it, since the store checks
    /// I22 at the end of a write. The rows are written by hand in one write; the broker never
    /// makes that write.
    fn google_target(
        attachments: Attachments,
        calendar_id: &str,
    ) -> Result<CalendarTarget, StoreFault> {
        let dir = TempDir::new();
        let mut core = testing::open(&dir, attachments.clone(), T0);
        let value = json!({"account_id": GOOGLE, "revision": 1, "state": "connected",
                           "email": "owner@example.com",
                           "calendars": [{"calendar_id": WITH_ROW, "name": "Calendar",
                                          "access": "owner", "selected": true,
                                          "agent_drafts": false}]});
        let account: Account = decode_record(&serde_json::to_vec(&value).unwrap()).unwrap();
        let provider_account = ProviderAccountRow {
            account_id: Id::new(GOOGLE).unwrap(),
            revision: 1,
            provider: "google".to_owned(),
            subject: Some("subject-g".to_owned()),
            granted_scopes: Vec::new(),
            token_ref: Some(format!("refresh-token-v1.{GOOGLE}")),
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
        };
        let at = i64::try_from(T0).unwrap();
        let calendar = ProviderCalendarRow {
            account_id: Id::new(GOOGLE).unwrap(),
            calendar_id: Id::new(WITH_ROW).unwrap(),
            provider_calendar_id: "primary-owner@example.com".to_owned(),
            revision: 1,
            access_role: "owner".to_owned(),
            is_primary: true,
            time_zone: IanaZone::new("Europe/Berlin").unwrap(),
            listed: true,
            first_seen_ms: at,
            last_seen_ms: at,
        };
        let meta = core.meta("broker.seed", Actor::broker(), None, None);
        core.commit(meta, |tx, _| {
            tx.apply(Mutation::AccountPut { account })?;
            tx.apply(Mutation::ProviderAccountPut {
                row: provider_account,
            })?;
            tx.apply(Mutation::ProviderCalendarPut { row: calendar })
        })
        .unwrap();
        let calendar = CalendarRef {
            account_id: Id::new(GOOGLE).unwrap(),
            calendar_id: Id::new(calendar_id).unwrap(),
        };
        core.store
            .read(|r| Ok(resolve_target(r, &calendar, &attachments)))
            .unwrap()
    }

    /// D.3, R8-11: under Google, a Google account's calendar resolves to its provider row's
    /// Google id, zone and primary flag. The rows are written by hand; the broker never makes
    /// that write.
    #[test]
    fn resolve_target_gives_the_stored_row_under_google() {
        let resolved = google_target(attached(Some(ProviderKind::Google)), WITH_ROW).unwrap();
        assert_eq!(
            resolved,
            CalendarTarget {
                calendar: CalendarRef {
                    account_id: Id::new(GOOGLE).unwrap(),
                    calendar_id: Id::new(WITH_ROW).unwrap(),
                },
                provider_calendar_id: "primary-owner@example.com".to_owned(),
                time_zone: IanaZone::new("Europe/Berlin").unwrap(),
                is_primary: true,
            }
        );
    }

    /// D.3, R8-11: under Google, a calendar of a Google account with no provider row has no
    /// target, which is an invariant fault. The rows are written by hand; the broker never
    /// makes that write.
    #[test]
    fn resolve_target_is_a_fault_under_google_for_a_calendar_without_a_row() {
        assert_eq!(
            google_target(attached(Some(ProviderKind::Google)), WITHOUT_ROW),
            Err(invariant(NO_TARGET))
        );
    }

    /// R8-11: with no provider attached, a Google account's calendar that has a provider row
    /// has no target, which is an invariant fault. The rows are written by hand; the broker
    /// never makes that write.
    #[test]
    fn resolve_target_is_a_fault_without_a_provider_for_a_google_calendar() {
        assert_eq!(
            google_target(attached(None), WITH_ROW),
            Err(invariant(NO_TARGET))
        );
    }

    /// R8-11: under the practice provider, a Google account's calendar that has a provider row
    /// has no target, which is an invariant fault. The rows are written by hand; the broker
    /// never makes that write.
    #[cfg(debug_assertions)]
    #[test]
    fn resolve_target_is_a_fault_under_the_practice_provider_for_a_google_calendar() {
        assert_eq!(
            google_target(attached(Some(ProviderKind::Practice)), WITH_ROW),
            Err(invariant(NO_TARGET))
        );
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
