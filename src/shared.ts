// Code shared by both windows.

import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

/** One occurrence of an event, as the calendar shows it. */
export interface Occurrence {
  eventId: string;
  title: string;
  allDay: boolean;
  /** All-day: "YYYY-MM-DD". Timed: an exact time (ISO 8601). */
  start: string;
  /** Exclusive, in the same format as `start`. */
  end: string;
  /** Identifies the occurrence within a repeating event ("YYYY-MM-DDTHH:MM:SS"). */
  originalStart: string;
  recurring: boolean;
  /** Set if this is one changed occurrence of a repeating event. */
  seriesId: string | null;
  calendarId: string;
  /** The calendar's color. */
  color: string;
}

/** An event as the editor shows it. Times are wall-clock times in the event's time zone. */
export interface EventDetails {
  id: string;
  title: string;
  notes: string;
  allDay: boolean;
  /** All-day: "YYYY-MM-DD". Timed: "YYYY-MM-DDTHH:MM". */
  start: string;
  /** All-day: the last day. Timed: "YYYY-MM-DDTHH:MM". */
  end: string;
  recurrence: string | null;
  /** Minutes before the start (negative = after it). */
  reminders: number[];
  seriesId: string | null;
  originalStart: string | null;
  timeZone: string;
  calendarId: string;
}

/** What the editor sends when saving. Same formats as `EventDetails`. */
export interface EventInput {
  title: string;
  notes: string;
  allDay: boolean;
  start: string;
  end: string;
  recurrence: string | null;
  reminders: number[];
  /** For new events: the time zone the times are in. */
  timeZone?: string;
  calendarId: string;
}

/** A reminder that is due now. Times are milliseconds since 1970 (UTC). */
export interface DueReminder {
  id: string;
  eventId: string;
  title: string;
  allDay: boolean;
  startsAt: number;
  /** The occurrence's date, "YYYY-MM-DD". */
  date: string;
  showAt: number;
  /** The color of the event's calendar. */
  color: string;
}

/** What happened during an import. */
export interface ImportSummary {
  added: number;
  updated: number;
  skipped: number;
  warnings: string[];
  /** The calendar new events went into. */
  calendarId: string;
}

export interface Settings {
  closeToTray: boolean;
  compactReminders: boolean;
}

export interface GoogleStatus {
  /** This copy of Hodie was built with Google sign-in. */
  available: boolean;
  account: string | null;
  /** Hodie has a working sign-in for `account`. */
  connected: boolean;
  signingIn: boolean;
  syncing: boolean;
  lastSynced: number | null;
  error: string | null;
  /** Sync stopped and the user hasn't dismissed the alert or signed back in yet. */
  syncAlert: boolean;
}

/** Run `refresh` now and whenever `eventName` is sent from the Rust side. */
export async function keepInSync(eventName: string, refresh: () => void | Promise<void>): Promise<void> {
  await listen(eventName, () => void refresh());
  // Also refresh when the window is shown again, in case it missed anything.
  document.addEventListener("visibilitychange", () => {
    if (!document.hidden) void refresh();
  });
  await refresh();
}

/** Call a Rust command, showing any error message in `errorEl`. */
export async function call<T>(
  errorEl: HTMLElement,
  command: string,
  args?: Record<string, unknown>,
): Promise<T | undefined> {
  try {
    const result = await invoke<T>(command, args);
    errorEl.hidden = true;
    return result;
  } catch (err) {
    errorEl.textContent = String(err);
    errorEl.hidden = false;
    return undefined;
  }
}

/** Shorthand for creating an element with a class and text. */
export function el<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  className?: string,
  text?: string,
): HTMLElementTagNameMap[K] {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
}

/** Find an element by id, failing loudly if the page is missing it. */
export function byId<T extends HTMLElement>(id: string): T {
  const node = document.getElementById(id);
  if (!node) throw new Error(`Missing element #${id}`);
  return node as T;
}

/** Follow the system's light/dark setting. */
export function followColorScheme(): void {
  const query = window.matchMedia("(prefers-color-scheme: dark)");
  const apply = () => (document.documentElement.dataset.colorScheme = query.matches ? "dark" : "light");
  query.addEventListener("change", apply);
  apply();
}
