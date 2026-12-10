// The words on the page: dates name their zone, and the card's facts come in reading order.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import {
  ACCOUNT_STATES, AGENT_CHANNEL_PROBLEMS, AGENT_CHANNEL_STATES, AGENT_CLIENTS, CALENDAR_ACCESS, CONNECT_PROBLEMS, DURATION_KINDS, GRANT_END_REASONS,
  LIST_PROBLEMS, NOTIFICATIONS, OWNER_RESOLUTION_REASONS, PROVER_PROBLEMS, REQUEST_STATES, REVOCATIONS, SYSTEM_ACTION_KINDS, TOOL_NAMES,
  UNDECIDED_REASONS,
} from "../../../contracts/desktop/v1/typescript/src/contract.ts";
import type { Account, Action, Grant, ProofReport, RecipientSet, Request, RequestDetails, SendUpdates, Snapshot, SystemProofReport } from "../../../contracts/desktop/v1/typescript/src/contract.ts";
import { CONTRACT_ROOT } from "../../../contracts/desktop/v1/typescript/src/judge.ts";
import * as agentWords from "../ui/src/agents.ts";
import * as calendarWords from "../ui/src/calendars.ts";
import * as accountWords from "../ui/src/accounts.ts";
import { ATTENTION_LINK, attention, channelCauseText, channelText } from "../ui/src/status.ts";
import { approvalAllows, destinationNotice } from "../ui/src/agents.ts";
import {
  ACCESS_TEXT, ACCOUNT_TEXT, AGENTS_LINK_LINE, AGENT_CHANNEL_PROBLEM, ALL_SELECTED_CALENDARS, GIVEN_AT_APPROVAL, GIVEN_BY_TEST_BUILD, NO_APPROVED_AGENT,
  PROVER_NOT_READY_REQUESTS, PROVER_STARTING_TEXT, proverUnavailableText,
  SESSION_NOTE, grantTitle, requestStateLine, AGENT_CHANNEL_TEXT, AGENT_CLIENT_TEXT, ALLOWED_TEXT, ATTEMPT_TEXT, CONNECT_PROBLEM_TEXT,
  DURATIONS, DURATION_NOTE, DURATION_ONLY, DURATION_TEXT, GRANT_END_TEXT, LIST_PROBLEM_TEXT, NOTIFICATION_TEXT, OWNER_CAN_DO, OWNER_RESOLUTION_REASON,
  PROOF_OUTCOME, PROOF_PURPOSE, PROVER_PROBLEM, PROVER_PROBLEM_UNKNOWN, PROVER_TEXT, REVOCATION_TEXT, REVOCATION_TEXT_WITHOUT_GOOGLE, revocationText, STATE_TEXT, STORE_TEXT, SYSTEM_ACTION_TEXT,
  UNDECIDED_REASON, UNDECIDED_REASON_UNKNOWN,
  ALLOWED_HEADING, BEFORE_TERMS, CARD_ALL_SELECTED, LIST_LASTING, LIST_NO_LIST, LIST_ONE_REQUEST, LIST_ONLY_WHILE, LIST_SEES, LIST_SEES_TERM,
  MORE_RELEASES, NO_RELEASE, READ_GRANT_CONSUMED, READ_GRANT_HELD, READ_GRANT_TAKEN_BACK, READ_RESULT_KEPT, termValues, OWNER_RESOLUTION_REASON_UNKNOWN, RELEASES_HEADING, RELEASE_TEXT, RESOLUTION_TEXT, RESOLVE_BACK, RESOLVE_CONFIRM,
  RESOLVE_DONE, RESOLVE_NOTE, RESOLVE_NOT_KNOWN, RESOLVE_ONLY_APPLIED, RESOLVE_QUESTION, RESOLVE_REFUSED, RESOLVE_STALE, RETURNED_HEADING,
  RETURNED_MISSING, RETURNED_TERMS, SEEN_TERMS, WHY_ASKED_TERM, ACCOUNTS_LINK_LINE, NO_WRITE_LINE, accessLine, accountTitle, calendarsFact, listCardLines, releaseLine, resolveAnswer,
  MORE_SYSTEM_PROOFS, NOTIFICATION_TERM, SYSTEM_PROOFS_HEADING, SYSTEM_PROOF_OUTCOME, SYSTEM_PROOF_PROVER, systemProofLine,
  CHANNEL_DOWN, CHANNEL_UP, VERDICT_TEXT, bannerText, cardFacts, changeText, durationWithin, formatInstant, lastingCoversText, proofFacts, scopeFacts, stateText, termText,
} from "../ui/src/text.ts";
import { assertValid, connect, details, request, setup, snapshot } from "./support.ts";

test("an instant is shown in the given zone, with the zone named", () => {
  assert.equal(formatInstant("2026-11-20T16:00:00.000Z", "America/Chicago"), "Friday, November 20, 2026 at 10:00 AM Central Standard Time");
});

test("the card's facts: who asks, the agent's words marked untrusted, the operation, then who is notified", () => {
  const details = JSON.parse(readFileSync(`${CONTRACT_ROOT}fixtures/messages/accept-owner-response-get-request-details-full-invitation.json`, "utf8")).value.result;
  const facts = cardFacts(details, { agents: new Map(), accounts: new Map(), zone: "America/Chicago" }, details.request.status.state);
  const terms = facts.map((f) => f.term);
  assert.equal(terms[0], "Who asks");
  assert.equal(terms[1], "Where its data goes");
  assert.equal(facts[2]?.untrusted, true);
  assert.deepEqual(facts[2]?.values, ["Invite the team to the planning meeting."]);
  assert.equal(terms[3], "What it wants to do");
  assert.deepEqual(facts.find((f) => f.term === "Guests after the change")?.values, ["ally@example.net", "stranger@example.org"]);
  assert.equal(terms.at(-1), "Who is notified");
  assert.deepEqual(facts.at(-1)?.values, ["Everyone invited gets an email."]);
});

test("every account state, calendar access, health value, rule checker cause and undecided reason has words", () => {
  const all: [Record<string, string>, readonly string[]][] = [
    [ACCOUNT_TEXT, ACCOUNT_STATES], [ACCESS_TEXT, CALENDAR_ACCESS],
    [PROVER_TEXT, ["ready", "starting", "unavailable"]], [STORE_TEXT, ["ready", "locked", "keychain_refused"]],
    [PROVER_PROBLEM, PROVER_PROBLEMS], [UNDECIDED_REASON, UNDECIDED_REASONS],
    [SYSTEM_ACTION_TEXT, SYSTEM_ACTION_KINDS], [CONNECT_PROBLEM_TEXT, CONNECT_PROBLEMS], [LIST_PROBLEM_TEXT, LIST_PROBLEMS], [REVOCATION_TEXT, REVOCATIONS],
    [NOTIFICATION_TEXT, NOTIFICATIONS], [AGENT_CHANNEL_TEXT, AGENT_CHANNEL_STATES], [AGENT_CHANNEL_PROBLEM, AGENT_CHANNEL_PROBLEMS],
    [OWNER_RESOLUTION_REASON, OWNER_RESOLUTION_REASONS], [AGENT_CLIENT_TEXT, AGENT_CLIENTS],
  ];
  for (const [words, values] of all) {
    assert.deepEqual(Object.keys(words).sort(), [...values].sort());
    for (const v of values) assert.ok((words[v] ?? "").length > 0, v);
  }
});

const message = (name: string): any => JSON.parse(readFileSync(`${CONTRACT_ROOT}fixtures/messages/${name}`, "utf8")).value;

test("every grant end reason, proof outcome and purpose, rule verdict and attempt outcome has words", () => {
  const all: [Record<string, string>, readonly string[]][] = [
    [GRANT_END_TEXT, GRANT_END_REASONS],
    [PROOF_OUTCOME, ["permit", "need_approval", "block", "undecided"] satisfies ProofReport["outcome"][]],
    [PROOF_PURPOSE, ["classification", "fresh_permit"] satisfies ProofReport["purpose"][]],
    [VERDICT_TEXT, ["holds", "fails", "undecided"]],
    [ATTEMPT_TEXT, ["applied", "transient_failure", "terminal_failure", "outcome_unknown"]],
    [SYSTEM_PROOF_OUTCOME, ["permit", "need_approval", "block", "undecided"] satisfies SystemProofReport["outcome"][]],
    [SYSTEM_PROOF_PROVER, ["isabelle", "synthetic"] satisfies SystemProofReport["prover_kind"][]],
  ];
  for (const [words, values] of all) {
    assert.deepEqual(Object.keys(words).sort(), [...values].sort());
    for (const v of values) assert.ok((words[v] ?? "").length > 0, v);
  }
  assert.deepEqual([PROOF_OUTCOME.permit, PROOF_OUTCOME.need_approval, PROOF_OUTCOME.block, PROOF_OUTCOME.undecided],
    ["Allowed", "Needs your approval", "Blocked", "Not decided"]);
});

test("a permission's heading: the operations, then how long it lasts; a session's end in its new words", () => {
  const rich: Snapshot = message("accept-owner-response-get-snapshot-rich.json").result;
  assert.deepEqual(rich.grants.map((g) => grantTitle(g)), [
    "Create an event, for one request",
    "Read the details of events; Read the result of an earlier request, until this agent's current session ends",
    "Change who is invited to an event; Change an event, until you take it back",
  ]);
  assert.equal(GRANT_END_TEXT.session_disconnected, "The agent's session ended: the agent disconnected, or another copy of its program connected in its place.");
  assert.deepEqual(AGENTS_LINK_LINE.join(""), "Each agent, its Pause control and the permissions you gave it are under Agents.");
  assert.equal(requestStateLine(request("dispatching", 3)), "Create an event: Being sent to the calendar.");
});

test("a request's state line words the state by the request's tool", () => {
  const list: Request = { ...request("completed", 6), tool: "fabric_calendar_list", account_id: null };
  assert.equal(requestStateLine(list),
    "See the names of your calendars: Done: the list of your selected calendars was released to the agent.");
  assert.equal(requestStateLine(request("applied", 6)), `Create an event: ${STATE_TEXT.applied}.`);
});

test("each grant term in words", () => {
  const digest = `sha256:${"a".repeat(64)}` as const;
  assert.equal(termText({ kind: "one_request", action_digest: digest }, "Claude Code"), "Only the one request it was given for");
  assert.equal(termText({ kind: "session", session_id: "s" }, "Claude Code"), "Until Claude Code's session ends");
  assert.equal(termText({ kind: "until_revoked", expires_at: null }, "Claude Code"), "Until you take it back. It has no end date.");
});

test("how long a permission lasts: a read's one-request permission in force says how its result keeps it; any other one only its term", () => {
  const rich: Snapshot = message("accept-owner-response-get-snapshot-rich.json").result;
  const base = rich.grants[0] as Grant;
  const one = { kind: "one_request", action_digest: `sha256:${"a".repeat(64)}` } as const;
  const ended = { at: "2026-11-20T16:00:00.000Z", reason: "consumed" } as const;
  for (const tool of ["fabric_calendar_availability", "fabric_calendar_read"] as const) {
    const g: Grant = { ...base, tools: [tool], term: one, ended: null };
    assert.deepEqual(termValues(g, "Claude Code"), [termText(one, "Claude Code"), READ_GRANT_HELD, READ_GRANT_TAKEN_BACK], tool);
    assert.deepEqual(termValues({ ...g, ended }, "Claude Code"), [termText(one, "Claude Code")], tool);
  }
  for (const tool of TOOL_NAMES.filter((t) => t !== "fabric_calendar_availability" && t !== "fabric_calendar_read")) {
    assert.deepEqual(termValues({ ...base, tools: [tool], term: one, ended: null }, "Claude Code"), [termText(one, "Claude Code")], tool);
  }
  const session = { kind: "session", session_id: "s" } as const;
  assert.deepEqual(termValues({ ...base, tools: ["fabric_calendar_read"], term: session, ended: null }, "Claude Code"), ["Until Claude Code's session ends"]);
});

test("a scope in words: calendars by name, dates, fields, groups by name, who is notified", () => {
  const rich: Snapshot = message("accept-owner-response-get-snapshot-rich.json").result;
  const names = { agents: new Map(), accounts: new Map(rich.accounts.map((a) => [a.account_id, a])), zone: "America/Chicago" };
  const groups = new Map<string, RecipientSet>(rich.recipient_sets.map((r) => [r.recipient_set_id, r]));
  const grant = (id: string): Grant => {
    const g = rich.grants.find((x) => x.grant_id === id);
    assert.ok(g !== undefined);
    return g;
  };
  const words = (g: Grant) => Object.fromEntries(scopeFacts(g.scope, names, groups).map((f) => [f.term, f.values]));
  assert.deepEqual(words(grant("grant-6")), {
    Calendars: ["Team schedule (owner@example.com)"], Groups: ["Team", "Family (Google contacts)"],
    "Who is notified": ["Everyone invited gets an email."],
  });
  assert.deepEqual(words(grant("grant-5")), {
    Calendars: ["Owner (owner@example.com)"],
    Dates: ["From Friday, November 20, 2026 at 12:00 AM Central Standard Time until Saturday, November 21, 2026 at 12:00 AM Central Standard Time"],
    "What it may read": ["time, title"],
  });
  assert.deepEqual(words({ ...grant("grant-6"), scope: { ...grant("grant-6").scope, recipients: { kind: "recipient_sets", recipient_set_ids: ["gone"] } } }).Groups,
    ["A group this app does not know (gone)"]);
});

test("the card shows the event as it is now before the change", () => {
  const details = message("accept-owner-response-get-request-details-full-invitation.json").result;
  const facts = cardFacts(details, { agents: new Map(), accounts: new Map(), zone: "America/Chicago" }, details.request.status.state);
  const terms = facts.map((f) => f.term);
  assert.ok(terms.indexOf("Now: title") < terms.indexOf("Guests after the change"));
  assert.deepEqual(facts.find((f) => f.term === "Now: title")?.values, ["Q1 planning"]);
  assert.deepEqual(facts.find((f) => f.term === "Now: place")?.values, ["Room 4"]);
  assert.deepEqual(facts.find((f) => f.term === "Now: description")?.values, ["None"]);
  assert.deepEqual(facts.find((f) => f.term === "Guests now")?.values, ["owner@example.com (accepted)"]);
  assert.match(facts.find((f) => f.term === "Now: starts")?.values[0] ?? "", /2:00 PM Central Standard Time$/);
});

test("a proof without verdicts says so", () => {
  const p: ProofReport = message("accept-owner-response-get-proof-undecided-no-verdicts.json").result;
  const facts = proofFacts(p, "America/Chicago");
  assert.deepEqual(facts.find((f) => f.term === "Outcome")?.values, ["Not decided"]);
  assert.deepEqual(facts.find((f) => f.term === "Failing rule")?.values, ["None"]);
  assert.deepEqual(facts.find((f) => f.term === "Rules")?.values, ["The check gave no verdict on any rule."]);
  const permit = proofFacts(message("accept-owner-response-get-proof-permit.json").result, "America/Chicago");
  assert.deepEqual(permit.find((f) => f.term === "What it was for")?.values, ["The check just before carrying it out"]);
});

// ---- Cards of a practice run: the broker sends no event as it is now ----

const NAMES = { agents: new Map(), accounts: new Map(), zone: "America/Chicago" };
const EVENT = { event_id: "evt-practice-1", revision: "3181161784712000" };
const NO_CHANGES = { title: null, start: null, end: null, description: null, location: null };

// Waiting details of this action, with `before` null; checked against the contract.
function waiting(action: Action): RequestDetails {
  const base = details({ ...request("pending_approval", 4), tool: action.tool });
  const d: RequestDetails = { ...base, private: { action, before: null, after: null, warnings: [] } };
  assertValid("owner_response", { protocol: "fabric-desktop/1", id: "details-1", method: "get_request_details", result: d });
  return d;
}

const moveTime = (send_updates: SendUpdates): Action => ({
  tool: "fabric_calendar_propose_update",
  arguments: {
    account_id: "spike-account", calendar_id: "spike-calendar", event: EVENT, send_updates, task: "Move the meeting.",
    changes: {
      ...NO_CHANGES,
      start: { date_time: "2026-11-20T14:00:00-06:00", zone: "America/Chicago" },
      end: { date_time: "2026-11-20T15:00:00-06:00", zone: "America/Chicago" },
    },
  },
});

const remove = (send_updates: SendUpdates): Action => ({
  tool: "fabric_calendar_propose_delete",
  arguments: { account_id: "spike-account", calendar_id: "spike-calendar", event: EVENT, send_updates, task: "Remove the meeting." },
});

// The terms from "What it wants to do" on.
function asked(d: RequestDetails) {
  const facts = cardFacts(d, NAMES, d.request.status.state);
  return facts.slice(facts.findIndex((f) => f.term === "What it wants to do"));
}

test("the card of a change that moves an event's time, without the event as it is now", () => {
  const facts = asked(waiting(moveTime("none")));
  assert.deepEqual(facts.map((f) => f.term), [
    "What it wants to do", "Account", "Calendar", "The event as it is now", "Event", "New start", "New end", "Who is notified",
  ]);
  const value = (term: string) => facts.find((f) => f.term === term)?.values;
  assert.deepEqual(value("What it wants to do"), ["Change an event"]);
  assert.deepEqual(value("The event as it is now"), ["The broker did not send it. Only the event's id is shown."]);
  assert.deepEqual(value("Event"), ["evt-practice-1"]);
  assert.deepEqual(value("New start"), ["Friday, November 20, 2026 at 2:00 PM Central Standard Time"]);
  assert.deepEqual(value("Who is notified"), ["Nobody gets an email."]);
  for (const term of ["New title", "New place", "New description"]) assert.equal(value(term), undefined, term);
});

test("the card of a delete, without the event as it is now", () => {
  const facts = asked(waiting(remove("none")));
  assert.deepEqual(facts.map((f) => f.term), ["What it wants to do", "Account", "Calendar", "The event as it is now", "Event", "Who is notified"]);
  assert.deepEqual(facts[0]?.values, ["Delete an event"]);
});

test("an update that changes nothing says so; an answer to one occurrence names it; an event as it is now replaces the note", () => {
  const empty = asked(waiting({ ...moveTime("none"), arguments: { ...moveTime("none").arguments, changes: NO_CHANGES } } as Action));
  const terms = empty.map((f) => f.term);
  assert.equal(terms.indexOf("What changes"), terms.indexOf("Event") + 1);
  assert.deepEqual(empty.find((f) => f.term === "What changes")?.values, ["Nothing: the request names no new value."]);
  const answer = asked(waiting({
    tool: "fabric_calendar_propose_response",
    arguments: {
      account_id: "spike-account", calendar_id: "spike-calendar", response: "accepted", send_updates: "none", task: "Accept the next one.",
      target: {
        kind: "occurrence",
        occurrence: { instance_id: "evt-weekly_20261127", revision: "3181161784712000", original_start_time: { date_time: "2026-11-27T10:00:00-06:00", zone: "America/Chicago" } },
      },
    },
  }));
  const answerTerms = answer.map((f) => f.term);
  assert.equal(answerTerms.indexOf("Which occurrence"), answerTerms.indexOf("Event") + 1);
  assert.ok(answerTerms.indexOf("The event as it is now") < answerTerms.indexOf("Event"));
  assert.deepEqual(answer.find((f) => f.term === "Which occurrence")?.values,
    ["The one planned for Friday, November 27, 2026 at 10:00 AM Central Standard Time"]);
  const full: RequestDetails = message("accept-owner-response-get-request-details-full-invitation.json").result;
  const invitation = cardFacts(full, NAMES, full.request.status.state);
  assert.equal(invitation.find((f) => f.term === "The event as it is now"), undefined);
});

// What the page shows for accounts that are not connected through Google, one in each state, and
// for the agent channel in each state: the account parts of the Accounts and calendars screen and of
// the Status screen, the strip's items and links, and the activity lines of health.
function practiceAccountTexts(): string[] {
  const texts: string[] = [];
  const accounts = ACCOUNT_STATES.flatMap((state, i) => [
    { account_id: `acct-${i}`, revision: 1, state, email: null, calendars: [] },
    { account_id: `acct-mail-${i}`, revision: 1, state, email: `owner${i}@example.com`, calendars: [] },
  ]);
  const s = setup();
  connect(s.host, 1, { ...snapshot(0), accounts, provider_accounts: [] });
  const model = new accountWords.AccountsModel(s.model);
  for (const a of accounts) {
    const v = model.connection(a.account_id);
    assert.ok(v !== null);
    texts.push(v.title, ...v.lines, ...(v.builtIn === null ? [] : [v.builtIn]), `${ACCOUNT_TEXT[a.state]}.`,
      ...accountWords.connectionLines(a, null, "America/Chicago", accountWords.runOf(s.model)));
  }
  for (const i of attention(s.model)) texts.push(i.title, i.text, i.detail ?? "");
  texts.push(...Object.values(ATTENTION_LINK), CHANNEL_DOWN, CHANNEL_UP, channelText(s.model));
  let sequence = 0;
  for (const health of [
    { prover: "ready", prover_problem: null, store: "ready", agent_channel: "listening", agent_channel_problem: null } as const,
    { prover: "ready", prover_problem: null, store: "ready", agent_channel: "not_listening", agent_channel_problem: null } as const,
    ...AGENT_CHANNEL_PROBLEMS.map((p) => ({ prover: "ready", prover_problem: null, store: "ready", agent_channel: "not_listening", agent_channel_problem: p } as const)),
  ]) {
    s.host.notice(++sequence, { kind: "health", health });
    texts.push(changeText({ kind: "health", health }, NAMES, false), channelText(s.model), channelCauseText(s.model) ?? "");
    for (const i of attention(s.model)) texts.push(i.title, i.text, i.detail ?? "");
  }
  texts.push(...s.announced);
  s.host.state({ name: "disconnected", reason: "exited", detail: "exit code 1" });
  texts.push(channelText(s.model));
  return texts;
}

test("an account that is not connected through Google gets none of the words that name Google", () => {
  const s = setup();
  connect(s.host, 1, { ...snapshot(0), accounts: ACCOUNT_STATES.map((state, i) => ({ account_id: `acct-${i}`, revision: 1, state, email: null, calendars: [] })), provider_accounts: [] });
  const model = new accountWords.AccountsModel(s.model);
  for (const a of s.model.accounts.values()) {
    const v = model.connection(a.account_id);
    assert.ok(v !== null);
    assert.deepEqual(v.lines, [], a.state);
    assert.equal(v.builtIn, accountWords.BUILT_IN_LINE);
    assert.deepEqual([v.signIn.offered, v.refresh.offered, v.disconnect.offered], [false, false, false], a.state);
    assert.equal(v.disconnect.question, null);
  }
});

test("no text that a practice run can show names Google", () => {
  const { account_disconnected: _, ...ends } = GRANT_END_TEXT;
  const texts: string[] = [
    ...[
      STATE_TEXT, ALLOWED_TEXT, DURATION_TEXT, OWNER_CAN_DO, PROOF_PURPOSE, PROOF_OUTCOME, VERDICT_TEXT, ATTEMPT_TEXT, PROVER_TEXT, STORE_TEXT, ends,
      PROVER_PROBLEM, UNDECIDED_REASON, ACCESS_TEXT, SYSTEM_ACTION_TEXT, NOTIFICATION_TEXT, AGENT_CHANNEL_TEXT, AGENT_CHANNEL_PROBLEM,
      OWNER_RESOLUTION_REASON, AGENT_CLIENT_TEXT,
    ].flatMap((words) => Object.values(words)),
    PROVER_PROBLEM_UNKNOWN, UNDECIDED_REASON_UNKNOWN, DURATION_ONLY, DURATION_NOTE,
    lastingCoversText("fabric_calendar_propose_create"), lastingCoversText("fabric_calendar_propose_update"),
    SESSION_NOTE, ...AGENTS_LINK_LINE, NO_APPROVED_AGENT, ALL_SELECTED_CALENDARS, GIVEN_AT_APPROVAL, GIVEN_BY_TEST_BUILD,
    PROVER_NOT_READY_REQUESTS, PROVER_STARTING_TEXT, proverUnavailableText(null), ...PROVER_PROBLEMS.map(proverUnavailableText),
    // The card for a calendar list, resolving an outcome and the releases.
    ...[BEFORE_TERMS, RETURNED_TERMS, SEEN_TERMS, RELEASE_TEXT, ...Object.values(RESOLUTION_TEXT)].flatMap((words) => Object.values(words)),
    CARD_ALL_SELECTED, LIST_SEES_TERM, LIST_SEES, LIST_NO_LIST, LIST_ONE_REQUEST, LIST_ONLY_WHILE, LIST_LASTING,
    ...DURATION_KINDS.flatMap((p) => DURATION_KINDS.flatMap((d) => listCardLines(p, d))),
    WHY_ASKED_TERM, OWNER_RESOLUTION_REASON_UNKNOWN, ALLOWED_HEADING, RETURNED_HEADING, RETURNED_MISSING, RESOLVE_NOTE, RESOLVE_ONLY_APPLIED,
    RESOLVE_QUESTION, RESOLVE_CONFIRM, RESOLVE_BACK, RESOLVE_DONE, RESOLVE_STALE, RESOLVE_NOT_KNOWN, RESOLVE_REFUSED,
    ...Object.values(RESOLUTION_TEXT).flatMap((w) => Object.values(w).map(resolveAnswer)),
    RELEASES_HEADING, NO_RELEASE, MORE_RELEASES, READ_RESULT_KEPT,
    // A read's one-request permission.
    READ_GRANT_HELD, READ_GRANT_TAKEN_BACK, READ_GRANT_CONSUMED,
    ...(["calendars", "availability", "events", "effect"] as const).map((kind) => releaseLine({
      release_id: "release-1", request_id: "request-1", kind, proof_id: "proof-1", grant_ids: [], released_at: "2026-11-20T16:00:00.000Z",
    }, "America/Chicago")),
    // Fabric's own reads and the emails about a change, in the request's details.
    NOTIFICATION_TERM, SYSTEM_PROOFS_HEADING, MORE_SYSTEM_PROOFS, ...Object.values(SYSTEM_PROOF_OUTCOME), ...Object.values(SYSTEM_PROOF_PROVER),
    ...(["permit", "need_approval", "block", "undecided"] as const).flatMap((outcome) => (["isabelle", "synthetic"] as const).flatMap((prover_kind) =>
      SYSTEM_ACTION_KINDS.map((kind) => systemProofLine({
        proof_id: "proof-1", action: { kind, account_id: "acct-1", calendar_id: kind === "list_calendars" ? null : "cal-primary", event_id: null },
        outcome, prover_kind, recorded_at: "2026-11-20T16:00:00.000Z",
      }, NAMES)))),
    ...REQUEST_STATES.flatMap((s) => TOOL_NAMES.map((t) => stateText(s, t))),
  ];
  // The Agents screen: every constant, and every sentence made from an agent of each program and destination.
  for (const value of Object.values(agentWords)) {
    if (typeof value === "string") texts.push(value);
    else if (typeof value === "object" && value !== null) texts.push(...Object.values(value as Record<string, unknown>).filter((v): v is string => typeof v === "string"));
  }
  const rich: Snapshot = message("accept-owner-response-get-snapshot-rich.json").result;
  for (const a of rich.agents) {
    const name = agentWords.clientName(a);
    texts.push(...approvalAllows(a), destinationNotice(a), agentWords.showTextLabel(name), agentWords.hideTextLabel(name),
      agentWords.textLabel(name), agentWords.pasteLine(name), agentWords.addedText(a.registered_name), agentWords.approvedText(a.registered_name),
      agentWords.removeQuestion(a.registered_name), agentWords.bridgeCommand(a.agent_id), agentWords.removedHeading(2, 1));
  }
  for (const g of rich.grants) texts.push(grantTitle(g));
  // Accounts and calendars, and the Status screen's account lines: every constant, and the words made from each account and calendar.
  for (const value of Object.values(calendarWords)) if (typeof value === "string") texts.push(value);
  texts.push(...ACCOUNTS_LINK_LINE, NO_WRITE_LINE, ...Object.values(ACCOUNT_TEXT), ...CALENDAR_ACCESS.map((a) => accessLine(a)).filter((l): l is string => l !== null));
  // An account that is not connected through Google, in each state, and the agent channel. The part
  // "Connect a Google account" and the lines and controls of an account connected through Google
  // (accounts.ts) name Google by design: a practice run shows that part too, and an account of its own
  // gets none of the rest (the test above).
  texts.push(...practiceAccountTexts());
  for (const a of rich.accounts) {
    texts.push(accountTitle(a), accountTitle({ ...a, email: null }), calendarWords.savedText(accountTitle(a)));
    for (const c of a.calendars) for (const access of CALENDAR_ACCESS) texts.push(calendarWords.calendarLabel({ ...c, access }));
  }
  const create = details(request("pending_approval", 4));
  const cards = [create, ...(["all", "external_only", "none"] as const).flatMap((u) => [waiting(moveTime(u)), waiting(remove(u))])];
  // The same cards once the request no longer waits: the event as it was before the change.
  cards.push(...cards.map((d) => ({ ...d, request: { ...d.request, revision: 5, status: { state: "applied" as const } } })));
  for (const d of cards) {
    for (const f of cardFacts(d, NAMES, d.request.status.state)) if (f.untrusted !== true) texts.push(f.term, ...f.values);
  }
  assert.ok(texts.length > 100);
  for (const t of texts) assert.doesNotMatch(t, /google/i);
});

test("a state in words by tool: the tool's own words where the state needs them, the state's words otherwise", () => {
  const availability = "Done: Fabric looked up when you are free or busy. The agent gets what was found only through a separate request for the result, listed on its own";
  const read = "Done: Fabric read the events asked for. The agent gets what was read only through a separate request for the result, listed on its own";
  const own: Record<string, string> = {
    "completed fabric_calendar_list": "Done: the list of your selected calendars was released to the agent",
    "completed fabric_request_result": "Done: the result was released to the agent",
    "applied fabric_calendar_availability": availability,
    "reconciled fabric_calendar_availability": availability,
    "applied fabric_calendar_read": read,
    "reconciled fabric_calendar_read": read,
    "cancelled fabric_calendar_list": "Ended without releasing the list of your calendars to the agent",
    "cancelled fabric_request_result": "Ended without releasing the result to the agent",
    "undecided fabric_request_result": "Not done: the result was not released to the agent",
  };
  let found = 0;
  for (const state of REQUEST_STATES) {
    for (const tool of TOOL_NAMES) {
      const words = own[`${state} ${tool}`];
      if (words !== undefined) found += 1;
      assert.equal(stateText(state, tool), words ?? STATE_TEXT[state], `${state} ${tool}`);
    }
  }
  assert.equal(found, 9);
});

test("the activity line of a request says its state by its tool", () => {
  const { change } = message("accept-owner-notice-request-completed.json");
  assert.equal(changeText(change, NAMES, true),
    "See the names of your calendars, from An agent this app does not know (agent-claude-desktop): Done: the list of your selected calendars was released to the agent");
});

test("a revocation in words: two read otherwise in a run that is not set up for Google", () => {
  assert.equal(REVOCATION_TEXT_WITHOUT_GOOGLE.not_requested, "No agent can use this account. If you disconnected it in a run that is not set up for Google, as this one is not, Fabric's key to the account stays stored on this Mac until Fabric Calendar next starts set up for Google, and is deleted then. Google was not asked to end the access on its side; you can remove Fabric Calendar's access in your Google account.");
  assert.equal(REVOCATION_TEXT_WITHOUT_GOOGLE.pending, "You asked for Google to end Fabric Calendar's access to this account. This run of Fabric Calendar is not set up for Google, so it cannot ask: Fabric asks Google the next time it starts set up for Google. Until then Fabric's key to the account may still be stored on this Mac. No agent can use the account. You can remove Fabric Calendar's access in your Google account now.");
  for (const r of REVOCATIONS) assert.equal(revocationText(r, true), REVOCATION_TEXT[r], r);
  assert.equal(revocationText("not_requested", false), REVOCATION_TEXT_WITHOUT_GOOGLE.not_requested);
  assert.equal(revocationText("pending", false), REVOCATION_TEXT_WITHOUT_GOOGLE.pending);
  assert.equal(revocationText("revoked", false), REVOCATION_TEXT.revoked);
  assert.equal(revocationText("not_confirmed", false), REVOCATION_TEXT.not_confirmed);
});

test("the activity line of a disconnected account's connection with a revocation pending, in a run with and without Google", () => {
  const account: Account = { account_id: "acct-2", revision: 11, state: "disconnected", email: "owner.work@example.org", calendars: [] };
  const names = { ...NAMES, accounts: new Map([["acct-2", account]]) };
  const change = {
    kind: "provider_account", provider_account: {
      account_id: "acct-2", last_connect_problem: null, last_list_problem: null, missing_scope: null, refresh_token_ends_at: null, revocation: "pending",
    },
  } as const;
  assertValid("owner_notice", { protocol: "fabric-desktop/1", sequence: 1, change });
  assert.equal(changeText(change, names, true), "Account owner.work@example.org, its connection: Fabric is asking Google to end its access to this account");
  assert.equal(changeText(change, names, false),
    "Account owner.work@example.org, its connection: You asked for Google to end Fabric Calendar's access to this account. This run of Fabric Calendar is not set up for Google, so it cannot ask: Fabric asks Google the next time it starts set up for Google. Until then Fabric's key to the account may still be stored on this Mac. No agent can use the account. You can remove Fabric Calendar's access in your Google account now");
});

test("a configuration error: the app's settings or the installation", () => {
  assert.deepEqual(bannerText({ name: "configuration_error", detail: "the broker is missing" }), {
    title: "Fabric Calendar is not installed correctly.",
    text: "The app found a problem before it started the broker, so nothing was started. If you started the app with settings of your own, as for a test run, correct them and start it again. Otherwise installing the app again may fix it.",
  });
});

test("the durations in the contract's order, and which lie within a proposed one", () => {
  assert.deepEqual(DURATIONS, DURATION_KINDS);
  assert.equal(durationWithin("one_request", "one_request"), true);
  assert.equal(durationWithin("session", "one_request"), false);
  assert.equal(durationWithin("one_request", "session"), true);
  assert.equal(durationWithin("until_revoked", "session"), false);
  assert.equal(durationWithin("session", "until_revoked"), true);
  assert.equal(durationWithin("until_revoked", "until_revoked"), true);
});

test("a scope that names no calendar: one rule, each place in its own words", () => {
  const scope = { calendars: [], window: null, fields: null, recipients: null, send_updates: null };
  assert.deepEqual(calendarsFact(scope, NAMES).values, []);
  assert.deepEqual(calendarsFact(scope, NAMES, CARD_ALL_SELECTED).values, ["Every calendar you have selected"]);
  assert.deepEqual(scopeFacts(scope, NAMES, new Map(), ALL_SELECTED_CALENDARS)[0]?.values, ["Every calendar you have selected, also those you select later"]);
  const named = { ...scope, calendars: [{ account_id: "spike-account", calendar_id: "spike-calendar" }] };
  assert.deepEqual(calendarsFact(named, NAMES, CARD_ALL_SELECTED).values, ["spike-calendar"]);
});
