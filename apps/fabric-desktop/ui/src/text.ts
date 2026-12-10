// The words on the page: request states, operations, the facts of an approval card,
// activity lines and dates. Pure functions; nothing here touches the page.
import type {
  Account, AccountState, Action, Agent, AgentChannelProblem, AgentChannelState, AgentClient, Approval, Attempt, Authorization,
  CalendarAccess, CalendarRef, Change, ConnectProblem, DurationKind, EventField, EventTime, EventView, Grant, GrantEndReason, GrantTerm,
  Health, ListProblem, Notification, OwnerResolutionReason, ProofReport, ProverProblem, ProviderAccount, RecipientSet, ReleaseKind, ReleaseRecord, Request,
  RequestDetails, RequestState, Resolution, ResponseStatus, Revocation, Scope, SendUpdates, SystemActionKind, SystemProofReport, ToolName, UndecidedReason,
  Window as TimeWindow,
} from "../../../../contracts/desktop/v1/typescript/src/contract.ts";
import type { HostState } from "./host.ts";
import { ROW_NAME } from "./profiles.ts";

// Every state has a text; the Record type makes the compiler check that.
export const STATE_TEXT: Record<RequestState, string> = {
  received: "Received, checking",
  validating: "Received, checking",
  proving_classification: "Received, checking",
  allowed: "Allowed by your settings; Fabric checks it once more before it is done",
  pending_approval: "Waiting for your decision",
  blocked: "Blocked by a rule",
  undecided: "Not done: Fabric could not prove that it is allowed",
  approved: "You allowed it; Fabric checks it once more before it is done",
  denied: "You denied it",
  expired: "Not done: nobody decided in time",
  cancelled: "Cancelled",
  stale: "Not done: something changed after the request was made, so it is out of date",
  proving_fresh_permit: "Fabric checks it once more before it is done",
  queued: "Allowed; waiting to be sent to the calendar",
  dispatching: "Being sent to the calendar",
  applied: "Done: the calendar accepted it. Fabric has not confirmed it by reading it back yet",
  reconciled: "Done and confirmed",
  retry_wait: "The calendar did not take it; waiting to try again",
  outcome_unknown: "Not known whether the calendar took it",
  terminal_failure: "Failed",
  reconciling: "Fabric is asking the calendar whether it was done",
  absence_confirmed: "Not done, as far as Fabric saw: it read the calendar again and did not find the change",
  needs_owner_resolution: "Needs you to check the calendar: Fabric could not confirm that this was done as allowed",
  resolved_as_applied: "You told Fabric that this was done",
  resolved_as_absent: "You told Fabric that this was not done",
  completed: "Done",
};

// The states after which a request never changes (data/request-lifecycle.json; a test compares them).
export const TERMINAL: Record<RequestState, boolean> = {
  received: false, validating: false, proving_classification: false, allowed: false, pending_approval: false,
  blocked: true, undecided: true, approved: false, denied: true, expired: true, cancelled: true, stale: true,
  proving_fresh_permit: false, queued: false, dispatching: false, applied: false, reconciled: true,
  retry_wait: false, outcome_unknown: false, terminal_failure: true, reconciling: false, absence_confirmed: true,
  needs_owner_resolution: false, resolved_as_applied: true, resolved_as_absent: true,
  completed: true,
};

// Whether an approval the broker reports for a request in this state is its decision. A request
// that waits for a decision again, or that expired waiting, has none of this round. A stale request
// keeps the last decision, which may be on an earlier card than the one shown, so the page shows none.
export function approvalHolds(state: RequestState): boolean {
  return state !== "pending_approval" && state !== "expired" && state !== "stale";
}

// Some states need the tool to be worded truly. A calendar list and the release of a result end in
// completed and never go to the calendar; a read's applied or reconciled means Fabric holds the
// result, not that the agent has it.
const AVAILABILITY_DONE =
  "Done: Fabric looked up when you are free or busy. The agent gets what was found only through a separate request for the result, listed on its own";
const READ_DONE =
  "Done: Fabric read the events asked for. The agent gets what was read only through a separate request for the result, listed on its own";
const STATE_TEXT_BY_TOOL: Partial<Record<RequestState, Partial<Record<ToolName, string>>>> = {
  completed: {
    fabric_calendar_list: "Done: the list of your selected calendars was released to the agent",
    fabric_request_result: "Done: the result was released to the agent",
  },
  applied: { fabric_calendar_availability: AVAILABILITY_DONE, fabric_calendar_read: READ_DONE },
  reconciled: { fabric_calendar_availability: AVAILABILITY_DONE, fabric_calendar_read: READ_DONE },
  cancelled: {
    fabric_calendar_list: "Ended without releasing the list of your calendars to the agent",
    fabric_request_result: "Ended without releasing the result to the agent",
  },
  undecided: { fabric_request_result: "Not done: the result was not released to the agent" },
};

// The words for the state of a request of this tool.
export function stateText(state: RequestState, tool: ToolName): string {
  return STATE_TEXT_BY_TOOL[state]?.[tool] ?? STATE_TEXT[state];
}

export const CHECKING_STATES: readonly RequestState[] = ["received", "validating", "proving_classification"];

export const OPERATION: Record<ToolName, string> = {
  fabric_calendar_list: "See the names of your calendars",
  fabric_calendar_availability: "See when you are free or busy",
  fabric_calendar_read: "Read the details of events",
  fabric_calendar_propose_create: "Create an event",
  fabric_calendar_propose_update: "Change an event",
  fabric_calendar_propose_invitation: "Change who is invited to an event",
  fabric_calendar_propose_response: "Answer an invitation",
  fabric_calendar_propose_delete: "Delete an event",
  fabric_request_status: "Check how an earlier request went",
  fabric_request_result: "Read the result of an earlier request",
};

// What the owner is told after allowing a request, by the duration chosen.
export const ALLOWED_TEXT: Record<DurationKind, string> = {
  one_request: "You allowed this, for this one request.",
  session: "You allowed this. The permission lasts until this agent's current session ends.",
  until_revoked: "You allowed this. The permission lasts until you take it back.",
};

export const DURATION_TEXT: Record<DurationKind, string> = {
  one_request: "Only this request",
  session: "Until this agent's current session ends",
  until_revoked: "Until I take it back",
};

// The durations from shortest to longest, in the contract's order (a test compares them).
export const DURATIONS: readonly DurationKind[] = ["one_request", "session", "until_revoked"];

// Whether `kind` is at most `ceiling` in that order.
export function durationWithin(kind: DurationKind, ceiling: DurationKind): boolean {
  return DURATIONS.indexOf(kind) <= DURATIONS.indexOf(ceiling);
}

// The single line of a card that offers one duration.
export const DURATION_ONLY = "Only this request.";

// What a permission covers when it lasts longer than the request on the card. One sentence per
// tool; a tool without its own gets the general one.
const LASTING_COVERS: Partial<Record<ToolName, string>> = {
  fabric_calendar_propose_create: "This permission covers more than the request shown: every new event this agent creates in the calendar shown above, for as long as the permission lasts.",
};
const LASTING_COVERS_OTHER = "This permission covers more than the request shown: later requests of the same kind from this agent, for as long as the permission lasts.";

export function lastingCoversText(tool: ToolName): string {
  return LASTING_COVERS[tool] ?? LASTING_COVERS_OTHER;
}

// The lines of a calendar list's card under its durations (SR-7, SR-16), from the card's proposed
// duration and the selected one only: never from the profile or the permissions.
const LIST_ROW = ROW_NAME.list_and_availability;
export const LIST_NO_LIST = "Whatever you choose, this request gives the agent no list: its call was answered when this card opened. To get the list the agent must ask again.";
export const LIST_ONE_REQUEST = "Allowing only this request lets nothing through, and the permission ends with this request.";
export const LIST_ONLY_WHILE = `An agent gets the list only while your profile allows "${LIST_ROW}".`;
export const LIST_LASTING = `For as long as this permission lasts, and while your profile allows "${LIST_ROW}", this agent's later lists need no approval. Each list shows the calendars selected at that time, including calendars you select and accounts you connect later.`;

export function listCardLines(proposed: DurationKind, selected: DurationKind): string[] {
  const only = proposed === "one_request";
  if (only) return [LIST_NO_LIST, LIST_ONE_REQUEST, LIST_ONLY_WHILE];
  return [LIST_NO_LIST, selected === "one_request" ? LIST_ONE_REQUEST : LIST_LASTING];
}

// The general note about longer permissions under a card's durations; a calendar list's card has none.
export function durationNote(tool: ToolName): string | null {
  return tool === "fabric_calendar_list" ? null : DURATION_NOTE;
}

const NOTIFIED: Record<SendUpdates, string> = {
  all: "Everyone invited gets an email.",
  external_only: "Only guests outside your organization get an email.",
  none: "Nobody gets an email.",
};

const FIELD_TEXT: Record<EventField, string> = {
  time: "time", title: "title", location: "place", description: "description", attendees: "guests",
  organizer: "organizer", own_response: "your answer",
};

export const ACCOUNT_TEXT: Record<AccountState, string> = {
  awaiting_consent: "Waiting for you to finish the sign-in in your browser",
  connected: "Connected",
  consent_denied: "Not connected: access was refused at the sign-in",
  partial_grant: "Not connected: the sign-in gave less access than Fabric needs",
  cancelled: "Not connected: the sign-in did not finish",
  account_mismatch: "Not connected: the sign-in was with an account that cannot be used here",
  reauthentication_required: "Needs you to sign in again",
  disconnected: "Disconnected",
};

export const ACCESS_TEXT: Record<CalendarAccess, string> = {
  owner: "you own it",
  writer: "you can change its events",
  writer_without_private_access: "you can change its events, but you see private ones without their details",
  reader: "you can see its events",
  free_busy_reader: "you can see only when it is free or busy",
};

// Whether Fabric writes to a calendar of this access: only owner and writer (contract README,
// select_calendars). Only such a calendar can be the Agent Drafts calendar.
export function fabricWrites(access: CalendarAccess): boolean {
  return access === "owner" || access === "writer";
}

// The line of a calendar whose events the account may change and Fabric does not (today only
// writer_without_private_access), on the Status screen and under Accounts and calendars; null otherwise.
export const NO_WRITE_LINE = "Fabric does not change events in this calendar in this version.";
const ACCOUNT_MAY_CHANGE: ReadonlySet<CalendarAccess> = new Set(["owner", "writer", "writer_without_private_access"]);
export function accessLine(access: CalendarAccess): string | null {
  return ACCOUNT_MAY_CHANGE.has(access) && !fabricWrites(access) ? NO_WRITE_LINE : null;
}

// An account's heading: its address, or its id while the broker knows no address.
export function accountTitle(a: Pick<Account, "account_id" | "email">): string {
  return a.email ?? `Account ${a.account_id}`;
}

// The Status screen's line about connecting accounts: the text before the link, the link, the text after it.
export const ACCOUNTS_LINK_LINE = ["Accounts are connected, and their calendars chosen, under ", "Accounts and calendars", "."] as const;

export const PROVER_TEXT: Record<Health["prover"], string> = {
  ready: "Running",
  starting: "Starting",
  unavailable: "Not running",
};

// Why the rule checker is not running and what the owner can do, by the cause the broker names
// (contract README, section 7). The broker sends no cause when it does not know it.
export const PROVER_PROBLEM: Record<ProverProblem, string> = {
  not_configured: "This run has no rule checker. Nothing can be done about it in this run.",
  not_installed: "The rule checker is not installed on this computer. Run Fabric Calendar's installer for it, then quit Fabric Calendar and open it again.",
  failed_will_retry: "It could not start, or it stopped. The broker starts it again by itself, so you only need to wait.",
  failed: "It could not start, or it stopped, and the broker will not try again in this run. Quit Fabric Calendar and open it again.",
  wrong_rules: "The rules on this computer are not the ones this broker was built with. Install Fabric Calendar again.",
};
export const PROVER_PROBLEM_UNKNOWN = "The broker did not say why.";

// The same causes in a few words, for the activity line.
const PROVER_PROBLEM_SHORT: Record<ProverProblem, string> = {
  not_configured: "this run has none",
  not_installed: "it is not installed on this computer",
  failed_will_retry: "the broker starts it again",
  failed: "the broker will not start it again in this run",
  wrong_rules: "the rules on this computer are not this broker's",
};

export function proverProblemText(p: ProverProblem | null): string {
  return p === null ? PROVER_PROBLEM_UNKNOWN : PROVER_PROBLEM[p];
}

// What happens to an agent's requests while the rule checker is not ready. Worded for both kinds of
// run, which the health does not tell apart: an agent's new call that would make a request is refused
// and nothing is recorded; a test build that runs its built-in agent without a rule checker still lists
// the request, and it ends as not done.
export const PROVER_NOT_READY_REQUESTS =
  "A request that Fabric does not list was refused at once. One that is listed ends as not done if you allow it now.";
export const PROVER_STARTING_TEXT = `Until it is ready, nothing an agent asks for is done. ${PROVER_NOT_READY_REQUESTS}`;

export function proverUnavailableText(p: ProverProblem | null): string {
  return `${proverProblemText(p)} Fabric allows nothing it cannot prove, so nothing an agent asks for is done while the rule checker is not running. ${PROVER_NOT_READY_REQUESTS}`;
}

// Why no proof decided a request, as the broker recorded it (contract README, section 7). The broker
// also records failed when no permission authorizes the request or its release, or when what was read
// or the held result is too large or not held any more.
export const UNDECIDED_REASON: Record<UndecidedReason, string> = {
  prover_unavailable: "The rule checker was starting or not running.",
  out_of_time: "The rule checker did not finish within its time limit.",
  failed: "Fabric's check did not end in a decision it could act on. The rule checker did not decide, its report could not be used, or something the request needs was missing or too large.",
  provider_unreachable: "Fabric could not read the event from the calendar to check the request.",
};
export const UNDECIDED_REASON_UNKNOWN = "The broker did not record why.";

// What the broker did itself for a request, by a system proof's action.
export const SYSTEM_ACTION_TEXT: Record<SystemActionKind, string> = {
  refresh: "Fabric's own read of the event, to check the request against it",
  reconcile: "Fabric's own read of the event, to learn whether the change was made",
  list_calendars: "Fabric's own read of the account's list of calendars",
};

// Why the last attempt to connect an account did not finish.
export const CONNECT_PROBLEM_TEXT: Record<ConnectProblem, string> = {
  timed_out: "The sign-in was not finished in the browser in time.",
  superseded: "A newer sign-in replaced this one, or Fabric Calendar quit before it ended.",
  browser_not_opened: "Fabric could not open your browser for Google's sign-in, so the sign-in did not start.",
  google_error: "Google's sign-in ended with an error.",
  client_rejected: "Google does not accept Fabric Calendar as an app that may sign you in. Signing in again will not help until that is repaired.",
  network: "Google could not be reached to finish the sign-in. Check the connection to the internet.",
  identity_check_failed: "Fabric could not make sure which Google account signed in, so it kept nothing from this sign-in.",
  unexpected_scope: "Google gave Fabric more access than it asked for, so Fabric kept nothing from this sign-in. If that happens again, remove Fabric Calendar's access in your Google account and then sign in again.",
  no_refresh_token: "Google gave Fabric no way to stay connected, so Fabric kept nothing from this sign-in.",
  token_store: "Fabric could not keep the access in the Keychain, so it kept nothing from this sign-in.",
  already_an_account: "The Google account that signed in is in this list already, so it was not added again. Use its own entry to sign in again.",
};

// Why the broker's last list of an account's calendars failed.
export const LIST_PROBLEM_TEXT: Record<ListProblem, string> = {
  too_many_calendars: "This account has more calendars than Fabric can list.",
  too_large: "The list of this account's calendars is larger than Fabric can keep for one account.",
  rejected: "Google refused to give Fabric the list of this account's calendars.",
  unreachable: "Google could not be reached, or did not answer in time, when Fabric asked for this account's calendars.",
};

// Whether Fabric's access to an account was taken back at Google.
export const REVOCATION_TEXT: Record<Revocation, string> = {
  not_requested: "Fabric keeps no access to this account. Google was not asked to end the access on its side; you can remove Fabric Calendar's access in your Google account.",
  pending: "Fabric is asking Google to end its access to this account.",
  revoked: "Google confirmed that Fabric Calendar's access to this account has ended.",
  not_confirmed: "Google did not confirm that Fabric Calendar's access to this account has ended. Fabric keeps no access itself; you can remove Fabric Calendar's access in your Google account.",
};

// The two revocations that read otherwise in a run that is not set up for Google: such a run cannot
// ask Google, and the broker deletes its key only at its next start with Google.
export const REVOCATION_TEXT_WITHOUT_GOOGLE: Readonly<Record<"not_requested" | "pending", string>> = {
  not_requested: "No agent can use this account. If you disconnected it in a run that is not set up for Google, as this one is not, Fabric's key to the account stays stored on this Mac until Fabric Calendar next starts set up for Google, and is deleted then. Google was not asked to end the access on its side; you can remove Fabric Calendar's access in your Google account.",
  pending: "You asked for Google to end Fabric Calendar's access to this account. This run of Fabric Calendar is not set up for Google, so it cannot ask: Fabric asks Google the next time it starts set up for Google. Until then Fabric's key to the account may still be stored on this Mac. No agent can use the account. You can remove Fabric Calendar's access in your Google account now.",
};

// A revocation in words, for a run set up for Google or not.
export function revocationText(r: Revocation, google: boolean): string {
  return !google && (r === "not_requested" || r === "pending") ? REVOCATION_TEXT_WITHOUT_GOOGLE[r] : REVOCATION_TEXT[r];
}

// The permission a sign-in left out, by Google's name of the scope; another name is shown as Google gives it.
const SCOPE_WORDS: Readonly<Record<string, string>> = {
  "email": "your email address, which shows you which account is connected",
  "https://www.googleapis.com/auth/userinfo.email": "your email address, which shows you which account is connected",
  "https://www.googleapis.com/auth/calendar.calendarlist.readonly": "the list of your calendars",
  "https://www.googleapis.com/auth/calendar.freebusy": "when you are free or busy",
  "https://www.googleapis.com/auth/calendar.events": "the events of your calendars, to read and to change them",
};

export function scopeWords(name: string): string {
  const words = Object.hasOwn(SCOPE_WORDS, name) ? SCOPE_WORDS[name] : undefined;
  return words ?? `the permission Google calls ${name}`;
}

// The line of an account in partial_grant whose missing permission the broker names.
export function missingScopeText(name: string): string {
  return `The sign-in ended without a permission Fabric needs: ${scopeWords(name)}. Fabric kept nothing from this sign-in. Sign in again and leave every permission ticked.`;
}

// What the broker knows about an account's connection, for the activity line: the sentences that
// apply, joined with a space, or that none applies. The revocation is said only while the account is
// disconnected, as on the screen (connectionLines in accounts.ts), and in the words of this run: `google`
// says whether it is set up for Google.
export function providerAccountText(p: ProviderAccount, disconnected: boolean, google: boolean): string {
  const parts: string[] = [];
  if (p.last_connect_problem !== null) parts.push(CONNECT_PROBLEM_TEXT[p.last_connect_problem]);
  if (p.last_list_problem !== null) parts.push(LIST_PROBLEM_TEXT[p.last_list_problem]);
  if (p.missing_scope !== null) parts.push(missingScopeText(p.missing_scope));
  if (disconnected && p.revocation !== "not_requested") parts.push(revocationText(p.revocation, google));
  return parts.length === 0 ? "No problem is recorded." : parts.join(" ");
}

// Whether the attendees were notified of a change.
export const NOTIFICATION_TEXT: Record<Notification, string> = {
  sent: "The calendar accepted the change and was asked to send the emails with it.",
  not_requested: "No email was asked for with this change.",
  unknown: "Fabric does not know whether the calendar sent the emails about this change.",
};

// The state of the agent channel in health.
export const AGENT_CHANNEL_TEXT: Record<AgentChannelState, string> = {
  listening: "Programs of agents can connect",
  not_listening: "Programs of agents cannot connect in this run",
};
// The strip's item and the announcement while the channel is not listening with a named cause,
// and the announcement when it listens again after that.
export const CHANNEL_DOWN = "Programs of agents cannot connect.";
export const CHANNEL_UP = "Programs of agents can connect again.";

// Why the agent channel is not listening.
export const AGENT_CHANNEL_PROBLEM: Record<AgentChannelProblem, string> = {
  path_too_long: "The path of the file agents connect through is too long.",
  run_dir_unsafe: "The place for the file agents connect through is not a folder that only you can use, so Fabric Calendar does not use it.",
  run_dir_owner: "The folder of the file agents connect through belongs to another user of this computer.",
  stale_not_socket: "Something else is where the file agents connect through should be, and Fabric Calendar does not remove it.",
  socket_mode: "The file agents connect through could not be made private to you.",
  bind_failed: "The system did not let Fabric Calendar set up the file agents connect through.",
};

// Why the broker handed a request to the owner to resolve (contract README, section 7).
export const OWNER_RESOLUTION_REASON: Record<OwnerResolutionReason, string> = {
  applied_differs: "The calendar made the change, but the event it sent back differed from what you allowed.",
  event_changed: "When Fabric checked, the event had changed since you allowed this and did not match it.",
  event_gone: "When Fabric checked, the calendar showed the event as deleted or did not find it.",
  reads_failed: "Fabric tried to check with the calendar whether the change was made, and could not.",
  account_disconnected: "The account was disconnected before Fabric could check whether the change was made.",
};

// The kind of client the owner named when adding an agent.
export const AGENT_CLIENT_TEXT: Record<AgentClient, string> = {
  claude_desktop: "Claude Desktop",
  claude_code: "Claude Code",
  codex_desktop: "Codex desktop",
};

export const STORE_TEXT: Record<Health["store"], string> = {
  ready: "Open",
  locked: "Cannot be opened: another broker process holds it",
  keychain_refused: "Cannot be opened: macOS did not let the broker use the store key in the Keychain",
};

// What the owner is told when the broker cannot open its store, by the reason it gives.
export const STORE_PROBLEM: Record<Exclude<Health["store"], "ready">, string> = {
  locked: "The broker cannot open its store.",
  keychain_refused: "macOS did not let the broker use the store key in the Keychain.",
};

// The zone the page shows times in. The caller may fix it (tests do).
export function localZone(): string {
  return new Intl.DateTimeFormat().resolvedOptions().timeZone;
}

// A date and time in the local zone, with the zone named: "Friday, November 20, 2026 at 10:00 AM Central Standard Time".
export function formatInstant(text: string, zone: string = localZone()): string {
  const ms = Date.parse(text);
  if (Number.isNaN(ms)) return text;
  return new Intl.DateTimeFormat("en", {
    weekday: "long", year: "numeric", month: "long", day: "numeric", hour: "numeric", minute: "2-digit",
    timeZone: zone, timeZoneName: "long",
  }).format(ms);
}

// A time of day with seconds, in the local zone, with the zone named.
export function formatTimeOfDay(ms: number, zone: string = localZone()): string {
  return new Intl.DateTimeFormat("en", {
    hour: "numeric", minute: "2-digit", second: "2-digit", timeZone: zone, timeZoneName: "long",
  }).format(ms);
}

function formatEventTime(t: EventTime, zone: string): string {
  const shown = formatInstant(t.date_time, zone);
  return t.zone === zone ? shown : `${shown} (the event's own time zone is ${t.zone})`;
}

function formatWindow(w: TimeWindow, zone: string): string {
  return `From ${formatInstant(w.start, zone)} until ${formatInstant(w.end, zone)}`;
}

// What the page knows about agents and accounts, to name them in words.
export interface Names {
  readonly agents: ReadonlyMap<string, Agent>;
  readonly accounts: ReadonlyMap<string, Account>;
  readonly zone: string;
}

export function agentName(names: Names, agentId: string): string {
  return names.agents.get(agentId)?.registered_name ?? `An agent this app does not know (${agentId})`;
}

// The agent of a request. A removed agent's record stays, so its requests can still name it.
export function requestAgentName(names: Names, agentId: string): string {
  const name = agentName(names, agentId);
  return names.agents.get(agentId)?.enrollment === "removed" ? `${name} (removed)` : name;
}

// One line for a request under its agent: "<operation>: <the state's words>.".
export function requestStateLine(r: Request): string {
  return `${OPERATION[r.tool]}: ${stateText(r.status.state, r.tool)}.`;
}

// A request in a heading or an announcement: "<operation>, from <agent>".
export function requestTitle(names: Names, r: Request): string {
  return `${OPERATION[r.tool]}, from ${requestAgentName(names, r.agent_id)}`;
}

export function accountName(names: Names, accountId: string): string {
  return names.accounts.get(accountId)?.email ?? accountId;
}

export function calendarName(names: Names, ref: CalendarRef): string {
  const calendar = names.accounts.get(ref.account_id)?.calendars.find((c) => c.calendar_id === ref.calendar_id);
  return calendar === undefined ? ref.calendar_id : `${calendar.name} (${accountName(names, ref.account_id)})`;
}

// One line of the card's facts: a term and one or more values.
export interface Fact {
  readonly term: string;
  readonly values: readonly string[];
  readonly untrusted?: boolean;
}

const RESPONSE_TEXT: Record<ResponseStatus, string> = {
  needs_action: "has not answered", accepted: "accepted", declined: "declined", tentative: "maybe",
};

// The terms of an event's facts: as it is now, as it was before a change, as the calendar returned it.
interface EventTerms {
  readonly title: string;
  readonly starts: string;
  readonly ends: string;
  readonly dates: string;
  readonly place: string;
  readonly description: string;
  readonly guests: string;
}
const NOW_TERMS: EventTerms = {
  title: "Now: title", starts: "Now: starts", ends: "Now: ends", dates: "Now: dates", place: "Now: place", description: "Now: description",
  guests: "Guests now",
};
export const BEFORE_TERMS: EventTerms = {
  title: "Before: title", starts: "Before: starts", ends: "Before: ends", dates: "Before: dates", place: "Before: place",
  description: "Before: description", guests: "Guests before",
};
export const SEEN_TERMS: EventTerms = {
  title: "As Fabric saw it: title", starts: "As Fabric saw it: starts", ends: "As Fabric saw it: ends",
  dates: "As Fabric saw it: dates", place: "As Fabric saw it: place", description: "As Fabric saw it: description",
  guests: "Guests as Fabric saw them",
};

// The broker sends the event as it saw it at its last read before a check of the request, whatever
// the request's end (ruling R5-47). The words are "now" while the request waits for a decision, and
// "before" only where the request's change is or may be in the calendar. In every other state no
// change followed or none was sent yet, so the words say only that Fabric saw the event so.
export type EventMoment = "now" | "before" | "seen";
export const EVENT_MOMENT: Record<RequestState, EventMoment> = {
  received: "seen", validating: "seen", proving_classification: "seen", allowed: "seen", pending_approval: "now",
  blocked: "seen", undecided: "seen", approved: "seen", denied: "seen", expired: "seen", cancelled: "seen", stale: "seen",
  proving_fresh_permit: "seen", queued: "seen", dispatching: "before", applied: "before", reconciled: "before",
  retry_wait: "seen", outcome_unknown: "before", terminal_failure: "seen", reconciling: "before", absence_confirmed: "seen",
  needs_owner_resolution: "before", resolved_as_applied: "before", resolved_as_absent: "seen",
  completed: "seen",
};
const MOMENT_TERMS: Record<EventMoment, EventTerms> = { now: NOW_TERMS, before: BEFORE_TERMS, seen: SEEN_TERMS };
const MOMENT_NOT_SENT: Record<EventMoment, string> = {
  now: "The event as it is now", before: "The event as it was before the change", seen: "The event as Fabric saw it",
};
export const RETURNED_TERMS: EventTerms = {
  title: "Title", starts: "Starts", ends: "Ends", dates: "Dates", place: "Place", description: "Description", guests: "Guests",
};

// An event's facts, under the given terms ("Now: title", …, "Guests now" and so on). A field the
// broker did not read is null and left out.
function eventFacts(e: EventView, zone: string, terms: EventTerms): Fact[] {
  const facts: Fact[] = [];
  const add = (term: string, ...values: string[]): void => void facts.push({ term, values });
  if (e.title !== null) add(terms.title, e.title === "" ? "No title" : e.title);
  if (e.time?.kind === "timed") {
    add(terms.starts, formatEventTime(e.time.start, zone));
    add(terms.ends, formatEventTime(e.time.end, zone));
  } else if (e.time?.kind === "all_day") {
    add(terms.dates, `All day, from ${e.time.start_date} until ${e.time.end_date}`);
  }
  if (e.location !== null) add(terms.place, e.location === "" ? "None" : e.location);
  if (e.description !== null) add(terms.description, e.description === "" ? "None" : e.description);
  if (e.attendees !== null) {
    add(terms.guests, ...(e.attendees.length === 0 ? ["Nobody"] : e.attendees.map((a) => `${a.email} (${RESPONSE_TEXT[a.response]})`)));
  }
  return facts;
}

// The tools whose request names an event that exists in the calendar.
const NAMES_EVENT: ReadonlySet<Action["tool"]> = new Set([
  "fabric_calendar_propose_update", "fabric_calendar_propose_invitation", "fabric_calendar_propose_response",
  "fabric_calendar_propose_delete",
]);

// `moment` chooses the words for the event the broker sent: as it is now, as it was before the
// change, or as Fabric saw it.
function actionFacts(action: Action, before: EventView | null, names: Names, moment: EventMoment): Fact[] {
  const a = action.arguments;
  const z = names.zone;
  const facts: Fact[] = [];
  const add = (term: string, ...values: string[]): void => void facts.push({ term, values });
  if ("account_id" in a) add("Account", accountName(names, a.account_id));
  if ("calendar_id" in a) add("Calendar", calendarName(names, { account_id: a.account_id, calendar_id: a.calendar_id }));
  if ("calendar_ids" in a) add("Calendars", ...a.calendar_ids.map((id) => calendarName(names, { account_id: a.account_id, calendar_id: id })));
  if (before !== null) facts.push(...eventFacts(before, z, MOMENT_TERMS[moment]));
  else if (NAMES_EVENT.has(action.tool)) {
    add(MOMENT_NOT_SENT[moment], "The broker did not send it. Only the event's id is shown.");
  }
  switch (action.tool) {
    case "fabric_calendar_availability":
      add("Time span", formatWindow(action.arguments.window, z));
      break;
    case "fabric_calendar_read":
      add("Time span", formatWindow(action.arguments.window, z));
      add("What it reads", action.arguments.fields.map((f) => FIELD_TEXT[f]).join(", "));
      break;
    case "fabric_calendar_propose_create": {
      const e = action.arguments.event;
      add("Title", e.title);
      add("Starts", formatEventTime(e.start, z));
      add("Ends", formatEventTime(e.end, z));
      add("Place", e.location ?? "None");
      add("Description", e.description ?? "None");
      break;
    }
    case "fabric_calendar_propose_update": {
      const c = action.arguments.changes;
      add("Event", action.arguments.event.event_id);
      if (Object.values(c).every((v) => v === null)) add("What changes", "Nothing: the request names no new value.");
      if (c.title !== null) add("New title", c.title);
      if (c.start !== null) add("New start", formatEventTime(c.start, z));
      if (c.end !== null) add("New end", formatEventTime(c.end, z));
      if (c.location !== null) add("New place", c.location === "" ? "Removed" : c.location);
      if (c.description !== null) add("New description", c.description === "" ? "Removed" : c.description);
      break;
    }
    case "fabric_calendar_propose_invitation":
      add("Event", action.arguments.event.event_id);
      add("Guests after the change", ...(action.arguments.attendees.length === 0 ? ["Nobody"] : action.arguments.attendees));
      break;
    case "fabric_calendar_propose_response": {
      const t = action.arguments.target;
      add("Event", t.kind === "event" ? t.event.event_id : `One occurrence of ${t.occurrence.instance_id}`);
      if (t.kind === "occurrence") add("Which occurrence", `The one planned for ${formatEventTime(t.occurrence.original_start_time, z)}`);
      add("Answer", action.arguments.response === "accepted" ? "Accept" : "Decline");
      break;
    }
    case "fabric_calendar_propose_delete":
      add("Event", action.arguments.event.event_id);
      break;
    case "fabric_request_result":
      add("Earlier request", action.arguments.request_id);
      break;
    case "fabric_calendar_list":
      break;
  }
  return facts;
}

function notified(action: Action): string {
  if ("send_updates" in action.arguments) return NOTIFIED[action.arguments.send_updates];
  return action.tool === "fabric_calendar_propose_create" ? "Nobody: a new event has no guests." : "Nobody: this only reads.";
}

// Where an agent's data goes, in words.
export function destinationText(agent: Agent | undefined): string {
  if (agent === undefined) return "Not known";
  return agent.destination.kind === "local" ? `Stays on this computer: ${agent.destination.endpoint}`
    : `Leaves this computer: ${agent.destination.processor}`;
}

export const LIST_SEES_TERM = "What the agent would see";
export const LIST_SEES = "Your selected calendars: their names, their accounts and whether you can write to them. No events.";

// The facts of an approval card, in reading order up to "who is notified". A calendar list's card
// also says what the agent would see and which calendars, before who is notified. `state` is the
// request's state now, which can be newer than the details record: a closed card keeps the record
// read while the request waited.
export function cardFacts(details: RequestDetails, names: Names, state: RequestState): Fact[] {
  const asked = askedFacts(details, names, state);
  if (details.request.tool === "fabric_calendar_list" && details.card !== null) {
    const at = asked.findIndex((f) => f.term === "Who is notified");
    asked.splice(at < 0 ? asked.length : at, 0, { term: LIST_SEES_TERM, values: [LIST_SEES] },
      calendarsFact(details.card.scope, names, CARD_ALL_SELECTED));
  }
  return [
    { term: "Who asks", values: [requestAgentName(names, details.request.agent_id)] },
    { term: "Where its data goes", values: [destinationText(names.agents.get(details.request.agent_id))] },
    ...asked,
  ];
}

// What was asked: the agent's words (untrusted), the operation, the event the broker sent (its words
// chosen by the request's state, see EVENT_MOMENT) and the change, the warnings and who is notified.
// `state` is the request's state now, which can be newer than the details record: a closed card
// keeps the record read while the request waited.
export function askedFacts(details: RequestDetails, names: Names, state: RequestState): Fact[] {
  const facts: Fact[] = [];
  const action = details.private?.action;
  if (action === undefined) {
    facts.push({ term: "What it wants to do", values: [OPERATION[details.request.tool]] });
    facts.push({ term: "Details", values: ["The broker did not send the details of this request."] });
    return facts;
  }
  if ("task" in action.arguments) {
    facts.push({ term: "In the agent's own words (not checked by Fabric)", values: [action.arguments.task], untrusted: true });
  }
  facts.push({ term: "What it wants to do", values: [OPERATION[action.tool]] });
  facts.push(...actionFacts(action, details.private?.before ?? null, names, EVENT_MOMENT[state]));
  for (const w of details.private?.warnings ?? []) facts.push({ term: "Warning", values: [w.explanation] });
  facts.push({ term: "Who is notified", values: [notified(action)] });
  return facts;
}

// ---- Review: request states, details, proofs, permissions and agents ----

// What the owner can do today for a request whose outcome Fabric does not know (plan S05).
export const OWNER_CAN_DO: Partial<Record<RequestState, string>> = {
  outcome_unknown: "Look in your calendar to see whether the change is there. Fabric keeps asking the calendar; if it cannot settle it, it asks you.",
  needs_owner_resolution: "Look in your calendar, then say in the details below what you found.",
};

// ---- Resolving an outcome by hand (SR-18) ----

export const WHY_ASKED_TERM = "Why Fabric asked you";
export const OWNER_RESOLUTION_REASON_UNKNOWN = "The broker did not record why.";
export const ALLOWED_HEADING = "What was allowed";
export const RETURNED_HEADING = "What the calendar returned";
export const RETURNED_MISSING = "Fabric did not keep the event the calendar returned, so it cannot be shown here.";
export const RESOLVE_NOTE = "Your answer records what you saw in the calendar. Fabric sends nothing to the calendar and does not try again. The agent gets no result for this request either way. The answer cannot be changed afterwards.";
export const RESOLVE_ONLY_APPLIED = "The calendar made this change, so this is the only answer.";
export const RESOLVE_QUESTION = "Record this answer? It cannot be changed afterwards.";
export const RESOLVE_CONFIRM = "Record it";
export const RESOLVE_BACK = "Go back";
export const RESOLVE_DONE = "Your answer was recorded.";
export const RESOLVE_STALE = "This request changed just now, so nothing was recorded. It was read again.";
export const RESOLVE_NOT_KNOWN = "It is not known whether your answer was recorded. Recording it again is safe.";
export const RESOLVE_REFUSED = "The broker did not record your answer:";
export const resolveAnswer = (label: string): string => `Your answer: ${label}.`;

// The tools that change the calendar, whose outcome the owner may be asked to settle.
export type ChangeTool = Extract<ToolName, `fabric_calendar_propose_${string}`>;

// The two answers, by tool: the change is in the calendar (`applied`) or it is not (`absent`).
export const RESOLUTION_TEXT: Record<ChangeTool, Record<Resolution, string>> = {
  fabric_calendar_propose_create: { applied: "The event is in the calendar", absent: "The event is not in the calendar" },
  fabric_calendar_propose_update: { applied: "The change is in the calendar", absent: "The change is not in the calendar" },
  fabric_calendar_propose_invitation: { applied: "The change of who is invited is in the calendar", absent: "It is not in the calendar" },
  fabric_calendar_propose_response: { applied: "The answer is in the calendar", absent: "The answer is not in the calendar" },
  fabric_calendar_propose_delete: { applied: "The event is gone from the calendar", absent: "The event is still in the calendar" },
};

export function isChangeTool(tool: ToolName): tool is ChangeTool {
  return tool in RESOLUTION_TEXT;
}

// The tools whose "before" belongs to what was allowed: the change was made to that event.
const ALLOWED_WITH_BEFORE: ReadonlySet<ToolName> = new Set([
  "fabric_calendar_propose_update", "fabric_calendar_propose_invitation", "fabric_calendar_propose_response",
]);

// What was allowed beside what the calendar returned, for the reason applied_differs. Null when the
// reason is another or the details were read redacted. `returned` is null when Fabric kept no event.
export function comparisonFacts(details: RequestDetails, names: Names): { readonly allowed: Fact[]; readonly returned: Fact[] | null } | null {
  const p = details.private;
  if (details.owner_resolution_reason !== "applied_differs" || p === null) return null;
  const before = ALLOWED_WITH_BEFORE.has(p.action.tool) ? p.before : null;
  return {
    allowed: [{ term: "What it wants to do", values: [OPERATION[p.action.tool]] }, ...actionFacts(p.action, before, names, "before")],
    returned: p.after === null ? null : eventFacts(p.after, names.zone, RETURNED_TERMS),
  };
}

// ---- Releases of a result to the agent (SR-10) ----

export const RELEASES_HEADING = "Released to the agent";
export const RELEASE_TEXT: Record<ReleaseKind, string> = {
  calendars: "The list of calendars",
  availability: "When you are free or busy",
  events: "The events that were read",
  effect: "How the change went",
};
export const NO_RELEASE = "No release of this result is recorded.";
// After NO_RELEASE for a read.
export const READ_RESULT_KEPT = "Fabric keeps what a read found for the agent for at most 24 hours and deletes it once it is released.";
export const MORE_RELEASES = "Older releases are not shown.";

export function releaseLine(r: ReleaseRecord, zone: string): string {
  return `${RELEASE_TEXT[r.kind]}: released at ${formatInstant(r.released_at, zone)}, asked for by request ${r.request_id}`;
}

// ---- What the broker did itself for a request, and the emails about a change (P2-5, P2-10) ----

// The fact that says whether the emails about an applied change are known to be sent.
export const NOTIFICATION_TERM = "Emails about this change";

// A system proof has no "Show the proof": the record carries its outcome, and get_proof is not for it.
export const SYSTEM_PROOFS_HEADING = "Fabric's own reads for this request";
export const MORE_SYSTEM_PROOFS = "Older reads are not shown.";
export const SYSTEM_PROOF_OUTCOME: Record<SystemProofReport["outcome"], string> = {
  permit: "the rules allowed it",
  need_approval: "the rules did not allow it without an approval, so Fabric did not do it",
  block: "the rules did not allow it, so Fabric did not do it",
  undecided: "the rule checker did not decide, so Fabric did not do it",
};
export const SYSTEM_PROOF_PROVER: Record<SystemProofReport["prover_kind"], string> = {
  isabelle: "the rule checker",
  synthetic: "a test build's stand-in for the rule checker",
};

export function systemProofLine(p: SystemProofReport, names: Names): string {
  const a = p.action;
  const where = a.calendar_id === null ? "" : `, in ${calendarName(names, { account_id: a.account_id, calendar_id: a.calendar_id })}`;
  return `${SYSTEM_ACTION_TEXT[a.kind]}${where}: ${SYSTEM_PROOF_OUTCOME[p.outcome]}. `
    + `Checked by ${SYSTEM_PROOF_PROVER[p.prover_kind]} on ${formatInstant(p.recorded_at, names.zone)}; proof ${p.proof_id}.`;
}

export const SESSION_UNAVAILABLE = "This agent is not connected now, so there is no session to tie the permission to.";
export const DURATION_NOTE = "Fabric offers a longer permission only where it would also serve later requests. Elsewhere it offers only this request.";
export const ENDED_REQUESTS_NOTE = "Requests that ended before this window opened are not listed; this build has no way to ask the broker for them.";
export const REVOKE_NOTE = "Taking a permission back stops calls that have not been sent yet. It cannot undo what the calendar already accepted, and a call already on its way may still arrive.";
export const PAUSE_NOTE = "A paused agent can do nothing. Resuming does not bring back a permission you took back or one that ended with an earlier session.";
export const NO_PROOF = "The broker has no proof report under this id.";
// Beside every session permission and the session choice of a card.
export const SESSION_NOTE = "A session ends when the agent's program closes or quits, when 30 minutes pass without a call, when Fabric Calendar quits or restarts, when another copy of the program connects as this agent, or when the agent is removed. Until then the permission covers every chat in that program.";
// The Review screen's line about the Agents screen: the text before the link, the link, the text after it.
export const AGENTS_LINK_LINE = ["Each agent, its Pause control and the permissions you gave it are under ", "Agents", "."] as const;
export const NO_APPROVED_AGENT = "No agent is approved.";

export const GRANT_END_TEXT: Record<GrantEndReason, string> = {
  // The broker gives this reason whether or not the request was carried out (CD-W04 design, CCR-8).
  consumed: "The one request it was given for has ended.",
  revoked_by_owner: "You took it back.",
  account_disconnected: "The Google account was disconnected.",
  authority_reduced: "Something it depended on changed, for example a group it names gained someone, so it no longer holds.",
  agent_removed: "The agent was removed.",
  session_disconnected: "The agent's session ended: the agent disconnected, or another copy of its program connected in its place.",
  session_idle_timeout: "The agent's session ended after a long time without activity.",
  app_quit: "The agent's session ended because the app was quit.",
  broker_restart: "The agent's session ended because the broker restarted.",
  result_expired: "The result of the request it was given for was not released to the agent within 24 hours, and Fabric deleted it.",
};

// A read's one-request permission stays in force after the read ended, while Fabric holds its result,
// and ends consumed when the result is released or the read ended without one.
export function isReadOneRequest(g: Grant): boolean {
  return g.term.kind === "one_request" && g.tools.some((t) => t === "fabric_calendar_availability" || t === "fabric_calendar_read");
}

export const READ_GRANT_HELD = "If that request reads something, the permission stays in force until the result is released to the agent, for at most 24 hours";
export const READ_GRANT_TAKEN_BACK = "If you take it back before then, the agent gets the result only if another of its permissions covers it";
export const READ_GRANT_CONSUMED = "The one request it was given for has ended. Fabric holds no result of it for the agent.";

// Why a permission that has ended ended.
export function grantEndText(g: Grant): string {
  const reason = g.ended?.reason ?? "consumed";
  return reason === "consumed" && isReadOneRequest(g) ? READ_GRANT_CONSUMED : GRANT_END_TEXT[reason];
}

// How long a permission lasts. A read's one-request permission in force says how its result keeps it.
export function termValues(g: Grant, agent: string): string[] {
  const term = termText(g.term, agent);
  return g.ended === null && isReadOneRequest(g) ? [term, READ_GRANT_HELD, READ_GRANT_TAKEN_BACK] : [term];
}

export function termText(term: GrantTerm, agent: string): string {
  const words: { readonly [K in GrantTerm["kind"]]: string } = {
    one_request: "Only the one request it was given for",
    session: `Until ${agent}'s session ends`,
    until_revoked: "Until you take it back. It has no end date.",
  };
  return words[term.kind];
}

export const PROOF_PURPOSE: Record<ProofReport["purpose"], string> = {
  classification: "Deciding whether the request is allowed, needs your approval or is blocked",
  fresh_permit: "The check just before carrying it out",
};

export const PROOF_OUTCOME: Record<ProofReport["outcome"], string> = {
  permit: "Allowed",
  need_approval: "Needs your approval",
  block: "Blocked",
  undecided: "Not decided",
};

export const VERDICT_TEXT: Record<ProofReport["rule_verdicts"][number]["verdict"], string> = {
  holds: "holds",
  fails: "fails",
  undecided: "not decided",
};

export const ATTEMPT_TEXT: Record<NonNullable<Attempt["outcome"]>, string> = {
  applied: "The calendar accepted it",
  transient_failure: "The calendar did not take it; Fabric tried again",
  terminal_failure: "Failed; Fabric does not try again",
  outcome_unknown: "Not known whether the calendar took it",
};

// A proof report: what it was for, the outcome, the failing rule, every verdict (failing first), and
// what it was checked with. A rule's name is shown as the broker gives it.
export function proofFacts(p: ProofReport, zone: string): Fact[] {
  const order = { fails: 0, undecided: 1, holds: 1 } as const;
  const verdicts = [...p.rule_verdicts].sort((a, b) => order[a.verdict] - order[b.verdict]);
  return [
    { term: "What it was for", values: [PROOF_PURPOSE[p.purpose]] },
    { term: "Outcome", values: [PROOF_OUTCOME[p.outcome]] },
    { term: "Failing rule", values: [p.failing_rule ?? "None"] },
    { term: "Rules", values: verdicts.length === 0 ? ["The check gave no verdict on any rule."] : verdicts.map((v) => `${v.rule}: ${VERDICT_TEXT[v.verdict]}`) },
    { term: "Isabelle version", values: [p.isabelle_version] },
    { term: "Theory hash", values: [p.theory_hash] },
    { term: "Context digest", values: [p.context_digest] },
    { term: "Action digest", values: [p.action_digest] },
    { term: "Started", values: [formatInstant(p.started_at, zone)] },
    { term: "Took", values: [`${p.elapsed_ms} ms`] },
  ];
}

// A scope's calendars by name. A scope that names none covers every selected calendar; each place
// that shows one says so in its own words (`none`), or shows no value when it gives none.
export function calendarsFact(scope: Scope, names: Names, none: string | null = null): Fact {
  const values = scope.calendars.map((c) => calendarName(names, c));
  return { term: "Calendars", values: values.length === 0 && none !== null ? [none] : values };
}

// A scope in words: calendars by name, the dates, the fields, the guests or the groups by name, who
// is notified. A member that is null is left out: it covers nothing. `none`: as in calendarsFact.
export function scopeFacts(scope: Scope, names: Names, groups: ReadonlyMap<string, RecipientSet>, none: string | null = null): Fact[] {
  const facts: Fact[] = [calendarsFact(scope, names, none)];
  if (scope.window !== null) facts.push({ term: "Dates", values: [formatWindow(scope.window, names.zone)] });
  if (scope.fields !== null) facts.push({ term: "What it may read", values: [scope.fields.map((f) => FIELD_TEXT[f]).join(", ")] });
  const r = scope.recipients;
  if (r?.kind === "exact") facts.push({ term: "Guests", values: r.addresses.length === 0 ? ["Nobody"] : [...r.addresses] });
  if (r?.kind === "recipient_sets") {
    facts.push({
      term: "Groups",
      values: r.recipient_set_ids.map((id) => groups.get(id)?.definition.name ?? `A group this app does not know (${id})`),
    });
  }
  if (scope.send_updates !== null) facts.push({ term: "Who is notified", values: [NOTIFIED[scope.send_updates]] });
  return facts;
}

export function approvalFacts(a: Approval, names: Names, groups: ReadonlyMap<string, RecipientSet>): Fact[] {
  const facts: Fact[] = [
    { term: "Decision", values: [a.decision === "approve" ? "You allowed it" : "You denied it"] },
    { term: "Decided", values: [formatInstant(a.decided_at, names.zone)] },
  ];
  if (a.decision === "approve") {
    facts.push({ term: "How long it lasts", values: [DURATION_TEXT[a.duration.kind]] });
    // A scope that names no calendar: as on the card for one request, with later ones for a lasting permission.
    const none = a.duration.kind === "one_request" ? CARD_ALL_SELECTED : ALL_SELECTED_CALENDARS;
    facts.push(...scopeFacts(a.scope, names, groups, none).map((f) => ({ ...f, term: `Approved: ${f.term.toLowerCase()}` })));
    facts.push({ term: "Permission it created", values: [a.grant_id] });
  }
  facts.push({ term: "Approval digest", values: [a.approval_digest] });
  return facts;
}

export function authorizationFacts(a: Authorization, zone: string): Fact[] {
  return [
    { term: "Issued", values: [formatInstant(a.issued_at, zone)] },
    { term: "Expires", values: [formatInstant(a.expires_at, zone)] },
    { term: "Used", values: [a.consumed_at === null ? "Not used" : formatInstant(a.consumed_at, zone)] },
  ];
}

export function attemptFacts(a: Attempt, zone: string): Fact[] {
  return [
    { term: "Started", values: [formatInstant(a.started_at, zone)] },
    { term: "Finished", values: [a.finished_at === null ? "Not finished" : formatInstant(a.finished_at, zone)] },
    { term: "Result", values: [a.outcome === null ? "Not known yet" : ATTEMPT_TEXT[a.outcome]] },
  ];
}

const TERM_HEADING: Record<GrantTerm["kind"], string> = {
  one_request: "for one request",
  session: "until this agent's current session ends",
  until_revoked: "until you take it back",
};

// The heading of a permission under its agent: "<operations>, <how long it lasts>".
export function grantTitle(g: Grant): string {
  return `${g.tools.map((t) => OPERATION[t]).join("; ")}, ${TERM_HEADING[g.term.kind]}`;
}

export const ALL_SELECTED_CALENDARS = "Every calendar you have selected, also those you select later";
// The same scope on a calendar list's card.
export const CARD_ALL_SELECTED = "Every calendar you have selected";
export const GIVEN_AT_APPROVAL = "When you approved this agent";
export const GIVEN_BY_TEST_BUILD = "By this test build, to its built-in agent";

// How a permission came to be.
export type GrantSource =
  | { readonly kind: "request"; readonly title: string } // given for a request; `title` is what "Given for request" shows
  | { readonly kind: "approval" } // given when the owner approved the agent
  | { readonly kind: "test_build" }; // given by a test build to its built-in agent

// A permission: the agent's purpose (untrusted; left out when empty), the operations, the scope, how
// long it lasts, when and under which profile it was given, the request it came from, and when and
// why it ended.
export function grantFacts(g: Grant, names: Names, groups: ReadonlyMap<string, RecipientSet>, profile: string, source: GrantSource): Fact[] {
  const over = g.ended !== null;
  const given = formatInstant(g.created_at, names.zone);
  // A scope that names no calendar covers the calendar list's every selected calendar.
  const scope = scopeFacts(g.scope, names, groups, ALL_SELECTED_CALENDARS);
  const facts: Fact[] = [
    ...(g.purpose === "" ? [] : [{ term: "Its purpose, in the agent's own words (not checked by Fabric)", values: [g.purpose], untrusted: true }]),
    { term: over ? "What it allowed" : "What it may do", values: g.tools.map((t) => OPERATION[t]) },
    ...scope,
    { term: over ? "How long it was given for" : "How long it lasts", values: termValues(g, agentName(names, g.agent_id)) },
    // A permission given with the agent names no request: when it was given and how, under one term.
    { term: "Given", values: source.kind === "approval" ? [given, GIVEN_AT_APPROVAL] : source.kind === "test_build" ? [given, GIVEN_BY_TEST_BUILD] : [given] },
    { term: "Given under", values: [`${profile}, version ${g.policy.version}`] },
    ...(source.kind === "request" ? [{ term: "Given for request", values: [source.title] }] : []),
  ];
  if (g.ended !== null) facts.push({ term: "Ended", values: [`${formatInstant(g.ended.at, names.zone)}. ${grantEndText(g)}`] });
  return facts;
}

// The broker sends no notice when an agent calls, so an agent's last call is as the page last read it.
export const LAST_CALL_NOTE = "As this page last read it. It reads again when you open this screen.";

// What an agent is: where its data goes, connected or not, its last call, paused or not.
export function agentFacts(a: Agent, zone: string): Fact[] {
  const lastCall = a.last_tool_call_at === null ? "None since the broker started" : formatInstant(a.last_tool_call_at, zone);
  return [
    { term: "Where its data goes", values: [destinationText(a)] },
    { term: "Connected", values: [a.session === null ? "Not connected" : `Since ${formatInstant(a.session.started_at, zone)}`] },
    { term: "Last call", values: a.enrollment === "removed" ? [lastCall] : [lastCall, LAST_CALL_NOTE] },
    { term: "Paused", values: [a.paused ? "Yes: it can do nothing until you resume it" : "No"] },
  ];
}

// One line of the Activity list for a change. `google` says whether this run is set up for Google.
export function changeText(change: Change, names: Names, google: boolean): string {
  switch (change.kind) {
    case "account": return `Account ${change.account.email ?? change.account.account_id}: ${ACCOUNT_TEXT[change.account.state]}`;
    case "provider_account": {
      const p = change.provider_account;
      const disconnected = names.accounts.get(p.account_id)?.state === "disconnected";
      return `Account ${accountName(names, p.account_id)}, its connection: ${providerAccountText(p, disconnected, google).replace(/\.$/, "")}`;
    }
    case "agent": return `Agent ${change.agent.registered_name}${change.agent.paused ? " (paused)" : ""}`;
    case "profiles": return "Your permission profiles changed";
    case "recipient_set": return `Group ${change.recipient_set.definition.name} changed`;
    case "recipient_set_deleted": return "A group was deleted";
    case "preferences": return "Your calendar preferences changed";
    case "request": {
      const r = change.request;
      const rule = r.status.state === "blocked" ? ` (rule ${r.status.denial.rule})` : "";
      return `${requestTitle(names, r)}: ${stateText(r.status.state, r.tool)}${rule}`;
    }
    case "grant": return change.grant.ended === null
      ? `Permission given to ${agentName(names, change.grant.agent_id)}`
      : `Permission of ${agentName(names, change.grant.agent_id)} ended`;
    case "health": {
      const h = change.health;
      const cause = h.prover === "unavailable" && h.prover_problem !== null ? `, ${PROVER_PROBLEM_SHORT[h.prover_problem]}` : "";
      const channel = h.agent_channel_problem === null ? "" : `. ${AGENT_CHANNEL_PROBLEM[h.agent_channel_problem].replace(/\.$/, "")}`;
      return `Rule checker: ${PROVER_TEXT[h.prover]}${cause}. Store: ${STORE_TEXT[h.store]}. ${AGENT_CHANNEL_TEXT[h.agent_channel]}${channel}`;
    }
    case "snapshot_required": return "The broker asked this app to read everything again";
  }
}

// The banner for a state in which the broker is not running. Null when there is no banner.
export function bannerText(state: HostState | null): { readonly title: string; readonly text: string } | null {
  if (state === null || state.name === "connected") return null;
  if (state.name === "conflict") {
    return {
      title: "Fabric Calendar is already open.",
      text: "Another copy of the app is running and uses the broker. Use that window, or quit it and open this one again.",
    };
  }
  if (state.name === "configuration_error") {
    return {
      title: "Fabric Calendar is not installed correctly.",
      text: "The app found a problem before it started the broker, so nothing was started. If you started the app with settings of your own, as for a test run, correct them and start it again. Otherwise installing the app again may fix it.",
    };
  }
  const titles = {
    exited: "The broker stopped.",
    protocol_violation: "The broker sent something this app could not read, so the app stopped it.",
    stopped: "The broker was stopped.",
    start_failed: "The broker could not be started.",
  } as const satisfies Record<typeof state.reason, string>;
  return {
    title: titles[state.reason],
    text: "Nothing can be decided while the broker is stopped. Your choices on open requests are kept. Requests are read again after the restart.",
  };
}
