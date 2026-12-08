// The main window: the calendar.

import { Calendar, type EventInput as CalendarEvent, type EventSourceFuncInfo } from "fullcalendar";
import dayGridPlugin from "fullcalendar/daygrid";
import interactionPlugin from "fullcalendar/interaction";
import listPlugin from "fullcalendar/list";
import timeGridPlugin from "fullcalendar/timegrid";
import formaTheme from "fullcalendar/themes/forma";
import "fullcalendar/skeleton.css";
import "fullcalendar/themes/forma/theme.css";
import "fullcalendar/themes/forma/palettes/blue.css";
import "./styles.css";

import { invoke } from "@tauri-apps/api/core";
import { disable, enable, isEnabled } from "@tauri-apps/plugin-autostart";
import { open, save } from "@tauri-apps/plugin-dialog";
import { fillCalendarSelect, isWritable, onCalendarsChanged, reloadCalendars, textColorFor } from "./calendars";
import { initGoogle } from "./google";
import { initUpdater } from "./updater";
import { openExisting, openNew, type FormValues } from "./editor";
import "./sidebar";
import { localDate, localTime } from "./recurrence";
import { byId, el, followColorScheme, keepInSync, type ImportSummary, type Occurrence, type Settings } from "./shared";

followColorScheme();

const errorEl = byId<HTMLParagraphElement>("error");
function showError(err: unknown): void {
  errorEl.textContent = String(err);
  errorEl.hidden = false;
  setTimeout(() => (errorEl.hidden = true), 8000);
}

const HOUR_MS = 3_600_000;
const DAY_MS = 24 * HOUR_MS;

/** Remember the last view (month/week/...) between runs. */
const VIEW_KEY = "hodie.view";
function savedView(): string {
  try {
    return localStorage.getItem(VIEW_KEY) ?? "dayGridMonth";
  } catch {
    return "dayGridMonth";
  }
}

function toCalendarEvent(o: Occurrence): CalendarEvent {
  return {
    // Occurrences of a repeating event share an event id, so add the date.
    id: `${o.eventId}|${o.originalStart}`,
    title: o.title,
    start: o.start,
    end: o.end,
    allDay: o.allDay,
    color: o.color,
    contrastColor: textColorFor(o.color),
    extendedProps: { eventId: o.eventId, originalStart: o.originalStart, recurring: o.recurring },
  };
}

function timedValues(start: Date, end: Date): FormValues {
  return {
    allDay: false,
    startDate: localDate(start),
    startTime: localTime(start),
    endDate: localDate(end),
    endTime: localTime(end),
  };
}

/** "New event" button: today, starting at the next full hour. */
function newEventNow(): void {
  const start = new Date();
  start.setMinutes(0, 0, 0);
  start.setHours(start.getHours() + 1);
  openNew(timedValues(start, new Date(start.getTime() + HOUR_MS)));
}

const calendar = new Calendar(byId("calendar"), {
  plugins: [dayGridPlugin, timeGridPlugin, listPlugin, interactionPlugin, formaTheme],
  initialView: savedView(),
  headerToolbar: {
    start: "prev,next today newEvent",
    center: "title",
    end: "dayGridMonth,timeGridWeek,timeGridDay,listMonth settings",
  },
  buttons: {
    newEvent: { text: "New event", click: newEventNow },
    settings: { text: "Settings", click: openSettings },
    listMonth: { text: "List" },
  },
  height: "100%",
  nowIndicator: true,
  dayMaxEvents: true,
  navLinks: true,
  scrollTime: "07:00:00",
  selectable: true,

  events: async (info: EventSourceFuncInfo) => {
    const list = await invoke<Occurrence[]>("list_occurrences", {
      start: info.start.getTime(),
      end: info.end.getTime(),
    });
    return list.map(toCalendarEvent);
  },

  // Clicking (or dragging across) empty space creates an event there.
  select: (info) => {
    calendar.unselect();
    const start = info.start;
    const end = info.end;
    if (info.allDay) {
      const days = Math.round((end.getTime() - start.getTime()) / DAY_MS);
      if (info.view.type.startsWith("dayGrid") && days === 1) {
        // A click on a day in month view: a one-hour event at 9:00 that day.
        const s = new Date(start);
        s.setHours(9, 0, 0, 0);
        openNew(timedValues(s, new Date(s.getTime() + HOUR_MS)));
      } else {
        const lastDay = new Date(end);
        lastDay.setDate(lastDay.getDate() - 1);
        openNew({ allDay: true, startDate: localDate(start), startTime: "09:00", endDate: localDate(lastDay), endTime: "10:00" });
      }
    } else {
      // A single click in week/day view selects half an hour; make it an hour.
      const minEnd = new Date(start.getTime() + HOUR_MS);
      openNew(timedValues(start, end < minEnd ? minEnd : end));
    }
  },

  eventClick: (info) => {
    info.jsEvent.preventDefault();
    const p = info.event.extendedProps as { eventId: string; originalStart: string; recurring: boolean };
    openExisting(p).catch(showError);
  },

  datesSet: (info) => {
    try {
      localStorage.setItem(VIEW_KEY, info.view.type);
    } catch {
      // Not important if it can't be remembered.
    }
  },
});
calendar.render();

// Events and calendars change together (e.g. a calendar's color or
// visibility), so refresh both.
void initGoogle();
void initUpdater();

void keepInSync("calendar-changed", async () => {
  await reloadCalendars();
  calendar.refetchEvents();
});

// ---- Settings ----------------------------------------------------------------

const settingsDialog = byId<HTMLDialogElement>("settings");
const autostart = byId<HTMLInputElement>("autostart");
const settingsError = byId<HTMLParagraphElement>("settings-error");
const closeAction = byId<HTMLSelectElement>("close-action");
const closeHint = byId<HTMLParagraphElement>("close-hint");
const reminderDensity = byId<HTMLSelectElement>("reminder-density");

function showCloseHint(): void {
  closeHint.textContent =
    closeAction.value === "tray"
      ? "Your reminders still appear. To quit, right-click the tray icon."
      : "Reminders won't appear until you open Hodie again. You can still hide the window by minimizing it.";
}

function openSettings(): void {
  settingsError.hidden = true;
  ioResult.hidden = true;
  fillIoSelects();
  isEnabled()
    .then((on) => {
      autostart.checked = on;
      autostart.disabled = false;
    })
    .catch(() => (autostart.disabled = true));
  invoke<Settings>("get_settings")
    .then((settings) => {
      closeAction.value = settings.closeToTray ? "tray" : "quit";
      reminderDensity.value = settings.compactReminders ? "compact" : "large";
      showCloseHint();
    })
    .catch(() => {});
  settingsDialog.showModal();
}

async function saveSettings(): Promise<void> {
  try {
    const settings: Settings = {
      closeToTray: closeAction.value === "tray",
      compactReminders: reminderDensity.value === "compact",
    };
    await invoke("set_settings", { settings });
    settingsError.hidden = true;
  } catch (err) {
    settingsError.textContent = `Couldn't save the setting: ${err}`;
    settingsError.hidden = false;
  }
}

autostart.addEventListener("change", async () => {
  try {
    if (autostart.checked) await enable();
    else await disable();
    settingsError.hidden = true;
  } catch (err) {
    autostart.checked = !autostart.checked;
    settingsError.textContent = `Couldn't change the startup setting: ${err}`;
    settingsError.hidden = false;
  }
});

closeAction.addEventListener("change", () => {
  showCloseHint();
  void saveSettings();
});

reminderDensity.addEventListener("change", () => void saveSettings());

byId<HTMLButtonElement>("settings-close").addEventListener("click", () => settingsDialog.close());

// ---- Import and export ---------------------------------------------------------

const importButton = byId<HTMLButtonElement>("import-ics");
const exportButton = byId<HTMLButtonElement>("export-ics");
const ioResult = byId<HTMLDivElement>("io-result");
const importInto = byId<HTMLSelectElement>("import-into");
const exportWhich = byId<HTMLSelectElement>("export-which");
const NEW_CALENDAR = "__new__";
const ALL_CALENDARS = "__all__";

function fillIoSelects(): void {
  fillCalendarSelect(importInto, [[NEW_CALENDAR, "A new calendar"]], isWritable);
  fillCalendarSelect(exportWhich, [[ALL_CALENDARS, "All calendars"]]);
}
onCalendarsChanged(fillIoSelects);
const ICS_FILTERS = [{ name: "Calendar files", extensions: ["ics", "ical", "icalendar", "ifb"] }];

function plural(n: number, word: string): string {
  return `${n} ${word}${n === 1 ? "" : "s"}`;
}

/** Show the outcome of an import or export under the buttons. */
function showResult(lines: string[], isError = false): void {
  ioResult.replaceChildren(...lines.map((line, i) => el("p", i === 0 ? undefined : "muted small", line)));
  ioResult.classList.toggle("error", isError);
  ioResult.hidden = false;
}

/** Run an import or export with the buttons disabled. */
async function busy(task: () => Promise<void>): Promise<void> {
  importButton.disabled = exportButton.disabled = true;
  try {
    await task();
  } catch (err) {
    showResult([String(err)], true);
  } finally {
    importButton.disabled = exportButton.disabled = false;
  }
}

importButton.addEventListener("click", () =>
  busy(async () => {
    const path = await open({ multiple: false, directory: false, filters: ICS_FILTERS, title: "Import calendar" });
    if (typeof path !== "string") return;
    showResult(["Importing…"]);
    const s = await invoke<ImportSummary>("import_ics", {
      path,
      timeZone: Intl.DateTimeFormat().resolvedOptions().timeZone,
      calendarId: importInto.value === NEW_CALENDAR ? null : importInto.value,
    });
    // Leave the menu on the calendar that was just used (which may be new,
    // so load the list first).
    await reloadCalendars();
    importInto.value = s.calendarId;
    const parts = [`Imported ${plural(s.added, "new event")}`];
    if (s.updated > 0) parts.push(`updated ${plural(s.updated, "event")}`);
    const lines = [parts.join(" and ") + "."];
    if (s.skipped > 0) lines.push(`${plural(s.skipped, "item")} couldn't be imported (cancelled or missing a start time).`);
    lines.push(...s.warnings);
    showResult(lines);
  }),
);

exportButton.addEventListener("click", () =>
  busy(async () => {
    const chosen = exportWhich.selectedOptions[0]?.textContent ?? "";
    const name = exportWhich.value === ALL_CALENDARS ? "Hodie calendar" : `${chosen.replace(/[\\/:*?"<>|]/g, "")} calendar`;
    const path = await save({
      defaultPath: `${name} ${localDate(new Date())}.ics`,
      filters: ICS_FILTERS,
      title: "Export calendar",
    });
    if (!path) return;
    const count = await invoke<number>("export_ics", {
      path,
      calendarId: exportWhich.value === ALL_CALENDARS ? null : exportWhich.value,
    });
    showResult([`Saved ${plural(count, "event")} to ${path}.`]);
  }),
);
