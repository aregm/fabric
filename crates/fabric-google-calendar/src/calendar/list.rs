//! The calendar list (6.2).

use std::collections::HashSet;

use fabric_desktop_contracts::scalar::Id;
use serde_json::Value;

use super::{CalendarListEntry, CalendarListing, Google, ReadAnswer};
use crate::http::{BodyBound, Deadline, Method, Request, Target};
use crate::outcome::{ReadFailure, ReadKind};
use crate::translate::calendar_list_item;

/// More calendars than this make the listing [`CalendarListing::TooMany`] (6.2, PD23, ST2).
pub const MAX_CALENDARS: usize = 250;

/// The most pages one listing reads (6.2, 18.6). A listing that needs more is
/// [`CalendarListing::TooMany`], as a list past 250 calendars is: Google may fill a page with
/// fewer entries than asked for, and a cut list would look like lost calendars (CO7).
pub const MAX_LIST_PAGES: usize = 20;

impl Google {
    /// `GET /users/me/calendarList?maxResults=250&minAccessRole=freeBusyReader&showHidden=true`,
    /// page after page (6.2). More than 250 calendars in all, or more than 20 pages, is
    /// [`CalendarListing::TooMany`] with no entry (PD23, 18.6; W5-17): a cut list would look
    /// like lost calendars (CO7). Entries with an unusable id, an unknown role or an unusable
    /// zone are left out; they count toward the 250. A listing whose items name one Google
    /// calendar id twice, on one page or across pages, fails as a whole with
    /// `ReadFailure::transient()` and reads no further page (6.2, RK27): the broker's store keeps
    /// one row per account and Google calendar id, and a second row would halt the broker.
    pub fn list_calendars(
        &mut self,
        account: &Id,
        deadline: impl Into<Deadline>,
    ) -> Result<CalendarListing, ReadFailure> {
        let deadline = deadline.into();
        let token = self.read_token(account, deadline)?;
        let mut entries = Vec::new();
        let mut seen = 0usize;
        // The raw ids of this call's items, read before translation (6.2, RK27).
        let mut ids: HashSet<String> = HashSet::new();
        let mut page_token: Option<String> = None;
        for _ in 0..MAX_LIST_PAGES {
            let mut request = Request::new(Method::Get, Target::CalendarList, BodyBound::Large)
                .query("maxResults", "250")
                .query("minAccessRole", "freeBusyReader")
                .query("showHidden", "true");
            if let Some(next) = page_token.take() {
                request = request.query("pageToken", next);
            }
            let ReadAnswer::Body(body) =
                self.send_read(account, &token, request, deadline, ReadKind::Calendar)?
            else {
                // `ReadKind::Calendar` never answers `Absent`.
                return Err(ReadFailure::transient());
            };
            let items = match body.get("items") {
                None | Some(Value::Null) => &[][..],
                Some(Value::Array(items)) => items.as_slice(),
                Some(_) => return Err(ReadFailure::transient()),
            };
            seen += items.len();
            if seen > MAX_CALENDARS {
                return Ok(CalendarListing::TooMany);
            }
            for item in items {
                if let Some(Value::String(id)) = item.get("id")
                    && !ids.insert(id.clone())
                {
                    return Err(ReadFailure::transient());
                }
                let Ok(item) = calendar_list_item(item) else {
                    return Err(ReadFailure::transient());
                };
                if let Some(item) = item {
                    entries.push(CalendarListEntry {
                        provider_id: item.id,
                        name: item.name,
                        primary: item.primary,
                        time_zone: item.time_zone,
                        access: item.access,
                    });
                }
            }
            match body.get("nextPageToken") {
                None | Some(Value::Null) => return Ok(CalendarListing::Listed(entries)),
                Some(Value::String(next)) => page_token = Some(next.clone()),
                Some(_) => return Err(ReadFailure::transient()),
            }
        }
        Ok(CalendarListing::TooMany)
    }
}
