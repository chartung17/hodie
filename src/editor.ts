// The event editor dialog: title, date and time, repeat, reminders, notes.

import { invoke } from "@tauri-apps/api/core";
import { calendarById, defaultCalendarId, fillCalendarSelect, isWritable, rememberCalendar } from "./calendars";
import { ask } from "./dialogs";
import {
  buildRule,
  defaultRepeat,
  isInLastWeek,
  monthlyLabels,
  parseRule,
  WEEKDAYS,
  type Ends,
  type Freq,
  type MonthlyMode,
  type Repeat,
} from "./recurrence";
import { byId, el, type EventDetails, type EventInput } from "./shared";

const dialog = byId<HTMLDialogElement>("editor");
const form = byId<HTMLFormElement>("editor-form");
const heading = byId<HTMLHeadingElement>("editor-heading");
const note = byId<HTMLParagraphElement>("editor-note");
const titleInput = byId<HTMLInputElement>("ev-title");
const calendarSelect = byId<HTMLSelectElement>("ev-calendar");
const allDayInput = byId<HTMLInputElement>("ev-allday");
const startDate = byId<HTMLInputElement>("ev-start-date");
const startTime = byId<HTMLInputElement>("ev-start-time");
const endDate = byId<HTMLInputElement>("ev-end-date");
const endTime = byId<HTMLInputElement>("ev-end-time");
const repeatSection = byId<HTMLFieldSetElement>("repeat-section");
const repeatSelect = byId<HTMLSelectElement>("ev-repeat");
const customOption = repeatSelect.querySelector<HTMLOptionElement>('option[value="CUSTOM"]')!;
const repeatOptions = byId<HTMLDivElement>("repeat-options");
const intervalInput = byId<HTMLInputElement>("ev-interval");
const intervalUnit = byId<HTMLSpanElement>("interval-unit");
const weeklyDays = byId<HTMLDivElement>("weekly-days");
const monthlySelect = byId<HTMLSelectElement>("ev-monthly");
const endsSelect = byId<HTMLSelectElement>("ev-ends");
const untilInput = byId<HTMLInputElement>("ev-until");
const countInput = byId<HTMLInputElement>("ev-count");
const countLabel = byId<HTMLSpanElement>("count-label");
const reminderRows = byId<HTMLDivElement>("reminder-rows");
const addReminderButton = byId<HTMLButtonElement>("add-reminder");
const notesInput = byId<HTMLTextAreaElement>("ev-notes");
const errorEl = byId<HTMLParagraphElement>("editor-error");
const deleteButton = byId<HTMLButtonElement>("ev-delete");
const cancelButton = byId<HTMLButtonElement>("ev-cancel");
const saveButton = form.querySelector<HTMLButtonElement>('button[type="submit"]')!;

const DEFAULT_TIMED_REMINDERS = [15];
/** "On the day at 9:00 AM": 9 hours *after* the all-day event's midnight start. */
const DEFAULT_ALL_DAY_REMINDERS = [-540];
const MAX_REMINDERS = 10;

/** What the editor is currently editing. */
type Target =
  | { kind: "new" }
  /** A one-time event, or one changed occurrence of a repeating event. */
  | { kind: "event"; details: EventDetails }
  /** One occurrence of a repeating event, opened from the calendar. */
  | { kind: "occurrence"; details: EventDetails; originalStart: string };

let target: Target = { kind: "new" };
/** The repeat choices currently shown, or null for "Does not repeat"/"Custom". */
let repeat: Repeat | null = null;
/** A rule the editor can't show, kept unchanged while "Custom" is selected. */
let customRule: string | null = null;
/** The rule as loaded (in the editor's own form), to see if the user changed it. */
let loadedRule: string | null = null;
/** The calendar as loaded, to see if the user moved the event. */
let loadedCalendar = "";
let saving = false;

/** The editor fields, with dates and times as the inputs hold them. */
export interface FormValues {
  allDay: boolean;
  startDate: string;
  startTime: string;
  /** All-day: the last day. */
  endDate: string;
  endTime: string;
}

// ---- Wall-clock date arithmetic -------------------------------------------
// The editor works in wall-clock times with no time zone. Doing the math with
// Date's UTC methods keeps daylight saving changes out of it.

const pad = (n: number) => String(n).padStart(2, "0");

function wallMs(date: string, time = "00:00"): number {
  const [y, m, d] = date.split("-").map(Number);
  const [h, min] = time.split(":").map(Number);
  return Date.UTC(y, m - 1, d, h || 0, min || 0);
}

function wallDate(ms: number): string {
  const d = new Date(ms);
  return `${d.getUTCFullYear()}-${pad(d.getUTCMonth() + 1)}-${pad(d.getUTCDate())}`;
}

function wallTime(ms: number): string {
  const d = new Date(ms);
  return `${pad(d.getUTCHours())}:${pad(d.getUTCMinutes())}`;
}

/** The start date as a local Date, for weekday and day-of-month labels. */
function startAsDate(): Date {
  const [y, m, d] = (startDate.value || wallDate(Date.now())).split("-").map(Number);
  return new Date(y, m - 1, d);
}

// ---- Opening ---------------------------------------------------------------

/** Open the editor for a new event. */
export function openNew(values: FormValues): void {
  target = { kind: "new" };
  heading.textContent = "New event";
  note.hidden = true;
  deleteButton.hidden = true;
  repeatSection.hidden = false;
  fill({
    ...values,
    title: "",
    notes: "",
    recurrence: null,
    reminders: values.allDay ? DEFAULT_ALL_DAY_REMINDERS : DEFAULT_TIMED_REMINDERS,
    calendarId: defaultCalendarId(),
  });
  show();
}

/** Open the editor for an event (or one occurrence of a repeating event). */
export async function openExisting(o: { eventId: string; originalStart: string; recurring: boolean }): Promise<void> {
  const details = await invoke<EventDetails>("get_event", { id: o.eventId });
  deleteButton.hidden = false;
  if (o.recurring) {
    target = { kind: "occurrence", details, originalStart: o.originalStart };
    heading.textContent = "Edit repeating event";
    note.hidden = true;
    repeatSection.hidden = false;
    fill(occurrenceValues(details, o.originalStart));
  } else {
    target = { kind: "event", details };
    heading.textContent = "Edit event";
    // A changed occurrence of a repeating event can't repeat on its own.
    repeatSection.hidden = details.seriesId !== null;
    note.hidden = details.seriesId === null;
    note.textContent = "This occurrence of a repeating event has its own changes.";
    fill(detailsValues(details));
  }
  show();
}

type AllValues = FormValues & {
  title: string;
  notes: string;
  recurrence: string | null;
  reminders: number[];
  calendarId: string;
};

function detailsValues(d: EventDetails): AllValues {
  const [sd, st] = d.start.split("T");
  const [ed, et] = d.end.split("T");
  return {
    title: d.title,
    notes: d.notes,
    allDay: d.allDay,
    startDate: sd,
    startTime: st ?? "09:00",
    endDate: ed,
    endTime: et ?? "10:00",
    recurrence: d.recurrence,
    reminders: d.reminders,
    calendarId: d.calendarId,
  };
}

/** The editor values for one occurrence: its own date and time, the event's length. */
function occurrenceValues(d: EventDetails, originalStart: string): AllValues {
  const base = detailsValues(d);
  const occDate = originalStart.slice(0, 10);
  if (d.allDay) {
    const spanMs = wallMs(base.endDate) - wallMs(base.startDate);
    return { ...base, startDate: occDate, endDate: wallDate(wallMs(occDate) + spanMs) };
  }
  const lengthMs = wallMs(base.endDate, base.endTime) - wallMs(base.startDate, base.startTime);
  const start = wallMs(occDate, originalStart.slice(11, 16));
  return {
    ...base,
    startDate: wallDate(start),
    startTime: wallTime(start),
    endDate: wallDate(start + lengthMs),
    endTime: wallTime(start + lengthMs),
  };
}

function fill(v: AllValues): void {
  titleInput.value = v.title;
  // Events can only go in calendars that can be changed (not view-only
  // Google calendars), but the event's own calendar is always listed.
  fillCalendarSelect(calendarSelect, [], (c) => isWritable(c) || c.id === v.calendarId);
  calendarSelect.value = v.calendarId;
  loadedCalendar = v.calendarId;
  // A changed occurrence of a repeating event stays in its event's calendar.
  calendarSelect.disabled = target.kind === "event" && target.details.seriesId !== null;
  notesInput.value = v.notes;
  allDayInput.checked = v.allDay;
  startDate.value = v.startDate;
  startTime.value = v.startTime;
  endDate.value = v.endDate;
  endTime.value = v.endTime;
  lastStart = currentStartMs();
  showTimes();
  loadRule(v.recurrence);
  buildReminderRows(v.reminders);
  errorEl.hidden = true;
  setViewOnly(!isWritable(calendarById(v.calendarId)) && target.kind !== "new");
}

/** Show an event from a view-only Google calendar without letting it be changed. */
function setViewOnly(viewOnly: boolean): void {
  for (const control of form.querySelectorAll<HTMLInputElement | HTMLSelectElement | HTMLTextAreaElement | HTMLButtonElement>(
    "input, select, textarea, button",
  )) {
    if (control !== cancelButton) control.disabled = viewOnly;
  }
  // A changed occurrence of a repeating event stays in its event's calendar.
  if (!viewOnly) calendarSelect.disabled = target.kind === "event" && target.details.seriesId !== null;
  saveButton.hidden = viewOnly;
  if (viewOnly) {
    heading.textContent = "Event";
    deleteButton.hidden = true;
    cancelButton.textContent = "Close";
    note.textContent = `"${calendarById(calendarSelect.value)?.name ?? "This calendar"}" is a Google calendar you can only view.`;
    note.hidden = false;
  } else {
    cancelButton.textContent = "Cancel";
  }
}

function show(): void {
  saving = false;
  dialog.showModal();
  titleInput.focus();
}

// ---- Dates and times ---------------------------------------------------------

function showTimes(): void {
  for (const input of [startTime, endTime]) input.hidden = allDayInput.checked;
}

function currentStartMs(): number {
  return wallMs(startDate.value, allDayInput.checked ? "00:00" : startTime.value);
}

/** Start as it was before the latest change, so the end can move with it. */
let lastStart = 0;

function onStartChanged(): void {
  if (!startDate.value || (!allDayInput.checked && !startTime.value)) return;
  const newStart = currentStartMs();
  const shift = newStart - lastStart;
  const oldWeekday = new Date(lastStart).getUTCDay();
  lastStart = newStart;
  // Keep the event's length: move the end by the same amount.
  if (endDate.value) {
    const end = wallMs(endDate.value, allDayInput.checked ? "00:00" : endTime.value) + shift;
    endDate.value = wallDate(end);
    if (!allDayInput.checked) endTime.value = wallTime(end);
  }
  // A weekly repeat on just the old weekday follows the new one.
  if (repeat?.freq === "WEEKLY" && repeat.byDay.length === 1 && repeat.byDay[0] === WEEKDAYS[oldWeekday]) {
    repeat.byDay = [WEEKDAYS[startAsDate().getDay()]];
  }
  renderRepeat();
}

startDate.addEventListener("change", onStartChanged);
startTime.addEventListener("change", onStartChanged);

allDayInput.addEventListener("change", () => {
  showTimes();
  lastStart = currentStartMs();
  if (!allDayInput.checked && endDate.value < startDate.value) endDate.value = startDate.value;
  // Convert reminders to the closest equivalent for the new kind of event.
  const converted = readReminders().map((m) =>
    allDayInput.checked
      ? m >= DAY_MINUTES
        ? Math.round(m / DAY_MINUTES) * DAY_MINUTES - 540
        : -540
      : m > 0
        ? Math.ceil(m / DAY_MINUTES) * DAY_MINUTES
        : 15,
  );
  buildReminderRows([...new Set(converted)]);
});

// ---- Repeat ------------------------------------------------------------------

const UNITS: Record<Freq, [string, string]> = {
  DAILY: ["day", "days"],
  WEEKLY: ["week", "weeks"],
  MONTHLY: ["month", "months"],
  YEARLY: ["year", "years"],
};

// Weekday toggles, Sunday first (labels in the user's language).
const sunday = new Date(2026, 10, 29); // any Sunday
const weekdayBoxes = WEEKDAYS.map((code, i) => {
  const day = new Date(sunday.getFullYear(), sunday.getMonth(), sunday.getDate() + i);
  const label = el("label", "weekday");
  const box = el("input");
  box.type = "checkbox";
  box.value = code;
  label.append(box, el("span", undefined, day.toLocaleDateString(undefined, { weekday: "short" })));
  weeklyDays.append(label);
  box.addEventListener("change", () => {
    if (!repeat) return;
    repeat.byDay = weekdayBoxes.filter((b) => b.checked).map((b) => b.value);
    // At least one day: fall back to the start's weekday.
    if (repeat.byDay.length === 0) repeat.byDay = [WEEKDAYS[startAsDate().getDay()]];
    renderRepeat();
  });
  return box;
});

/** Show a stored rule in the editor. */
function loadRule(rule: string | null): void {
  customRule = null;
  repeat = null;
  if (rule) {
    const parsed = parseRule(rule, startAsDate());
    if (parsed) repeat = parsed;
    else customRule = rule;
  }
  customOption.hidden = customRule === null;
  repeatSelect.value = repeat ? repeat.freq : customRule ? "CUSTOM" : "";
  loadedRule = currentRule();
  renderRepeat();
}

function currentRule(): string | null {
  if (repeatSelect.value === "CUSTOM") return customRule;
  return repeat ? buildRule(repeat, startAsDate()) : null;
}

repeatSelect.addEventListener("change", () => {
  const value = repeatSelect.value;
  if (value === "" || value === "CUSTOM") {
    repeat = null;
  } else {
    const freq = value as Freq;
    const previous = repeat;
    repeat = defaultRepeat(freq, startAsDate());
    if (previous) {
      repeat.ends = previous.ends;
      repeat.until = previous.until;
      repeat.count = previous.count;
    }
  }
  renderRepeat();
});

function renderRepeat(): void {
  repeatOptions.hidden = repeat === null;
  if (!repeat) return;
  const start = startAsDate();

  intervalInput.value = String(repeat.interval);
  intervalUnit.textContent = UNITS[repeat.freq][repeat.interval === 1 ? 0 : 1];

  weeklyDays.hidden = repeat.freq !== "WEEKLY";
  for (const box of weekdayBoxes) box.checked = repeat.byDay.includes(box.value);

  monthlySelect.hidden = repeat.freq !== "MONTHLY";
  const labels = monthlyLabels(start);
  const modes: MonthlyMode[] = ["day", "nth"];
  if (isInLastWeek(start) || repeat.monthlyMode === "last") modes.push("last");
  monthlySelect.replaceChildren(
    ...modes.map((mode) => {
      const option = el("option", undefined, labels[mode]);
      option.value = mode;
      return option;
    }),
  );
  monthlySelect.value = repeat.monthlyMode;

  endsSelect.value = repeat.ends;
  untilInput.hidden = repeat.ends !== "until";
  countInput.hidden = countLabel.hidden = repeat.ends !== "count";
  untilInput.value = repeat.until;
  countInput.value = String(repeat.count);
}

intervalInput.addEventListener("input", () => {
  if (!repeat) return;
  const n = Math.floor(Number(intervalInput.value));
  if (n >= 1) {
    repeat.interval = Math.min(n, 99);
    intervalUnit.textContent = UNITS[repeat.freq][repeat.interval === 1 ? 0 : 1];
  }
});
monthlySelect.addEventListener("change", () => {
  if (repeat) repeat.monthlyMode = monthlySelect.value as MonthlyMode;
});
endsSelect.addEventListener("change", () => {
  if (!repeat) return;
  repeat.ends = endsSelect.value as Ends;
  if (repeat.ends === "until" && !repeat.until) {
    // Suggest three months after the start.
    const s = startAsDate();
    repeat.until = wallDate(Date.UTC(s.getFullYear(), s.getMonth() + 3, s.getDate()));
  }
  renderRepeat();
});
untilInput.addEventListener("change", () => {
  if (repeat) repeat.until = untilInput.value;
});
countInput.addEventListener("input", () => {
  const n = Math.floor(Number(countInput.value));
  if (repeat && n >= 1) repeat.count = Math.min(n, 999);
});

// ---- Reminders ---------------------------------------------------------------

const DAY_MINUTES = 1440;
const TIMED_UNITS: [label: string, minutes: number][] = [
  ["minutes", 1],
  ["hours", 60],
  ["days", DAY_MINUTES],
  ["weeks", 7 * DAY_MINUTES],
];

/** How to read each reminder row back as "minutes before". */
const rowReaders = new WeakMap<HTMLElement, () => number>();

function buildReminderRows(minutes: number[]): void {
  reminderRows.replaceChildren();
  for (const m of minutes) addReminderRow(m);
  updateAddButton();
}

function addReminderRow(minutesBefore: number): void {
  const row = el("div", "reminder-row");
  const remove = el("button", "icon", "×");
  remove.type = "button";
  remove.title = "Remove this reminder";
  remove.setAttribute("aria-label", "Remove this reminder");
  remove.addEventListener("click", () => {
    row.remove();
    updateAddButton();
  });

  if (allDayInput.checked) {
    // "N days before at HH:MM" (0 days = on the day).
    const days = Math.max(0, Math.ceil(minutesBefore / DAY_MINUTES));
    const timeOfDay = Math.min(Math.max(days * DAY_MINUTES - minutesBefore, 0), DAY_MINUTES - 1);
    const daysInput = el("input", "narrow");
    daysInput.type = "number";
    daysInput.min = "0";
    daysInput.max = "28";
    daysInput.value = String(days);
    const label = el("span");
    const time = el("input", "time");
    time.type = "time";
    time.value = `${pad(Math.floor(timeOfDay / 60))}:${pad(timeOfDay % 60)}`;
    const updateLabel = () => {
      const n = Number(daysInput.value);
      label.textContent = n === 0 ? "on the day, at" : n === 1 ? "day before, at" : "days before, at";
    };
    daysInput.addEventListener("input", updateLabel);
    updateLabel();
    row.append(daysInput, label, time, remove);
    rowReaders.set(row, () => {
      const d = Math.max(0, Math.floor(Number(daysInput.value) || 0));
      const [h, min] = (time.value || "09:00").split(":").map(Number);
      return d * DAY_MINUTES - (h * 60 + min);
    });
  } else {
    // "N minutes/hours/days/weeks before".
    const m = Math.max(0, minutesBefore);
    const [, unitMinutes] = [...TIMED_UNITS].reverse().find(([, u]) => m > 0 && m % u === 0) ?? TIMED_UNITS[0];
    const amount = el("input", "narrow");
    amount.type = "number";
    amount.min = "0";
    amount.max = "999";
    amount.value = String(m / unitMinutes);
    const unit = el("select");
    for (const [label, minutes] of TIMED_UNITS) {
      const option = el("option", undefined, label);
      option.value = String(minutes);
      unit.append(option);
    }
    unit.value = String(unitMinutes);
    row.append(amount, unit, el("span", undefined, "before"), remove);
    rowReaders.set(row, () => Math.max(0, Math.floor(Number(amount.value) || 0)) * Number(unit.value));
  }
  reminderRows.append(row);
}

function readReminders(): number[] {
  return [...reminderRows.children].map((row) => rowReaders.get(row as HTMLElement)?.() ?? 0);
}

function updateAddButton(): void {
  addReminderButton.hidden = reminderRows.children.length >= MAX_REMINDERS;
}

addReminderButton.addEventListener("click", () => {
  addReminderRow(allDayInput.checked ? DEFAULT_ALL_DAY_REMINDERS[0] : DEFAULT_TIMED_REMINDERS[0]);
  updateAddButton();
});

// ---- Saving and deleting -----------------------------------------------------

function readForm(): EventInput | string {
  const title = titleInput.value.trim();
  if (!title) return "Please give the event a title.";
  if (!startDate.value || !endDate.value) return "Please choose the dates.";
  const allDay = allDayInput.checked;
  if (!allDay && (!startTime.value || !endTime.value)) return "Please choose the times.";
  if (!repeatSection.hidden && repeat?.ends === "until" && !repeat.until) {
    return "Please choose when the repeat ends.";
  }
  return {
    title,
    notes: notesInput.value,
    allDay,
    start: allDay ? startDate.value : `${startDate.value}T${startTime.value}`,
    end: allDay ? endDate.value : `${endDate.value}T${endTime.value}`,
    recurrence: repeatSection.hidden ? null : currentRule(),
    reminders: [...new Set(readReminders())],
    calendarId: calendarSelect.value,
  };
}

function showError(message: string): void {
  errorEl.textContent = message;
  errorEl.hidden = false;
}

form.addEventListener("submit", async (event) => {
  event.preventDefault();
  if (saving) return;
  const input = readForm();
  if (typeof input === "string") return showError(input);

  saving = true;
  try {
    switch (target.kind) {
      case "new":
        // The times are in the time zone the calendar is shown in.
        await invoke("create_event", {
          input: { ...input, timeZone: Intl.DateTimeFormat().resolvedOptions().timeZone },
        });
        break;
      case "event":
        await invoke("update_event", { id: target.details.id, input, fromOccurrence: null });
        break;
      case "occurrence": {
        // Changing the repeat, or moving to another calendar, only makes
        // sense for all occurrences.
        const ruleChanged = input.recurrence !== loadedRule || input.calendarId !== loadedCalendar;
        const scope = ruleChanged
          ? "all"
          : await ask("Change a repeating event", "Change only this occurrence, or all occurrences?", [
              ["one", "Only this one"],
              ["all", "All occurrences"],
            ]);
        if (scope === null) return;
        if (scope === "one") {
          await invoke("update_occurrence", {
            seriesId: target.details.id,
            originalStart: target.originalStart,
            input,
          });
        } else {
          await invoke("update_event", { id: target.details.id, input, fromOccurrence: target.originalStart });
        }
        break;
      }
    }
    rememberCalendar(input.calendarId);
    dialog.close();
  } catch (err) {
    showError(String(err));
  } finally {
    saving = false;
  }
});

deleteButton.addEventListener("click", async () => {
  try {
    if (target.kind === "occurrence") {
      const scope = await ask("Delete a repeating event", "Which occurrences do you want to delete?", [
        ["one", "Only this one"],
        ["following", "This and following"],
        ["all", "All occurrences"],
      ]);
      if (scope === "one") {
        await invoke("delete_occurrence", { seriesId: target.details.id, originalStart: target.originalStart });
      } else if (scope === "following") {
        await invoke("delete_following_occurrences", {
          seriesId: target.details.id,
          originalStart: target.originalStart,
        });
      } else if (scope === "all") {
        await invoke("delete_event", { id: target.details.id });
      } else {
        return;
      }
    } else if (target.kind === "event" && target.details.seriesId && target.details.originalStart) {
      const scope = await ask("Delete a repeating event", "Which occurrences do you want to delete?", [
        ["one", "Only this one"],
        ["following", "This and following"],
        ["all", "All occurrences"],
      ]);
      if (scope === "one") {
        await invoke("delete_event", { id: target.details.id });
      } else if (scope === "following") {
        await invoke("delete_following_occurrences", {
          seriesId: target.details.seriesId,
          originalStart: target.details.originalStart,
        });
      } else if (scope === "all") {
        await invoke("delete_event", { id: target.details.seriesId });
      } else {
        return;
      }
    } else if (target.kind === "event") {
      const answer = await ask("Delete event", `Delete "${target.details.title}"?`, [["delete", "Delete"]]);
      if (answer !== "delete") return;
      await invoke("delete_event", { id: target.details.id });
    }
    dialog.close();
  } catch (err) {
    showError(String(err));
  }
});

cancelButton.addEventListener("click", () => dialog.close());
