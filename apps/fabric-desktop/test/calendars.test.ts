// The Accounts and calendars screen's model (calendars.ts) against the fake host: the form from an
// account's record, ticking, the Agent Drafts choices, what a save sends and each answer, and the
// record changing underneath. No browser, no DOM.
import assert from "node:assert/strict";
import { test } from "node:test";
import type { Account, OwnerError, Snapshot } from "../../../contracts/desktop/v1/typescript/src/contract.ts";
import {
  BAD_DRAFTS, CHANGED_WHILE_CHOOSING, CalendarsModel, DRAFTS_DROPPED, DRAFTS_GONE, DRAFTS_LEGEND, INTRO, NONE, NOTHING_CHANGED, NO_CALENDAR, SAVED, SAVE_BUTTON,
  SAVE_CONFLICT, SAVE_NOTE, SAVE_NOT_FOUND, SAVE_NOT_KNOWN, SAVE_REFUSED, SAVING, SELECTED_LEGEND, savedText,
} from "../ui/src/calendars.ts";
import type { AccountForm } from "../ui/src/calendars.ts";
import { NO_WRITE_LINE } from "../ui/src/text.ts";
import { assertRequestsValid, connect, details, fixture, flush, setup } from "./support.ts";

const RICH: Snapshot = fixture("accept-owner-response-get-snapshot-rich.json").result;
const CONFLICT: OwnerError = fixture("accept-owner-response-error-conflict.json").error; // current_revision 8
const CONFLICT_10: OwnerError = { ...fixture("accept-owner-response-error-conflict.json").error, detail: { current_revision: 10 } };
const UNKNOWN: OwnerError = fixture("accept-owner-response-error-unknown-method.json").error;
const SAVED_RESULT = fixture("accept-owner-response-select-calendars.json").result; // acct-1 at revision 5, Team schedule not selected
const FIFTH: Account = fixture("accept-owner-notice-account-writer-without-private-access.json").change.account; // acct-1 at revision 5
const ACCT_1 = RICH.accounts[0] as Account; // revision 4: Owner, Agent Drafts (the Agent Drafts calendar), Team schedule; all selected
const ACCT_2 = RICH.accounts[1] as Account; // revision 9: Work selected; Family (writer) and Holidays (reader) not
const invalid = (pointer: string): OwnerError => ({
  code: "invalid_params", message: "Refused by the test.", retryable: false, recovery: "report_problem", correlation_id: null, detail: { pointer },
});

// A live model on the rich snapshot (cursor 1287), nothing announced.
function live(snap: Snapshot = RICH) {
  const s = setup();
  connect(s.host, 1, snap);
  const pending = snap.requests.find((r) => r.status.state === "pending_approval");
  if (pending !== undefined) s.host.reply("get_request_details", details(pending));
  s.announced.length = 0;
  let sequence = snap.cursor;
  const account = (a: Account): void => s.host.notice(++sequence, { kind: "account", account: a });
  return { ...s, calendars: new CalendarsModel(s.model), account };
}

function form(calendars: CalendarsModel, id: string): AccountForm {
  const f = calendars.account(id);
  assert.ok(f !== null, `no form for ${id}`);
  return f;
}

const ticked = (f: AccountForm): string[] => f.calendars.filter((c) => c.ticked).map((c) => c.id);
const choices = (f: AccountForm): (string | null)[] => f.drafts.map((d) => d.id);
const chosen = (f: AccountForm): string | null | undefined => f.drafts.find((d) => d.chosen)?.id;
const count = (host: { methods(): string[] }, method: string): number => host.methods().filter((m) => m === method).length;

test("the screen's words are the specification's", () => {
  assert.equal(INTRO, "For each account, choose which calendars agents may use and which one is the Agent Drafts calendar. Some rules of a profile apply only to the Agent Drafts calendar.");
  assert.equal(SELECTED_LEGEND, "Calendars agents may use");
  assert.equal(DRAFTS_LEGEND, "Agent Drafts calendar");
  assert.equal(NONE, "None");
  assert.equal(SAVE_BUTTON, "Save the selection");
  assert.equal(SAVE_NOTE, "Saving changes nothing in your calendar account. Taking a calendar out ends the permissions that name it, and approvals that wait for it go out of date. Naming another Agent Drafts calendar, or none, makes approvals that wait for those calendars go out of date. Calls already allowed and not sent yet are checked again. To use a new calendar as Agent Drafts, create it in your calendar account first and then choose it here.");
  assert.equal(DRAFTS_DROPPED, "The Agent Drafts calendar was taken out of the selection, so none is named now.");
  assert.equal(DRAFTS_GONE, "The calendar you chose as Agent Drafts is no longer listed or is no longer one Fabric writes to, so none is named now.");
  assert.equal(CHANGED_WHILE_CHOOSING, "This account changed while you were choosing. The list shows the current calendars; check your choice before you save.");
  assert.equal(SAVED, "Saved.");
  assert.equal(savedText("owner@example.com"), "The calendars of owner@example.com were saved.");
  assert.equal(SAVE_CONFLICT, "This account changed just now, so nothing was saved. The list shows the current calendars; check your choice and save again.");
  assert.equal(BAD_DRAFTS, "The Agent Drafts calendar must be one of the selected calendars that Fabric writes to. Nothing was saved.");
  assert.equal(SAVE_NOT_FOUND, "The account or one of its calendars is no longer there, so nothing was saved. The list was read again.");
  assert.equal(SAVE_NOT_KNOWN, "It is not known whether the selection was saved. Saving again is safe.");
  assert.equal(SAVE_REFUSED, "The broker did not save the selection:");
  assert.equal(NO_CALENDAR, "No calendar is listed for this account.");
});

test("the form shows the account's record: its ticks, its Agent Drafts calendar, each calendar with its access", () => {
  const { calendars } = live();
  assert.deepEqual(calendars.accounts.map((f) => f.accountId), ["acct-1", "acct-2"], "the broker's order");
  const one = form(calendars, "acct-1");
  assert.equal(one.title, "owner@example.com");
  assert.equal(one.state, "Connected.");
  assert.deepEqual(one.calendars.map((c) => c.label), ["Owner: you own it", "Agent Drafts: you own it", "Team schedule: you can change its events"]);
  assert.deepEqual(ticked(one), ["cal-primary", "cal-drafts", "cal-team-shared"]);
  assert.deepEqual(one.drafts.map((d) => d.label), [NONE, "Owner", "Agent Drafts", "Team schedule"]);
  assert.equal(chosen(one), "cal-drafts");
  assert.equal(one.blocked, NOTHING_CHANGED, "held while nothing differs from the record");
  assert.equal(one.empty, null);
  const two = form(calendars, "acct-2");
  assert.equal(two.state, "Needs you to sign in again.");
  assert.deepEqual(ticked(two), ["cal-work-primary"]);
  assert.deepEqual(two.calendars.map((c) => c.label)[2], "Holidays: you can see its events");
  assert.deepEqual(choices(two), [null, "cal-work-primary"], "only ticked calendars that Fabric writes to");
  assert.equal(chosen(two), null);
});

test("ticking and unticking: the Agent Drafts choices follow; held again once nothing differs", () => {
  const { calendars } = live();
  calendars.tick("acct-2", "cal-family-shared", true);
  assert.deepEqual(ticked(form(calendars, "acct-2")), ["cal-work-primary", "cal-family-shared"]);
  assert.deepEqual(choices(form(calendars, "acct-2")), [null, "cal-work-primary", "cal-family-shared"]);
  assert.equal(form(calendars, "acct-2").blocked, null);
  calendars.tick("acct-2", "cal-holidays", true);
  assert.deepEqual(choices(form(calendars, "acct-2")), [null, "cal-work-primary", "cal-family-shared"], "a reader calendar can be selected, never Agent Drafts");
  calendars.chooseDrafts("acct-2", "cal-holidays");
  assert.equal(chosen(form(calendars, "acct-2")), null, "not a choice");
  calendars.chooseDrafts("acct-2", "cal-family-shared");
  assert.equal(chosen(form(calendars, "acct-2")), "cal-family-shared");
  calendars.chooseDrafts("acct-2", null);
  calendars.tick("acct-2", "cal-holidays", false);
  calendars.tick("acct-2", "cal-family-shared", false);
  assert.equal(form(calendars, "acct-2").blocked, NOTHING_CHANGED);
  calendars.tick("acct-2", "cal-unknown", true);
  assert.deepEqual(ticked(form(calendars, "acct-2")), ["cal-work-primary"], "a calendar the record does not list is not taken");
});

test("an Agent Drafts choice needs a ticked calendar: one not ticked is not taken", () => {
  const { calendars } = live();
  calendars.chooseDrafts("acct-2", "cal-family-shared");
  assert.equal(chosen(form(calendars, "acct-2")), null);
  assert.equal(form(calendars, "acct-2").blocked, NOTHING_CHANGED);
});

test("unticking the Agent Drafts calendar names none, says so and announces it", () => {
  const { calendars, announced } = live();
  calendars.tick("acct-1", "cal-drafts", false);
  const f = form(calendars, "acct-1");
  assert.equal(chosen(f), null);
  assert.deepEqual(choices(f), [null, "cal-primary", "cal-team-shared"]);
  assert.equal(f.dropped, DRAFTS_DROPPED);
  assert.deepEqual(announced, [DRAFTS_DROPPED]);
  assert.deepEqual(calendars.params("acct-1"), { account_id: "acct-1", expected_revision: 4, selected: ["cal-primary", "cal-team-shared"], agent_drafts: null });
  calendars.tick("acct-1", "cal-drafts", true);
  assert.equal(form(calendars, "acct-1").dropped, null, "the line goes with the next choice");
  assert.equal(chosen(form(calendars, "acct-1")), null, "ticking it again does not name it again");
  calendars.tick("acct-1", "cal-primary", false);
  assert.deepEqual(announced, [DRAFTS_DROPPED], "unticking another calendar says nothing");
});

test("the fifth access level: it can be selected, shows its line, and is never an Agent Drafts choice", () => {
  const { calendars, account } = live();
  account(FIFTH);
  const f = form(calendars, "acct-1");
  const family = f.calendars.find((c) => c.id === "cal-family");
  assert.deepEqual(family, {
    id: "cal-family", label: "Family: you can change its events, but you see private ones without their details", line: NO_WRITE_LINE, ticked: false,
  });
  assert.equal(f.calendars.find((c) => c.id === "cal-primary")?.line, null);
  calendars.tick("acct-1", "cal-family", true);
  assert.deepEqual(choices(form(calendars, "acct-1")), [null, "cal-primary"]);
  calendars.chooseDrafts("acct-1", "cal-family");
  assert.equal(chosen(form(calendars, "acct-1")), null);
  assert.deepEqual(calendars.params("acct-1"), { account_id: "acct-1", expected_revision: 5, selected: ["cal-primary", "cal-family"], agent_drafts: null });
});

test("a record whose Agent Drafts calendar Fabric does not write to: the form shows None, and saving sends null", () => {
  const { host, calendars, account, model } = live();
  const fault: Account = {
    ...FIFTH, revision: 6,
    calendars: FIFTH.calendars.map((c) => (c.calendar_id === "cal-family" ? { ...c, selected: true, agent_drafts: true } : c)),
  };
  account(fault);
  const f = form(calendars, "acct-1");
  assert.equal(chosen(f), null);
  assert.deepEqual(ticked(f), ["cal-primary", "cal-family"]);
  assert.equal(f.dropped, null, "a record is shown as it is: nothing was taken out");
  assert.equal(f.blocked, null, "the record differs from what the form can show, so it can be saved");
  assert.ok(calendars.save("acct-1"));
  assert.deepEqual(host.last("select_calendars").params, { account_id: "acct-1", expected_revision: 6, selected: ["cal-primary", "cal-family"], agent_drafts: null });
  assert.equal(model.accounts.get("acct-1")?.revision, 6);
  assertRequestsValid(host);
});

test("save: the whole selection with the account's revision; done says Saved; the account comes from the broker's change, not the answer", () => {
  const { host, calendars, announced, account } = live();
  assert.equal(calendars.save("acct-1"), false, "held while nothing differs");
  calendars.tick("acct-1", "cal-team-shared", false);
  assert.ok(calendars.save("acct-1"));
  assert.deepEqual(host.last("select_calendars").params, {
    account_id: "acct-1", expected_revision: 4, selected: ["cal-primary", "cal-drafts"], agent_drafts: "cal-drafts",
  });
  assert.equal(form(calendars, "acct-1").blocked, SAVING);
  assert.equal(calendars.save("acct-1"), false, "a second press does nothing");
  assert.equal(count(host, "select_calendars"), 1);
  host.reply("select_calendars", SAVED_RESULT);
  let f = form(calendars, "acct-1");
  assert.equal(f.result, SAVED);
  assert.equal(f.note, null);
  assert.deepEqual(announced, [savedText("owner@example.com")]);
  assert.deepEqual(ticked(f), ["cal-primary", "cal-drafts", "cal-team-shared"], "the answer's account is not taken: the page holds revision 4");
  account(SAVED_RESULT.account);
  f = form(calendars, "acct-1");
  assert.deepEqual(ticked(f), ["cal-primary", "cal-drafts"], "the broker's change is");
  assert.equal(f.blocked, NOTHING_CHANGED);
  assert.equal(f.changed, null);
  assert.equal(f.result, SAVED);
  calendars.tick("acct-1", "cal-primary", false);
  assert.equal(form(calendars, "acct-1").result, null, "a new choice clears it");
  assertRequestsValid(host);
});

test("save: conflict keeps the choices and reads the current state unless the page holds it; the newer record is not said twice", () => {
  const { host, calendars, announced, model } = live();
  calendars.tick("acct-2", "cal-family-shared", true);
  calendars.save("acct-2");
  let snapshots = count(host, "get_snapshot");
  host.fail("select_calendars", CONFLICT_10);
  assert.equal(form(calendars, "acct-2").note, SAVE_CONFLICT);
  assert.deepEqual(announced, [SAVE_CONFLICT]);
  assert.equal(count(host, "get_snapshot"), snapshots + 1, "the page held revision 9, the broker 10: read again");
  assert.deepEqual(ticked(form(calendars, "acct-2")), ["cal-work-primary", "cal-family-shared"]);
  host.reply("get_snapshot", { ...RICH, accounts: [ACCT_1, { ...ACCT_2, revision: 10 }] });
  host.reply("subscribe", { cursor: RICH.cursor });
  assert.equal(model.ready, true);
  const after = form(calendars, "acct-2");
  assert.deepEqual(ticked(after), ["cal-work-primary", "cal-family-shared"]);
  assert.equal(after.changed, null, "the conflict's note said it already");
  assert.deepEqual(announced, [SAVE_CONFLICT]);
  assert.equal(calendars.params("acct-2")?.expected_revision, 10);
  calendars.save("acct-2");
  snapshots = count(host, "get_snapshot");
  host.fail("select_calendars", CONFLICT);
  assert.equal(count(host, "get_snapshot"), snapshots, "the page holds revision 10, newer than 8: nothing to read");
});

test("save: invalid_params, not_found, a refusal, unknown_method and no answer each say so; not_found reads the state again", async () => {
  const { host, calendars, announced } = live();
  calendars.tick("acct-2", "cal-family-shared", true);
  calendars.save("acct-2");
  host.fail("select_calendars", invalid("/params/agent_drafts"));
  assert.equal(form(calendars, "acct-2").note, BAD_DRAFTS);
  assert.equal(announced.at(-1), BAD_DRAFTS);

  const snapshots = count(host, "get_snapshot");
  calendars.save("acct-2");
  host.error("select_calendars", "not_found");
  assert.equal(form(calendars, "acct-2").note, SAVE_NOT_FOUND);
  assert.equal(announced.at(-1), SAVE_NOT_FOUND);
  assert.equal(count(host, "get_snapshot"), snapshots + 1);
  host.reply("get_snapshot", RICH);
  host.reply("subscribe", { cursor: RICH.cursor });
  assert.deepEqual(ticked(form(calendars, "acct-2")), ["cal-work-primary", "cal-family-shared"], "the same record: the choices stay");

  calendars.save("acct-2");
  host.error("select_calendars", "internal");
  assert.equal(form(calendars, "acct-2").note, `${SAVE_REFUSED} Refused by the test.`);

  calendars.save("acct-2");
  host.fail("select_calendars", UNKNOWN);
  assert.equal(form(calendars, "acct-2").note, `${SAVE_REFUSED} approve_all is not a method of the owner channel.`, "the broker's message, as for any refusal");
  assert.equal(announced.at(-1), form(calendars, "acct-2").note);
  assert.equal(form(calendars, "acct-2").result, null);
  assert.deepEqual(ticked(form(calendars, "acct-2")), ["cal-work-primary", "cal-family-shared"], "the choices stay");

  host.refusal = { kind: "io", detail: "broken pipe" };
  calendars.save("acct-2");
  const first = host.last("select_calendars").id;
  await flush();
  assert.equal(form(calendars, "acct-2").note, `${SAVE_NOT_KNOWN} (it could not be sent (broken pipe))`);
  host.refusal = null;
  calendars.save("acct-2");
  assert.equal(host.last("select_calendars").id, first, "saving again is the same command");
});

test("the record changes underneath without unsaved choices: the form follows it and says nothing", () => {
  const { calendars, announced, account } = live();
  account({ ...ACCT_2, revision: 10, calendars: ACCT_2.calendars.map((c) => ({ ...c, selected: true })) });
  const f = form(calendars, "acct-2");
  assert.deepEqual(ticked(f), ["cal-work-primary", "cal-family-shared", "cal-holidays"]);
  assert.equal(f.changed, null);
  assert.deepEqual(announced, []);
});

test("the record changes underneath with unsaved choices: ticks kept, gone ones dropped, new ones not ticked, and it is said", () => {
  const { calendars, announced, account } = live();
  calendars.tick("acct-2", "cal-family-shared", true);
  calendars.tick("acct-2", "cal-holidays", true);
  account({
    ...ACCT_2, revision: 10,
    calendars: [
      { calendar_id: "cal-work-primary", name: "Work (renamed)", access: "owner", selected: true, agent_drafts: false },
      { calendar_id: "cal-family-shared", name: "Family", access: "reader", selected: false, agent_drafts: false },
      { calendar_id: "cal-new", name: "New", access: "owner", selected: true, agent_drafts: false },
    ],
  });
  const f = form(calendars, "acct-2");
  assert.deepEqual(f.calendars.map((c) => c.label), ["Work (renamed): you own it", "Family: you can see its events", "New: you own it"]);
  assert.deepEqual(ticked(f), ["cal-work-primary", "cal-family-shared"], "Holidays is gone; New is not ticked");
  assert.deepEqual(choices(f), [null, "cal-work-primary"], "Family is no longer written to");
  assert.equal(f.changed, CHANGED_WHILE_CHOOSING);
  assert.deepEqual(announced, [CHANGED_WHILE_CHOOSING]);
  assert.deepEqual(calendars.params("acct-2"), { account_id: "acct-2", expected_revision: 10, selected: ["cal-work-primary", "cal-family-shared"], agent_drafts: null });
});

test("the record changes underneath: an Agent Drafts choice that is gone or no longer written to falls to None", () => {
  const { calendars, announced, account } = live();
  calendars.chooseDrafts("acct-1", "cal-team-shared");
  account({ ...ACCT_1, revision: 5, calendars: ACCT_1.calendars.map((c) => (c.calendar_id === "cal-team-shared" ? { ...c, access: "writer_without_private_access" } : c)) });
  let f = form(calendars, "acct-1");
  assert.equal(chosen(f), null);
  assert.equal(f.dropped, DRAFTS_GONE, "the owner took nothing out: the record changed");
  assert.equal(f.changed, CHANGED_WHILE_CHOOSING);
  assert.deepEqual(announced, [`${CHANGED_WHILE_CHOOSING} ${DRAFTS_GONE}`], "one announcement, so neither replaces the other");
  calendars.chooseDrafts("acct-1", "cal-primary");
  account({ ...ACCT_1, revision: 6, calendars: ACCT_1.calendars.filter((c) => c.calendar_id !== "cal-primary") });
  f = form(calendars, "acct-1");
  assert.equal(chosen(f), null);
  assert.deepEqual(ticked(f), ["cal-drafts", "cal-team-shared"]);
  assert.equal(f.dropped, DRAFTS_GONE, "no longer listed");
  assert.equal(announced.at(-1), `${CHANGED_WHILE_CHOOSING} ${DRAFTS_GONE}`);
  calendars.tick("acct-1", "cal-drafts", true);
  calendars.chooseDrafts("acct-1", "cal-drafts");
  calendars.tick("acct-1", "cal-drafts", false);
  assert.equal(form(calendars, "acct-1").dropped, DRAFTS_DROPPED, "the owner's own untick keeps its own sentence");
  assert.equal(announced.at(-1), DRAFTS_DROPPED);
});

test("unsaved choices stay while the broker is away and when it is back with the same record", () => {
  const { host, calendars, model } = live();
  calendars.tick("acct-2", "cal-family-shared", true);
  host.state({ name: "disconnected", reason: "exited", detail: "exit code 1" });
  assert.equal(form(calendars, "acct-2").blocked, model.notReadyText);
  assert.ok(model.notReadyText !== null);
  assert.deepEqual(ticked(form(calendars, "acct-2")), ["cal-work-primary", "cal-family-shared"]);
  assert.equal(calendars.save("acct-2"), false);
  connect(host, 2, RICH);
  const f = form(calendars, "acct-2");
  assert.deepEqual(ticked(f), ["cal-work-primary", "cal-family-shared"]);
  assert.equal(f.changed, null);
  assert.equal(f.blocked, null);
});

test("an account with no calendar says so", () => {
  const { calendars, account } = live();
  account({ account_id: "acct-3", revision: 1, state: "connected", email: null, calendars: [] });
  const f = form(calendars, "acct-3");
  assert.equal(f.title, "Account acct-3");
  assert.equal(f.empty, NO_CALENDAR);
  assert.deepEqual(f.calendars, []);
  assert.deepEqual(choices(f), [null]);
  assert.equal(f.blocked, NOTHING_CHANGED);
});

test("two accounts keep separate forms: their own choices, their own save and their own result", () => {
  const { host, calendars } = live();
  calendars.tick("acct-2", "cal-family-shared", true);
  assert.equal(form(calendars, "acct-1").blocked, NOTHING_CHANGED, "a choice in one account changes nothing in the other");
  calendars.tick("acct-1", "cal-team-shared", false);
  calendars.save("acct-2");
  assert.equal(form(calendars, "acct-2").blocked, SAVING);
  assert.equal(form(calendars, "acct-1").blocked, null, "a save of the other account does not hold this one");
  host.fail("select_calendars", UNKNOWN);
  assert.equal(form(calendars, "acct-2").note, `${SAVE_REFUSED} approve_all is not a method of the owner channel.`);
  assert.equal(form(calendars, "acct-1").note, null);
  assert.deepEqual(ticked(form(calendars, "acct-1")), ["cal-primary", "cal-drafts"]);
  assert.deepEqual(host.last("select_calendars").params.account_id, "acct-2");
});
