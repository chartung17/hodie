// The sidebar: the list of calendars with show/hide checkboxes, and the
// dialogs for adding, editing and deleting calendars.

import { invoke } from "@tauri-apps/api/core";
import { calendars, fillCalendarSelect, onCalendarsChanged, PALETTE, type CalendarInfo } from "./calendars";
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
  dialog.showModal();
  nameInput.focus();
}

form.addEventListener("submit", async (event) => {
  event.preventDefault();
  const name = nameInput.value.trim();
  if (!name) return showError(errorEl, "Please give the calendar a name.");
  try {
    if (editing) {
      await invoke("update_calendar", { id: editing.id, name, color: chosenColor(), visible: editing.visible });
    } else {
      await invoke("create_calendar", { name, color: chosenColor() });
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
  fillCalendarSelect(moveTo);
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
