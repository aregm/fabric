// The Review screen (plan S03, S05): requests, and pausing or resuming all agents. Each agent and the
// permissions given to it are on the Agents screen (agents-view.ts). Every
// node is made once and updated in place, so focus and a screen reader's place survive updates; a
// request's article never moves. Broker and agent text goes in with textContent only. What is
// disabled and which words are shown is decided in review.ts and model.ts; this file only shows it.
import type { DurationKind, Resolution } from "../../../../contracts/desktop/v1/typescript/src/contract.ts";
import { button, byId, keyed, make, renderFacts, setDisabled, setText, show, textLine, uid } from "./dom.ts";
import type { Entry, Model } from "./model.ts";
import { ReviewModel, requestTitle } from "./review.ts";
import type { DetailsParts } from "./review.ts";
import {
  AGENTS_LINK_LINE, ALLOWED_HEADING, DURATION_ONLY, DURATION_TEXT, ENDED_REQUESTS_NOTE, PAUSE_NOTE, RELEASES_HEADING, RESOLVE_BACK, RESOLVE_CONFIRM,
  RETURNED_HEADING, SESSION_NOTE, SESSION_UNAVAILABLE, SYSTEM_PROOFS_HEADING, cardFacts, durationNote, stateText,
} from "./text.ts";
import type { Fact } from "./text.ts";

const CHECKING_TARGET_MS = 500;

function part(section: HTMLElement, title: string): { readonly part: HTMLDivElement; readonly heading: HTMLHeadingElement } {
  const node = make("div", "part");
  const heading = make("h3", "", title);
  heading.id = uid("part");
  heading.tabIndex = -1;
  node.append(heading);
  section.append(node);
  return { part: node, heading };
}

// A button whose name is a short visible text plus words that say what it acts on.
function namedButton(text: string, onPress: () => void, className = ""): { readonly node: HTMLButtonElement; readonly visible: HTMLSpanElement; readonly hidden: HTMLSpanElement } {
  const node = button("", onPress, className);
  const visible = make("span", "", text);
  const hidden = make("span", "visually-hidden");
  node.append(visible, hidden);
  return { node, visible, hidden };
}

// A list of facts that is written again only when its content changed.
interface FactsDom {
  readonly list: HTMLDListElement;
  key: string;
}

function facts(): FactsDom {
  return { list: make("dl", "facts"), key: "" };
}

function setFacts(dom: FactsDom, list: readonly Fact[]): void {
  const key = JSON.stringify(list);
  if (key === dom.key) return;
  dom.key = key;
  renderFacts(dom.list, list);
}

// A titled block of facts in the details, hidden while it has none.
interface BlockDom {
  readonly node: HTMLDivElement;
  readonly facts: FactsDom;
}

function block(title: string): BlockDom {
  const node = make("div");
  const f = facts();
  node.append(make("h5", "", title), f.list);
  return { node, facts: f };
}

// Lines of text in a container, written again only when they changed.
interface LinesDom {
  readonly node: HTMLElement;
  key: string;
}

function setLines(dom: LinesDom, lines: readonly string[], tag: "p" | "li" = "p"): void {
  const key = JSON.stringify(lines);
  if (key === dom.key) return;
  dom.key = key;
  dom.node.replaceChildren(...lines.map((l) => make(tag, "", l)));
}

// The owner's answer about an outcome: the note, a button per answer, and the second step.
interface ResolveDom {
  readonly node: HTMLDivElement;
  readonly note: HTMLParagraphElement;
  readonly choices: Map<Resolution, HTMLButtonElement>;
  readonly choiceActions: HTMLDivElement;
  readonly only: HTMLParagraphElement;
  readonly reason: HTMLParagraphElement;
  readonly confirm: HTMLDivElement;
  readonly answer: HTMLParagraphElement;
  readonly question: HTMLParagraphElement;
  readonly back: HTMLButtonElement;
  readonly record: HTMLButtonElement;
  pressed: Resolution | null; // the answer whose button took the first step
}

// "Proof <id>" with "Show the proof", and the proof shown in place under it.
interface ProofDom {
  readonly node: HTMLDivElement;
  readonly line: HTMLParagraphElement;
  readonly button: HTMLButtonElement;
  readonly hidden: HTMLSpanElement;
  readonly region: HTMLDivElement;
  readonly status: HTMLParagraphElement;
  readonly facts: FactsDom;
  proofId: string;
}

interface DetailsDom {
  readonly button: HTMLButtonElement;
  readonly hidden: HTMLSpanElement;
  readonly region: HTMLDivElement;
  readonly status: HTMLParagraphElement;
  readonly content: HTMLDivElement;
  readonly general: FactsDom;
  readonly asked: BlockDom;
  readonly decision: BlockDom;
  readonly proofs: HTMLDivElement;
  readonly proofsEmpty: HTMLParagraphElement;
  readonly proofList: HTMLDivElement;
  readonly authorization: BlockDom;
  readonly attempts: HTMLDivElement;
  readonly attemptList: HTMLDivElement;
  readonly event: BlockDom;
  readonly comparison: HTMLDivElement;
  readonly allowed: FactsDom;
  readonly returned: FactsDom;
  readonly returnedMissing: HTMLParagraphElement;
  readonly systemProofs: HTMLDivElement;
  readonly systemProofList: LinesDom;
  readonly systemProofsMore: HTMLParagraphElement;
  readonly releases: HTMLDivElement;
  readonly releaseList: LinesDom;
  readonly releasesEmpty: HTMLParagraphElement;
  readonly releasesMore: HTMLParagraphElement;
  readonly resolve: ResolveDom;
  readonly resolveNote: HTMLParagraphElement;
}

interface RequestDom {
  readonly article: HTMLElement;
  readonly heading: HTMLHeadingElement;
  readonly state: HTMLParagraphElement;
  readonly ruling: HTMLParagraphElement;
  readonly rulingProof: ProofDom;
  readonly reason: HTMLParagraphElement;
  readonly help: HTMLParagraphElement;
  readonly delay: HTMLParagraphElement;
  readonly note: HTMLParagraphElement;
  readonly card: HTMLDivElement;
  readonly facts: FactsDom;
  readonly fieldset: HTMLFieldSetElement;
  readonly durations: HTMLDivElement; // a label per offered duration, stacked
  readonly radios: Map<DurationKind, HTMLInputElement>; // the radios made so far, in the page or not
  readonly radioName: string;
  readonly only: HTMLParagraphElement; // the single line of a card that offers one duration
  readonly sessionReason: HTMLParagraphElement;
  readonly sessionNote: HTMLParagraphElement;
  readonly covers: LinesDom; // what a lasting choice covers, or a calendar list's lines
  readonly durationNote: HTMLParagraphElement;
  readonly why: FactsDom;
  readonly whyProof: ProofDom;
  readonly changed: HTMLDivElement;
  readonly changedText: HTMLParagraphElement;
  readonly controls: HTMLDivElement;
  readonly deny: HTMLButtonElement;
  readonly allow: HTMLButtonElement;
  readonly status: HTMLParagraphElement;
  readonly outcome: HTMLParagraphElement;
  readonly details: DetailsDom;
}

export class ReviewView {
  private readonly cards = new Map<string, RequestDom>();
  private readonly proofNodes = new WeakMap<HTMLElement, ProofDom>();
  private readonly attemptNodes = new WeakMap<HTMLElement, { readonly facts: FactsDom; readonly title: HTMLHeadingElement; readonly proof: ProofDom }>();
  private count = 0;
  private readonly model: Model;
  private readonly review: ReviewModel;
  private readonly heading: HTMLHeadingElement;
  private readonly counts: HTMLParagraphElement;
  private readonly empty: HTMLParagraphElement;
  private readonly list: HTMLDivElement;
  private readonly agentsHeading: HTMLHeadingElement;
  private readonly pauseAll: HTMLButtonElement;
  private readonly resumeAll: HTMLButtonElement;
  private readonly allReason: HTMLParagraphElement;
  private readonly allNote: HTMLParagraphElement;

  constructor(model: Model) {
    this.model = model;
    this.review = new ReviewModel(model);
    const section = byId("review");

    const requests = part(section, "Requests");
    this.heading = requests.heading;
    this.counts = make("p");
    this.empty = make("p", "", "No agent has asked for anything yet.");
    this.list = make("div", "list");
    requests.part.append(this.counts, make("p", "note", ENDED_REQUESTS_NOTE), this.empty, this.list);

    const agents = part(section, "Agents");
    this.agentsHeading = agents.heading;
    this.allReason = make("p", "note");
    this.allReason.id = uid("all-agents-reason");
    this.allNote = make("p", "problem");
    this.pauseAll = button("Pause all agents", () => this.review.pauseAll(true));
    this.resumeAll = button("Resume all agents", () => this.review.pauseAll(false));
    const all = make("div", "actions");
    for (const b of [this.pauseAll, this.resumeAll]) b.setAttribute("aria-describedby", this.allReason.id);
    all.append(this.pauseAll, this.resumeAll, this.allReason);
    const [before, linkText, after] = AGENTS_LINK_LINE;
    const link = make("a", "", linkText);
    link.href = "#agents";
    const line = make("p", "", before);
    line.append(link, after);
    agents.part.append(line, make("p", "note", PAUSE_NOTE), all, this.allNote);
  }

  render(): void {
    for (const e of this.model.requests.values()) this.renderRequest(e);
    // A request the model no longer keeps leaves the page.
    for (const [id, dom] of this.cards) {
      if (this.model.requests.has(id)) continue;
      if (dom.article.contains(document.activeElement)) this.heading.focus();
      dom.article.remove();
      this.cards.delete(id);
    }
    setText(this.counts, this.review.countsText());
    show(this.empty, this.model.requests.size === 0, this.heading);
    this.renderAllAgents();
  }

  // Moves focus to the heading of the first request in this state (waiting for a decision, or for
  // the owner to check the calendar).
  focusFirst(state: "pending_approval" | "needs_owner_resolution"): boolean {
    for (const e of this.model.requests.values()) {
      if (!e.available || e.request.status.state !== state) continue;
      const dom = this.cards.get(e.request.request_id);
      if (dom === undefined) continue;
      dom.heading.focus();
      return true;
    }
    return false;
  }

  // ---- Proofs ----

  private createProof(place: string): ProofDom {
    const node = make("div");
    const line = make("p");
    const region = make("div");
    region.id = uid("proof");
    region.hidden = true;
    const b = namedButton("Show the proof", () => this.review.toggleProof(place, dom.proofId));
    const dom: ProofDom = { node, line, button: b.node, hidden: b.hidden, region, status: make("p", "note"), facts: facts(), proofId: "" };
    dom.button.setAttribute("aria-expanded", "false");
    dom.button.setAttribute("aria-controls", region.id);
    const actions = make("div", "actions");
    actions.append(dom.button);
    region.append(dom.status, dom.facts.list);
    node.append(line, actions, region);
    this.proofNodes.set(node, dom);
    return dom;
  }

  private updateProof(dom: ProofDom, place: string, proofId: string | null, fallback: HTMLElement): void {
    show(dom.node, proofId !== null, fallback);
    if (proofId === null) return;
    dom.proofId = proofId;
    setText(dom.line, `Proof ${proofId}`);
    setText(dom.hidden, ` ${proofId}`);
    const shown = this.review.proofShown(place, proofId);
    if (dom.button.getAttribute("aria-expanded") !== String(shown)) dom.button.setAttribute("aria-expanded", String(shown));
    show(dom.region, shown, dom.button);
    if (!shown) return;
    textLine(dom.status, this.review.proofStatus(proofId), dom.button);
    setFacts(dom.facts, this.review.proofFacts(proofId));
  }

  // ---- Requests ----

  private renderRequest(e: Entry): void {
    const m = this.model;
    const id = e.request.request_id;
    const dom = this.cards.get(id) ?? this.createRequest(id);
    const r = e.request;
    const title = requestTitle(m, e);
    setText(dom.heading, title);
    dom.article.classList.toggle("item-waiting", e.available && r.status.state === "pending_approval");
    setText(dom.state, e.available ? `State: ${stateText(r.status.state, r.tool)}.` : "Not available: the broker no longer lists this request.");
    const lines = this.review.lines(e);
    textLine(dom.ruling, lines.ruling, dom.heading);
    this.updateProof(dom.rulingProof, `${id}:ruling`, lines.proofId, dom.heading);
    textLine(dom.reason, lines.reason, dom.heading);
    textLine(dom.help, lines.help, dom.heading);
    textLine(dom.delay, e.checkingDelayMs === null ? null
      : `“Received, checking” was on this page ${e.checkingDelayMs} ms after the broker received the request `
        + `(target: at most ${CHECKING_TARGET_MS} ms${e.checkingDelayMs > CHECKING_TARGET_MS ? "; this was slower" : ""}).`, dom.heading);
    textLine(dom.note, e.note, dom.heading);
    this.renderCard(e, dom);
    this.renderDetails(e, dom, title);
  }

  private renderCard(e: Entry, dom: RequestDom): void {
    const m = this.model;
    const status = m.cardStatus(e);
    show(dom.card, status.kind !== "none", dom.heading);
    if (status.kind === "none" || e.details === null || e.details.card === null) return;
    const card = e.details.card;
    setFacts(dom.facts, cardFacts(e.details, m.names));
    setFacts(dom.why, this.review.whyFacts(e));
    this.updateProof(dom.whyProof, `${e.request.request_id}:why`, card.insufficiency.proof_id, dom.heading);
    const open = status.kind !== "closed";
    show(dom.fieldset, open, dom.heading);
    // Only the offered durations are radios. A card that offers one says so in a line and offers no choice.
    const offered = m.offeredDurations(e);
    const single = offered.length === 1;
    keyed(dom.durations, single ? [] : offered, (kind) => kind, (kind) => this.durationChoice(e.request.request_id, dom, kind),
      () => undefined, dom.heading);
    textLine(dom.only, single ? DURATION_ONLY : null, dom.heading);
    const chosen = m.duration(e);
    for (const [kind, radio] of dom.radios) if (radio.checked !== (kind === chosen)) radio.checked = kind === chosen;
    // The session radio cannot be chosen while the agent has no live session. `disabled` is set only
    // while it does not hold focus; while it does, the model ignores the choice and the render puts
    // the selection back.
    const session = dom.radios.get("session");
    const sessionOk = m.sessionAvailable(e);
    if (session !== undefined) {
      const disabled = !sessionOk && document.activeElement !== session;
      if (session.disabled !== disabled) session.disabled = disabled;
    }
    textLine(dom.sessionReason, offered.includes("session") && !sessionOk ? SESSION_UNAVAILABLE : null, dom.heading);
    show(dom.sessionNote, offered.includes("session") && !single, dom.heading);
    const covers = open ? m.coverLines(e) : [];
    show(dom.covers.node, covers.length > 0, dom.heading);
    setLines(dom.covers, covers);
    textLine(dom.durationNote, durationNote(e.request.tool), dom.heading);
    show(dom.changed, status.kind === "changed", dom.heading);
    if (status.kind === "changed") setText(dom.changedText, status.text);
    show(dom.controls, open, dom.heading);
    setDisabled(dom.deny, status.kind !== "ready");
    setDisabled(dom.allow, status.kind !== "ready");
    textLine(dom.status, status.kind === "waiting" ? status.text : status.kind === "changed" ? "Decide after you have read the new version." : null, dom.heading);
    textLine(dom.outcome, status.kind === "closed" ? status.text : null, dom.heading);
  }

  private renderDetails(e: Entry, dom: RequestDom, title: string): void {
    const d = dom.details;
    const heading = dom.heading;
    const id = e.request.request_id;
    setText(d.hidden, ` of ${title}`);
    if (d.button.getAttribute("aria-expanded") !== String(e.detailsOpen)) d.button.setAttribute("aria-expanded", String(e.detailsOpen));
    show(d.region, e.detailsOpen, d.button);
    if (!e.detailsOpen) return;
    textLine(d.status, this.review.detailsStatus(e), d.button);
    const parts: DetailsParts | null = this.review.details(e);
    show(d.content, parts !== null, d.button);
    if (parts === null) return;
    setFacts(d.general, parts.general);
    const blockOf = (b: BlockDom, list: readonly Fact[]): void => {
      show(b.node, list.length > 0, d.button);
      setFacts(b.facts, list);
    };
    blockOf(d.asked, parts.asked);
    blockOf(d.decision, parts.decision);
    show(d.proofsEmpty, parts.proofIds.length === 0, d.button);
    const place = `${id}:proofs`;
    keyed(d.proofList, parts.proofIds, (p) => p, () => this.createProof(place).node, (node, p) => {
      const proof = this.proofNodes.get(node);
      if (proof !== undefined) this.updateProof(proof, place, p, d.button);
    }, d.button);
    blockOf(d.authorization, parts.authorization);
    show(d.attempts, parts.attempts.length > 0, d.button);
    keyed(d.attemptList, parts.attempts, (a) => String(a.number), (a) => this.createAttempt(`${id}:attempt:${a.number}`), (node, a) => {
      const attempt = this.attemptNodes.get(node);
      if (attempt === undefined) return;
      setText(attempt.title, `Attempt ${a.number}`);
      setFacts(attempt.facts, a.facts);
      this.updateProof(attempt.proof, `${id}:attempt:${a.number}`, a.proofId, d.button);
    }, d.button);
    blockOf(d.event, parts.event);

    const c = parts.comparison;
    show(d.comparison, c !== null, d.button);
    if (c !== null) {
      setFacts(d.allowed, c.allowed);
      show(d.returned.list, c.returned !== null, d.button);
      setFacts(d.returned, c.returned ?? []);
      textLine(d.returnedMissing, c.missing, d.button);
    }
    const sp = parts.systemProofs;
    show(d.systemProofs, sp !== null, d.button);
    if (sp !== null) {
      show(d.systemProofList.node, sp.lines.length > 0, d.button);
      setLines(d.systemProofList, sp.lines, "li");
      textLine(d.systemProofsMore, sp.more, d.button);
    }
    const r = parts.releases;
    show(d.releases, r !== null, d.button);
    if (r !== null) {
      show(d.releaseList.node, r.lines.length > 0, d.button);
      setLines(d.releaseList, r.lines, "li");
      textLine(d.releasesEmpty, r.empty, d.button);
      textLine(d.releasesMore, r.more, d.button);
    }
    this.renderResolve(e, d, heading);
  }

  // The answers leave once the request no longer needs the owner: focus goes to its heading.
  private renderResolve(e: Entry, d: DetailsDom, heading: HTMLHeadingElement): void {
    const v = this.review.resolveView(e);
    const dom = d.resolve;
    show(dom.node, v !== null, heading);
    textLine(d.resolveNote, this.review.resolveNote(e.request.request_id), d.button);
    if (v === null) return;
    // While the second step is open, the answers are hidden: "Go back" holds focus.
    setText(dom.note, v.note);
    const confirming = v.confirming !== null;
    for (const [resolution, b] of dom.choices) {
      const choice = v.choices.find((x) => x.resolution === resolution);
      show(b, choice !== undefined && !confirming, dom.back);
      if (choice !== undefined) setText(b, choice.label);
      setDisabled(b, v.blocked !== null);
    }
    textLine(dom.only, v.only, d.button);
    setText(dom.reason, v.blocked ?? "");
    show(dom.confirm, confirming, dom.choices.get(dom.pressed ?? "applied") ?? d.button);
    setText(dom.answer, v.confirming?.answer ?? "");
    setText(dom.question, v.confirming?.question ?? "");
    setDisabled(dom.record, v.blocked !== null);
  }

  private createResolve(id: string): ResolveDom {
    const node = make("div");
    const reason = make("p", "note");
    reason.id = uid("resolve-reason");
    const choiceActions = make("div", "actions");
    const choices = new Map<Resolution, HTMLButtonElement>();
    const confirm = make("div", "panel");
    confirm.hidden = true;
    const answer = make("p", "title");
    const question = make("p", "title");
    const back = button(RESOLVE_BACK, () => {
      this.review.cancelResolve();
      if (dom.pressed !== null) dom.choices.get(dom.pressed)?.focus();
    });
    const record = button(RESOLVE_CONFIRM, () => this.review.confirmResolve(), "primary");
    record.setAttribute("aria-describedby", reason.id);
    const confirmActions = make("div", "actions");
    confirmActions.append(back, record);
    confirm.append(answer, question, confirmActions);
    const only = make("p");
    const note = make("p", "note");
    const dom: ResolveDom = { node, note, choices, choiceActions, only, reason, confirm, answer, question, back, record, pressed: null };
    for (const resolution of ["applied", "absent"] as const) {
      const b = button("", () => {
        dom.pressed = resolution;
        if (this.review.askResolve(id, resolution)) back.focus();
      });
      b.setAttribute("aria-describedby", reason.id);
      choices.set(resolution, b);
      choiceActions.append(b);
    }
    choiceActions.append(reason);
    node.append(note, choiceActions, only, confirm);
    return dom;
  }

  private createAttempt(place: string): HTMLDivElement {
    const node = make("div");
    const title = make("h6");
    const f = facts();
    const proof = this.createProof(place);
    node.append(title, f.list, proof.node);
    this.attemptNodes.set(node, { facts: f, title, proof });
    return node;
  }

  private createDetails(id: string): DetailsDom {
    const b = namedButton("Details", () => this.review.toggleDetails(id));
    const region = make("div");
    region.id = uid("details");
    region.hidden = true;
    b.node.setAttribute("aria-expanded", "false");
    b.node.setAttribute("aria-controls", region.id);
    const status = make("p", "note");
    const content = make("div");
    const general = facts();
    const asked = block("What was asked");
    const decision = block("Decision");
    const proofs = make("div");
    const proofsEmpty = make("p", "", "No proof is recorded for this request.");
    const proofList = make("div");
    proofs.append(make("h5", "", "Proofs, newest first"), proofsEmpty, proofList);
    const authorization = block("Authorization");
    const attempts = make("div");
    const attemptList = make("div");
    attempts.append(make("h5", "", "Attempts"), attemptList);
    const event = block("In the calendar");
    const comparison = make("div");
    const allowed = facts();
    const returned = facts();
    const returnedMissing = make("p");
    comparison.append(make("h5", "", ALLOWED_HEADING), allowed.list, make("h5", "", RETURNED_HEADING), returned.list, returnedMissing);
    const systemProofs = make("div");
    const systemProofList: LinesDom = { node: make("ul"), key: "" };
    const systemProofsMore = make("p", "note");
    systemProofs.append(make("h5", "", SYSTEM_PROOFS_HEADING), systemProofList.node, systemProofsMore);
    const releases = make("div");
    const releaseList: LinesDom = { node: make("ul"), key: "" };
    const releasesEmpty = make("p");
    const releasesMore = make("p", "note");
    releases.append(make("h5", "", RELEASES_HEADING), releaseList.node, releasesEmpty, releasesMore);
    const resolve = this.createResolve(id);
    const resolveNote = make("p", "problem");
    resolveNote.hidden = true;
    content.append(general.list, comparison, resolve.node, resolveNote, asked.node, decision.node, proofs, authorization.node, attempts, event.node,
      systemProofs, releases);
    region.append(status, content);
    return {
      button: b.node, hidden: b.hidden, region, status, content, general, asked, decision, proofs, proofsEmpty, proofList,
      authorization, attempts, attemptList, event, comparison, allowed, returned, returnedMissing, systemProofs, systemProofList, systemProofsMore,
      releases, releaseList, releasesEmpty, releasesMore, resolve, resolveNote,
    };
  }

  private createRequest(id: string): RequestDom {
    const n = ++this.count;
    const article = make("article", "item");
    const heading = make("h4");
    heading.id = `request-${n}-heading`;
    heading.tabIndex = -1;
    article.setAttribute("aria-labelledby", heading.id);
    const state = make("p", "state");
    const ruling = make("p");
    const rulingProof = this.createProof(`${id}:ruling`);
    const reason = make("p");
    const help = make("p");
    const delay = make("p", "detail");
    const note = make("p", "problem");

    const card = make("div", "card");
    const cardFactsDom = facts();
    const fieldset = make("fieldset");
    fieldset.append(make("legend", "", "How long this approval lasts"));
    const durations = make("div");
    const only = make("p");
    const sessionReason = make("p", "note");
    sessionReason.id = uid("session-reason");
    const sessionNote = make("p", "note", SESSION_NOTE);
    sessionNote.id = uid("session-note");
    sessionNote.hidden = true;
    // Part of the choice, not small print.
    const covers: LinesDom = { node: make("div"), key: "" };
    covers.node.id = `request-${n}-covers`;
    const durationNoteLine = make("p", "note");
    fieldset.append(durations, only, sessionReason, sessionNote, covers.node, durationNoteLine);
    const why = facts();
    const whyProof = this.createProof(`${id}:why`);
    const changed = make("div", "changed");
    const changedText = make("p");
    const ack = button("I have read the new version", () => this.model.acknowledgeChange(id));
    changed.append(changedText, ack);
    const controls = make("div", "actions");
    const status = make("p", "note");
    status.id = `request-${n}-status`;
    const deny = button("Deny", () => this.model.decide(id, "deny"));
    const allow = button("Allow", () => this.model.decide(id, "approve"), "primary");
    deny.setAttribute("aria-describedby", status.id);
    allow.setAttribute("aria-describedby", `${status.id} ${covers.node.id}`);
    controls.append(deny, allow, status);
    const outcome = make("p", "outcome");
    card.append(cardFactsDom.list, fieldset, why.list, whyProof.node, changed, controls, outcome);

    const details = this.createDetails(id);
    const detailsActions = make("div", "actions");
    detailsActions.append(details.button);
    article.append(heading, state, ruling, rulingProof.node, reason, help, delay, note, card, detailsActions, details.region);
    // Escape never decides: the request stays pending and nothing is sent.
    article.addEventListener("keydown", (event) => {
      if (event.key === "Escape") this.model.dismiss(id);
    });
    this.list.append(article);
    const dom: RequestDom = {
      article, heading, state, ruling, rulingProof, reason, help, delay, note, card, facts: cardFactsDom, fieldset, durations,
      radios: new Map(), radioName: `request-${n}-duration`, only, sessionReason, sessionNote, covers, durationNote: durationNoteLine, why, whyProof,
      changed, changedText, controls,
      deny, allow, status, outcome, details,
    };
    this.cards.set(id, dom);
    return dom;
  }

  // The label of one duration's radio, made once per kind and kept in `dom.radios` while it is out
  // of the page.
  private durationChoice(id: string, dom: RequestDom, kind: DurationKind): HTMLLabelElement {
    const held = dom.radios.get(kind)?.parentElement;
    if (held instanceof HTMLLabelElement) return held;
    const label = make("label", "choice");
    const radio = make("input");
    radio.type = "radio";
    radio.name = dom.radioName;
    radio.value = kind;
    radio.addEventListener("change", () => this.model.chooseDuration(id, kind));
    if (kind === "session") radio.setAttribute("aria-describedby", `${dom.sessionReason.id} ${dom.sessionNote.id}`);
    label.append(radio, ` ${DURATION_TEXT[kind]}`);
    dom.radios.set(kind, radio);
    return label;
  }

  // ---- All agents ----

  private renderAllAgents(): void {
    const blocked = this.review.pauseAllBlocked();
    setDisabled(this.pauseAll, blocked !== null);
    setDisabled(this.resumeAll, blocked !== null);
    setText(this.allReason, blocked ?? "");
    textLine(this.allNote, this.review.pauseAllState()?.note ?? null, this.agentsHeading);
  }
}
