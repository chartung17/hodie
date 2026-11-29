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
import { openExisting, openNew, type FormValues } from "./editor";
import { localDate, localTime } from "./recurrence";
import { byId, followColorScheme, keepInSync, type Occurrence } from "./shared";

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

void keepInSync("calendar-changed", () => calendar.refetchEvents());

// ---- Settings ----------------------------------------------------------------

const settingsDialog = byId<HTMLDialogElement>("settings");
const autostart = byId<HTMLInputElement>("autostart");
const settingsError = byId<HTMLParagraphElement>("settings-error");

function openSettings(): void {
  settingsError.hidden = true;
  isEnabled()
    .then((on) => {
      autostart.checked = on;
      autostart.disabled = false;
    })
    .catch(() => (autostart.disabled = true));
  settingsDialog.showModal();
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

byId<HTMLButtonElement>("settings-close").addEventListener("click", () => settingsDialog.close());
