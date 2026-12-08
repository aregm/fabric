//! The decision after an unknown outcome (design section 7, ADR-113, PD20).
//!
//! A change whose outcome is unknown is never sent again. The broker reads the event
//! ([`crate::calendar::Google::reconcile_read`], which answers a [`ReadBack`] that names
//! nothing of Google's shape beside the raw event kept as evidence) and decides. The broker
//! core decides after a read-back (phase 2 design D.7.3); [`decide`], the table of section 7
//! as plain code, is the oracle the tests compare with (W5-3).

use std::fmt;

use fabric_desktop_contracts::agent::{Action, ResponseTarget};
use fabric_desktop_contracts::common::SendUpdates;
use fabric_desktop_contracts::scalar::{Id, ProviderRef};

use crate::http::ids::{EventId, ReservedEventId, Revision};
use crate::outcome::{Notification, Sentence};
use crate::time::parse_rfc3339_ms;

/// The earliest a first reconcile read may run after the attempt ended (PD20).
pub const FIRST_READ_DELAY_MS: u64 = 10_000;

/// The least time between the two reads that confirm an absence (PD20).
pub const SECOND_READ_DELAY_MS: u64 = 60_000;

/// The changing tools (6.6 to 6.8).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChangeTool {
    /// `fabric_calendar_propose_create` (6.6).
    Create,
    /// `fabric_calendar_propose_update` (6.7).
    Update,
    /// `fabric_calendar_propose_invitation` (6.7).
    Invitation,
    /// `fabric_calendar_propose_response` (6.7).
    Response,
    /// `fabric_calendar_propose_delete` (6.8).
    Delete,
}

impl ChangeTool {
    /// The changing tool of `action`, or `None` for a tool that changes no calendar.
    #[must_use]
    pub fn of(action: &Action) -> Option<ChangeTool> {
        match action {
            Action::ProposeCreate(_) => Some(ChangeTool::Create),
            Action::ProposeUpdate(_) => Some(ChangeTool::Update),
            Action::ProposeInvitation(_) => Some(ChangeTool::Invitation),
            Action::ProposeResponse(_) => Some(ChangeTool::Response),
            Action::ProposeDelete(_) => Some(ChangeTool::Delete),
            Action::CalendarList(_)
            | Action::CalendarAvailability(_)
            | Action::CalendarRead(_)
            | Action::RequestResult(_) => None,
        }
    }
}

/// One approved change: the action and, for a create, the id the core reserved (PD16). An
/// [`crate::calendar::ChangeOrder`] carries one; a reconcile order names one (PO4).
#[derive(Clone, PartialEq, Eq)]
pub struct Effect {
    /// The approved action, exactly as proven.
    pub action: Action,
    /// The reserved id of a create, unchecked here; it is checked before any request (5.3).
    pub reserved_id: Option<String>,
}

impl Effect {
    /// An effect of `action`, with the reserved id of a create.
    #[must_use]
    pub fn new(action: Action, reserved_id: Option<String>) -> Effect {
        Effect {
            action,
            reserved_id,
        }
    }

    /// The changing tool, or `None` when the action changes no calendar.
    #[must_use]
    pub fn tool(&self) -> Option<ChangeTool> {
        ChangeTool::of(&self.action)
    }

    /// The revision the approval names; `None` for a create and for an action that changes
    /// nothing.
    #[must_use]
    pub fn approved_revision(&self) -> Option<&ProviderRef> {
        match &self.action {
            Action::ProposeUpdate(a) => Some(&a.event.revision),
            Action::ProposeInvitation(a) => Some(&a.event.revision),
            Action::ProposeDelete(a) => Some(&a.event.revision),
            Action::ProposeResponse(a) => Some(match &a.target {
                ResponseTarget::Event(event) => &event.revision,
                ResponseTarget::Occurrence(occurrence) => &occurrence.revision,
            }),
            _ => None,
        }
    }

    /// Whether the change could tell the people of the event: its approved `send_updates` is
    /// not `none`. False for a create (`sendUpdates=none`, PD16) and for an action that changes
    /// nothing (section 7).
    #[must_use]
    pub fn may_notify(&self) -> bool {
        let send = match &self.action {
            Action::ProposeUpdate(a) => a.send_updates,
            Action::ProposeInvitation(a) => a.send_updates,
            Action::ProposeResponse(a) => a.send_updates,
            Action::ProposeDelete(a) => a.send_updates,
            _ => SendUpdates::None,
        };
        send != SendUpdates::None
    }

    /// The event the action names, as its text: the approved event, or for an answer to one
    /// occurrence its instance; `None` for a create, whose event is the reserved id, and for an
    /// action that changes no calendar. The provider compares it with a reconcile order's event
    /// (phase 2 design D.4).
    pub(crate) fn event_reference(&self) -> Option<&ProviderRef> {
        match &self.action {
            Action::ProposeUpdate(a) => Some(&a.event.event_id),
            Action::ProposeInvitation(a) => Some(&a.event.event_id),
            Action::ProposeDelete(a) => Some(&a.event.event_id),
            Action::ProposeResponse(a) => Some(match &a.target {
                ResponseTarget::Event(event) => &event.event_id,
                ResponseTarget::Occurrence(occurrence) => &occurrence.instance_id,
            }),
            _ => None,
        }
    }

    /// The broker's account and calendar the action names; `None` for an action that changes
    /// no calendar.
    #[must_use]
    pub fn calendar(&self) -> Option<(&Id, &Id)> {
        match &self.action {
            Action::ProposeCreate(a) => Some((&a.account_id, &a.calendar_id)),
            Action::ProposeUpdate(a) => Some((&a.account_id, &a.calendar_id)),
            Action::ProposeInvitation(a) => Some((&a.account_id, &a.calendar_id)),
            Action::ProposeResponse(a) => Some((&a.account_id, &a.calendar_id)),
            Action::ProposeDelete(a) => Some((&a.account_id, &a.calendar_id)),
            _ => None,
        }
    }

    /// The ids of the effect, checked as 5.3 says, before any request: the event id (the
    /// reserved id of a create, the approved event or occurrence instance otherwise), the
    /// approved revision when the tool has one, and the approved original start of one
    /// occurrence (CD-Q05b). A failure is the fixed sentence of the check that failed.
    pub(crate) fn checked_ids(&self) -> Result<EffectIds, Sentence> {
        let event = |id: &ProviderRef| EventId::new(id.as_str()).map_err(|_| Sentence::EventIdForm);
        let revision = |rev: &ProviderRef| {
            Revision::new(rev.as_str())
                .map(Some)
                .map_err(|_| Sentence::RevisionForm)
        };
        let (event_id, revision, original_start_ms) = match &self.action {
            Action::ProposeCreate(_) => (
                ReservedEventId::new(self.reserved_id.as_deref().unwrap_or(""))
                    .map_err(|_| Sentence::ReservedIdForm)?
                    .as_event_id(),
                None,
                None,
            ),
            Action::ProposeUpdate(a) => (
                event(&a.event.event_id)?,
                revision(&a.event.revision)?,
                None,
            ),
            Action::ProposeInvitation(a) => (
                event(&a.event.event_id)?,
                revision(&a.event.revision)?,
                None,
            ),
            Action::ProposeDelete(a) => (
                event(&a.event.event_id)?,
                revision(&a.event.revision)?,
                None,
            ),
            Action::ProposeResponse(a) => match &a.target {
                ResponseTarget::Event(e) => (event(&e.event_id)?, revision(&e.revision)?, None),
                ResponseTarget::Occurrence(o) => (
                    event(&o.instance_id)?,
                    revision(&o.revision)?,
                    // The adapter found the time unreadable; nothing was sent (PD27).
                    Some(
                        parse_rfc3339_ms(o.original_start_time.date_time.as_str())
                            .map_err(|_| Sentence::TimeUnreadable)?,
                    ),
                ),
            },
            _ => return Err(Sentence::OrderMismatch),
        };
        Ok(EffectIds {
            event_id,
            revision,
            original_start_ms,
        })
    }
}

/// The checked ids of an effect ([`Effect::checked_ids`]).
pub(crate) struct EffectIds {
    /// The event the effect names (5.3).
    pub(crate) event_id: EventId,
    /// The approved revision; `None` for a create.
    pub(crate) revision: Option<Revision>,
    /// The approved original start of one occurrence, as UTC milliseconds (CD-Q05b).
    pub(crate) original_start_ms: Option<i64>,
}

/// Prints the tool and whether a reserved id is present; never content or an id (PD27).
impl fmt::Debug for Effect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Effect")
            .field("tool", &self.tool())
            .field("reserved_id", &self.reserved_id.as_ref().map(|_| "present"))
            .finish()
    }
}

/// What Google holds under the effect's event, and nothing of Google's shape (section 7, PO4)
/// beside the raw event kept as evidence (W5-13).
#[derive(Clone, PartialEq, Eq)]
pub enum ReadBack {
    /// An event that is not cancelled.
    Found {
        /// Its revision (the etag, verbatim).
        revision: ProviderRef,
        /// Whether it equals what was approved (6.12).
        matches: bool,
        /// The body of the GET exactly as received, uncut, under the large read bound
        /// (18.7 point 3; W5-13). [`decide`] does not read it.
        evidence: Vec<u8>,
    },
    /// The event exists with `status: cancelled`.
    Cancelled,
    /// 404 or 410.
    NotFound,
}

/// Prints the case, `matches` and the length of the evidence; never the revision or the event.
impl fmt::Debug for ReadBack {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReadBack::Found {
                matches, evidence, ..
            } => f
                .debug_struct("Found")
                .field("matches", matches)
                .field("evidence_bytes", &evidence.len())
                .finish_non_exhaustive(),
            ReadBack::Cancelled => f.write_str("Cancelled"),
            ReadBack::NotFound => f.write_str("NotFound"),
        }
    }
}

/// Why the owner must look at a request (section 7). Each has a fixed sentence.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NeedsOwnerReason {
    /// An event exists under the request's id and is not what was approved.
    CreateDiffers,
    /// The event was created and then deleted.
    CreatedThenDeleted,
    /// The event changed, and Fabric cannot tell whether its change is part of it.
    ChangedUnclear,
    /// The event is gone, and Fabric cannot tell whether its change was made first.
    GoneUnclear,
}

impl NeedsOwnerReason {
    /// The fixed sentence.
    #[must_use]
    pub const fn sentence(self) -> Sentence {
        match self {
            NeedsOwnerReason::CreateDiffers => Sentence::ReconcileCreateDiffers,
            NeedsOwnerReason::CreatedThenDeleted => Sentence::ReconcileCreatedThenDeleted,
            NeedsOwnerReason::ChangedUnclear => Sentence::ReconcileChangedUnclear,
            NeedsOwnerReason::GoneUnclear => Sentence::ReconcileGoneUnclear,
        }
    }
}

/// The decision of section 7.
#[derive(Clone, PartialEq, Eq)]
pub enum Verdict {
    /// The change is in effect (`reconciling -> applied`).
    Applied {
        /// The revision Google holds now; `None` after a deletion. The event id is the
        /// effect's own (the reserved id of a create, the approved event or instance id
        /// otherwise), which the caller has.
        revision: Option<ProviderRef>,
        /// True: the read showed exactly what was approved (or, for a deletion, that the event
        /// is gone).
        confirmed: bool,
        /// `NotRequested` for a create (`sendUpdates=none`, PD16) and for a change whose
        /// `send_updates` is `none`; `Unknown` otherwise: whether Google sent messages is not
        /// known (PLAN 11).
        notification: Notification,
    },
    /// The change is not there and cannot appear any more (`reconciling ->
    /// absence_confirmed`).
    Absent,
    /// Not there now; read again no sooner than `not_before_ms` (PD20).
    ReadAgain {
        /// The earliest time of the next read (Unix ms).
        not_before_ms: u64,
    },
    /// The owner must look (`needs_owner_resolution`).
    NeedsOwner(NeedsOwnerReason),
}

/// Prints the case and fixed parts; never the revision.
impl fmt::Debug for Verdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Verdict::Applied {
                revision,
                confirmed,
                notification,
            } => f
                .debug_struct("Applied")
                .field("revision", &revision.as_ref().map(|_| "present"))
                .field("confirmed", confirmed)
                .field("notification", notification)
                .finish(),
            Verdict::Absent => f.write_str("Absent"),
            Verdict::ReadAgain { not_before_ms } => f
                .debug_struct("ReadAgain")
                .field("not_before_ms", not_before_ms)
                .finish(),
            Verdict::NeedsOwner(reason) => f.debug_tuple("NeedsOwner").field(reason).finish(),
        }
    }
}

/// The table of section 7. The broker core decides after a read-back (phase 2 design D.7.3);
/// this function is the oracle the tests compare with (W5-3). The core's own table (the
/// function `verdict` in its `service/reconcile.rs`) is written to be the same table as this
/// one and says so, so a change to this table must be told to whoever owns the core. It does
/// not read the evidence of [`ReadBack::Found`].
///
/// `approved_revision` is the revision the approval names (`None` for
/// a create); `may_notify` is [`Effect::may_notify`]; `earlier_not_yet_at_ms` is the time of
/// the earlier reconcile read of this effect that also found the change not there, if there
/// was one (a failed read is no such read); `read_back` is what this read found, at
/// `read_at_ms`.
///
/// `NotYet` (PD20) is `Absent` only when an earlier read at `t` said "not there yet" and this
/// read is at least 60 s later. Otherwise it is `ReadAgain`: no sooner than 60 s after this
/// read when there was no earlier one, or than `t + 60 s` when this read came too early.
#[must_use]
pub fn decide(
    tool: ChangeTool,
    approved_revision: Option<&ProviderRef>,
    may_notify: bool,
    earlier_not_yet_at_ms: Option<u64>,
    read_back: &ReadBack,
    read_at_ms: u64,
) -> Verdict {
    let not_yet = || match earlier_not_yet_at_ms {
        Some(t) if read_at_ms >= t.saturating_add(SECOND_READ_DELAY_MS) => Verdict::Absent,
        Some(t) => Verdict::ReadAgain {
            not_before_ms: t.saturating_add(SECOND_READ_DELAY_MS),
        },
        None => Verdict::ReadAgain {
            not_before_ms: read_at_ms.saturating_add(SECOND_READ_DELAY_MS),
        },
    };
    // Section 7: found applied by reading, the messages are unknown unless none were asked for.
    let found_notification = if may_notify {
        Notification::Unknown
    } else {
        Notification::NotRequested
    };
    let same_revision = |found: &ProviderRef| approved_revision == Some(found);
    match (tool, read_back) {
        (
            ChangeTool::Create,
            ReadBack::Found {
                revision, matches, ..
            },
        ) => {
            if *matches {
                Verdict::Applied {
                    revision: Some(revision.clone()),
                    confirmed: true,
                    notification: Notification::NotRequested,
                }
            } else {
                Verdict::NeedsOwner(NeedsOwnerReason::CreateDiffers)
            }
        }
        (ChangeTool::Create, ReadBack::Cancelled) => {
            Verdict::NeedsOwner(NeedsOwnerReason::CreatedThenDeleted)
        }
        (ChangeTool::Create, ReadBack::NotFound) => not_yet(),
        (
            ChangeTool::Update | ChangeTool::Invitation | ChangeTool::Response,
            ReadBack::Found {
                revision, matches, ..
            },
        ) => {
            if *matches {
                Verdict::Applied {
                    revision: Some(revision.clone()),
                    confirmed: true,
                    notification: found_notification,
                }
            } else if same_revision(revision) {
                not_yet()
            } else {
                Verdict::NeedsOwner(NeedsOwnerReason::ChangedUnclear)
            }
        }
        (
            ChangeTool::Update | ChangeTool::Invitation | ChangeTool::Response,
            ReadBack::Cancelled | ReadBack::NotFound,
        ) => Verdict::NeedsOwner(NeedsOwnerReason::GoneUnclear),
        (ChangeTool::Delete, ReadBack::Cancelled | ReadBack::NotFound) => Verdict::Applied {
            revision: None,
            confirmed: true,
            notification: found_notification,
        },
        (ChangeTool::Delete, ReadBack::Found { revision, .. }) => {
            if same_revision(revision) {
                not_yet()
            } else {
                // It exists and changed: the conditional delete cannot have been made and cannot
                // be made later.
                Verdict::Absent
            }
        }
    }
}

/// The earliest time of the first reconcile read: the attempt's end plus 10 s (PD20). After a
/// restart the core passes the start of its recovery (CO8).
#[must_use]
pub const fn earliest_read_ms(attempt_finished_ms: u64) -> u64 {
    attempt_finished_ms.saturating_add(FIRST_READ_DELAY_MS)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rev(n: u32) -> ProviderRef {
        ProviderRef::new(format!("\"{n}\"")).expect("valid")
    }

    fn found(n: u32, matches: bool) -> ReadBack {
        ReadBack::Found {
            revision: rev(n),
            matches,
            evidence: Vec::new(),
        }
    }

    const T: u64 = 5_000_000;

    /// An earlier read that said "not there yet", long enough before `T`.
    const EARLIER: Option<u64> = Some(T - 60_000);

    #[test]
    fn create_rows() {
        let d =
            |back: &ReadBack, earlier| decide(ChangeTool::Create, None, false, earlier, back, T);
        assert_eq!(
            d(&found(7, true), None),
            Verdict::Applied {
                revision: Some(rev(7)),
                confirmed: true,
                notification: Notification::NotRequested
            }
        );
        assert_eq!(
            d(&found(7, false), None),
            Verdict::NeedsOwner(NeedsOwnerReason::CreateDiffers)
        );
        assert_eq!(
            d(&ReadBack::Cancelled, None),
            Verdict::NeedsOwner(NeedsOwnerReason::CreatedThenDeleted)
        );
        assert_eq!(
            d(&ReadBack::NotFound, None),
            Verdict::ReadAgain {
                not_before_ms: T + 60_000
            }
        );
        assert_eq!(d(&ReadBack::NotFound, EARLIER), Verdict::Absent);
        assert_eq!(d(&ReadBack::NotFound, Some(0)), Verdict::Absent);
        // A create never notifies, whatever the caller says.
        assert!(matches!(
            decide(ChangeTool::Create, None, true, None, &found(7, true), T),
            Verdict::Applied {
                notification: Notification::NotRequested,
                ..
            }
        ));
    }

    /// PD20: a second read that comes less than 60 s after the first is not the second read of
    /// an absence; it says when the second read may be.
    #[test]
    fn a_second_read_less_than_60_seconds_after_the_first_reads_again() {
        for tool in [
            ChangeTool::Create,
            ChangeTool::Update,
            ChangeTool::Invitation,
            ChangeTool::Response,
            ChangeTool::Delete,
        ] {
            let approved = rev(1);
            let back = match tool {
                ChangeTool::Create => ReadBack::NotFound,
                _ => found(1, false),
            };
            let d = |earlier, at| decide(tool, Some(&approved), false, earlier, &back, at);
            let first = T;
            assert_eq!(
                d(Some(first), first + 59_999),
                Verdict::ReadAgain {
                    not_before_ms: first + 60_000
                },
                "{tool:?}"
            );
            assert_eq!(
                d(Some(first), first),
                Verdict::ReadAgain {
                    not_before_ms: first + 60_000
                },
                "{tool:?}"
            );
            assert_eq!(d(Some(first), first + 60_000), Verdict::Absent, "{tool:?}");
        }
    }

    #[test]
    fn update_invitation_and_response_rows() {
        for tool in [
            ChangeTool::Update,
            ChangeTool::Invitation,
            ChangeTool::Response,
        ] {
            let approved = rev(1);
            let d =
                |back: &ReadBack, earlier| decide(tool, Some(&approved), true, earlier, back, T);
            // Found and equal, whatever the revision.
            for n in [1, 2] {
                assert_eq!(
                    d(&found(n, true), None),
                    Verdict::Applied {
                        revision: Some(rev(n)),
                        confirmed: true,
                        notification: Notification::Unknown
                    }
                );
            }
            // Found, the approved revision, not equal: not yet.
            assert_eq!(
                d(&found(1, false), None),
                Verdict::ReadAgain {
                    not_before_ms: T + 60_000
                }
            );
            assert_eq!(d(&found(1, false), EARLIER), Verdict::Absent);
            // Found, another revision, not equal.
            assert_eq!(
                d(&found(2, false), None),
                Verdict::NeedsOwner(NeedsOwnerReason::ChangedUnclear)
            );
            for back in [ReadBack::Cancelled, ReadBack::NotFound] {
                assert_eq!(
                    d(&back, None),
                    Verdict::NeedsOwner(NeedsOwnerReason::GoneUnclear)
                );
                assert_eq!(
                    d(&back, EARLIER),
                    Verdict::NeedsOwner(NeedsOwnerReason::GoneUnclear)
                );
            }
        }
    }

    /// Section 7: a change found applied by reading whose `send_updates` was `none` asked for
    /// no messages; with `all` or `externalOnly` whether they were sent is unknown.
    #[test]
    fn a_change_found_applied_notified_nobody_when_it_asked_for_no_messages() {
        let approved = rev(1);
        for (may_notify, want) in [
            (false, Notification::NotRequested),
            (true, Notification::Unknown),
        ] {
            for tool in [
                ChangeTool::Update,
                ChangeTool::Invitation,
                ChangeTool::Response,
            ] {
                assert_eq!(
                    decide(tool, Some(&approved), may_notify, None, &found(2, true), T),
                    Verdict::Applied {
                        revision: Some(rev(2)),
                        confirmed: true,
                        notification: want
                    }
                );
            }
            assert_eq!(
                decide(
                    ChangeTool::Delete,
                    Some(&approved),
                    may_notify,
                    None,
                    &ReadBack::NotFound,
                    T
                ),
                Verdict::Applied {
                    revision: None,
                    confirmed: true,
                    notification: want
                }
            );
        }
    }

    #[test]
    fn delete_rows() {
        let approved = rev(1);
        let d = |back: &ReadBack, earlier| {
            decide(ChangeTool::Delete, Some(&approved), true, earlier, back, T)
        };
        for back in [ReadBack::Cancelled, ReadBack::NotFound] {
            assert_eq!(
                d(&back, None),
                Verdict::Applied {
                    revision: None,
                    confirmed: true,
                    notification: Notification::Unknown
                }
            );
        }
        for matches in [true, false] {
            assert_eq!(
                d(&found(1, matches), None),
                Verdict::ReadAgain {
                    not_before_ms: T + 60_000
                }
            );
            assert_eq!(d(&found(1, matches), EARLIER), Verdict::Absent);
            assert_eq!(d(&found(2, matches), None), Verdict::Absent);
        }
    }

    #[test]
    fn the_first_read_waits_10_seconds_after_the_attempt() {
        assert_eq!(earliest_read_ms(1_000), 11_000);
        assert_eq!(earliest_read_ms(u64::MAX), u64::MAX);
        assert_eq!(
            decide(
                ChangeTool::Create,
                None,
                false,
                None,
                &ReadBack::NotFound,
                u64::MAX
            ),
            Verdict::ReadAgain {
                not_before_ms: u64::MAX
            }
        );
        assert_eq!(
            decide(
                ChangeTool::Create,
                None,
                false,
                Some(u64::MAX - 1),
                &ReadBack::NotFound,
                u64::MAX - 1
            ),
            Verdict::ReadAgain {
                not_before_ms: u64::MAX
            }
        );
    }

    #[test]
    fn every_reason_has_its_own_sentence() {
        let reasons = [
            NeedsOwnerReason::CreateDiffers,
            NeedsOwnerReason::CreatedThenDeleted,
            NeedsOwnerReason::ChangedUnclear,
            NeedsOwnerReason::GoneUnclear,
        ];
        let texts: std::collections::HashSet<_> =
            reasons.iter().map(|r| r.sentence().text()).collect();
        assert_eq!(texts.len(), 4);
    }

    /// W5-13: the evidence is printed as its length only, and `decide` does not read it.
    #[test]
    fn the_evidence_is_printed_as_its_length_and_does_not_change_the_decision() {
        let with = ReadBack::Found {
            revision: rev(3),
            matches: true,
            evidence: br#"{"summary":"Secret plan"}"#.to_vec(),
        };
        let text = format!("{with:?}");
        assert!(!text.contains("Secret"), "{text}");
        assert!(text.contains("evidence_bytes: 25"), "{text}");
        assert_eq!(
            decide(ChangeTool::Create, None, false, None, &with, T),
            decide(ChangeTool::Create, None, false, None, &found(3, true), T)
        );
    }

    #[test]
    fn debug_prints_no_revision() {
        let text = format!(
            "{:?} {:?}",
            found(987_654, true),
            decide(
                ChangeTool::Create,
                None,
                false,
                None,
                &found(987_654, true),
                T
            )
        );
        assert!(!text.contains("987654"), "{text}");
    }
}
