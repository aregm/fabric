// The Agents screen without the DOM (S07; SR-1 to SR-6, SR-8): adding an agent, the text for its
// program, comparing and approving a pending agent's code, each agent's facts, Pause and the
// permissions given to it, removing an agent, and the removed agents. Agents and permissions come
// only from the snapshot and its changes, never from a command's answer: the page shows what the
// broker reports and sends the owner's commands through `model.command`.
import type { Agent, AgentClient, Grant, ParamsAddAgent } from "../../../../contracts/desktop/v1/typescript/src/contract.ts";
import { Commands } from "./commands.ts";
import type { Model } from "./model.ts";
import { ROW_NAME } from "./profiles.ts";
import { isLabel } from "./shape.ts";
import { currentHealth } from "./status.ts";
import {
  AGENT_CHANNEL_TEXT, AGENT_CLIENT_TEXT, SESSION_NOTE, TERMINAL, UNKNOWN_METHOD, agentFacts, agentName, formatInstant, grantFacts,
  grantEndText, grantTitle, requestStateLine, requestTitle,
} from "./text.ts";
import type { Fact, GrantSource } from "./text.ts";

// ---- The words of the screen ----

export const SIGN_IN_LINE = "The sign-in to your calendar accounts stays with Fabric Calendar. An agent never receives it: it asks Fabric Calendar, which acts only as your rules and your decisions allow.";
export const PARTS = { add: "Add an agent", agents: "Agents", removed: "Removed agents" } as const;
export const NO_AGENT = "No agent yet.";

export const ADD_INTRO = "An agent is a program that asks Fabric Calendar to read or change your calendar for you. Adding one here lets it do nothing yet: its program must connect, and you must approve it.";
export const CLIENT_LEGEND = "Which program is it?";
export const CLIENT_NOTE = "Fabric Calendar keeps your answer and shows it with the agent. It cannot check which program actually uses the agent. A wrong answer is corrected only by removing the agent and adding it again.";
export const NAME_LABEL = "Name";
export const NAME_HINT = "A name you will recognize.";
export const ROOM_NOTE = "Fabric Calendar keeps every agent's record, also after you remove it, and has room for a limited number. A removed agent does not give its room back.";
export const ADD_BUTTON = "Add agent";
export const NO_CLIENT = "Choose which program it is.";
export const BAD_NAME = "Give the agent a name of 1 to 200 characters.";
export const NO_ROOM = "Fabric Calendar has no room left for another agent. Removing an agent does not make room.";
export const ADD_NOT_KNOWN = "It is not known whether the agent was added. Adding it again is safe.";
export const ADD_REFUSED = "The broker did not add the agent:";
export const SENDING = "Sending…";

export const READING_TEXT = "Reading the text…";
export const COPY_BUTTON = "Copy the text";
export const COPIED = "Copied.";
export const NOT_COPIED = "The text could not be copied from here. Select it in the field and copy it yourself.";
export const NO_BRIDGE = "Fabric Calendar cannot find its bridge program, which the agent's program starts. Move Fabric Calendar into the Applications folder and open it from there.";
export const TEXT_REFUSED = "The broker did not give the text:";

export const NOT_APPROVED = "Not approved yet.";
export const SAME_CODES = "Approve only if the two codes are the same. A different code means that another program proved a key for this agent.";
export const ALLOWS_HEADING = "What approving allows";
export const TICK_LABEL = "I compared the two codes and they are the same.";
export const COMPARE_FIRST = "Compare the codes first.";
export const NO_CODE_YET = "There is no code to compare yet.";
export const CODE_CHANGED = "The code changed: another key was proved for this agent. Compare the new code.";
export const APPROVE_CONFLICT = "This agent changed just now: it may have proved a new key. Nothing was approved. Compare the code again.";
export const CODE_NOT_CURRENT = "The code you compared is not the code of this agent's key now. Nothing was approved. Compare the code shown now.";
export const NO_ROOM_TO_APPROVE = "Fabric Calendar has no room left for the permission that approving gives, so nothing was approved.";

export const ADDED_AS = "Added as";
export const SEEDED_LINE = "This agent is built into this test build. It cannot be removed.";
export const PERMISSIONS_HEADING = "Permissions";
export const NO_PERMISSION = "No permission yet.";
export const KEEP_IT = "Keep it";
export const REMOVE_CONFLICT = "This agent's record changed just now, so nothing was removed. Try again.";
export const REMOVED_NOTE = "Requests and permissions that ended before this window opened are not listed.";
export const OPEN_REQUESTS_HEADING = "Requests still open";
export const ENDED_HEADING = "Ended while this window was open";
export const UNKNOWN_AGENT_LINE = "The broker listed a permission of this agent, but not the agent.";

// The program an agent was added as; an agent the owner did not add names none.
export function clientName(a: Agent): string {
  return a.client === null ? "its program" : AGENT_CLIENT_TEXT[a.client];
}

export const showTextLabel = (client: string): string => `Show the text for ${client}`;
export const hideTextLabel = (client: string): string => `Hide the text for ${client}`;
export const textLabel = (client: string): string => `Text for ${client}`;
export const pasteLine = (client: string): string =>
  `Paste this text into ${client} as the text itself says. It holds where Fabric Calendar's bridge program is and this agent's id, and nothing secret.`;
export const addedText = (name: string): string => `${name} was added. It waits for its program to connect.`;
export const approvedText = (name: string): string => `${name} is approved. Its program can connect now.`;
export const removeQuestion = (name: string): string =>
  `Remove ${name}? It can no longer connect, its permissions end, and its requests that were not handed to the calendar yet are cancelled. A request already handed to the calendar runs to its end. A removed agent cannot be brought back; its record stays.`;
export const bridgeCommand = (agentId: string): string => `fabric-mcp-bridge code --enrollment ${agentId}`;
// A pending agent's only line while programs of agents cannot connect in this run.
export const cannotConnectLine = (client: string): string =>
  `${AGENT_CHANNEL_TEXT.not_listening}, so ${client} cannot connect and no code can appear here.`;

// Where the agent's program normally sends what it reads, as the owner named the program. Empty for
// an agent the owner did not add.
export function destinationNotice(a: Agent): string {
  if (a.client === null) return "";
  const client = AGENT_CLIENT_TEXT[a.client];
  const where = a.destination.kind === "cloud"
    ? `${client} normally sends what it reads to ${a.destination.processor}.`
    : `${client} normally keeps what it reads on this computer (${a.destination.endpoint}).`;
  return `You added this agent as ${client}. ${where} Fabric Calendar cannot check which program uses this agent's key or where that program sends data.`;
}

// What approving a pending agent gives, in the order of the design (SR-4, OD8).
export function approvalAllows(a: Agent): string[] {
  return [
    `Approving gives this agent one permission. With it, this agent's calendar lists need no approval from you each time, while your profile allows "${ROW_NAME.list_and_availability}". It lasts until you take it back or remove the agent.`,
    destinationNotice(a),
    "This includes calendars you select or accounts you connect later.",
    "A calendar list holds, for each selected calendar of each connected account: the account, the calendar's id and name, whether you can write to it, and whether it is the Agent Drafts calendar. It holds no events.",
    "You can take this permission back by itself, under the agent's permissions. The agent then asks you the next time, unless your profile blocks listing.",
  ].filter((line) => line !== "");
}

export function removedHeading(count: number, withOpen: number): string {
  return withOpen === 0 ? `Removed agents: ${count}` : `Removed agents: ${count}, ${withOpen} with a request still open`;
}

// ---- What the view shows ----

export type AddField = "client" | "name";

export interface AddForm {
  readonly client: AgentClient | null;
  readonly name: string;
  readonly problems: Readonly<Record<AddField, string | null>>;
  readonly note: string | null; // the result of the last add that did not succeed
  readonly blocked: string | null; // why "Add agent" does nothing now
}

// The text for an agent's program, as get_agent_configuration last answered.
export type ConfigurationState =
  | { readonly kind: "reading" }
  | { readonly kind: "text"; readonly text: string }
  | { readonly kind: "none" }
  | { readonly kind: "refused"; readonly text: string };

export interface ConfigurationView {
  readonly open: boolean;
  readonly toggle: string; // "Show the text for …" or "Hide the text for …"
  readonly state: ConfigurationState | null; // null while closed
  readonly status: string | null; // the line instead of a text: reading, none, refused
  readonly label: string;
  readonly paste: string;
  readonly copied: string | null; // the copy's result line
}

export interface PendingCode {
  readonly connected: string; // "… proved a key at …. Its code:"
  readonly code: string;
  readonly compare: string;
  readonly command: string; // the bridge program's command, shown as code
  readonly path: string;
  readonly option: string; // which option of the text the command needs too
  readonly same: string;
}

export interface Availability {
  readonly offered: boolean;
  readonly blocked: string | null; // why it does nothing now; null when it can be pressed
}

export interface GrantItem {
  readonly id: string;
  readonly title: string;
  readonly state: string;
  readonly facts: readonly Fact[];
  readonly sessionNote: string | null;
  readonly revoke: Availability;
  readonly note: string | null;
}

export interface AgentItem {
  readonly id: string;
  readonly name: string;
  readonly pending: boolean;
  readonly state: string; // the first line
  readonly lines: readonly string[]; // a pending agent's waiting lines, an approved agent's destination notice or the seeded line
  readonly code: PendingCode | null;
  readonly allows: readonly string[]; // empty for an approved agent
  readonly tick: { readonly shown: boolean; readonly checked: boolean };
  readonly codeChanged: string | null;
  readonly approve: Availability;
  readonly facts: readonly Fact[];
  readonly pause: Availability & { readonly label: "Pause" | "Resume" };
  readonly remove: Availability & { readonly confirming: string | null; readonly confirmLabel: string };
  readonly configuration: ConfigurationView | null; // null when the agent has no text for a program
  readonly grants: readonly GrantItem[] | null; // null for a pending agent
  readonly note: string | null; // the last problem of a command of this agent
}

export interface RemovedItem {
  readonly id: string;
  readonly name: string;
  readonly facts: readonly Fact[];
  readonly grants: readonly GrantItem[]; // permissions that did not end at the removal (a fault of the broker), shown in full
  readonly open: readonly string[]; // its requests still open, one line each
  readonly ended: readonly string[]; // its requests and permissions that ended while this window was open
}

// An agent id that holds a permission while the page has no record of the agent.
export interface UnknownItem {
  readonly id: string;
  readonly name: string;
  readonly line: string;
  readonly grants: readonly GrantItem[];
}

// Where focus goes after an action the owner started.
export type AgentFocus =
  | { readonly kind: "agent"; readonly id: string } // the agent's heading
  | { readonly kind: "remove"; readonly id: string } // the agent's "Remove" button
  | { readonly kind: "removed" } // the heading of "Removed agents"
  | { readonly kind: "field"; readonly field: AddField };

interface Configuration {
  open: boolean;
  state: ConfigurationState;
  read: number; // the read whose answer counts
  copied: string | null;
}

const agentKey = (id: string): string => `agent:${id}`;
const grantKey = (id: string): string => `grant:${id}`;
const time = (ms: string | null | undefined): number => (ms == null ? 0 : Date.parse(ms));

// Whether an agent has a text for its program: one the owner added and did not remove.
export function hasConfiguration(a: Agent): boolean {
  return a.client !== null && a.enrollment !== "removed";
}

export class AgentsModel {
  private readonly model: Model;
  private readonly commands: Commands;
  private client: AgentClient | null = null;
  private name = "";
  private problems: Record<AddField, string | null> = { client: null, name: null };
  private addNote: string | null = null;
  private adding = false;
  private readonly configs = new Map<string, Configuration>();
  private reads = 0;
  private readonly ticks = new Map<string, string>(); // agent id -> the code that was shown when the box was ticked
  private readonly seen = new Map<string, string | null>(); // agent id -> the code last shown
  private readonly codeChanged = new Set<string>();
  private confirming: string | null = null; // the agent whose remove waits for its second step
  private focus: AgentFocus | null = null;
  removedOpen = false; // "Removed agents" is closed at first

  constructor(model: Model) {
    this.model = model;
    this.commands = new Commands(model);
  }

  // ---- Add an agent ----

  get form(): AddForm {
    return {
      client: this.client, name: this.name, problems: { ...this.problems }, note: this.addNote,
      blocked: this.adding ? SENDING : this.model.notReadyText,
    };
  }

  chooseClient(client: AgentClient): void {
    this.client = client;
    this.problems.client = null;
    this.model.changed();
  }

  editName(text: string): void {
    if (text === this.name) return;
    this.name = text;
    this.problems.name = null;
    this.model.changed();
  }

  add(): boolean {
    if (this.form.blocked !== null) return false;
    const name = this.name.trim();
    this.problems = { client: this.client === null ? NO_CLIENT : null, name: isLabel(name) ? null : BAD_NAME };
    this.addNote = null;
    const first = this.problems.client !== null ? "client" : this.problems.name !== null ? "name" : null;
    if (first !== null || this.client === null) {
      this.model.announce([this.problems.client, this.problems.name].filter((p) => p !== null).join(" "));
      if (first !== null) this.focus = { kind: "field", field: first };
      this.model.changed();
      return false;
    }
    const params: ParamsAddAgent = { registered_name: name, client: this.client };
    this.adding = true;
    this.model.command("add_agent", params, (result) => {
      this.adding = false;
      this.client = null;
      this.name = "";
      this.problems = { client: null, name: null };
      const id = result.agent.agent_id; // only the id: the agent itself comes with its change
      this.focus = { kind: "agent", id };
      this.model.announce(addedText(name));
      this.openConfiguration(id);
    }, (f) => {
      this.adding = false;
      const e = f.error;
      if (e?.code === "invalid_params" && e.detail.pointer === "/params/registered_name") {
        this.problems.name = NO_ROOM;
        this.focus = { kind: "field", field: "name" };
        this.model.announce(NO_ROOM);
        return;
      }
      this.addNote = e?.code === "unknown_method" ? UNKNOWN_METHOD
        : f.code === null ? `${ADD_NOT_KNOWN} (${f.text})`
        : `${ADD_REFUSED} ${f.text}`;
      this.model.announce(this.addNote);
    });
    this.model.changed();
    return true;
  }

  // ---- The agents ----

  // Pending and approved agents, in the broker's order: an approved agent keeps its place.
  get agents(): AgentItem[] {
    this.follow();
    return [...this.model.agents.values()].filter((a) => a.enrollment !== "removed").map((a) => this.item(a));
  }

  // Agents the page has no record of but that hold a permission, so that no permission is hidden.
  get unknown(): UnknownItem[] {
    const ids = new Set<string>();
    for (const g of this.model.grants.values()) if (!this.model.agents.has(g.agent_id)) ids.add(g.agent_id);
    return [...ids].map((id) => ({
      id, name: agentName(this.model.names, id), line: UNKNOWN_AGENT_LINE, grants: this.grants(id).map((g) => this.grantItem(g)),
    }));
  }

  // "No agent yet." only while the part "Agents" lists nothing at all, also no agent the page does not know.
  get noAgent(): string | null {
    return this.agents.length === 0 && this.unknown.length === 0 ? NO_AGENT : null;
  }

  // Removed agents, newest removal first.
  get removed(): RemovedItem[] {
    return this.removedAgents().map((a) => this.removedItem(a));
  }

  // The heading of "Removed agents"; null while there is none, and the part is not shown.
  get removedTitle(): string | null {
    const removed = this.removedAgents();
    if (removed.length === 0) return null;
    return removedHeading(removed.length, removed.filter((a) => this.openRequests(a.agent_id).length > 0).length);
  }

  toggleRemoved(): void {
    this.removedOpen = !this.removedOpen;
    this.model.changed();
  }

  // The focus an action asked for, once. Focus on an agent waits until the page holds the agent.
  takeFocus(): AgentFocus | null {
    const f = this.focus;
    if (f?.kind === "agent" && !this.model.agents.has(f.id)) return null;
    this.focus = null;
    return f;
  }

  // ---- The text for the program ----

  toggleConfiguration(agentId: string): void {
    const a = this.model.agents.get(agentId);
    if (a === undefined || !hasConfiguration(a)) return;
    const c = this.configs.get(agentId);
    if (c?.open === true) {
      c.open = false;
      this.model.changed();
      return;
    }
    this.openConfiguration(agentId);
  }

  // The view tried to copy the text; `ok` says whether a copy succeeded.
  copied(agentId: string, ok: boolean): void {
    const c = this.configs.get(agentId);
    if (c === undefined || !c.open) return;
    c.copied = ok ? COPIED : NOT_COPIED;
    this.model.announce(c.copied);
    this.model.changed();
  }

  configuration(a: Agent): ConfigurationView | null {
    if (!hasConfiguration(a)) return null;
    const client = clientName(a);
    const c = this.configs.get(a.agent_id);
    const open = c?.open === true;
    const state = open ? c.state : null;
    return {
      open,
      toggle: open ? hideTextLabel(client) : showTextLabel(client),
      state,
      status: state === null || state.kind === "text" ? null
        : state.kind === "reading" ? READING_TEXT
        : state.kind === "none" ? NO_BRIDGE
        : state.text,
      label: textLabel(client),
      paste: pasteLine(client),
      copied: open ? c.copied : null,
    };
  }

  // Shows the text and reads it again: each showing asks the broker.
  private openConfiguration(agentId: string): void {
    const read = ++this.reads;
    const c: Configuration = { open: true, state: { kind: "reading" }, read, copied: null };
    this.configs.set(agentId, c);
    const blocked = this.model.notReadyText;
    if (blocked !== null) {
      c.state = { kind: "refused", text: blocked };
      this.model.changed();
      return;
    }
    this.model.query("get_agent_configuration", { agent_id: agentId }, (result) => {
      if (c.read !== read) return;
      c.state = result.configuration === null ? { kind: "none" } : { kind: "text", text: result.configuration };
    }, (f) => {
      if (c.read !== read) return;
      c.state = {
        kind: "refused",
        text: f.error?.code === "unknown_method" ? UNKNOWN_METHOD
          : f.code === null ? `The text was not read: ${f.text}. Show it again to read it again.`
          : `${TEXT_REFUSED} ${f.text}`,
      };
    });
    this.model.changed();
  }

  // ---- Comparing the code and approving ----

  // Ticks or clears the box for the code shown now.
  tick(agentId: string, on: boolean): void {
    const code = this.model.agents.get(agentId)?.pairing_code ?? null;
    if (on && code !== null) this.ticks.set(agentId, code);
    else this.ticks.delete(agentId);
    this.codeChanged.delete(agentId);
    this.model.changed();
  }

  // Whether the box is ticked for the code shown now.
  ticked(a: Agent): boolean {
    return a.pairing_code !== null && this.ticks.get(a.agent_id) === a.pairing_code;
  }

  approveBlocked(a: Agent): string | null {
    if (this.commands.inFlight(agentKey(a.agent_id))) return SENDING;
    if (this.model.notReadyText !== null) return this.model.notReadyText;
    if (a.pairing_code === null) return NO_CODE_YET;
    if (!this.ticked(a)) return COMPARE_FIRST;
    return null;
  }

  // Sends the agent's revision and the code that was shown when the box was ticked.
  approve(agentId: string): boolean {
    this.follow();
    const m = this.model;
    const a = m.agents.get(agentId);
    const code = this.ticks.get(agentId);
    if (a === undefined || a.enrollment !== "pending" || code === undefined || this.approveBlocked(a) !== null) return false;
    const name = a.registered_name;
    const params = { agent_id: agentId, expected_revision: a.revision, pairing_code: code };
    this.commands.run(agentKey(agentId), (ok, fail) => m.command("approve_agent", params, ok, fail), {
      done: approvedText(name),
      conflict: APPROVE_CONFLICT,
      unanswered: `It is not known whether ${name} was approved. Approving again is safe.`,
      refused: `The broker did not approve ${name}:`,
      held: () => m.agents.get(agentId)?.revision ?? 0,
      invalid: (pointer) => (pointer === "/params/pairing_code" ? CODE_NOT_CURRENT : pointer === "/params" ? NO_ROOM_TO_APPROVE : null),
    }, {
      done: () => {
        this.focus = { kind: "agent", id: agentId };
      },
      failed: (f) => {
        const e = f.error;
        if (e?.code === "conflict" || (e?.code === "invalid_params" && e.detail.pointer === "/params/pairing_code")) this.ticks.delete(agentId);
      },
    });
    return true;
  }

  // A pending agent's code that changed since it was last shown (another key was proved) clears
  // the tick and is said once. An agent that is no longer pending forgets both.
  private follow(): void {
    for (const a of this.model.agents.values()) {
      const id = a.agent_id;
      if (a.enrollment !== "pending") {
        this.seen.delete(id);
        this.ticks.delete(id);
        this.codeChanged.delete(id);
        continue;
      }
      const before = this.seen.get(id);
      this.seen.set(id, a.pairing_code);
      if (before === undefined || before === a.pairing_code) continue;
      this.ticks.delete(id);
      if (before !== null) {
        this.codeChanged.add(id);
        this.model.announce(CODE_CHANGED);
      }
    }
  }

  // ---- Pause ----

  pauseBlocked(a: Agent): string | null {
    if (this.commands.inFlight(agentKey(a.agent_id))) return SENDING;
    return this.model.notReadyText;
  }

  // Pauses or resumes one approved agent, with its revision.
  pause(agentId: string, paused: boolean): boolean {
    const m = this.model;
    const a = m.agents.get(agentId);
    if (a === undefined || a.enrollment !== "approved" || this.pauseBlocked(a) !== null) return false;
    const name = a.registered_name;
    const target = { kind: "agent", agent_id: agentId, expected_revision: a.revision } as const;
    this.commands.run(agentKey(agentId), (ok, fail) => m.command("pause_agent", { target, paused }, ok, fail), {
      done: paused ? `${name} is paused.` : `${name} can work again.`,
      conflict: `This agent's record changed just now, so nothing was ${paused ? "paused" : "resumed"}. Try again.`,
      unanswered: `It is not known whether ${name} was ${paused ? "paused" : "resumed"}. Doing it again is safe.`,
      refused: `The broker did not ${paused ? "pause" : "resume"} ${name}:`,
      held: () => m.agents.get(agentId)?.revision ?? 0,
    });
    return true;
  }

  // The last problem of a command of this agent (approve, pause, remove).
  agentNote(agentId: string): string | null {
    return this.commands.state(agentKey(agentId))?.note ?? null;
  }

  // ---- Removing ----

  // An agent the owner added and did not remove yet; a test build's built-in agent cannot be removed.
  removable(a: Agent): boolean {
    return a.client !== null && a.enrollment !== "removed";
  }

  askRemove(agentId: string): boolean {
    const a = this.model.agents.get(agentId);
    if (a === undefined || !this.removable(a) || this.pauseBlocked(a) !== null) return false;
    this.confirming = agentId;
    this.model.changed();
    return true;
  }

  cancelRemove(): void {
    const id = this.confirming;
    if (id === null) return;
    this.confirming = null;
    this.focus = { kind: "remove", id };
    this.model.changed();
  }

  confirmRemove(): boolean {
    const m = this.model;
    const id = this.confirming;
    const a = id === null ? undefined : m.agents.get(id);
    if (id === null || a === undefined || !this.removable(a) || this.pauseBlocked(a) !== null) return false;
    const name = a.registered_name;
    this.commands.run(agentKey(id), (ok, fail) => m.command("remove_agent", { agent_id: id, expected_revision: a.revision }, ok, fail), {
      done: `${name} was removed.`,
      conflict: REMOVE_CONFLICT,
      unanswered: `It is not known whether ${name} was removed. Removing again is safe.`,
      refused: `The broker did not remove ${name}:`,
      held: () => m.agents.get(id)?.revision ?? 0,
    }, {
      done: () => {
        if (this.confirming === id) this.confirming = null;
        this.focus = { kind: "removed" };
      },
      failed: (f) => {
        // After an answer only a new first step may send again; without one the same remove may.
        if (f.code === null || this.confirming !== id) return;
        this.confirming = null;
        this.focus = { kind: "remove", id };
      },
    });
    return true;
  }

  // ---- Permissions ----

  // An agent's permissions: the one given with the agent first (at its approval, or by the test build
  // for a built-in agent), then the others newest first, then those that ended while this window was
  // open, the latest end first.
  grants(agentId: string): Grant[] {
    const all = [...this.model.grants.values()].filter((g) => g.agent_id === agentId);
    const live = all.filter((g) => g.ended === null).sort((a, b) =>
      Number("enrollment_id" in b.origin) - Number("enrollment_id" in a.origin) || time(b.created_at) - time(a.created_at));
    const ended = all.filter((g) => g.ended !== null).sort((a, b) => time(b.ended?.at) - time(a.ended?.at));
    return [...live, ...ended];
  }

  grantFacts(g: Grant): Fact[] {
    const m = this.model;
    const p = m.profiles?.items.find((x) => x.profile_id === g.policy.profile_id);
    const profile = p === undefined ? `The profile ${g.policy.profile_id}` : `The profile ${p.name}`;
    const o = g.origin;
    let source: GrantSource;
    if ("enrollment_id" in o) {
      // A built-in agent's permission came from the test build; the owner approved nothing.
      source = m.agents.get(g.agent_id)?.client === null ? { kind: "test_build" } : { kind: "approval" };
    } else {
      const e = m.requests.get(o.request_id);
      source = { kind: "request", title: e === undefined ? o.request_id : `${requestTitle(m.names, e.request)} (request ${o.request_id})` };
    }
    return grantFacts(g, m.names, m.recipientSets, profile, source);
  }

  revokeBlocked(grantId: string): string | null {
    return this.commands.inFlight(grantKey(grantId)) ? "Taking it back…" : this.model.notReadyText;
  }

  revokeNote(grantId: string): string | null {
    return this.commands.state(grantKey(grantId))?.note ?? null;
  }

  revoke(grantId: string): boolean {
    const m = this.model;
    const g = m.grants.get(grantId);
    if (g === undefined || g.ended !== null || this.revokeBlocked(grantId) !== null) return false;
    const agent = m.agents.get(g.agent_id)?.registered_name ?? g.agent_id;
    this.commands.run(grantKey(grantId), (ok, fail) => m.command("revoke_grant", { grant_id: grantId, expected_revision: g.revision }, ok, fail), {
      done: `You took back the permission of ${agent}.`,
      conflict: "This permission changed just now, so nothing was taken back. Look at it again, then try again.",
      unanswered: "It is not known whether the permission was taken back. Taking it back again is safe.",
      refused: "The broker did not take the permission back:",
      held: () => m.grants.get(grantId)?.revision ?? 0,
    });
    return true;
  }

  // ---- Inside ----

  private grantItem(g: Grant): GrantItem {
    return {
      id: g.grant_id,
      title: grantTitle(g),
      state: g.ended === null ? "In force." : "Ended while this window was open.",
      facts: this.grantFacts(g),
      sessionNote: g.term.kind === "session" ? SESSION_NOTE : null,
      revoke: { offered: g.ended === null, blocked: this.revokeBlocked(g.grant_id) },
      note: this.revokeNote(g.grant_id),
    };
  }

  // The facts of an approved agent: what it was added as (or, for a built-in one, where its data
  // goes), connected or not, its last call, paused or not, and the times that are known.
  approvedFacts(a: Agent): Fact[] {
    const z = this.model.zone;
    const facts = agentFacts(a, z);
    const first: Fact[] = a.client === null ? facts.slice(0, 1) : [{ term: ADDED_AS, values: [AGENT_CLIENT_TEXT[a.client]] }];
    return [...first, ...facts.slice(1), ...this.times(a, ["Added", "Key proved", "Approved"])];
  }

  private times(a: Agent, terms: readonly ("Added" | "Key proved" | "Approved" | "Removed")[]): Fact[] {
    const at = { Added: a.added_at, "Key proved": a.key_proven_at, Approved: a.approved_at, Removed: a.removed_at } as const;
    return terms.flatMap((term) => {
      const value = at[term];
      return value === null ? [] : [{ term, values: [formatInstant(value, this.model.zone)] }];
    });
  }

  private item(a: Agent): AgentItem {
    const id = a.agent_id;
    const pending = a.enrollment === "pending";
    const client = clientName(a);
    const busy = this.pauseBlocked(a);
    const confirming = this.confirming === id ? removeQuestion(a.registered_name) : null;
    let code: PendingCode | null = null;
    if (pending && a.pairing_code !== null) {
      const at = a.key_proven_at === null ? "" : ` at ${formatInstant(a.key_proven_at, this.model.zone)}`;
      code = {
        connected: `${client} connected and proved a key${at}. Its code:`,
        code: a.pairing_code,
        compare: `Compare this code with the code the agent shows you in ${client}. The agent's words pass through its model; to read the code without the model, run the bridge program in Terminal:`,
        command: bridgeCommand(id),
        path: `The text for ${client} holds the program's full path.`,
        option: `If the text for ${client} has the option --key-dir, add --key-dir and its folder to this command. If it has --socket and no --key-dir, add --socket and its path. The text of an installed Fabric Calendar has neither.`,
        same: SAME_CODES,
      };
    }
    // While the broker of this run says the channel does not listen, no program can connect.
    const closed = currentHealth(this.model)?.agent_channel === "not_listening";
    const lines = pending
      ? (a.pairing_code !== null ? []
        : closed ? [cannotConnectLine(client)]
        : [`Waiting for ${client} to connect.`, `Paste the text for ${client} into it and use Fabric Calendar from there once. A code then appears here.`])
      : [a.client === null ? SEEDED_LINE : destinationNotice(a)];
    return {
      id,
      name: a.registered_name,
      pending,
      state: pending ? NOT_APPROVED : a.paused ? "Paused." : a.session === null ? "Not connected." : "Connected.",
      lines,
      code,
      allows: pending ? approvalAllows(a) : [],
      tick: { shown: code !== null, checked: this.ticked(a) },
      codeChanged: pending && this.codeChanged.has(id) ? CODE_CHANGED : null,
      approve: { offered: pending, blocked: pending ? this.approveBlocked(a) : null },
      facts: pending ? [] : this.approvedFacts(a),
      pause: { offered: !pending, blocked: busy, label: a.paused ? "Resume" : "Pause" },
      remove: { offered: this.removable(a), blocked: busy, confirming, confirmLabel: `Remove ${a.registered_name}` },
      configuration: this.configuration(a),
      grants: pending ? null : this.grants(id).map((g) => this.grantItem(g)),
      note: this.agentNote(id),
    };
  }

  private removedAgents(): Agent[] {
    return [...this.model.agents.values()].filter((a) => a.enrollment === "removed")
      .sort((a, b) => time(b.removed_at) - time(a.removed_at));
  }

  // The agent's requests that are still open and that the broker still lists.
  private openRequests(agentId: string): string[] {
    return [...this.model.requests.values()]
      .filter((e) => e.request.agent_id === agentId && e.available && !TERMINAL[e.request.status.state])
      .map((e) => requestStateLine(e.request));
  }

  private removedItem(a: Agent): RemovedItem {
    const id = a.agent_id;
    const z = this.model.zone;
    const lastCall = agentFacts(a, z).filter((f) => f.term === "Last call");
    const requests = [...this.model.requests.values()]
      .filter((e) => e.request.agent_id === id && TERMINAL[e.request.status.state])
      .map((e) => requestStateLine(e.request));
    const grants = this.grants(id).flatMap((g) => (g.ended === null ? []
      : [`Permission: ${grantTitle(g)}. Ended ${formatInstant(g.ended.at, z)}. ${grantEndText(g)}`]));
    return {
      id,
      name: a.registered_name,
      facts: [
        ...(a.client === null ? [] : [{ term: ADDED_AS, values: [AGENT_CLIENT_TEXT[a.client]] }]),
        ...this.times(a, ["Added", "Key proved", "Approved", "Removed"]),
        ...lastCall,
      ],
      grants: this.grants(id).filter((g) => g.ended === null).map((g) => this.grantItem(g)),
      open: this.openRequests(id),
      ended: [...requests, ...grants],
    };
  }
}
