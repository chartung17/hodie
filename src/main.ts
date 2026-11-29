// The main window: add reminders, see what's coming up, and settings.

import { disable, enable, isEnabled } from "@tauri-apps/plugin-autostart";
import { byId, call, el, formatTime, keepInSync, showAt, type Reminder } from "./shared";

const form = byId<HTMLFormElement>("add-form");
const titleInput = byId<HTMLInputElement>("title");
const whenInput = byId<HTMLInputElement>("when");
const list = byId<HTMLUListElement>("list");
const empty = byId<HTMLParagraphElement>("empty");
const error = byId<HTMLParagraphElement>("error");
const autostart = byId<HTMLInputElement>("autostart");

/** Format a Date for an <input type="datetime-local">, in local time. */
function toLocalInputValue(date: Date): string {
  const pad = (n: number) => String(n).padStart(2, "0");
  return (
    `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}` +
    `T${pad(date.getHours())}:${pad(date.getMinutes())}`
  );
}

/** Suggest a time a few minutes from now, on a 5-minute mark. */
function suggestTime(): string {
  const date = new Date(Date.now() + 5 * 60_000);
  date.setMinutes(Math.ceil(date.getMinutes() / 5) * 5, 0, 0);
  return toLocalInputValue(date);
}

function render(reminders: Reminder[]): void {
  const now = Date.now();
  list.replaceChildren(
    ...reminders.map((r) => {
      const item = el("li", "reminder");
      const text = el("div", "reminder-text");
      text.append(el("span", "reminder-title", r.title));

      let status: string;
      if (showAt(r) <= now) status = `Due since ${formatTime(showAt(r))}`;
      else if (r.snoozedUntil !== null) status = `Snoozed until ${formatTime(r.snoozedUntil)}`;
      else status = formatTime(r.remindAt);
      text.append(el("span", showAt(r) <= now ? "reminder-time due" : "reminder-time", status));

      const remove = el("button", "secondary", "Delete");
      remove.title = "Delete this reminder";
      remove.addEventListener("click", () => {
        void call(error, "delete_reminder", { id: r.id });
      });

      item.append(text, remove);
      return item;
    }),
  );
  empty.hidden = reminders.length > 0;
}

async function refresh(): Promise<void> {
  const reminders = await call<Reminder[]>(error, "list_reminders");
  if (reminders) render(reminders);
}

form.addEventListener("submit", async (event) => {
  event.preventDefault();
  const remindAt = new Date(whenInput.value).getTime();
  if (Number.isNaN(remindAt)) {
    error.textContent = "Please choose a date and time.";
    error.hidden = false;
    return;
  }
  const added = await call<Reminder>(error, "add_reminder", {
    title: titleInput.value,
    remindAt,
  });
  if (added) {
    titleInput.value = "";
    whenInput.value = suggestTime();
    titleInput.focus();
  }
});

autostart.addEventListener("change", async () => {
  try {
    if (autostart.checked) await enable();
    else await disable();
    error.hidden = true;
  } catch (err) {
    autostart.checked = !autostart.checked;
    error.textContent = `Couldn't change the startup setting: ${err}`;
    error.hidden = false;
  }
});

whenInput.value = suggestTime();
isEnabled()
  .then((on) => (autostart.checked = on))
  .catch(() => (autostart.disabled = true));
void keepInSync(refresh);
