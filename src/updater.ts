// Automatic updates: the sidebar banner when a new version is ready,
// and the Updates section in Settings.

import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { byId, el } from "./shared";

export interface UpdateStatus {
  available: boolean;
  currentVersion: string;
  checking: boolean;
  checked: boolean;
  downloading: boolean;
  updateVersion: string | null;
  error: string | null;
}

let status: UpdateStatus = {
  available: false,
  currentVersion: "",
  checking: false,
  checked: false,
  downloading: false,
  updateVersion: null,
  error: null,
};

const sidebarBox = byId<HTMLDivElement>("update-box");
const sidebarText = byId<HTMLParagraphElement>("update-text");
const sidebarButton = byId<HTMLButtonElement>("update-install");
const settingsBox = byId<HTMLDivElement>("update-settings");

function button(label: string, onClick: () => void, primary = false, disabled = false): HTMLButtonElement {
  const b = el("button", primary ? "primary" : undefined, label);
  b.type = "button";
  b.disabled = disabled;
  b.addEventListener("click", onClick);
  return b;
}

function renderSidebar(): void {
  const s = status;
  sidebarBox.hidden = !s.updateVersion && !s.downloading;
  if (sidebarBox.hidden) return;
  sidebarText.textContent = s.downloading
    ? "Updating Hodie…"
    : `Hodie ${s.updateVersion} is available.`;
  sidebarButton.textContent = s.downloading ? "Updating…" : "Update and restart";
  sidebarButton.disabled = s.downloading;
}

function renderSettings(): void {
  const s = status;
  const parts: HTMLElement[] = [];
  if (s.currentVersion) {
    parts.push(el("p", undefined, `Hodie ${s.currentVersion}`));
  }

  if (!s.available) {
    parts.push(
      el(
        "p",
        "muted small",
        "Auto-updates aren't set up in this copy of Hodie. (See \"Auto-updates\" in the README.)",
      ),
    );
  } else if (s.downloading) {
    parts.push(el("p", "muted small", "Downloading and installing update…"));
  } else if (s.updateVersion) {
    parts.push(el("p", undefined, `Hodie ${s.updateVersion} is available.`));
    const row = el("div", "button-row");
    row.append(button("Update and restart", () => void invoke("install_update"), true));
    parts.push(row);
  } else {
    if (s.checked && !s.error) {
      parts.push(el("p", "muted small", "Hodie is up to date."));
    }
    const row = el("div", "button-row");
    row.append(
      button(
        s.checking ? "Checking…" : "Check for updates",
        () => void invoke("check_for_update").catch(() => {}),
        false,
        s.checking,
      ),
    );
    parts.push(row);
  }

  if (s.error) {
    parts.push(el("p", "error", s.error));
  }
  settingsBox.replaceChildren(...parts);
}

function setStatus(next: UpdateStatus): void {
  status = next;
  renderSidebar();
  renderSettings();
}

sidebarButton.addEventListener("click", () => {
  void invoke("install_update").catch(() => {});
});

export async function initUpdater(): Promise<void> {
  await listen<UpdateStatus>("update-status-changed", (event) => setStatus(event.payload));
  setStatus(await invoke<UpdateStatus>("update_status"));
}
