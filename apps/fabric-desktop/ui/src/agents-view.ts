// The Agents screen (S07) in #agents: adding an agent, each pending and approved agent with its
// permissions, and the removed agents. Every decision and every word is AgentsModel's; this file
// only puts it on the page, updated in place. Text from an agent or the broker goes in as text.
import type { AgentClient } from "../../../../contracts/desktop/v1/typescript/src/contract.ts";
import {
  ADD_BUTTON, ADD_INTRO, ALLOWS_HEADING, AgentsModel, CLIENT_LEGEND, CLIENT_NOTE, COPY_BUTTON, ENDED_HEADING, KEEP_IT, NAME_HINT, NAME_LABEL,
  NO_PERMISSION, OPEN_REQUESTS_HEADING, PARTS, PERMISSIONS_HEADING, REMOVED_NOTE, ROOM_NOTE, SIGN_IN_LINE, TICK_LABEL,
} from "./agents.ts";
import type { AgentItem, ConfigurationView, GrantItem, RemovedItem, UnknownItem } from "./agents.ts";
import { button, byId, keyed, make, renderFacts, setDisabled, setText, show, textLine, uid } from "./dom.ts";
import type { Model } from "./model.ts";
import { AGENT_CLIENT_TEXT, PAUSE_NOTE, REVOKE_NOTE } from "./text.ts";
import type { Fact } from "./text.ts";

function part(parent: HTMLElement, title: string): { readonly part: HTMLDivElement; readonly heading: HTMLHeadingElement } {
  const node = make("div", "part");
  const heading = make("h3", "", title);
  heading.id = uid("part");
  heading.tabIndex = -1;
  node.append(heading);
  parent.append(node);
  return { part: node, heading };
}

// A button whose name is a short visible text plus words that say what it acts on.
function named(visible: string, onPress: () => void, className = ""): { readonly node: HTMLButtonElement; readonly visible: HTMLSpanElement; readonly hidden: HTMLSpanElement } {
  const node = button("", onPress, className);
  const shown = make("span", "", visible);
  const hidden = make("span", "visually-hidden");
  node.append(shown, hidden);
  return { node, visible: shown, hidden };
}

// A list of facts, or of lines, written again only when its content changed.
interface ListDom<T extends HTMLElement> {
  readonly node: T;
  key: string;
}

function setFacts(dom: ListDom<HTMLDListElement>, list: readonly Fact[]): void {
  const key = JSON.stringify(list);
  if (key === dom.key) return;
  dom.key = key;
  renderFacts(dom.node, list);
}

function setLines(dom: ListDom<HTMLElement>, lines: readonly string[], tag: "p" | "li" = "p"): void {
  const key = JSON.stringify(lines);
  if (key === dom.key) return;
  dom.key = key;
  dom.node.replaceChildren(...lines.map((l) => make(tag, "", l)));
}

const list = <T extends HTMLElement>(node: T): ListDom<T> => ({ node, key: "" });

interface ConfigurationDom {
  readonly toggle: HTMLButtonElement;
  readonly region: HTMLDivElement;
  readonly status: HTMLParagraphElement;
  readonly content: HTMLDivElement;
  readonly paste: HTMLParagraphElement;
  readonly label: HTMLLabelElement;
  readonly field: HTMLTextAreaElement;
  readonly copy: HTMLButtonElement;
  readonly copied: HTMLParagraphElement;
}

interface AgentDom {
  readonly heading: HTMLHeadingElement;
  readonly state: HTMLParagraphElement;
  readonly lines: ListDom<HTMLDivElement>;
  readonly configuration: ConfigurationDom;
  readonly code: HTMLDivElement;
  readonly connected: HTMLParagraphElement;
  readonly pairingCode: HTMLParagraphElement;
  readonly compare: HTMLParagraphElement;
  readonly command: HTMLElement;
  readonly path: HTMLParagraphElement;
  readonly option: HTMLParagraphElement;
  readonly same: HTMLParagraphElement;
  readonly codeChanged: HTMLParagraphElement;
  readonly allows: HTMLDivElement;
  readonly allowsList: ListDom<HTMLOListElement>;
  readonly tick: HTMLLabelElement;
  readonly box: HTMLInputElement;
  readonly facts: ListDom<HTMLDListElement>;
  readonly actions: HTMLDivElement;
  readonly approve: HTMLButtonElement;
  readonly approveReason: HTMLParagraphElement;
  readonly pause: ReturnType<typeof named>;
  readonly remove: ReturnType<typeof named>;
  readonly reason: HTMLParagraphElement;
  readonly confirm: HTMLDivElement;
  readonly question: HTMLParagraphElement;
  readonly keep: HTMLButtonElement;
  readonly confirmButton: HTMLButtonElement;
  readonly note: HTMLParagraphElement;
  readonly permissions: HTMLDivElement;
  readonly permissionsEmpty: HTMLParagraphElement;
  readonly grantList: HTMLDivElement;
}

interface GrantDom {
  readonly heading: HTMLHeadingElement;
  readonly state: HTMLParagraphElement;
  readonly facts: ListDom<HTMLDListElement>;
  readonly session: HTMLParagraphElement;
  readonly actions: HTMLDivElement;
  readonly revoke: ReturnType<typeof named>;
  readonly reason: HTMLParagraphElement;
  readonly note: HTMLParagraphElement;
}

interface UnknownDom {
  readonly heading: HTMLHeadingElement;
  readonly line: HTMLParagraphElement;
  readonly grantList: HTMLDivElement;
}

interface RemovedDom {
  readonly heading: HTMLHeadingElement;
  readonly facts: ListDom<HTMLDListElement>;
  readonly permissions: HTMLDivElement;
  readonly grantList: HTMLDivElement;
  readonly open: HTMLDivElement;
  readonly openList: ListDom<HTMLUListElement>;
  readonly ended: HTMLDivElement;
  readonly endedList: ListDom<HTMLUListElement>;
}

export class AgentsView {
  private readonly agents: AgentsModel;
  // Add an agent.
  private readonly radios = new Map<AgentClient, HTMLInputElement>();
  private readonly clientProblem: HTMLParagraphElement;
  private readonly name: HTMLInputElement;
  private readonly nameProblem: HTMLParagraphElement;
  private readonly add: HTMLButtonElement;
  private readonly addReason: HTMLParagraphElement;
  private readonly addNote: HTMLParagraphElement;
  // The agents.
  private readonly listHeading: HTMLHeadingElement;
  private readonly empty: HTMLParagraphElement;
  private readonly list: HTMLDivElement;
  private readonly unknownList: HTMLDivElement;
  private readonly unknownNodes = new WeakMap<HTMLElement, UnknownDom>();
  private readonly agentNodes = new WeakMap<HTMLElement, AgentDom>();
  private readonly grantNodes = new WeakMap<HTMLElement, GrantDom>();
  private readonly headings = new Map<string, HTMLHeadingElement>();
  private readonly removeButtons = new Map<string, HTMLButtonElement>();
  // Removed agents.
  private readonly removedPart: HTMLDivElement;
  private readonly removedToggle: HTMLButtonElement;
  private readonly removedRegion: HTMLDivElement;
  private readonly removedList: HTMLDivElement;
  private readonly removedNodes = new WeakMap<HTMLElement, RemovedDom>();

  constructor(model: Model) {
    this.agents = new AgentsModel(model);
    const section = byId("agents");
    section.append(make("p", "note", SIGN_IN_LINE));

    // ---- Add an agent ----
    const add = part(section, PARTS.add);
    const choice = make("fieldset");
    choice.append(make("legend", "", CLIENT_LEGEND));
    const choices = make("div", "choices");
    const radioName = uid("agent-client");
    for (const client of Object.keys(AGENT_CLIENT_TEXT) as AgentClient[]) {
      const label = make("label", "choice");
      const radio = make("input");
      radio.type = "radio";
      radio.name = radioName;
      radio.value = client;
      radio.addEventListener("change", () => this.agents.chooseClient(client));
      label.append(radio, ` ${AGENT_CLIENT_TEXT[client]}`);
      choices.append(label);
      this.radios.set(client, radio);
    }
    const clientNote = make("p", "note", CLIENT_NOTE);
    clientNote.id = uid("client-note");
    this.clientProblem = make("p", "problem");
    this.clientProblem.id = uid("client-problem");
    this.clientProblem.hidden = true;
    for (const radio of this.radios.values()) radio.setAttribute("aria-describedby", `${clientNote.id} ${this.clientProblem.id}`);
    choice.append(choices, clientNote, this.clientProblem);

    const field = make("div", "field");
    const label = make("label", "", NAME_LABEL);
    this.name = make("input");
    this.name.type = "text";
    this.name.id = uid("agent-name");
    label.htmlFor = this.name.id;
    const hint = make("p", "note", NAME_HINT);
    hint.id = uid("name-hint");
    this.nameProblem = make("p", "problem");
    this.nameProblem.id = uid("name-problem");
    this.nameProblem.hidden = true;
    this.name.setAttribute("aria-describedby", `${hint.id} ${this.nameProblem.id}`);
    this.name.addEventListener("input", () => this.agents.editName(this.name.value));
    field.append(label, hint, this.name, this.nameProblem);

    const room = make("p", "note", ROOM_NOTE);
    room.id = uid("room-note");
    const actions = make("div", "actions");
    this.addReason = make("p", "note");
    this.addReason.id = uid("add-reason");
    this.addNote = make("p", "problem");
    this.addNote.id = uid("add-note");
    this.addNote.hidden = true;
    this.add = button(ADD_BUTTON, () => this.agents.add(), "primary");
    this.add.setAttribute("aria-describedby", `${room.id} ${this.addReason.id} ${this.addNote.id}`);
    actions.append(this.add, this.addReason);
    add.part.append(make("p", "", ADD_INTRO), choice, field, room, actions, this.addNote);

    // ---- The agents ----
    const agents = part(section, PARTS.agents);
    this.listHeading = agents.heading;
    this.empty = make("p");
    this.list = make("div", "list");
    this.unknownList = make("div", "list");
    agents.part.append(make("p", "note", PAUSE_NOTE), make("p", "note", REVOKE_NOTE), this.empty, this.list, this.unknownList);

    // ---- Removed agents: closed at first; the heading's button opens it ----
    this.removedPart = make("div", "part");
    this.removedPart.hidden = true;
    const heading = make("h3");
    this.removedRegion = make("div");
    this.removedRegion.id = uid("removed");
    this.removedRegion.hidden = true;
    this.removedToggle = button("", () => this.agents.toggleRemoved());
    this.removedToggle.setAttribute("aria-expanded", "false");
    this.removedToggle.setAttribute("aria-controls", this.removedRegion.id);
    heading.append(this.removedToggle);
    this.removedList = make("div", "list");
    this.removedRegion.append(make("p", "note", REMOVED_NOTE), this.removedList);
    this.removedPart.append(heading, this.removedRegion);
    section.append(this.removedPart);
  }

  render(): void {
    const a = this.agents;
    this.renderForm();

    const items = a.agents;
    keyed(this.list, items, (i) => i.id, () => this.createAgent(), (node, i) => this.updateAgent(node, i), this.listHeading);
    for (const id of [...this.headings.keys()]) {
      if (items.some((i) => i.id === id)) continue;
      this.headings.delete(id);
      this.removeButtons.delete(id);
    }
    textLine(this.empty, a.noAgent, this.listHeading);
    keyed(this.unknownList, a.unknown, (u) => u.id, () => this.createUnknown(), (node, u) => this.updateUnknown(node, u), this.listHeading);

    const title = a.removedTitle;
    show(this.removedPart, title !== null, this.listHeading);
    setText(this.removedToggle, title ?? "");
    const open = a.removedOpen;
    if (this.removedToggle.getAttribute("aria-expanded") !== String(open)) this.removedToggle.setAttribute("aria-expanded", String(open));
    show(this.removedRegion, open, this.removedToggle);
    keyed(this.removedList, open ? a.removed : [], (i) => i.id, () => this.createRemoved(), (node, i) => this.updateRemoved(node, i),
      this.removedToggle);

    const focus = a.takeFocus();
    if (focus?.kind === "agent") this.headings.get(focus.id)?.focus();
    else if (focus?.kind === "remove") (this.removeButtons.get(focus.id) ?? this.listHeading).focus();
    else if (focus?.kind === "removed") (this.removedPart.hidden ? this.listHeading : this.removedToggle).focus();
    else if (focus?.kind === "field") (focus.field === "name" ? this.name : [...this.radios.values()][0])?.focus();
  }

  // Moves focus to the heading of the first pending agent whose code waits to be compared.
  focusFirstCode(): boolean {
    const first = this.agents.agents.find((i) => i.code !== null);
    const heading = first === undefined ? undefined : this.headings.get(first.id);
    if (heading === undefined) return false;
    heading.focus();
    return true;
  }

  // ---- Add an agent ----

  private renderForm(): void {
    const f = this.agents.form;
    for (const [client, radio] of this.radios) if (radio.checked !== (client === f.client)) radio.checked = client === f.client;
    if (this.name.value !== f.name) this.name.value = f.name;
    textLine(this.clientProblem, f.problems.client, this.add);
    textLine(this.nameProblem, f.problems.name, this.add);
    for (const radio of this.radios.values()) {
      if (radio.getAttribute("aria-invalid") !== String(f.problems.client !== null)) radio.setAttribute("aria-invalid", String(f.problems.client !== null));
    }
    if (this.name.getAttribute("aria-invalid") !== String(f.problems.name !== null)) this.name.setAttribute("aria-invalid", String(f.problems.name !== null));
    setDisabled(this.add, f.blocked !== null);
    setText(this.addReason, f.blocked ?? "");
    textLine(this.addNote, f.note, this.add);
  }

  // ---- One pending or approved agent ----

  private createAgent(): HTMLElement {
    const node = make("article", "item");
    const heading = make("h4");
    heading.id = uid("agent");
    heading.tabIndex = -1;
    node.setAttribute("aria-labelledby", heading.id);
    const state = make("p", "state");
    const lines = list(make("div"));
    const configuration = this.createConfiguration(node);
    const configActions = make("div", "actions");
    configActions.append(configuration.toggle);

    const code = make("div", "notice");
    const connected = make("p");
    const pairingCode = make("p", "pairing-code");
    const compare = make("p");
    const commandLine = make("p");
    const command = make("code");
    commandLine.append(command);
    const path = make("p");
    const option = make("p");
    const same = make("p", "title");
    code.append(connected, pairingCode, compare, commandLine, path, option, same);
    const codeChanged = make("p", "changed");
    const allows = make("div");
    const allowsList = list(make("ol"));
    allows.append(make("h5", "", ALLOWS_HEADING), allowsList.node);
    const tick = make("label", "choice");
    const box = make("input");
    box.type = "checkbox";
    box.addEventListener("change", () => {
      const id = node.dataset["agent"];
      if (id !== undefined) this.agents.tick(id, box.checked);
    });
    tick.append(box, ` ${TICK_LABEL}`);
    const facts = list(make("dl", "facts"));

    const actions = make("div", "actions");
    const approveReason = make("p", "note");
    approveReason.id = uid("approve-reason");
    const approve = button("Approve", () => {
      const id = node.dataset["agent"];
      if (id !== undefined) this.agents.approve(id);
    }, "primary");
    approve.setAttribute("aria-describedby", approveReason.id);
    const reason = make("p", "note");
    reason.id = uid("agent-reason");
    const pause = named("Pause", () => {
      const id = node.dataset["agent"];
      if (id !== undefined) this.agents.pause(id, node.dataset["paused"] !== "true");
    });
    const remove = named("Remove", () => {
      const id = node.dataset["agent"];
      if (id !== undefined && this.agents.askRemove(id)) dom.keep.focus();
    });
    for (const b of [pause.node, remove.node]) b.setAttribute("aria-describedby", reason.id);
    actions.append(approve, pause.node, remove.node, approveReason, reason);
    // The second step: the question, then "Keep it" (it takes focus), then the confirming button.
    const confirm = make("div", "panel");
    confirm.hidden = true;
    const question = make("p", "title");
    const keep = button(KEEP_IT, () => this.agents.cancelRemove());
    const confirmButton = button("", () => this.agents.confirmRemove(), "primary");
    confirmButton.setAttribute("aria-describedby", reason.id);
    const confirmActions = make("div", "actions");
    confirmActions.append(keep, confirmButton);
    confirm.append(question, confirmActions);
    const note = make("p", "problem");
    note.hidden = true;

    const permissions = make("div");
    const permissionsEmpty = make("p", "", NO_PERMISSION);
    const grantList = make("div", "list");
    permissions.append(make("h5", "", PERMISSIONS_HEADING), permissionsEmpty, grantList);

    node.append(heading, state, lines.node, configActions, configuration.region, code, codeChanged, allows, tick, facts.node, actions, confirm, note,
      permissions);
    const dom: AgentDom = {
      heading, state, lines, configuration, code, connected, pairingCode, compare, command, path, option, same, codeChanged, allows, allowsList, tick, box,
      facts, actions, approve, approveReason, pause, remove, reason, confirm, question, keep, confirmButton, note, permissions, permissionsEmpty,
      grantList,
    };
    this.agentNodes.set(node, dom);
    return node;
  }

  private updateAgent(node: HTMLElement, a: AgentItem): void {
    const dom = this.agentNodes.get(node);
    if (dom === undefined) return;
    node.dataset["agent"] = a.id;
    node.dataset["paused"] = String(a.pause.label === "Resume");
    this.headings.set(a.id, dom.heading);
    this.removeButtons.set(a.id, dom.remove.node);
    node.classList.toggle("item-waiting", a.code !== null);
    setText(dom.heading, a.name);
    setText(dom.state, a.state);
    setLines(dom.lines, a.lines);
    this.updateConfiguration(dom, a.configuration);

    show(dom.code, a.code !== null, dom.heading);
    if (a.code !== null) {
      setText(dom.connected, a.code.connected);
      setText(dom.pairingCode, a.code.code);
      setText(dom.compare, a.code.compare);
      setText(dom.command, a.code.command);
      setText(dom.path, a.code.path);
      setText(dom.option, a.code.option);
      setText(dom.same, a.code.same);
    }
    textLine(dom.codeChanged, a.codeChanged, dom.heading);
    show(dom.allows, a.allows.length > 0, dom.heading);
    setLines(dom.allowsList, a.allows, "li");
    show(dom.tick, a.tick.shown, dom.heading);
    if (dom.box.checked !== a.tick.checked) dom.box.checked = a.tick.checked;
    show(dom.facts.node, a.facts.length > 0, dom.heading);
    setFacts(dom.facts, a.facts);

    // While the second step is open, the first step's buttons are hidden: no two buttons share a name.
    const confirming = a.remove.confirming !== null;
    show(dom.approve, a.approve.offered && !confirming, dom.heading);
    setDisabled(dom.approve, a.approve.blocked !== null);
    textLine(dom.approveReason, a.approve.offered ? a.approve.blocked : null, dom.heading);
    show(dom.pause.node, a.pause.offered && !confirming, dom.heading);
    setText(dom.pause.visible, a.pause.label);
    setText(dom.pause.hidden, ` ${a.name}`);
    setDisabled(dom.pause.node, a.pause.blocked !== null);
    show(dom.remove.node, a.remove.offered && !confirming, dom.keep);
    setText(dom.remove.hidden, ` ${a.name}`);
    setDisabled(dom.remove.node, a.remove.blocked !== null);
    // Why Pause and Remove do nothing now, unless the line beside Approve says it already.
    const busy = a.pause.offered || a.remove.offered ? a.pause.blocked : null;
    textLine(dom.reason, a.approve.offered && busy === a.approve.blocked ? null : busy, dom.heading);
    show(dom.actions, a.approve.offered || a.pause.offered || a.remove.offered, dom.heading);
    setText(dom.question, a.remove.confirming ?? "");
    setText(dom.confirmButton, a.remove.confirmLabel);
    setDisabled(dom.confirmButton, a.remove.blocked !== null);
    show(dom.confirm, confirming, dom.heading);
    textLine(dom.note, a.note, dom.heading);

    show(dom.permissions, a.grants !== null, dom.heading);
    const grants = a.grants ?? [];
    show(dom.permissionsEmpty, grants.length === 0, dom.heading);
    this.renderGrants(dom.grantList, grants, dom.heading);
  }

  // Permissions in `container`. One that ended moves below the live ones; focus stays in it or goes
  // to its heading. One that leaves the list hands focus to `fallback`.
  private renderGrants(container: HTMLElement, grants: readonly GrantItem[], fallback: HTMLElement): void {
    const focused = [...container.children].find((c) => c.contains(document.activeElement)) as HTMLElement | undefined;
    keyed(container, grants, (g) => g.id, () => this.createGrant(), (n, g) => this.updateGrant(n, g), fallback);
    if (focused !== undefined && focused.isConnected && !focused.contains(document.activeElement)) this.grantNodes.get(focused)?.heading.focus();
  }

  // ---- Agents the page has no record of, holding a permission ----

  private createUnknown(): HTMLElement {
    const node = make("article", "item");
    const heading = make("h4");
    heading.id = uid("unknown-agent");
    heading.tabIndex = -1;
    node.setAttribute("aria-labelledby", heading.id);
    const line = make("p", "state");
    const grantList = make("div", "list");
    node.append(heading, line, make("h5", "", PERMISSIONS_HEADING), grantList);
    this.unknownNodes.set(node, { heading, line, grantList });
    return node;
  }

  private updateUnknown(node: HTMLElement, u: UnknownItem): void {
    const dom = this.unknownNodes.get(node);
    if (dom === undefined) return;
    setText(dom.heading, u.name);
    setText(dom.line, u.line);
    this.renderGrants(dom.grantList, u.grants, dom.heading);
  }

  // ---- The text for the program ----

  private createConfiguration(node: HTMLElement): ConfigurationDom {
    const region = make("div");
    region.id = uid("configuration");
    region.hidden = true;
    const toggle = button("", () => {
      const id = node.dataset["agent"];
      if (id !== undefined) this.agents.toggleConfiguration(id);
    });
    toggle.setAttribute("aria-expanded", "false");
    toggle.setAttribute("aria-controls", region.id);
    const status = make("p", "note");
    const content = make("div", "field");
    const paste = make("p");
    paste.id = uid("paste");
    const label = make("label");
    const field = make("textarea");
    field.readOnly = true;
    field.spellcheck = false;
    field.id = uid("configuration-text");
    field.setAttribute("aria-describedby", paste.id);
    label.htmlFor = field.id;
    const copied = make("p", "note");
    copied.id = uid("copied");
    const copy = button(COPY_BUTTON, () => {
      const id = node.dataset["agent"];
      if (id !== undefined) void this.copy(id, field, copy);
    });
    copy.setAttribute("aria-describedby", copied.id);
    const actions = make("div", "actions");
    actions.append(copy, copied);
    content.append(paste, label, field, actions);
    region.append(status, content);
    return { toggle, region, status, content, paste, label, field, copy, copied };
  }

  private updateConfiguration(dom: AgentDom, c: ConfigurationView | null): void {
    const d = dom.configuration;
    show(d.toggle.parentElement as HTMLElement, c !== null, dom.heading);
    show(d.region, c !== null && c.open, d.toggle);
    if (c === null) return;
    setText(d.toggle, c.toggle);
    if (d.toggle.getAttribute("aria-expanded") !== String(c.open)) d.toggle.setAttribute("aria-expanded", String(c.open));
    if (!c.open) return;
    textLine(d.status, c.status, d.toggle);
    const text = c.state?.kind === "text" ? c.state.text : null;
    show(d.content, text !== null, d.toggle);
    if (text === null) return;
    setText(d.paste, c.paste);
    setText(d.label, c.label);
    if (d.field.value !== text) d.field.value = text;
    d.field.rows = Math.min(20, text.split("\n").length + 1);
    textLine(d.copied, c.copied, d.copy);
  }

  // The web clipboard first; when it is missing or refuses, the field's text is selected and the
  // older copy command is tried. The selection stays, so the owner can copy it by hand.
  private async copy(agentId: string, field: HTMLTextAreaElement, copy: HTMLButtonElement): Promise<void> {
    let ok = false;
    try {
      if (typeof navigator.clipboard?.writeText === "function") {
        await navigator.clipboard.writeText(field.value);
        ok = true;
      }
    } catch {
      ok = false;
    }
    if (!ok) {
      field.focus();
      field.select();
      try {
        ok = document.execCommand("copy");
      } catch {
        ok = false;
      }
      if (ok) copy.focus();
    }
    this.agents.copied(agentId, ok);
  }

  // ---- Permissions ----

  private createGrant(): HTMLElement {
    const node = make("article", "item");
    const heading = make("h6");
    heading.id = uid("grant");
    heading.tabIndex = -1;
    node.setAttribute("aria-labelledby", heading.id);
    const state = make("p", "state");
    const facts = list(make("dl", "facts"));
    const session = make("p", "note");
    const reason = make("p", "note");
    reason.id = uid("grant-reason");
    const revoke = named("Take back the permission", () => {
      const id = node.dataset["grant"];
      if (id !== undefined) this.agents.revoke(id);
    });
    revoke.node.setAttribute("aria-describedby", reason.id);
    const actions = make("div", "actions");
    actions.append(revoke.node, reason);
    const note = make("p", "problem");
    note.hidden = true;
    node.append(heading, state, facts.node, session, actions, note);
    this.grantNodes.set(node, { heading, state, facts, session, actions, revoke, reason, note });
    return node;
  }

  private updateGrant(node: HTMLElement, g: GrantItem): void {
    const dom = this.grantNodes.get(node);
    if (dom === undefined) return;
    node.dataset["grant"] = g.id;
    setText(dom.heading, g.title);
    setText(dom.state, g.state);
    setFacts(dom.facts, g.facts);
    textLine(dom.session, g.sessionNote, dom.heading);
    show(dom.actions, g.revoke.offered, dom.heading);
    setText(dom.revoke.hidden, ` of ${g.title}`);
    setDisabled(dom.revoke.node, g.revoke.blocked !== null);
    setText(dom.reason, g.revoke.blocked ?? "");
    textLine(dom.note, g.note, dom.heading);
  }

  // ---- Removed agents ----

  private createRemoved(): HTMLElement {
    const node = make("article", "item");
    const heading = make("h4");
    heading.id = uid("removed-agent");
    heading.tabIndex = -1;
    node.setAttribute("aria-labelledby", heading.id);
    const facts = list(make("dl", "facts"));
    const open = make("div");
    const openList = list(make("ul"));
    open.append(make("h5", "", OPEN_REQUESTS_HEADING), openList.node);
    const ended = make("div");
    const endedList = list(make("ul"));
    ended.append(make("h5", "", ENDED_HEADING), endedList.node);
    // Permissions that should have ended at the removal: shown in full, so that they can be taken back.
    const permissions = make("div");
    const grantList = make("div", "list");
    permissions.append(make("h5", "", PERMISSIONS_HEADING), grantList);
    node.append(heading, facts.node, permissions, open, ended);
    this.removedNodes.set(node, { heading, facts, permissions, grantList, open, openList, ended, endedList });
    return node;
  }

  private updateRemoved(node: HTMLElement, r: RemovedItem): void {
    const dom = this.removedNodes.get(node);
    if (dom === undefined) return;
    setText(dom.heading, r.name);
    setFacts(dom.facts, r.facts);
    show(dom.permissions, r.grants.length > 0, dom.heading);
    this.renderGrants(dom.grantList, r.grants, dom.heading);
    show(dom.open, r.open.length > 0, dom.heading);
    setLines(dom.openList, r.open, "li");
    show(dom.ended, r.ended.length > 0, dom.heading);
    setLines(dom.endedList, r.ended, "li");
  }
}
