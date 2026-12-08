// The reminders window: every reminder that is due, with Dismiss and Snooze
// (and Snooze all / Dismiss all when there's more than one).
// It stays on top of other windows. Minimizing or closing it doesn't dismiss
// or snooze anything; it pops up again when something new comes due.

import "./styles.css";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import {
  byId,
  call,
  el,
  followColorScheme,
  keepInSync,
  type DueReminder,
  type GoogleStatus,
  type Settings,
} from "./shared";

followColorScheme();

const page = byId<HTMLElement>("page");
const list = byId<HTMLUListElement>("list");
const empty = byId<HTMLParagraphElement>("empty");
const error = byId<HTMLParagraphElement>("error");
const allActions = byId<HTMLDivElement>("all-actions");
const snoozeAllFor = byId<HTMLSelectElement>("snooze-all-for");
const densityToggle = byId<HTMLButtonElement>("density-toggle");
const syncAlert = byId<HTMLDivElement>("sync-alert");
const syncAlertMessage = byId<HTMLSpanElement>("sync-alert-message");
const syncAlertSignIn = byId<HTMLButtonElement>("sync-alert-sign-in");
const syncAlertCancel = byId<HTMLButtonElement>("sync-alert-cancel");
const syncAlertDismiss = byId<HTMLButtonElement>("sync-alert-dismiss");

/** Snooze choices: full label, compact label, and minutes. */
const SNOOZE_OPTIONS: [full: string, short: string, minutes: number][] = [
  ["5 minutes", "5m", 5],
  ["10 minutes", "10m", 10],
  ["15 minutes", "15m", 15],
  ["30 minutes", "30m", 30],
  ["1 hour", "1h", 60],
  ["4 hours", "4h", 240],
  ["1 day", "1d", 1440],
];

function snoozeChoices(select: HTMLSelectElement, compact = false): void {
  for (const [full, short, minutes] of SNOOZE_OPTIONS) {
    const option = el("option", undefined, compact ? short : full);
    option.value = String(minutes);
    select.append(option);
  }
}
snoozeChoices(snoozeAllFor);

const MINUTE = 60_000;
const timeFormat = new Intl.DateTimeFormat(undefined, { hour: "numeric", minute: "2-digit" });
const dateFormat = new Intl.DateTimeFormat(undefined, { weekday: "short", month: "short", day: "numeric" });

/** "Today", "Tomorrow", "Yesterday" or e.g. "Sat, Nov 28". */
function dayName(date: Date): string {
  const today = new Date();
  today.setHours(0, 0, 0, 0);
  const day = new Date(date);
  day.setHours(0, 0, 0, 0);
  const diff = Math.round((day.getTime() - today.getTime()) / (24 * 60 * MINUTE));
  if (diff === 0) return "Today";
  if (diff === 1) return "Tomorrow";
  if (diff === -1) return "Yesterday";
  return dateFormat.format(date);
}

/** e.g. "in 15 min", "started 2 hr ago", "now". */
function relative(ms: number): string {
  const diff = ms - Date.now();
  const abs = Math.abs(diff);
  if (abs < MINUTE) return "now";
  let amount: string;
  if (abs < 60 * MINUTE) amount = `${Math.round(abs / MINUTE)} min`;
  else if (abs < 24 * 60 * MINUTE) amount = `${Math.round(abs / (60 * MINUTE))} hr`;
  else {
    const days = Math.round(abs / (24 * 60 * MINUTE));
    amount = `${days} ${days === 1 ? "day" : "days"}`;
  }
  return diff > 0 ? `in ${amount}` : `started ${amount} ago`;
}

/** Shorter relative time for compact rows: "in 15m", "2h ago", "now". */
function shortRelative(ms: number): string {
  const diff = ms - Date.now();
  const abs = Math.abs(diff);
  if (abs < MINUTE) return "now";
  let amount: string;
  if (abs < 60 * MINUTE) amount = `${Math.round(abs / MINUTE)}m`;
  else if (abs < 24 * 60 * MINUTE) amount = `${Math.round(abs / (60 * MINUTE))}h`;
  else amount = `${Math.round(abs / (24 * 60 * MINUTE))}d`;
  return diff > 0 ? `in ${amount}` : `${amount} ago`;
}

function whenText(r: DueReminder): string {
  if (r.allDay) {
    const [y, m, d] = r.date.split("-").map(Number);
    return `${dayName(new Date(y, m - 1, d))} (all day)`;
  }
  const start = new Date(r.startsAt);
  return `${dayName(start)}, ${timeFormat.format(start)} · ${relative(r.startsAt)}`;
}

function whenTextCompact(r: DueReminder): string {
  if (r.allDay) {
    const [y, m, d] = r.date.split("-").map(Number);
    return dayName(new Date(y, m - 1, d));
  }
  const start = new Date(r.startsAt);
  const day = dayName(start);
  if (day === "Today") return `${timeFormat.format(start)} · ${shortRelative(r.startsAt)}`;
  return `${day} ${timeFormat.format(start)}`;
}

let current: DueReminder[] = [];
let settings: Settings = { closeToTray: true, compactReminders: true };
let googleStatus: GoogleStatus | null = null;

function showingSyncAlert(): boolean {
  return Boolean(
    googleStatus && googleStatus.available && googleStatus.account && !googleStatus.connected && googleStatus.syncAlert,
  );
}

function renderSyncAlert(): void {
  const show = showingSyncAlert();
  syncAlert.hidden = !show;
  if (!show || !googleStatus) return;
  const signingIn = googleStatus.signingIn;
  syncAlertSignIn.hidden = signingIn;
  syncAlertCancel.hidden = !signingIn;
  syncAlertDismiss.hidden = signingIn;
  syncAlertMessage.textContent = signingIn
    ? "Finish signing in in your browser…"
    : "Events and reminders won't sync with Google until you sign in again.";
}

function updateTitle(): void {
  const alert = showingSyncAlert();
  if (current.length > 0) {
    document.title = `Hodie — ${current.length} reminder(s)`;
  } else if (alert) {
    document.title = "Hodie — Google sync stopped";
  } else {
    document.title = "Hodie — Reminders";
  }
}

function render(): void {
  const compact = settings.compactReminders;
  page.classList.toggle("density-compact", compact);
  page.classList.toggle("density-large", !compact);
  densityToggle.textContent = compact ? "Larger reminders" : "Compact reminders";
  renderSyncAlert();

  list.replaceChildren(
    ...current.map((r) => {
      const item = el("li", "reminder");
      // A stripe in the calendar's color.
      item.style.borderLeft = `${compact ? 4 : 5}px solid ${r.color || "var(--border)"}`;
      const fullWhen = whenText(r);
      const text = el("div", "reminder-text");
      if (compact) text.title = `${r.title} — ${fullWhen}`;
      const isPast = !r.allDay && r.startsAt <= Date.now();
      text.append(
        el("span", "reminder-title", r.title),
        el("span", isPast ? "reminder-time due" : "reminder-time", compact ? whenTextCompact(r) : fullWhen),
      );

      const actions = el("div", "reminder-actions");
      const snoozeFor = el("select");
      snoozeFor.title = "Snooze for";
      snoozeChoices(snoozeFor, compact);
      const snooze = el("button", undefined, "Snooze");
      snooze.addEventListener("click", () => {
        void call(error, "snooze_reminder", { id: r.id, minutes: Number(snoozeFor.value) });
      });
      const dismiss = el("button", "primary", "Dismiss");
      dismiss.addEventListener("click", () => {
        void call(error, "dismiss_reminder", { id: r.id });
      });
      actions.append(snoozeFor, snooze, dismiss);

      item.append(text, actions);
      return item;
    }),
  );
  empty.hidden = current.length > 0 || showingSyncAlert();
  allActions.hidden = current.length < 2;
  updateTitle();
}

async function refresh(): Promise<void> {
  const reminders = await call<DueReminder[]>(error, "due_reminders");
  if (reminders) {
    current = reminders;
    render();
  }
}

async function refreshSettings(): Promise<void> {
  const next = await call<Settings>(error, "get_settings");
  if (next) {
    settings = next;
    render();
  }
}

async function refreshGoogleStatus(): Promise<void> {
  try {
    googleStatus = await invoke<GoogleStatus>("google_status");
    render();
  } catch {
    // Ignore if unavailable.
  }
}

densityToggle.addEventListener("click", async () => {
  const next: Settings = { ...settings, compactReminders: !settings.compactReminders };
  settings = next;
  render();
  await call(error, "set_settings", { settings: next });
});

syncAlertSignIn.addEventListener("click", () => {
  void call(error, "google_sign_in");
});

syncAlertCancel.addEventListener("click", () => {
  void invoke("google_cancel_sign_in");
});

syncAlertDismiss.addEventListener("click", () => {
  void call(error, "google_dismiss_sync_alert");
});

byId<HTMLButtonElement>("dismiss-all").addEventListener("click", () => {
  void call(error, "dismiss_all_reminders");
});

byId<HTMLButtonElement>("snooze-all").addEventListener("click", () => {
  void call(error, "snooze_all_reminders", { minutes: Number(snoozeAllFor.value) });
});

// Keep "in 15 min" / "started 5 min ago" up to date.
setInterval(render, 30_000);

void listen("settings-changed", () => void refreshSettings());
void listen<GoogleStatus>("google-status-changed", (event) => {
  googleStatus = event.payload;
  render();
});

void refreshSettings();
void refreshGoogleStatus();
void keepInSync("reminders-changed", refresh);
