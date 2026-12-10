// The connection of an account to Google on the Accounts and calendars screen, without the DOM
// (SR-14, D.8.1, D.8.2, D.8.7, D.9.2, D.9.5): what the broker knows about it, connecting a new
// account, signing in again, listing the calendars again and disconnecting. The page decides
// nothing here: an account comes only from the broker's notice, never from a command's answer, and
// the page infers no reconnect and shows no number of seconds. An account without a provider account
// is not connected through Google (a test build's built-in account): it gets no control.
// These words name Google by design; none of them is shown for an account without a provider account.
import type { Account, AccountState, ListProblem, ProviderAccount } from "../../../../contracts/desktop/v1/typescript/src/contract.ts";
import { Commands } from "./commands.ts";
import type { Model } from "./model.ts";
import { googleAttached, listing } from "./status.ts";
import type { Listing } from "./status.ts";
import { CONNECT_PROBLEM_TEXT, LIST_PROBLEM_TEXT, accountTitle, formatInstant, missingScopeText, revocationText } from "./text.ts";

// ---- The lines of an account's connection ----

export const AWAITING_LINE = "Fabric Calendar opens Google's sign-in in your browser and waits for you to finish there. This page opens nothing itself. Until the sign-in ends, no agent can use this account.";
export const signInAsLine = (email: string): string => `Sign in as ${email}. A different Google account is refused.`;
export const CONSENT_DENIED_LINE = "Access was refused at Google's sign-in, so nothing was connected.";
export const PARTIAL_LINE = "The sign-in gave Fabric less access than it needs, so Fabric kept nothing from it. Sign in again and leave every permission ticked.";
export const mismatchLine = (email: string): string =>
  `The sign-in was with a different Google account than ${email}, so Fabric kept nothing from it. Sign in again as ${email}.`;
export const MISMATCH_LINE = "The sign-in was with a Google account that cannot be used for this entry, so Fabric kept nothing from it.";
export const REAUTH_LINE = "Fabric no longer has working access to this account, so no agent can use it until you sign in again.";
export const LIST_NO_HELP = "Listing the calendars again will not help as long as that is so.";
export const LIST_AGAIN = "You can list the calendars again.";
export const LAST_LIST = "The calendars shown here are those of the last list that worked.";
export const endsLine = (when: string): string =>
  `This connection is due to end on ${when}. After that no agent can use the account until you sign in again.`;
export const NOT_LISTED_SOON = "Fabric has not listed this account's calendars yet. It asks Google for them only while the rule checker runs, and lists them by itself as soon as the rule checker is ready.";
export const NOT_LISTED_NEXT_START = "Fabric has not listed this account's calendars. It asks Google for them only while the rule checker runs, and the rule checker does not run in this run. They are listed after Fabric Calendar starts again with the rule checker running.";

const LIST_ADVICE: Record<ListProblem, string> = {
  too_many_calendars: LIST_NO_HELP, too_large: LIST_NO_HELP, rejected: LIST_AGAIN, unreachable: LIST_AGAIN,
};

// The line of a failed list: why, whether listing again helps, and what the calendars shown are.
export function listProblemLine(problem: ListProblem, listed: boolean): string {
  const parts = [LIST_PROBLEM_TEXT[problem], LIST_ADVICE[problem]];
  if (listed) parts.push(LAST_LIST);
  return parts.join(" ");
}

// What the lines of an account need to know about this run: whether it is set up for Google, and
// whether a list of calendars can start in it.
export interface Run {
  readonly google: boolean;
  readonly listing: Listing | null;
}

export function runOf(m: Model): Run {
  return { google: googleAttached(m), listing: listing(m) };
}

// The lines under an account's state: what the broker knows about its connection. Empty for an
// account that is not connected through Google. Used by the Accounts and calendars screen and the Status screen.
export function connectionLines(a: Account, p: ProviderAccount | null, zone: string, run: Run): string[] {
  if (p === null) return [];
  const lines: string[] = [];
  switch (a.state) {
    case "awaiting_consent":
      lines.push(AWAITING_LINE);
      if (a.email !== null) lines.push(signInAsLine(a.email));
      break;
    case "consent_denied": lines.push(CONSENT_DENIED_LINE); break;
    // missing_scope is shown only here: the contract sends it only in this state.
    case "partial_grant": lines.push(p.missing_scope === null ? PARTIAL_LINE : missingScopeText(p.missing_scope)); break;
    case "account_mismatch":
      if (p.last_connect_problem !== "already_an_account") lines.push(a.email === null ? MISMATCH_LINE : mismatchLine(a.email));
      break;
    case "reauthentication_required": lines.push(REAUTH_LINE); break;
    case "disconnected": lines.push(revocationText(p.revocation, run.google)); break;
    case "connected": case "cancelled": break;
  }
  if (p.last_connect_problem !== null && a.state !== "awaiting_consent" && a.state !== "connected") {
    lines.push(CONNECT_PROBLEM_TEXT[p.last_connect_problem]);
  }
  if (p.last_list_problem !== null) lines.push(listProblemLine(p.last_list_problem, a.calendars.length > 0));
  if (a.state === "connected" && p.refresh_token_ends_at !== null) lines.push(endsLine(formatInstant(p.refresh_token_ends_at, zone)));
  // Without Google the reasons of the controls say enough.
  if (a.state === "connected" && a.calendars.length === 0 && run.google) {
    if (run.listing === "soon") lines.push(NOT_LISTED_SOON);
    if (run.listing === "next_start") lines.push(NOT_LISTED_NEXT_START);
  }
  return lines;
}

// ---- The words of the controls ----

export const ASKING = "Asking the broker…";
export const NO_GOOGLE_CONNECT = "This run of Fabric Calendar is not set up for Google, so no account can be connected in it.";
export const NO_GOOGLE = "This run of Fabric Calendar is not set up for Google.";
export const NOT_FOUND = "The account is no longer there. The list was read again.";

export const CONNECT_HEADING = "Connect a Google account";
export const CONNECT_NOTE = "Fabric Calendar opens Google's sign-in in your browser and waits for you to finish there. This page opens nothing itself. Google asks you to give Fabric Calendar more access than any agent gets: an agent gets only what your rules and your decisions allow. Connecting an account gives no agent anything by itself: its calendars are not selected at first, and you choose below which ones agents may use.";
export const CONNECT_BUTTON = "Connect a Google account";
export const CONNECT_ASKED = "Fabric Calendar is opening Google's sign-in in your browser. Finish the sign-in there. The account is listed below while Fabric waits.";
export const CONNECT_SOON = "The rule checker is not ready yet. That does not stop a sign-in, and Fabric lists the account's calendars as soon as it is ready.";
export const CONNECT_NEXT_START = "The rule checker does not run in this run. That does not stop a sign-in, but the account's calendars are listed only after Fabric Calendar starts again with the rule checker running.";
export const CONNECT_NOT_KNOWN = "It is not known whether the sign-in was started. Connecting again is safe: Fabric uses the same unfinished entry.";
export const SIGN_IN_REFUSED = "The broker did not start the sign-in:";
// connect_google and refresh_calendars name no revision, so the broker has no conflict to answer;
// these words are there only because every command has some.
export const SIGN_IN_CONFLICT = "Something changed just now, so the sign-in did not start. Try again.";
export const REFRESH_CONFLICT = "Something changed just now, so Fabric did not ask for the list. Try again.";

export const BUILT_IN_LINE = "This account is built into this test build. It has no sign-in.";

export const SIGN_IN_BUTTON = "Sign in again";
export const SIGN_IN_NOTE_CONNECTED = "While you sign in again, no agent can use this account. That lasts until the sign-in ends, is cancelled or times out. If it ends any other way than connected, the account stays not connected until a sign-in succeeds.";
export const SIGN_IN_NOTE_WAITING = "If Google's sign-in is no longer open in your browser, sign in again: Fabric ends the sign-in it waits for and opens a new one.";
export const SIGN_IN_NOTE = "Fabric Calendar opens Google's sign-in in your browser and waits for you to finish there. This page opens nothing itself.";
export const SIGN_IN_ASKED = "Fabric Calendar is opening Google's sign-in in your browser. Finish the sign-in there.";
export const SIGN_IN_NOT_KNOWN = "It is not known whether the sign-in was started. Signing in again is safe.";

export function signInNote(state: AccountState): string {
  if (state === "connected") return SIGN_IN_NOTE_CONNECTED;
  if (state === "awaiting_consent") return SIGN_IN_NOTE_WAITING;
  return SIGN_IN_NOTE;
}

export const REFRESH_BUTTON = "List the calendars again";
export const REFRESH_NOTE = "Fabric asks Google for this account's calendars again. The page does not wait for an answer: a list that changes nothing shows nothing new, and a list that fails shows its reason with this account.";
export const ASKED = "Asked.";
export const refreshedText = (title: string): string => `Fabric asked Google for the calendars of ${title} again.`;
export const REFRESH_NOT_KNOWN = "It is not known whether Fabric asked for the list. Asking again is safe.";
export const REFRESH_REFUSED = "The broker did not ask for the list:";
export const LIST_NOT_NEEDED = "Not needed now: Fabric lists the calendars by itself as soon as the rule checker is ready.";
export const LIST_NEEDS_RULE_CHECKER = "Fabric asks Google for the list only while the rule checker runs.";

export const DISCONNECT_BUTTON = "Disconnect";
export const disconnectQuestion = (title: string): string => `Disconnect ${title}?`;
export const DISCONNECT_EFFECTS = "Every permission that names this account ends, approvals that wait for it go out of date, and results Fabric still holds from it for an agent are deleted. A request of this account whose outcome Fabric is still checking is handed to you to check in the calendar. No agent can use the account until you sign in again. Nothing changes in the calendar itself.";
export const DISCONNECT_HERE_NOTE = "On this Mac only: Fabric deletes its own key to the account. Google still lists Fabric Calendar among the apps with access to your account until you remove it there.";
export const DISCONNECT_GOOGLE_NOTE = "With Google asked: Google ends Fabric Calendar's access to this Google account everywhere, also on another Mac where you connected it. Whether Google confirmed it is shown here afterwards.";
export const DISCONNECT_HERE_NOTE_WITHOUT_GOOGLE = "On this Mac only: this run of Fabric Calendar is not set up for Google, so Fabric deletes its own key to the account the next time it starts set up for Google, not now. Google still lists Fabric Calendar among the apps with access to your account until you remove it there.";
export const DISCONNECT_GOOGLE_NOTE_WITHOUT_GOOGLE = "With Google asked: this run of Fabric Calendar is not set up for Google, so Fabric asks Google to end its access to this Google account everywhere the next time it starts set up for Google, not now. Whether Google confirmed it is shown here then.";
export const GO_BACK = "Go back";
export const DISCONNECT_HERE = "Disconnect on this Mac only";
export const DISCONNECT_GOOGLE = "Disconnect and ask Google to end the access";
export const disconnectedText = (title: string): string => `${title} was disconnected.`;
export const DISCONNECT_CONFLICT = "This account changed just now, so it was not disconnected. Check it and decide again.";
export const DISCONNECT_NOT_KNOWN = "It is not known whether the account was disconnected. Disconnecting again is safe.";
export const DISCONNECT_REFUSED = "The broker did not disconnect the account:";

// ---- What the view shows ----

export interface ConnectView {
  readonly heading: string;
  readonly note: string;
  readonly button: string;
  readonly blocked: string | null; // why the button does nothing now
  readonly problem: string | null; // the problem of the last press
  readonly warning: string | null; // what the rule checker means for a new account now
}

export interface Control {
  readonly offered: boolean; // a control that is not offered is hidden
  readonly blocked: string | null;
  readonly problem: string | null;
}

export interface ConnectionView {
  readonly accountId: string;
  readonly title: string;
  readonly lines: readonly string[];
  readonly builtIn: string | null; // the line of an account without a provider account
  readonly signIn: Control & { readonly note: string };
  readonly refresh: Control & { readonly note: string; readonly result: string | null };
  readonly disconnect: Control & {
    readonly question: string | null; // the question while it is open
    readonly hereNote: string; // the notes of the question's two answers, in the words of this run
    readonly googleNote: string;
  };
}

// Where focus goes after an action the owner started.
export type AccountFocus =
  | { readonly kind: "heading"; readonly id: string } // the account's heading
  | { readonly kind: "disconnect"; readonly id: string }; // the account's "Disconnect" button

type Kind = "signIn" | "refresh" | "disconnect";

const CONNECT_KEY = "connect";
const key = (accountId: string): string => `google:${accountId}`;
const OFF: Control & { readonly note: string; readonly result: null; readonly question: null; readonly hereNote: string; readonly googleNote: string } = {
  offered: false, blocked: null, problem: null, note: "", result: null, question: null, hereNote: "", googleNote: "",
};

export class AccountsModel {
  private readonly model: Model;
  private readonly commands: Commands;
  private readonly last = new Map<string, Kind>(); // the last command of each account, beside whose control its problem shows
  private readonly asked = new Set<string>(); // accounts whose last command was a refresh that was answered
  private confirming: string | null = null; // the account whose disconnect question is open
  private focus: AccountFocus | null = null;

  constructor(model: Model) {
    this.model = model;
    this.commands = new Commands(model);
  }

  // ---- Connect a Google account ----

  get connect(): ConnectView {
    const inFlight = this.commands.inFlight(CONNECT_KEY);
    const run = runOf(this.model);
    return {
      heading: CONNECT_HEADING, note: CONNECT_NOTE, button: CONNECT_BUTTON,
      blocked: inFlight ? ASKING : this.model.notReadyText ?? (run.google ? null : NO_GOOGLE_CONNECT),
      problem: inFlight ? null : this.commands.state(CONNECT_KEY)?.note ?? null,
      warning: !run.google ? null : run.listing === "soon" ? CONNECT_SOON : run.listing === "next_start" ? CONNECT_NEXT_START : null,
    };
  }

  // connect_google with no account: the account appears from the broker's notice, never from this answer.
  connectNew(): boolean {
    if (this.connect.blocked !== null) return false;
    const m = this.model;
    this.commands.run(CONNECT_KEY, (ok, fail) => m.command("connect_google", { account_id: null }, ok, fail), {
      done: CONNECT_ASKED, conflict: SIGN_IN_CONFLICT, unanswered: CONNECT_NOT_KNOWN, refused: SIGN_IN_REFUSED, held: () => 0,
    });
    return true;
  }

  // ---- One account ----

  connection(accountId: string): ConnectionView | null {
    const m = this.model;
    const a = m.accounts.get(accountId);
    if (a === undefined) return null;
    const title = accountTitle(a);
    const p = m.providerAccounts.get(accountId) ?? null;
    if (p === null) {
      return { accountId, title, lines: [], builtIn: BUILT_IN_LINE, signIn: OFF, refresh: OFF, disconnect: OFF };
    }
    const inFlight = this.commands.inFlight(key(accountId));
    const run = runOf(m);
    const blocked = inFlight ? ASKING : m.notReadyText;
    // Signing in and listing ask Google, which a run without Google cannot; a disconnect is answered in every run.
    const asksGoogle = blocked ?? (run.google ? null : NO_GOOGLE);
    const list = asksGoogle ?? (run.listing === "soon" ? LIST_NOT_NEEDED : run.listing === "next_start" ? LIST_NEEDS_RULE_CHECKER : null);
    const note = inFlight ? null : this.commands.state(key(accountId))?.note ?? null;
    const last = this.last.get(accountId);
    const problem = (kind: Kind): string | null => (last === kind ? note : null);
    const disconnectable = a.state !== "disconnected";
    if (!disconnectable && this.confirming === accountId) this.confirming = null; // the question does not come back by itself
    return {
      accountId,
      title,
      lines: connectionLines(a, p, m.zone, run),
      builtIn: null,
      signIn: { offered: true, blocked: asksGoogle, problem: problem("signIn"), note: signInNote(a.state) },
      refresh: {
        offered: a.state === "connected", blocked: list, problem: problem("refresh"), note: REFRESH_NOTE,
        result: !inFlight && this.asked.has(accountId) ? ASKED : null,
      },
      disconnect: {
        offered: disconnectable, blocked, problem: problem("disconnect"),
        question: disconnectable && this.confirming === accountId ? disconnectQuestion(title) : null,
        hereNote: run.google ? DISCONNECT_HERE_NOTE : DISCONNECT_HERE_NOTE_WITHOUT_GOOGLE,
        googleNote: run.google ? DISCONNECT_GOOGLE_NOTE : DISCONNECT_GOOGLE_NOTE_WITHOUT_GOOGLE,
      },
    };
  }

  // connect_google naming the account.
  signIn(accountId: string): boolean {
    const v = this.connection(accountId);
    if (v === null || !v.signIn.offered || v.signIn.blocked !== null) return false;
    const m = this.model;
    this.send(accountId, "signIn", (ok, fail) => m.command("connect_google", { account_id: accountId }, ok, fail), {
      done: SIGN_IN_ASKED, conflict: SIGN_IN_CONFLICT, unanswered: SIGN_IN_NOT_KNOWN, refused: SIGN_IN_REFUSED, held: () => 0, notFound: NOT_FOUND,
    });
    return true;
  }

  // refresh_calendars: the page waits for nothing after it (D.9.5).
  refresh(accountId: string): boolean {
    const v = this.connection(accountId);
    if (v === null || !v.refresh.offered || v.refresh.blocked !== null) return false;
    const m = this.model;
    this.send(accountId, "refresh", (ok, fail) => m.command("refresh_calendars", { account_id: accountId }, ok, fail), {
      done: refreshedText(v.title), conflict: REFRESH_CONFLICT, unanswered: REFRESH_NOT_KNOWN, refused: REFRESH_REFUSED, held: () => 0, notFound: NOT_FOUND,
    }, {
      done: () => this.asked.add(accountId),
    });
    return true;
  }

  // Opens the question. The page chooses neither answer for the owner.
  askDisconnect(accountId: string): boolean {
    const v = this.connection(accountId);
    if (v === null || !v.disconnect.offered || v.disconnect.blocked !== null) return false;
    this.confirming = accountId;
    this.model.changed();
    return true;
  }

  // Closes the question; nothing is sent.
  goBack(accountId: string): void {
    if (this.confirming !== accountId) return;
    this.confirming = null;
    this.focus = { kind: "disconnect", id: accountId };
    this.model.changed();
  }

  // disconnect_google with the account's revision at the press.
  disconnect(accountId: string, askGoogle: boolean): boolean {
    const v = this.connection(accountId);
    const a = this.model.accounts.get(accountId);
    if (v === null || a === undefined || v.disconnect.question === null || v.disconnect.blocked !== null) return false;
    const m = this.model;
    const params = { account_id: accountId, expected_revision: a.revision, revoke_provider_token: askGoogle };
    this.send(accountId, "disconnect", (ok, fail) => m.command("disconnect_google", params, ok, fail), {
      done: disconnectedText(v.title), conflict: DISCONNECT_CONFLICT, unanswered: DISCONNECT_NOT_KNOWN, refused: DISCONNECT_REFUSED,
      held: () => m.accounts.get(accountId)?.revision ?? 0, notFound: NOT_FOUND,
    }, {
      done: () => {
        if (this.confirming === accountId) this.confirming = null;
        this.focus = { kind: "heading", id: accountId };
      },
      failed: (f) => {
        // After an answer only a new first step may send again; without one the same disconnect may.
        if (f.code === null || this.confirming !== accountId) return;
        this.confirming = null;
        this.focus = { kind: "disconnect", id: accountId };
      },
    });
    return true;
  }

  // The focus an action asked for, once.
  takeFocus(): AccountFocus | null {
    const f = this.focus;
    this.focus = null;
    return f;
  }

  private send(
    accountId: string,
    kind: Kind,
    run: Parameters<Commands["run"]>[1],
    words: Parameters<Commands["run"]>[2],
    after: Parameters<Commands["run"]>[3] = {},
  ): void {
    this.last.set(accountId, kind);
    this.asked.delete(accountId);
    this.commands.run(key(accountId), run, words, after);
  }
}
