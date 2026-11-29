// The sidebar: the list of calendars with show/hide checkboxes, and the
// dialogs for adding, editing and deleting calendars.

import { invoke } from "@tauri-apps/api/core";
import { calendars, fillCalendarSelect, isWritable, onCalendarsChanged, PALETTE, type CalendarInfo } from "./calendars";
import { googleStatus, loadGoogleCalendars } from "./google";
import { byId, el } from "./shared";

const list = byId<HTMLUListElement>("calendar-list");
const addButton = byId<HTMLButtonElement>("add-calendar");

const dialog = byId<HTMLDialogElement>("calendar-dialog");
const form = byId<HTMLFormElement>("calendar-form");
const heading = byId<HTMLHeadingElement>("calendar-heading");
const nameInput = byId<HTMLInputElement>("cal-name");
const colorsBox = byId<HTMLDivElement>("cal-colors");
const errorEl = byId<HTMLParagraphElement>("calendar-error");
const deleteButton = byId<HTMLButtonElement>("cal-delete");
const googleField = byId<HTMLLabelElement>("cal-google-field");
const googleSelect = byId<HTMLSelectElement>("cal-google");
const googleNote = byId<HTMLParagraphElement>("cal-google-note");
const NOT_SYNCED = "";
const NEW_GOOGLE = "__new__";
/** The Google calendar the dialog started with, to see if it changed. */
let initialGoogle = NOT_SYNCED;

const deleteDialog = byId<HTMLDialogElement>("delete-calendar");
const deleteHeading = byId<HTMLHeadingElement>("delete-calendar-heading");
const moveTo = byId<HTMLSelectElement>("delete-move-to");
const deleteError = byId<HTMLParagraphElement>("delete-calendar-error");

/** The calendar being edited, or null for a new one. */
let editing: CalendarInfo | null = null;

function showError(target: HTMLElement, err: unknown): void {
  target.textContent = String(err);
  target.hidden = false;
}

// ---- The list ----------------------------------------------------------------

function renderList(): void {
  list.replaceChildren(
    ...calendars().map((c) => {
      const item = el("li", "calendar-item");
      const label = el("label", "calendar-toggle");
      const box = el("input");
      box.type = "checkbox";
      box.checked = c.visible;
      box.style.accentColor = c.color;
      box.title = c.visible ? "Hide this calendar" : "Show this calendar";
      box.addEventListener("change", () => {
        invoke("update_calendar", { id: c.id, name: c.name, color: c.color, visible: box.checked }).catch((err) => {
          box.checked = !box.checked;
          alertInList(err);
        });
      });
      label.append(box, el("span", "calendar-name", c.name));
      if (c.google) {
        const failed = !!c.google.lastError;
        const badge = el("span", failed ? "calendar-sync error" : "calendar-sync", failed ? "⚠" : "↻");
        badge.title = failed
          ? `Sync problem: ${c.google.lastError}`
          : `Synced with Google Calendar "${c.google.name}"${c.google.readOnly ? " (view only)" : ""}`;
        label.append(badge);
      }

      const edit = el("button", "icon", "✎");
      edit.type = "button";
      edit.title = `Edit "${c.name}"`;
      edit.setAttribute("aria-label", `Edit calendar ${c.name}`);
      edit.addEventListener("click", () => openEditor(c));

      item.append(label, edit);
      return item;
    }),
  );
}

function alertInList(err: unknown): void {
  const note = el("li", "error small", String(err));
  list.append(note);
  setTimeout(() => note.remove(), 6000);
}

onCalendarsChanged(renderList);
addButton.addEventListener("click", () => openEditor(null));

// ---- Color choices -------------------------------------------------------------

/** Radio buttons for the palette, plus a "custom color" picker. */
const custom = el("input", "custom-color");
custom.type = "color";
custom.title = "Choose any color";
const swatches = PALETTE.map((color) => {
  const label = el("label", "swatch");
  label.style.background = color;
  label.title = color;
  const radio = el("input");
  radio.type = "radio";
  radio.name = "cal-color";
  radio.value = color;
  label.append(radio);
  colorsBox.append(label);
  return radio;
});
const customLabel = el("label", "swatch custom");
customLabel.title = "Choose any color";
const customRadio = el("input");
customRadio.type = "radio";
customRadio.name = "cal-color";
customLabel.append(customRadio, custom);
colorsBox.append(customLabel);
custom.addEventListener("input", () => {
  customRadio.checked = true;
  customLabel.style.background = custom.value;
});

function setColor(color: string): void {
  const match = swatches.find((r) => r.value === color);
  if (match) {
    match.checked = true;
  } else {
    customRadio.checked = true;
    custom.value = color;
    customLabel.style.background = color;
  }
}

function chosenColor(): string {
  return customRadio.checked ? custom.value : (swatches.find((r) => r.checked)?.value ?? PALETTE[0]);
}

// ---- Adding and editing ----------------------------------------------------------

function openEditor(calendar: CalendarInfo | null): void {
  editing = calendar;
  heading.textContent = calendar ? "Edit calendar" : "New calendar";
  nameInput.value = calendar?.name ?? "";
  // A new calendar gets the first color not already in use.
  const used = new Set(calendars().map((c) => c.color));
  setColor(calendar?.color ?? PALETTE.find((c) => !used.has(c)) ?? PALETTE[0]);
  customLabel.style.background = customRadio.checked ? custom.value : "";
  deleteButton.hidden = !calendar || calendars().length <= 1;
  errorEl.hidden = true;
  void fillGoogleChoices(calendar);
  dialog.showModal();
  nameInput.focus();
}

/** The "Sync with Google Calendar" menu (only shown when signed in). */
async function fillGoogleChoices(calendar: CalendarInfo | null): Promise<void> {
  initialGoogle = calendar?.google?.calendarId ?? NOT_SYNCED;
  googleNote.hidden = true;
  googleField.hidden = !googleStatus().account;
  if (googleField.hidden) return;

  const option = (value: string, label: string) => {
    const o = el("option", undefined, label);
    o.value = value;
    return o;
  };
  const current = calendar?.google;
  googleSelect.replaceChildren(option(NOT_SYNCED, "Not synced"), ...(current ? [option(current.calendarId, current.name)] : []));
  googleSelect.value = initialGoogle;
  // A view-only Google calendar can only be disconnected, not switched.
  if (current?.readOnly) {
    showGoogleNote("This is a Google calendar you can only view.");
    return;
  }
  const loading = option("", "Loading Google calendars…");
  loading.disabled = true;
  googleSelect.append(loading);
  try {
    const choices = await loadGoogleCalendars();
    loading.remove();
    for (const c of choices) {
      const free = !c.linkedTo || c.linkedTo === calendar?.id;
      if (!c.readOnly && free && c.id !== current?.calendarId) {
        googleSelect.append(option(c.id, c.primary ? `${c.name} (main calendar)` : c.name));
      }
    }
    googleSelect.append(option(NEW_GOOGLE, "A new Google calendar with this name"));
    googleSelect.value = initialGoogle;
  } catch (err) {
    loading.remove();
    showGoogleNote(`Couldn't load your Google calendars: ${err}`);
  }
}

function showGoogleNote(text: string): void {
  googleNote.textContent = text;
  googleNote.hidden = false;
}

googleSelect.addEventListener("change", () => {
  if (googleSelect.value === NOT_SYNCED && initialGoogle !== NOT_SYNCED) {
    showGoogleNote("Its events stay in Hodie, but stop syncing with Google.");
  } else if (googleSelect.value !== NOT_SYNCED && googleSelect.value !== initialGoogle) {
    showGoogleNote("Events in Hodie and on Google will be merged: each side gets the other's events.");
  } else {
    googleNote.hidden = true;
  }
});

form.addEventListener("submit", async (event) => {
  event.preventDefault();
  const name = nameInput.value.trim();
  if (!name) return showError(errorEl, "Please give the calendar a name.");
  try {
    let id: string;
    if (editing) {
      await invoke("update_calendar", { id: editing.id, name, color: chosenColor(), visible: editing.visible });
      id = editing.id;
    } else {
      id = (await invoke<CalendarInfo>("create_calendar", { name, color: chosenColor() })).id;
    }
    const chosen = googleField.hidden ? initialGoogle : googleSelect.value;
    if (chosen !== initialGoogle) {
      await invoke("set_calendar_google", {
        calendarId: id,
        googleId: chosen === NOT_SYNCED || chosen === NEW_GOOGLE ? null : chosen,
        createNew: chosen === NEW_GOOGLE,
      });
    }
    dialog.close();
  } catch (err) {
    showError(errorEl, err);
  }
});

byId<HTMLButtonElement>("cal-cancel").addEventListener("click", () => dialog.close());

// ---- Deleting ------------------------------------------------------------------------

deleteButton.addEventListener("click", () => {
  if (!editing) return;
  const target = editing;
  deleteHeading.textContent = `Delete "${target.name}"`;
  fillCalendarSelect(moveTo, [], isWritable);
  // Can't move events into the calendar being deleted.
  moveTo.querySelector(`option[value="${CSS.escape(target.id)}"]`)?.remove();
  deleteError.hidden = true;
  deleteDialog.showModal();
});

byId<HTMLButtonElement>("delete-calendar-cancel").addEventListener("click", () => deleteDialog.close());

byId<HTMLButtonElement>("delete-calendar-confirm").addEventListener("click", async () => {
  if (!editing) return;
  const mode = deleteDialog.querySelector<HTMLInputElement>('input[name="delete-mode"]:checked')?.value;
  try {
    await invoke("delete_calendar", { id: editing.id, moveTo: mode === "move" ? moveTo.value : null });
    deleteDialog.close();
    dialog.close();
  } catch (err) {
    showError(deleteError, err);
  }
});
