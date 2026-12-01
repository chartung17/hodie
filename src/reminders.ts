// The reminders window: every reminder that is due, with Dismiss and Snooze
// (and Snooze all / Dismiss all when there's more than one).
// It stays on top of other windows. Minimizing or closing it doesn't dismiss
// or snooze anything; it pops up again when something new comes due.

import "./styles.css";
import { byId, call, el, followColorScheme, keepInSync, type DueReminder } from "./shared";

followColorScheme();

const list = byId<HTMLUListElement>("list");
const empty = byId<HTMLParagraphElement>("empty");
const error = byId<HTMLParagraphElement>("error");
const allActions = byId<HTMLDivElement>("all-actions");
const snoozeAllFor = byId<HTMLSelectElement>("snooze-all-for");

/** Snooze choices, in minutes. */
const SNOOZE_OPTIONS: [string, number][] = [
  ["5 minutes", 5],
  ["10 minutes", 10],
  ["15 minutes", 15],
  ["30 minutes", 30],
  ["1 hour", 60],
  ["4 hours", 240],
  ["1 day", 1440],
];

function snoozeChoices(select: HTMLSelectElement): void {
  for (const [label, minutes] of SNOOZE_OPTIONS) {
    const option = el("option", undefined, label);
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

function whenText(r: DueReminder): string {
  if (r.allDay) {
    const [y, m, d] = r.date.split("-").map(Number);
    return `${dayName(new Date(y, m - 1, d))} (all day)`;
  }
  const start = new Date(r.startsAt);
  return `${dayName(start)}, ${timeFormat.format(start)} · ${relative(r.startsAt)}`;
}

let current: DueReminder[] = [];

function render(): void {
  list.replaceChildren(
    ...current.map((r) => {
      const item = el("li", "reminder");
      // A stripe in the calendar's color.
      item.style.borderLeft = `5px solid ${r.color || "var(--border)"}`;
      const text = el("div", "reminder-text");
      const isPast = !r.allDay && r.startsAt <= Date.now();
      text.append(
        el("span", "reminder-title", r.title),
        el("span", isPast ? "reminder-time due" : "reminder-time", whenText(r)),
      );

      const actions = el("div", "reminder-actions");
      const snoozeFor = el("select");
      snoozeFor.title = "Snooze for";
      snoozeChoices(snoozeFor);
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
  empty.hidden = current.length > 0;
  allActions.hidden = current.length < 2;
  document.title = current.length > 0 ? `Hodie — ${current.length} reminder(s)` : "Hodie — Reminders";
}

async function refresh(): Promise<void> {
  const reminders = await call<DueReminder[]>(error, "due_reminders");
  if (reminders) {
    current = reminders;
    render();
  }
}

byId<HTMLButtonElement>("dismiss-all").addEventListener("click", () => {
  void call(error, "dismiss_all_reminders");
});

byId<HTMLButtonElement>("snooze-all").addEventListener("click", () => {
  void call(error, "snooze_all_reminders", { minutes: Number(snoozeAllFor.value) });
});

// Keep "in 15 min" / "started 5 min ago" up to date.
setInterval(render, 30_000);

void keepInSync("reminders-changed", refresh);
