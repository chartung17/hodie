// The reminders window: every reminder that is due, with Dismiss and Snooze.
// It stays on top of other windows. Minimizing or closing it doesn't dismiss
// or snooze anything; it pops up again when something new comes due.

import { byId, call, el, formatTime, keepInSync, showAt, type Reminder } from "./shared";

const list = byId<HTMLUListElement>("list");
const empty = byId<HTMLParagraphElement>("empty");
const error = byId<HTMLParagraphElement>("error");
const dismissAll = byId<HTMLButtonElement>("dismiss-all");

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

function render(reminders: Reminder[]): void {
  list.replaceChildren(
    ...reminders.map((r) => {
      const item = el("li", "reminder");
      const text = el("div", "reminder-text");
      text.append(
        el("span", "reminder-title", r.title),
        el("span", "reminder-time", formatTime(showAt(r))),
      );

      const actions = el("div", "reminder-actions");
      const snoozeFor = el("select");
      snoozeFor.title = "Snooze for";
      for (const [label, minutes] of SNOOZE_OPTIONS) {
        const option = el("option", undefined, label);
        option.value = String(minutes);
        snoozeFor.append(option);
      }
      const snooze = el("button", "secondary", "Snooze");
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
  empty.hidden = reminders.length > 0;
  dismissAll.hidden = reminders.length < 2;
  document.title =
    reminders.length > 0 ? `Hodie — ${reminders.length} reminder(s)` : "Hodie — Reminders";
}

async function refresh(): Promise<void> {
  const reminders = await call<Reminder[]>(error, "due_reminders");
  if (reminders) render(reminders);
}

dismissAll.addEventListener("click", () => {
  void call(error, "dismiss_all_reminders");
});

void keepInSync(refresh);
