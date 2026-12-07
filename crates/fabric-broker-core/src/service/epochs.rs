//! The pause and revocation epochs (5.6).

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
