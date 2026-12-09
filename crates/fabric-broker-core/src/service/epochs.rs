//! The pause and revocation epochs (5.6), and the lists of the one rule that raises them
//! (D.9.4).

#[cfg(all(test, debug_assertions))]
use fabric_desktop_contracts::owner::OwnerMethod;
use fabric_desktop_contracts::scalar::Id;
use fabric_storage::{Counter, Counters, Fence, Mutation, ReadTx, StoreFault, WriteTx};

/// Raises the counter by one; returns its new value.
pub(crate) fn raise(tx: &mut WriteTx<'_>, counter: Counter) -> Result<u64, StoreFault> {
    let counters = tx.read().counters()?;
    let to = match counter {
        Counter::PauseEpoch => counters.pause_epoch,
        Counter::RevocationEpoch => counters.revocation_epoch,
    } + 1;
    tx.apply(Mutation::CounterRaised { counter, to })?;
    Ok(to)
}

/// The fence of the store's state now: the two epochs and the request's stored observed
/// revision (`None` for a fence that depends on no observation).
#[must_use]
pub(crate) fn fence_now(counters: Counters, observed_revision: Option<String>) -> Fence {
    Fence {
        pause_epoch: counters.pause_epoch,
        revocation_epoch: counters.revocation_epoch,
        event_revision: observed_revision,
    }
}

/// The revision of the request's latest observation with purpose `observe` and outcome
/// `found`, or `None` when it has none.
pub(crate) fn observed_revision(
    r: &ReadTx<'_>,
    request_id: &Id,
) -> Result<Option<String>, StoreFault> {
    Ok(r.latest_observation(request_id)?.and_then(|o| o.revision))
}

/// True when a proof's fence still holds: every version it depended on is unchanged (5.6).
#[must_use]
pub(crate) fn fence_holds(proved: &Fence, now: &Fence) -> bool {
    proved == now
}

/// The owner commands that narrow authority or change a fact a proof or a card reads, each of
/// which raises an epoch of the fence in its commit (D.9.4, P10).
#[cfg(all(test, debug_assertions))]
pub(crate) const NARROWING_COMMANDS: &[OwnerMethod] = &[
    // When it pauses: the pause epoch. A resume raises nothing.
    OwnerMethod::PauseAgent,
    // The grant's end.
    OwnerMethod::RevokeGrant,
    // An activation, or a new version of the active profile.
    OwnerMethod::SaveProfile,
    // Any change of a recipient set, deletion included.
    OwnerMethod::SaveGroup,
    // When the set of warning calendars changes (DD10).
    OwnerMethod::SavePreferences,
    // The account's grants end and its state changes.
    OwnerMethod::DisconnectGoogle,
    // The account's record changes (DD9).
    OwnerMethod::ConnectGoogle,
    // The selection or Agent Drafts changes (D.9.3).
    OwnerMethod::SelectCalendars,
    // The agent's grants end.
    OwnerMethod::RemoveAgent,
];

/// Every other owner method, which raises no epoch (D.9.4).
#[cfg(all(test, debug_assertions))]
pub(crate) const NOT_NARROWING: &[OwnerMethod] = &[
    // Writes nothing.
    OwnerMethod::Hello,
    // Writes nothing.
    OwnerMethod::GetSnapshot,
    // Writes nothing.
    OwnerMethod::Subscribe,
    // Writes nothing.
    OwnerMethod::GetRequestDetails,
    // Writes nothing.
    OwnerMethod::GetProof,
    // Writes nothing.
    OwnerMethod::ListEndedRequests,
    // Writes nothing.
    OwnerMethod::GetAgentConfiguration,
    // Adds a pending agent that holds nothing.
    OwnerMethod::AddAgent,
    // Only widens.
    OwnerMethod::ApproveAgent,
    // Only widens.
    OwnerMethod::DecideRequest,
    // Changes no fact a proof reads; its grant ends raise the epoch anyway (D.7.5).
    OwnerMethod::ResolveOutcome,
    // Changes no fact; the list it causes is the narrowing commit `provider.calendars`.
    OwnerMethod::RefreshCalendars,
];

/// The commits of the broker on a Google account, by operation type, that narrow authority or
/// change a fact a proof or a card reads, each of which raises an epoch of the fence; the test of
/// D.9.4 drives each of them (R8-35).
#[cfg(all(test, debug_assertions))]
pub(crate) const NARROWING_COMMITS: &[&str] = &[
    // An applied outcome of a sign-in or a sign-in's watchdog: the account's state changes.
    "provider.connect",
    // When the list changes the account's record: its calendars or their access.
    "provider.calendars",
    // A connected account loses its authorization: its state changes.
    "provider.auth_lost",
    // When recovery settles an account `awaiting_consent` (D.8.4, R8-58).
    "broker.started",
];

#[cfg(test)]
mod tests {
    use super::*;

    fn counters(pause_epoch: u64, revocation_epoch: u64) -> Counters {
        Counters {
            pause_epoch,
            revocation_epoch,
        }
    }

    #[test]
    fn a_fence_holds_only_while_every_version_is_unchanged() {
        let proved = fence_now(counters(2, 7), None);
        assert!(fence_holds(&proved, &fence_now(counters(2, 7), None)));
        assert!(!fence_holds(&proved, &fence_now(counters(3, 7), None)));
        assert!(!fence_holds(&proved, &fence_now(counters(2, 8), None)));
        let observed = Fence {
            event_revision: Some("rev-2".to_owned()),
            ..fence_now(counters(2, 7), None)
        };
        assert!(!fence_holds(&proved, &observed));
        assert!(!fence_holds(&observed, &proved));
    }

    #[test]
    fn a_fence_with_an_observed_revision_holds_only_while_that_revision_is_stored() {
        let proved = fence_now(counters(2, 7), Some("rev-1".to_owned()));
        assert_eq!(proved.event_revision.as_deref(), Some("rev-1"));
        assert!(fence_holds(
            &proved,
            &fence_now(counters(2, 7), Some("rev-1".to_owned()))
        ));
        assert!(!fence_holds(
            &proved,
            &fence_now(counters(2, 7), Some("rev-2".to_owned()))
        ));
        assert!(!fence_holds(&proved, &fence_now(counters(2, 7), None)));
        assert!(!fence_holds(
            &proved,
            &fence_now(counters(3, 7), Some("rev-1".to_owned()))
        ));
    }
}
