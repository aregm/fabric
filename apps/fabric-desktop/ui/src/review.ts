// The Review screen's own state and words, with no DOM (plan S03, S05): the proofs read so far, the
// state of "Pause all agents", the counts, and what each request shows. Each agent and the
// permissions given to it are on the Agents screen (agents.ts). The page decides nothing about
// permissions: it shows what the broker reports and sends the owner's commands through `model.command`.
import type { ProofReport, RequestState, Resolution } from "../../../../contracts/desktop/v1/typescript/src/contract.ts";
import { Commands } from "./commands.ts";
import type { CommandState } from "./commands.ts";
import type { Entry, Model } from "./model.ts";
import {
  MORE_RELEASES, MORE_SYSTEM_PROOFS, NO_APPROVED_AGENT, NO_PROOF, NO_RELEASE, NOTIFICATION_TERM, NOTIFICATION_TEXT, OWNER_CAN_DO, OWNER_RESOLUTION_REASON,
  OWNER_RESOLUTION_REASON_UNKNOWN, READ_RESULT_KEPT, RESOLUTION_TEXT, RESOLVE_DONE, RESOLVE_NOT_KNOWN, RESOLVE_NOTE, RESOLVE_ONLY_APPLIED, RESOLVE_QUESTION, RESOLVE_REFUSED,
  RESOLVE_STALE, RETURNED_MISSING, TERMINAL, UNDECIDED_REASON, UNDECIDED_REASON_UNKNOWN, WHY_ASKED_TERM, approvalFacts, approvalHolds, askedFacts,
  attemptFacts, authorizationFacts, cardFacts, comparisonFacts, formatInstant, isChangeTool, proofFacts, releaseLine, requestTitle as titleOf, resolveAnswer,
  systemProofLine,
} from "./text.ts";
import type { Fact } from "./text.ts";

// A proof read with get_proof, or being read.
export interface ProofState {
  reading: boolean;
  report: ProofReport | null;
  note: string | null; // why it could not be read
}

// What a request always shows besides its state (the ruling stays as long as the request is listed: DEF-7).
export interface RequestLines {
  readonly ruling: string | null; // "Rule <rule>: <explanation>"
  readonly proofId: string | null; // the proof of the ruling
  readonly reason: string | null; // why it failed, or why no proof decided it as the broker recorded it (once read)
  readonly help: string | null; // what the owner can do for an unknown outcome
}

// The details of a request, in the parts the view shows.
export interface DetailsParts {
  readonly general: readonly Fact[]; // received, last change, why it was not decided (undecided only), emails about the change (when known), account, request digest
  readonly asked: readonly Fact[]; // empty while the approval card shows them
  readonly decision: readonly Fact[]; // empty when nobody decided, or when the request waits again, expired or is stale
  readonly proofIds: readonly string[]; // in the broker's order, newest first
  readonly authorization: readonly Fact[]; // empty when there is none
  readonly attempts: readonly { readonly number: number; readonly facts: readonly Fact[]; readonly proofId: string }[];
  readonly event: readonly Fact[]; // empty when the calendar has no event for it
  // For the reason applied_differs, from details read in full: what was allowed and what the calendar
  // returned; `returned` is null with `missing` when Fabric kept no event.
  readonly comparison: { readonly allowed: readonly Fact[]; readonly returned: readonly Fact[] | null; readonly missing: string | null } | null;
  // What the broker did itself for the request, in the broker's order; null when there is none to show.
  readonly systemProofs: { readonly lines: readonly string[]; readonly more: string | null } | null;
  // What was released to the agent, in the broker's order; null when the list is not shown.
  readonly releases: { readonly lines: readonly string[]; readonly empty: string | null; readonly more: string | null } | null;
}

// The owner's answer about an outcome, offered in the loaded details of a request in needs_owner_resolution.
export interface ResolveView {
  readonly note: string;
  readonly choices: readonly { readonly resolution: Resolution; readonly label: string }[];
  readonly only: string | null; // why only one answer is offered
  readonly confirming: { readonly answer: string; readonly question: string } | null; // the second step
  readonly blocked: string | null; // why the answer cannot be sent now
}

// The states whose details say why Fabric asked the owner.
const ASKED_STATES: ReadonlySet<RequestState> = new Set(["needs_owner_resolution", "resolved_as_applied", "resolved_as_absent"]);
// The tools whose result is released to the agent; with no record, their details say so.
const RELEASED_RESULTS: ReadonlySet<string> = new Set(["fabric_calendar_availability", "fabric_calendar_read"]);

export interface Counts {
  readonly waiting: number;
  readonly inProgress: number;
  readonly ended: number;
  readonly unavailable: number;
}

const ALL = "all";
const resolveKey = (requestId: string): string => `resolve:${requestId}`;

export function requestTitle(m: Model, e: Entry): string {
  return titleOf(m.names, e.request);
}

export class ReviewModel {
  readonly proofs = new Map<string, ProofState>(); // per proof id
  private readonly shownProofs = new Set<string>(); // per place: "<where>\n<proof id>"
  private confirming: { readonly requestId: string; readonly resolution: Resolution } | null = null; // an answer waiting for its second step
  private readonly commands: Commands;
  private readonly model: Model;

  constructor(model: Model) {
    this.model = model;
    this.commands = new Commands(model);
  }

  // ---- Requests ----

  get counts(): Counts {
    let waiting = 0;
    let inProgress = 0;
    let ended = 0;
    let unavailable = 0;
    for (const e of this.model.requests.values()) {
      const s = e.request.status.state;
      if (TERMINAL[s]) ended += 1;
      else if (!e.available) unavailable += 1;
      else if (s === "pending_approval") waiting += 1;
      else inProgress += 1;
    }
    return { waiting, inProgress, ended, unavailable };
  }

  countsText(): string {
    const c = this.counts;
    const parts = [
      `${c.waiting} ${c.waiting === 1 ? "waits" : "wait"} for your decision`,
      `${c.inProgress} in progress`,
      `${c.ended} ended while this window was open`,
    ];
    if (c.unavailable > 0) parts.push(`${c.unavailable} no longer listed by the broker`);
    return `${parts.join(", ")}.`;
  }

  lines(e: Entry): RequestLines {
    const s = e.request.status;
    return {
      ruling: "denial" in s ? `Rule ${s.denial.rule}: ${s.denial.explanation}` : null,
      proofId: "denial" in s ? s.denial.proof_id : null,
      reason: "failure" in s ? `Reason: ${s.failure.explanation}` : s.state === "undecided" ? this.undecidedReason(e) : null,
      help: OWNER_CAN_DO[s.state] ?? null,
    };
  }

  // Why no proof decided the request, as the broker recorded it; null until read, or when it recorded none.
  private undecidedReason(e: Entry): string | null {
    const reason = e.undecided?.reason ?? null;
    return reason === null ? null : `Reason: ${UNDECIDED_REASON[reason]}`;
  }

  // The card's facts. The event's words follow the request's state now, not the state in the details
  // record: a closed card keeps the record that was read while the request waited.
  cardFacts(e: Entry): Fact[] {
    return e.details === null ? [] : cardFacts(e.details, this.model.names, e.request.status.state);
  }

  // Why the card asks, and while it is open when it expires; a closed card says why the owner was asked.
  whyFacts(e: Entry): Fact[] {
    const card = e.details?.card ?? null;
    if (card === null) return [];
    const closed = this.model.cardStatus(e).kind === "closed";
    const why: Fact = { term: closed ? "Why you were asked" : "Why you are asked", values: [card.insufficiency.explanation, `Rule: ${card.insufficiency.rule}`] };
    if (closed) return [why];
    return [why, {
      term: "This card expires",
      values: [`${formatInstant(card.expires_at, this.model.zone)}. If nobody decides by then, nothing is done.`],
    }];
  }

  toggleDetails(requestId: string): void {
    const e = this.model.requests.get(requestId);
    if (e !== undefined) this.model.openDetails(requestId, !e.detailsOpen);
  }

  // What the open details region says above the details, or null.
  detailsStatus(e: Entry): string | null {
    if (e.reading) return "Reading the details…";
    if (e.details === null) return this.model.notReadyText ?? "The details have not been read.";
    if (e.details.request.revision < e.request.revision) {
      return `These details are of an earlier version of the request. ${this.model.notReadyText ?? ""}`.trim();
    }
    return null;
  }

  details(e: Entry): DetailsParts | null {
    const d = e.details;
    if (d === null) return null;
    const m = this.model;
    const names = m.names;
    const z = names.zone;
    const r = d.request;
    const why: Fact[] = r.status.state === "undecided"
      ? [{ term: "Why it was not decided", values: [d.undecided_reason === null ? UNDECIDED_REASON_UNKNOWN : UNDECIDED_REASON[d.undecided_reason]] }]
      : ASKED_STATES.has(r.status.state)
      ? [{ term: WHY_ASKED_TERM, values: [d.owner_resolution_reason === null ? OWNER_RESOLUTION_REASON_UNKNOWN : OWNER_RESOLUTION_REASON[d.owner_resolution_reason]] }]
      : [];
    const comparison = comparisonFacts(d, names);
    const released = d.releases.length > 0
      || (RELEASED_RESULTS.has(r.tool) && (r.status.state === "applied" || r.status.state === "reconciled"));
    return {
      general: [
        { term: "Received", values: [formatInstant(r.received_at, z)] },
        { term: "Last change", values: [formatInstant(r.updated_at, z)] },
        ...why,
        ...(d.notification === null ? [] : [{ term: NOTIFICATION_TERM, values: [NOTIFICATION_TEXT[d.notification]] }]),
        { term: "Account", values: [r.account_id === null ? "None" : names.accounts.get(r.account_id)?.email ?? r.account_id] },
        { term: "Request digest", values: [r.request_digest] },
      ],
      asked: d.card === null ? askedFacts(d, names, e.request.status.state) : [], // the card shows them
      decision: d.approval === null || !approvalHolds(r.status.state) ? [] : approvalFacts(d.approval, names, m.recipientSets),
      proofIds: d.proof_ids,
      authorization: d.authorization === null ? [] : authorizationFacts(d.authorization, z),
      attempts: d.attempts.map((a) => ({ number: a.number, facts: attemptFacts(a, z), proofId: a.proof_id })),
      event: d.provider_event === null ? [] : [
        { term: "Event in the calendar", values: [d.provider_event.event_id] },
        { term: "Its version in the calendar", values: [d.provider_event.revision] },
      ],
      comparison: comparison === null ? null
        : { allowed: comparison.allowed, returned: comparison.returned, missing: comparison.returned === null ? RETURNED_MISSING : null },
      systemProofs: d.system_proofs.length === 0 && !d.more_system_proofs ? null : {
        lines: d.system_proofs.map((p) => systemProofLine(p, names)),
        more: d.more_system_proofs ? MORE_SYSTEM_PROOFS : null,
      },
      releases: !released ? null : {
        lines: d.releases.map((x) => releaseLine(x, z)),
        // A read's result is held for the agent until it is released, for at most 24 hours.
        empty: d.releases.length > 0 ? null : RELEASED_RESULTS.has(r.tool) ? `${NO_RELEASE} ${READ_RESULT_KEPT}` : NO_RELEASE,
        more: d.more_releases ? MORE_RELEASES : null,
      },
    };
  }

  // ---- Resolving an outcome by hand (SR-18) ----

  // Offered only in open details read in this run of the request's current revision, while it is in
  // needs_owner_resolution; never from the list row. For applied_differs only "applied".
  resolveView(e: Entry): ResolveView | null {
    const d = e.details;
    const r = e.request;
    if (!e.detailsOpen || !e.available || d === null || e.detailsRun !== this.model.run || d.request.revision !== r.revision
      || r.status.state !== "needs_owner_resolution" || !isChangeTool(r.tool)) return null;
    const words = RESOLUTION_TEXT[r.tool];
    const only = d.owner_resolution_reason === "applied_differs";
    const resolutions: Resolution[] = only ? ["applied"] : ["applied", "absent"];
    const c = this.confirming;
    return {
      note: RESOLVE_NOTE,
      choices: resolutions.map((resolution) => ({ resolution, label: words[resolution] })),
      only: only ? RESOLVE_ONLY_APPLIED : null,
      confirming: c !== null && c.requestId === r.request_id && resolutions.includes(c.resolution)
        ? { answer: resolveAnswer(words[c.resolution]), question: RESOLVE_QUESTION } : null,
      blocked: this.resolveBlocked(r.request_id),
    };
  }

  resolveBlocked(requestId: string): string | null {
    return this.commands.inFlight(resolveKey(requestId)) ? "Sending…" : this.model.notReadyText;
  }

  // The last problem of an answer about this request.
  resolveNote(requestId: string): string | null {
    return this.commands.state(resolveKey(requestId))?.note ?? null;
  }

  // The first step: the answer waits for "Record it".
  askResolve(requestId: string, resolution: Resolution): boolean {
    const e = this.model.requests.get(requestId);
    const v = e === undefined ? null : this.resolveView(e);
    if (v === null || v.blocked !== null || !v.choices.some((c) => c.resolution === resolution)) return false;
    this.confirming = { requestId, resolution };
    this.model.changed();
    return true;
  }

  cancelResolve(): void {
    if (this.confirming === null) return;
    this.confirming = null;
    this.model.changed();
  }

  // The second step: one command with the revision of the details shown.
  confirmResolve(): boolean {
    const c = this.confirming;
    const e = c === null ? undefined : this.model.requests.get(c.requestId);
    const v = e === undefined ? null : this.resolveView(e);
    if (c === null || e === undefined || v === null || v.confirming === null || v.blocked !== null) return false;
    const m = this.model;
    const id = c.requestId;
    const params = { request_id: id, expected_revision: e.request.revision, resolution: c.resolution };
    this.commands.run(resolveKey(id), (ok, fail) => m.command("resolve_outcome", params, (result) => {
      if (result.request.revision >= e.request.revision) e.request = result.request;
      ok();
    }, fail), {
      done: RESOLVE_DONE,
      conflict: RESOLVE_STALE, // not an answer of resolve_outcome; a changed request answers stale_request
      stale: RESOLVE_STALE,
      unanswered: RESOLVE_NOT_KNOWN,
      refused: RESOLVE_REFUSED,
      held: () => e.request.revision,
    }, {
      done: () => {
        if (this.confirming?.requestId === id) this.confirming = null;
        m.readAgain(id);
      },
      failed: (f) => {
        // After an answer only a new first step may send again; without one the same answer may.
        if (f.code !== null && this.confirming?.requestId === id) this.confirming = null;
        if (f.code === "stale_request") m.readAgain(id);
      },
    });
    return true;
  }

  // ---- Proofs, shown in place under what asked for them ----

  proofShown(place: string, proofId: string): boolean {
    return this.shownProofs.has(`${place}\n${proofId}`);
  }

  // Shows or hides a proof at one place. Showing one not read yet reads it (get_proof); a proof
  // read once is kept, since a proof report never changes.
  toggleProof(place: string, proofId: string): void {
    const key = `${place}\n${proofId}`;
    if (this.shownProofs.delete(key)) return this.model.changed();
    this.shownProofs.add(key);
    const p = this.proofs.get(proofId) ?? { reading: false, report: null, note: null };
    this.proofs.set(proofId, p);
    if (p.report === null && !p.reading) {
      if (this.model.ready) this.readProof(proofId, p);
      else p.note = this.model.notReadyText;
    }
    this.model.changed();
  }

  // The words above a shown proof's facts, or null when its report is shown.
  proofStatus(proofId: string): string | null {
    const p = this.proofs.get(proofId);
    if (p === undefined || p.reading) return "Reading the proof…";
    return p.note;
  }

  proofFacts(proofId: string): Fact[] {
    const report = this.proofs.get(proofId)?.report ?? null;
    return report === null ? [] : proofFacts(report, this.model.zone);
  }

  private readProof(proofId: string, p: ProofState): void {
    p.reading = true;
    p.note = null;
    this.model.query("get_proof", { proof_id: proofId }, (report) => {
      p.reading = false;
      p.report = report;
    }, (f) => {
      p.reading = false;
      p.note = f.code === "not_found" ? NO_PROOF
        : f.code === null ? `The proof was not read: ${f.text}. Show it again to read it again.`
        : `The broker did not give the proof: ${f.text}`;
    });
  }

  // ---- All agents (each agent's own controls are on the Agents screen) ----

  pauseAllState(): CommandState | null {
    return this.commands.state(ALL);
  }

  // Why "Pause all agents" and "Resume all agents" do nothing now, or null.
  pauseAllBlocked(): string | null {
    if (this.commands.inFlight(ALL)) return "Sending…";
    if (this.model.notReadyText !== null) return this.model.notReadyText;
    if (![...this.model.agents.values()].some((a) => a.enrollment === "approved")) return NO_APPROVED_AGENT;
    return null;
  }

  pauseAll(paused: boolean): boolean {
    if (this.pauseAllBlocked() !== null) return false;
    this.commands.run(ALL, (ok, fail) => this.model.command("pause_agent", { target: { kind: "all_agents" }, paused }, ok, fail), {
      done: paused ? "All agents are paused." : "All agents can work again.",
      conflict: `Something changed just now, so nothing was ${paused ? "paused" : "resumed"}. Try again.`,
      unanswered: `It is not known whether the agents were ${paused ? "paused" : "resumed"}. Doing it again is safe.`,
      refused: `The broker did not ${paused ? "pause" : "resume"} the agents:`,
      held: () => Number.MAX_SAFE_INTEGER,
    });
    return true;
  }
}
