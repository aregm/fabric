//! What this run's provider can carry out (0.5.3, V17, D.12, ED7).

use fabric_desktop_contracts::owner::Account;
use fabric_desktop_contracts::scalar::Id;
use fabric_storage::{ReadTx, StoreFault};

use crate::broker::{Attachments, ProviderKind};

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

#[cfg(test)]
mod tests {
    use fabric_desktop_contracts::decode_record;
    use serde_json::json;

    use super::*;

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
}
