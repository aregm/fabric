// An account's connection to Google (accounts.ts) against the fake host: the lines of what the
// broker knows, the part "Connect a Google account", "Sign in again", "List the calendars again" and
// "Disconnect" with its question. No browser, no DOM.
import assert from "node:assert/strict";
import { test } from "node:test";
import type { Account, AccountState, Health, ListProblem, OwnerError, ProviderAccount, Revocation, Snapshot } from "../../../contracts/desktop/v1/typescript/src/contract.ts";
import { ACCOUNT_STATES, CAPABILITY_GOOGLE_CALENDAR, LIST_PROBLEMS, REVOCATIONS } from "../../../contracts/desktop/v1/typescript/src/contract.ts";
import {
  ASKED, ASKING, AWAITING_LINE, AccountsModel, BUILT_IN_LINE, CONNECT_ASKED, CONNECT_BUTTON, CONNECT_HEADING, CONNECT_NEXT_START, CONNECT_NOTE,
  CONNECT_NOT_KNOWN, CONNECT_SOON, CONSENT_DENIED_LINE, DISCONNECT_BUTTON, DISCONNECT_CONFLICT, DISCONNECT_EFFECTS, DISCONNECT_GOOGLE,
  DISCONNECT_GOOGLE_NOTE, DISCONNECT_GOOGLE_NOTE_WITHOUT_GOOGLE, DISCONNECT_HERE, DISCONNECT_HERE_NOTE, DISCONNECT_HERE_NOTE_WITHOUT_GOOGLE,
  DISCONNECT_NOT_KNOWN, DISCONNECT_REFUSED, GO_BACK, LAST_LIST, LIST_AGAIN, LIST_NEEDS_RULE_CHECKER, LIST_NOT_NEEDED, LIST_NO_HELP, MISMATCH_LINE,
  NOT_FOUND, NOT_LISTED_NEXT_START, NOT_LISTED_SOON, NO_GOOGLE, NO_GOOGLE_CONNECT, PARTIAL_LINE, REAUTH_LINE, REFRESH_BUTTON, REFRESH_NOTE,
  REFRESH_NOT_KNOWN, REFRESH_REFUSED, SIGN_IN_ASKED, SIGN_IN_BUTTON, SIGN_IN_NOTE, SIGN_IN_NOTE_CONNECTED, SIGN_IN_NOTE_WAITING, SIGN_IN_NOT_KNOWN,
  SIGN_IN_REFUSED, connectionLines, disconnectQuestion, disconnectedText, endsLine, listProblemLine, mismatchLine, refreshedText, signInAsLine, signInNote,
} from "../ui/src/accounts.ts";
import type { ConnectionView, Run } from "../ui/src/accounts.ts";
import { CONNECT_PROBLEM_TEXT, LIST_PROBLEM_TEXT, REVOCATION_TEXT, REVOCATION_TEXT_WITHOUT_GOOGLE, missingScopeText, scopeWords } from "../ui/src/text.ts";
import { HELLO_RESULT, assertRequestsValid, connect, details, fixture, flush, setup } from "./support.ts";

const ZONE = "America/Chicago";
const RICH: Snapshot = fixture("accept-owner-response-get-snapshot-rich.json").result;
const ACCT_1 = RICH.accounts[0] as Account; // connected, revision 4, three calendars
const ACCT_2 = RICH.accounts[1] as Account; // reauthentication_required, revision 9
const P_1 = RICH.provider_accounts[0] as ProviderAccount; // too_many_calendars, ends 2027-05-20T15:00Z, revocation pending
const P_2 = RICH.provider_accounts[1] as ProviderAccount; // network
const UNKNOWN: OwnerError = fixture("accept-owner-response-error-unknown-method.json").error;
const NOT_FOUND_ERROR: OwnerError = fixture("accept-owner-response-error-not-found.json").error;
const CONFLICT_10: OwnerError = { ...fixture("accept-owner-response-error-conflict.json").error, detail: { current_revision: 10 } };
// The hello of a run set up for Google, which these screens are mostly about; HELLO_RESULT lists no capability.
const HELLO_GOOGLE = { ...HELLO_RESULT, capabilities: [CAPABILITY_GOOGLE_CALENDAR] };
// What connectionLines knows of the run: set up for Google, the rule checker ready.
const GOOGLE: Run = { google: true, listing: "now" };
const WITHOUT_GOOGLE: Run = { google: false, listing: "now" };
const CLEAN: ProviderAccount = {
  account_id: "acct-1", last_connect_problem: null, last_list_problem: null, missing_scope: null, refresh_token_ends_at: null, revocation: "not_requested",
};

// A live model on `snap` with `hello`, nothing announced; `notice` feeds the next change.
function live(snap: Snapshot = RICH, hello: unknown = HELLO_GOOGLE) {
  const s = setup();
  connect(s.host, 1, snap, hello);
  const pending = snap.requests.find((r) => r.status.state === "pending_approval");
  if (pending !== undefined) s.host.reply("get_request_details", details(pending));
  s.announced.length = 0;
  let sequence = snap.cursor;
  const notice = (change: Parameters<typeof s.host.notice>[1]): void => s.host.notice(++sequence, change);
  return { ...s, accounts: new AccountsModel(s.model), notice };
}

function view(accounts: AccountsModel, id: string): ConnectionView {
  const v = accounts.connection(id);
  assert.ok(v !== null, `no connection view for ${id}`);
  return v;
}

const count = (host: { methods(): string[] }, method: string): number => host.methods().filter((m) => m === method).length;
const account = (state: AccountState, email: string | null = "owner@example.com", calendars = ACCT_1.calendars): Account =>
  ({ ...ACCT_1, state, email, calendars });

test("the words of the connection are the specification's", () => {
  assert.equal(CONNECT_HEADING, "Connect a Google account");
  assert.equal(CONNECT_BUTTON, "Connect a Google account");
  assert.equal(CONNECT_NOTE, "Fabric Calendar opens Google's sign-in in your browser and waits for you to finish there. This page opens nothing itself. Google asks you to give Fabric Calendar more access than any agent gets: an agent gets only what your rules and your decisions allow. Connecting an account gives no agent anything by itself: its calendars are not selected at first, and you choose below which ones agents may use.");
  assert.equal(CONNECT_ASKED, "Fabric Calendar is opening Google's sign-in in your browser. Finish the sign-in there. The account is listed below while Fabric waits.");
  assert.equal(CONNECT_NOT_KNOWN, "It is not known whether the sign-in was started. Connecting again is safe: Fabric uses the same unfinished entry.");
  assert.equal(SIGN_IN_REFUSED, "The broker did not start the sign-in:");
  assert.equal(ASKING, "Asking the broker…");
  assert.equal(BUILT_IN_LINE, "This account is built into this test build. It has no sign-in.");
  assert.equal(SIGN_IN_BUTTON, "Sign in again");
  assert.equal(SIGN_IN_ASKED, "Fabric Calendar is opening Google's sign-in in your browser. Finish the sign-in there.");
  assert.equal(SIGN_IN_NOT_KNOWN, "It is not known whether the sign-in was started. Signing in again is safe.");
  assert.equal(NOT_FOUND, "The account is no longer there. The list was read again.");
  assert.equal(REFRESH_BUTTON, "List the calendars again");
  assert.equal(REFRESH_NOTE, "Fabric asks Google for this account's calendars again. The page does not wait for an answer: a list that changes nothing shows nothing new, and a list that fails shows its reason with this account.");
  assert.equal(ASKED, "Asked.");
  assert.equal(refreshedText("owner@example.com"), "Fabric asked Google for the calendars of owner@example.com again.");
  assert.equal(REFRESH_NOT_KNOWN, "It is not known whether Fabric asked for the list. Asking again is safe.");
  assert.equal(REFRESH_REFUSED, "The broker did not ask for the list:");
  assert.equal(DISCONNECT_BUTTON, "Disconnect");
  assert.equal(disconnectQuestion("owner@example.com"), "Disconnect owner@example.com?");
  assert.equal(DISCONNECT_EFFECTS, "Every permission that names this account ends, approvals that wait for it go out of date, and results Fabric still holds from it for an agent are deleted. A request of this account whose outcome Fabric is still checking is handed to you to check in the calendar. No agent can use the account until you sign in again. Nothing changes in the calendar itself.");
  assert.equal(DISCONNECT_HERE_NOTE, "On this Mac only: Fabric deletes its own key to the account. Google still lists Fabric Calendar among the apps with access to your account until you remove it there.");
  assert.equal(DISCONNECT_GOOGLE_NOTE, "With Google asked: Google ends Fabric Calendar's access to this Google account everywhere, also on another Mac where you connected it. Whether Google confirmed it is shown here afterwards.");
  assert.deepEqual([GO_BACK, DISCONNECT_HERE, DISCONNECT_GOOGLE], ["Go back", "Disconnect on this Mac only", "Disconnect and ask Google to end the access"]);
  assert.equal(disconnectedText("owner@example.com"), "owner@example.com was disconnected.");
  assert.equal(DISCONNECT_CONFLICT, "This account changed just now, so it was not disconnected. Check it and decide again.");
  assert.equal(DISCONNECT_NOT_KNOWN, "It is not known whether the account was disconnected. Disconnecting again is safe.");
  assert.equal(DISCONNECT_REFUSED, "The broker did not disconnect the account:");
});

// ---- The lines ----

test("the two accounts of the rich snapshot: a list that will not help and the end date; a sign-in needed after a network problem", () => {
  assert.deepEqual(connectionLines(ACCT_1, P_1, ZONE, GOOGLE), [
    "This account has more calendars than Fabric can list. Listing the calendars again will not help as long as that is so. The calendars shown here are those of the last list that worked.",
    "This connection is due to end on Thursday, May 20, 2027 at 10:00 AM Central Daylight Time. After that no agent can use the account until you sign in again.",
  ]);
  assert.deepEqual(connectionLines(ACCT_2, P_2, ZONE, GOOGLE), [
    "Fabric no longer has working access to this account, so no agent can use it until you sign in again.",
    "Google could not be reached to finish the sign-in. Check the connection to the internet.",
  ]);
});

test("the lines by each account state, with no problem recorded", () => {
  const expected: Record<AccountState, string[]> = {
    awaiting_consent: [AWAITING_LINE, signInAsLine("owner@example.com")],
    connected: [],
    consent_denied: [CONSENT_DENIED_LINE],
    partial_grant: [PARTIAL_LINE],
    cancelled: [],
    account_mismatch: [mismatchLine("owner@example.com")],
    reauthentication_required: [REAUTH_LINE],
    disconnected: [REVOCATION_TEXT.not_requested],
  };
  for (const state of ACCOUNT_STATES) assert.deepEqual(connectionLines(account(state), CLEAN, ZONE, GOOGLE), expected[state], state);
  assert.equal(signInAsLine("a@example.com"), "Sign in as a@example.com. A different Google account is refused.");
  assert.equal(mismatchLine("a@example.com"), "The sign-in was with a different Google account than a@example.com, so Fabric kept nothing from it. Sign in again as a@example.com.");
  assert.equal(MISMATCH_LINE, "The sign-in was with a Google account that cannot be used for this entry, so Fabric kept nothing from it.");
  assert.deepEqual(connectionLines(account("account_mismatch", null), CLEAN, ZONE, GOOGLE), [MISMATCH_LINE]);
});

test("awaiting_consent: the waiting line, and the address to sign in as only when it is known", () => {
  assert.equal(AWAITING_LINE, "Fabric Calendar opens Google's sign-in in your browser and waits for you to finish there. This page opens nothing itself. Until the sign-in ends, no agent can use this account.");
  assert.deepEqual(connectionLines(account("awaiting_consent", "a@example.com"), CLEAN, ZONE, GOOGLE),
    [AWAITING_LINE, "Sign in as a@example.com. A different Google account is refused."]);
  assert.deepEqual(connectionLines(account("awaiting_consent", null), CLEAN, ZONE, GOOGLE), [AWAITING_LINE]);
});

test("partial_grant: the missing permission in words, by each of the five scope names and an unknown one", () => {
  const words: [string, string][] = [
    ["email", "your email address, which shows you which account is connected"],
    ["https://www.googleapis.com/auth/userinfo.email", "your email address, which shows you which account is connected"],
    ["https://www.googleapis.com/auth/calendar.calendarlist.readonly", "the list of your calendars"],
    ["https://www.googleapis.com/auth/calendar.freebusy", "when you are free or busy"],
    ["https://www.googleapis.com/auth/calendar.events", "the events of your calendars, to read and to change them"],
    ["https://www.googleapis.com/auth/drive", "the permission Google calls https://www.googleapis.com/auth/drive"],
    ["toString", "the permission Google calls toString"],
  ];
  for (const [scope, w] of words) {
    assert.equal(scopeWords(scope), w, scope);
    assert.deepEqual(connectionLines(account("partial_grant"), { ...CLEAN, missing_scope: scope }, ZONE, GOOGLE),
      [`The sign-in ended without a permission Fabric needs: ${w}. Fabric kept nothing from this sign-in. Sign in again and leave every permission ticked.`]);
  }
  const fromFixture: ProviderAccount = fixture("accept-owner-notice-provider-account-missing-scope.json").change.provider_account;
  assert.deepEqual(connectionLines(account("partial_grant"), fromFixture, ZONE, GOOGLE), [missingScopeText("https://www.googleapis.com/auth/calendar.events")]);
  assert.equal(PARTIAL_LINE, "The sign-in gave Fabric less access than it needs, so Fabric kept nothing from it. Sign in again and leave every permission ticked.");
  assert.deepEqual(connectionLines(account("connected"), { ...CLEAN, missing_scope: "email" }, ZONE, GOOGLE), [], "shown only in partial_grant");
});

test("disconnected: each of the four revocations", () => {
  const expected: Record<Revocation, string> = {
    not_requested: "Fabric keeps no access to this account. Google was not asked to end the access on its side; you can remove Fabric Calendar's access in your Google account.",
    pending: "Fabric is asking Google to end its access to this account.",
    revoked: "Google confirmed that Fabric Calendar's access to this account has ended.",
    not_confirmed: "Google did not confirm that Fabric Calendar's access to this account has ended. Fabric keeps no access itself; you can remove Fabric Calendar's access in your Google account.",
  };
  for (const r of REVOCATIONS) assert.deepEqual(connectionLines(account("disconnected"), { ...CLEAN, revocation: r }, ZONE, GOOGLE), [expected[r]], r);
  assert.deepEqual(connectionLines(account("connected"), { ...CLEAN, revocation: "pending" }, ZONE, GOOGLE), [], "a revocation is a line only when disconnected");
});

test("each list problem, with and without a calendar listed", () => {
  const advice: Record<ListProblem, string> = {
    too_many_calendars: LIST_NO_HELP, too_large: LIST_NO_HELP, rejected: LIST_AGAIN, unreachable: LIST_AGAIN,
  };
  assert.equal(LIST_NO_HELP, "Listing the calendars again will not help as long as that is so.");
  assert.equal(LIST_AGAIN, "You can list the calendars again.");
  assert.equal(LAST_LIST, "The calendars shown here are those of the last list that worked.");
  for (const problem of LIST_PROBLEMS) {
    const p = { ...CLEAN, last_list_problem: problem };
    assert.deepEqual(connectionLines(account("connected"), p, ZONE, GOOGLE), [`${LIST_PROBLEM_TEXT[problem]} ${advice[problem]} ${LAST_LIST}`], problem);
    assert.deepEqual(connectionLines(account("connected", "owner@example.com", []), p, ZONE, GOOGLE), [`${LIST_PROBLEM_TEXT[problem]} ${advice[problem]}`], problem);
    assert.equal(listProblemLine(problem, false), `${LIST_PROBLEM_TEXT[problem]} ${advice[problem]}`);
  }
  const unreachable: ProviderAccount = fixture("accept-owner-notice-provider-account-list-unreachable.json").change.provider_account;
  assert.equal(connectionLines(ACCT_1, unreachable, ZONE, GOOGLE)[0], `${LIST_PROBLEM_TEXT.unreachable} ${LIST_AGAIN} ${LAST_LIST}`);
});

test("the last sign-in's problem: not while a new one is under way or once connected; already_an_account replaces the mismatch line", () => {
  const p = { ...CLEAN, last_connect_problem: "timed_out" } as const;
  assert.deepEqual(connectionLines(account("awaiting_consent", null), p, ZONE, GOOGLE), [AWAITING_LINE]);
  assert.deepEqual(connectionLines(account("connected"), p, ZONE, GOOGLE), []);
  assert.deepEqual(connectionLines(account("cancelled"), p, ZONE, GOOGLE), [CONNECT_PROBLEM_TEXT.timed_out]);
  assert.deepEqual(connectionLines(account("account_mismatch"), { ...CLEAN, last_connect_problem: "already_an_account" }, ZONE, GOOGLE),
    ["The Google account that signed in is in this list already, so it was not added again. Use its own entry to sign in again."]);
  assert.deepEqual(connectionLines(account("connected"), { ...CLEAN, refresh_token_ends_at: "2027-05-20T15:00:00.000Z" }, ZONE, GOOGLE),
    [endsLine("Thursday, May 20, 2027 at 10:00 AM Central Daylight Time")]);
  assert.deepEqual(connectionLines(account("reauthentication_required"), { ...CLEAN, refresh_token_ends_at: "2027-05-20T15:00:00.000Z" }, ZONE, GOOGLE),
    [REAUTH_LINE], "the end date only while connected");
});

// ---- An account that is not connected through Google ----

test("an account without a provider account: the built-in line, no control, no line that names Google", () => {
  const { host, accounts } = live({ ...RICH, provider_accounts: [P_1] });
  const v = view(accounts, "acct-2");
  assert.deepEqual(v.lines, []);
  assert.equal(v.builtIn, BUILT_IN_LINE);
  assert.equal(v.signIn.offered, false);
  assert.equal(v.refresh.offered, false);
  assert.equal(v.disconnect.offered, false);
  assert.equal(v.disconnect.question, null);
  const sent = host.raw.length;
  assert.equal(accounts.signIn("acct-2"), false);
  assert.equal(accounts.refresh("acct-2"), false);
  assert.equal(accounts.askDisconnect("acct-2"), false);
  assert.equal(accounts.disconnect("acct-2", true), false);
  assert.equal(host.raw.length, sent, "nothing is sent");
  for (const state of ACCOUNT_STATES) {
    const lines = connectionLines(account(state), null, ZONE, GOOGLE);
    assert.deepEqual(lines, [], state);
  }
  assert.doesNotMatch(BUILT_IN_LINE, /google/i);
  assert.equal(view(accounts, "acct-1").builtIn, null, "an account connected through Google has no built-in line");
  assert.equal(accounts.connection("acct-unknown"), null);
});

// ---- Connect a Google account ----

test("Connect a Google account sends connect_google with no account; the answer's account is not taken into the model", async () => {
  const { host, model, accounts, announced } = live();
  assert.equal(accounts.connect.blocked, null);
  assert.equal(accounts.connectNew(), true);
  assert.deepEqual(host.last("connect_google").params, { account_id: null });
  assert.equal(accounts.connect.blocked, ASKING);
  assert.equal(accounts.connectNew(), false, "held while in flight");
  assert.equal(count(host, "connect_google"), 1);
  host.reply("connect_google", fixture("accept-owner-response-connect-google.json").result);
  assert.equal(model.accounts.has("acct-3"), false, "the account comes from the broker's notice, never from the answer");
  assert.equal(model.providerAccounts.has("acct-3"), false);
  assert.deepEqual(announced, [CONNECT_ASKED]);
  assert.equal(accounts.connect.blocked, null);
  assert.equal(accounts.connect.problem, null);
  assertRequestsValid(host);
  await flush();
});

test("Connect a Google account: unknown_method, no answer, a refusal; held while the broker is not ready", async () => {
  const { host, model, accounts, announced } = live();
  accounts.connectNew();
  host.fail("connect_google", UNKNOWN);
  assert.equal(accounts.connect.problem, `${SIGN_IN_REFUSED} approve_all is not a method of the owner channel.`, "the broker's message, as for any refusal");
  assert.deepEqual(announced, [`${SIGN_IN_REFUSED} approve_all is not a method of the owner channel.`]);
  host.refusal = { kind: "not_connected" };
  accounts.connectNew();
  await flush();
  assert.equal(accounts.connect.problem, `${CONNECT_NOT_KNOWN} (the broker is not running)`);
  host.refusal = null;
  accounts.connectNew();
  host.error("connect_google", "internal");
  assert.equal(accounts.connect.problem, `${SIGN_IN_REFUSED} Refused by the test.`);
  host.state({ name: "disconnected", reason: "exited", detail: "exit code 1" });
  assert.equal(accounts.connect.blocked, model.notReadyText);
  assert.equal(accounts.connectNew(), false);
});

// ---- Sign in again ----

test("Sign in again sends the account's id, in every state; its note by state; no result line stays", () => {
  const { host, accounts, announced, notice } = live();
  assert.equal(view(accounts, "acct-1").signIn.note, SIGN_IN_NOTE_CONNECTED);
  assert.equal(view(accounts, "acct-2").signIn.note, SIGN_IN_NOTE);
  assert.equal(SIGN_IN_NOTE_CONNECTED, "While you sign in again, no agent can use this account. That lasts until the sign-in ends, is cancelled or times out. If it ends any other way than connected, the account stays not connected until a sign-in succeeds.");
  assert.equal(SIGN_IN_NOTE_WAITING, "If Google's sign-in is no longer open in your browser, sign in again: Fabric ends the sign-in it waits for and opens a new one.");
  assert.equal(SIGN_IN_NOTE, "Fabric Calendar opens Google's sign-in in your browser and waits for you to finish there. This page opens nothing itself.");
  for (const state of ACCOUNT_STATES) {
    assert.equal(signInNote(state), state === "connected" ? SIGN_IN_NOTE_CONNECTED : state === "awaiting_consent" ? SIGN_IN_NOTE_WAITING : SIGN_IN_NOTE, state);
    notice({ kind: "account", account: { ...ACCT_2, state } });
    assert.equal(view(accounts, "acct-2").signIn.offered, true, state);
  }
  assert.equal(accounts.signIn("acct-2"), true);
  assert.deepEqual(host.last("connect_google").params, { account_id: "acct-2" });
  assert.equal(view(accounts, "acct-2").signIn.blocked, ASKING);
  assert.equal(view(accounts, "acct-2").refresh.blocked, ASKING, "one command of an account at a time");
  host.reply("connect_google", { commit_sequence: 1300, account: { ...ACCT_2, revision: 10, state: "awaiting_consent" } });
  assert.deepEqual(announced, [SIGN_IN_ASKED]);
  const v = view(accounts, "acct-2");
  assert.equal(v.signIn.blocked, null);
  assert.equal(v.signIn.problem, null);
  assert.equal(v.refresh.result, null);
  assertRequestsValid(host);
});

test("Sign in again: no answer, a refusal, and not_found, which reads the state again", async () => {
  const { host, accounts } = live();
  host.refusal = { kind: "io", detail: "broken pipe" };
  accounts.signIn("acct-2");
  await flush();
  assert.equal(view(accounts, "acct-2").signIn.problem, `${SIGN_IN_NOT_KNOWN} (it could not be sent (broken pipe))`);
  assert.equal(view(accounts, "acct-2").refresh.problem, null, "the problem shows beside the control that sent it");
  host.refusal = null;
  accounts.signIn("acct-2");
  host.error("connect_google", "internal");
  assert.equal(view(accounts, "acct-2").signIn.problem, `${SIGN_IN_REFUSED} Refused by the test.`);
  const snapshots = count(host, "get_snapshot");
  accounts.signIn("acct-2");
  host.fail("connect_google", NOT_FOUND_ERROR);
  assert.equal(view(accounts, "acct-2").signIn.problem, NOT_FOUND);
  assert.equal(count(host, "get_snapshot"), snapshots + 1, "the state is read again");
});

// ---- List the calendars again ----

test("List the calendars again: only while connected; it sends refresh_calendars; Asked. after the answer, nothing in flight afterwards", () => {
  const { host, accounts, announced, notice } = live();
  assert.equal(view(accounts, "acct-2").refresh.offered, false);
  assert.equal(accounts.refresh("acct-2"), false);
  const v = view(accounts, "acct-1");
  assert.equal(v.refresh.offered, true);
  assert.equal(v.refresh.note, REFRESH_NOTE);
  assert.equal(accounts.refresh("acct-1"), true);
  assert.deepEqual(host.last("refresh_calendars").params, { account_id: "acct-1" });
  assert.equal(view(accounts, "acct-1").refresh.blocked, ASKING);
  assert.equal(view(accounts, "acct-1").refresh.result, null);
  host.reply("refresh_calendars", fixture("accept-owner-response-refresh-calendars.json").result);
  const after = view(accounts, "acct-1");
  assert.equal(after.refresh.result, ASKED);
  assert.equal(after.refresh.blocked, null, "nothing is in flight: the page waits for nothing");
  assert.deepEqual(announced, [refreshedText("owner@example.com")]);
  const methods = host.raw.length;
  notice({ kind: "account", account: { ...ACCT_1, revision: 5 } });
  assert.equal(host.raw.length, methods, "nothing is asked after it");
  assert.equal(view(accounts, "acct-1").refresh.result, ASKED, "it stays until the next command of this account");
  accounts.signIn("acct-1");
  assert.equal(view(accounts, "acct-1").refresh.result, null);
  assertRequestsValid(host);
});

test("List the calendars again: no answer, a refusal, unknown_method", async () => {
  const { host, accounts } = live();
  host.refusal = { kind: "not_connected" };
  accounts.refresh("acct-1");
  await flush();
  assert.equal(view(accounts, "acct-1").refresh.problem, `${REFRESH_NOT_KNOWN} (the broker is not running)`);
  host.refusal = null;
  accounts.refresh("acct-1");
  host.error("refresh_calendars", "internal");
  assert.equal(view(accounts, "acct-1").refresh.problem, `${REFRESH_REFUSED} Refused by the test.`);
  assert.equal(view(accounts, "acct-1").refresh.result, null);
  accounts.refresh("acct-1");
  host.fail("refresh_calendars", UNKNOWN);
  assert.equal(view(accounts, "acct-1").refresh.problem, `${REFRESH_REFUSED} approve_all is not a method of the owner channel.`);
});

// ---- Disconnect ----

test("Disconnect: the question; Go back sends nothing and returns focus to Disconnect", () => {
  const { host, accounts } = live();
  assert.equal(view(accounts, "acct-1").disconnect.question, null);
  assert.equal(accounts.askDisconnect("acct-1"), true);
  assert.equal(view(accounts, "acct-1").disconnect.question, "Disconnect owner@example.com?");
  assert.equal(view(accounts, "acct-2").disconnect.question, null, "only the account asked about");
  const sent = host.raw.length;
  accounts.goBack("acct-1");
  assert.equal(host.raw.length, sent);
  assert.equal(view(accounts, "acct-1").disconnect.question, null);
  assert.deepEqual(accounts.takeFocus(), { kind: "disconnect", id: "acct-1" });
  assert.equal(accounts.takeFocus(), null, "once");
  assert.equal(accounts.disconnect("acct-1", false), false, "only from the open question");
  assert.equal(host.raw.length, sent);
});

test("Disconnect: each answer sends its revoke_provider_token with the revision at the press; done closes the question and focuses the heading", () => {
  for (const askGoogle of [false, true]) {
    const { host, accounts, announced, notice } = live();
    accounts.askDisconnect("acct-2");
    notice({ kind: "account", account: { ...ACCT_2, revision: 10 } });
    assert.equal(accounts.disconnect("acct-2", askGoogle), true);
    assert.deepEqual(host.last("disconnect_google").params, { account_id: "acct-2", expected_revision: 10, revoke_provider_token: askGoogle });
    assert.equal(view(accounts, "acct-2").disconnect.blocked, ASKING);
    host.reply("disconnect_google", { ...fixture("accept-owner-response-disconnect-google.json").result, account: { ...ACCT_2, revision: 11, state: "disconnected" } });
    assert.equal(view(accounts, "acct-2").disconnect.question, null);
    assert.deepEqual(accounts.takeFocus(), { kind: "heading", id: "acct-2" });
    assert.deepEqual(announced, ["owner.work@example.org was disconnected."]);
    assert.equal(host.sent.filter((f) => f.method === "disconnect_google").length, 1);
    assertRequestsValid(host);
  }
});

test("Disconnect: a conflict reads the state again and closes the question; no answer keeps it; not offered for a disconnected account", async () => {
  const { host, accounts, notice } = live();
  accounts.askDisconnect("acct-2");
  const snapshots = count(host, "get_snapshot");
  accounts.disconnect("acct-2", true);
  host.fail("disconnect_google", CONFLICT_10);
  assert.equal(count(host, "get_snapshot"), snapshots + 1, "the state is read again");
  assert.equal(view(accounts, "acct-2").disconnect.question, null, "the question closes");
  assert.equal(view(accounts, "acct-2").disconnect.problem, DISCONNECT_CONFLICT);
  host.reply("get_snapshot", RICH); // the same cursor, so the next notice follows it
  host.reply("subscribe", { cursor: RICH.cursor });
  accounts.askDisconnect("acct-2");
  host.refusal = { kind: "not_connected" };
  accounts.disconnect("acct-2", false);
  await flush();
  assert.equal(view(accounts, "acct-2").disconnect.problem, `${DISCONNECT_NOT_KNOWN} (the broker is not running)`);
  assert.equal(view(accounts, "acct-2").disconnect.question, "Disconnect owner.work@example.org?", "no answer: the same disconnect may be sent again");
  host.refusal = null;
  accounts.disconnect("acct-2", false);
  host.error("disconnect_google", "internal");
  assert.equal(view(accounts, "acct-2").disconnect.problem, `${DISCONNECT_REFUSED} Refused by the test.`);
  assert.equal(view(accounts, "acct-2").disconnect.question, null);
  notice({ kind: "account", account: { ...ACCT_2, revision: 12, state: "disconnected" } });
  const v = view(accounts, "acct-2");
  assert.equal(v.disconnect.offered, false);
  assert.equal(v.signIn.offered, true, "a disconnected account can be signed in again");
  assert.equal(accounts.askDisconnect("acct-2"), false);
});

test("a question left open closes when the account becomes disconnected", () => {
  const { accounts, notice } = live();
  accounts.askDisconnect("acct-1");
  notice({ kind: "account", account: { ...ACCT_1, revision: 5, state: "disconnected" } });
  assert.equal(view(accounts, "acct-1").disconnect.question, null);
  assert.equal(accounts.disconnect("acct-1", true), false);
});

// ---- A run that is not set up for Google ----

test("the words of a run without Google are the specification's", () => {
  assert.equal(NO_GOOGLE_CONNECT, "This run of Fabric Calendar is not set up for Google, so no account can be connected in it.");
  assert.equal(NO_GOOGLE, "This run of Fabric Calendar is not set up for Google.");
  assert.equal(DISCONNECT_HERE_NOTE_WITHOUT_GOOGLE, "On this Mac only: this run of Fabric Calendar is not set up for Google, so Fabric deletes its own key to the account the next time it starts set up for Google, not now. Google still lists Fabric Calendar among the apps with access to your account until you remove it there.");
  assert.equal(DISCONNECT_GOOGLE_NOTE_WITHOUT_GOOGLE, "With Google asked: this run of Fabric Calendar is not set up for Google, so Fabric asks Google to end its access to this Google account everywhere the next time it starts set up for Google, not now. Whether Google confirmed it is shown here then.");
});

test("without Google: connecting, signing in and listing again do nothing and say why; Disconnect stays", () => {
  const { host, model, accounts } = live(RICH, HELLO_RESULT);
  assert.equal(accounts.connect.blocked, NO_GOOGLE_CONNECT);
  assert.equal(accounts.connect.warning, null);
  for (const id of ["acct-1", "acct-2"]) {
    const v = view(accounts, id);
    assert.equal(v.signIn.blocked, NO_GOOGLE, id);
    assert.equal(v.disconnect.blocked, null, id);
  }
  assert.equal(view(accounts, "acct-1").refresh.blocked, NO_GOOGLE);
  const sent = host.raw.length;
  assert.equal(accounts.connectNew(), false);
  assert.equal(accounts.signIn("acct-1"), false);
  assert.equal(accounts.signIn("acct-2"), false);
  assert.equal(accounts.refresh("acct-1"), false);
  assert.equal(host.raw.length, sent, "nothing is sent");
  assert.equal(accounts.askDisconnect("acct-2"), true);
  assert.equal(accounts.disconnect("acct-2", true), true, "a disconnect is answered in every run");
  assert.equal(view(accounts, "acct-2").signIn.blocked, ASKING, "in flight comes first");
  assert.equal(accounts.connect.blocked, NO_GOOGLE_CONNECT);
  host.state({ name: "disconnected", reason: "exited", detail: "exit code 1" });
  assert.notEqual(model.notReadyText, null);
  assert.equal(accounts.connect.blocked, model.notReadyText, "the model's not-ready text comes before it");
  assert.equal(view(accounts, "acct-1").signIn.blocked, model.notReadyText);
});

test("with Google: the controls are not held for it", () => {
  const { accounts } = live();
  assert.equal(accounts.connect.blocked, null);
  for (const id of ["acct-1", "acct-2"]) {
    const v = view(accounts, id);
    assert.deepEqual([v.signIn.blocked, v.refresh.blocked, v.disconnect.blocked], [null, null, null], id);
  }
});

test("A: in a run without Google the broker's own words for connect_google and refresh_calendars are shown after the command's", () => {
  // These presses reach the broker only while it lists the capability, so this broker lists it and answers as one without Google.
  const { host, accounts, announced } = live();
  accounts.connectNew();
  host.fail("connect_google", { ...UNKNOWN, message: "This run of Fabric Calendar is not set up for Google, so it cannot start a sign-in. Nothing was changed." });
  assert.equal(accounts.connect.problem,
    "The broker did not start the sign-in: This run of Fabric Calendar is not set up for Google, so it cannot start a sign-in. Nothing was changed.");
  assert.equal(announced.at(-1), accounts.connect.problem);
  accounts.refresh("acct-1");
  host.fail("refresh_calendars", { ...UNKNOWN, message: "This run of Fabric Calendar is not set up for Google, so it cannot list calendars. Nothing was changed." });
  assert.equal(view(accounts, "acct-1").refresh.problem,
    "The broker did not ask for the list: This run of Fabric Calendar is not set up for Google, so it cannot list calendars. Nothing was changed.");
  assert.equal(view(accounts, "acct-1").refresh.result, null);
});

// ---- The rule checker and the list of calendars ----

test("the words for an account whose calendars wait for the rule checker are the specification's", () => {
  assert.equal(NOT_LISTED_SOON, "Fabric has not listed this account's calendars yet. It asks Google for them only while the rule checker runs, and lists them by itself as soon as the rule checker is ready.");
  assert.equal(NOT_LISTED_NEXT_START, "Fabric has not listed this account's calendars. It asks Google for them only while the rule checker runs, and the rule checker does not run in this run. They are listed after Fabric Calendar starts again with the rule checker running.");
  assert.equal(LIST_NOT_NEEDED, "Not needed now: Fabric lists the calendars by itself as soon as the rule checker is ready.");
  assert.equal(LIST_NEEDS_RULE_CHECKER, "Fabric asks Google for the list only while the rule checker runs.");
  assert.equal(CONNECT_SOON, "The rule checker is not ready yet. That does not stop a sign-in, and Fabric lists the account's calendars as soon as it is ready.");
  assert.equal(CONNECT_NEXT_START, "The rule checker does not run in this run. That does not stop a sign-in, but the account's calendars are listed only after Fabric Calendar starts again with the rule checker running.");
});

test("a connected account with no calendar: a line by whether a list can start, after the other lines; none with a calendar or without Google", () => {
  const empty = account("connected", "owner@example.com", []);
  const at = (listing: Run["listing"], google = true): Run => ({ google, listing });
  assert.deepEqual(connectionLines(empty, CLEAN, ZONE, at("soon")), [NOT_LISTED_SOON]);
  assert.deepEqual(connectionLines(empty, CLEAN, ZONE, at("next_start")), [NOT_LISTED_NEXT_START]);
  assert.deepEqual(connectionLines(empty, CLEAN, ZONE, at("now")), []);
  assert.deepEqual(connectionLines(empty, CLEAN, ZONE, at(null)), []);
  assert.deepEqual(connectionLines(account("connected"), CLEAN, ZONE, at("soon")), [], "the account has a calendar");
  assert.deepEqual(connectionLines(empty, CLEAN, ZONE, at("soon", false)), [], "without Google");
  assert.deepEqual(connectionLines(empty, CLEAN, ZONE, at("next_start", false)), []);
  assert.deepEqual(connectionLines(account("reauthentication_required", "owner@example.com", []), CLEAN, ZONE, at("soon")), [REAUTH_LINE], "only while connected");
  assert.deepEqual(connectionLines(empty, { ...CLEAN, refresh_token_ends_at: "2027-05-20T15:00:00.000Z" }, ZONE, at("next_start")),
    [endsLine("Thursday, May 20, 2027 at 10:00 AM Central Daylight Time"), NOT_LISTED_NEXT_START]);
});

// A live model whose acct-1 is connected with no calendar, with this rule checker.
function liveAt(prover: Health["prover"], problem: Health["prover_problem"], hello: unknown = HELLO_GOOGLE) {
  return live({ ...RICH, health: { ...RICH.health, prover, prover_problem: problem }, accounts: [{ ...ACCT_1, calendars: [] }, ACCT_2] }, hello);
}

test("by the rule checker: the account's line, List the calendars again and the warning beside Connect a Google account", () => {
  const rows: [Health["prover"], Health["prover_problem"], string | null, string | null, string | null][] = [
    ["ready", null, null, null, null],
    ["starting", null, NOT_LISTED_SOON, LIST_NOT_NEEDED, CONNECT_SOON],
    ["unavailable", "failed_will_retry", NOT_LISTED_SOON, LIST_NOT_NEEDED, CONNECT_SOON],
    ["unavailable", "not_configured", NOT_LISTED_NEXT_START, LIST_NEEDS_RULE_CHECKER, CONNECT_NEXT_START],
    ["unavailable", "not_installed", NOT_LISTED_NEXT_START, LIST_NEEDS_RULE_CHECKER, CONNECT_NEXT_START],
    ["unavailable", "failed", NOT_LISTED_NEXT_START, LIST_NEEDS_RULE_CHECKER, CONNECT_NEXT_START],
    ["unavailable", "wrong_rules", NOT_LISTED_NEXT_START, LIST_NEEDS_RULE_CHECKER, CONNECT_NEXT_START],
    ["unavailable", null, NOT_LISTED_NEXT_START, LIST_NEEDS_RULE_CHECKER, CONNECT_NEXT_START],
  ];
  for (const [prover, problem, line, refresh, warning] of rows) {
    const row = `${prover} ${problem}`;
    const { host, accounts } = liveAt(prover, problem);
    const v = view(accounts, "acct-1");
    if (line !== null) assert.equal(v.lines.at(-1), line, `${row}: after the other lines`);
    assert.equal(v.lines.filter((l) => l === NOT_LISTED_SOON || l === NOT_LISTED_NEXT_START).length, line === null ? 0 : 1, row);
    assert.equal(v.refresh.blocked, refresh, row);
    assert.equal(accounts.connect.warning, warning, row);
    assert.equal(accounts.connect.blocked, null, `${row}: the rule checker does not stop a sign-in`);
    assert.equal(v.signIn.blocked, null, row);
    assert.equal(view(accounts, "acct-2").lines.some((l) => l === NOT_LISTED_SOON || l === NOT_LISTED_NEXT_START), false, `${row}: not for an account that is not connected`);
    const sent = host.raw.length;
    assert.equal(accounts.refresh("acct-1"), refresh === null, row);
    if (refresh !== null) assert.equal(host.raw.length, sent, `${row}: nothing is sent`);
  }
});

test("by the rule checker, without Google: the reasons of a run without Google say enough", () => {
  for (const [prover, problem] of [["starting", null], ["unavailable", "failed"], ["ready", null]] as const) {
    const { accounts } = liveAt(prover, problem, HELLO_RESULT);
    const v = view(accounts, "acct-1");
    assert.equal(v.lines.some((l) => l === NOT_LISTED_SOON || l === NOT_LISTED_NEXT_START), false, prover);
    assert.equal(v.refresh.blocked, NO_GOOGLE, prover);
    assert.equal(accounts.connect.warning, null, prover);
    assert.equal(accounts.connect.blocked, NO_GOOGLE_CONNECT, prover);
  }
});

// ---- A disconnect in a run that cannot reach Google ----

test("a disconnected account's line in a run with and without Google", () => {
  for (const r of REVOCATIONS) {
    const p = { ...CLEAN, revocation: r };
    assert.deepEqual(connectionLines(account("disconnected"), p, ZONE, GOOGLE), [REVOCATION_TEXT[r]], r);
    const without = r === "not_requested" || r === "pending" ? REVOCATION_TEXT_WITHOUT_GOOGLE[r] : REVOCATION_TEXT[r];
    assert.deepEqual(connectionLines(account("disconnected"), p, ZONE, WITHOUT_GOOGLE), [without], r);
  }
  const { accounts, notice } = live(RICH, HELLO_RESULT);
  notice({ kind: "account", account: { ...ACCT_1, revision: 5, state: "disconnected" } });
  assert.equal(view(accounts, "acct-1").lines[0], REVOCATION_TEXT_WITHOUT_GOOGLE.pending, "the rich snapshot's acct-1 carries pending");
});

test("the two notes of the disconnect question, in a run with and without Google", () => {
  const withGoogle = view(live().accounts, "acct-1").disconnect;
  assert.deepEqual([withGoogle.hereNote, withGoogle.googleNote], [DISCONNECT_HERE_NOTE, DISCONNECT_GOOGLE_NOTE]);
  const without = view(live(RICH, HELLO_RESULT).accounts, "acct-1").disconnect;
  assert.deepEqual([without.hereNote, without.googleNote], [DISCONNECT_HERE_NOTE_WITHOUT_GOOGLE, DISCONNECT_GOOGLE_NOTE_WITHOUT_GOOGLE]);
});
