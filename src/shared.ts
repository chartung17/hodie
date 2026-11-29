// Code shared by both windows.

import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

/** A reminder, as sent by the Rust side. Times are milliseconds since 1970 (UTC). */
export interface Reminder {
  id: string;
  title: string;
  remindAt: number;
  snoozedUntil: number | null;
  dismissed: boolean;
}

/** When the reminder will (next) appear. */
export function showAt(r: Reminder): number {
  return r.snoozedUntil ?? r.remindAt;
}

const dateTimeFormat = new Intl.DateTimeFormat(undefined, {
  weekday: "short",
  month: "short",
  day: "numeric",
  hour: "numeric",
  minute: "2-digit",
});

/** e.g. "Sat, Nov 28, 7:45 AM" in the user's own locale. */
export function formatTime(ms: number): string {
  return dateTimeFormat.format(new Date(ms));
}

/** Run `refresh` now and whenever the reminders change. */
export async function keepInSync(refresh: () => Promise<void>): Promise<void> {
  await listen("reminders-changed", () => void refresh());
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
