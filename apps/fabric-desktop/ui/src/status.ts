// What needs the owner now, and the facts of the Status screen, in words. Pure: no DOM.
import type { Calendar } from "../../../../contracts/desktop/v1/typescript/src/contract.ts";
import type { Model } from "./model.ts";
import {
  ACCESS_TEXT, ACCOUNT_TEXT, AGENT_CHANNEL_PROBLEM, AGENT_CHANNEL_TEXT, CHANNEL_DOWN, PROVER_TEXT, STORE_PROBLEM, STORE_TEXT, accessLine, bannerText,
  PROVER_STARTING_TEXT, formatTimeOfDay, proverProblemText, proverUnavailableText,
} from "./text.ts";

export interface AttentionItem {
  readonly key: string;
  readonly kind: "problem" | "notice";
  readonly title: string;
  readonly text: string;
  readonly detail: string | null;
  readonly action: "restart" | "retry" | "review" | "resolve" | "agents" | "accounts" | null;
  readonly target?: string; // the account an "accounts" link focuses
}

// The link of each item that goes to a screen.
export const ATTENTION_LINK = {
  review: "Review the waiting requests",
  resolve: "Go to the first such request",
  agents: "Go to Agents",
  accounts: "Go to Accounts and calendars",
} as const;

const ACCOUNT_NEEDS_OWNER = new Set(["reauthentication_required", "consent_denied", "partial_grant", "account_mismatch", "cancelled"]);
const NOT_KNOWN = "Not known while the broker's current state has not been read";

// Health is what the broker of this run said; it is not shown for an earlier run.
export function currentHealth(m: Model) {
  return m.connection?.name === "connected" && m.healthRun === m.run ? m.health : null;
}

// In this order: the broker, the sync, the store, the rule checker, the agent channel, the accounts, waiting requests,
// requests the owner must check in the calendar, pending agents whose code waits to be compared.
export function attention(m: Model): AttentionItem[] {
  const items: AttentionItem[] = [];
  const state = m.connection;
  const banner = bannerText(state);
  if (banner !== null && state !== null && state.name !== "connected") {
    items.push({
      key: "broker", kind: "problem", title: banner.title, text: banner.text, detail: `Details: ${state.detail}`,
      action: state.name === "disconnected" ? "restart" : null,
    });
  }
  const f = m.syncFailure;
  if (m.phase === "failed" && f !== null) {
    items.push(f.error?.code === "store_unavailable"
      ? {
        key: "sync", kind: "problem", title: STORE_PROBLEM[f.error.detail.reason],
        text: `${f.text} Nothing is read or written until the store opens.`, detail: null, action: "retry",
      }
      : { key: "sync", kind: "problem", title: "The current state could not be read from the broker.", text: f.text, detail: null, action: "retry" });
  }
  const health = currentHealth(m);
  if (health !== null && health.store !== "ready") {
    items.push({
      key: "store", kind: "problem", title: STORE_PROBLEM[health.store], text: "Nothing is read or written until the store opens.",
      detail: null, action: null,
    });
  }
  if (health?.prover === "unavailable") {
    items.push({
      key: "prover", kind: "notice", title: "The rule checker is not running.",
      text: proverUnavailableText(health.prover_problem),
      detail: null, action: null,
    });
  } else if (health?.prover === "starting") {
    items.push({
      key: "prover", kind: "notice", title: "The rule checker is starting.", text: PROVER_STARTING_TEXT, detail: null, action: null,
    });
  }
  // Only with a named cause: without one the channel is not available in this run at all (SR-15).
  if (health?.agent_channel === "not_listening" && health.agent_channel_problem !== null) {
    items.push({
      key: "channel", kind: "problem", title: CHANNEL_DOWN, text: AGENT_CHANNEL_PROBLEM[health.agent_channel_problem], detail: null, action: null,
    });
  }
  for (const a of m.accounts.values()) {
    const waiting = a.state === "awaiting_consent";
    if (!waiting && !ACCOUNT_NEEDS_OWNER.has(a.state)) continue;
    items.push({
      key: `account-${a.account_id}`, kind: waiting ? "notice" : "problem", title: `${a.email ?? "An account"}: ${ACCOUNT_TEXT[a.state]}.`,
      text: "", detail: a.email === null ? `Account ${a.account_id}` : null, action: "accounts", target: a.account_id,
    });
  }
  let waiting = 0;
  for (const e of m.requests.values()) if (e.available && e.request.status.state === "pending_approval") waiting += 1;
  if (waiting > 0) {
    items.push({
      key: "waiting", kind: "notice",
      title: waiting === 1 ? "1 request waits for your decision." : `${waiting} requests wait for your decision.`,
      text: "", detail: null, action: "review",
    });
  }
  let resolve = 0;
  for (const e of m.requests.values()) if (e.available && e.request.status.state === "needs_owner_resolution") resolve += 1;
  if (resolve > 0) {
    items.push({
      key: "resolve", kind: "notice",
      title: resolve === 1 ? "1 request needs you to check the calendar." : `${resolve} requests need you to check the calendar.`,
      text: "", detail: null, action: "resolve",
    });
  }
  let codes = 0;
  for (const a of m.agents.values()) if (a.enrollment === "pending" && a.pairing_code !== null) codes += 1;
  if (codes > 0) {
    items.push({
      key: "codes", kind: "notice",
      title: codes === 1 ? "1 agent waits for you to compare its code." : `${codes} agents wait for you to compare their codes.`,
      text: "", detail: null, action: "agents",
    });
  }
  return items;
}

// The connection in words, for the Status screen.
export function connectionText(m: Model): string {
  const state = m.connection;
  if (state === null) return "Connecting to the broker…";
  if (state.name !== "connected") return state.name === "disconnected" ? "Stopped" : "Not started";
  if (m.phase === "live") return "Running and up to date";
  if (m.phase === "failed") return "Running, but the current state could not be read";
  return "Running; reading the current state…";
}

export function brokerText(m: Model): string {
  return m.broker === null ? "Not known yet" : `${m.broker.broker.name}, build ${m.broker.broker.build}`;
}

export function lastCheckText(m: Model): string {
  return m.lastCheck === null ? "None yet" : `Answered in ${m.lastCheck.ms} ms, at ${formatTimeOfDay(m.lastCheck.at, m.zone)}`;
}

// The header's build line. It claims nothing about what the broker can do.
export function buildLine(m: Model): string {
  return m.broker === null ? "Development build." : `Development build. Broker: ${brokerText(m)}.`;
}

// The header's practice line is shown only in a practice run, which the broker says by this capability
// of its `hello` answer. The build string is never read for it.
export const PRACTICE_CAPABILITY = "practice_calendar";

export function practiceLineShown(m: Model): boolean {
  return m.broker !== null && m.broker.capabilities.includes(PRACTICE_CAPABILITY);
}

// The broker lists this capability exactly in a run set up for Google; the page offers a sign-in
// and the other controls that ask Google only then.
export const GOOGLE_CAPABILITY = "google_calendar";

export function googleAttached(m: Model): boolean {
  return m.broker !== null && m.broker.capabilities.includes(GOOGLE_CAPABILITY);
}

// Whether a list of an account's calendars can start in this run. The broker lists calendars only
// with a proof of the rule checker: "now" while it is ready; "soon" while it starts, or failed and is
// started again, when a kept list starts by itself; "next_start" otherwise. Null while the health is not known.
export type Listing = "now" | "soon" | "next_start";

export function listing(m: Model): Listing | null {
  const h = currentHealth(m);
  if (h === null) return null;
  if (h.prover === "ready") return "now";
  if (h.prover === "starting" || h.prover_problem === "failed_will_retry") return "soon";
  return "next_start";
}

export function storeText(m: Model): string {
  const h = currentHealth(m);
  return h === null ? NOT_KNOWN : STORE_TEXT[h.store];
}

export function proverText(m: Model): string {
  const h = currentHealth(m);
  return h === null ? NOT_KNOWN : PROVER_TEXT[h.prover];
}

// Whether programs of agents can connect, for the Status screen's part "Agents' programs".
export function channelText(m: Model): string {
  const h = currentHealth(m);
  return h === null ? NOT_KNOWN : AGENT_CHANNEL_TEXT[h.agent_channel];
}

// Why the agent channel is not listening, when the broker names a cause; null otherwise.
export function channelCauseText(m: Model): string | null {
  const p = currentHealth(m)?.agent_channel_problem ?? null;
  return p === null ? null : AGENT_CHANNEL_PROBLEM[p];
}

// Why the rule checker is not running, for the Status screen; null while it is not "unavailable".
export function proverCauseText(m: Model): string | null {
  const h = currentHealth(m);
  return h === null || h.prover !== "unavailable" ? null : proverProblemText(h.prover_problem);
}

// One calendar of an account on the Status screen.
export function calendarLine(c: Calendar): string {
  const parts = [`${c.name}: ${ACCESS_TEXT[c.access]}`];
  if (c.selected) parts.push("agents may use it");
  if (c.agent_drafts) parts.push("this is the Agent Drafts calendar");
  const line = accessLine(c.access);
  return line === null ? parts.join("; ") : `${parts.join("; ")}. ${line}`;
}
