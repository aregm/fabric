// The Accounts and calendars screen (SR-17, SR-14) in #accounts: the part "Connect a Google account",
// then one part per account, with its connection to Google, its controls, its calendars and its
// Agent Drafts calendar. Every decision and every word is CalendarsModel's and AccountsModel's; this
// file only puts it on the page, updated in place. Names from the broker go in as text.
import {
  AccountsModel, DISCONNECT_BUTTON, DISCONNECT_EFFECTS, DISCONNECT_GOOGLE, DISCONNECT_HERE, GO_BACK, REFRESH_BUTTON, SIGN_IN_BUTTON,
} from "./accounts.ts";
import type { ConnectionView } from "./accounts.ts";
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

// A button whose name is a short visible text plus the account it acts on, for a screen reader.
interface NamedButton {
  readonly node: HTMLButtonElement;
  readonly hidden: HTMLSpanElement;
}

function named(visible: string, onPress: () => void): NamedButton {
  const node = button("", onPress);
  const hidden = make("span", "visually-hidden");
  node.append(make("span", "", visible), hidden);
  return { node, hidden };
}

// A line under a control, with an id for aria-describedby; hidden while it has no text.
function line(className: string, prefix: string): HTMLParagraphElement {
  const node = make("p", className);
  node.id = uid(prefix);
  node.hidden = true;
  return node;
}

interface ControlDom {
  readonly part: HTMLDivElement;
  readonly button: NamedButton;
  readonly note: HTMLParagraphElement;
  readonly reason: HTMLParagraphElement;
  readonly problem: HTMLParagraphElement;
}

interface ConnectionDom {
  readonly lines: HTMLDivElement;
  readonly builtIn: HTMLParagraphElement;
  readonly signIn: ControlDom;
  readonly refresh: ControlDom & { readonly result: HTMLParagraphElement };
  readonly disconnect: ControlDom;
  readonly question: HTMLDivElement;
  readonly questionText: HTMLParagraphElement;
  readonly hereNote: HTMLParagraphElement;
  readonly googleNote: HTMLParagraphElement;
  readonly goBack: HTMLButtonElement;
  readonly here: HTMLButtonElement;
  readonly google: HTMLButtonElement;
}

interface AccountDom {
  readonly heading: HTMLHeadingElement;
  readonly state: HTMLParagraphElement;
  readonly connection: ConnectionDom;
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
  private readonly connections: AccountsModel;
  private readonly heading = byId("accounts-heading");
  private readonly connectButton: HTMLButtonElement;
  private readonly connectWarning: HTMLParagraphElement;
  private readonly connectReason: HTMLParagraphElement;
  private readonly connectProblem: HTMLParagraphElement;
  private readonly none: HTMLParagraphElement;
  private readonly list: HTMLDivElement;
  private readonly accountNodes = new WeakMap<HTMLElement, AccountDom>();
  private readonly calendarNodes = new WeakMap<HTMLElement, CalendarDom>();
  private readonly draftsNodes = new WeakMap<HTMLElement, DraftsDom>();
  private readonly headings = new Map<string, HTMLHeadingElement>();
  private readonly disconnectButtons = new Map<string, HTMLButtonElement>();

  constructor(model: Model) {
    this.calendars = new CalendarsModel(model);
    this.connections = new AccountsModel(model);
    const section = byId("accounts");

    // ---- Connect a Google account ----
    const c = this.connections.connect;
    const connect = make("div", "part");
    const connectHeading = make("h3", "", c.heading);
    const connectNote = make("p", "note", c.note);
    connectNote.id = uid("connect-note");
    this.connectWarning = line("note", "connect-warning");
    this.connectReason = make("p", "note");
    this.connectReason.id = uid("connect-reason");
    this.connectProblem = line("problem", "connect-problem");
    this.connectButton = button(c.button, () => this.connections.connectNew(), "primary");
    this.connectButton.setAttribute("aria-describedby", [connectNote.id, this.connectWarning.id, this.connectReason.id, this.connectProblem.id].join(" "));
    const actions = make("div", "actions");
    actions.append(this.connectButton, this.connectReason);
    connect.append(connectHeading, connectNote, this.connectWarning, actions, this.connectProblem);

    this.none = make("p", "", NO_ACCOUNT);
    this.none.hidden = true;
    this.list = make("div");
    section.append(make("p", "note", INTRO), connect, this.none, this.list);
  }

  render(): void {
    const c = this.connections.connect;
    textLine(this.connectWarning, c.warning, this.connectButton);
    setDisabled(this.connectButton, c.blocked !== null);
    setText(this.connectReason, c.blocked ?? "");
    textLine(this.connectProblem, c.problem, this.connectButton);

    const forms = this.calendars.accounts;
    keyed(this.list, forms, (f) => f.accountId, (f) => this.createAccount(f.accountId), (node, f) => this.updateAccount(node, f), this.heading);
    for (const id of [...this.headings.keys()]) {
      if (forms.some((f) => f.accountId === id)) continue;
      this.headings.delete(id);
      this.disconnectButtons.delete(id);
    }
    show(this.none, forms.length === 0, this.heading);

    const focus = this.connections.takeFocus();
    if (focus?.kind === "heading") (this.headings.get(focus.id) ?? this.heading).focus();
    else if (focus?.kind === "disconnect") {
      const b = this.disconnectButtons.get(focus.id);
      (b !== undefined && !b.hidden ? b : this.headings.get(focus.id) ?? this.heading).focus();
    }
  }

  // Moves focus to an account's heading, for the attention strip's link; false when the page does not show it.
  focusAccount(accountId: string): boolean {
    const heading = this.headings.get(accountId);
    if (heading === undefined) return false;
    heading.focus();
    return true;
  }

  // ---- An account's connection ----

  private createControl(text: string, onPress: () => void, prefix: string, note: string | null): ControlDom {
    const part = make("div");
    const b = named(text, onPress);
    const noteNode = make("p", "note", note ?? "");
    noteNode.id = uid(`${prefix}-note`);
    const reason = make("p", "note");
    reason.id = uid(`${prefix}-reason`);
    const problem = line("problem", `${prefix}-problem`);
    const actions = make("div", "actions");
    actions.append(b.node, reason);
    part.append(noteNode, actions);
    return { part, button: b, note: noteNode, reason, problem };
  }

  private createConnection(accountId: string): ConnectionDom {
    const lines = make("div");
    const builtIn = make("p");
    builtIn.hidden = true;
    const signIn = this.createControl(SIGN_IN_BUTTON, () => this.connections.signIn(accountId), "sign-in", null);
    signIn.part.append(signIn.problem);
    signIn.button.node.setAttribute("aria-describedby", [signIn.note.id, signIn.reason.id, signIn.problem.id].join(" "));

    const refreshControl = this.createControl(REFRESH_BUTTON, () => this.connections.refresh(accountId), "refresh", null);
    const result = line("outcome", "refresh-result");
    refreshControl.part.append(result, refreshControl.problem);
    refreshControl.button.node.setAttribute("aria-describedby",
      [refreshControl.note.id, refreshControl.reason.id, result.id, refreshControl.problem.id].join(" "));
    const refresh = { ...refreshControl, result };

    // The second step opens in place: the question, what each answer does, then "Go back" (it takes focus) and the two answers.
    let goBack: HTMLButtonElement | null = null;
    const disconnect = this.createControl(DISCONNECT_BUTTON, () => {
      if (this.connections.askDisconnect(accountId)) goBack?.focus();
    }, "disconnect", null);
    disconnect.note.remove();
    disconnect.button.node.setAttribute("aria-describedby", [disconnect.reason.id, disconnect.problem.id].join(" "));
    const question = make("div", "panel");
    question.hidden = true;
    const questionText = make("p", "title");
    const effects = make("p", "", DISCONNECT_EFFECTS);
    effects.id = uid("disconnect-effects");
    // The two notes take their words from the view model, in the words of this run.
    const hereNote = make("p");
    hereNote.id = uid("disconnect-here");
    const googleNote = make("p");
    googleNote.id = uid("disconnect-google");
    goBack = button(GO_BACK, () => this.connections.goBack(accountId));
    const here = button(DISCONNECT_HERE, () => this.connections.disconnect(accountId, false));
    here.setAttribute("aria-describedby", [effects.id, hereNote.id, disconnect.reason.id].join(" "));
    const google = button(DISCONNECT_GOOGLE, () => this.connections.disconnect(accountId, true));
    google.setAttribute("aria-describedby", [effects.id, googleNote.id, disconnect.reason.id].join(" "));
    const questionActions = make("div", "actions");
    questionActions.append(goBack, here, google);
    question.append(questionText, effects, hereNote, googleNote, questionActions);
    disconnect.part.append(question, disconnect.problem);

    return { lines, builtIn, signIn, refresh, disconnect, question, questionText, hereNote, googleNote, goBack, here, google };
  }

  private updateConnection(dom: ConnectionDom, heading: HTMLHeadingElement, v: ConnectionView | null): void {
    const lines = v?.lines ?? [];
    keyed(dom.lines, lines.map((text, i) => ({ text, i })), (l) => String(l.i), () => make("p"), (n, l) => setText(n, l.text), heading);
    textLine(dom.builtIn, v?.builtIn ?? null, heading);
    const name = ` ${v?.title ?? ""}`;

    const signIn = v?.signIn;
    show(dom.signIn.part, signIn?.offered === true, heading);
    if (signIn?.offered === true) {
      setText(dom.signIn.note, signIn.note);
      setText(dom.signIn.button.hidden, name);
      setDisabled(dom.signIn.button.node, signIn.blocked !== null);
      setText(dom.signIn.reason, signIn.blocked ?? "");
      textLine(dom.signIn.problem, signIn.problem, dom.signIn.button.node);
    }

    const refresh = v?.refresh;
    show(dom.refresh.part, refresh?.offered === true, heading);
    if (refresh?.offered === true) {
      setText(dom.refresh.note, refresh.note);
      setText(dom.refresh.button.hidden, name);
      setDisabled(dom.refresh.button.node, refresh.blocked !== null);
      setText(dom.refresh.reason, refresh.blocked ?? "");
      textLine(dom.refresh.result, refresh.result, dom.refresh.button.node);
      textLine(dom.refresh.problem, refresh.problem, dom.refresh.button.node);
    }

    const disconnect = v?.disconnect;
    const offered = disconnect?.offered === true;
    const asking = offered && disconnect.question !== null;
    show(dom.disconnect.part, offered, heading);
    // While the question is open, "Disconnect" is hidden; the question's buttons say what each answer does.
    // The one that appears is shown before the other is hidden, so that focus has somewhere to go.
    if (asking) {
      show(dom.question, true, heading);
      show(dom.disconnect.button.node, false, dom.goBack);
    } else {
      show(dom.disconnect.button.node, offered, heading);
      show(dom.question, false, offered ? dom.disconnect.button.node : heading);
    }
    if (offered) {
      setText(dom.disconnect.button.hidden, name);
      setDisabled(dom.disconnect.button.node, disconnect.blocked !== null);
      setDisabled(dom.here, disconnect.blocked !== null);
      setDisabled(dom.google, disconnect.blocked !== null);
      setText(dom.disconnect.reason, disconnect.blocked ?? "");
      setText(dom.questionText, disconnect.question ?? "");
      setText(dom.hereNote, disconnect.hereNote);
      setText(dom.googleNote, disconnect.googleNote);
      textLine(dom.disconnect.problem, disconnect.problem, heading);
    }
  }

  private createAccount(accountId: string): HTMLDivElement {
    const node = make("div", "part");
    const heading = make("h3");
    heading.id = uid("account");
    heading.tabIndex = -1;
    const state = make("p", "state");
    const connection = this.createConnection(accountId);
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
    node.append(heading, state, connection.lines, connection.builtIn, connection.signIn.part, connection.refresh.part, connection.disconnect.part,
      empty, form);
    this.headings.set(accountId, heading);
    this.disconnectButtons.set(accountId, connection.disconnect.button.node);
    this.accountNodes.set(node, {
      heading, state, connection, empty, form, changed, calendars, drafts, dropped, save, reason, result, note, radioName: uid("drafts"),
    });
    return node;
  }

  private updateAccount(node: HTMLDivElement, f: AccountForm): void {
    const dom = this.accountNodes.get(node);
    if (dom === undefined) return;
    setText(dom.heading, f.title);
    setText(dom.state, f.state);
    this.updateConnection(dom.connection, dom.heading, this.connections.connection(f.accountId));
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
