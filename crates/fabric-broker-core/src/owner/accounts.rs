//! `connect_google` (design D.8.1; rulings R8-9, R8-39, R8-40, R8-50, R8-56): the owner adds
//! a Google account or connects one again. Answered only in a run that attached Google.

use fabric_desktop_contracts::owner::{
    Account, AccountState, Change, ConnectGoogleParams, ConnectGoogleResult,
};
use fabric_desktop_contracts::scalar::{Id, List, PositiveCount};
use fabric_storage::{Counter, Mutation, ProviderAccountRow, TxError, WriteTx};

use super::calendars::NOT_GOOGLE_MESSAGE;
use super::commands::{next_revision, not_found, refused};
use super::frames::invalid_params;
use super::views::{OWNER_STATE_BUDGET_BYTES, owner_state_bytes};
use crate::broker::Job;
use crate::ids::new_id;
use crate::ports::ConnectOrder;
use crate::service::lists::{ACCOUNT_RESERVE_BYTES, put_provider_account};
use crate::service::{Cx, OwnerRefusal, epochs, invariant};

/// The answer to a `connect_google` that would add an account past the owner's budget (R8-83).
pub(crate) const ACCOUNT_BUDGET_MESSAGE: &str = "Fabric Calendar has no room left for another \
     account. Disconnecting an account does not make room; deleting a group or taking back a \
     permission can.";

/// The provider account of a new Google account: revision 1, generation 1, no subject, no
/// scopes, no token, nothing else (R8-39).
fn new_provider_account(account_id: &Id) -> ProviderAccountRow {
    ProviderAccountRow {
        account_id: account_id.clone(),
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
}

/// `connect_google` (D.8.1). With an account id: no such account is `not_found`; an account
/// with no provider account is refused at `/params/account_id`. With none: the one account
/// whose provider account has no subject is connected again (CO2); otherwise, when one more
/// account fits the owner's budget, a new account is added, its record at revision 1 before its
/// provider account at revision 1 and generation 1 (R8-39). A new account past the budget is
/// refused at `/params/account_id` and stores nothing (R8-9).
///
/// An existing account's provider account gets the revision and the generation plus one, and
/// keeps the account's state before this sign-in, except that the stored one is kept when the
/// account is already `awaiting_consent` (R8-40). In every case the account is
/// `awaiting_consent` and the revocation epoch rises once; the provider account's notice, when
/// the owner's entry changed, comes before the account's, which is the last and the answer's
/// `commit_sequence`. After the commit the `Connect` of the account's new generation leaves with
/// its stored subject and the subjects of every other account; a reconnect of a `connected`
/// account also ends its calendar list (R8-50).
pub(crate) fn connect_google(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    p: &ConnectGoogleParams,
) -> Result<ConnectGoogleResult, TxError<OwnerRefusal>> {
    let existing = {
        let r = tx.read();
        match &p.account_id {
            Some(account_id) => {
                let Some(account) = r.account(account_id)? else {
                    return not_found("account");
                };
                let Some(provider) = r.provider_account(account_id)? else {
                    return refused(invalid_params("/params/account_id"), NOT_GOOGLE_MESSAGE);
                };
                Some((account, provider))
            }
            None => match r
                .provider_accounts()?
                .into_iter()
                .find(|row| row.subject.is_none())
            {
                Some(provider) => {
                    let account = r
                        .account(&provider.account_id)?
                        .ok_or(invariant("a provider account has its account"))?;
                    Some((account, provider))
                }
                None => None,
            },
        }
    };
    let (account, provider, was_connected) = match existing {
        Some((account, stored)) => {
            let state_before_connect = if account.state == AccountState::AwaitingConsent {
                stored.state_before_connect
            } else {
                Some(account.state)
            };
            let provider = ProviderAccountRow {
                revision: stored.revision + 1,
                connect_generation: stored.connect_generation + 1,
                state_before_connect,
                ..stored.clone()
            };
            let was_connected = account.state == AccountState::Connected;
            let account = Account {
                revision: next_revision(account.revision.get())?,
                state: AccountState::AwaitingConsent,
                ..account
            };
            epochs::raise(tx, Counter::RevocationEpoch)?;
            put_provider_account(tx, Some(&stored), provider.clone())?;
            tx.apply(Mutation::AccountPut {
                account: account.clone(),
            })?;
            (account, provider, was_connected)
        }
        None => {
            if owner_state_bytes(&tx.read())? + ACCOUNT_RESERVE_BYTES > OWNER_STATE_BUDGET_BYTES {
                return refused(invalid_params("/params/account_id"), ACCOUNT_BUDGET_MESSAGE);
            }
            let account_id = loop {
                let account_id = new_id("account");
                if tx.read().account(&account_id)?.is_none() {
                    break account_id;
                }
            };
            let account = Account {
                account_id: account_id.clone(),
                revision: PositiveCount::new(1).map_err(|_| invariant("1 is a revision"))?,
                state: AccountState::AwaitingConsent,
                email: None,
                calendars: List::new(Vec::new()).map_err(|_| invariant("no calendars"))?,
            };
            let provider = new_provider_account(&account_id);
            epochs::raise(tx, Counter::RevocationEpoch)?;
            // The store needs the account before its provider account.
            tx.apply(Mutation::AccountPut {
                account: account.clone(),
            })?;
            put_provider_account(tx, None, provider.clone())?;
            (account, provider, false)
        }
    };
    let commit_sequence = tx.notify(Change::Account(account.clone()))?;
    let account_id = account.account_id.clone();
    let known_subjects = tx
        .read()
        .provider_accounts()?
        .into_iter()
        .filter(|row| row.account_id != account_id)
        .filter_map(|row| row.subject)
        .collect();
    cx.after.job(Job::Connect(ConnectOrder {
        account_id: account_id.clone(),
        generation: provider.connect_generation,
        subject: provider.subject,
        known_subjects,
    }));
    if was_connected {
        cx.after.drop_list(account_id);
    }
    Ok(ConnectGoogleResult {
        commit_sequence,
        account,
    })
}
