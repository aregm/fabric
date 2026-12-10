// The attention strip's items: what needs the owner now, in a fixed order.
import assert from "node:assert/strict";
import { test } from "node:test";
import type { Agent, Health, Snapshot } from "../../../contracts/desktop/v1/typescript/src/contract.ts";
import { CAPABILITY_GOOGLE_CALENDAR, CAPABILITY_PRACTICE_CALENDAR } from "../../../contracts/desktop/v1/typescript/src/contract.ts";
import {
  ATTENTION_LINK, GOOGLE_CAPABILITY, PRACTICE_CAPABILITY, attention, buildLine, calendarLine, channelCauseText, channelText, connectionText, googleAttached,
  listing, practiceLineShown, proverCauseText, proverText, storeText,
} from "../ui/src/status.ts";
import { connectionLines, runOf } from "../ui/src/accounts.ts";
import {
  ACCOUNTS_LINK_LINE, AGENT_CHANNEL_PROBLEM, NO_WRITE_LINE, PROVER_NOT_READY_REQUESTS, PROVER_PROBLEM, PROVER_STARTING_TEXT, accessLine, fabricWrites,
  proverUnavailableText,
} from "../ui/src/text.ts";
import { HELLO_RESULT, RECEIVED_AT, connect, details, fixture, request, setup, snapshot } from "./support.ts";

const keys = (s: ReturnType<typeof setup>): string[] => attention(s.model).map((i) => i.key);

test("a healthy, empty broker needs nothing", () => {
  const s = setup();
  connect(s.host, 1, snapshot(0));
  assert.deepEqual(attention(s.model), []);
  assert.equal(connectionText(s.model), "Running and up to date");
  assert.equal(storeText(s.model), "Open");
  assert.equal(proverText(s.model), "Running");
  assert.equal(buildLine(s.model), "Development build. Broker: Fabric broker, build " + HELLO_RESULT.broker.build + ".");
});

// A `hello` answer with these capabilities, and this build string if given.
const hello = (capabilities: string[], build: string = HELLO_RESULT.broker.build) =>
  ({ ...HELLO_RESULT, broker: { ...HELLO_RESULT.broker, build }, capabilities });

test("the practice line: shown only when the broker's hello lists practice_calendar", () => {
  const s = setup();
  assert.equal(practiceLineShown(s.model), false);
  connect(s.host, 1, snapshot(0));
  assert.equal(practiceLineShown(s.model), false);
  for (const [capabilities, shown] of [[[], false], [["other_capability"], false], [[PRACTICE_CAPABILITY], true],
    [["other_capability", PRACTICE_CAPABILITY], true]] as const) {
    const t = setup();
    connect(t.host, 1, snapshot(0), hello([...capabilities]));
    assert.equal(practiceLineShown(t.model), shown, JSON.stringify(capabilities));
  }
});

test("the practice line: the build string is never read for it", () => {
  const s = setup();
  connect(s.host, 1, snapshot(0), hello([], "0.1.0-dev+practice"));
  assert.equal(practiceLineShown(s.model), false);
});

test("the practice line: the latest hello decides, after the broker restarts", () => {
  const s = setup();
  connect(s.host, 1, snapshot(0), hello([PRACTICE_CAPABILITY]));
  assert.equal(practiceLineShown(s.model), true);
  s.host.state({ name: "disconnected", reason: "exited", detail: "exit code 1" });
  s.model.restart();
  connect(s.host, 2, snapshot(0), hello([]));
  assert.equal(practiceLineShown(s.model), false);
  s.host.state({ name: "disconnected", reason: "exited", detail: "exit code 1" });
  s.model.restart();
  connect(s.host, 3, snapshot(0), hello([PRACTICE_CAPABILITY]));
  assert.equal(practiceLineShown(s.model), true);
});

test("the page's capability names are the contract's", () => {
  assert.equal(PRACTICE_CAPABILITY, CAPABILITY_PRACTICE_CALENDAR);
  assert.equal(GOOGLE_CAPABILITY, CAPABILITY_GOOGLE_CALENDAR);
});

test("Google is attached only when the broker's hello lists google_calendar; the latest hello decides", () => {
  const s = setup();
  assert.equal(googleAttached(s.model), false, "before hello");
  connect(s.host, 1, snapshot(0));
  assert.equal(googleAttached(s.model), false, "no capability");
  for (const [capabilities, attached] of [[[], false], [[GOOGLE_CAPABILITY], true], [[PRACTICE_CAPABILITY], false],
    [[PRACTICE_CAPABILITY, GOOGLE_CAPABILITY], true]] as const) {
    const t = setup();
    connect(t.host, 1, snapshot(0), hello([...capabilities]));
    assert.equal(googleAttached(t.model), attached, JSON.stringify(capabilities));
  }
  connect(s.host, 1, snapshot(0), hello([GOOGLE_CAPABILITY]));
  s.host.state({ name: "disconnected", reason: "exited", detail: "exit code 1" });
  s.model.restart();
  connect(s.host, 2, snapshot(0), hello([]));
  assert.equal(googleAttached(s.model), false, "a restart without Google");
  s.host.state({ name: "disconnected", reason: "exited", detail: "exit code 1" });
  s.model.restart();
  connect(s.host, 3, snapshot(0), hello([GOOGLE_CAPABILITY]));
  assert.equal(googleAttached(s.model), true);
});

test("whether a list of calendars can start: by the rule checker's state and cause; not known without the health of this run", () => {
  const s = setup();
  assert.equal(listing(s.model), null, "before the broker answers");
  const at = (prover: Health["prover"], problem: Health["prover_problem"]) => {
    const t = setup();
    connect(t.host, 1, { ...snapshot(0), health: { ...snapshot(0).health, prover, prover_problem: problem } });
    return listing(t.model);
  };
  assert.equal(at("ready", null), "now");
  assert.equal(at("starting", null), "soon");
  assert.equal(at("unavailable", "failed_will_retry"), "soon");
  for (const problem of ["not_configured", "not_installed", "failed", "wrong_rules", null] as const) {
    assert.equal(at("unavailable", problem), "next_start", String(problem));
  }
  connect(s.host, 1, snapshot(0));
  assert.equal(listing(s.model), "now");
  s.host.state({ name: "disconnected", reason: "exited", detail: "exit code 1" });
  assert.equal(listing(s.model), null, "the health of a stopped broker is not this run's");
});

test("the broker not running: restart only when it is disconnected", () => {
  const s = setup();
  s.host.state({ name: "disconnected", reason: "exited", detail: "exit code 1" }, 1);
  const [item] = attention(s.model);
  assert.deepEqual(item, {
    key: "broker", kind: "problem", title: "The broker stopped.", text: item?.text, detail: "Details: exit code 1", action: "restart",
  });
  s.host.state({ name: "conflict", detail: "another instance holds the lock" }, 2);
  assert.equal(attention(s.model)[0]?.action, null);
  assert.equal(attention(s.model)[0]?.title, "Fabric Calendar is already open.");
});

test("a failed sync: by the store's reason, or the broker's message; action retry", () => {
  for (const [reason, title] of [
    ["locked", "The broker cannot open its store."],
    ["keychain-refused", "macOS did not let the broker use the store key in the Keychain."],
  ] as const) {
    const s = setup();
    s.host.state({ name: "connected" }, 1);
    s.host.reply("hello", HELLO_RESULT);
    const error = fixture(`accept-owner-response-error-store-unavailable-${reason}.json`).error;
    s.host.fail("get_snapshot", error);
    assert.deepEqual(attention(s.model), [{
      key: "sync", kind: "problem", title, text: `${error.message} Nothing is read or written until the store opens.`, detail: null, action: "retry",
    }]);
  }
  const s = setup();
  s.host.state({ name: "connected" }, 1);
  s.host.reply("hello", HELLO_RESULT);
  s.host.error("get_snapshot", "internal");
  assert.deepEqual(attention(s.model), [{
    key: "sync", kind: "problem", title: "The current state could not be read from the broker.", text: "Refused by the test.", detail: null, action: "retry",
  }]);
});

test("the store and the rule checker by the health the broker of this run reported", () => {
  const s = setup();
  const locked: Snapshot = fixture("accept-owner-response-get-snapshot-store-locked-prover-unavailable.json").result;
  connect(s.host, 1, { ...locked, accounts: [] });
  const items = attention(s.model);
  assert.deepEqual(items.map((i) => [i.key, i.kind, i.title, i.action]), [
    ["store", "problem", "The broker cannot open its store.", null],
    ["prover", "notice", "The rule checker is not running.", null],
  ]);
  assert.match(items[1]?.text ?? "", /^The broker did not say why\. Fabric allows nothing it cannot prove/);
  s.host.notice(1, { kind: "health", health: { prover: "starting", prover_problem: null, store: "keychain_refused", agent_channel: "listening", agent_channel_problem: null } });
  assert.deepEqual(attention(s.model).map((i) => i.title), [
    "macOS did not let the broker use the store key in the Keychain.", "The rule checker is starting.",
  ]);
  s.host.state({ name: "disconnected", reason: "exited", detail: "exit code 1" });
  assert.deepEqual(keys(s), ["broker"], "the health of a stopped broker is not shown");
  assert.equal(storeText(s.model), "Not known while the broker's current state has not been read");
});

test("the rule checker not running: the strip and the Status screen name the cause the broker gives", () => {
  const s = setup();
  connect(s.host, 1, snapshot(0));
  assert.equal(proverCauseText(s.model), null, "ready: no cause");
  const causes = [
    ["unavailable", "The broker did not say why."],
    ["not-configured", PROVER_PROBLEM.not_configured],
    ["failed-will-retry", PROVER_PROBLEM.failed_will_retry],
    ["failed", PROVER_PROBLEM.failed],
    ["wrong-rules", PROVER_PROBLEM.wrong_rules],
  ] as const;
  causes.forEach(([name, cause], i) => {
    s.host.notice(i + 1, fixture(`accept-owner-notice-health-prover-${name}.json`).change);
    const item = attention(s.model).find((x) => x.key === "prover");
    assert.equal(item?.title, "The rule checker is not running.", name);
    assert.ok(item?.text.startsWith(`${cause} Fabric allows nothing it cannot prove`), `${name}: ${item?.text}`);
    assert.equal(item?.text, `${cause} Fabric allows nothing it cannot prove, so nothing an agent asks for is done while the rule checker is not running. ${PROVER_NOT_READY_REQUESTS}`, name);
    assert.equal(item?.text, proverUnavailableText(fixture(`accept-owner-notice-health-prover-${name}.json`).change.health.prover_problem), name);
    assert.equal(item?.detail, null);
    assert.equal(proverText(s.model), "Not running");
    assert.equal(proverCauseText(s.model), cause, name);
  });
  assert.equal(PROVER_PROBLEM.wrong_rules, "The rules on this computer are not the ones this broker was built with. Install Fabric Calendar again.");
  assert.equal(proverUnavailableText(null), "The broker did not say why. Fabric allows nothing it cannot prove, so nothing an agent asks for is done "
    + "while the rule checker is not running. A request that Fabric does not list was refused at once. One that is listed ends as not done "
    + "if you allow it now.");
  assert.equal(PROVER_NOT_READY_REQUESTS, "A request that Fabric does not list was refused at once. One that is listed ends as not done if you allow it now.");
  s.host.notice(causes.length + 1, { kind: "health", health: { prover: "starting", prover_problem: null, store: "ready", agent_channel: "listening", agent_channel_problem: null } });
  assert.equal(proverCauseText(s.model), null, "starting: no cause");
  const starting = attention(s.model).find((x) => x.key === "prover");
  assert.equal(starting?.title, "The rule checker is starting.");
  assert.equal(starting?.text, PROVER_STARTING_TEXT);
  assert.equal(PROVER_STARTING_TEXT, "Until it is ready, nothing an agent asks for is done. A request that Fabric does not list was refused at once. "
    + "One that is listed ends as not done if you allow it now.");
  s.host.notice(causes.length + 2, fixture("accept-owner-notice-health-prover-failed.json").change);
  assert.equal(proverCauseText(s.model), PROVER_PROBLEM.failed);
  s.host.state({ name: "disconnected", reason: "exited", detail: "exit code 1" });
  assert.equal(proverCauseText(s.model), null, "the health of a stopped broker is not shown");
  s.host.state({ name: "connected" }, 2);
  s.host.reply("hello", HELLO_RESULT);
  assert.equal(proverCauseText(s.model), null, "a new run before its snapshot: no cause of the earlier run");
});

test("one item per account that needs the owner, each with a link to it under Accounts and calendars", () => {
  const s = setup();
  const locked: Snapshot = fixture("accept-owner-response-get-snapshot-store-locked-prover-unavailable.json").result;
  connect(s.host, 1, { ...locked, health: { prover: "ready", prover_problem: null, store: "ready", agent_channel: "listening", agent_channel_problem: null } });
  // disconnected needs nothing; awaiting_consent is a notice, the other four are problems.
  const items = attention(s.model);
  assert.deepEqual(items.map((i) => [i.key, i.kind, i.action, i.target]), [
    ["account-acct-3", "notice", "accounts", "acct-3"],
    ["account-acct-4", "problem", "accounts", "acct-4"],
    ["account-acct-5", "problem", "accounts", "acct-5"],
    ["account-acct-6", "problem", "accounts", "acct-6"],
    ["account-acct-7", "problem", "accounts", "acct-7"],
  ]);
  const [waiting, denied, partial] = items;
  assert.equal(waiting?.title, "An account: Waiting for you to finish the sign-in in your browser.");
  assert.equal(waiting?.detail, "Account acct-3");
  assert.equal(denied?.title, "An account: Not connected: access was refused at the sign-in.");
  assert.equal(denied?.detail, "Account acct-4");
  assert.equal(partial?.title, "third@example.net: Not connected: the sign-in gave less access than Fabric needs.");
  assert.equal(partial?.text, "", "no text: the sentence that this build cannot connect is gone");
  assert.equal(partial?.detail, null, "no detail while the address is known");
  s.host.notice(1, fixture("accept-owner-notice-account-reauthentication-required.json").change);
  assert.deepEqual(attention(s.model).at(-1), {
    key: "account-acct-2", kind: "problem", title: "owner.work@example.org: Needs you to sign in again.", text: "", detail: null,
    action: "accounts", target: "acct-2",
  });
});

test("the agent channel: one item only while it is not listening with a named cause, after the rule checker and before the accounts", () => {
  const s = setup();
  const rich: Snapshot = fixture("accept-owner-response-get-snapshot-rich.json").result;
  connect(s.host, 1, { ...rich, cursor: 0, health: { prover: "starting", prover_problem: null, store: "ready", agent_channel: "listening", agent_channel_problem: null } });
  assert.equal(channelText(s.model), "Programs of agents can connect");
  assert.equal(channelCauseText(s.model), null);
  s.host.notice(1, { kind: "health", health: { ...fixture("accept-owner-notice-health-agent-channel-path-too-long.json").change.health, prover: "starting" } });
  assert.deepEqual(keys(s), ["prover", "channel", "account-acct-2", "waiting", "codes"]);
  assert.deepEqual(attention(s.model).find((i) => i.key === "channel"), {
    key: "channel", kind: "problem", title: "Programs of agents cannot connect.", text: AGENT_CHANNEL_PROBLEM.path_too_long, detail: null, action: null,
  });
  assert.equal(channelText(s.model), "Programs of agents cannot connect in this run");
  assert.equal(channelCauseText(s.model), "The path of the file agents connect through is too long.");
  s.host.notice(2, fixture("accept-owner-notice-health-agent-channel-not-listening.json").change);
  assert.deepEqual(keys(s), ["account-acct-2", "waiting", "codes"], "no cause: no item, the channel is not available in this run");
  assert.equal(channelText(s.model), "Programs of agents cannot connect in this run");
  assert.equal(channelCauseText(s.model), null);
  s.host.state({ name: "disconnected", reason: "exited", detail: "exit code 1" });
  assert.equal(channelText(s.model), "Not known while the broker's current state has not been read");
  assert.equal(channelCauseText(s.model), null);
});

test("requests waiting for a decision: one item, action review", () => {
  const s = setup();
  connect(s.host, 1, snapshot(0));
  s.host.notice(1, { kind: "request", request: request("pending_approval", 4) });
  s.host.reply("get_request_details", details(request("pending_approval", 4)));
  assert.deepEqual(attention(s.model), [{ key: "waiting", kind: "notice", title: "1 request waits for your decision.", text: "", detail: null, action: "review" }]);
  s.host.notice(2, { kind: "request", request: request("pending_approval", 4, undefined, "spike-request-2") });
  assert.equal(attention(s.model)[0]?.title, "2 requests wait for your decision.");
  s.host.notice(3, { kind: "request", request: request("denied", 5) });
  assert.equal(attention(s.model)[0]?.title, "1 request waits for your decision.");
});

test("the items come in the order of the design: broker, sync, store, rule checker, accounts, requests, codes", () => {
  const s = setup();
  const rich: Snapshot = fixture("accept-owner-response-get-snapshot-rich.json").result;
  connect(s.host, 1, { ...rich, cursor: 0, health: { prover: "unavailable", prover_problem: null, store: "locked", agent_channel: "listening", agent_channel_problem: null } });
  assert.deepEqual(keys(s), ["store", "prover", "account-acct-2", "waiting", "codes"]);
  s.host.notice(1, { kind: "request", request: { ...request("needs_owner_resolution", 9, undefined, "request-check") } });
  assert.deepEqual(keys(s), ["store", "prover", "account-acct-2", "waiting", "resolve", "codes"]);
  s.model.refresh();
  s.host.error("get_snapshot", "internal");
  assert.deepEqual(keys(s), ["sync", "store", "prover", "account-acct-2", "waiting", "resolve", "codes"]);
  s.host.state({ name: "disconnected", reason: "exited", detail: "exit code 1" });
  assert.deepEqual(keys(s), ["broker", "account-acct-2", "waiting", "resolve", "codes"]);
});

test("pending agents with a code: one item, action agents; one without a code, or an approved one, is not counted", () => {
  const s = setup();
  connect(s.host, 1, snapshot(0));
  const pending: Agent = fixture("accept-owner-notice-agent-pending.json").change.agent;
  s.host.notice(1, { kind: "agent", agent: pending });
  assert.deepEqual(attention(s.model), [], "no code yet");
  s.host.notice(2, fixture("accept-owner-notice-agent-pending-key-proven.json").change);
  assert.deepEqual(attention(s.model), [{
    key: "codes", kind: "notice", title: "1 agent waits for you to compare its code.", text: "", detail: null, action: "agents",
  }]);
  s.host.notice(3, { kind: "agent", agent: { ...pending, agent_id: "agent-second", pairing_code: "0A1B-2C3D-4E5F", key_proven_at: RECEIVED_AT } });
  assert.equal(attention(s.model)[0]?.title, "2 agents wait for you to compare their codes.");
  s.host.notice(4, fixture("accept-owner-notice-agent-approved.json").change);
  assert.equal(attention(s.model)[0]?.title, "1 agent waits for you to compare its code.");
});

test("requests that need the owner to check the calendar: one item, action resolve", () => {
  const s = setup();
  connect(s.host, 1, snapshot(0));
  s.host.notice(1, { kind: "request", request: request("needs_owner_resolution", 9) });
  assert.deepEqual(attention(s.model), [{
    key: "resolve", kind: "notice", title: "1 request needs you to check the calendar.", text: "", detail: null, action: "resolve",
  }]);
  s.host.notice(2, { kind: "request", request: request("needs_owner_resolution", 9, undefined, "spike-request-2") });
  assert.equal(attention(s.model)[0]?.title, "2 requests need you to check the calendar.");
  s.host.notice(3, { kind: "request", request: request("resolved_as_applied", 10) });
  assert.equal(attention(s.model)[0]?.title, "1 request needs you to check the calendar.");
});

test("each link of the strip has its own words: the waiting requests, the requests to check, the agents, the accounts", () => {
  assert.deepEqual(ATTENTION_LINK, {
    review: "Review the waiting requests", resolve: "Go to the first such request", agents: "Go to Agents", accounts: "Go to Accounts and calendars",
  });
});

test("a calendar line names its access and its flags", () => {
  assert.equal(calendarLine({ calendar_id: "c", name: "Agent Drafts", access: "owner", selected: true, agent_drafts: true }),
    "Agent Drafts: you own it; agents may use it; this is the Agent Drafts calendar");
  assert.equal(calendarLine({ calendar_id: "c", name: "Holidays", access: "reader", selected: false, agent_drafts: false }),
    "Holidays: you can see its events");
});

test("a calendar of the fifth access level: its line says Fabric does not change its events; only owner and writer are written to", () => {
  assert.equal(calendarLine({ calendar_id: "c", name: "Family", access: "writer_without_private_access", selected: true, agent_drafts: false }),
    "Family: you can change its events, but you see private ones without their details; agents may use it. Fabric does not change events in this calendar in this version.");
  assert.equal(NO_WRITE_LINE, "Fabric does not change events in this calendar in this version.");
  assert.equal(calendarLine({ calendar_id: "c", name: "Team", access: "writer", selected: false, agent_drafts: false }), "Team: you can change its events");
  assert.deepEqual((["owner", "writer", "writer_without_private_access", "reader", "free_busy_reader"] as const).map(fabricWrites),
    [true, true, false, false, false]);
  assert.deepEqual((["owner", "writer", "writer_without_private_access", "reader", "free_busy_reader"] as const).map(accessLine),
    [null, null, NO_WRITE_LINE, null, null]);
});

test("the Status screen's note on accounts: they are connected and their calendars chosen under Accounts and calendars", () => {
  assert.deepEqual(ACCOUNTS_LINK_LINE, ["Accounts are connected, and their calendars chosen, under ", "Accounts and calendars", "."]);
  assert.equal(ACCOUNTS_LINK_LINE.join(""), "Accounts are connected, and their calendars chosen, under Accounts and calendars.");
});

test("the Status screen's accounts: each account's connection lines come from the broker's provider account", () => {
  const s = setup();
  connect(s.host, 1, fixture("accept-owner-response-get-snapshot-rich.json").result);
  const lines = (id: string): string[] => {
    const a = s.model.accounts.get(id);
    assert.ok(a !== undefined);
    return connectionLines(a, s.model.providerAccounts.get(id) ?? null, s.model.zone, runOf(s.model));
  };
  assert.equal(lines("acct-1").length, 2);
  assert.equal(lines("acct-2").length, 2);
  s.model.providerAccounts.delete("acct-2");
  assert.deepEqual(lines("acct-2"), [], "an account not connected through Google has none");
});
