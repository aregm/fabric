// The Accounts and calendars screen without the DOM (SR-17, OD27): one form per account, which
// calendars agents may use and which one is the Agent Drafts calendar. Accounts come only from the
// snapshot and its changes, never from the command's answer. The page takes no decision of its
// own about which calendars are selected: a form starts from the account's record.
import type { Account, ParamsSelectCalendars } from "../../../../contracts/desktop/v1/typescript/src/contract.ts";
import { Commands } from "./commands.ts";
import type { Model } from "./model.ts";
import { ACCESS_TEXT, ACCOUNT_TEXT, accessLine, accountTitle, fabricWrites } from "./text.ts";

// ---- The words of the screen ----

export const INTRO = "For each account, choose which calendars agents may use and which one is the Agent Drafts calendar. Some rules of a profile apply only to the Agent Drafts calendar.";
export const SELECTED_LEGEND = "Calendars agents may use";
export const DRAFTS_LEGEND = "Agent Drafts calendar";
export const NONE = "None";
export const DRAFTS_DROPPED = "The Agent Drafts calendar was taken out of the selection, so none is named now.";
export const DRAFTS_GONE = "The calendar you chose as Agent Drafts is no longer listed or is no longer one Fabric writes to, so none is named now.";
export const SAVE_NOTE = "Saving changes nothing in your calendar account. Taking a calendar out ends the permissions that name it, and approvals that wait for it go out of date. Naming another Agent Drafts calendar, or none, makes approvals that wait for those calendars go out of date. Calls already allowed and not sent yet are checked again. To use a new calendar as Agent Drafts, create it in your calendar account first and then choose it here.";
export const SAVE_BUTTON = "Save the selection";
export const NOTHING_CHANGED = "Nothing has changed.";
export const SAVING = "Saving…";
export const SAVED = "Saved.";
export const CHANGED_WHILE_CHOOSING = "This account changed while you were choosing. The list shows the current calendars; check your choice before you save.";
export const SAVE_CONFLICT = "This account changed just now, so nothing was saved. The list shows the current calendars; check your choice and save again.";
export const BAD_DRAFTS = "The Agent Drafts calendar must be one of the selected calendars that Fabric writes to. Nothing was saved.";
export const SAVE_NOT_FOUND = "The account or one of its calendars is no longer there, so nothing was saved. The list was read again.";
export const SAVE_NOT_KNOWN = "It is not known whether the selection was saved. Saving again is safe.";
export const SAVE_REFUSED = "The broker did not save the selection:";
export const NO_CALENDAR = "No calendar is listed for this account.";
export const NO_ACCOUNT = "No account is connected.";

export const savedText = (account: string): string => `The calendars of ${account} were saved.`;
// A calendar's checkbox: its name and its access in the page's words.
export const calendarLabel = (c: Account["calendars"][number]): string => `${c.name}: ${ACCESS_TEXT[c.access]}`;

// ---- What the view shows ----

export interface CalendarItem {
  readonly id: string;
  readonly label: string;
  readonly line: string | null; // shown under the checkbox (the fifth access level)
  readonly ticked: boolean;
}

export interface DraftsItem {
  readonly id: string | null; // null: "None"
  readonly label: string;
  readonly chosen: boolean;
}

export interface AccountForm {
  readonly accountId: string;
  readonly title: string;
  readonly state: string;
  readonly calendars: readonly CalendarItem[]; // in the record's order
  readonly drafts: readonly DraftsItem[]; // "None", then each ticked calendar that Fabric writes to
  readonly empty: string | null; // the account lists no calendar
  readonly changed: string | null; // the record changed while there were unsaved choices
  readonly dropped: string | null; // why the Agent Drafts choice fell to "None": the owner's untick, or the record
  readonly blocked: string | null; // why "Save the selection" does nothing now
  readonly result: string | null; // "Saved." after the last save
  readonly note: string | null; // the problem of the last save
}

interface Draft {
  base: Account; // the record the choices are written against; its revision is sent
  selected: Set<string>;
  drafts: string | null;
  edits: number;
  changed: boolean;
  dropped: string | null; // DRAFTS_DROPPED or DRAFTS_GONE
  saved: boolean;
  quiet: boolean; // the next change of the record was already said by a save's note
}

const key = (accountId: string): string => `account:${accountId}`;

// The choices an account's record gives: its selected calendars, and its Agent Drafts calendar
// only while that one is selected and Fabric writes to it. One that is not is a fault (the broker
// clears it); the form then shows "None".
function fromRecord(a: Account): { readonly selected: Set<string>; readonly drafts: string | null } {
  const selected = new Set(a.calendars.filter((c) => c.selected).map((c) => c.calendar_id));
  const d = a.calendars.find((c) => c.agent_drafts);
  return { selected, drafts: d !== undefined && selected.has(d.calendar_id) && fabricWrites(d.access) ? d.calendar_id : null };
}

const sameSet = (a: ReadonlySet<string>, b: ReadonlySet<string>): boolean => a.size === b.size && [...a].every((x) => b.has(x));

export class CalendarsModel {
  private readonly model: Model;
  private readonly commands: Commands;
  private readonly forms = new Map<string, Draft>();

  constructor(model: Model) {
    this.model = model;
    this.commands = new Commands(model);
  }

  // One form per account, in the broker's order.
  get accounts(): AccountForm[] {
    this.follow();
    return [...this.model.accounts.values()].map((a) => this.form(a));
  }

  account(accountId: string): AccountForm | null {
    return this.accounts.find((f) => f.accountId === accountId) ?? null;
  }

  // What "Save the selection" would send now: the whole selection with the revision of the record
  // the choices are written against.
  params(accountId: string): ParamsSelectCalendars | null {
    this.follow();
    const d = this.forms.get(accountId);
    if (d === undefined) return null;
    return {
      account_id: accountId, expected_revision: d.base.revision,
      selected: d.base.calendars.filter((c) => d.selected.has(c.calendar_id)).map((c) => c.calendar_id),
      agent_drafts: d.drafts,
    };
  }

  // ---- What the owner does ----

  // Ticks or unticks a calendar. Unticking the Agent Drafts calendar names none, and says so.
  tick(accountId: string, calendarId: string, ticked: boolean): void {
    this.choose(accountId, (d) => {
      if (!d.base.calendars.some((c) => c.calendar_id === calendarId)) return;
      if (ticked) d.selected.add(calendarId);
      else d.selected.delete(calendarId);
      if (!ticked && d.drafts === calendarId) {
        d.drafts = null;
        d.dropped = DRAFTS_DROPPED;
        this.model.announce(DRAFTS_DROPPED);
      }
    });
  }

  // Names the Agent Drafts calendar, or none: only a ticked calendar that Fabric writes to.
  chooseDrafts(accountId: string, calendarId: string | null): void {
    this.choose(accountId, (d) => {
      if (calendarId !== null && !this.draftsChoice(d, calendarId)) return;
      d.drafts = calendarId;
    });
  }

  save(accountId: string): boolean {
    const form = this.account(accountId);
    const d = this.forms.get(accountId);
    const params = this.params(accountId);
    if (form === null || d === undefined || params === null || form.blocked !== null) return false;
    const m = this.model;
    const edits = d.edits;
    d.saved = false;
    d.changed = false;
    d.dropped = null;
    this.commands.run(key(accountId), (ok, fail) => m.command("select_calendars", params, ok, fail), {
      done: savedText(form.title),
      conflict: SAVE_CONFLICT,
      unanswered: SAVE_NOT_KNOWN,
      refused: SAVE_REFUSED,
      held: () => m.accounts.get(accountId)?.revision ?? 0,
      invalid: () => BAD_DRAFTS,
      notFound: SAVE_NOT_FOUND,
    }, {
      done: () => {
        d.saved = true;
        // The account comes from the broker's change, not from this answer. Choices made while the
        // save was on its way stay; otherwise the form follows the record.
        const current = m.accounts.get(accountId);
        if (current === undefined) return;
        if (d.edits === edits) this.load(d, current);
        else {
          d.base = current;
          d.quiet = true;
        }
      },
      failed: (f) => {
        if (f.code === "conflict" || f.code === "not_found") d.quiet = true;
      },
    });
    return true;
  }

  // ---- Inside ----

  private choose(accountId: string, edit: (d: Draft) => void): void {
    this.follow();
    const d = this.forms.get(accountId);
    if (d === undefined) return;
    d.dropped = null;
    d.saved = false;
    edit(d);
    d.edits += 1;
    this.model.changed();
  }

  private draftsChoice(d: Draft, calendarId: string): boolean {
    const c = d.base.calendars.find((x) => x.calendar_id === calendarId);
    return c !== undefined && d.selected.has(calendarId) && fabricWrites(c.access);
  }

  private load(d: Draft, a: Account): void {
    const r = fromRecord(a);
    d.base = a;
    d.selected = r.selected;
    d.drafts = r.drafts;
    d.changed = false;
    d.dropped = null;
  }

  // Whether the owner made choices: the form differs from what the record it follows gives.
  private dirty(d: Draft): boolean {
    const r = fromRecord(d.base);
    return d.drafts !== r.drafts || !sameSet(d.selected, r.selected);
  }

  // A form without unsaved choices follows its account's record. One with unsaved choices keeps
  // the ticks of calendars still listed, drops those that are gone, leaves a new calendar not
  // ticked, and lets an Agent Drafts choice that is gone or no longer written to fall to "None";
  // it says that the account changed. A form whose save is on its way waits for the answer.
  private follow(): void {
    const accounts = this.model.accounts;
    for (const id of this.forms.keys()) if (!accounts.has(id)) this.forms.delete(id);
    for (const a of accounts.values()) {
      const d = this.forms.get(a.account_id);
      if (d === undefined) {
        const r = fromRecord(a);
        this.forms.set(a.account_id, {
          base: a, selected: r.selected, drafts: r.drafts, edits: 0, changed: false, dropped: null, saved: false, quiet: false,
        });
        continue;
      }
      if (this.commands.inFlight(key(a.account_id)) || a.revision === d.base.revision) continue;
      if (!this.dirty(d)) {
        this.load(d, a);
        d.quiet = false;
        continue;
      }
      const listed = new Set(a.calendars.map((c) => c.calendar_id));
      d.selected = new Set([...d.selected].filter((c) => listed.has(c)));
      d.base = a;
      const said: string[] = [];
      if (!d.quiet) {
        d.changed = true;
        said.push(CHANGED_WHILE_CHOOSING);
      }
      d.quiet = false;
      if (d.drafts !== null && !this.draftsChoice(d, d.drafts)) {
        d.drafts = null;
        d.dropped = DRAFTS_GONE;
        said.push(DRAFTS_GONE);
      }
      // One announcement: a second one at once would replace the first in the live region.
      if (said.length > 0) this.model.announce(said.join(" "));
    }
  }

  private form(a: Account): AccountForm {
    const d = this.forms.get(a.account_id);
    if (d === undefined) throw new Error(`no form for ${a.account_id}`);
    const calendars = d.base.calendars.map((c) => ({
      id: c.calendar_id, label: calendarLabel(c), line: accessLine(c.access), ticked: d.selected.has(c.calendar_id),
    }));
    const drafts: DraftsItem[] = [
      { id: null, label: NONE, chosen: d.drafts === null },
      ...d.base.calendars.filter((c) => this.draftsChoice(d, c.calendar_id))
        .map((c) => ({ id: c.calendar_id, label: c.name, chosen: d.drafts === c.calendar_id })),
    ];
    const record = fromRecord(a);
    const recordDrafts = a.calendars.find((c) => c.agent_drafts)?.calendar_id ?? null;
    // Held while nothing differs from the record as the broker holds it: a record that names an
    // Agent Drafts calendar the form cannot show differs, so saving can send null.
    const differs = d.drafts !== recordDrafts || !sameSet(d.selected, record.selected);
    const inFlight = this.commands.inFlight(key(a.account_id));
    const blocked = inFlight ? SAVING : this.model.notReadyText ?? (differs ? null : NOTHING_CHANGED);
    return {
      accountId: a.account_id,
      title: accountTitle(a),
      state: `${ACCOUNT_TEXT[a.state]}.`,
      calendars,
      drafts,
      empty: d.base.calendars.length === 0 ? NO_CALENDAR : null,
      changed: d.changed ? CHANGED_WHILE_CHOOSING : null,
      dropped: d.dropped,
      blocked,
      result: d.saved && !inFlight ? SAVED : null,
      note: inFlight ? null : this.commands.state(key(a.account_id))?.note ?? null,
    };
  }
}
