// The Accounts and calendars screen (SR-17) in #accounts: one part per account, with its calendars
// and its Agent Drafts calendar. Every decision and every word is CalendarsModel's; this file only
// puts it on the page, updated in place. Names from the broker go in as text.
import {
  CalendarsModel, DRAFTS_LEGEND, INTRO, NO_ACCOUNT, SAVE_BUTTON, SAVE_NOTE, SELECTED_LEGEND,
} from "./calendars.ts";
import type { AccountForm, CalendarItem, DraftsItem } from "./calendars.ts";
import { button, byId, keyed, make, setDisabled, setText, show, textLine, uid } from "./dom.ts";
import type { Model } from "./model.ts";

interface CalendarDom {
  readonly input: HTMLInputElement;
  readonly label: HTMLSpanElement;
  readonly line: HTMLParagraphElement;
}

interface DraftsDom {
  readonly input: HTMLInputElement;
  readonly label: HTMLSpanElement;
}

interface AccountDom {
  readonly heading: HTMLHeadingElement;
  readonly state: HTMLParagraphElement;
  readonly empty: HTMLParagraphElement;
  readonly form: HTMLDivElement;
  readonly changed: HTMLParagraphElement;
  readonly calendars: HTMLDivElement;
  readonly drafts: HTMLDivElement;
  readonly dropped: HTMLParagraphElement;
  readonly save: HTMLButtonElement;
  readonly reason: HTMLParagraphElement;
  readonly result: HTMLParagraphElement;
  readonly note: HTMLParagraphElement;
  readonly radioName: string;
}

function setChecked(control: HTMLInputElement, checked: boolean): void {
  if (control.checked !== checked) control.checked = checked;
}

export class CalendarsView {
  private readonly calendars: CalendarsModel;
  private readonly heading = byId("accounts-heading");
  private readonly none: HTMLParagraphElement;
  private readonly list: HTMLDivElement;
  private readonly accountNodes = new WeakMap<HTMLElement, AccountDom>();
  private readonly calendarNodes = new WeakMap<HTMLElement, CalendarDom>();
  private readonly draftsNodes = new WeakMap<HTMLElement, DraftsDom>();

  constructor(model: Model) {
    this.calendars = new CalendarsModel(model);
    const section = byId("accounts");
    this.none = make("p", "", NO_ACCOUNT);
    this.none.hidden = true;
    this.list = make("div");
    section.append(make("p", "note", INTRO), this.none, this.list);
  }

  render(): void {
    const forms = this.calendars.accounts;
    keyed(this.list, forms, (f) => f.accountId, (f) => this.createAccount(f.accountId), (node, f) => this.updateAccount(node, f), this.heading);
    show(this.none, forms.length === 0, this.heading);
  }

  private createAccount(accountId: string): HTMLDivElement {
    const node = make("div", "part");
    const heading = make("h3");
    heading.id = uid("account");
    heading.tabIndex = -1;
    const state = make("p", "state");
    const empty = make("p");
    empty.hidden = true;
    const form = make("div");
    const changed = make("p", "panel");
    changed.hidden = true;

    const selected = make("fieldset");
    const calendars = make("div", "choices");
    selected.append(make("legend", "", SELECTED_LEGEND), calendars);

    const draftsSet = make("fieldset");
    const drafts = make("div", "choices");
    const dropped = make("p", "note");
    dropped.hidden = true;
    draftsSet.append(make("legend", "", DRAFTS_LEGEND), drafts, dropped);

    const saveNote = make("p", "note", SAVE_NOTE);
    saveNote.id = uid("save-note");
    const actions = make("div", "actions");
    const reason = make("p", "note");
    reason.id = uid("save-reason");
    const result = make("p", "outcome");
    result.id = uid("save-result");
    result.hidden = true;
    const note = make("p", "problem");
    note.id = uid("save-problem");
    note.hidden = true;
    const save = button(SAVE_BUTTON, () => this.calendars.save(accountId), "primary");
    save.setAttribute("aria-describedby", [saveNote.id, reason.id, result.id, note.id].join(" "));
    actions.append(save, reason);
    form.append(changed, selected, draftsSet, saveNote, actions, result, note);
    node.append(heading, state, empty, form);
    this.accountNodes.set(node, {
      heading, state, empty, form, changed, calendars, drafts, dropped, save, reason, result, note, radioName: uid("drafts"),
    });
    return node;
  }

  private updateAccount(node: HTMLDivElement, f: AccountForm): void {
    const dom = this.accountNodes.get(node);
    if (dom === undefined) return;
    setText(dom.heading, f.title);
    setText(dom.state, f.state);
    textLine(dom.empty, f.empty, dom.heading);
    show(dom.form, f.empty === null, dom.heading);
    textLine(dom.changed, f.changed, dom.heading);
    keyed(dom.calendars, f.calendars, (c) => c.id, (c) => this.createCalendar(f.accountId, c.id),
      (n, c) => this.updateCalendar(n, c), dom.heading);
    keyed(dom.drafts, f.drafts, (d) => d.id ?? "", (d) => this.createDrafts(f.accountId, d.id, dom.radioName),
      (n, d) => this.updateDrafts(n, d), dom.heading);
    textLine(dom.dropped, f.dropped, dom.heading);
    setDisabled(dom.save, f.blocked !== null);
    setText(dom.reason, f.blocked ?? "");
    textLine(dom.result, f.result, dom.save);
    textLine(dom.note, f.note, dom.save);
  }

  private createCalendar(accountId: string, calendarId: string): HTMLDivElement {
    const node = make("div");
    const label = make("label", "choice");
    const input = make("input");
    input.type = "checkbox";
    input.addEventListener("change", () => this.calendars.tick(accountId, calendarId, input.checked));
    const text = make("span");
    label.append(input, text);
    const line = make("p", "note");
    line.id = uid("calendar-line");
    line.hidden = true;
    input.setAttribute("aria-describedby", line.id);
    node.append(label, line);
    this.calendarNodes.set(node, { input, label: text, line });
    return node;
  }

  private updateCalendar(node: HTMLDivElement, c: CalendarItem): void {
    const dom = this.calendarNodes.get(node);
    if (dom === undefined) return;
    setText(dom.label, c.label);
    setChecked(dom.input, c.ticked);
    textLine(dom.line, c.line, dom.input);
  }

  private createDrafts(accountId: string, calendarId: string | null, name: string): HTMLLabelElement {
    const node = make("label", "choice");
    const input = make("input");
    input.type = "radio";
    input.name = name;
    input.addEventListener("change", () => {
      if (input.checked) this.calendars.chooseDrafts(accountId, calendarId);
    });
    const text = make("span");
    node.append(input, text);
    this.draftsNodes.set(node, { input, label: text });
    return node;
  }

  private updateDrafts(node: HTMLLabelElement, d: DraftsItem): void {
    const dom = this.draftsNodes.get(node);
    if (dom === undefined) return;
    setText(dom.label, d.label);
    setChecked(dom.input, d.chosen);
  }
}
