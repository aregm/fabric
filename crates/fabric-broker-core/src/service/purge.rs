//! The purge of a held result (B.9, V15): its row is marked purged with its cause, its payload is
//! deleted in the same apply (AD5), and the read's own live one-request grant ends with the
//! reason the cause gives. A lasting grant of the read is never ended by a purge. The commit
//! that purges asks `Core::write` for a WAL checkpoint once it returned (AD13).
//!
//! Every purge path calls [`purge_held`]: the 24 hour timer and the start (`expired`), the
//! release of the result (`released`), the disconnect of the result's account
//! (`account_disconnected`), and the removal of the result's agent (`agent_removed`). The purge
//! at a removal ends no grant itself: the removal ended every live grant of the agent in an
//! earlier step of the same commit.

use fabric_desktop_contracts::owner::{GrantEndReason, GrantTerm};
use fabric_desktop_contracts::scalar::{Id, PositiveCount};
use fabric_storage::{HeldResultRow, Mutation, PurgeCause, StoreFault, WriteTx};

use crate::service::{Cx, grants, invariant};

/// The reason the read's one-request grant ends with at a purge of `cause` (V15, R5-159).
#[must_use]
pub(crate) const fn grant_end_reason(cause: PurgeCause) -> GrantEndReason {
    match cause {
        PurgeCause::Released => GrantEndReason::Consumed,
        PurgeCause::Expired => GrantEndReason::ResultExpired,
        PurgeCause::AccountDisconnected => GrantEndReason::AccountDisconnected,
        PurgeCause::AgentRemoved => GrantEndReason::AgentRemoved,
    }
}

/// Purges the held result `row` with `cause`: `HeldResultPurged` at the step's `now`, then the
/// end of every live one-request grant whose origin is the row's read, each with its raise of
/// `revocation_epoch` and its notice. Marks the commit as one that purged. Returns the grants
/// it ended with their notices' sequences; a grant already ended is not ended again.
///
/// # Errors
///
/// [`StoreFault::Invariant`] when the store holds no such result or holds it purged: every
/// caller reads its rows unpurged in the same transaction.
pub(crate) fn purge_held(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    row: &HeldResultRow,
    cause: PurgeCause,
) -> Result<Vec<(Id, PositiveCount)>, StoreFault> {
    let held = tx
        .read()
        .held_result_of(&row.request_id)?
        .ok_or(invariant("only a held result is purged"))?;
    if held.row.held_result_id != row.held_result_id || held.purged.is_some() {
        return Err(invariant("a held result is purged once"));
    }
    tx.apply(Mutation::HeldResultPurged {
        held_result_id: row.held_result_id.clone(),
        at_ms: cx.now_ms,
        cause,
    })?;
    cx.after.purged = true;
    let own: Vec<Id> = tx
        .read()
        .grants_of_agent(&row.agent_id)?
        .into_iter()
        .filter(|g| {
            g.ended.is_none()
                && matches!(g.term, GrantTerm::OneRequest { .. })
                && g.origin.request_id() == Some(&row.request_id)
        })
        .map(|g| g.grant_id)
        .collect();
    let mut ended = Vec::with_capacity(own.len());
    for grant_id in own {
        if let Some((_, sequence)) = grants::end_grant(tx, cx, &grant_id, grant_end_reason(cause))?
        {
            ended.push((grant_id, sequence));
        }
    }
    Ok(ended)
}

#[cfg(test)]
mod tests {
    use fabric_desktop_contracts::owner::GrantEndReason;
    use fabric_storage::PurgeCause;

    use super::grant_end_reason;

    /// V15 and R5-159: each purge cause ends the read's grant with its own reason.
    #[test]
    fn each_purge_cause_ends_the_reads_grant_with_its_reason() {
        let reasons: Vec<GrantEndReason> = PurgeCause::ALL
            .iter()
            .map(|&c| grant_end_reason(c))
            .collect();
        assert_eq!(
            reasons,
            vec![
                GrantEndReason::Consumed,
                GrantEndReason::ResultExpired,
                GrantEndReason::AccountDisconnected,
                GrantEndReason::AgentRemoved,
            ]
        );
    }
}
