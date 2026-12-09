//! Automatic updates from GitHub Releases.
//!
//! Release builds are compiled with `HODIE_UPDATER_PUBKEY` (from the
//! repository's GitHub secrets) and signed with the matching private key.
//! Hodie checks GitHub's `latest.json` shortly after startup and every 12
//! hours, or whenever the user clicks "Check for updates" in Settings.

use crate::AppState;
use serde::Serialize;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_updater::{Update, UpdaterExt};

/// Sent to the windows when the update status changes.
pub const STATUS_CHANGED: &str = "update-status-changed";

/// Where GitHub serves the latest release's updater manifest.
const ENDPOINT: &str = "https://github.com/chartung17/hodie/releases/latest/download/latest.json";

/// Wait a bit after startup before checking, so launch stays snappy.
const INITIAL_DELAY: Duration = Duration::from_secs(30);
/// Check again this often while Hodie is running in the tray.
const CHECK_EVERY: Duration = Duration::from_secs(12 * 60 * 60);

fn pubkey() -> Option<&'static str> {
    option_env!("HODIE_UPDATER_PUBKEY").map(str::trim).filter(|k| !k.is_empty())
}

pub fn available() -> bool {
    pubkey().is_some()
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateStatus {
    /// This copy of Hodie was built with an updater signing public key.
    pub available: bool,
    pub current_version: String,
    pub checking: bool,
    /// At least one check has finished cleanly during this run.
    pub checked: bool,
    pub downloading: bool,
    /// Set when a newer version is ready to install (e.g. "0.1.2").
    pub update_version: Option<String>,
    pub error: Option<String>,
}

impl Default for UpdateStatus {
    fn default() -> Self {
        Self {
            available: available(),
            current_version: env!("CARGO_PKG_VERSION").to_string(),
            checking: false,
            checked: false,
            downloading: false,
            update_version: None,
            error: None,
        }
    }
}

pub struct UpdaterState {
    status: Mutex<UpdateStatus>,
    pending: Mutex<Option<Update>>,
}

impl UpdaterState {
    pub fn new() -> Self {
        Self {
            status: Mutex::new(UpdateStatus::default()),
            pending: Mutex::new(None),
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn current_status(app: &AppHandle) -> UpdateStatus {
    lock(&app.state::<AppState>().updater.status).clone()
}

fn set_status(app: &AppHandle, change: impl FnOnce(&mut UpdateStatus)) -> UpdateStatus {
    let snapshot = {
        let st = app.state::<AppState>();
        let mut guard = lock(&st.updater.status);
        change(&mut guard);
        guard.clone()
    };
    let _ = app.emit(STATUS_CHANGED, snapshot.clone());
    snapshot
}

fn build_updater(app: &AppHandle) -> Result<tauri_plugin_updater::Updater, String> {
    let key = pubkey().ok_or("Auto-updates aren't set up in this copy of Hodie.")?;
    let endpoint = reqwest::Url::parse(ENDPOINT).map_err(|e| e.to_string())?;
    app.updater_builder()
        .pubkey(key)
        .endpoints(vec![endpoint])
        .map_err(|e| format!("Couldn't configure updater: {e}"))?
        .build()
        .map_err(|e| format!("Couldn't start updater: {e}"))
}

async fn run_check(app: &AppHandle, report_errors: bool) -> Result<UpdateStatus, String> {
    {
        let st = app.state::<AppState>();
        let guard = lock(&st.updater.status);
        if guard.checking || guard.downloading {
            return Ok(guard.clone());
        }
    }
    let updater = match build_updater(app) {
        Ok(u) => u,
        Err(err) => {
            if report_errors {
                set_status(app, |s| s.error = Some(err.clone()));
            }
            return Err(err);
        }
    };
    set_status(app, |s| {
        s.checking = true;
        if report_errors {
            s.error = None;
        }
    });

    match updater.check().await {
        Ok(Some(update)) => {
            let version = update.version.clone();
            *lock(&app.state::<AppState>().updater.pending) = Some(update);
            Ok(set_status(app, |s| {
                s.checking = false;
                s.checked = true;
                s.update_version = Some(version);
                s.error = None;
            }))
        }
        Ok(None) => {
            *lock(&app.state::<AppState>().updater.pending) = None;
            Ok(set_status(app, |s| {
                s.checking = false;
                s.checked = true;
                s.update_version = None;
                s.error = None;
            }))
        }
        Err(err) => {
            let msg = format!("Couldn't check for updates: {err}");
            set_status(app, |s| {
                s.checking = false;
                if report_errors {
                    s.error = Some(msg.clone());
                }
            });
            Err(msg)
        }
    }
}

/// Start periodic background update checks (if this build has a public key).
pub fn start(app: &AppHandle) {
    if !available() {
        return;
    }
    let handle = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(INITIAL_DELAY);
        loop {
            let _ = tauri::async_runtime::block_on(run_check(&handle, false));
            std::thread::sleep(CHECK_EVERY);
        }
    });
}

// ---- Commands -------------------------------------------------------------

#[tauri::command]
pub fn update_status(app: AppHandle) -> UpdateStatus {
    current_status(&app)
}

#[tauri::command]
pub async fn check_for_update(app: AppHandle) -> Result<UpdateStatus, String> {
    run_check(&app, true).await
}

#[tauri::command]
pub async fn install_update(app: AppHandle) -> Result<(), String> {
    {
        let st = app.state::<AppState>();
        let guard = lock(&st.updater.status);
        if guard.downloading {
            return Ok(());
        }
    }
    let update = {
        let st = app.state::<AppState>();
        lock(&st.updater.pending).take()
    };
    let update = match update {
        Some(u) => u,
        None => {
            let updater = build_updater(&app)?;
            updater
                .check()
                .await
                .map_err(|e| format!("Couldn't check for updates: {e}"))?
                .ok_or("Hodie is already up to date.")?
        }
    };

    set_status(&app, |s| {
        s.downloading = true;
        s.error = None;
    });
    crate::save_window_state(&app);

    if let Err(err) = update.download_and_install(|_, _| {}, || {}).await {
        let msg = format!("Couldn't install the update: {err}");
        set_status(&app, |s| {
            s.downloading = false;
            s.error = Some(msg.clone());
        });
        return Err(msg);
    }

    app.restart();
}
