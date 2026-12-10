//! The calendar lists of Google accounts (D.9.1, D.9.2, R8-13 to R8-23, R8-27 to R8-34): the
//! lists of this run in memory, what asks for a list, the system proof that permits it, its order
//! in flight, the two watchdogs and the `provider.calendars` commit that applies its answer.
//!
//! A commit asks for a list through `AfterCommit::list`, which only marks the account as wanted
//! from now on; the account signal `AccessChanged` asks for one not before an interval after the
//! account's last list (R8-22). The pump starts a wanted list when its time has come, Google is
//! attached, the account is a connected Google account, the Isabelle prover is ready, and no list
//! proof of any account is in flight (R8-49). At most one list of an account is in flight, proof
//! or order. After a restart nothing is in flight.

use std::collections::{BTreeMap, HashMap, HashSet};

use fabric_desktop_contracts::common::{CalendarAccess, CalendarRef};
use fabric_desktop_contracts::owner::{Account, AccountState, Calendar, Change};
use fabric_desktop_contracts::scalar::{Id, List, PositiveCount};
use fabric_storage::{
    Actor, Counter, ListProblem, Mutation, ProverKind, ProviderAccountRow, ProviderCalendarRow,
    ReadTx, StoreFault, SystemAction, WriteTx,
};

use crate::broker::{Job, MAX_REPROOFS, PROVIDER_CALL_MS, ProviderKind};
use crate::ids::new_id;
use crate::owner::commands::next_revision;
use crate::owner::views::{encoded_len, provider_account_view};
use crate::ports::{
    ListAnswer, ListDone, ListOrder, ListedCalendarEntry, OrderProof, ProverStatus, ReadFailure,
    SystemProofDone,
};
use crate::service::core::{Core, SystemInFlight};
use crate::service::grants::end_grants_naming_calendar;
use crate::service::pipeline::{order_overdue, order_watchdog_ms};
use crate::service::sessions::{WIDEST_REVISION, stale_pending_of_calendars};
use crate::service::system::{Verdict, judge_system, record_system_proof};
use crate::service::{Cx, epochs, facts, invariant};

/// The most entries one list of an account's calendars may have (D.9.2 item 6, R8-28): a list
/// with more fails as a whole, `too_many_calendars`. The rows of an account are not counted.
pub const MAX_CALENDARS_PER_ACCOUNT: usize = 250;

/// The most bytes one account may take in canonical form: its record and its provider account
/// entry together (D.11, R8-10). A list never leaves an account past it, less
/// `ACCOUNT_GROWTH_MARGIN_BYTES`: the list measures the rebuilt record at its widest form
/// (every calendar flag false, the largest revision) and the entry as the list leaves it.
pub const ACCOUNT_RESERVE_BYTES: usize = 98_304;

/// The room a list leaves under `ACCOUNT_RESERVE_BYTES` (R8-27): what else an account can grow
/// by without a list. The calendar flags and the revision's digits are not in it, since the
/// list measures the record at its widest form. It covers the state's longest text, a
/// reconnect's address, and the provider account entry's problems and times. A list whose
/// widest record and entry would take more than the reserve less this fails `too_large`.
const ACCOUNT_GROWTH_MARGIN_BYTES: usize = 2_048;

/// The longest Google id of a calendar a list may name, in bytes (R8-27).
const MAX_GOOGLE_ID_BYTES: usize = 1_024;

/// The least time between the start of an account's last list and a list that the account
/// signal `AccessChanged` asks for, and the wait of a list whose new starts are used up (R8-22,
/// R8-49), on the core clock.
pub(crate) const LIST_MIN_INTERVAL_MS: i64 = 60_000;

/// A list order handed out and not answered (memory only, R8-20).
#[derive(Clone, Debug)]
pub(in crate::service) struct ListInFlight {
    /// The account listed.
    account_id: Id,
    /// The account's `connect_generation` when the list's proof started: an answer applies only
    /// to an account still at it (R8-21).
    generation: u64,
    /// The sending commit's time plus `PROVIDER_CALL_MS`, on the core clock: the watchdog ends
    /// the order at this plus `ORDER_WATCHDOG_MARGIN_MS`.
    deadline_ms: u64,
}

/// A wanted list (R8-22, R8-49).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Wanted {
    /// The time on the core clock before which the list does not start.
    at: i64,
    /// The number of the ask that made the account wanted.
    ask: u64,
}

/// The calendar lists of one run, in memory (R8-14). After a restart nothing is in flight.
#[derive(Default)]
pub(in crate::service) struct Lists {
    /// The accounts whose list is wanted and not started, each with the time on the core clock
    /// before which its list does not start (R8-22) and the number of its ask, by which asks of
    /// the same time are served first come, first served. An account may be wanted while a list
    /// of it is in flight: an `AccessChanged` asked for another one.
    wanted: BTreeMap<Id, Wanted>,
    /// The number of the last ask of this run that made an account wanted.
    asks: u64,
    /// The accounts whose list proof is in flight, with their `connect_generation` when it
    /// started. At most one at a time (R8-49).
    proving: HashMap<Id, u64>,
    /// The list orders in flight, by order id.
    orders: BTreeMap<u64, ListInFlight>,
    /// How often the list proof of an account's wanted list was started again (R8-18, R8-49);
    /// cleared when the list's order is handed out, when the list is dropped, and when the count
    /// is used up.
    reproofs: HashMap<Id, u32>,
    /// When the last list proof of each account started in this run, on the core clock (R8-22).
    started: HashMap<Id, i64>,
}

impl Lists {
    /// Marks the account's list as wanted from `now`; nothing while a list proof or a list order
    /// of the account is in flight, which serves the ask (R8-20).
    pub(in crate::service) fn want(&mut self, account_id: Id, now: i64) {
        if !self.in_flight(&account_id) {
            self.want_at(account_id, now);
        }
    }

    /// Marks the account's list as wanted for the account signal `AccessChanged` (R8-22): not
    /// before `LIST_MIN_INTERVAL_MS` after the start of the account's last list, or from `now`
    /// when it was not listed in this run. The ask is kept while a list of the account is in
    /// flight, since that list may have read Google before the change.
    pub(in crate::service) fn want_after_change(&mut self, account_id: Id, now: i64) {
        let at = self
            .started
            .get(&account_id)
            .map_or(now, |started| started.saturating_add(LIST_MIN_INTERVAL_MS));
        self.want_at(account_id, at);
    }

    /// Marks the account's list as wanted from `at`; when it is wanted already, the earlier time
    /// wins and the ask keeps its number. A new ask gets the next number.
    fn want_at(&mut self, account_id: Id, at: i64) {
        if let Some(wanted) = self.wanted.get_mut(&account_id) {
            wanted.at = wanted.at.min(at);
            return;
        }
        self.asks += 1;
        let ask = self.asks;
        self.wanted.insert(account_id, Wanted { at, ask });
    }

    /// True while a list proof or a list order of the account is in flight.
    pub(in crate::service) fn in_flight(&self, account_id: &Id) -> bool {
        self.proving.contains_key(account_id)
            || self.orders.values().any(|o| &o.account_id == account_id)
    }

    /// The wanted account whose time has come at `now` and of which no list is in flight, with
    /// the earliest time, then the earliest ask.
    fn ready(&self, now: i64) -> Option<Id> {
        self.wanted
            .iter()
            .filter(|(account_id, wanted)| wanted.at <= now && !self.in_flight(account_id))
            .min_by_key(|(_, wanted)| (wanted.at, wanted.ask))
            .map(|(account_id, _)| account_id.clone())
    }

    /// The list order `order`, numbered, is handed out: the account's list proof becomes this
    /// order in flight and its re-proof count ends. An order with no list proof in flight is not
    /// kept.
    pub(in crate::service) fn sent(&mut self, order: &ListOrder) {
        if let Some(generation) = self.proving.remove(&order.account_id) {
            self.reproofs.remove(&order.account_id);
            self.orders.insert(
                order.order_id,
                ListInFlight {
                    account_id: order.account_id.clone(),
                    generation,
                    deadline_ms: order.deadline_ms,
                },
            );
        }
    }

    /// When the lists next need the pump, on the core clock: the earliest of the deadlines,
    /// plus one, of the list proofs in flight, of the watchdog times of the list orders in
    /// flight, and of the times of the wanted lists that are still after `now` (R8-22). A list
    /// proof is in flight when its system job is in `system_in_flight` and its account's proof is
    /// one the lists wait for. A wanted time that has passed names no time: the pump has looked
    /// at it already, and the next input runs the pump again. `None` when nothing waits.
    pub(in crate::service) fn next_due_ms(
        &self,
        system_in_flight: &HashMap<u64, SystemInFlight>,
        now: i64,
    ) -> Option<i64> {
        let proofs = system_in_flight
            .values()
            .filter(|j| listed_account(j).is_some_and(|a| self.proving.contains_key(a)))
            .map(|j| j.deadline_ms.saturating_add(1));
        let orders = self
            .orders
            .values()
            .filter_map(|o| order_watchdog_ms(o.deadline_ms).ok());
        let wanted = self.wanted.values().map(|w| w.at).filter(|at| *at > now);
        proofs.chain(orders).chain(wanted).min()
    }

    /// True when no list is wanted and none is in flight.
    fn idle(&self) -> bool {
        self.wanted.is_empty() && self.proving.is_empty() && self.orders.is_empty()
    }

    /// The account's list proof ended with no order for a cause that is not a verdict, and its
    /// list is wanted again (R8-18, R8-49, R8-61, R8-65). The time is `now` while its re-proof
    /// count is below `MAX_REPROOFS`, and the count rises; when the count is used up the time is
    /// `now` plus `LIST_MIN_INTERVAL_MS`, and the count starts again from zero. When an ask is
    /// already waiting for the account, the time is the earlier of that time and the waiting
    /// ask's. The account always gets a new ask number, behind the accounts already waiting.
    /// Such a cause never drops a list for the run.
    fn again(&mut self, account_id: &Id, now: i64) {
        self.proving.remove(account_id);
        let count = self.reproofs.get(account_id).copied().unwrap_or(0);
        let at = if count < MAX_REPROOFS {
            self.reproofs.insert(account_id.clone(), count + 1);
            now
        } else {
            self.reproofs.remove(account_id);
            now.saturating_add(LIST_MIN_INTERVAL_MS)
        };
        let at = self
            .wanted
            .remove(account_id)
            .map_or(at, |waiting| waiting.at.min(at));
        self.want_at(account_id.clone(), at);
    }

    /// Drops the account's list, wanted or proving: it leaves the wanted set, its list proof
    /// and its re-proof count are forgotten, and the core does not try again by itself.
    fn drop_list(&mut self, account_id: &Id) {
        self.wanted.remove(account_id);
        self.proving.remove(account_id);
        self.reproofs.remove(account_id);
    }

    /// Ends every list of the account (R8-50): it leaves the wanted set, and its list proof, its
    /// list orders in flight, its re-proof count and the start of its last list are forgotten.
    /// A late result or answer of them then matches nothing and is ignored.
    fn drop_account(&mut self, account_id: &Id) {
        self.drop_list(account_id);
        self.orders.retain(|_, o| &o.account_id != account_id);
        self.started.remove(account_id);
    }
}

/// The account the list proof `job` lists.
fn listed_account(job: &SystemInFlight) -> Option<&Id> {
    match &job.action {
        SystemAction::ListCalendars { account_id } if job.serves.is_none() => Some(account_id),
        _ => None,
    }
}

/// True when the account is a connected Google account: it exists, is `connected` and has a
/// provider account; with `generation`, that account's `connect_generation` is also it.
fn connected_google(
    r: &ReadTx<'_>,
    account_id: &Id,
    generation: Option<u64>,
) -> Result<bool, StoreFault> {
    let connected = r
        .account(account_id)?
        .is_some_and(|a| a.state == AccountState::Connected);
    if !connected {
        return Ok(false);
    }
    Ok(r.provider_account(account_id)?
        .is_some_and(|p| generation.is_none_or(|g| p.connect_generation == g)))
}

/// The contract's access of a list entry's text, by the contract's own snake_case form;
/// `None` for any other text.
fn access_of(text: &str) -> Option<CalendarAccess> {
    serde_json::from_value(serde_json::Value::String(text.to_owned())).ok()
}

/// The order of the accesses, from the most to the least (R8-31).
fn rank(access: CalendarAccess) -> u8 {
    match access {
        CalendarAccess::Owner => 0,
        CalendarAccess::Writer => 1,
        CalendarAccess::WriterWithoutPrivateAccess => 2,
        CalendarAccess::Reader => 3,
        CalendarAccess::FreeBusyReader => 4,
    }
}

/// True for an access that may hold the Agent Drafts calendar.
fn writable(access: CalendarAccess) -> bool {
    matches!(access, CalendarAccess::Owner | CalendarAccess::Writer)
}

/// A new calendar id `cal-<32 hex>` that no row of the account and no new row of this list
/// holds; it joins `taken`.
fn fresh_calendar_id(taken: &mut HashSet<Id>) -> Id {
    loop {
        let calendar_id = new_id("cal");
        if taken.insert(calendar_id.clone()) {
            return calendar_id;
        }
    }
}

/// What a list that passed every check changes.
struct Rebuilt {
    /// The account record as the commit leaves it; its revision rose when it changed.
    record: Account,
    /// True when the record's calendars differ from the stored ones.
    changed: bool,
    /// The selected calendars that left the record or whose access fell (R8-31).
    reduced: Vec<Id>,
    /// The provider calendars to put, new and changed (R8-29).
    puts: Vec<ProviderCalendarRow>,
}

/// The provider account as a list that succeeded leaves it: the revision plus one, listed now,
/// and no list problem.
fn listed_row(stored: &ProviderAccountRow, now_ms: i64) -> ProviderAccountRow {
    ProviderAccountRow {
        revision: stored.revision + 1,
        calendars_listed_at_ms: Some(now_ms),
        last_list_problem: None,
        ..stored.clone()
    }
}

/// The account record `record` at the widest form it can take without a list, the form a list
/// is measured at (R8-27): every calendar has `selected` and `agent_drafts` false, which is
/// longer than true, and the revision is the largest a contract record carries. So a later
/// change of the selection or of the revision cannot push an unchanged list past the bound.
/// Only the measure uses it; the record written is `record`.
fn widest_record(record: &Account) -> Result<Account, StoreFault> {
    let calendars = record
        .calendars
        .iter()
        .map(|calendar| Calendar {
            selected: false,
            agent_drafts: false,
            ..calendar.clone()
        })
        .collect();
    Ok(Account {
        revision: PositiveCount::new(WIDEST_REVISION)
            .map_err(|_| invariant("the widest revision is a safe integer"))?,
        calendars: List::new(calendars)
            .map_err(|_| invariant("the account's calendars, at their widest"))?,
        ..record.clone()
    })
}

/// The checks of a `Listed` answer and what it changes (R8-27 to R8-31), before any write: the
/// problem it fails with, or the rebuilt record and the rows to put. `rows` are every provider
/// calendar of the account, listed or not. The size check measures the rebuilt record at its
/// widest form (`widest_record`) and the provider account entry as the list leaves it.
fn rebuild(
    account: &Account,
    provider: &ProviderAccountRow,
    rows: &[ProviderCalendarRow],
    entries: &[ListedCalendarEntry],
    now_ms: i64,
) -> Result<Result<Rebuilt, ListProblem>, StoreFault> {
    if entries.len() > MAX_CALENDARS_PER_ACCOUNT {
        return Ok(Err(ListProblem::TooManyCalendars));
    }
    let mut named_ids = HashSet::with_capacity(entries.len());
    let mut accesses = Vec::with_capacity(entries.len());
    for entry in entries {
        let google_id = entry.provider_calendar_id.as_str();
        if google_id.is_empty()
            || google_id.len() > MAX_GOOGLE_ID_BYTES
            || !named_ids.insert(google_id)
        {
            return Ok(Err(ListProblem::Rejected));
        }
        let Some(access) = access_of(&entry.access_role) else {
            return Ok(Err(ListProblem::Rejected));
        };
        accesses.push(access);
    }
    if entries.iter().filter(|e| e.is_primary).count() != 1 {
        return Ok(Err(ListProblem::Rejected));
    }

    // The rows (R8-29): each entry is matched by its Google id against every row of the
    // account, listed or not.
    let by_google: HashMap<&str, &ProviderCalendarRow> = rows
        .iter()
        .map(|row| (row.provider_calendar_id.as_str(), row))
        .collect();
    let mut taken: HashSet<Id> = rows.iter().map(|row| row.calendar_id.clone()).collect();
    let mut puts = Vec::new();
    let mut named: HashMap<Id, (&ListedCalendarEntry, CalendarAccess)> = HashMap::new();
    let mut answer_order = Vec::with_capacity(entries.len());
    for (entry, access) in entries.iter().zip(accesses) {
        let calendar_id = match by_google.get(entry.provider_calendar_id.as_str()) {
            None => {
                let calendar_id = fresh_calendar_id(&mut taken);
                puts.push(ProviderCalendarRow {
                    account_id: account.account_id.clone(),
                    calendar_id: calendar_id.clone(),
                    provider_calendar_id: entry.provider_calendar_id.clone(),
                    revision: 1,
                    access_role: entry.access_role.clone(),
                    is_primary: entry.is_primary,
                    time_zone: entry.time_zone.clone(),
                    listed: true,
                    first_seen_ms: now_ms,
                    last_seen_ms: now_ms,
                });
                calendar_id
            }
            Some(row) => {
                let differs = row.access_role != entry.access_role
                    || row.is_primary != entry.is_primary
                    || row.time_zone != entry.time_zone
                    || !row.listed;
                if differs {
                    puts.push(ProviderCalendarRow {
                        revision: row.revision + 1,
                        access_role: entry.access_role.clone(),
                        is_primary: entry.is_primary,
                        time_zone: entry.time_zone.clone(),
                        listed: true,
                        last_seen_ms: now_ms,
                        ..(*row).clone()
                    });
                }
                row.calendar_id.clone()
            }
        };
        named.insert(calendar_id.clone(), (entry, access));
        answer_order.push(calendar_id);
    }
    for row in rows {
        if row.listed && !named_ids.contains(row.provider_calendar_id.as_str()) {
            puts.push(ProviderCalendarRow {
                revision: row.revision + 1,
                listed: false,
                last_seen_ms: provider.calendars_listed_at_ms.unwrap_or(row.last_seen_ms),
                ..row.clone()
            });
        }
    }

    // The record (R8-30, R8-31): decided by the stored record and the answer, never by a row's
    // flag. The calendars that stay keep the record's order; the ones that come follow in the
    // answer's order.
    let mut calendars = Vec::with_capacity(entries.len());
    let mut reduced = Vec::new();
    for calendar in account.calendars.iter() {
        match named.get(&calendar.calendar_id) {
            Some(&(entry, access)) => {
                if calendar.selected && rank(access) > rank(calendar.access) {
                    reduced.push(calendar.calendar_id.clone());
                }
                calendars.push(Calendar {
                    calendar_id: calendar.calendar_id.clone(),
                    name: entry.name.clone(),
                    access,
                    selected: calendar.selected,
                    agent_drafts: calendar.agent_drafts && writable(access),
                });
            }
            None if calendar.selected => reduced.push(calendar.calendar_id.clone()),
            None => {}
        }
    }
    let in_record: HashSet<&Id> = account.calendars.iter().map(|c| &c.calendar_id).collect();
    for calendar_id in &answer_order {
        if in_record.contains(calendar_id) {
            continue;
        }
        let &(entry, access) = named
            .get(calendar_id)
            .ok_or(invariant("a listed calendar has its entry"))?;
        calendars.push(Calendar {
            calendar_id: calendar_id.clone(),
            name: entry.name.clone(),
            access,
            selected: false,
            agent_drafts: false,
        });
    }
    let changed = calendars.as_slice() != &account.calendars[..];
    let record = Account {
        revision: if changed {
            next_revision(account.revision.get())?
        } else {
            account.revision
        },
        calendars: List::new(calendars)
            .map_err(|_| invariant("the account's calendars, listed"))?,
        ..account.clone()
    };
    let entry = provider_account_view(&listed_row(provider, now_ms))?;
    if encoded_len(&widest_record(&record)?)? + encoded_len(&entry)?
        > ACCOUNT_RESERVE_BYTES - ACCOUNT_GROWTH_MARGIN_BYTES
    {
        return Ok(Err(ListProblem::TooLarge));
    }
    Ok(Ok(Rebuilt {
        record,
        changed,
        reduced,
        puts,
    }))
}

/// Puts the provider account `after` over `before`, and sends its notice when the entry the
/// owner sees changed (R8-13). A new provider account, with no `before`, always sends it.
pub(crate) fn put_provider_account(
    tx: &mut WriteTx<'_>,
    before: Option<&ProviderAccountRow>,
    after: ProviderAccountRow,
) -> Result<(), StoreFault> {
    let shown = provider_account_view(&after)?;
    let changed = match before {
        Some(before) => provider_account_view(before)? != shown,
        None => true,
    };
    tx.apply(Mutation::ProviderAccountPut { row: after })?;
    if changed {
        tx.notify(Change::ProviderAccount(shown))?;
    }
    Ok(())
}

/// A failed list (R8-33): the label `problem` is stored with its notice, only when the stored
/// one differs. Nothing else changes.
fn list_failed(
    tx: &mut WriteTx<'_>,
    stored: &ProviderAccountRow,
    problem: ListProblem,
) -> Result<(), StoreFault> {
    if stored.last_list_problem == Some(problem) {
        return Ok(());
    }
    let after = ProviderAccountRow {
        revision: stored.revision + 1,
        last_list_problem: Some(problem),
        ..stored.clone()
    };
    put_provider_account(tx, Some(stored), after)
}

/// The `provider.calendars` commit of a matched list answer (D.9.2, R8-21, R8-27 to R8-34). An
/// account that is no longer a connected Google account at the order's generation gets nothing.
/// A failure stores its label; a list that passes every check writes, in this order: the grant
/// ends and the stale moves of each reduced calendar, the one raise of the revocation epoch when
/// the record changed and no grant ended, each provider calendar put, the provider account put,
/// and the account put with its notice last, only when the record changed.
fn list_commit(
    tx: &mut WriteTx<'_>,
    cx: &mut Cx<'_>,
    entry: &ListInFlight,
    answer: &ListAnswer,
) -> Result<(), StoreFault> {
    let account_id = &entry.account_id;
    let (account, provider, rows) = {
        let r = tx.read();
        let Some(account) = r.account(account_id)? else {
            return Ok(());
        };
        let Some(provider) = r.provider_account(account_id)? else {
            return Ok(());
        };
        if account.state != AccountState::Connected
            || provider.connect_generation != entry.generation
        {
            return Ok(());
        }
        (account, provider, r.provider_calendars(account_id)?)
    };
    let entries = match answer {
        ListAnswer::TooMany => return list_failed(tx, &provider, ListProblem::TooManyCalendars),
        ListAnswer::Failed(ReadFailure::Rejected { .. }) => {
            return list_failed(tx, &provider, ListProblem::Rejected);
        }
        ListAnswer::Failed(ReadFailure::Transient { .. }) => {
            return list_failed(tx, &provider, ListProblem::Unreachable);
        }
        ListAnswer::Listed(entries) => entries,
    };
    let rebuilt = match rebuild(&account, &provider, &rows, entries, cx.now_ms)? {
        Ok(rebuilt) => rebuilt,
        Err(problem) => return list_failed(tx, &provider, problem),
    };
    let mut ended = 0;
    for calendar_id in &rebuilt.reduced {
        let calendar = CalendarRef {
            account_id: account_id.clone(),
            calendar_id: calendar_id.clone(),
        };
        ended += end_grants_naming_calendar(tx, cx, &calendar)?.len();
    }
    let _ = stale_pending_of_calendars(tx, cx, account_id, &rebuilt.reduced)?;
    if rebuilt.changed && ended == 0 {
        // A fact a proof reads changed, so the revocation epoch rises once (R5-86).
        epochs::raise(tx, Counter::RevocationEpoch)?;
    }
    for row in rebuilt.puts {
        tx.apply(Mutation::ProviderCalendarPut { row })?;
    }
    put_provider_account(tx, Some(&provider), listed_row(&provider, cx.now_ms))?;
    if rebuilt.changed {
        tx.apply(Mutation::AccountPut {
            account: rebuilt.record.clone(),
        })?;
        tx.notify(Change::Account(rebuilt.record))?;
    }
    Ok(())
}

impl Core {
    /// True when this run attached Google: only then does the core list calendars (R8-6).
    pub(crate) fn google_attached(&self) -> bool {
        self.attachments.provider == Some(ProviderKind::Google)
    }

    /// Ends every list of the account (R8-50): its wanted list, its list proof, its list orders
    /// in flight and its re-proof count, and its list proof's job leaves `system_in_flight`. A
    /// late result, answer or watchdog of them then matches nothing, and cannot reach a list of
    /// the account started later.
    pub(in crate::service) fn drop_lists_of(&mut self, account_id: &Id) {
        self.lists.drop_account(account_id);
        self.system_in_flight
            .retain(|_, job| listed_account(job) != Some(account_id));
    }

    /// The lists' due work, from the pump (R8-16, R8-17, R8-19, R8-49): first the list proofs
    /// past their deadline, each handled as a result with no report; then the list orders past
    /// their watchdog, each handled as its answer `Failed(Transient)`; then, while no list proof
    /// of any account is in flight, one wanted list whose time has come starts. A wanted account
    /// of which a list is in flight is skipped and stays wanted. In a run without Google or
    /// without an Isabelle prover the wanted lists are dropped; while the Isabelle prover is not
    /// ready they stay wanted. Each start is one `system.proof` write that applies no mutation,
    /// so it leaves no ledger row: it reads the account and its provider account and hands out
    /// the list's system proof, and the lists remember when it started. An account that is no
    /// longer a connected Google account leaves the wanted set, nothing starts for it, and the
    /// next wanted account is tried.
    pub(in crate::service) fn lists_due(&mut self) -> Result<(), StoreFault> {
        if self.lists.idle() {
            return Ok(());
        }
        let now = self.now;
        let overdue: Vec<(u64, Id)> = self
            .system_in_flight
            .iter()
            .filter(|(_, j)| now > j.deadline_ms)
            .filter_map(|(job_id, j)| listed_account(j).map(|a| (*job_id, a.clone())))
            .collect();
        for (job_id, account_id) in overdue {
            // The watchdog: a late result is then ignored by its job id.
            self.system_in_flight.remove(&job_id);
            if self.lists.proving.contains_key(&account_id) {
                self.lists.again(&account_id, now);
            }
        }
        let now_ms = u64::try_from(now).unwrap_or(0);
        let late: Vec<u64> = self
            .lists
            .orders
            .iter()
            .filter(|(_, o)| order_overdue(o.deadline_ms, now_ms))
            .map(|(order_id, _)| *order_id)
            .collect();
        for order_id in late {
            // The watchdog: a late answer is then ignored by its order id.
            let entry = self
                .lists
                .orders
                .remove(&order_id)
                .ok_or(invariant("the list order is in flight"))?;
            let answer = ListAnswer::Failed(ReadFailure::Transient {
                retry_after_ms: None,
            });
            self.settle_list(&entry, &answer)?;
        }
        if self.lists.wanted.is_empty() {
            return Ok(());
        }
        if !self.google_attached() || self.prover_kind() != Some(ProverKind::Isabelle) {
            // No other prover can prove a list.
            self.lists.wanted.clear();
            self.lists.reproofs.clear();
            return Ok(());
        }
        if self.prover_health != ProverStatus::Ready {
            return Ok(());
        }
        // One list proof at a time over all accounts (R8-49).
        while self.lists.proving.is_empty() {
            let Some(account_id) = self.lists.ready(now) else {
                break;
            };
            self.lists.wanted.remove(&account_id);
            let meta = self.meta("system.proof", Actor::broker(), None, None);
            let started = self.commit(meta, |tx, cx| {
                let r = tx.read();
                if !connected_google(&r, &account_id, None)? {
                    return Ok(None);
                }
                let generation = r
                    .provider_account(&account_id)?
                    .map(|p| p.connect_generation)
                    .ok_or(invariant("a Google account has its provider account"))?;
                let job = facts::system_proof_job(
                    &r,
                    cx.now_ms,
                    SystemAction::ListCalendars {
                        account_id: account_id.clone(),
                    },
                    None,
                    None,
                )?;
                cx.after.job(Job::ProveSystem(job));
                Ok(Some(generation))
            })?;
            match started {
                Some(generation) => {
                    self.lists.proving.insert(account_id.clone(), generation);
                    self.lists.started.insert(account_id, now);
                }
                None => self.lists.drop_list(&account_id),
            }
        }
        Ok(())
    }

    /// The result of a list's system proof (R8-18), matched by its job id: ignored when no list
    /// proof of its account is in flight. Judged as every system proof. A report bound to the job
    /// is recorded in a `system.proof` commit with no correlation. An accepted permit hands out
    /// the list order in that commit, when the account is still a connected Google account at
    /// the generation the proof started with; otherwise no order follows. Either way the proof
    /// ends, and an ask an `AccessChanged` made meanwhile stays wanted. A permit whose fence
    /// changed, a result with no report and an unbound report start the list again at once, at
    /// most `MAX_REPROOFS` times, and then after `LIST_MIN_INTERVAL_MS` with the count from zero:
    /// no such cause drops the list for the run (R8-49). Every other verdict drops it, wanted or
    /// proving. A dropped list sets no problem.
    pub(in crate::service) fn list_proved(
        &mut self,
        job: &SystemInFlight,
        done: &SystemProofDone,
    ) -> Result<(), StoreFault> {
        let Some(account_id) = listed_account(job).cloned() else {
            return Ok(());
        };
        let Some(&generation) = self.lists.proving.get(&account_id) else {
            return Ok(());
        };
        let kind = self.prover_kind();
        let verdict = self.store.read(|r| judge_system(r, job, done, kind))?;
        let report = match (&done.proof_id, kind) {
            (Some(proof_id), Some(kind)) if verdict.recorded() => Some((proof_id.clone(), kind)),
            _ => None,
        };
        if let Some((proof_id, kind)) = report {
            let causation = Some(proof_id.as_str().to_owned());
            let meta = self.meta("system.proof", Actor::broker(), None, causation);
            let accepted = verdict == Verdict::Accepted;
            self.commit(meta, |tx, cx| {
                record_system_proof(tx, cx, job, done, proof_id.clone(), kind)?;
                if accepted && connected_google(&tx.read(), &account_id, Some(generation))? {
                    let deadline_ms = u64::try_from(cx.now_ms).unwrap_or(0) + PROVIDER_CALL_MS;
                    cx.after.job(Job::List(ListOrder {
                        order_id: 0,
                        account_id: account_id.clone(),
                        proof: OrderProof::System {
                            proof_id,
                            action_digest: job.action_digest.clone(),
                        },
                        deadline_ms,
                    }));
                }
                Ok(())
            })?;
        }
        match verdict {
            // The order, when the commit handed one out, took the proof's place already.
            Verdict::Accepted => {
                self.lists.proving.remove(&account_id);
                self.lists.reproofs.remove(&account_id);
            }
            Verdict::FenceChanged | Verdict::NoReport | Verdict::Unbound => {
                let now = self.now;
                self.lists.again(&account_id, now);
            }
            Verdict::Refused | Verdict::Undecided | Verdict::Spent => {
                self.lists.drop_list(&account_id);
            }
        }
        Ok(())
    }

    /// A list's answer (R8-21): matched by its order id, which leaves the lists in flight in
    /// every case, and by its account. A matched answer is applied in one `provider.calendars`
    /// commit. This does not read the answer's account signal: the broker hands it to
    /// `account_signal` right after (R8-57).
    pub(crate) fn listed(&mut self, done: ListDone) -> Result<(), StoreFault> {
        let Some(entry) = self.lists.orders.remove(&done.order_id) else {
            return Ok(());
        };
        if done.account_id != entry.account_id {
            return Ok(());
        }
        self.settle_list(&entry, &done.answer)
    }

    /// Applies `answer` to the list `entry` in one `provider.calendars` commit by the broker.
    fn settle_list(&mut self, entry: &ListInFlight, answer: &ListAnswer) -> Result<(), StoreFault> {
        let meta = self.meta("provider.calendars", Actor::broker(), None, None);
        self.commit(meta, |tx, cx| list_commit(tx, cx, entry, answer))
    }
}

#[cfg(test)]
mod tests {
    use fabric_desktop_contracts::decode_record;
    use fabric_desktop_contracts::owner::ProofOutcome;
    use fabric_desktop_contracts::scalar::{Digest, IanaZone, Label};
    use serde_json::json;

    use super::*;
    use crate::broker::{Attachments, PROOF_WATCHDOG_MS};
    use crate::ports::{ProverIdentity, SystemProofJob};
    use crate::service::core::testing::{self, T0, TempDir};

    /// The Google account of the test.
    const GOOGLE: &str = "acct-g";

    /// Google with a ready Isabelle prover.
    fn google_isabelle() -> Attachments {
        Attachments {
            prover: Some(ProverIdentity {
                kind: ProverKind::Isabelle,
                health: ProverStatus::Ready,
            }),
            provider: Some(ProviderKind::Google),
        }
    }

    /// The record of the connected account `GOOGLE` with `calendars` (JSON values).
    fn account_record(calendars: serde_json::Value) -> Account {
        let value = json!({"account_id": GOOGLE, "revision": 1, "state": "connected",
                           "email": "owner@example.com", "calendars": calendars});
        decode_record(&serde_json::to_vec(&value).unwrap()).unwrap()
    }

    /// The provider account of `GOOGLE` at revision 1 and generation 1, with a subject.
    fn provider_row() -> ProviderAccountRow {
        ProviderAccountRow {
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
        }
    }

    /// A core with `attachments`, on a store that holds the connected Google account `GOOGLE`
    /// with one calendar and its rows. The rows are written by hand in one write; the broker
    /// never makes that write.
    fn google_core_with(dir: &TempDir, attachments: Attachments) -> Core {
        let mut core = testing::open(dir, attachments, T0);
        let account = account_record(json!([{"calendar_id": "cal-row", "name": "Calendar",
                                             "access": "owner", "selected": true,
                                             "agent_drafts": false}]));
        let at = i64::try_from(T0).unwrap();
        let provider = provider_row();
        let calendar = ProviderCalendarRow {
            account_id: Id::new(GOOGLE).unwrap(),
            calendar_id: Id::new("cal-row").unwrap(),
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
            tx.apply(Mutation::ProviderAccountPut { row: provider })?;
            tx.apply(Mutation::ProviderCalendarPut { row: calendar })
        })
        .unwrap();
        core
    }

    /// `google_core_with` Google and a ready Isabelle prover.
    fn google_core(dir: &TempDir) -> Core {
        google_core_with(dir, google_isabelle())
    }

    /// The ids of the list proofs the core handed out since the last call.
    fn list_proofs(core: &mut Core) -> Vec<u64> {
        core.take_outbox()
            .jobs
            .into_iter()
            .filter_map(|job| match job {
                Job::ProveSystem(job)
                    if matches!(job.action, SystemAction::ListCalendars { .. }) =>
                {
                    Some(job.job_id)
                }
                _ => None,
            })
            .collect()
    }

    /// R8-19, R8-38, R8-49: a list proof past its deadline leaves `system_in_flight` and the
    /// lists' state, and the list starts again with a new proof while the re-proof count allows,
    /// `MAX_REPROOFS` times; then no proof is in flight and none starts, the count is gone, and
    /// the account stays wanted `LIST_MIN_INTERVAL_MS` later, which is the lists' next due time
    /// (R8-49: no cause that is not a verdict drops a list for the run). A late result of an
    /// ended proof matches nothing. At the wanted time the list starts again. The Google account
    /// is written by hand; the broker never makes that write.
    #[test]
    fn a_list_proof_past_its_deadline_leaves_every_state_of_the_core() {
        let dir = TempDir::new();
        let mut core = google_core(&dir);
        let _ = core.take_outbox();
        let account_id = Id::new(GOOGLE).unwrap();
        core.lists.want(account_id.clone(), core.now);
        core.pump().unwrap();
        let mut raw = T0;
        let mut ended = Vec::new();
        for round in 0..=MAX_REPROOFS {
            let jobs = list_proofs(&mut core);
            assert_eq!(jobs.len(), 1, "round {round}");
            let job_id = jobs[0];
            assert!(core.system_in_flight.contains_key(&job_id));
            assert!(core.lists.proving.contains_key(&account_id));
            raw += PROOF_WATCHDOG_MS + 1;
            core.now_ms(raw);
            core.pump().unwrap();
            assert!(
                !core.system_in_flight.contains_key(&job_id),
                "round {round}"
            );
            ended.push(job_id);
        }
        assert!(list_proofs(&mut core).is_empty(), "no proof starts now");
        assert!(core.system_in_flight.is_empty());
        assert!(core.lists.proving.is_empty() && core.lists.orders.is_empty());
        assert!(core.lists.reproofs.is_empty(), "the count starts again");
        let later = core.now + LIST_MIN_INTERVAL_MS;
        assert_eq!(
            core.lists.wanted.get(&account_id).map(|w| w.at),
            Some(later),
            "wanted again after the interval"
        );
        assert_eq!(
            core.lists.next_due_ms(&core.system_in_flight, core.now),
            Some(later)
        );
        for job_id in ended {
            core.system_proof_done(SystemProofDone {
                job_id,
                proof_id: Some(Id::new(format!("sysproof-{job_id}")).unwrap()),
                outcome: ProofOutcome::Permit,
                action_digest: None,
                failing_rule: None,
                undecided_reason: None,
                check_theory_text: None,
                cause: None,
            })
            .unwrap();
        }
        assert!(
            core.take_outbox().jobs.is_empty(),
            "a late result is ignored"
        );
        assert_eq!(
            core.lists.wanted.get(&account_id).map(|w| w.at),
            Some(later)
        );
        assert!(core.lists.proving.is_empty());
        core.now_ms(u64::try_from(later).unwrap());
        core.pump().unwrap();
        assert_eq!(list_proofs(&mut core).len(), 1, "the list starts again");
        assert!(core.lists.proving.contains_key(&account_id));
    }

    /// The list proof jobs the core handed out since the last call.
    fn list_proof_jobs(core: &mut Core) -> Vec<SystemProofJob> {
        core.take_outbox()
            .jobs
            .into_iter()
            .filter_map(|job| match job {
                Job::ProveSystem(job)
                    if matches!(job.action, SystemAction::ListCalendars { .. }) =>
                {
                    Some(job)
                }
                _ => None,
            })
            .collect()
    }

    /// A Permit for `job` with a report bound to its digest.
    fn permit(job: &SystemProofJob) -> SystemProofDone {
        SystemProofDone {
            job_id: job.job_id,
            proof_id: Some(Id::new(format!("sysproof-{}", job.job_id)).unwrap()),
            outcome: ProofOutcome::Permit,
            action_digest: Some(job.action_digest.clone()),
            failing_rule: None,
            undecided_reason: None,
            check_theory_text: None,
            cause: None,
        }
    }

    /// Asks for `GOOGLE`'s list and returns its one list proof.
    fn proof_in_flight(core: &mut Core) -> SystemProofJob {
        let _ = core.take_outbox();
        core.lists.want(Id::new(GOOGLE).unwrap(), core.now);
        core.pump().unwrap();
        let mut jobs = list_proof_jobs(core);
        assert_eq!(jobs.len(), 1);
        jobs.remove(0)
    }

    /// Asks for `GOOGLE`'s list, permits its proof and returns the list order that follows.
    fn order_in_flight(core: &mut Core) -> ListOrder {
        let job = proof_in_flight(core);
        core.system_proof_done(permit(&job)).unwrap();
        let orders: Vec<ListOrder> = core
            .take_outbox()
            .jobs
            .into_iter()
            .filter_map(|job| match job {
                Job::List(order) => Some(order),
                _ => None,
            })
            .collect();
        assert_eq!(orders.len(), 1);
        orders.into_iter().next().unwrap()
    }

    /// Writes `GOOGLE`'s provider account again by hand with `connect_generation` 2 and its
    /// revision plus one: a write the broker never makes. It raises no epoch.
    fn next_generation(core: &mut Core) {
        let row = core
            .store
            .read(|r| r.provider_account(&Id::new(GOOGLE).unwrap()))
            .unwrap()
            .unwrap();
        let row = ProviderAccountRow {
            revision: row.revision + 1,
            connect_generation: 2,
            ..row
        };
        let meta = core.meta("broker.seed", Actor::broker(), None, None);
        core.commit(meta, |tx, _| tx.apply(Mutation::ProviderAccountPut { row }))
            .unwrap();
    }

    /// The store's ledger head.
    fn head(core: &Core) -> u64 {
        core.store.read(|r| r.meta()).unwrap().ledger_head_seq
    }

    /// What the store holds of `GOOGLE`.
    fn stored(
        core: &Core,
    ) -> (
        Option<Account>,
        Option<ProviderAccountRow>,
        Vec<ProviderCalendarRow>,
    ) {
        let account_id = Id::new(GOOGLE).unwrap();
        core.store
            .read(|r| {
                Ok((
                    r.account(&account_id)?,
                    r.provider_account(&account_id)?,
                    r.provider_calendars(&account_id)?,
                ))
            })
            .unwrap()
    }

    /// R8-23: quit forgets the lists, with a list proof in flight and with a list order in
    /// flight: the lists are idle and name no next due time. The Google account is written by
    /// hand; the broker never makes that write.
    #[test]
    fn quit_leaves_the_lists_idle() {
        for with_order in [false, true] {
            let dir = TempDir::new();
            let mut core = google_core(&dir);
            if with_order {
                let _ = order_in_flight(&mut core);
                assert!(!core.lists.orders.is_empty());
            } else {
                let _ = proof_in_flight(&mut core);
                assert!(!core.lists.proving.is_empty());
            }
            core.quit().unwrap();
            assert!(core.lists.idle(), "with an order: {with_order}");
            assert_eq!(
                core.lists.next_due_ms(&core.system_in_flight, core.now),
                None
            );
        }
    }

    /// R8-18: an accepted permit whose account is no longer at the generation its proof started
    /// with is recorded (one commit) and sends no list order; the list is dropped. The Google
    /// account, and its provider account at generation 2, are written by hand; the broker never
    /// makes those writes.
    #[test]
    fn an_accepted_list_proof_of_an_account_at_another_generation_sends_no_order() {
        let dir = TempDir::new();
        let mut core = google_core(&dir);
        let job = proof_in_flight(&mut core);
        next_generation(&mut core);
        let before = head(&core);
        core.system_proof_done(permit(&job)).unwrap();
        assert_eq!(
            head(&core),
            before + 1,
            "the proof is recorded in one commit"
        );
        assert!(
            !core
                .take_outbox()
                .jobs
                .iter()
                .any(|j| matches!(j, Job::List(_)))
        );
        assert!(core.lists.idle());
        assert!(core.lists.reproofs.is_empty());
    }

    /// R8-21: a list answer for an account whose generation changed since the order writes
    /// nothing, and the order leaves. The Google account, and its provider account at generation
    /// 2, are written by hand; the broker never makes those writes.
    #[test]
    fn a_list_answer_for_another_generation_writes_nothing() {
        let dir = TempDir::new();
        let mut core = google_core(&dir);
        let order = order_in_flight(&mut core);
        next_generation(&mut core);
        let before = (head(&core), stored(&core));
        let entries = vec![
            ListedCalendarEntry {
                provider_calendar_id: "primary-owner@example.com".to_owned(),
                name: Label::new("Renamed").unwrap(),
                access_role: "owner".to_owned(),
                is_primary: true,
                time_zone: IanaZone::new("Europe/Berlin").unwrap(),
            },
            ListedCalendarEntry {
                provider_calendar_id: "new@group.calendar.google.com".to_owned(),
                name: Label::new("New").unwrap(),
                access_role: "writer".to_owned(),
                is_primary: false,
                time_zone: IanaZone::new("Europe/Berlin").unwrap(),
            },
        ];
        core.listed(ListDone {
            order_id: order.order_id,
            account_id: order.account_id.clone(),
            answer: ListAnswer::Listed(entries),
            finished_at_ms: T0,
            account_signal: None,
        })
        .unwrap();
        assert_eq!((head(&core), stored(&core)), before);
        assert!(core.lists.orders.is_empty());
        assert!(core.lists.idle());
    }

    /// R8-16: with Google attached and a prover that is not Isabelle, or no prover, the list a
    /// start asks for is dropped: the lists are idle and no list proof is in flight. The Google
    /// account is written by hand; the broker never makes that write.
    #[test]
    fn a_run_without_an_isabelle_prover_lists_nothing() {
        let runs = [
            Attachments {
                prover: Some(ProverIdentity {
                    kind: ProverKind::Synthetic,
                    health: ProverStatus::Ready,
                }),
                provider: Some(ProviderKind::Google),
            },
            Attachments {
                prover: None,
                provider: Some(ProviderKind::Google),
            },
        ];
        for attachments in runs {
            let dir = TempDir::new();
            google_core(&dir).close().unwrap();
            let core = testing::open(&dir, attachments.clone(), T0 + 1_000);
            assert!(core.lists.idle(), "{:?}", attachments.prover);
            assert!(
                !core
                    .system_in_flight
                    .values()
                    .any(|j| matches!(j.action, SystemAction::ListCalendars { .. }))
            );
        }
        // The same store under Isabelle does list, so the case above is not empty.
        let dir = TempDir::new();
        google_core(&dir).close().unwrap();
        let core = testing::open(&dir, google_isabelle(), T0 + 1_000);
        assert!(!core.lists.proving.is_empty());
    }

    /// R8-19: while a list proof is in flight and nothing else waits, the lists' next due time
    /// and the core's are the proof's deadline plus one; after its watchdog the time moved to the
    /// next proof's. The Google account is written by hand; the broker never makes that write.
    #[test]
    fn the_next_due_time_names_the_list_proof_deadline() {
        let dir = TempDir::new();
        let mut core = google_core(&dir);
        let job = proof_in_flight(&mut core);
        let due = i64::try_from(job.deadline_ms).unwrap() + 1;
        assert_eq!(
            core.lists.next_due_ms(&core.system_in_flight, core.now),
            Some(due)
        );
        assert_eq!(core.next_due_raw_ms(), Some(job.deadline_ms + 1));
        core.now_ms(job.deadline_ms + 1);
        core.pump().unwrap();
        let next = list_proof_jobs(&mut core);
        assert_eq!(next.len(), 1);
        assert_eq!(core.next_due_raw_ms(), Some(next[0].deadline_ms + 1));
        assert!(next[0].deadline_ms > job.deadline_ms);
    }

    /// R8-22, R8-49: an ask of `AccessChanged` is for now when the account was not listed in
    /// this run, and otherwise for the start of its last list plus `LIST_MIN_INTERVAL_MS`; it is
    /// kept while a list of the account is in flight, where an ask for now is served by that
    /// list; when an account is wanted twice the earlier time wins and the first ask keeps its
    /// place; a dropped account forgets its last start.
    #[test]
    fn an_ask_of_access_changed_waits_the_interval_from_the_last_start() {
        let a = Id::new("acct-a").unwrap();
        let b = Id::new("acct-b").unwrap();
        let mut lists = Lists::default();
        lists.want_after_change(a.clone(), 1_000);
        assert_eq!(lists.wanted[&a].at, 1_000, "never listed: now");

        lists.wanted.clear();
        lists.started.insert(a.clone(), 5_000);
        lists.proving.insert(a.clone(), 1);
        lists.want(a.clone(), 6_000);
        assert!(lists.wanted.is_empty(), "served by the list in flight");
        lists.want_after_change(a.clone(), 6_000);
        assert_eq!(
            lists.wanted[&a].at,
            5_000 + LIST_MIN_INTERVAL_MS,
            "kept while in flight"
        );
        assert_eq!(lists.ready(70_000), None, "in flight");
        lists.proving.clear();
        assert_eq!(lists.ready(64_999), None, "not before its time");
        lists.want(b.clone(), 7_000);
        assert_eq!(
            lists.ready(70_000),
            Some(b.clone()),
            "the earlier time first"
        );
        lists.want_at(a.clone(), 7_000);
        assert_eq!(lists.wanted[&a].at, 7_000, "the earlier time wins");
        assert_eq!(lists.ready(70_000), Some(a.clone()), "the first ask first");

        lists.drop_account(&a);
        assert!(!lists.started.contains_key(&a) && !lists.wanted.contains_key(&a));
        lists.want_after_change(a.clone(), 80_000);
        assert_eq!(lists.wanted[&a].at, 80_000);
    }

    /// R8-61, R8-65: an account wanted again after a list proof with no verdict takes a new
    /// place behind the accounts already waiting, also when an ask of `AccessChanged` made while
    /// its proof ran was waiting for it; its time is the earlier of the two, `now` in the first
    /// case and the waiting ask's when the re-proof count is used up.
    #[test]
    fn an_account_wanted_again_after_no_verdict_goes_behind_the_waiting_ones() {
        let a = Id::new("acct-a").unwrap();
        let b = Id::new("acct-b").unwrap();
        let mut lists = Lists::default();
        lists.started.insert(a.clone(), 5_000);
        lists.proving.insert(a.clone(), 1);
        lists.want_after_change(a.clone(), 6_000);
        let waiting = lists.wanted[&a];
        assert_eq!(
            waiting.at,
            5_000 + LIST_MIN_INTERVAL_MS,
            "kept while in flight"
        );
        lists.want(b.clone(), 7_000);
        assert!(lists.wanted[&b].ask > waiting.ask, "B asked after A");

        lists.again(&a, 7_000);
        assert!(!lists.proving.contains_key(&a));
        assert_eq!(lists.wanted[&a].at, 7_000, "the earlier of the two times");
        assert!(
            lists.wanted[&a].ask > lists.wanted[&b].ask,
            "a new ask number"
        );
        assert_eq!(lists.ready(70_000), Some(b.clone()), "B starts first");
        lists.wanted.remove(&b);
        assert_eq!(lists.ready(70_000), Some(a.clone()), "then A");

        // The count used up: the time would be `now` plus the interval, and the waiting ask's
        // earlier time wins.
        lists.wanted.clear();
        lists.proving.insert(a.clone(), 1);
        lists.reproofs.insert(a.clone(), MAX_REPROOFS);
        lists.want_after_change(a.clone(), 6_000);
        let waiting = lists.wanted[&a];
        assert_eq!(waiting.at, 5_000 + LIST_MIN_INTERVAL_MS);
        lists.again(&a, 30_000);
        assert!(30_000 + LIST_MIN_INTERVAL_MS > waiting.at);
        assert_eq!(lists.wanted[&a].at, waiting.at, "the waiting ask's time");
        assert!(lists.wanted[&a].ask > waiting.ask, "a new ask number");
        assert!(!lists.reproofs.contains_key(&a), "the count starts again");
    }

    /// R8-18: `sent` clears the account's re-proof count when its order is handed out, and a
    /// wanted list dropped at its start forgets its count. The Google account of the second
    /// half is written by hand; the broker never makes that write.
    #[test]
    fn the_reproof_count_ends_with_the_order_and_with_a_dropped_list() {
        let account_id = Id::new(GOOGLE).unwrap();
        let mut lists = Lists::default();
        lists.proving.insert(account_id.clone(), 1);
        lists.again(&account_id, 0);
        assert_eq!(lists.reproofs.get(&account_id), Some(&1));
        assert!(lists.wanted.remove(&account_id).is_some());
        lists.proving.insert(account_id.clone(), 1);
        lists.sent(&ListOrder {
            order_id: 1,
            account_id: account_id.clone(),
            proof: OrderProof::System {
                proof_id: Id::new("sysproof-1").unwrap(),
                action_digest: Digest::new(format!("sha256:{}", "0".repeat(64))).unwrap(),
            },
            deadline_ms: 1,
        });
        assert!(lists.reproofs.is_empty());
        assert!(lists.proving.is_empty());
        assert_eq!(lists.orders.len(), 1);

        // An account that is no account at all is dropped at its start, with its count.
        let dir = TempDir::new();
        let mut core = google_core(&dir);
        let gone = Id::new("acct-gone").unwrap();
        core.lists.reproofs.insert(gone.clone(), 2);
        core.lists.want(gone.clone(), core.now);
        core.pump().unwrap();
        assert!(core.lists.idle());
        assert!(core.lists.reproofs.is_empty());
    }

    /// R8-27: the bound is exact. What is measured is the rebuilt record at its widest form
    /// (`widest_record`: every calendar flag false, the largest revision) and the provider
    /// account entry as the list leaves it, in canonical form. A list whose measure is exactly
    /// `ACCOUNT_RESERVE_BYTES - ACCOUNT_GROWTH_MARGIN_BYTES` bytes is applied; one byte more
    /// fails `too_large`.
    #[test]
    fn the_account_reserve_less_the_margin_is_an_exact_bound() {
        let bound = ACCOUNT_RESERVE_BYTES - ACCOUNT_GROWTH_MARGIN_BYTES;
        let account = account_record(json!([]));
        let provider = provider_row();
        let now = i64::try_from(T0).unwrap();
        let long = "語".repeat(200);
        let entries = |full: usize, probes: &[usize]| -> Vec<ListedCalendarEntry> {
            let mut entries: Vec<ListedCalendarEntry> = probes
                .iter()
                .enumerate()
                .map(|(n, len)| ListedCalendarEntry {
                    provider_calendar_id: format!("probe-{n}@group.calendar.google.com"),
                    name: Label::new("a".repeat(*len)).unwrap(),
                    access_role: "owner".to_owned(),
                    is_primary: n == 0,
                    time_zone: IanaZone::new("Europe/Berlin").unwrap(),
                })
                .collect();
            for n in 0..full {
                entries.push(ListedCalendarEntry {
                    provider_calendar_id: format!("full-{n:03}@group.calendar.google.com"),
                    name: Label::new(long.as_str()).unwrap(),
                    access_role: "reader".to_owned(),
                    is_primary: false,
                    time_zone: IanaZone::new("Europe/Berlin").unwrap(),
                });
            }
            entries
        };
        let size = |entries: &[ListedCalendarEntry]| -> Option<usize> {
            match rebuild(&account, &provider, &[], entries, now).unwrap() {
                Ok(rebuilt) => {
                    let entry = provider_account_view(&listed_row(&provider, now)).unwrap();
                    let widest = widest_record(&rebuilt.record).unwrap();
                    Some(encoded_len(&widest).unwrap() + encoded_len(&entry).unwrap())
                }
                Err(ListProblem::TooLarge) => None,
                Err(other) => panic!("{other:?}"),
            }
        };
        let mut full = 0;
        while size(&entries(full + 1, &[1, 1, 1, 1])).is_some() {
            full += 1;
        }
        let base = size(&entries(full, &[1, 1, 1, 1])).unwrap();
        let mut deficit = bound - base;
        let mut probes = [1_usize; 4];
        for probe in &mut probes {
            let grow = deficit.min(199);
            *probe += grow;
            deficit -= grow;
        }
        assert_eq!(deficit, 0, "four probes cover one full calendar");
        assert_eq!(
            size(&entries(full, &probes)),
            Some(bound),
            "exactly the bound is applied"
        );
        let room = probes
            .iter_mut()
            .find(|p| **p < 200)
            .expect("a probe with room");
        *room += 1;
        assert_eq!(
            size(&entries(full, &probes)),
            None,
            "one byte more is too large"
        );
    }

    /// A list of `full` calendars with long names and four probes whose names take `probes`
    /// bytes; the first probe is the primary.
    fn bound_entries(full: usize, probes: &[usize; 4]) -> Vec<ListedCalendarEntry> {
        let long = "語".repeat(200);
        let mut entries: Vec<ListedCalendarEntry> = probes
            .iter()
            .enumerate()
            .map(|(n, len)| ListedCalendarEntry {
                provider_calendar_id: format!("probe-{n}@group.calendar.google.com"),
                name: Label::new("a".repeat(*len)).unwrap(),
                access_role: "owner".to_owned(),
                is_primary: n == 0,
                time_zone: IanaZone::new("Europe/Berlin").unwrap(),
            })
            .collect();
        for n in 0..full {
            entries.push(ListedCalendarEntry {
                provider_calendar_id: format!("full-{n:03}@group.calendar.google.com"),
                name: Label::new(long.as_str()).unwrap(),
                access_role: "reader".to_owned(),
                is_primary: false,
                time_zone: IanaZone::new("Europe/Berlin").unwrap(),
            });
        }
        entries
    }

    /// The record of `GOOGLE` at `revision` whose calendars are `entries`, each `selected`, and
    /// the provider calendar rows of `entries`, listed at `at`.
    fn seeded_account(
        entries: &[ListedCalendarEntry],
        selected: bool,
        revision: u64,
        at: i64,
    ) -> (Account, Vec<ProviderCalendarRow>) {
        let calendars: Vec<Calendar> = entries
            .iter()
            .enumerate()
            .map(|(n, e)| Calendar {
                calendar_id: Id::new(format!("cal-{n:03}")).unwrap(),
                name: e.name.clone(),
                access: access_of(&e.access_role).unwrap(),
                selected,
                agent_drafts: false,
            })
            .collect();
        let rows = entries
            .iter()
            .enumerate()
            .map(|(n, e)| ProviderCalendarRow {
                account_id: Id::new(GOOGLE).unwrap(),
                calendar_id: Id::new(format!("cal-{n:03}")).unwrap(),
                provider_calendar_id: e.provider_calendar_id.clone(),
                revision: 1,
                access_role: e.access_role.clone(),
                is_primary: e.is_primary,
                time_zone: e.time_zone.clone(),
                listed: true,
                first_seen_ms: at,
                last_seen_ms: at,
            })
            .collect();
        let account = Account {
            revision: PositiveCount::new(revision).unwrap(),
            calendars: List::new(calendars).unwrap(),
            ..account_record(json!([]))
        };
        (account, rows)
    }

    /// Answers the list order of `GOOGLE` the core hands out next with `entries`, at core time
    /// `at`.
    fn answer_list(core: &mut Core, entries: &[ListedCalendarEntry], at: u64) {
        core.now_ms(at);
        let order = order_in_flight(core);
        core.listed(ListDone {
            order_id: order.order_id,
            account_id: order.account_id.clone(),
            answer: ListAnswer::Listed(entries.to_vec()),
            finished_at_ms: at,
            account_signal: None,
        })
        .unwrap();
    }

    /// R8-27: a list that sits exactly at the bound, found with every calendar selected and the
    /// record at revision 1, is applied again unchanged after the owner deselects every
    /// calendar and the revision gains a digit: the measure is the record's widest form, which
    /// neither change moves. The second list sets no problem and moves
    /// `calendars_listed_at_ms`. The Google account, its rows and the deselected record at
    /// revisions 2 to 10 are written by hand; the broker never makes those writes (the owner's
    /// `select_calendars` raises the revision by one per command).
    #[test]
    fn an_unchanged_list_at_the_bound_is_applied_after_the_owner_deselects() {
        let at = i64::try_from(T0).unwrap();
        let provider = provider_row();
        let fits = |entries: &[ListedCalendarEntry]| -> bool {
            let (account, rows) = seeded_account(entries, true, 1, at);
            match rebuild(&account, &provider, &rows, entries, at).unwrap() {
                Ok(rebuilt) => {
                    assert!(!rebuilt.changed, "the list is the record");
                    true
                }
                Err(ListProblem::TooLarge) => false,
                Err(other) => panic!("{other:?}"),
            }
        };
        // `spread(t)`: the four probes with `t` bytes more than one each, at most 200 each.
        let spread = |mut t: usize| -> [usize; 4] {
            let mut probes = [1_usize; 4];
            for probe in &mut probes {
                let grow = t.min(199);
                *probe += grow;
                t -= grow;
            }
            assert_eq!(t, 0, "the probes have room");
            probes
        };
        let mut full = 0;
        while fits(&bound_entries(full + 1, &[1; 4])) {
            full += 1;
        }
        // The largest `t` that fits, by halving: `fits` is false at one full calendar more.
        let (mut lo, mut hi) = (0_usize, 4 * 199);
        assert!(!fits(&bound_entries(full, &spread(hi))));
        while hi - lo > 1 {
            let mid = (lo + hi) / 2;
            if fits(&bound_entries(full, &spread(mid))) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let entries = bound_entries(full, &spread(lo));
        assert!(fits(&entries), "the list is at the bound");
        assert!(
            !fits(&bound_entries(full, &spread(lo + 1))),
            "one byte more is too large"
        );

        let dir = TempDir::new();
        let mut core = testing::open(&dir, google_isabelle(), T0);
        let (account, rows) = seeded_account(&entries, true, 1, at);
        let meta = core.meta("broker.seed", Actor::broker(), None, None);
        core.commit(meta, |tx, _| {
            tx.apply(Mutation::AccountPut { account })?;
            tx.apply(Mutation::ProviderAccountPut {
                row: provider.clone(),
            })?;
            for row in rows {
                tx.apply(Mutation::ProviderCalendarPut { row })?;
            }
            Ok(())
        })
        .unwrap();
        answer_list(&mut core, &entries, T0);
        let (_, first, _) = stored(&core);
        let first = first.unwrap();
        assert_eq!(first.last_list_problem, None);
        assert_eq!(first.calendars_listed_at_ms, Some(at));

        // The owner deselects every calendar, and the revision rises to 10.
        for revision in 2..=10 {
            let account = seeded_account(&entries, false, revision, at).0;
            let meta = core.meta("broker.seed", Actor::broker(), None, None);
            core.commit(meta, |tx, _| tx.apply(Mutation::AccountPut { account }))
                .unwrap();
        }

        let deselected = seeded_account(&entries, false, 10, at).0;
        let later = T0 + 60_000;
        answer_list(&mut core, &entries, later);
        let (record, second, _) = stored(&core);
        let second = second.unwrap();
        assert_eq!(second.last_list_problem, None, "no too_large");
        assert_eq!(
            second.calendars_listed_at_ms,
            Some(i64::try_from(later).unwrap())
        );
        assert_eq!(record, Some(deselected), "the record is unchanged");
    }

    /// D.9.2, D.11, R8-10: the design's figures. One list has at most 250 entries; one account
    /// takes at most 96 KiB (98,304 bytes) in canonical form, its record and its provider
    /// account entry together; a list leaves 2,048 bytes of that reserve for the account to grow
    /// without a list.
    #[test]
    fn the_bounds_of_an_account_are_the_design_figures() {
        assert_eq!(MAX_CALENDARS_PER_ACCOUNT, 250);
        assert_eq!(ACCOUNT_RESERVE_BYTES, 98_304);
        assert_eq!(ACCOUNT_RESERVE_BYTES, 96 * 1_024);
        assert_eq!(ACCOUNT_GROWTH_MARGIN_BYTES, 2_048);
    }

    /// R8-16: the wanted set joins no timer. With the Isabelle prover starting, a wanted list
    /// stays wanted through the pump, and neither the lists' next due time nor the core's names
    /// a time for it: the core's next due time is the one it had before the list was wanted.
    /// The Google account is written by hand; the broker never makes that write.
    #[test]
    fn a_wanted_list_names_no_due_time() {
        let dir = TempDir::new();
        let mut core = google_core_with(
            &dir,
            Attachments {
                prover: Some(ProverIdentity {
                    kind: ProverKind::Isabelle,
                    health: ProverStatus::Starting,
                }),
                provider: Some(ProviderKind::Google),
            },
        );
        let _ = core.take_outbox();
        core.pump().unwrap();
        let before = core.next_due_raw_ms();
        let account_id = Id::new(GOOGLE).unwrap();
        core.lists.want(account_id.clone(), core.now);
        core.pump().unwrap();
        assert!(list_proofs(&mut core).is_empty(), "the prover is starting");
        assert!(
            core.lists.wanted.contains_key(&account_id),
            "the list waits"
        );
        assert_eq!(
            core.lists.next_due_ms(&core.system_in_flight, core.now),
            None
        );
        assert_eq!(core.next_due_raw_ms(), before);
    }
}
