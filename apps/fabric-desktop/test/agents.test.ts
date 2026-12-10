// The Agents screen's model (agents.ts) against the fake host: adding an agent, the text for its
// program, comparing and approving a code, an agent's facts and permissions, Pause, taking a
// permission back, removing an agent and the removed agents. No browser, no DOM.
import assert from "node:assert/strict";
import { test } from "node:test";
import type { Agent, Grant, OwnerError, Snapshot } from "../../../contracts/desktop/v1/typescript/src/contract.ts";
import {
  ADD_NOT_KNOWN, ADD_REFUSED, AgentsModel, APPROVE_CONFLICT, BAD_NAME, CODE_CHANGED, CODE_NOT_CURRENT, COMPARE_FIRST, COPIED, NOT_APPROVED,
  NOT_COPIED, NO_CODE_YET, NO_BRIDGE, NO_CLIENT, NO_ROOM, NO_ROOM_TO_APPROVE, READING_TEXT, REMOVED_NOTE, REMOVE_CONFLICT, SEEDED_LINE, TEXT_REFUSED,
  approvalAllows, cannotConnectLine, destinationNotice, removedHeading,
} from "../ui/src/agents.ts";
import type { AgentItem } from "../ui/src/agents.ts";
import { SCREENS, screenFromHash } from "../ui/src/nav.ts";
import { ALL_SELECTED_CALENDARS, GIVEN_AT_APPROVAL, GIVEN_BY_TEST_BUILD, LAST_CALL_NOTE, SESSION_NOTE } from "../ui/src/text.ts";
import { AGENT, assertRequestsValid, connect, details, fixture, flush, request, setup, snapshot } from "./support.ts";

const RICH: Snapshot = fixture("accept-owner-response-get-snapshot-rich.json").result;
const result = (name: string): any => fixture(name).result;
const CONFLICT: OwnerError = fixture("accept-owner-response-error-conflict.json").error; // current_revision 8
const UNKNOWN: OwnerError = fixture("accept-owner-response-error-unknown-method.json").error;
const invalid = (pointer: string): OwnerError => ({
  code: "invalid_params", message: "Refused by the test.", retryable: false, recovery: "report_problem", correlation_id: null, detail: { pointer },
});

// In the rich snapshot: a pending agent that proved a key, and a removed one.
const PENDING = "agent-0123456789abcdef0123456789abcdef";
const REMOVED = "agent-codex-old";
const PENDING_NOTICE: Agent = fixture("accept-owner-notice-agent-pending.json").change.agent; // the same agent before a key, revision 1
const APPROVED_NOTICE: Agent = fixture("accept-owner-notice-agent-approved.json").change.agent; // the same agent approved, revision 3
const CONFIGURATION: string = result("accept-owner-response-get-agent-configuration.json").configuration;
const ENROLLMENT_GRANT: Grant = fixture("accept-owner-notice-grant-created-by-enrollment.json").change.grant;

// A live model on the rich snapshot (cursor 1287), nothing announced.
function live(snap: Snapshot = RICH) {
  const s = setup();
  connect(s.host, 1, snap);
  const pending = snap.requests.find((r) => r.status.state === "pending_approval");
  if (pending !== undefined) s.host.reply("get_request_details", details(pending));
  s.announced.length = 0;
  let sequence = snap.cursor;
  const notice = (change: Parameters<typeof s.host.notice>[1]): void => s.host.notice(++sequence, change);
  return { ...s, agents: new AgentsModel(s.model), notice };
}

const count = (host: { methods(): string[] }, method: string): number => host.methods().filter((m) => m === method).length;

function item(agents: AgentsModel, id: string): AgentItem {
  const i = agents.agents.find((x) => x.id === id);
  assert.ok(i !== undefined, `no item for ${id}`);
  return i;
}

const facts = (list: readonly { term: string; values: readonly string[] }[]) => Object.fromEntries(list.map((f) => [f.term, f.values]));

test("the navigation: Agents is the third of seven screens, Accounts and calendars the fourth", () => {
  assert.deepEqual(SCREENS.map((s) => [s.id, s.title]), [
    ["review", "Review agent actions"], ["permissions", "Agent permissions"], ["agents", "Agents"], ["accounts", "Accounts and calendars"],
    ["contacts", "Contacts"], ["preferences", "Calendar preferences"], ["status", "Status"],
  ]);
  assert.equal(screenFromHash("#agents"), "agents");
  assert.equal(screenFromHash("#accounts"), "accounts");
});

// ---- Add an agent ----

test("add: each problem is shown at its field and announced, and nothing is sent", () => {
  const { host, agents, announced } = live();
  const sent = host.raw.length;
  const problems = () => agents.form.problems; // read anew each time, not narrowed
  assert.equal(agents.form.client, null, "no program is chosen at first");
  assert.equal(agents.add(), false);
  assert.deepEqual(problems(), { client: NO_CLIENT, name: BAD_NAME });
  assert.equal(NO_CLIENT, "Choose which program it is.");
  assert.equal(BAD_NAME, "Give the agent a name of 1 to 200 characters.");
  assert.deepEqual(announced, [`${NO_CLIENT} ${BAD_NAME}`]);
  assert.deepEqual(agents.takeFocus(), { kind: "field", field: "client" });
  agents.chooseClient("claude_code");
  assert.equal(problems().client, null, "choosing clears its problem");
  agents.editName("   ");
  assert.equal(agents.add(), false, "spaces only are no name");
  assert.deepEqual(problems(), { client: null, name: BAD_NAME });
  assert.deepEqual(agents.takeFocus(), { kind: "field", field: "name" });
  agents.editName("x".repeat(201));
  assert.equal(problems().name, null, "typing clears its problem");
  assert.equal(agents.add(), false);
  assert.equal(problems().name, BAD_NAME);
  assert.equal(host.raw.length, sent);
});

test("add: the frame, held while in flight; the answer clears the form, focus waits for the agent, its text is read at once", () => {
  const { host, model, agents, announced, notice } = live();
  agents.chooseClient("claude_code");
  agents.editName("  Claude Code (calendar folder) ");
  assert.equal(agents.add(), true);
  assert.deepEqual(host.last("add_agent").params, { registered_name: "Claude Code (calendar folder)", client: "claude_code" });
  assert.equal(agents.form.blocked, "Sending…");
  assert.equal(agents.add(), false, "not sent twice");
  // The answer's agent is not taken: the page waits for its change.
  const added = result("accept-owner-response-add-agent.json");
  const fresh = { ...added, agent: { ...added.agent, agent_id: "agent-fedcba9876543210fedcba9876543210" } };
  host.reply("add_agent", fresh);
  assert.equal(model.agents.has(fresh.agent.agent_id), false);
  assert.deepEqual(agents.form, { client: null, name: "", problems: { client: null, name: null }, note: null, blocked: null });
  assert.deepEqual(announced, ["Claude Code (calendar folder) was added. It waits for its program to connect."]);
  assert.deepEqual(host.last("get_agent_configuration").params, { agent_id: fresh.agent.agent_id });
  assert.equal(agents.takeFocus(), null, "the agent is not on the page yet");
  notice({ kind: "agent", agent: fresh.agent });
  assert.deepEqual(agents.takeFocus(), { kind: "agent", id: fresh.agent.agent_id });
  assert.equal(agents.takeFocus(), null, "once");
  host.reply("get_agent_configuration", { configuration: CONFIGURATION });
  const c = item(agents, fresh.agent.agent_id).configuration;
  assert.equal(c?.open, true);
  assert.deepEqual(c?.state, { kind: "text", text: CONFIGURATION });
  assertRequestsValid(host);
});

test("add: each answer that is not done", async () => {
  const { host, agents, announced } = live();
  const fill = (): void => {
    agents.chooseClient("codex_desktop");
    agents.editName("Codex");
  };
  fill();
  agents.add();
  host.fail("add_agent", invalid("/params/registered_name"));
  assert.equal(agents.form.problems.name, NO_ROOM, "at the name field");
  assert.equal(NO_ROOM, "Fabric Calendar has no room left for another agent. Removing an agent does not make room.");
  assert.equal(agents.form.note, null);
  assert.equal(announced.at(-1), NO_ROOM);
  assert.equal(agents.form.name, "Codex", "the form keeps what was typed");
  agents.add();
  host.fail("add_agent", UNKNOWN);
  assert.equal(agents.form.note, `${ADD_REFUSED} approve_all is not a method of the owner channel.`, "the broker's message, as for any refusal");
  assert.equal(announced.at(-1), agents.form.note);
  host.refusal = { kind: "io", detail: "broken pipe" };
  agents.add();
  const first = host.last("add_agent").id;
  await flush();
  assert.equal(agents.form.note, `${ADD_NOT_KNOWN} (it could not be sent (broken pipe))`);
  assert.equal(ADD_NOT_KNOWN, "It is not known whether the agent was added. Adding it again is safe.");
  host.refusal = null;
  agents.add();
  assert.equal(host.last("add_agent").id, first, "the retry is the same command");
  host.error("add_agent", "internal");
  assert.equal(agents.form.note, `${ADD_REFUSED} Refused by the test.`);
  assert.equal(ADD_REFUSED, "The broker did not add the agent:");
});

test("add is held while the broker is not ready", () => {
  const { host, model, agents } = live();
  host.state({ name: "disconnected", reason: "exited", detail: "exit code 1" });
  assert.equal(agents.form.blocked, model.notReadyText);
  agents.chooseClient("claude_desktop");
  agents.editName("Desk");
  const sent = host.raw.length;
  assert.equal(agents.add(), false);
  assert.equal(host.raw.length, sent);
});

// ---- The text for the program ----

test("the text for a program: reading, the text, none, a refusal; each showing reads it again", () => {
  const { host, agents, announced } = live();
  const view = () => item(agents, "agent-claude-code").configuration;
  assert.deepEqual(view(), {
    open: false, toggle: "Show the text for Claude Code", state: null, status: null, label: "Text for Claude Code",
    paste: "Paste this text into Claude Code as the text itself says. It holds where Fabric Calendar's bridge program is and this agent's id, and nothing secret.",
    copied: null,
  });
  agents.toggleConfiguration("agent-claude-code");
  assert.deepEqual(host.last("get_agent_configuration").params, { agent_id: "agent-claude-code" });
  assert.equal(view()?.toggle, "Hide the text for Claude Code");
  assert.equal(view()?.status, READING_TEXT);
  assert.equal(READING_TEXT, "Reading the text…");
  host.reply("get_agent_configuration", { configuration: CONFIGURATION });
  assert.deepEqual(view()?.state, { kind: "text", text: CONFIGURATION }, "the broker's text exactly");
  assert.equal(view()?.status, null);
  agents.copied("agent-claude-code", true);
  assert.equal(view()?.copied, COPIED);
  agents.copied("agent-claude-code", false);
  assert.equal(view()?.copied, NOT_COPIED);
  assert.deepEqual(announced, ["Copied.", "The text could not be copied from here. Select it in the field and copy it yourself."]);
  agents.toggleConfiguration("agent-claude-code");
  assert.equal(view()?.open, false);
  assert.equal(view()?.copied, null);
  agents.toggleConfiguration("agent-claude-code");
  assert.equal(count(host, "get_agent_configuration"), 2, "shown again: read again");
  assert.equal(view()?.copied, null, "a new showing has no copy result");
  host.reply("get_agent_configuration", result("accept-owner-response-get-agent-configuration-unavailable.json"));
  assert.deepEqual(view()?.state, { kind: "none" });
  assert.equal(view()?.status, NO_BRIDGE);
  agents.toggleConfiguration("agent-claude-code");
  agents.toggleConfiguration("agent-claude-code");
  host.error("get_agent_configuration", "not_found");
  assert.equal(view()?.status, `${TEXT_REFUSED} Refused by the test.`);
  agents.toggleConfiguration("agent-claude-code");
  agents.toggleConfiguration("agent-claude-code");
  host.fail("get_agent_configuration", UNKNOWN);
  assert.deepEqual(view()?.state, { kind: "refused", text: `${TEXT_REFUSED} approve_all is not a method of the owner channel.` });
  assertRequestsValid(host);
});

test("the text for a program: an answer to an earlier showing is dropped; no answer says how to read it again", async () => {
  const { host, agents } = live();
  const view = () => item(agents, "agent-claude-desktop").configuration;
  agents.toggleConfiguration("agent-claude-desktop");
  const early = host.last("get_agent_configuration").id;
  agents.toggleConfiguration("agent-claude-desktop");
  agents.toggleConfiguration("agent-claude-desktop");
  host.frame({ protocol: "fabric-desktop/1", id: early, method: "get_agent_configuration", result: { configuration: "old" } });
  assert.equal(view()?.status, READING_TEXT);
  host.refusal = { kind: "io", detail: "broken pipe" };
  agents.toggleConfiguration("agent-claude-desktop");
  agents.toggleConfiguration("agent-claude-desktop");
  await flush();
  assert.equal(view()?.status, "The text was not read: it could not be sent (broken pipe). Show it again to read it again.");
});

test("the text for a program is offered only for an agent the owner added and did not remove", () => {
  const { agents, host } = live();
  assert.equal(item(agents, "agent-ollama").configuration, null, "client null");
  assert.ok(item(agents, PENDING).configuration !== null, "a pending agent has one");
  assert.equal(agents.agents.some((i) => i.id === REMOVED), false);
  agents.toggleConfiguration("agent-ollama");
  agents.toggleConfiguration(REMOVED);
  assert.equal(count(host, "get_agent_configuration"), 0);
});

// ---- A pending agent ----

test("a pending agent without a code waits for its program", () => {
  const { agents, notice } = live();
  notice({ kind: "agent", agent: { ...PENDING_NOTICE, revision: 3, pairing_code: null, key_proven_at: null } });
  const i = item(agents, PENDING);
  assert.equal(i.state, NOT_APPROVED);
  assert.equal(NOT_APPROVED, "Not approved yet.");
  assert.deepEqual(i.lines, [
    "Waiting for Claude Code to connect.",
    "Paste the text for Claude Code into it and use Fabric Calendar from there once. A code then appears here.",
  ]);
  assert.equal(i.code, null);
  assert.equal(i.tick.shown, false);
  assert.equal(i.allows.length, 5, "what approving allows is always shown");
  assert.deepEqual(i.approve, { offered: true, blocked: NO_CODE_YET });
  assert.equal(NO_CODE_YET, "There is no code to compare yet.");
  assert.equal(i.pause.offered, false);
  assert.equal(i.remove.offered, true);
  assert.equal(i.grants, null);
  assert.deepEqual(i.facts, []);
});

test("a pending agent without a code while programs of agents cannot connect: one line, with a cause or without one", () => {
  const { agents, notice } = live();
  notice({ kind: "agent", agent: { ...PENDING_NOTICE, revision: 3, pairing_code: null, key_proven_at: null } });
  const waiting = [
    "Waiting for Claude Code to connect.",
    "Paste the text for Claude Code into it and use Fabric Calendar from there once. A code then appears here.",
  ];
  const closed = ["Programs of agents cannot connect in this run, so Claude Code cannot connect and no code can appear here."];
  assert.deepEqual(item(agents, PENDING).lines, waiting, "the channel listens");
  notice({ kind: "health", health: { prover: "ready", prover_problem: null, store: "ready", agent_channel: "not_listening", agent_channel_problem: "bind_failed" } });
  assert.deepEqual(item(agents, PENDING).lines, closed, "with a cause");
  assert.deepEqual(closed, [cannotConnectLine("Claude Code")]);
  notice({ kind: "health", health: { prover: "ready", prover_problem: null, store: "ready", agent_channel: "not_listening", agent_channel_problem: null } });
  assert.deepEqual(item(agents, PENDING).lines, closed, "without a cause");
  assert.equal(item(agents, PENDING).approve.blocked, NO_CODE_YET);
  notice({ kind: "health", health: { prover: "ready", prover_problem: null, store: "ready", agent_channel: "listening", agent_channel_problem: null } });
  assert.deepEqual(item(agents, PENDING).lines, waiting, "listening again");
});

test("a pending agent without a code while the broker is not running: the two waiting lines, whatever the last health said", () => {
  const { host, agents, notice } = live();
  notice({ kind: "agent", agent: { ...PENDING_NOTICE, revision: 3, pairing_code: null, key_proven_at: null } });
  notice({ kind: "health", health: { prover: "ready", prover_problem: null, store: "ready", agent_channel: "not_listening", agent_channel_problem: null } });
  host.state({ name: "disconnected", reason: "exited", detail: "exit code 1" });
  assert.deepEqual(item(agents, PENDING).lines, [
    "Waiting for Claude Code to connect.",
    "Paste the text for Claude Code into it and use Fabric Calendar from there once. A code then appears here.",
  ]);
});

test("a pending agent with a code: the code, how to compare it, and what approving allows", () => {
  const { agents } = live();
  const i = item(agents, PENDING);
  assert.deepEqual(i.lines, []);
  assert.deepEqual(i.code, {
    connected: "Claude Code connected and proved a key at Friday, November 20, 2026 at 10:03 AM Central Standard Time. Its code:",
    code: "4E7A-9852-EC06",
    compare: "Compare this code with the code the agent shows you in Claude Code. The agent's words pass through its model; to read the code without the model, run the bridge program in Terminal:",
    command: "fabric-mcp-bridge code --enrollment agent-0123456789abcdef0123456789abcdef",
    path: "The text for Claude Code holds the program's full path.",
    option: "If the text for Claude Code has the option --key-dir, add --key-dir and its folder to this command. If it has --socket and no --key-dir, add --socket and its path. The text of an installed Fabric Calendar has neither.",
    same: "Approve only if the two codes are the same. A different code means that another program proved a key for this agent.",
  });
  assert.deepEqual(i.allows, [
    "Approving gives this agent one permission. With it, this agent's calendar lists need no approval from you each time, while your profile allows \"See calendar names and when you are free or busy\". It lasts until you take it back or remove the agent.",
    "You added this agent as Claude Code. Claude Code normally sends what it reads to Anthropic. Fabric Calendar cannot check which program uses this agent's key or where that program sends data.",
    "This includes calendars you select or accounts you connect later.",
    "A calendar list holds, for each selected calendar of each connected account: the account, the calendar's id and name, whether you can write to it, and whether it is the Agent Drafts calendar. It holds no events.",
    "You can take this permission back by itself, under the agent's permissions. The agent then asks you the next time, unless your profile blocks listing.",
  ]);
  assert.deepEqual(i.tick, { shown: true, checked: false });
  assert.equal(i.approve.blocked, COMPARE_FIRST);
  assert.equal(COMPARE_FIRST, "Compare the codes first.");
});

test("a local destination is worded as staying on this computer", () => {
  const a: Agent = { ...PENDING_NOTICE, destination: { kind: "local", endpoint: "Embedded Ollama runtime on this Mac" } };
  assert.equal(destinationNotice(a),
    "You added this agent as Claude Code. Claude Code normally keeps what it reads on this computer (Embedded Ollama runtime on this Mac). Fabric Calendar cannot check which program uses this agent's key or where that program sends data.");
  assert.equal(approvalAllows(a)[1], destinationNotice(a));
});

test("the tick belongs to the code shown when it was ticked: a new code clears it and is said once", () => {
  const { agents, announced, notice } = live();
  assert.equal(item(agents, PENDING).code?.code, "4E7A-9852-EC06");
  agents.tick(PENDING, true);
  assert.deepEqual(item(agents, PENDING).tick, { shown: true, checked: true });
  assert.equal(item(agents, PENDING).approve.blocked, null, "a code shown and ticked");
  agents.tick(PENDING, false);
  assert.equal(item(agents, PENDING).approve.blocked, COMPARE_FIRST, "cleared by hand");
  agents.tick(PENDING, true);
  const pending = RICH.agents.find((a) => a.agent_id === PENDING);
  assert.ok(pending !== undefined);
  notice({ kind: "agent", agent: { ...pending, revision: 3, pairing_code: "0A1B-2C3D-4E5F", key_proven_at: "2026-11-20T16:09:00.000Z" } });
  const i = item(agents, PENDING);
  assert.equal(i.code?.code, "0A1B-2C3D-4E5F");
  assert.deepEqual(i.tick, { shown: true, checked: false });
  assert.equal(i.codeChanged, CODE_CHANGED);
  assert.equal(CODE_CHANGED, "The code changed: another key was proved for this agent. Compare the new code.");
  assert.equal(i.approve.blocked, COMPARE_FIRST);
  item(agents, PENDING);
  assert.deepEqual(announced, [CODE_CHANGED], "said once");
  assert.equal(agents.approve(PENDING), false);
  agents.tick(PENDING, true);
  assert.equal(item(agents, PENDING).codeChanged, null, "ticking the new code ends the line");
  assert.equal(item(agents, PENDING).approve.blocked, null);
  // The same code proved again changes nothing.
  notice({ kind: "agent", agent: { ...pending, revision: 3, pairing_code: "0A1B-2C3D-4E5F", key_proven_at: "2026-11-20T16:09:00.000Z" } });
  assert.equal(item(agents, PENDING).tick.checked, true);
});

test("approve: the frame carries the revision and the ticked code; done is announced and focus stays on the agent", () => {
  const { host, model, agents, announced, notice } = live();
  agents.tick(PENDING, true);
  assert.equal(agents.approve(PENDING), true);
  assert.deepEqual(host.last("approve_agent").params, { agent_id: PENDING, expected_revision: 2, pairing_code: "4E7A-9852-EC06" });
  assert.equal(item(agents, PENDING).approve.blocked, "Sending…");
  assert.equal(item(agents, PENDING).remove.blocked, "Sending…", "one command of an agent at a time");
  assert.equal(agents.approve(PENDING), false, "not sent twice");
  notice({ kind: "agent", agent: APPROVED_NOTICE });
  host.reply("approve_agent", result("accept-owner-response-approve-agent.json"));
  assert.deepEqual(announced, ["Claude Code (calendar folder) is approved. Its program can connect now."]);
  assert.deepEqual(agents.takeFocus(), { kind: "agent", id: PENDING });
  assert.equal(model.grants.has("grant-31"), false, "the answer's grant is not taken; it comes with its change");
  const i = item(agents, PENDING);
  assert.equal(i.pending, false);
  assert.equal(i.state, "Not connected.");
  assert.deepEqual(i.grants, []);
});

test("approve: each answer that is not done", async () => {
  const { host, agents, announced } = live();
  const again = (): void => {
    agents.tick(PENDING, true);
    assert.equal(agents.approve(PENDING), true);
  };
  again();
  host.fail("approve_agent", CONFLICT);
  assert.equal(agents.agentNote(PENDING), APPROVE_CONFLICT);
  assert.equal(APPROVE_CONFLICT, "This agent changed just now: it may have proved a new key. Nothing was approved. Compare the code again.");
  assert.equal(item(agents, PENDING).tick.checked, false, "a conflict clears the tick");
  assert.equal(host.methods().at(-1), "get_snapshot", "the page did not hold the newer record");
  host.reply("get_snapshot", RICH);
  host.reply("subscribe", { cursor: RICH.cursor });
  again();
  host.fail("approve_agent", invalid("/params/pairing_code"));
  assert.equal(agents.agentNote(PENDING), CODE_NOT_CURRENT);
  assert.equal(CODE_NOT_CURRENT, "The code you compared is not the code of this agent's key now. Nothing was approved. Compare the code shown now.");
  assert.equal(item(agents, PENDING).tick.checked, false);
  again();
  host.fail("approve_agent", invalid("/params"));
  assert.equal(agents.agentNote(PENDING), NO_ROOM_TO_APPROVE);
  assert.equal(NO_ROOM_TO_APPROVE, "Fabric Calendar has no room left for the permission that approving gives, so nothing was approved.");
  assert.equal(item(agents, PENDING).tick.checked, true, "the code was right; the tick stays");
  agents.approve(PENDING);
  host.fail("approve_agent", UNKNOWN);
  assert.equal(agents.agentNote(PENDING), "The broker did not approve Claude Code (calendar folder): approve_all is not a method of the owner channel.");
  host.refusal = { kind: "io", detail: "broken pipe" };
  agents.approve(PENDING);
  const first = host.last("approve_agent").id;
  await flush();
  assert.equal(agents.agentNote(PENDING), "It is not known whether Claude Code (calendar folder) was approved. Approving again is safe. (it could not be sent (broken pipe))");
  host.refusal = null;
  agents.approve(PENDING);
  assert.equal(host.last("approve_agent").id, first, "the retry is the same command");
  host.error("approve_agent", "internal");
  assert.equal(agents.agentNote(PENDING), "The broker did not approve Claude Code (calendar folder): Refused by the test.");
  assert.equal(announced.at(-1), agents.agentNote(PENDING));
  assertRequestsValid(host);
});

// ---- An approved agent ----

test("an approved agent's facts, its destination notice, and its controls", () => {
  const { agents } = live();
  const i = item(agents, "agent-codex-desktop");
  assert.deepEqual(facts(i.facts), {
    "Added as": ["Codex desktop"], Connected: ["Not connected"], "Last call": ["None since the broker started", LAST_CALL_NOTE],
    Paused: ["Yes: it can do nothing until you resume it"],
    Added: ["Wednesday, November 18, 2026 at 3:00 AM Central Standard Time"],
    "Key proved": ["Wednesday, November 18, 2026 at 3:02 AM Central Standard Time"],
    Approved: ["Wednesday, November 18, 2026 at 3:04 AM Central Standard Time"],
  });
  assert.deepEqual(i.facts.map((f) => f.term), ["Added as", "Connected", "Last call", "Paused", "Added", "Key proved", "Approved"]);
  assert.deepEqual(i.lines, [
    "You added this agent as Codex desktop. Codex desktop normally sends what it reads to OpenAI. Fabric Calendar cannot check which program uses this agent's key or where that program sends data.",
  ]);
  assert.equal(i.state, "Paused.");
  assert.deepEqual(i.pause, { offered: true, blocked: null, label: "Resume" });
  assert.equal(i.remove.offered, true);
  assert.equal(i.approve.offered, false);
  assert.equal(i.configuration?.toggle, "Show the text for Codex desktop");
  assert.match(facts(item(agents, "agent-claude-code").facts).Connected?.[0] ?? "", /^Since Friday, November 20, 2026/);
  assert.equal(item(agents, "agent-claude-code").state, "Connected.");
});

test("\"Last call\" is as the page last read it, with and without a call time; a removed agent's has no note", () => {
  const { agents, notice } = live();
  assert.equal(LAST_CALL_NOTE, "As this page last read it. It reads again when you open this screen.");
  assert.deepEqual(facts(item(agents, "agent-codex-desktop").facts)["Last call"], ["None since the broker started", LAST_CALL_NOTE]);
  const a = RICH.agents.find((x) => x.agent_id === "agent-codex-desktop");
  assert.ok(a !== undefined);
  notice({ kind: "agent", agent: { ...a, revision: a.revision + 1, last_tool_call_at: "2026-11-20T16:00:00.000Z" } });
  assert.deepEqual(facts(item(agents, "agent-codex-desktop").facts)["Last call"], [
    "Friday, November 20, 2026 at 10:00 AM Central Standard Time", LAST_CALL_NOTE,
  ]);
  assert.equal(facts(agents.removed[0]?.facts ?? [])["Last call"]?.length, 1);
  assert.equal(facts(agents.removed[0]?.facts ?? [])["Last call"]?.includes(LAST_CALL_NOTE), false);
});

test("a time that is null is left out of an approved agent's facts", () => {
  const { agents, notice } = live();
  const a = RICH.agents.find((x) => x.agent_id === "agent-claude-desktop");
  assert.ok(a !== undefined);
  notice({ kind: "agent", agent: { ...a, revision: 4, added_at: null, key_proven_at: null } });
  assert.deepEqual(item(agents, "agent-claude-desktop").facts.map((f) => f.term), ["Added as", "Connected", "Last call", "Paused", "Approved"]);
});

test("the agent built into a test build: where its data goes, no Remove, no text, its own line", () => {
  const { agents } = live();
  const i = item(agents, "agent-ollama");
  assert.deepEqual(facts(i.facts)["Where its data goes"], ["Stays on this computer: Embedded Ollama runtime on this Mac"]);
  assert.equal(facts(i.facts)["Added as"], undefined);
  assert.deepEqual(i.lines, [SEEDED_LINE]);
  assert.equal(SEEDED_LINE, "This agent is built into this test build. It cannot be removed.");
  assert.equal(i.remove.offered, false);
  assert.equal(i.configuration, null);
  assert.equal(i.pause.offered, true);
  assert.equal(agents.askRemove("agent-ollama"), false);
  // The test build's seeded agent of the support data.
  const seeded = live(snapshot(0));
  assert.deepEqual(item(seeded.agents, AGENT.agent_id).lines, [SEEDED_LINE]);
  assert.deepEqual(item(seeded.agents, AGENT.agent_id).grants, []);
});

test("an agent's permissions: the approval's first, then the others newest first, then the ended ones", () => {
  const { host, agents, notice } = live();
  notice({ kind: "grant", grant: { ...ENROLLMENT_GRANT, agent_id: "agent-claude-desktop", origin: { enrollment_id: "agent-claude-desktop" }, created_at: "2026-11-18T09:04:40.000Z" } });
  assert.deepEqual(agents.grants("agent-claude-desktop").map((g) => g.grant_id), ["grant-20", "grant-4", "grant-6"]);
  agents.revoke("grant-4");
  const ended: Grant = { ...RICH.grants.find((g) => g.grant_id === "grant-4")!, revision: 2, ended: { at: "2026-11-20T16:00:00.000Z", reason: "revoked_by_owner" } };
  notice({ kind: "grant", grant: ended });
  host.reply("revoke_grant", { commit_sequence: 1, grant: ended });
  assert.deepEqual(agents.grants("agent-claude-desktop").map((g) => g.grant_id), ["grant-20", "grant-6", "grant-4"]);
  const titles = item(agents, "agent-claude-desktop").grants?.map((g) => [g.title, g.state]);
  assert.deepEqual(titles, [
    ["See the names of your calendars, until you take it back", "In force."],
    ["Change who is invited to an event; Change an event, until you take it back", "In force."],
    ["Create an event, for one request", "Ended while this window was open."],
  ]);
  assert.equal(item(agents, "agent-claude-code").grants?.[0]?.title, "Read the details of events; Read the result of an earlier request, until this agent's current session ends");
});

test("the approval's permission: no purpose, every selected calendar, given when you approved the agent", () => {
  const { agents, notice } = live();
  notice({ kind: "grant", grant: { ...ENROLLMENT_GRANT, agent_id: "agent-claude-desktop", origin: { enrollment_id: "agent-claude-desktop" } } });
  const g = item(agents, "agent-claude-desktop").grants?.[0];
  assert.equal(g?.id, "grant-20");
  assert.deepEqual(g?.facts.map((f) => f.term), ["What it may do", "Calendars", "How long it lasts", "Given", "Given under"]);
  assert.deepEqual(facts(g?.facts ?? []), {
    "What it may do": ["See the names of your calendars"], Calendars: [ALL_SELECTED_CALENDARS],
    "How long it lasts": ["Until you take it back. It has no end date."],
    Given: ["Friday, November 20, 2026 at 9:40 AM Central Standard Time", GIVEN_AT_APPROVAL], "Given under": ["The profile Careful, version 1"],
  });
  assert.equal(ALL_SELECTED_CALENDARS, "Every calendar you have selected, also those you select later");
  assert.equal(GIVEN_AT_APPROVAL, "When you approved this agent");
  assert.equal(g?.sessionNote, null);
  assert.deepEqual(g?.revoke, { offered: true, blocked: null });
});

test("the built-in agent's permission: given by the test build, not at an approval", () => {
  const { agents, notice } = live();
  assert.equal(RICH.agents.find((a) => a.agent_id === "agent-ollama")?.client, null);
  notice({ kind: "grant", grant: { ...ENROLLMENT_GRANT, agent_id: "agent-ollama", origin: { enrollment_id: "agent-ollama" } } });
  const g = item(agents, "agent-ollama").grants?.[0];
  assert.equal(g?.id, "grant-20");
  assert.deepEqual(g?.facts.map((f) => f.term), ["What it may do", "Calendars", "How long it lasts", "Given", "Given under"]);
  assert.deepEqual(facts(g?.facts ?? [])["Given"], ["Friday, November 20, 2026 at 9:40 AM Central Standard Time", GIVEN_BY_TEST_BUILD]);
  assert.equal(GIVEN_BY_TEST_BUILD, "By this test build, to its built-in agent");
});

test("a session permission carries the note on sessions; the others do not", () => {
  const { agents } = live();
  assert.deepEqual(item(agents, "agent-claude-code").grants?.map((g) => g.sessionNote), [SESSION_NOTE]);
  assert.deepEqual(item(agents, "agent-claude-desktop").grants?.map((g) => g.sessionNote), [null, null]);
  assert.equal(SESSION_NOTE, "A session ends when the agent's program closes or quits, when 30 minutes pass without a call, when Fabric Calendar quits or restarts, when another copy of the program connects as this agent, or when the agent is removed. Until then the permission covers every chat in that program.");
  assert.deepEqual(item(agents, "agent-codex-desktop").grants, [], "no permission yet");
});

test("revoke: the frame, in flight once, success announced and the grant kept as ended", () => {
  const { host, model, agents, announced, notice } = live();
  assert.equal(agents.revokeBlocked("grant-6"), null);
  assert.equal(agents.revoke("grant-6"), true);
  assert.deepEqual(host.last("revoke_grant").params, { grant_id: "grant-6", expected_revision: 2 });
  assert.equal(agents.revokeBlocked("grant-6"), "Taking it back…");
  assert.equal(agents.revoke("grant-6"), false, "not sent twice");
  assert.equal(count(host, "revoke_grant"), 1);
  const revoked = result("accept-owner-response-revoke-grant.json");
  notice({ kind: "grant", grant: revoked.grant });
  host.reply("revoke_grant", revoked);
  assert.deepEqual(announced, ["You took back the permission of Claude Desktop."]);
  assert.equal(agents.revokeNote("grant-6"), null);
  assert.deepEqual(agents.grants("agent-claude-desktop").map((g) => g.grant_id), ["grant-4", "grant-6"], "the ended one stays, after the live ones");
  assert.equal(model.grants.get("grant-6")?.ended?.reason, "revoked_by_owner");
  assert.equal(agents.revoke("grant-6"), false, "an ended grant has no button");
  assert.equal(item(agents, "agent-claude-desktop").grants?.[1]?.revoke.offered, false);
  const f = agents.grantFacts(revoked.grant);
  assert.deepEqual(f.map((x) => x.term).filter((t) => /^(What it|How long)/.test(t)), ["What it allowed", "How long it was given for"]);
  assert.deepEqual(f.find((x) => x.term === "Given for request")?.values, ["request-9"], "a request the page does not hold: its id");
  const live6 = agents.grantFacts({ ...revoked.grant, ended: null, origin: { ...revoked.grant.origin, request_id: "request-17" } });
  assert.deepEqual(live6.map((x) => x.term).filter((t) => /^(What it|How long)/.test(t)), ["What it may do", "How long it lasts"]);
  assert.deepEqual(live6.find((x) => x.term === "Given for request")?.values,
    ["Change who is invited to an event, from Claude Desktop (request request-17)"]);
  assert.match(f.find((x) => x.term === "Ended")?.values[0] ?? "", /You took it back\.$/);
  assert.deepEqual(f.find((x) => x.term === "Given under")?.values, ["The profile Assistant hours, version 2"]);
  assert.deepEqual(f.find((x) => x.term === "How long it was given for")?.values, ["Until you take it back. It has no end date."]);
  assert.deepEqual(f.find((x) => x.term === "Groups")?.values, ["Team", "Family (Google contacts)"]);
  assert.equal(f[0]?.untrusted, true);
});

test("revoke: a conflict changed nothing and the page reads the current state", () => {
  const { host, agents, announced } = live();
  agents.revoke("grant-5");
  host.fail("revoke_grant", CONFLICT);
  assert.equal(agents.revokeNote("grant-5"), "This permission changed just now, so nothing was taken back. Look at it again, then try again.");
  assert.equal(announced.at(-1), agents.revokeNote("grant-5"));
  assert.equal(host.methods().at(-1), "get_snapshot");
});

test("revoke: no answer says it is not known, and the retry is the same command", async () => {
  const { host, agents } = live();
  host.refusal = { kind: "io", detail: "broken pipe" };
  agents.revoke("grant-4");
  const first = host.last("revoke_grant").id;
  await flush();
  assert.match(agents.revokeNote("grant-4") ?? "", /^It is not known whether the permission was taken back\. Taking it back again is safe\./);
  host.refusal = null;
  agents.revoke("grant-4");
  assert.equal(host.last("revoke_grant").id, first);
  host.error("revoke_grant", "internal");
  assert.equal(agents.revokeNote("grant-4"), "The broker did not take the permission back: Refused by the test.");
});

test("revoke, pause, approve and remove are not sent while the broker is not ready", () => {
  const { host, model, agents } = live();
  agents.tick(PENDING, true);
  host.state({ name: "disconnected", reason: "exited", detail: "exit code 1" });
  const sent = host.raw.length;
  assert.equal(agents.revokeBlocked("grant-6"), model.notReadyText);
  assert.equal(item(agents, "agent-claude-code").pause.blocked, "Not available while the broker is not running.");
  assert.equal(item(agents, PENDING).approve.blocked, "Not available while the broker is not running.");
  assert.equal(agents.revoke("grant-6"), false);
  assert.equal(agents.pause("agent-claude-code", true), false);
  assert.equal(agents.approve(PENDING), false);
  assert.equal(agents.askRemove("agent-claude-code"), false);
  agents.toggleConfiguration("agent-claude-code");
  assert.equal(item(agents, "agent-claude-code").configuration?.status, model.notReadyText);
  assert.equal(host.raw.length, sent);
});

// ---- Pause ----

test("pause and resume one agent: the frames and the announcements; a pending agent has no Pause", () => {
  const { host, agents, announced, notice } = live();
  const one = result("accept-owner-response-pause-agent-one.json");
  assert.equal(agents.pause("agent-claude-code", true), true);
  assert.deepEqual(host.last("pause_agent").params, { target: { kind: "agent", agent_id: "agent-claude-code", expected_revision: 5 }, paused: true });
  assert.equal(item(agents, "agent-claude-code").pause.blocked, "Sending…");
  assert.equal(agents.pause("agent-claude-code", true), false);
  notice({ kind: "agent", agent: one.agents[0] });
  host.reply("pause_agent", one);
  assert.equal(announced.at(-1), "Claude Code is paused.");
  assert.equal(item(agents, "agent-claude-code").pause.label, "Resume");
  agents.pause("agent-claude-code", false);
  assert.deepEqual(host.last("pause_agent").params, { target: { kind: "agent", agent_id: "agent-claude-code", expected_revision: 6 }, paused: false });
  host.reply("pause_agent", { commit_sequence: 1, agents: [{ ...one.agents[0], revision: 7, paused: false }] });
  assert.equal(announced.at(-1), "Claude Code can work again.");
  assert.equal(agents.pause(PENDING, true), false, "pausing a pending agent would get conflict");
  assert.equal(agents.pause(REMOVED, true), false);
});

test("pause: a conflict changed nothing; the page refreshes only when it does not hold the newer record", () => {
  const { host, agents, notice, model } = live();
  agents.pause("agent-claude-code", true);
  host.fail("pause_agent", CONFLICT);
  assert.equal(agents.agentNote("agent-claude-code"), "This agent's record changed just now, so nothing was paused. Try again.");
  assert.equal(host.methods().at(-1), "get_snapshot");
  host.reply("get_snapshot", RICH);
  host.reply("subscribe", { cursor: RICH.cursor });
  assert.equal(model.ready, true);
  // The newer record arrived as a notice before the answer: no refresh.
  agents.pause("agent-ollama", false);
  const agent = RICH.agents.find((a) => a.agent_id === "agent-ollama");
  assert.ok(agent !== undefined);
  notice({ kind: "agent", agent: { ...agent, revision: 8, paused: true } });
  const sent = host.raw.length;
  host.fail("pause_agent", CONFLICT);
  assert.equal(host.raw.length, sent);
  assert.equal(agents.agentNote("agent-ollama"), "This agent's record changed just now, so nothing was resumed. Try again.");
});

// ---- Removing ----

test("remove asks first; Keep it sends nothing and returns focus to Remove", () => {
  const { host, agents } = live();
  assert.equal(agents.askRemove("agent-codex-desktop"), true);
  const i = item(agents, "agent-codex-desktop");
  assert.equal(i.remove.confirming,
    "Remove Codex Desktop? It can no longer connect, its permissions end, and its requests that were not handed to the calendar yet are cancelled. A request already handed to the calendar runs to its end. A removed agent cannot be brought back; its record stays.");
  assert.equal(i.remove.confirmLabel, "Remove Codex Desktop");
  agents.cancelRemove();
  assert.equal(item(agents, "agent-codex-desktop").remove.confirming, null);
  assert.deepEqual(agents.takeFocus(), { kind: "remove", id: "agent-codex-desktop" });
  assert.equal(count(host, "remove_agent"), 0);
  assert.equal(agents.confirmRemove(), false, "nothing to confirm");
});

test("remove: the frame; done is announced, focus goes to Removed agents, and the agent moves there", () => {
  const { host, agents, announced, notice } = live();
  agents.askRemove("agent-codex-desktop");
  assert.equal(agents.confirmRemove(), true);
  assert.deepEqual(host.last("remove_agent").params, { agent_id: "agent-codex-desktop", expected_revision: 2 });
  assert.equal(agents.confirmRemove(), false, "not sent twice");
  const removed = result("accept-owner-response-remove-agent.json");
  notice({ kind: "agent", agent: removed.agent });
  host.reply("remove_agent", removed);
  assert.deepEqual(announced, ["Codex Desktop was removed."]);
  assert.deepEqual(agents.takeFocus(), { kind: "removed" });
  assert.equal(agents.agents.some((i) => i.id === "agent-codex-desktop"), false);
  assert.deepEqual(agents.removed.map((r) => r.id), ["agent-codex-desktop", REMOVED]);
  assertRequestsValid(host);
});

test("remove: each answer that is not done", async () => {
  const { host, agents } = live();
  const id = "agent-claude-desktop";
  agents.askRemove(id);
  agents.confirmRemove();
  host.fail("remove_agent", CONFLICT);
  assert.equal(agents.agentNote(id), REMOVE_CONFLICT);
  assert.equal(REMOVE_CONFLICT, "This agent's record changed just now, so nothing was removed. Try again.");
  assert.equal(item(agents, id).remove.confirming, null, "after an answer the first step starts again");
  assert.deepEqual(agents.takeFocus(), { kind: "remove", id });
  host.reply("get_snapshot", RICH);
  host.reply("subscribe", { cursor: RICH.cursor });
  agents.askRemove(id);
  agents.confirmRemove();
  host.fail("remove_agent", UNKNOWN);
  assert.equal(agents.agentNote(id), "The broker did not remove Claude Desktop: approve_all is not a method of the owner channel.");
  host.refusal = { kind: "io", detail: "broken pipe" };
  agents.askRemove(id);
  agents.confirmRemove();
  const first = host.last("remove_agent").id;
  await flush();
  assert.equal(agents.agentNote(id), "It is not known whether Claude Desktop was removed. Removing again is safe. (it could not be sent (broken pipe))");
  assert.notEqual(item(agents, id).remove.confirming, null, "without an answer the same remove may be sent again");
  host.refusal = null;
  agents.confirmRemove();
  assert.equal(host.last("remove_agent").id, first);
  host.error("remove_agent", "internal");
  assert.equal(agents.agentNote(id), "The broker did not remove Claude Desktop: Refused by the test.");
  assert.equal(agents.askRemove(REMOVED), false, "a removed agent has no Remove");
});

test("a pending agent can be removed", () => {
  const { host, agents } = live();
  assert.equal(agents.askRemove(PENDING), true);
  agents.confirmRemove();
  assert.deepEqual(host.last("remove_agent").params, { agent_id: PENDING, expected_revision: 2 });
});

// ---- Removed agents ----

test("removed agents: the count, newest removal first, the open requests, what each lists", () => {
  const { host, agents, notice } = live();
  assert.equal(agents.removedOpen, false, "closed at first");
  assert.equal(agents.removedTitle, "Removed agents: 1");
  assert.deepEqual(agents.removed.map((r) => r.id), [REMOVED]);
  const old = agents.removed[0];
  assert.deepEqual(old?.facts.map((f) => f.term), ["Added as", "Added", "Key proved", "Approved", "Removed", "Last call"]);
  assert.deepEqual(facts(old?.facts ?? [])["Removed"], ["Friday, November 20, 2026 at 9:58 AM Central Standard Time"]);
  assert.deepEqual(old?.open, []);
  assert.deepEqual(old?.ended, []);
  // A request of the removed agent still open, and one that ended; a permission of it that ended.
  notice({ kind: "request", request: { ...request("dispatching", 3, undefined, "request-old-1"), agent_id: REMOVED } });
  notice({ kind: "request", request: { ...request("cancelled", 3, undefined, "request-old-2"), agent_id: REMOVED } });
  notice({ kind: "request", request: { ...request("cancelled", 3, undefined, "request-old-3"), agent_id: REMOVED, tool: "fabric_calendar_list", account_id: null } });
  const g = RICH.grants.find((x) => x.grant_id === "grant-4");
  assert.ok(g !== undefined);
  notice({ kind: "grant", grant: { ...g, grant_id: "grant-old", agent_id: REMOVED, revision: 2, ended: { at: "2026-11-20T15:58:02.000Z", reason: "agent_removed" } } });
  assert.equal(agents.removedTitle, "Removed agents: 1, 1 with a request still open");
  const r = agents.removed[0];
  assert.deepEqual(r?.open, ["Create an event: Being sent to the calendar."]);
  assert.deepEqual(r?.ended, [
    "Create an event: Cancelled.",
    "See the names of your calendars: Ended without releasing the list of your calendars to the agent.",
    "Permission: Create an event, for one request. Ended Friday, November 20, 2026 at 9:58 AM Central Standard Time. The agent was removed.",
  ]);
  // A second removal comes first.
  const desk = RICH.agents.find((a) => a.agent_id === "agent-claude-desktop");
  assert.ok(desk !== undefined);
  notice({ kind: "agent", agent: { ...desk, revision: 4, enrollment: "removed", removed_at: "2026-11-20T16:30:00.000Z", paused: true } });
  assert.deepEqual(agents.removed.map((x) => x.id), ["agent-claude-desktop", REMOVED]);
  assert.equal(agents.removedTitle, "Removed agents: 2, 2 with a request still open", "request-17 of Claude Desktop is still open");
  assert.equal(REMOVED_NOTE, "Requests and permissions that ended before this window opened are not listed.");
  agents.toggleRemoved();
  assert.equal(agents.removedOpen, true);
  assert.equal(count(host, "get_agent_configuration"), 0);
});

test("a permission of an agent the page has no record of is shown under that agent's id, and can be taken back", () => {
  const { host, agents, notice } = live();
  const unknown = () => agents.unknown; // read anew each time, not narrowed
  assert.deepEqual(unknown(), []);
  notice({ kind: "grant", grant: ENROLLMENT_GRANT }); // of agent-cursor, which the snapshot does not list
  const [u] = unknown();
  assert.equal(unknown().length, 1);
  assert.equal(u?.id, "agent-cursor");
  assert.equal(u?.name, "An agent this app does not know (agent-cursor)");
  assert.equal(u?.line, "The broker listed a permission of this agent, but not the agent.");
  assert.deepEqual(u?.grants.map((g) => [g.id, g.title, g.revoke]), [
    ["grant-20", "See the names of your calendars, until you take it back", { offered: true, blocked: null }],
  ]);
  assert.equal(agents.agents.some((i) => i.id === "agent-cursor"), false, "no Pause, no Remove, no text, no facts");
  assert.equal(agents.revoke("grant-20"), true);
  assert.deepEqual(host.last("revoke_grant").params, { grant_id: "grant-20", expected_revision: 1 });
  host.reply("revoke_grant", { commit_sequence: 1, grant: { ...ENROLLMENT_GRANT, revision: 2, ended: { at: "2026-11-20T16:00:00.000Z", reason: "revoked_by_owner" } } });
  assert.equal(unknown()[0]?.grants.length, 1, "the page takes the end from the change, not the answer");
  notice({ kind: "agent", agent: { ...PENDING_NOTICE, agent_id: "agent-cursor", registered_name: "Cursor" } });
  assert.deepEqual(unknown(), [], "once the agent is known its permissions are under it");
});

test("a removed agent's permission that did not end is shown in full, with Take back; an ended one is a line", () => {
  const { host, agents, notice } = live();
  const g = RICH.grants.find((x) => x.grant_id === "grant-4");
  assert.ok(g !== undefined);
  notice({ kind: "grant", grant: { ...g, grant_id: "grant-left", agent_id: REMOVED } });
  const r = agents.removed[0];
  assert.deepEqual(r?.grants.map((x) => [x.id, x.title, x.state, x.revoke.offered]), [["grant-left", "Create an event, for one request", "In force.", true]]);
  assert.deepEqual(r?.ended, []);
  assert.equal(agents.revoke("grant-left"), true);
  assert.deepEqual(host.last("revoke_grant").params, { grant_id: "grant-left", expected_revision: 1 });
  notice({ kind: "grant", grant: { ...g, grant_id: "grant-left", agent_id: REMOVED, revision: 2, ended: { at: "2026-11-20T16:00:00.000Z", reason: "revoked_by_owner" } } });
  assert.deepEqual(agents.removed[0]?.grants, []);
  assert.deepEqual(agents.removed[0]?.ended, [
    "Permission: Create an event, for one request. Ended Friday, November 20, 2026 at 10:00 AM Central Standard Time. You took it back.",
  ]);
});

test("a read's one-request permission: how long it lasts while its result is held, and why it ended", () => {
  const { agents, notice } = live();
  const g4 = RICH.grants.find((x) => x.grant_id === "grant-4");
  assert.ok(g4 !== undefined && g4.term.kind === "one_request");
  const at = "2026-11-20T16:00:00.000Z";
  const when = "Friday, November 20, 2026 at 10:00 AM Central Standard Time";
  for (const tool of ["fabric_calendar_availability", "fabric_calendar_read"] as const) {
    const read: Grant = { ...g4, grant_id: `grant-${tool}`, agent_id: REMOVED, tools: [tool] };
    assert.deepEqual(facts(agents.grantFacts(read))["How long it lasts"], [
      "Only the one request it was given for",
      "If that request reads something, the permission stays in force until the result is released to the agent, for at most 24 hours",
      "If you take it back before then, the agent gets the result only if another of its permissions covers it",
    ], tool);
    const ended: Grant = { ...read, revision: 2, ended: { at, reason: "consumed" } };
    const f = facts(agents.grantFacts(ended));
    assert.deepEqual(f["How long it was given for"], ["Only the one request it was given for"], tool);
    assert.deepEqual(f["Ended"], [`${when}. The one request it was given for has ended. Fabric holds no result of it for the agent.`], tool);
    notice({ kind: "grant", grant: ended });
  }
  // The line of an ended permission under a removed agent says the same.
  assert.deepEqual(agents.removed[0]?.ended, (["See when you are free or busy", "Read the details of events"]).map((what) =>
    `Permission: ${what}, for one request. Ended ${when}. The one request it was given for has ended. Fabric holds no result of it for the agent.`));
  // Any other one-request permission keeps its words.
  const change: Grant = { ...g4, revision: 2, ended: { at, reason: "consumed" } };
  assert.deepEqual(facts(agents.grantFacts(change))["Ended"], [`${when}. The one request it was given for has ended.`]);
  assert.deepEqual(facts(agents.grantFacts({ ...g4 }))["How long it lasts"], ["Only the one request it was given for"]);
  // A held result that was not released within 24 hours.
  const expired: Grant = fixture("accept-record-grant-ended-result-expired.json");
  assert.deepEqual(facts(agents.grantFacts(expired))["Ended"], [
    "Friday, November 20, 2026 at 12:00 PM Central Standard Time. The result of the request it was given for was not released to the agent within 24 hours, and Fabric deleted it.",
  ]);
});

test("with no removed agent the part is not shown", () => {
  const { agents } = live(snapshot(0));
  assert.equal(agents.removedTitle, null);
  assert.equal(removedHeading(3, 0), "Removed agents: 3");
  assert.equal(removedHeading(3, 2), "Removed agents: 3, 2 with a request still open");
});

test("every command and query of the screen sends a valid owner request", async () => {
  const { host, agents } = live();
  agents.chooseClient("claude_desktop");
  agents.editName("Desk");
  agents.add();
  agents.toggleConfiguration("agent-claude-code");
  agents.tick(PENDING, true);
  agents.approve(PENDING);
  agents.askRemove("agent-codex-desktop");
  agents.confirmRemove();
  agents.revoke("grant-6");
  agents.pause("agent-claude-code", true);
  host.refusal = { kind: "io", detail: "broken pipe" };
  agents.revoke("grant-5");
  await flush();
  host.refusal = null;
  agents.revoke("grant-5");
  assert.deepEqual(new Set(host.methods()), new Set([
    "hello", "get_snapshot", "subscribe", "get_request_details", "add_agent", "get_agent_configuration", "approve_agent", "remove_agent",
    "revoke_grant", "pause_agent",
  ]));
  assertRequestsValid(host);
});

test("\"No agent yet.\" only while the part lists no agent at all, also none the page does not know", () => {
  const { agents, notice } = live({ ...RICH, agents: [], grants: [], requests: [] });
  assert.equal(agents.noAgent, "No agent yet.");
  notice({ kind: "grant", grant: ENROLLMENT_GRANT }); // of agent-cursor, which the page does not know
  assert.equal(agents.unknown.length, 1);
  assert.equal(agents.noAgent, null);
  const rich = live();
  assert.equal(rich.agents.noAgent, null);
});
