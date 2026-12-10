#!/usr/bin/env node
// A development tool, not shipped: a stand-in for the broker that speaks the owner channel of
// `fabric-desktop/1` on stdin and stdout by replaying the contract's fixtures, so the page can be
// looked at with what the real broker cannot show yet (it has no rule prover): a blocked request
// with its proof, a request carried out, a failure, requests that no proof decided with the reason
// the broker recorded, requests handed to the owner to resolve with each reason and one resolved,
// releases of a result with older ones left out, a calendar list that completed, an account that
// needs a new sign-in, several agents with the text for a program, a custom profile, the causes
// of a rule checker that is not running, Google accounts in further states with what the broker
// knows about each connection, an account not connected through Google, and the agent channel not
// listening with and without a cause. It is for looking at the page only, never evidence for a
// gate.
//
// No fixture proposes a duration longer than one request. So that a card with three durations can
// be looked at, one more pending request is made here from the create fixture: its card proposes
// "until_revoked". Its agent has no live session in the snapshot, so the session choice is there
// and cannot be taken. Three more are made here. The resolved applied_differs fixture becomes a
// request still waiting for the owner, so that its full details show what was allowed beside what
// the calendar returned. No fixture has the card of a calendar list, so two pending lists are made
// from the received notice and the list record, one proposing "until_revoked", one "one_request";
// their agent has no live session either.
//
// Two permissions are announced that no notice fixture has. Both are made here from the grant
// record that ended with result_expired, each as a read's one-request permission (the tools and
// scope of a read, a one-request term) under an id of its own: one ended with result_expired as the
// record has it, so that the end of a permission whose held result was deleted can be looked at,
// and one still in force, so that how long such a permission lasts can be looked at.
//
// The snapshot's two accounts stay as they are. So that the screens for Google can be looked at,
// four more accounts are announced, three of them made here from fixtures of other accounts under
// ids (and addresses) of their own, since no fixture has them: acct-3 in partial_grant with its
// missing permission, both notices as the fixtures have them; acct-4 waiting for a sign-in with no
// address, the account of the connect_google answer, with a provider account made here because no
// fixture has one in that state (no problem recorded, revocation not_requested); acct-5
// disconnected, the account of the disconnect_google answer, with the revoked provider account; and
// acct-6, the account of the writer_without_private_access notice with no provider account: an
// account not connected through Google, such as a test build's own, which also shows a calendar of
// that access.
//
// It answers hello and get_snapshot with the rich fixtures, get_request_details and get_proof with
// the fixture whose id matches (otherwise not_found), get_agent_configuration with the text for the
// agent the text names and with no text for any other, refresh_calendars for an account connected
// through Google whose state, as announced so far, is connected with the result of its fixture (a
// list that changes nothing sends no notice, so none follows), and every other command, as well as
// refresh_calendars for any other account, with `internal`: it changes nothing. The five undecided
// fixtures share one request id, as do the two with releases; here each gets its own, from its file
// name. The first subscribe of the process is followed by notices built from the fixtures, 300
// milliseconds apart: first the four accounts, each account before its provider account, then
// eighteen requests and the four made here, three grant changes and the two permissions made here;
// four seconds later the prover becoming unavailable with no cause named, and then, six seconds
// apart, each cause the broker can name, the wrong rules last, the agent channel not listening with
// a cause named (the path too long), and last without one. A health change carries the whole
// health: with the channel's two the prover is ready again, as their fixtures say. A later
// subscribe, as after the page reads the snapshot again, is followed at once by every notice written
// so far, each with its sequence, so that the page holds the same state again. Every frame is judged
// by the contract's checker before it is written; a frame the checker does not accept is not
// written, and one line about it goes to stderr. stdout carries frames only.
//
// It plays a run set up for Google, so its hello lists the capability google_calendar beside the
// fixture's (none), unless FABRIC_REPLAY_GOOGLE is "0". replay-broker-without-google.ts sets that,
// for a run that is not set up for Google.
//
// It ignores the environment serve.ts passes for the real broker and writes nothing to disk. End
// of input ends it.
//
//   node harness/serve.ts --broker harness/replay-broker.ts --port 4319
//   node harness/serve.ts --broker harness/replay-broker-without-google.ts --port 4319
import { readdirSync, readFileSync } from "node:fs";
import { createInterface } from "node:readline";
import { CAPABILITY_GOOGLE_CALENDAR } from "../../../contracts/desktop/v1/typescript/src/contract.ts";
import { CONTRACT_ROOT, judge, loadContract } from "../../../contracts/desktop/v1/typescript/src/judge.ts";

const PROTOCOL = "fabric-desktop/1";
const ENTRY = "owner-channel.schema.json#/$defs/";
const DIR = `${CONTRACT_ROOT}fixtures/messages/`;
const contract = loadContract();
const encoder = new TextEncoder();

// The `value` of a message fixture (null for a fixture written as text or bytes).
const value = (name: string): any => JSON.parse(readFileSync(DIR + name, "utf8")).value ?? null;
// The values of the fixtures whose names start with `prefix`, but not with one of `except`.
const valuesOf = (prefix: string, except: string[] = []): any[] =>
  readdirSync(DIR).filter((f) => f.startsWith(prefix) && !except.some((e) => f.startsWith(e)) && f.endsWith(".json"))
    .map(value).filter((v) => v !== null);

const HELLO_FIXTURE = value("accept-owner-response-hello.json").result;
const HELLO = process.env.FABRIC_REPLAY_GOOGLE === "0" ? HELLO_FIXTURE
  : { ...HELLO_FIXTURE, capabilities: [...HELLO_FIXTURE.capabilities, CAPABILITY_GOOGLE_CALENDAR] };
const SNAPSHOT = value("accept-owner-response-get-snapshot-rich.json").result;
const DETAILS_PREFIX = "accept-owner-response-get-request-details-";
// The details fixture `name`, its request id followed by `suffix`, for fixtures that share an id. A
// release the request asked for itself names the new id too; one asked for by another stays.
const ownId = (name: string, suffix: string): any => {
  const d = value(`${DETAILS_PREFIX}${name}.json`).result;
  const old = d.request.request_id;
  const own = `${old}-${suffix}`;
  return {
    ...d, request: { ...d.request, request_id: own },
    releases: d.releases.map((r: any) => (r.request_id === old ? { ...r, request_id: own } : r)),
  };
};
// The undecided requests, one per recorded reason, each with an id of its own.
const UNDECIDED_PREFIX = `${DETAILS_PREFIX}undecided-`;
const UNDECIDED: any[] = ["prover-unavailable", "out-of-time", "failed", "provider-unreachable", "reason-unknown"].map(
  (name) => ownId(`undecided-${name}`, name),
);
// The two applied creates with a release, the second with older releases left out.
const RELEASED_NAMES = ["applied-notification-unknown", "older-entries-left-out"];
const RELEASED: any[] = RELEASED_NAMES.map((name) => ownId(name, name));
// The requests handed to the owner to resolve, one per reason.
const NEEDS_OWNER: any[] = ["account-disconnected", "applied-differs", "event-changed", "event-gone", "reads-failed"].map(
  (name) => value(`${DETAILS_PREFIX}needs-owner-${name}.json`).result,
);
// The create fixture as a pending request whose card proposes "until_revoked", with only what a
// pending request has: no approval, authorization, attempt, event or notification, and the one
// proof that led to its card.
const LONGER: any = (() => {
  const d = value("accept-owner-response-get-request-details-applied-create.json").result;
  return {
    ...d,
    request: {
      ...d.request, request_id: "request-25-until-revoked",
      status: { state: "pending_approval", approval_expires_at: d.card.expires_at },
    },
    card: { ...d.card, proposed_duration: { kind: "until_revoked" } },
    approval: null, proof_ids: [d.card.insufficiency.proof_id], authorization: null, attempts: [], provider_event: null,
    notification: null,
  };
})();
// The resolved applied_differs fixture as it was before the owner resolved it: only the state, the
// revision and the time change, since the reason and the event Google returned are there already.
const UNRESOLVED: any = (() => {
  const d = value(`${DETAILS_PREFIX}resolved-applied-differs.json`).result;
  const last = d.attempts[d.attempts.length - 1];
  return {
    ...d,
    request: {
      ...d.request, request_id: "request-35-unresolved", revision: d.request.revision - 1,
      updated_at: last.finished_at, status: { state: "needs_owner_resolution" },
    },
  };
})();
// A pending calendar list with a card, which no fixture has: the request of the received notice
// waiting for the owner, the action of the list record, and a card whose scope names no calendar,
// with the create card's rule, that proposes "until_revoked". A second one proposes "one_request".
const LISTS: any[] = (() => {
  const r = value("accept-owner-notice-request-received.json").change.request;
  const expires_at = new Date(Date.parse(r.received_at) + 24 * 3600 * 1000).toISOString();
  const insufficiency = {
    rule: LONGER.card.insufficiency.rule, proof_id: "proof-27-classification",
    explanation: "Listing calendars asks when the permission given at the agent's approval was taken back.",
  };
  const scope = { calendars: [], window: null, fields: null, recipients: null, send_updates: null };
  return ["until_revoked", "one_request"].map((kind) => ({
    ...LONGER,
    request: { ...r, request_id: `request-27-${kind.replace("_", "-")}`, status: { state: "pending_approval", approval_expires_at: expires_at } },
    private: { action: value("accept-record-action-calendar-list.json"), before: null, after: null, warnings: [] },
    card: { scope, proposed_duration: { kind }, insufficiency, expires_at },
    proof_ids: [insufficiency.proof_id],
  }));
})();
const DETAILS: any[] = [
  ...valuesOf(DETAILS_PREFIX, [UNDECIDED_PREFIX, ...RELEASED_NAMES.map((n) => DETAILS_PREFIX + n)]).map((v) => v.result),
  ...UNDECIDED, ...RELEASED, LONGER, UNRESOLVED, ...LISTS,
];
const PROOFS: any[] = valuesOf("accept-owner-response-get-proof-").map((v) => v.result);
// The text for the agent the request fixture names, the one the text names; every other agent gets none.
const CONFIGURED_AGENT: string = value("accept-owner-request-get-agent-configuration.json").params.agent_id;
const CONFIGURATION = value("accept-owner-response-get-agent-configuration.json").result;
const NO_CONFIGURATION = value("accept-owner-response-get-agent-configuration-unavailable.json").result;

// The accounts announced after the first subscribe, each before its provider account. The third
// comes from the fixtures as it is. The fourth, waiting for a sign-in with no address yet, is the
// account of the connect_google answer under an id of its own; no fixture has its provider account,
// so it is made here with no problem recorded. The fifth, disconnected, is the account of the
// disconnect_google answer under an id and an address of its own, with the provider account of the
// revoked notice under that id. The sixth is the account of the writer_without_private_access
// notice under an id and an address of its own, with no provider account: not connected through
// Google.
const ACCOUNT_CHANGES: object[] = (() => {
  const partial = value("accept-owner-notice-account-partial-grant.json").change;
  const missingScope = value("accept-owner-notice-provider-account-missing-scope.json").change;
  const waiting = { ...value("accept-owner-response-connect-google.json").result.account, account_id: "acct-4" };
  const waitingProvider = {
    account_id: "acct-4", last_connect_problem: null, last_list_problem: null, missing_scope: null,
    refresh_token_ends_at: null, revocation: "not_requested",
  };
  const disconnected = {
    ...value("accept-owner-response-disconnect-google.json").result.account,
    account_id: "acct-5", email: "owner.former@example.org",
  };
  const revoked = value("accept-owner-notice-provider-account-revoked.json").change.provider_account;
  const builtIn = {
    ...value("accept-owner-notice-account-writer-without-private-access.json").change.account,
    account_id: "acct-6", email: "built.in@example.com",
  };
  return [
    partial, missingScope,
    { kind: "account", account: waiting }, { kind: "provider_account", provider_account: waitingProvider },
    { kind: "account", account: disconnected },
    { kind: "provider_account", provider_account: { ...revoked, account_id: "acct-5" } },
    { kind: "account", account: builtIn },
  ];
})();

// Two read's one-request permissions made from the grant record that ended with result_expired: one
// ended as the record has it, one in force.
const GRANT_CHANGES: object[] = (() => {
  const expired = value("accept-record-grant-ended-result-expired.json");
  const read = {
    ...expired, tools: ["fabric_calendar_read"],
    scope: { ...expired.scope, recipients: null, send_updates: null, fields: ["time", "title"] },
    term: SNAPSHOT.grants.find((g: any) => g.term.kind === "one_request").term,
  };
  return [
    { kind: "grant", grant: { ...read, grant_id: "grant-6-result-expired" } },
    { kind: "grant", grant: { ...read, grant_id: "grant-6-read-one-request", revision: 1, ended: null } },
  ];
})();

// The changes announced after the first subscribe, in order; the health changes come later.
const CHANGES: object[] = [
  ...ACCOUNT_CHANGES,
  ...["blocked", "applied-create", "terminal-failure", "full-invitation"].map((name) => ({
    kind: "request",
    request: value(`accept-owner-response-get-request-details-${name}.json`).result.request,
  })),
  ...UNDECIDED.map((d) => ({ kind: "request", request: d.request })),
  ...[LONGER, ...NEEDS_OWNER, UNRESOLVED, ...RELEASED].map((d) => ({ kind: "request", request: d.request })),
  { kind: "request", request: value(`${DETAILS_PREFIX}resolved-applied-differs.json`).result.request },
  ...LISTS.map((d) => ({ kind: "request", request: d.request })),
  value("accept-owner-notice-request-completed.json").change,
  ...["grant-created", "grant-ended-consumed", "grant-ended-session-idle-timeout"].map(
    (name) => value(`accept-owner-notice-${name}.json`).change,
  ),
  ...GRANT_CHANGES,
];
// The prover unavailable with no cause named, then each cause, the wrong rules last; then the agent
// channel not listening with a cause named, and without one. A health change carries the whole
// health, so with the channel's two the prover is ready again, as those fixtures say.
const LATE_CHANGES: object[] = [
  ...["unavailable", "not-configured", "failed-will-retry", "failed", "wrong-rules"].map(
    (name) => value(`accept-owner-notice-health-prover-${name}.json`).change,
  ),
  ...["path-too-long", "not-listening"].map((name) => value(`accept-owner-notice-health-agent-channel-${name}.json`).change),
];
// The answer to refresh_calendars for a connected account: only the commit; a list that changes
// nothing sends no notice, so none follows.
const REFRESHED = value("accept-owner-response-refresh-calendars.json").result;

// Writes the frame if the checker accepts it, and says whether it did.
function write(entry: "owner_response" | "owner_notice", frame: object): boolean {
  const line = JSON.stringify(frame);
  const verdict = judge(contract, ENTRY + entry, encoder.encode(line));
  if (verdict.verdict !== "accept") {
    console.error(`replay-broker: not written, the checker rejects this ${entry} (${verdict.layer}, ${verdict.error}): ${line.slice(0, 200)}`);
    return false;
  }
  process.stdout.write(`${line}\n`);
  return true;
}

const respond = (id: string, method: string, result: unknown): void => {
  write("owner_response", { protocol: PROTOCOL, id, method, result });
};

const fail = (id: string, method: string, code: "not_found" | "internal", message: string): void => {
  write("owner_response", {
    protocol: PROTOCOL, id, method,
    error: {
      code, message, retryable: false, recovery: code === "not_found" ? "none" : "report_problem",
      correlation_id: null, detail: null,
    },
  });
};

let sequence: number = SNAPSHOT.cursor;
let subscribed = false;
// Every notice written so far, in order, with its sequence: written again after a later subscribe.
const written: { sequence: number; change: any }[] = [];
const timers = new Set<NodeJS.Timeout>();
// The state of each account and which have a provider account, as announced so far: the snapshot's,
// then the notices written. Only refresh_calendars reads them.
const accountStates = new Map<string, string>(SNAPSHOT.accounts.map((a: any) => [a.account_id, a.state]));
const throughGoogle = new Set<string>(SNAPSHOT.provider_accounts.map((p: any) => p.account_id));

function later(ms: number, change: any): void {
  const t = setTimeout(() => {
    timers.delete(t);
    sequence += 1;
    if (write("owner_notice", { protocol: PROTOCOL, sequence, change })) {
      written.push({ sequence, change });
      if (change.kind === "account") accountStates.set(change.account.account_id, change.account.state);
      if (change.kind === "provider_account") throughGoogle.add(change.provider_account.account_id);
    }
  }, ms);
  timers.add(t);
}

function startNotices(): void {
  CHANGES.forEach((change, i) => later(300 * (i + 1), change));
  LATE_CHANGES.forEach((change, i) => later(300 * CHANGES.length + 4000 + 6000 * i, change));
}

function handle(frame: any): void {
  const { id, method } = frame;
  const params = frame.params ?? {};
  switch (method) {
    case "hello":
      return respond(id, method, HELLO);
    case "get_snapshot":
      return respond(id, method, SNAPSHOT);
    case "subscribe":
      respond(id, method, { cursor: params.cursor });
      if (!subscribed) {
        subscribed = true;
        startNotices();
      } else {
        for (const n of written) write("owner_notice", { protocol: PROTOCOL, sequence: n.sequence, change: n.change });
      }
      return;
    case "get_request_details": {
      const matches = DETAILS.filter((d) => d.request.request_id === params.request_id);
      const found = matches.find((d) => d.redaction === params.redaction) ?? matches[0];
      return found !== undefined ? respond(id, method, found)
        : fail(id, method, "not_found", `There is no request ${params.request_id} among the fixtures.`);
    }
    case "get_agent_configuration": {
      return respond(id, method, params.agent_id === CONFIGURED_AGENT ? CONFIGURATION : NO_CONFIGURATION);
    }
    case "get_proof": {
      const found = PROOFS.find((p) => p.proof_id === params.proof_id);
      return found !== undefined ? respond(id, method, found)
        : fail(id, method, "not_found", `There is no proof ${params.proof_id} among the fixtures.`);
    }
    case "refresh_calendars":
      // Answered only for an account connected through Google whose state is connected; otherwise
      // refused like every other command.
      if (accountStates.get(params.account_id) === "connected" && throughGoogle.has(params.account_id)) {
        return respond(id, method, REFRESHED);
      }
      return fail(id, method, "internal", "The replay stand-in changes nothing.");
    default:
      return fail(id, method, "internal", "The replay stand-in changes nothing.");
  }
}

const input = createInterface({ input: process.stdin });
input.on("line", (line) => {
  let frame: any;
  try {
    frame = JSON.parse(line);
  } catch {
    return;
  }
  if (frame === null || typeof frame !== "object" || typeof frame.id !== "string" || typeof frame.method !== "string") return;
  handle(frame);
});
input.on("close", () => {
  // Nothing else keeps the process alive: it ends with code 0 once stdout has drained.
  for (const t of timers) clearTimeout(t);
});
