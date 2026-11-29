// The list of calendars, shared by the sidebar, the event editor and settings.

import { invoke } from "@tauri-apps/api/core";

export interface CalendarInfo {
  id: string;
  name: string;
  /** "#rrggbb" */
  color: string;
  visible: boolean;
}

/** Colors offered for calendars (the same list the Rust side uses). */
export const PALETTE = [
  "#2f6fde", // blue
  "#0b8043", // green
  "#d50000", // red
  "#f4511e", // orange
  "#8e24aa", // purple
  "#039be5", // light blue
  "#e67c73", // pink
  "#f6bf26", // yellow
  "#33b679", // mint
  "#616161", // gray
];

let current: CalendarInfo[] = [];
const listeners = new Set<() => void>();

/** The calendars, in order. */
export function calendars(): CalendarInfo[] {
  return current;
}

export function calendarById(id: string): CalendarInfo | undefined {
  return current.find((c) => c.id === id);
}

/** Fetch the list again and tell everyone who's interested. */
export async function reloadCalendars(): Promise<void> {
  current = await invoke<CalendarInfo[]>("list_calendars");
  for (const listener of listeners) listener();
}

/** Run `listener` whenever the list of calendars changes. */
export function onCalendarsChanged(listener: () => void): void {
  listeners.add(listener);
}

/** Black or white, whichever reads better on `hex`. */
export function textColorFor(hex: string): string {
  const n = parseInt(hex.slice(1), 16);
  const [r, g, b] = [(n >> 16) & 255, (n >> 8) & 255, n & 255].map((v) => {
    const c = v / 255;
    return c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
  });
  const luminance = 0.2126 * r + 0.7152 * g + 0.0722 * b;
  // Contrast with white vs. with black.
  return (1.05 / (luminance + 0.05) >= (luminance + 0.05) / 0.05) ? "#ffffff" : "#000000";
}

/** The calendar new events go in by default: the last one used, if it still exists. */
const LAST_USED_KEY = "hodie.lastCalendar";

export function defaultCalendarId(): string {
  let id: string | null = null;
  try {
    id = localStorage.getItem(LAST_USED_KEY);
  } catch {
    // Not important.
  }
  return (id && calendarById(id)?.id) ?? current[0]?.id ?? "";
}

export function rememberCalendar(id: string): void {
  try {
    localStorage.setItem(LAST_USED_KEY, id);
  } catch {
    // Not important.
  }
}

/** Fill a <select> with the calendars (plus optional extra choices first). */
export function fillCalendarSelect(select: HTMLSelectElement, extra: [value: string, label: string][] = []): void {
  const previous = select.value;
  select.replaceChildren(
    ...[...extra, ...current.map((c): [string, string] => [c.id, c.name])].map(([value, label]) => {
      const option = document.createElement("option");
      option.value = value;
      option.textContent = label;
      return option;
    }),
  );
  if ([...select.options].some((o) => o.value === previous)) select.value = previous;
}
