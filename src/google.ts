// Google Calendar: the sign-in and sync status in Settings, and the dialog
// for adding Google calendars to Hodie.

import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { byId, el, type GoogleStatus } from "./shared";

export type { GoogleStatus };

/** A Google calendar, and the Hodie calendar it's synced with (if any). */
export interface GoogleCalendarChoice {
  id: string;
  name: string;
  color: string;
  primary: boolean;
  readOnly: boolean;
  linkedTo: string | null;
}

let status: GoogleStatus = {
  available: false,
  account: null,
  connected: false,
  signingIn: false,
  syncing: false,
  lastSynced: null,
  error: null,
  syncAlert: false,
};
const listeners = new Set<() => void>();

export function googleStatus(): GoogleStatus {
  return status;
}

export function onGoogleStatus(listener: () => void): void {
  listeners.add(listener);
}

function setStatus(next: GoogleStatus): void {
  status = next;
  for (const listener of listeners) listener();
}

export async function loadGoogleCalendars(): Promise<GoogleCalendarChoice[]> {
  return invoke<GoogleCalendarChoice[]>("google_calendars");
}

/** "just now", "5 minutes ago", ... */
function ago(ms: number): string {
  const minutes = Math.round((Date.now() - ms) / 60_000);
  if (minutes < 1) return "just now";
  if (minutes === 1) return "1 minute ago";
  if (minutes < 60) return `${minutes} minutes ago`;
  const hours = Math.round(minutes / 60);
  return hours === 1 ? "1 hour ago" : `${hours} hours ago`;
}

// ---- The Settings section ---------------------------------------------------------

const PRIVACY_POLICY = "https://chartung17.github.io/hodie/privacy.html";

/** "Hodie talks to Google directly… Privacy policy", shown with every sign-in state. */
function privacyNote(): HTMLElement {
  const link = el("button", "link", "Privacy policy");
  link.type = "button";
  link.addEventListener("click", () => void invoke("plugin:opener|open_url", { url: PRIVACY_POLICY }));
  const note = el(
    "p",
    "muted small",
    "Hodie syncs directly between your computer and Google. Your calendar never goes to any other server. ",
  );
  note.append(link);
  return note;
}

const box = byId<HTMLDivElement>("google-box");
let localError: string | null = null;

function button(label: string, onClick: () => void, primary = false): HTMLButtonElement {
  const b = el("button", primary ? "primary" : undefined, label);
  b.type = "button";
  b.addEventListener("click", onClick);
  return b;
}

async function run(task: () => Promise<unknown>): Promise<void> {
  localError = null;
  try {
    await task();
  } catch (err) {
    localError = String(err);
  }
  renderBox();
}

function renderBox(): void {
  const s = status;
  const parts: HTMLElement[] = [];

  if (!s.available) {
    parts.push(
      el(
        "p",
        "muted small",
        "Google Calendar sync isn't set up in this copy of Hodie. (If you build Hodie yourself, see " +
          "\"Google Calendar sync\" in the README.)",
      ),
    );
  } else if (s.signingIn) {
    parts.push(el("p", undefined, "Finish signing in in your browser…"));
    parts.push(rowOf(button("Cancel", () => void invoke("google_cancel_sign_in"))));
  } else if (!s.account) {
    parts.push(el("p", "muted small", "Sync your Hodie calendars with Google Calendar, both ways."));
    parts.push(rowOf(button("Sign in with Google", () => void run(() => invoke("google_sign_in")), true)));
  } else if (!s.connected) {
    parts.push(el("p", undefined, `Signed in as ${s.account}, but Hodie needs you to sign in again to keep syncing.`));
    parts.push(
      rowOf(
        button("Sign in again", () => void run(() => invoke("google_sign_in")), true),
        button("Sign out", () => void run(() => invoke("google_sign_out"))),
      ),
    );
  } else {
    parts.push(el("p", undefined, `Signed in as ${s.account}`));
    const line = s.syncing ? "Syncing…" : s.lastSynced ? `Last synced ${ago(s.lastSynced)}.` : "Not synced yet.";
    parts.push(el("p", "muted small", line));
    parts.push(
      rowOf(
        button("Add Google calendars…", () => void openAddDialog()),
        button("Sync now", () => void invoke("google_sync_now")),
        button("Sign out", () => void run(() => invoke("google_sign_out"))),
      ),
    );
    parts.push(
      el(
        "p",
        "muted small",
        "To sync one of your Hodie calendars with Google, edit it (✎ in the sidebar) and choose a Google calendar.",
      ),
    );
  }
  // (The "sign in again" message above already covers that error.)
  const error = localError ?? (s.account && !s.connected ? null : s.error);
  if (error) parts.push(el("p", "error", error));
  if (s.available) parts.push(privacyNote());
  box.replaceChildren(...parts);
}

function rowOf(...items: HTMLElement[]): HTMLElement {
  const row = el("div", "button-row");
  row.append(...items);
  return row;
}

// ---- Adding Google calendars ------------------------------------------------------

const addDialog = byId<HTMLDialogElement>("google-add");
const addList = byId<HTMLDivElement>("google-add-list");
const addError = byId<HTMLParagraphElement>("google-add-error");
const addConfirm = byId<HTMLButtonElement>("google-add-confirm");

async function openAddDialog(): Promise<void> {
  addError.hidden = true;
  addList.replaceChildren(el("p", "muted", "Loading your Google calendars…"));
  addConfirm.disabled = true;
  addDialog.showModal();
  try {
    const choices = (await loadGoogleCalendars()).filter((c) => !c.linkedTo);
    if (choices.length === 0) {
      addList.replaceChildren(el("p", "muted", "All your Google calendars are already in Hodie."));
      return;
    }
    addList.replaceChildren(
      ...choices.map((c) => {
        const label = el("label", "checkbox google-choice");
        const box = el("input");
        box.type = "checkbox";
        box.value = c.id;
        box.checked = c.primary;
        box.style.accentColor = c.color;
        const name = el("span", undefined, c.name);
        label.append(box, name);
        if (c.readOnly) label.append(el("span", "muted small", "(view only)"));
        return label;
      }),
    );
    addConfirm.disabled = false;
  } catch (err) {
    addList.replaceChildren();
    addError.textContent = String(err);
    addError.hidden = false;
  }
}

addConfirm.addEventListener("click", async () => {
  const ids = [...addList.querySelectorAll<HTMLInputElement>("input:checked")].map((b) => b.value);
  if (ids.length === 0) return addDialog.close();
  addConfirm.disabled = true;
  try {
    await invoke("google_add_calendars", { ids });
    addDialog.close();
  } catch (err) {
    addError.textContent = String(err);
    addError.hidden = false;
  } finally {
    addConfirm.disabled = false;
  }
});

byId<HTMLButtonElement>("google-add-cancel").addEventListener("click", () => addDialog.close());

// ---- The sidebar's "Sync now" -------------------------------------------------

const syncBox = byId<HTMLDivElement>("sync-box");
const syncNow = byId<HTMLButtonElement>("sync-now");
const syncStatus = byId<HTMLParagraphElement>("sync-status");
const syncSignIn = byId<HTMLButtonElement>("sync-sign-in");
const syncCancel = byId<HTMLButtonElement>("sync-cancel");

function renderSidebar(): void {
  const s = status;
  syncBox.hidden = !s.available || !s.account;
  if (syncBox.hidden) return;
  syncNow.hidden = !s.connected;
  syncNow.disabled = s.syncing;
  syncSignIn.hidden = s.connected || s.signingIn;
  syncCancel.hidden = !s.signingIn;
  syncStatus.classList.toggle("error", !s.signingIn && (Boolean(s.error) || !s.connected));
  syncStatus.title = s.error ?? "";
  if (s.signingIn) syncStatus.textContent = "Finish signing in in your browser…";
  else if (!s.connected) syncStatus.textContent = "Google sync is stopped.";
  else if (s.syncing) syncStatus.textContent = "Syncing…";
  else if (s.error) syncStatus.textContent = "The last sync didn't work. Hover here for details.";
  else syncStatus.textContent = s.lastSynced ? `Last synced ${ago(s.lastSynced)}` : "Not synced yet";
}

syncNow.addEventListener("click", () => void invoke("google_sync_now"));
syncSignIn.addEventListener("click", () => void run(() => invoke("google_sign_in")));
syncCancel.addEventListener("click", () => void invoke("google_cancel_sign_in"));

// ---- Keeping up to date -------------------------------------------------------

export async function initGoogle(): Promise<void> {
  onGoogleStatus(renderBox);
  onGoogleStatus(renderSidebar);
  await listen<GoogleStatus>("google-status-changed", (event) => setStatus(event.payload));
  setStatus(await invoke<GoogleStatus>("google_status"));
  // Keep "Last synced 5 minutes ago" current.
  setInterval(() => {
    renderBox();
    renderSidebar();
  }, 30_000);
}
