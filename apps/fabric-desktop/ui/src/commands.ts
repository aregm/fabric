// One command of a screen, shared by the Review, the Agents and the Accounts and calendars
// screens: in flight until it is answered, its result announced, its problem kept in words beside
// the control that sent it.
import type { Failure, Model } from "./model.ts";
import { UNKNOWN_METHOD } from "./text.ts";

export interface CommandState {
  inFlight: boolean;
  note: string | null; // the last problem, in words
}

export interface CommandWords {
  readonly done: string;
  readonly conflict: string;
  readonly unanswered: string; // followed by the failure's text in brackets
  readonly refused: string; // followed by the broker's text
  readonly held: () => number; // the revision the page holds of what the command names
  readonly invalid?: (pointer: string) => string | null; // the words for invalid_params at a pointer, when it has its own
  readonly stale?: string; // the words for stale_request, for a command that names a request
  readonly notFound?: string; // the words for not_found, for a command after which the page reads the current state
}

export class Commands {
  private readonly states = new Map<string, CommandState>();
  private readonly model: Model;

  constructor(model: Model) {
    this.model = model;
  }

  state(key: string): CommandState | null {
    return this.states.get(key) ?? null;
  }

  inFlight(key: string): boolean {
    return this.states.get(key)?.inFlight === true;
  }

  // Sends one command under `key`. A conflict changed nothing; the page reads the current state
  // unless it already holds the newer record. A not_found with its own words reads it too.
  // `failed` runs before the note is announced.
  run(
    key: string,
    send: (ok: () => void, fail: (f: Failure) => void) => string,
    words: CommandWords,
    after: { readonly done?: () => void; readonly failed?: (f: Failure) => void } = {},
  ): void {
    const state: CommandState = { inFlight: true, note: null };
    this.states.set(key, state);
    send(() => {
      state.inFlight = false;
      after.done?.();
      this.model.announce(words.done);
    }, (f) => {
      state.inFlight = false;
      state.note = failureText(f, words);
      if (f.error?.code === "conflict" && words.held() < f.error.detail.current_revision) this.model.refresh();
      if (f.error?.code === "not_found" && words.notFound !== undefined) this.model.refresh();
      after.failed?.(f);
      this.model.announce(state.note);
    });
    this.model.changed();
  }
}

// The words for a failed command.
export function failureText(f: Failure, words: Omit<CommandWords, "held">): string {
  const e = f.error;
  if (e?.code === "unknown_method") return UNKNOWN_METHOD;
  if (e?.code === "conflict") return words.conflict;
  if (e?.code === "stale_request" && words.stale !== undefined) return words.stale;
  if (e?.code === "not_found" && words.notFound !== undefined) return words.notFound;
  const invalid = e?.code === "invalid_params" ? words.invalid?.(e.detail.pointer) ?? null : null;
  if (invalid !== null) return invalid;
  if (f.code === null) return `${words.unanswered} (${f.text})`;
  return `${words.refused} ${f.text}`;
}
