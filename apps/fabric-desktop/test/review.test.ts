// The Review screen's model (review.ts) against the fake host: requests and their details, proofs,
// pausing and resuming all agents. Each agent and its permissions are tested in agents.test.ts. No
// browser, no DOM.
import assert from "node:assert/strict";
import { test } from "node:test";
import type {
  EventView, OwnerError, OwnerResolutionReason, ReleaseRecord, Request, RequestDetails, RequestState, Snapshot, SystemProofReport, ToolName,
} from "../../../contracts/desktop/v1/typescript/src/contract.ts";
import { REQUEST_STATES } from "../../../contracts/desktop/v1/typescript/src/contract.ts";
import { ReviewModel, requestTitle } from "../ui/src/review.ts";
import {
  MORE_RELEASES, MORE_SYSTEM_PROOFS, NO_APPROVED_AGENT, NO_PROOF, NO_RELEASE, READ_RESULT_KEPT, NOTIFICATION_TERM, NOTIFICATION_TEXT, OWNER_RESOLUTION_REASON, RESOLVE_NOTE,
  RESOLVE_ONLY_APPLIED, RESOLVE_QUESTION, RETURNED_MISSING, STATE_TEXT, SYSTEM_ACTION_TEXT, SYSTEM_PROOF_OUTCOME, SYSTEM_PROOF_PROVER, SYSTEM_PROOFS_HEADING,
  UNDECIDED_REASON, UNKNOWN_METHOD, approvalFacts, cardFacts, requestStateLine, stateText, systemProofLine,
} from "../ui/src/text.ts";
import { assertRequestsValid, connect, details, entry, fixture, flush, request, setup, snapshot } from "./support.ts";

const RICH: Snapshot = fixture("accept-owner-response-get-snapshot-rich.json").result;
const result = (name: string): any => fixture(name).result;
const BLOCKED: Request = fixture("accept-owner-notice-request-blocked.json").change.request;
const APPLIED: RequestDetails = result("accept-owner-response-get-request-details-applied-create.json");
const FAILED: RequestDetails = result("accept-owner-response-get-request-details-terminal-failure.json");
const NOT_FOUND: OwnerError = fixture("accept-owner-response-error-not-found.json").error;
// request-30 of agent-claude-desktop, revision 3, undecided, redacted; one per recorded reason.
const UNDECIDED = (reason: string): RequestDetails => result(`accept-owner-response-get-request-details-undecided-${reason}.json`);

// A live model on the rich snapshot (cursor 1287), its request-17 card read, nothing announced.
function live() {
  const s = setup();
  connect(s.host, 1, RICH);
  const pending = RICH.requests[0];
  assert.ok(pending !== undefined);
  s.host.reply("get_request_details", details(pending));
  s.announced.length = 0;
  let sequence = RICH.cursor;
  const notice = (change: Parameters<typeof s.host.notice>[1]): void => s.host.notice(++sequence, change);
  return { ...s, review: new ReviewModel(s.model), notice };
}

const count = (host: { methods(): string[] }, method: string): number => host.methods().filter((m) => m === method).length;

test("a blocked request keeps its rule, the broker's explanation and its proof id (DEF-7)", () => {
  const { host, model, review, notice } = live();
  notice({ kind: "request", request: BLOCKED });
  const e = entry(model, "request-22");
  assert.deepEqual(review.lines(e), {
    ruling: "Rule recurring_mutation_unsupported: Version 1 does not change recurring events; only a reply to one occurrence is supported.",
    proofId: "proof-22-classification", reason: null, help: null,
  });
  assert.equal(count(host, "get_request_details"), 1, "a blocked request is not read unless its details are opened");
  // A request without a card: the details say what was asked.
  review.toggleDetails("request-22");
  host.reply("get_request_details", result("accept-owner-response-get-request-details-blocked.json"));
  const asked = review.details(e)?.asked ?? [];
  assert.equal(asked.find((f) => f.untrusted === true)?.values[0], "Rename the event.");
  assert.deepEqual(asked.find((f) => f.term === "New title")?.values, ["Shared with everyone"]);
});

test("Show the proof sends get_proof and gives the report's facts, failing rule first; a proof is read once", () => {
  const { host, model, review, notice } = live();
  notice({ kind: "request", request: BLOCKED });
  review.toggleProof("request-22:ruling", "proof-22-classification");
  assert.deepEqual(host.last("get_proof").params, { proof_id: "proof-22-classification" });
  assert.equal(review.proofShown("request-22:ruling", "proof-22-classification"), true);
  assert.equal(review.proofStatus("proof-22-classification"), "Reading the proof…");
  host.reply("get_proof", result("accept-owner-response-get-proof-block.json"));
  assert.equal(review.proofStatus("proof-22-classification"), null);
  const facts = review.proofFacts("proof-22-classification");
  const value = (term: string) => facts.find((f) => f.term === term)?.values;
  assert.deepEqual(value("What it was for"), ["Deciding whether the request is allowed, needs your approval or is blocked"]);
  assert.deepEqual(value("Outcome"), ["Blocked"]);
  assert.deepEqual(value("Failing rule"), ["recurring_mutation_unsupported"]);
  assert.deepEqual(value("Rules"), ["recurring_mutation_unsupported: fails", "agent_paused: holds"]);
  assert.deepEqual(value("Isabelle version"), ["Isabelle2025"]);
  assert.deepEqual(value("Took"), ["287 ms"]);
  assert.match(value("Started")?.[0] ?? "", /Central Standard Time/);
  // Hidden and shown again, or shown at another place: no second read.
  review.toggleProof("request-22:ruling", "proof-22-classification");
  assert.equal(review.proofShown("request-22:ruling", "proof-22-classification"), false);
  review.toggleProof("request-22:ruling", "proof-22-classification");
  review.toggleProof("request-22:proofs", "proof-22-classification");
  assert.equal(count(host, "get_proof"), 1);
  assert.equal(model.ready, true);
});

test("a proof the broker does not have: not_found is said in words", () => {
  const { host, review } = live();
  review.toggleProof("request-17:why", "spike-no-proof");
  host.fail("get_proof", NOT_FOUND);
  assert.equal(review.proofStatus("spike-no-proof"), NO_PROOF);
  assert.deepEqual(review.proofFacts("spike-no-proof"), []);
});

test("an applied request's details: the decision, the proofs in the broker's order, the authorization, both attempts, the event", () => {
  const { host, model, review, notice } = live();
  notice({ kind: "request", request: APPLIED.request });
  const e = entry(model, "request-25");
  assert.equal(count(host, "get_request_details"), 1, "not read while its details are closed");
  review.toggleDetails("request-25");
  assert.deepEqual(host.last("get_request_details").params, { request_id: "request-25", redaction: "full" });
  assert.equal(review.detailsStatus(e), "Reading the details…");
  host.reply("get_request_details", APPLIED);
  assert.equal(review.detailsStatus(e), null);
  const d = review.details(e);
  assert.ok(d !== null);
  const terms = (facts: readonly { term: string }[]) => facts.map((f) => f.term);
  assert.deepEqual(terms(d.general), ["Received", "Last change", "Emails about this change", "Account", "Request digest"]);
  assert.deepEqual(d.general[2]?.values, ["The calendar accepted the change and was asked to send the emails with it."]);
  assert.deepEqual(d.general[3]?.values, ["owner@example.com"]);
  assert.equal(d.systemProofs, null, "no system proof, none left out: no such part");
  assert.deepEqual(d.asked, [], "the approval card on the page shows what was asked");
  assert.deepEqual(d.decision.find((f) => f.term === "Decision")?.values, ["You allowed it"]);
  assert.deepEqual(d.decision.find((f) => f.term === "How long it lasts")?.values, ["Only this request"]);
  assert.deepEqual(d.decision.find((f) => f.term === "Approved: calendars")?.values, ["Owner (owner@example.com)"]);
  assert.deepEqual(d.decision.find((f) => f.term === "Permission it created")?.values, ["grant-8"]);
  assert.deepEqual(d.proofIds, APPLIED.proof_ids);
  assert.deepEqual(terms(d.authorization), ["Issued", "Expires", "Used"]);
  assert.deepEqual(d.attempts.map((a) => [a.number, a.proofId, a.facts.find((f) => f.term === "Result")?.values[0]]), [
    [1, "proof-25-permit-1", "The calendar did not take it; Fabric tried again"],
    [2, "proof-25-permit-2", "The calendar accepted it"],
  ]);
  assert.deepEqual(d.event.map((f) => f.values[0]), ["evt-fabric-0051", "3181162000000000"]);
});

test("the details of a request that waits again show no decision of an earlier round; a decided request's do", () => {
  const { host, model, review, notice } = live();
  const pending = request("pending_approval", 4);
  notice({ kind: "request", request: pending });
  host.reply("get_request_details", { ...details(pending), approval: APPLIED.approval });
  review.toggleDetails("spike-request-1");
  host.reply("get_request_details", { ...details(pending), approval: APPLIED.approval });
  assert.deepEqual(review.details(entry(model))?.decision, []);
  const approved = request("approved", 5);
  notice({ kind: "request", request: approved });
  host.reply("get_request_details", { ...details(approved), approval: APPLIED.approval });
  assert.deepEqual(review.details(entry(model))?.decision.find((f) => f.term === "Decision")?.values, ["You allowed it"]);
});

test("the details of a stale request show no decision: the approval may be on an earlier card", () => {
  const { host, model, review, notice } = live();
  const stale = request("stale", 6);
  notice({ kind: "request", request: stale });
  review.toggleDetails("spike-request-1");
  host.reply("get_request_details", { ...details(stale), approval: APPLIED.approval });
  assert.deepEqual(review.details(entry(model))?.decision, []);
});

test("a failed request shows its reason; redacted details say that the broker did not send them", () => {
  const { host, model, review, notice } = live();
  notice({ kind: "request", request: FAILED.request });
  const e = entry(model, "request-26");
  assert.equal(review.lines(e).reason, "Reason: The event changed at Google after the agent read it, so the update was not applied.");
  review.toggleDetails("request-26");
  host.reply("get_request_details", FAILED);
  const d = review.details(e);
  assert.deepEqual(d?.asked.find((f) => f.term === "Details")?.values, ["The broker did not send the details of this request."]);
  assert.deepEqual(d?.event, []);
});

// The get_request_details frames the model sent for one request.
const reads = (host: { sent: any[] }, id: string): any[] =>
  host.sent.filter((f) => f.method === "get_request_details" && f.params.request_id === id).map((f) => f.params);

test("an undecided request is read redacted for its recorded reason, and its row says the reason", () => {
  for (const [name, reason] of [["prover-unavailable", "prover_unavailable"], ["out-of-time", "out_of_time"], ["failed", "failed"]] as const) {
    const { host, model, review, notice, announced } = live();
    const d = UNDECIDED(name);
    notice({ kind: "request", request: d.request });
    assert.deepEqual(reads(host, "request-30"), [{ request_id: "request-30", redaction: "redacted" }], name);
    const e = entry(model, "request-30");
    assert.equal(review.lines(e).reason, null, "not read yet");
    host.reply("get_request_details", d);
    assert.equal(review.lines(e).reason, `Reason: ${UNDECIDED_REASON[reason]}`);
    assert.equal(e.details, null, "the redacted answer is not kept as the details");
    assert.equal(e.note, null);
    assert.deepEqual(announced, []);
    assertRequestsValid(host);
  }
  assert.equal(UNDECIDED_REASON.prover_unavailable, "The rule checker was starting or not running.");
});

test("an undecided request without a recorded reason has no reason line, also while the rule checker is not running, and is not asked again", () => {
  const { host, model, review, notice } = live();
  notice({ kind: "health", health: { prover: "unavailable", prover_problem: null, store: "ready", agent_channel: "listening", agent_channel_problem: null } });
  const d = UNDECIDED("reason-unknown");
  notice({ kind: "request", request: d.request });
  host.reply("get_request_details", d);
  const e = entry(model, "request-30");
  assert.equal(review.lines(e).reason, null);
  assert.deepEqual(e.undecided, { reason: null });
  notice({ kind: "request", request: d.request });
  model.refresh();
  host.reply("get_snapshot", { ...RICH, cursor: model.cursor });
  host.reply("subscribe", { cursor: model.cursor });
  assert.equal(reads(host, "request-30").length, 1, "a reason read once is not asked again");
});

test("the redacted reason read does not replace the details the card was read with", () => {
  const { host, model, review, notice } = live();
  const e = entry(model, "request-17");
  assert.notEqual(e.details?.card, null);
  const pending = e.request;
  notice({ kind: "request", request: { ...pending, revision: pending.revision + 1, status: { state: "approved" } } });
  const undecided: Request = { ...pending, revision: pending.revision + 2, status: { state: "undecided" } };
  notice({ kind: "request", request: undecided });
  assert.deepEqual(reads(host, "request-17").at(-1), { request_id: "request-17", redaction: "redacted" });
  host.reply("get_request_details", { ...UNDECIDED("out-of-time"), request: undecided });
  assert.equal(review.lines(e).reason, `Reason: ${UNDECIDED_REASON.out_of_time}`);
  assert.notEqual(e.details?.card ?? null, null, "the card's details are kept");
  assert.equal(e.details?.redaction, "full");
  assert.equal(model.cardStatus(e).kind, "closed");
  assert.equal(e.request.status.state, "undecided");
});

test("a failed reason read leaves no note and is tried again after the next snapshot", () => {
  const { host, model, review, notice, announced } = live();
  const d = UNDECIDED("failed");
  notice({ kind: "request", request: d.request });
  host.error("get_request_details", "internal");
  const e = entry(model, "request-30");
  assert.equal(e.note, null);
  assert.equal(review.lines(e).reason, null);
  assert.deepEqual(announced, []);
  assert.equal(reads(host, "request-30").length, 1, "not tried again from the failure");
  model.refresh();
  host.reply("get_snapshot", { ...RICH, cursor: model.cursor });
  assert.deepEqual(reads(host, "request-30"), [
    { request_id: "request-30", redaction: "redacted" }, { request_id: "request-30", redaction: "redacted" },
  ]);
  host.reply("get_request_details", d);
  assert.equal(review.lines(e).reason, `Reason: ${UNDECIDED_REASON.failed}`);
});

test("with the details open, an undecided request is read in full only, and that read gives the reason and the fact", () => {
  const { host, model, review, notice } = live();
  const d = UNDECIDED("prover-unavailable");
  const checking: Request = { ...d.request, revision: 2, status: { state: "proving_classification" } };
  notice({ kind: "request", request: checking });
  review.toggleDetails("request-30");
  host.reply("get_request_details", { ...d, request: checking, undecided_reason: null });
  notice({ kind: "request", request: d.request });
  assert.deepEqual(reads(host, "request-30"), [
    { request_id: "request-30", redaction: "full" }, { request_id: "request-30", redaction: "full" },
  ]);
  host.reply("get_request_details", d);
  const e = entry(model, "request-30");
  assert.equal(review.lines(e).reason, `Reason: ${UNDECIDED_REASON.prover_unavailable}`);
  assert.deepEqual(review.details(e)?.general.map((f) => f.term), ["Received", "Last change", "Why it was not decided", "Account", "Request digest"]);
  assert.equal(reads(host, "request-30").length, 2, "no reason read besides");
});

test("the details of an undecided request say why it was not decided; another state has no such fact", () => {
  const { model, review } = live();
  const base = entry(model, "request-17");
  const why = (d: RequestDetails) => review.details({ ...base, details: d })?.general.find((f) => f.term === "Why it was not decided")?.values;
  assert.deepEqual(why(UNDECIDED("prover-unavailable")), ["The rule checker was starting or not running."]);
  assert.deepEqual(why(UNDECIDED("out-of-time")), ["The rule checker did not finish within its time limit."]);
  assert.deepEqual(why(UNDECIDED("failed")), [UNDECIDED_REASON.failed]);
  assert.deepEqual(why(UNDECIDED("reason-unknown")), ["The broker did not record why."]);
  assert.equal(why(APPLIED), undefined);
  assert.equal(why(FAILED), undefined);
});

test("provider_unreachable: the row's reason line and the details' fact say the calendar could not be reached (P2-7)", () => {
  const { host, model, review, notice } = live();
  const d = UNDECIDED("provider-unreachable");
  notice({ kind: "request", request: d.request });
  assert.deepEqual(reads(host, "request-30"), [{ request_id: "request-30", redaction: "redacted" }]);
  host.reply("get_request_details", d);
  const e = entry(model, "request-30");
  const sentence = "Fabric could not read the event from the calendar to check the request.";
  assert.equal(UNDECIDED_REASON.provider_unreachable, sentence);
  assert.equal(review.lines(e).reason, `Reason: ${sentence}`);
  assert.deepEqual(review.details({ ...e, details: d })?.general.find((f) => f.term === "Why it was not decided")?.values, [sentence]);
  assertRequestsValid(host);
});

test("failed: the row's reason line and the details' fact say that Fabric's check did not end in a decision, not only the rule checker", () => {
  const { host, model, review, notice } = live();
  const d = UNDECIDED("failed");
  notice({ kind: "request", request: d.request });
  host.reply("get_request_details", d);
  const e = entry(model, "request-30");
  const sentence = "Fabric's check did not end in a decision it could act on. The rule checker did not decide, its report could not be used, or something the request needs was missing or too large.";
  assert.equal(UNDECIDED_REASON.failed, sentence);
  assert.equal(review.lines(e).reason, `Reason: ${sentence}`);
  assert.deepEqual(review.details({ ...e, details: d })?.general.find((f) => f.term === "Why it was not decided")?.values, [sentence]);
});

test("a result request that ended undecided says the result was not released to the agent", () => {
  const r: Request = { ...request("undecided", 5), tool: "fabric_request_result", account_id: null };
  const words = "Not done: the result was not released to the agent";
  assert.equal(stateText("undecided", "fabric_request_result"), words);
  assert.equal(requestStateLine(r), `Read the result of an earlier request: ${words}.`);
  assert.equal(stateText("undecided", "fabric_calendar_read"), STATE_TEXT.undecided, "a read keeps the state's words");
});

test("an unknown outcome says what the owner can do today", () => {
  const { model, review, notice } = live();
  notice({ kind: "request", request: { ...APPLIED.request, revision: 10, status: { state: "outcome_unknown" } } });
  assert.equal(review.lines(entry(model, "request-25")).help,
    "Look in your calendar to see whether the change is there. Fabric keeps asking the calendar; if it cannot settle it, it asks you.");
  notice({ kind: "request", request: { ...APPLIED.request, revision: 11, status: { state: "needs_owner_resolution" } } });
  assert.equal(review.lines(entry(model, "request-25")).help, "Look in your calendar, then say in the details below what you found.");
});

test("open details are read again when a newer revision arrives; closed ones are not", () => {
  const { host, review, notice } = live();
  notice({ kind: "request", request: { ...APPLIED.request, revision: 8, status: { state: "dispatching" } } });
  notice({ kind: "request", request: APPLIED.request });
  assert.equal(count(host, "get_request_details"), 1, "closed: not read");
  review.toggleDetails("request-25");
  assert.equal(count(host, "get_request_details"), 2);
  host.reply("get_request_details", APPLIED);
  notice({ kind: "request", request: { ...APPLIED.request, revision: 10, status: { state: "reconciled" } } });
  assert.equal(count(host, "get_request_details"), 3, "open: read again for the newer revision");
  host.reply("get_request_details", { ...APPLIED, request: { ...APPLIED.request, revision: 10, status: { state: "reconciled" } } });
  review.toggleDetails("request-25");
  notice({ kind: "request", request: { ...APPLIED.request, revision: 11, status: { state: "reconciled" } } });
  assert.equal(count(host, "get_request_details"), 3, "closed again: not read");
});

test("the counts of the requests", () => {
  const { review, notice } = live();
  assert.deepEqual(review.counts, { waiting: 1, inProgress: 1, ended: 0, unavailable: 0 });
  notice({ kind: "request", request: BLOCKED });
  notice({ kind: "request", request: FAILED.request });
  assert.equal(review.countsText(), "1 waits for your decision, 1 in progress, 2 ended while this window was open.");
});

test("pause all is not sent while the broker is not ready", () => {
  const { host, model, review } = live();
  host.state({ name: "disconnected", reason: "exited", detail: "exit code 1" });
  const sent = host.raw.length;
  assert.equal(review.pauseAllBlocked(), model.notReadyText);
  assert.equal(review.pauseAllBlocked(), "Not available while the broker is not running.");
  assert.equal(review.pauseAll(true), false);
  assert.equal(host.raw.length, sent);
});

test("pause and resume all: the frames and the announcements", () => {
  const { host, review, announced } = live();
  review.pauseAll(true);
  assert.deepEqual(host.last("pause_agent").params, { target: { kind: "all_agents" }, paused: true });
  assert.equal(review.pauseAllBlocked(), "Sending…");
  assert.equal(review.pauseAll(true), false, "not sent twice");
  host.reply("pause_agent", result("accept-owner-response-pause-all-agents.json"));
  assert.equal(announced.at(-1), "All agents are paused.");
  review.pauseAll(false);
  assert.deepEqual(host.last("pause_agent").params, { target: { kind: "all_agents" }, paused: false });
  host.reply("pause_agent", result("accept-owner-response-pause-all-agents.json"));
  assert.equal(announced.at(-1), "All agents can work again.");
  review.pauseAll(true);
  host.error("pause_agent", "internal");
  assert.equal(review.pauseAllState()?.note, "The broker did not pause the agents: Refused by the test.");
});

test("pause all needs an approved agent: pending and removed ones do not count", () => {
  const { model, review, notice } = live();
  for (const a of RICH.agents) {
    if (a.enrollment === "approved") notice({ kind: "agent", agent: { ...a, revision: a.revision + 1, enrollment: "removed", removed_at: "2026-11-20T16:10:00.000Z", session: null } });
  }
  assert.deepEqual([...model.agents.values()].map((a) => a.enrollment).sort(), ["pending", "removed", "removed", "removed", "removed", "removed"]);
  assert.equal(review.pauseAllBlocked(), NO_APPROVED_AGENT);
  assert.equal(review.pauseAll(true), false);
});

test("a removed agent's name is followed by (removed) where a request names its agent", () => {
  const { host, model, notice } = live();
  const removed = RICH.agents.find((a) => a.enrollment === "removed");
  assert.ok(removed !== undefined);
  notice({ kind: "request", request: { ...BLOCKED, agent_id: removed.agent_id } });
  const e = entry(model, "request-22");
  assert.equal(requestTitle(model, e), "Change an event, from Codex Desktop (old key) (removed)");
  assert.equal(model.activity.at(-1)?.text, "Change an event, from Codex Desktop (old key) (removed): Blocked by a rule (rule recurring_mutation_unsupported)");
  assert.equal(requestTitle(model, entry(model, "request-17")), "Change who is invited to an event, from Claude Desktop");
  const pending = request("pending_approval", 4);
  notice({ kind: "request", request: { ...pending, agent_id: removed.agent_id } });
  host.reply("get_request_details", details({ ...pending, agent_id: removed.agent_id }));
  assert.deepEqual(cardFacts(entry(model).details!, model.names, entry(model).details!.request.status.state)[0], { term: "Who asks", values: ["Codex Desktop (old key) (removed)"] });
});

test("every command and query of the screen sends a valid owner request", async () => {
  const { host, model, review, notice } = live();
  notice({ kind: "request", request: BLOCKED });
  review.toggleProof("request-22:ruling", "proof-22-classification");
  review.toggleDetails("request-22");
  model.chooseDuration("request-17", "until_revoked");
  model.decide("request-17", "approve");
  review.pauseAll(false);
  host.refusal = { kind: "io", detail: "broken pipe" };
  review.pauseAll(true);
  await flush();
  host.refusal = null;
  review.pauseAll(true);
  assert.deepEqual(new Set(host.methods()), new Set([
    "hello", "get_snapshot", "subscribe", "get_request_details", "get_proof", "decide_request", "pause_agent",
  ]));
  assertRequestsValid(host);
});

test("an open card says why you are asked and when it expires; a closed one why you were asked, without the expiry", () => {
  const { host, model, review } = live();
  const e = entry(model, "request-17");
  assert.deepEqual(review.whyFacts(e).map((f) => f.term), ["Why you are asked", "This card expires"]);
  model.decide("request-17", "deny");
  const denied = { ...e.request, revision: e.request.revision + 1, status: { state: "denied" } };
  host.reply("decide_request", {
    commit_sequence: 1, request: denied,
    approval: {
      decision: "deny", command_id: host.last("decide_request").id, decided_at: e.request.updated_at,
      approval_digest: e.request.request_digest, scope: null, duration: null, effective_request_digest: null, grant_id: null,
    },
  });
  assert.equal(model.cardStatus(e).kind, "closed");
  const why = review.whyFacts(e);
  assert.deepEqual(why.map((f) => f.term), ["Why you were asked"]);
  assert.equal(why[0]?.values[1], "Rule: spike_no_rule_theory");
});

// ---- Resolving an outcome by hand (SR-18) ----

const UNKNOWN: OwnerError = fixture("accept-owner-response-error-unknown-method.json").error;
const DIFFERS: RequestDetails = result("accept-owner-response-get-request-details-needs-owner-applied-differs.json"); // request-31, redacted
const RESOLVED = fixture("accept-owner-response-resolve-outcome.json"); // request-34, a delete, revision 12, resolved_as_applied

// A live model with one request of `tool` in `state`, its details open and read in full.
function opened(tool: ToolName = "fabric_calendar_propose_create", reason: OwnerResolutionReason | null = "event_gone",
  state: RequestState = "needs_owner_resolution", patch: Partial<RequestDetails> = {}) {
  const s = setup();
  connect(s.host, 1, snapshot(0));
  const r: Request = { ...request(state, 4), tool };
  s.host.notice(1, { kind: "request", request: r });
  const review = new ReviewModel(s.model);
  review.toggleDetails(r.request_id);
  s.host.reply("get_request_details", { ...details(r), card: null, owner_resolution_reason: reason, ...patch });
  s.announced.length = 0;
  return { ...s, review, e: entry(s.model) };
}

const labels = (review: ReviewModel, e: ReturnType<typeof entry>) => review.resolveView(e)?.choices.map((c) => [c.resolution, c.label]);

test("resolving is offered only in open details read of the current revision, while the request needs the owner", () => {
  const s = setup();
  connect(s.host, 1, snapshot(0));
  const review = new ReviewModel(s.model);
  s.host.notice(1, { kind: "request", request: request("needs_owner_resolution", 4) });
  const e = entry(s.model);
  assert.equal(review.resolveView(e), null, "never from the list row");
  review.toggleDetails("spike-request-1");
  assert.equal(review.resolveView(e), null, "not before the details are read");
  s.host.reply("get_request_details", { ...details(request("needs_owner_resolution", 4)), card: null, owner_resolution_reason: "reads_failed" });
  const v = review.resolveView(e);
  assert.equal(v?.note, RESOLVE_NOTE);
  assert.equal(RESOLVE_NOTE, "Your answer records what you saw in the calendar. Fabric sends nothing to the calendar and does not try again. The agent gets no result for this request either way. The answer cannot be changed afterwards.");
  assert.equal(v?.only, null);
  assert.equal(v?.blocked, null);
  s.host.notice(2, { kind: "request", request: request("needs_owner_resolution", 5) });
  assert.equal(review.resolveView(e), null, "the details are of an earlier revision until read again");
  s.host.reply("get_request_details", { ...details(request("needs_owner_resolution", 5)), card: null, owner_resolution_reason: "reads_failed" });
  assert.notEqual(review.resolveView(e), null);
  review.toggleDetails("spike-request-1");
  assert.equal(review.resolveView(e), null, "not while the details are closed");
  review.toggleDetails("spike-request-1");
  for (const state of ["outcome_unknown", "resolved_as_applied", "resolved_as_absent", "reconciling"] as const) {
    const o = opened("fabric_calendar_propose_create", "event_gone", state);
    assert.equal(o.review.resolveView(o.e), null, state);
  }
});

test("the two answers are worded by tool, for all five change tools", () => {
  const words: [ToolName, string, string][] = [
    ["fabric_calendar_propose_create", "The event is in the calendar", "The event is not in the calendar"],
    ["fabric_calendar_propose_update", "The change is in the calendar", "The change is not in the calendar"],
    ["fabric_calendar_propose_invitation", "The change of who is invited is in the calendar", "It is not in the calendar"],
    ["fabric_calendar_propose_response", "The answer is in the calendar", "The answer is not in the calendar"],
    ["fabric_calendar_propose_delete", "The event is gone from the calendar", "The event is still in the calendar"],
  ];
  for (const [tool, applied, absent] of words) {
    const { review, e } = opened(tool);
    assert.deepEqual(labels(review, e), [["applied", applied], ["absent", absent]], tool);
  }
});

test("for applied_differs only the first answer is offered, with its line", () => {
  const s = setup();
  connect(s.host, 1, snapshot(0));
  const review = new ReviewModel(s.model);
  s.host.notice(1, { kind: "request", request: DIFFERS.request });
  review.toggleDetails("request-31");
  s.host.reply("get_request_details", DIFFERS);
  const e = entry(s.model, "request-31");
  assert.deepEqual(labels(review, e), [["applied", "The event is in the calendar"]]);
  assert.equal(review.resolveView(e)?.only, RESOLVE_ONLY_APPLIED);
  assert.equal(RESOLVE_ONLY_APPLIED, "The calendar made this change, so this is the only answer.");
  assert.equal(review.askResolve("request-31", "absent"), false);
  assert.equal(review.askResolve("request-31", "applied"), true);
});

test("two steps: the first asks, Go back sends nothing, Record it sends one command with the revision shown", () => {
  const { host, review, e, announced } = opened("fabric_calendar_propose_update");
  assert.equal(review.askResolve("spike-request-1", "absent"), true);
  assert.deepEqual(review.resolveView(e)?.confirming, { answer: "Your answer: The change is not in the calendar.", question: RESOLVE_QUESTION });
  assert.equal(RESOLVE_QUESTION, "Record this answer? It cannot be changed afterwards.");
  assert.equal(count(host, "resolve_outcome"), 0);
  review.cancelResolve();
  assert.equal(review.resolveView(e)?.confirming, null);
  assert.equal(review.confirmResolve(), false, "no second step without a first");
  assert.equal(count(host, "resolve_outcome"), 0);
  review.askResolve("spike-request-1", "absent");
  assert.equal(review.confirmResolve(), true);
  assert.equal(review.confirmResolve(), false, "a second press does nothing while it is in flight");
  assert.equal(count(host, "resolve_outcome"), 1);
  assert.deepEqual(host.last("resolve_outcome").params, { request_id: "spike-request-1", expected_revision: 4, resolution: "absent" });
  assert.equal(review.resolveView(e)?.blocked, "Sending…");
  assert.equal(review.askResolve("spike-request-1", "applied"), false);
  assertRequestsValid(host);
  assert.deepEqual(announced, []);
});

test("done: the answer is announced, the request reads as resolved and its details are read again", () => {
  const s = setup();
  connect(s.host, 1, snapshot(0));
  const review = new ReviewModel(s.model);
  const before: Request = { ...RESOLVED.result.request, revision: 11, status: { state: "needs_owner_resolution" } };
  s.host.notice(1, { kind: "request", request: before });
  review.toggleDetails("request-34");
  s.host.reply("get_request_details", { ...details(before), card: null, owner_resolution_reason: "event_changed" });
  const e = entry(s.model, "request-34");
  review.askResolve("request-34", "applied");
  review.confirmResolve();
  assert.deepEqual(s.host.last("resolve_outcome").params, fixture("accept-owner-request-resolve-outcome-applied.json").params);
  const reads = count(s.host, "get_request_details");
  s.host.reply("resolve_outcome", RESOLVED.result);
  assert.equal(s.announced.at(-1), "Your answer was recorded.");
  assert.equal(STATE_TEXT[e.request.status.state], "You told Fabric that this was done");
  assert.equal(STATE_TEXT.resolved_as_absent, "You told Fabric that this was not done");
  assert.equal(count(s.host, "get_request_details"), reads + 1);
  assert.equal(review.resolveView(e), null);
  assert.equal(review.resolveNote("request-34"), null);
});

test("stale_request: nothing was recorded, the details are read again, and a new first step is needed", () => {
  const { host, review, e, announced } = opened();
  review.askResolve("spike-request-1", "applied");
  review.confirmResolve();
  const reads = count(host, "get_request_details");
  host.error("resolve_outcome", "stale_request");
  const stale = "This request changed just now, so nothing was recorded. It was read again.";
  assert.equal(review.resolveNote("spike-request-1"), stale);
  assert.equal(announced.at(-1), stale);
  assert.equal(count(host, "get_request_details"), reads + 1);
  assert.equal(review.resolveView(e)?.confirming, null);
});

test("no answer, a refusal and unknown_method each say so in words; only no answer keeps the second step", async () => {
  {
    const { host, review, e } = opened();
    host.refusal = { kind: "not_connected" };
    review.askResolve("spike-request-1", "applied");
    review.confirmResolve();
    await flush();
    assert.equal(review.resolveNote("spike-request-1"),
      "It is not known whether your answer was recorded. Recording it again is safe. (the broker is not running)");
    assert.notEqual(review.resolveView(e)?.confirming, null, "the same answer may be sent again");
  }
  {
    const { host, review, e } = opened();
    review.askResolve("spike-request-1", "applied");
    review.confirmResolve();
    host.error("resolve_outcome", "internal");
    assert.equal(review.resolveNote("spike-request-1"), "The broker did not record your answer: Refused by the test.");
    assert.equal(review.resolveView(e)?.confirming, null);
  }
  {
    const { host, review, e } = opened();
    review.askResolve("spike-request-1", "absent");
    review.confirmResolve();
    host.fail("resolve_outcome", UNKNOWN);
    assert.equal(review.resolveNote("spike-request-1"), UNKNOWN_METHOD);
    assert.equal(UNKNOWN_METHOD, "The broker of this build does not know this command yet, so nothing was done.");
    assert.equal(review.resolveView(e)?.confirming, null);
  }
});

test("the details say why Fabric asked the owner, in the three states, also when the broker recorded no reason", () => {
  const why = (o: ReturnType<typeof opened>) => o.review.details(o.e)?.general.find((f) => f.term === "Why Fabric asked you")?.values;
  for (const state of ["needs_owner_resolution", "resolved_as_applied", "resolved_as_absent"] as const) {
    for (const reason of ["applied_differs", "event_changed", "event_gone", "reads_failed", "account_disconnected"] as const) {
      assert.deepEqual(why(opened("fabric_calendar_propose_create", reason, state)), [OWNER_RESOLUTION_REASON[reason]]);
    }
    assert.deepEqual(why(opened("fabric_calendar_propose_create", null, state)), ["The broker did not record why."]);
  }
  assert.equal(why(opened("fabric_calendar_propose_create", null, "outcome_unknown")), undefined);
  assert.equal(why(opened("fabric_calendar_propose_create", null, "applied")), undefined);
});

const AFTER: EventView = {
  event_id: "evt-fabric-0051", revision: "3181162000000001", calendar_id: "spike-calendar", fabric_created: true, occurrence: null,
  time: { kind: "timed", start: { date_time: "2026-11-20T10:00:00-06:00", zone: "America/Chicago" }, end: { date_time: "2026-11-20T11:30:00-06:00", zone: "America/Chicago" } },
  title: "Planning", location: null, description: null, attendees: [], organizer: null, own_response: null,
};

test("applied_differs: what was allowed beside what the calendar returned; without a kept event, a line; redacted, nothing", () => {
  const base = details(request("needs_owner_resolution", 4));
  const p = base.private;
  assert.ok(p !== null);
  const kept = opened("fabric_calendar_propose_create", "applied_differs", "needs_owner_resolution", { private: { ...p, after: AFTER } });
  const c = kept.review.details(kept.e)?.comparison;
  assert.deepEqual(c?.allowed.map((f) => f.term), ["What it wants to do", "Account", "Calendar", "Title", "Starts", "Ends", "Place", "Description"]);
  assert.deepEqual(c?.returned?.map((f) => [f.term, f.values]), [
    ["Title", ["Planning"]],
    ["Starts", ["Friday, November 20, 2026 at 10:00 AM Central Standard Time"]],
    ["Ends", ["Friday, November 20, 2026 at 11:30 AM Central Standard Time"]],
    ["Guests", ["Nobody"]],
  ]);
  assert.equal(c?.missing, null);
  const none = opened("fabric_calendar_propose_create", "applied_differs");
  assert.equal(none.review.details(none.e)?.comparison?.returned, null);
  assert.equal(none.review.details(none.e)?.comparison?.missing, RETURNED_MISSING);
  assert.equal(RETURNED_MISSING, "Fabric did not keep the event the calendar returned, so it cannot be shown here.");
  const redacted = opened("fabric_calendar_propose_create", "applied_differs", "needs_owner_resolution", { redaction: "redacted", private: null });
  assert.equal(redacted.review.details(redacted.e)?.comparison, null);
  assert.ok(redacted.review.details(redacted.e)?.general.some((f) => f.term === "Why Fabric asked you"), "the reason still shows");
  const other = opened("fabric_calendar_propose_create", "event_gone", "needs_owner_resolution", { private: { ...p, after: AFTER } });
  assert.equal(other.review.details(other.e)?.comparison, null, "only for applied_differs");
});

test("applied_differs of an update: what was allowed includes the event as it was before", () => {
  const before: EventView = { ...AFTER, title: "Standup", attendees: null, time: null };
  const action = {
    tool: "fabric_calendar_propose_update",
    arguments: {
      account_id: "spike-account", calendar_id: "spike-calendar", event: { event_id: "evt-fabric-0051", revision: "3181162000000000" },
      send_updates: "none", task: "Rename it.", changes: { title: "Planning", start: null, end: null, description: null, location: null },
    },
  } as const;
  const o = opened("fabric_calendar_propose_update", "applied_differs", "needs_owner_resolution", { private: { action, before, after: AFTER, warnings: [] } });
  const allowed = o.review.details(o.e)?.comparison?.allowed;
  assert.deepEqual(allowed?.map((f) => [f.term, f.values]), [
    ["What it wants to do", ["Change an event"]],
    ["Account", ["spike-account"]],
    ["Calendar", ["spike-calendar"]],
    ["Before: title", ["Standup"]],
    ["Event", ["evt-fabric-0051"]],
    ["New title", ["Planning"]],
  ]);
});

// ---- Releases in request details (SR-10) ----

const release = (kind: ReleaseRecord["kind"], at: string, n: number): ReleaseRecord => ({
  release_id: `release-${n}`, request_id: `request-${n}`, kind, proof_id: `proof-${n}`, grant_ids: [], released_at: at,
});

test("releases: one line per record in the order the broker sent them, each kind in its words", () => {
  const records = [
    release("calendars", "2026-11-20T16:03:00.000Z", 3),
    release("availability", "2026-11-20T16:01:00.000Z", 1),
    release("events", "2026-11-20T16:04:00.000Z", 4),
    release("effect", "2026-11-20T16:02:00.000Z", 2),
  ];
  const o = opened("fabric_calendar_propose_create", null, "applied", { releases: records });
  assert.deepEqual(o.review.details(o.e)?.releases, {
    lines: [
      "The list of calendars: released at Friday, November 20, 2026 at 10:03 AM Central Standard Time, asked for by request request-3",
      "When you are free or busy: released at Friday, November 20, 2026 at 10:01 AM Central Standard Time, asked for by request request-1",
      "The events that were read: released at Friday, November 20, 2026 at 10:04 AM Central Standard Time, asked for by request request-4",
      "How the change went: released at Friday, November 20, 2026 at 10:02 AM Central Standard Time, asked for by request request-2",
    ],
    empty: null,
    more: null,
  });
});

test("no release: said only for a read or availability in applied or reconciled; otherwise the list is not shown", () => {
  for (const tool of ["fabric_calendar_availability", "fabric_calendar_read"] as const) {
    for (const state of ["applied", "reconciled"] as const) {
      const o = opened(tool, null, state);
      assert.deepEqual(o.review.details(o.e)?.releases, { lines: [], empty: `${NO_RELEASE} ${READ_RESULT_KEPT}`, more: null }, `${tool} ${state}`);
    }
    for (const state of ["dispatching", "terminal_failure", "blocked"] as const) {
      const o = opened(tool, null, state);
      assert.equal(o.review.details(o.e)?.releases, null, `${tool} ${state}`);
    }
  }
  for (const tool of ["fabric_calendar_list", "fabric_calendar_propose_create"] as const) {
    const o = opened(tool, null, "applied");
    assert.equal(o.review.details(o.e)?.releases, null, tool);
  }
  // Another request shows the part only when a release is recorded, so NO_RELEASE alone is shown for none today.
  assert.equal(NO_RELEASE, "No release of this result is recorded.");
  assert.equal(READ_RESULT_KEPT, "Fabric keeps what a read found for the agent for at most 24 hours and deletes it once it is released.");
});

test("older releases left out add one line under the list", () => {
  const { host, model, review, notice } = live();
  const d: RequestDetails = result("accept-owner-response-get-request-details-older-entries-left-out.json");
  notice({ kind: "request", request: d.request });
  review.toggleDetails("request-25");
  host.reply("get_request_details", d);
  const releases = review.details(entry(model, "request-25"))?.releases;
  assert.deepEqual(releases?.lines, ["How the change went: released at Friday, November 20, 2026 at 10:05 AM Central Standard Time, asked for by request request-25"]);
  assert.equal(releases?.more, MORE_RELEASES);
  assert.equal(MORE_RELEASES, "Older releases are not shown.");
});

// ---- Emails about the change (P2-10) and Fabric's own reads (P2-5) in request details ----

const NOTIFIED: RequestDetails = result("accept-owner-response-get-request-details-applied-notification-unknown.json");

// The rich snapshot's request-25 with these details read in full.
function readDetails(d: RequestDetails) {
  const s = live();
  s.notice({ kind: "request", request: d.request });
  s.review.toggleDetails(d.request.request_id);
  s.host.reply("get_request_details", d);
  assertRequestsValid(s.host);
  return { ...s, parts: s.review.details(entry(s.model, d.request.request_id)) };
}

test("the fixture with three system proofs: emails not known, one line per read in the broker's order, nothing left out", () => {
  const { parts } = readDetails(NOTIFIED);
  assert.ok(parts !== null);
  assert.deepEqual(parts.general.map((f) => f.term), ["Received", "Last change", "Emails about this change", "Account", "Request digest"]);
  assert.deepEqual(parts.general[2]?.values, ["Fabric does not know whether the calendar sent the emails about this change."]);
  assert.deepEqual(parts.systemProofs, {
    lines: [
      "Fabric's own read of the account's list of calendars: the rules allowed it. "
        + "Checked by the rule checker on Friday, November 20, 2026 at 10:04 AM Central Standard Time; proof proof-25-system-1.",
      "Fabric's own read of the event, to check the request against it, in Owner (owner@example.com): the rules allowed it. "
        + "Checked by the rule checker on Friday, November 20, 2026 at 10:04 AM Central Standard Time; proof proof-25-system-2.",
      "Fabric's own read of the event, to learn whether the change was made, in Owner (owner@example.com): the rules allowed it. "
        + "Checked by the rule checker on Friday, November 20, 2026 at 10:05 AM Central Standard Time; proof proof-25-system-3.",
    ],
    more: null,
  });
  assert.equal(SYSTEM_PROOFS_HEADING, "Fabric's own reads for this request");
});

test("older system proofs left out add one line under the list", () => {
  const { parts } = readDetails(result("accept-owner-response-get-request-details-older-entries-left-out.json"));
  assert.equal(parts?.systemProofs?.lines.length, 3);
  assert.equal(parts?.systemProofs?.more, MORE_SYSTEM_PROOFS);
  assert.equal(MORE_SYSTEM_PROOFS, "Older reads are not shown.");
  // With every entry left out, the part still says so.
  const { parts: none } = readDetails({ ...NOTIFIED, system_proofs: [], more_system_proofs: true });
  assert.deepEqual(none?.systemProofs, { lines: [], more: MORE_SYSTEM_PROOFS });
});

test("each notification value is a fact of its own words; a null one adds no fact", () => {
  const words = {
    sent: "The calendar accepted the change and was asked to send the emails with it.",
    not_requested: "No email was asked for with this change.",
    unknown: "Fabric does not know whether the calendar sent the emails about this change.",
  } as const;
  for (const n of ["sent", "not_requested", "unknown"] as const) {
    const general = readDetails({ ...NOTIFIED, notification: n }).parts?.general ?? [];
    assert.deepEqual(general.find((f) => f.term === NOTIFICATION_TERM)?.values, [words[n]], n);
    assert.equal(general.findIndex((f) => f.term === NOTIFICATION_TERM) + 1, general.findIndex((f) => f.term === "Account"), `${n}: right before Account`);
  }
  const general = readDetails({ ...NOTIFIED, notification: null }).parts?.general ?? [];
  assert.deepEqual(general.map((f) => f.term), ["Received", "Last change", "Account", "Request digest"]);
  assert.equal(NOTIFICATION_TERM, "Emails about this change");
});

test("a system proof's line: each outcome and each prover kind in its words; a calendar not known is named by its id", () => {
  const s = setup();
  connect(s.host, 1, RICH);
  const base = NOTIFIED.system_proofs[0];
  assert.ok(base !== undefined);
  const line = (patch: Partial<SystemProofReport>) => systemProofLine({ ...base, ...patch }, s.model.names);
  const at = "Friday, November 20, 2026 at 10:04 AM Central Standard Time";
  const read = "Fabric's own read of the account's list of calendars";
  assert.equal(line({ outcome: "permit" }), `${read}: the rules allowed it. Checked by the rule checker on ${at}; proof proof-25-system-1.`);
  assert.equal(line({ outcome: "need_approval" }),
    `${read}: the rules did not allow it without an approval, so Fabric did not do it. Checked by the rule checker on ${at}; proof proof-25-system-1.`);
  assert.equal(line({ outcome: "block" }), `${read}: the rules did not allow it, so Fabric did not do it. Checked by the rule checker on ${at}; proof proof-25-system-1.`);
  assert.equal(line({ outcome: "undecided" }),
    `${read}: the rule checker did not decide, so Fabric did not do it. Checked by the rule checker on ${at}; proof proof-25-system-1.`);
  assert.equal(line({ prover_kind: "synthetic" }),
    `${read}: the rules allowed it. Checked by a test build's stand-in for the rule checker on ${at}; proof proof-25-system-1.`);
  assert.equal(line({ action: { kind: "refresh", account_id: "acct-9", calendar_id: "cal-gone", event_id: null } }),
    `Fabric's own read of the event, to check the request against it, in cal-gone: the rules allowed it. Checked by the rule checker on ${at}; proof proof-25-system-1.`);
});

test("a details record with no system proof shows no such part, and no word of these parts names Google", () => {
  assert.equal(readDetails({ ...NOTIFIED, system_proofs: [], more_system_proofs: false }).parts?.systemProofs, null);
  const words = [
    NOTIFICATION_TERM, SYSTEM_PROOFS_HEADING, MORE_SYSTEM_PROOFS, ...Object.values(SYSTEM_PROOF_OUTCOME), ...Object.values(SYSTEM_PROOF_PROVER),
    ...Object.values(NOTIFICATION_TEXT), ...Object.values(SYSTEM_ACTION_TEXT),
    ...(readDetails(NOTIFIED).parts?.systemProofs?.lines ?? []),
  ];
  for (const w of words) assert.doesNotMatch(w, /google/i, w);
});

// ---- The event the broker sent: "Now" while the request waits, "Before" where its change is or may be
// in the calendar, "As Fabric saw it" in every other state ----

const RENAME = {
  tool: "fabric_calendar_propose_update",
  arguments: {
    account_id: "spike-account", calendar_id: "spike-calendar", event: { event_id: "evt-fabric-0051", revision: "3181162000000000" },
    send_updates: "none", task: "Rename it.", changes: { title: "Planning", start: null, end: null, description: null, location: null },
  },
} as const;

// The states by the words for the event, written out here so that the test does not repeat the table.
const NOW_STATES: readonly RequestState[] = ["pending_approval"];
const BEFORE_STATES: readonly RequestState[] = [
  "dispatching", "applied", "reconciled", "outcome_unknown", "reconciling", "needs_owner_resolution", "resolved_as_applied",
];
const SEEN_STATES: readonly RequestState[] = [
  "received", "validating", "proving_classification", "allowed", "blocked", "undecided", "approved", "denied", "expired", "cancelled",
  "stale", "proving_fresh_permit", "queued", "retry_wait", "terminal_failure", "absence_confirmed", "resolved_as_absent", "completed",
];

test("the three lists of states hold every state once", () => {
  const all = [...NOW_STATES, ...BEFORE_STATES, ...SEEN_STATES];
  assert.equal(new Set(all).size, all.length);
  assert.deepEqual([...all].sort(), [...REQUEST_STATES].sort());
});

test("the event says Now while pending, Before where the change is or may be in the calendar, and As Fabric saw it otherwise, on the closed card and in the details", () => {
  const before: EventView = { ...AFTER, title: "Standup", attendees: [], time: null };
  const withBefore = (r: Request, card: boolean): RequestDetails => {
    const d = details(r);
    return { ...d, card: card ? d.card : null, private: { action: RENAME, before, after: null, warnings: [] } };
  };
  const terms = (facts: readonly { term: string }[] | undefined) =>
    facts?.map((f) => f.term).filter((t) => /^(Now|Before|As Fabric saw it): title$|^Guests (now|before|as Fabric saw them)$/.test(t));
  const pending = { ...request("pending_approval", 4), tool: "fabric_calendar_propose_update" } as const;
  const s = setup();
  connect(s.host, 1, snapshot(0));
  assert.deepEqual(terms(cardFacts(withBefore(pending, true), s.model.names, pending.status.state)), ["Now: title", "Guests now"]);
  const expected: [readonly RequestState[], string[]][] = [
    [BEFORE_STATES, ["Before: title", "Guests before"]],
    [SEEN_STATES, ["As Fabric saw it: title", "Guests as Fabric saw them"]],
  ];
  for (const [states, words] of expected) {
    for (const state of states) {
      const r: Request = { ...request(state, 5), tool: "fabric_calendar_propose_update" };
      assert.deepEqual(terms(cardFacts(withBefore(r, true), s.model.names, state)), words, `closed card, ${state}`);
      const o = opened("fabric_calendar_propose_update", null, state, { private: { action: RENAME, before, after: null, warnings: [] } });
      assert.deepEqual(terms(o.review.details(o.e)?.asked), words, `details, ${state}`);
    }
  }
});

test("a closed card words the event by the request's state now, though its details were read while it waited", () => {
  const before: EventView = { ...AFTER, title: "Standup", attendees: [], time: null };
  const s = setup();
  connect(s.host, 1, snapshot(0));
  const review = new ReviewModel(s.model);
  const titles = (id: string) => review.cardFacts(entry(s.model, id)).map((f) => f.term).filter((t) => /: title$|^Guests (now|before|as)/.test(t));
  let sequence = 0;
  const decide = (id: string, state: RequestState) => {
    const pending: Request = { ...request("pending_approval", 4, undefined, id), tool: "fabric_calendar_propose_update" };
    s.host.notice(++sequence, { kind: "request", request: pending });
    s.host.reply("get_request_details", { ...details(pending), private: { action: RENAME, before, after: null, warnings: [] } });
    assert.deepEqual(titles(id), ["Now: title", "Guests now"], `${id} while it waits`);
    const read = count(s.host, "get_request_details");
    s.host.notice(++sequence, { kind: "request", request: { ...request(state, 5, undefined, id), tool: "fabric_calendar_propose_update" } });
    assert.equal(count(s.host, "get_request_details"), read, `${id}: not read again while its details are closed`);
    assert.equal(entry(s.model, id).details?.request.status.state, "pending_approval");
  };
  decide("spike-request-1", "denied");
  assert.deepEqual(titles("spike-request-1"), ["As Fabric saw it: title", "Guests as Fabric saw them"]);
  assert.equal(review.cardFacts(entry(s.model, "spike-request-1")).some((f) => f.term.startsWith("Now:")), false);
  decide("spike-request-2", "applied");
  assert.deepEqual(titles("spike-request-2"), ["Before: title", "Guests before"]);
});

test("an event with every field, as Fabric saw it, in a blocked request", () => {
  const before: EventView = {
    ...AFTER, title: "Standup", location: "Room 4", description: "Weekly.",
    attendees: [{ email: "owner@example.com", response: "accepted" }],
  };
  const s = setup();
  connect(s.host, 1, snapshot(0));
  const d = details({ ...request("blocked", 4), tool: "fabric_calendar_propose_update" });
  const facts = cardFacts({ ...d, private: { action: RENAME, before, after: null, warnings: [] } }, s.model.names, d.request.status.state);
  assert.deepEqual(facts.map((f) => f.term).filter((t) => t.startsWith("As Fabric saw it") || t.startsWith("Guests as")), [
    "As Fabric saw it: title", "As Fabric saw it: starts", "As Fabric saw it: ends", "As Fabric saw it: place",
    "As Fabric saw it: description", "Guests as Fabric saw them",
  ]);
});

test("an event the broker did not send: as it is now while pending, as it was before the change where the change is or may be in the calendar, as Fabric saw it otherwise", () => {
  const s = setup();
  connect(s.host, 1, snapshot(0));
  const missing = (state: RequestState) => {
    const d = details({ ...request(state, 4), tool: "fabric_calendar_propose_update" });
    const f = cardFacts({ ...d, private: { action: RENAME, before: null, after: null, warnings: [] } }, s.model.names, state);
    return f.filter((x) => x.term.startsWith("The event as")).map((x) => [x.term, x.values]);
  };
  const sentence = ["The broker did not send it. Only the event's id is shown."];
  assert.deepEqual(missing("pending_approval"), [["The event as it is now", sentence]]);
  for (const state of BEFORE_STATES) assert.deepEqual(missing(state), [["The event as it was before the change", sentence]], state);
  for (const state of SEEN_STATES) assert.deepEqual(missing(state), [["The event as Fabric saw it", sentence]], state);
});

test("an approved calendar list's decision names every selected calendar, by its duration; a denial shows no scope", () => {
  const s = setup();
  connect(s.host, 1, snapshot(0));
  const approval = APPLIED.approval;
  assert.ok(approval !== null && approval.decision === "approve");
  const listed = (kind: "one_request" | "session" | "until_revoked") =>
    approvalFacts({ ...approval, scope: { ...approval.scope, calendars: [] }, duration: { kind } }, s.model.names, new Map())
      .find((f) => f.term === "Approved: calendars")?.values;
  assert.deepEqual(listed("one_request"), ["Every calendar you have selected"]);
  assert.deepEqual(listed("session"), ["Every calendar you have selected, also those you select later"]);
  assert.deepEqual(listed("until_revoked"), ["Every calendar you have selected, also those you select later"]);
  const denied = approvalFacts({
    decision: "deny", command_id: approval.command_id, decided_at: approval.decided_at, approval_digest: approval.approval_digest,
    scope: null, duration: null, effective_request_digest: null, grant_id: null,
  }, s.model.names, new Map());
  assert.equal(denied.some((f) => f.term.startsWith("Approved:")), false);
});
