//! The reducer (5.7): the next lifecycle move of a request from its record and an event.
//!
//! [`next`] names the state an event moves a request to, or `None` when the event does not
//! apply in that state. The pipeline asks it before every move, so no driver of W04 can produce
//! a move the lifecycle refuses; `move_request` and the store's guard check the same rule again.

use fabric_desktop_contracts::RequestState;
use fabric_desktop_contracts::owner::Resolution;

/// What happened to a request, as the W04 table of 5.7 drives it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Event {
    /// The pump takes a received request.
    Advance,
    /// The world checks of `validating` ran.
    Checked {
        /// True when the arguments name what exists.
        valid: bool,
    },
    /// A proof starts (classification after validating; a fresh permit after an approval, an
    /// allowed classification, a voided dispatch or the end of a retry wait).
    Prove,
    /// An accepted classification Permit from Isabelle.
    Allow,
    /// An accepted fresh Permit that issued an authorization.
    Authorize,
    /// An accepted NeedApproval with a ruling: a card opens.
    Ask,
    /// An accepted Block with a ruling.
    Block,
    /// No decision: no prover, the watchdog, a refused or incomplete result, a permit that
    /// cannot authorize, or the classification counter exhausted.
    Undecide,
    /// The fresh-permit counter is exhausted.
    Exhausted,
    /// The owner decided.
    Decide {
        /// True for an approval.
        approve: bool,
    },
    /// The card's 24 hours passed.
    CardExpired,
    /// The account or the calendar of a pending request no longer serves it.
    AccountGone,
    /// The handoff committed.
    Dispatch,
    /// The provider applied the change.
    Applied,
    /// An applied change is settled: the provider confirmed it as approved (V7).
    Settle,
    /// The provider applied the change and its answer differs from the approval (V23).
    AppliedDiffers,
    /// A transient failure within the retry budget.
    Retry,
    /// A refusal, or a transient failure past the budget.
    Fail,
    /// No answer, or a dispatch left open by a dead run.
    Unknown,
    /// The observation before the classification shows the request cannot be carried out: the
    /// event changed or is gone, or the calendar refused or failed to show it (D.6.3).
    ObservedInvalid,
    /// The observation before a fresh permit shows the event changed or is gone (D.6.3).
    ObservedStale,
    /// A change whose outcome is unknown is read back (D.7.2).
    ReconcileDue,
    /// What the reconcile reads of a change concluded (D.7.3, D.7.4, D.8.3).
    ReconcileVerdict(ReadVerdict),
    /// The owner stated the outcome of a change that waited for the owner (D.7.5).
    Resolved(Resolution),
    /// No call waits any more for a list or a release: its held answer left before the request
    /// settled, or was dropped (BD4).
    CallGone,
    /// A list's fresh Permit released its result to the call that waits for it (B.4.1).
    Release,
    /// A read's answer passed the storing check and is held (B.3.4): one event for each of the
    /// two moves of the storing commit.
    ReadStored,
    /// A read attempt finished without a held result and the retry budget allows another
    /// (BD8).
    ReadRetry,
    /// The request's agent is not approved: it was removed, so its request is not carried on
    /// (C.3.3, X22, R5-184).
    AgentRemoved,
}

/// What the reconcile reads of a change concluded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadVerdict {
    /// The change was read back as approved.
    Applied,
    /// The change was read back as not made.
    Absent,
    /// The owner must say what happened: a read-back that differs from the approval, the reads
    /// failed, or the account was disconnected.
    NeedsOwner,
}

impl Event {
    /// Every event, for the exhaustive checks.
    #[cfg(test)]
    pub(crate) const ALL: [Event; 34] = [
        Event::Advance,
        Event::Checked { valid: true },
        Event::Checked { valid: false },
        Event::Prove,
        Event::Allow,
        Event::Authorize,
        Event::Ask,
        Event::Block,
        Event::Undecide,
        Event::Exhausted,
        Event::Decide { approve: true },
        Event::Decide { approve: false },
        Event::CardExpired,
        Event::AccountGone,
        Event::Dispatch,
        Event::Applied,
        Event::Settle,
        Event::AppliedDiffers,
        Event::Retry,
        Event::Fail,
        Event::Unknown,
        Event::ObservedInvalid,
        Event::ObservedStale,
        Event::ReconcileDue,
        Event::ReconcileVerdict(ReadVerdict::Applied),
        Event::ReconcileVerdict(ReadVerdict::Absent),
        Event::ReconcileVerdict(ReadVerdict::NeedsOwner),
        Event::Resolved(Resolution::Applied),
        Event::Resolved(Resolution::Absent),
        Event::CallGone,
        Event::Release,
        Event::ReadStored,
        Event::ReadRetry,
        Event::AgentRemoved,
    ];
}

/// True for the event whose move states its cause (`undecided`): only `pipeline::undecide`
/// makes that move, and `pipeline::advance` refuses it.
#[must_use]
pub(crate) const fn states_a_cause(event: Event) -> bool {
    matches!(event, Event::Undecide)
}

/// The state `event` moves a request in `from` to, or `None` when it does not apply.
#[must_use]
pub(crate) fn next(from: RequestState, event: Event) -> Option<RequestState> {
    use RequestState as S;
    let to = match (from, event) {
        (S::Received, Event::Advance) => S::Validating,
        (S::Validating, Event::Checked { valid: true }) => S::ProvingClassification,
        (S::Validating, Event::Checked { valid: false } | Event::ObservedInvalid) => {
            S::TerminalFailure
        }
        (S::ProvingClassification, Event::Allow) => S::Allowed,
        (S::ProvingClassification | S::ProvingFreshPermit, Event::Ask) => S::PendingApproval,
        (S::ProvingClassification | S::ProvingFreshPermit, Event::Block) => S::Blocked,
        (S::ProvingClassification | S::ProvingFreshPermit, Event::Undecide) => S::Undecided,
        (S::PendingApproval, Event::Decide { approve: true }) => S::Approved,
        (S::PendingApproval, Event::Decide { approve: false }) => S::Denied,
        (S::PendingApproval, Event::CardExpired) => S::Expired,
        (S::PendingApproval, Event::AccountGone) => S::Stale,
        (S::Approved | S::Allowed | S::Queued | S::RetryWait, Event::Prove) => {
            S::ProvingFreshPermit
        }
        (S::ProvingFreshPermit, Event::Authorize) => S::Queued,
        (S::ProvingFreshPermit, Event::Exhausted | Event::ObservedStale) => S::Stale,
        (S::Queued, Event::Dispatch) => S::Dispatching,
        (S::Dispatching, Event::Applied | Event::ReadStored) => S::Applied,
        (S::Applied, Event::Settle | Event::ReadStored) => S::Reconciled,
        (S::Dispatching, Event::AppliedDiffers) => S::NeedsOwnerResolution,
        (S::Dispatching, Event::Retry | Event::ReadRetry) => S::RetryWait,
        (S::Dispatching, Event::Fail) => S::TerminalFailure,
        (S::Dispatching, Event::Unknown) => S::OutcomeUnknown,
        (S::OutcomeUnknown, Event::ReconcileDue) => S::Reconciling,
        (S::Reconciling, Event::ReconcileVerdict(ReadVerdict::Applied)) => S::Applied,
        (S::Reconciling, Event::ReconcileVerdict(ReadVerdict::Absent)) => S::AbsenceConfirmed,
        (S::Reconciling, Event::ReconcileVerdict(ReadVerdict::NeedsOwner)) => {
            S::NeedsOwnerResolution
        }
        (S::NeedsOwnerResolution, Event::Resolved(Resolution::Applied)) => S::ResolvedAsApplied,
        (S::NeedsOwnerResolution, Event::Resolved(Resolution::Absent)) => S::ResolvedAsAbsent,
        (
            S::Received
            | S::Validating
            | S::ProvingClassification
            | S::Allowed
            | S::Approved
            | S::ProvingFreshPermit,
            Event::CallGone,
        ) => S::Cancelled,
        (
            S::Received
            | S::Validating
            | S::ProvingClassification
            | S::Allowed
            | S::Approved
            | S::ProvingFreshPermit
            | S::Queued
            | S::RetryWait
            | S::PendingApproval,
            Event::AgentRemoved,
        ) => S::Cancelled,
        (S::ProvingFreshPermit, Event::Release) => S::Completed,
        _ => return None,
    };
    debug_assert!(from.can_transition_to(to), "{from:?} -> {to:?}");
    Some(to)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use RequestState as S;

    /// The transitions the reducer drives: all 43 of the contract's.
    const DRIVEN: [(RequestState, RequestState); 43] = [
        (S::Received, S::Validating),
        (S::Validating, S::ProvingClassification),
        (S::Validating, S::TerminalFailure),
        (S::ProvingClassification, S::Allowed),
        (S::ProvingClassification, S::PendingApproval),
        (S::ProvingClassification, S::Blocked),
        (S::ProvingClassification, S::Undecided),
        (S::PendingApproval, S::Approved),
        (S::PendingApproval, S::Denied),
        (S::PendingApproval, S::Expired),
        (S::PendingApproval, S::Stale),
        (S::Approved, S::ProvingFreshPermit),
        (S::Allowed, S::ProvingFreshPermit),
        (S::ProvingFreshPermit, S::Queued),
        (S::ProvingFreshPermit, S::Undecided),
        (S::ProvingFreshPermit, S::Blocked),
        (S::ProvingFreshPermit, S::PendingApproval),
        (S::ProvingFreshPermit, S::Stale),
        (S::Queued, S::Dispatching),
        (S::Queued, S::ProvingFreshPermit),
        (S::Dispatching, S::Applied),
        (S::Applied, S::Reconciled),
        (S::Dispatching, S::NeedsOwnerResolution),
        (S::Dispatching, S::RetryWait),
        (S::Dispatching, S::TerminalFailure),
        (S::Dispatching, S::OutcomeUnknown),
        (S::RetryWait, S::ProvingFreshPermit),
        (S::OutcomeUnknown, S::Reconciling),
        (S::Reconciling, S::Applied),
        (S::Reconciling, S::AbsenceConfirmed),
        (S::Reconciling, S::NeedsOwnerResolution),
        (S::NeedsOwnerResolution, S::ResolvedAsApplied),
        (S::NeedsOwnerResolution, S::ResolvedAsAbsent),
        (S::Received, S::Cancelled),
        (S::Validating, S::Cancelled),
        (S::ProvingClassification, S::Cancelled),
        (S::Allowed, S::Cancelled),
        (S::Approved, S::Cancelled),
        (S::ProvingFreshPermit, S::Cancelled),
        (S::Queued, S::Cancelled),
        (S::RetryWait, S::Cancelled),
        (S::PendingApproval, S::Cancelled),
        (S::ProvingFreshPermit, S::Completed),
    ];

    fn produced() -> BTreeSet<(RequestState, RequestState)> {
        let mut moves = BTreeSet::new();
        for from in RequestState::ALL {
            for event in Event::ALL {
                if let Some(to) = next(from, event) {
                    moves.insert((from, to));
                }
            }
        }
        moves
    }

    #[test]
    fn the_reducer_never_yields_a_move_the_lifecycle_refuses() {
        for from in RequestState::ALL {
            for event in Event::ALL {
                if let Some(to) = next(from, event) {
                    assert!(
                        from.can_transition_to(to),
                        "{from:?} -> {to:?} by {event:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn the_reducer_drives_exactly_the_transitions_of_the_w04_table() {
        let expected: BTreeSet<_> = DRIVEN.into_iter().collect();
        assert_eq!(expected.len(), DRIVEN.len());
        for (from, to) in &expected {
            assert!(from.can_transition_to(*to), "{from:?} -> {to:?}");
        }
        assert_eq!(produced(), expected);
    }

    #[test]
    fn no_event_moves_a_terminal_request() {
        for from in RequestState::ALL.into_iter().filter(|s| s.is_terminal()) {
            for event in Event::ALL {
                assert_eq!(next(from, event), None, "{from:?} by {event:?}");
            }
        }
    }

    /// R5-150: `ReadStored` moves a read `dispatching -> applied` and `applied -> reconciled`,
    /// and `ReadRetry` moves it `dispatching -> retry_wait`; neither moves any other state, so
    /// they drive no transition another event does not drive too.
    #[test]
    fn the_read_events_move_only_a_read_in_dispatching_or_applied() {
        for from in RequestState::ALL {
            let stored = match from {
                S::Dispatching => Some(S::Applied),
                S::Applied => Some(S::Reconciled),
                _ => None,
            };
            assert_eq!(next(from, Event::ReadStored), stored, "{from:?}");
            let retry = (from == S::Dispatching).then_some(S::RetryWait);
            assert_eq!(next(from, Event::ReadRetry), retry, "{from:?}");
        }
    }

    /// R6-17: with `AgentRemoved` the reducer drives every transition of the contract.
    #[test]
    fn the_reducer_drives_every_transition_of_the_contract() {
        let contract: BTreeSet<(RequestState, RequestState)> = RequestState::ALL
            .into_iter()
            .flat_map(|from| {
                RequestState::ALL
                    .into_iter()
                    .filter(move |to| from.can_transition_to(*to))
                    .map(move |to| (from, to))
            })
            .collect();
        assert_eq!(contract.len(), 43);
        assert_eq!(produced(), contract);
    }

    /// 0.4.5: `AgentRemoved` moves a request in any of its nine states to `cancelled`, and
    /// moves no other state.
    #[test]
    fn agent_removed_cancels_exactly_its_nine_states() {
        let from: BTreeSet<RequestState> = [
            S::Received,
            S::Validating,
            S::ProvingClassification,
            S::Allowed,
            S::Approved,
            S::ProvingFreshPermit,
            S::Queued,
            S::RetryWait,
            S::PendingApproval,
        ]
        .into_iter()
        .collect();
        for state in RequestState::ALL {
            let expected = from.contains(&state).then_some(S::Cancelled);
            assert_eq!(next(state, Event::AgentRemoved), expected, "{state:?}");
        }
    }
}
