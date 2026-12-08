//! Two-way sync with Google Calendar: sign-in, the background sync worker,
//! and the commands the Settings and calendar dialogs use.

pub mod api;
pub mod auth;
pub mod convert;
pub mod sync;

use crate::AppState;
use crate::calendar::{GoogleLink, Millis, now_ms};
use api::{GoogleCalendar, GoogleClient};
use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, mpsc};
use std::time::Duration;
use sync::ApiError;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_opener::OpenerExt;

/// Sent to the windows when the sign-in or sync status changes.
pub const STATUS_CHANGED: &str = "google-status-changed";
/// Sync this often even if nothing changed in Hodie (to pick up changes
/// made on Google, e.g. on your phone).
const SYNC_EVERY: Duration = Duration::from_secs(5 * 60);
/// After a change in Hodie, wait this long before syncing, so a burst of
/// changes goes in one sync.
const SETTLE: Duration = Duration::from_secs(3);

/// What the Settings dialog shows.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    /// This copy of Hodie was built with a Google client ID.
    pub available: bool,
    pub account: Option<String>,
    /// Hodie has a working sign-in for that account (false if, say, the
    /// saved sign-in couldn't be found and the user must sign in again).
    pub connected: bool,
    pub signing_in: bool,
    pub syncing: bool,
    pub last_synced: Option<Millis>,
    pub error: Option<String>,
    /// Sync stopped because the sign-in expired or was lost, and the user
    /// hasn't dismissed the alert or signed back in yet.
    pub sync_alert: bool,
}

enum Wake {
    /// Something changed in Hodie: sync in a moment.
    Soon,
    /// The user asked to sync now.
    Now,
}

pub struct GoogleState {
    client: Mutex<Option<GoogleClient>>,
    status: Mutex<Status>,
    wake: Mutex<Option<mpsc::Sender<Wake>>>,
    cancel_sign_in: AtomicBool,
}

impl GoogleState {
    pub fn new() -> Self {
        GoogleState {
            client: Mutex::new(None),
            status: Mutex::new(Status::default()),
            wake: Mutex::new(None),
            cancel_sign_in: AtomicBool::new(false),
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn current_status(app: &AppHandle) -> Status {
    let st = app.state::<AppState>();
    let mut status = lock(&st.google.status).clone();
    status.available = auth::available();
    status.account = st.store().google_account();
    status
}

fn update_status(app: &AppHandle, change: impl FnOnce(&mut Status)) {
    change(&mut lock(&app.state::<AppState>().google.status));
    let _ = app.emit(STATUS_CHANGED, current_status(app));
}

fn wake(app: &AppHandle, how: Wake) {
    if let Some(tx) = lock(&app.state::<AppState>().google.wake).as_ref() {
        let _ = tx.send(how);
    }
}

pub fn has_sync_alert(app: &AppHandle) -> bool {
    lock(&app.state::<AppState>().google.status).sync_alert
}

/// Ask for a sync soon, if any calendar is synced with Google. Called after
/// every change in Hodie.
pub fn request_sync(app: &AppHandle) {
    let linked = app.state::<AppState>().store().data().calendars.iter().any(|c| c.google.is_some());
    if linked {
        wake(app, Wake::Soon);
    }
}

/// Start the background sync. `refresh_windows` is called when the sync
/// changed something in Hodie.
pub fn start(app: &AppHandle, refresh_windows: fn(&AppHandle)) {
    let (tx, rx) = mpsc::channel();
    *lock(&app.state::<AppState>().google.wake) = Some(tx);
    let app = app.clone();
    std::thread::spawn(move || {
        // Pick up the sign-in saved in the system's password store.
        let st = app.state::<AppState>();
        if auth::available() && st.store().google_account().is_some() {
            match auth::keychain::load() {
                Some(token) => {
                    *lock(&st.google.client) = Some(GoogleClient::new(token, None));
                    update_status(&app, |s| s.connected = true);
                }
                None => {
                    update_status(&app, |s| {
                        s.error = Some("Please sign in to Google again.".into());
                        s.sync_alert = true;
                    });
                    crate::show_reminders_window(&app);
                }
            }
        }
        loop {
            run_sync(&app, refresh_windows);
            match rx.recv_timeout(SYNC_EVERY) {
                Ok(Wake::Soon) => {
                    std::thread::sleep(SETTLE);
                    while rx.try_recv().is_ok() {}
                }
                Ok(Wake::Now) => while rx.try_recv().is_ok() {},
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    });
}

/// Sync every linked calendar once.
fn run_sync(app: &AppHandle, refresh_windows: fn(&AppHandle)) {
    let st = app.state::<AppState>();
    let mut client_guard = lock(&st.google.client);
    let Some(client) = client_guard.as_mut() else { return };
    let linked: Vec<String> =
        st.store().data().calendars.iter().filter(|c| c.google.is_some()).map(|c| c.id.clone()).collect();
    if linked.is_empty() {
        return;
    }
    update_status(app, |s| s.syncing = true);

    let refresh_before = client.refresh_token().to_string();
    let mut changed = false;
    let mut stopped = false;
    let mut error: Option<String> = None;
    for id in linked {
        match sync::sync_calendar(client, &st.store, &id, now_ms()) {
            Ok(outcome) => {
                changed |= outcome.changed_locally;
                if let Some(e) = outcome.errors.first() {
                    error.get_or_insert(e.clone());
                    changed = true;
                }
            }
            Err(ApiError::Unauthorized) => {
                error = Some(ApiError::Unauthorized.describe());
                // The sign-in no longer works: stop trying until the user signs in again.
                *client_guard = None;
                stopped = true;
                break;
            }
            Err(e) => {
                let mut store = st.store();
                if let Some(link) = store.link_mut(&id) {
                    link.last_error = Some(e.describe());
                }
                let _ = store.persist();
                error.get_or_insert(e.describe());
                changed = true;
            }
        }
    }
    // Google sometimes hands out a new refresh token; keep it.
    let connected = match client_guard.as_ref() {
        Some(client) => {
            if client.refresh_token() != refresh_before {
                let _ = auth::keychain::save(client.refresh_token());
            }
            true
        }
        None => false,
    };
    drop(client_guard);

    let now = now_ms();
    update_status(app, |s| {
        s.syncing = false;
        s.connected = connected;
        s.last_synced = Some(now);
        s.error = error;
        if stopped {
            s.sync_alert = true;
        }
    });
    if stopped {
        crate::show_reminders_window(app);
    }
    if changed {
        refresh_windows(app);
    }
}

/// Run a blocking job (one that talks to Google) off the main thread.
async fn blocking<T: Send + 'static>(job: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(job).await.map_err(|e| e.to_string())?
}

/// Run `job` with the signed-in Google client.
fn with_client<T>(app: &AppHandle, job: impl FnOnce(&mut GoogleClient) -> Result<T, ApiError>) -> Result<T, String> {
    let st = app.state::<AppState>();
    let mut guard = lock(&st.google.client);
    let client = guard.as_mut().ok_or("Please sign in to Google first.")?;
    job(client).map_err(|e| e.describe())
}

fn link_for(calendar: &GoogleCalendar) -> GoogleLink {
    GoogleLink {
        calendar_id: calendar.id.clone(),
        name: calendar.name.clone(),
        read_only: calendar.read_only(),
        time_zone: calendar.time_zone.clone(),
        default_reminders: calendar.default_reminders.clone(),
        ..Default::default()
    }
}

// ---- Commands -------------------------------------------------------------

#[tauri::command]
pub fn google_status(app: AppHandle) -> Status {
    current_status(&app)
}

/// Sign in in the browser. Returns the account's email address.
#[tauri::command]
pub async fn google_sign_in(app: AppHandle) -> Result<String, String> {
    blocking(move || {
        let st = app.state::<AppState>();
        st.google.cancel_sign_in.store(false, Ordering::Relaxed);
        update_status(&app, |s| {
            s.signing_in = true;
            s.error = None;
        });
        let result: Result<String, String> = (|| {
            let open = |url: &str| app.opener().open_url(url, None::<&str>).map_err(|e| format!("Couldn't open your browser: {e}"));
            let tokens = auth::sign_in(open, &st.google.cancel_sign_in)?;
            let refresh = tokens
                .refresh_token
                .clone()
                .ok_or("Google didn't let Hodie stay signed in. Please try again.")?;
            let mut client = GoogleClient::new(refresh.clone(), Some(&tokens));
            let email = client.account_email().map_err(|e| e.describe())?;
            auth::keychain::save(&refresh)?;
            {
                let mut store = st.store();
                // A different account than before: disconnect the old one's calendars.
                if store.google_account().is_some_and(|a| a != email) {
                    store.set_google_account(None)?;
                }
                store.set_google_account(Some(email.clone()))?;
            }
            *lock(&st.google.client) = Some(client);
            Ok(email)
        })();
        update_status(&app, |s| {
            s.signing_in = false;
            match &result {
                Ok(_) => {
                    s.connected = true;
                    s.sync_alert = false;
                }
                Err(e) => s.error = Some(e.clone()),
            }
        });
        if result.is_ok() {
            crate::refresh_windows(&app);
            crate::maybe_hide_reminders_window(&app);
            wake(&app, Wake::Now);
        }
        result
    })
    .await
}

#[tauri::command]
pub fn google_cancel_sign_in(app: AppHandle) {
    app.state::<AppState>().google.cancel_sign_in.store(true, Ordering::Relaxed);
}

#[tauri::command]
pub fn google_dismiss_sync_alert(app: AppHandle) {
    update_status(&app, |s| s.sync_alert = false);
    crate::maybe_hide_reminders_window(&app);
}

/// Sign out: forget the sign-in and stop syncing. Events stay in Hodie.
#[tauri::command]
pub async fn google_sign_out(app: AppHandle) -> Result<(), String> {
    blocking(move || {
        let st = app.state::<AppState>();
        if let Some(client) = lock(&st.google.client).take() {
            auth::revoke(client.refresh_token());
        }
        auth::keychain::delete();
        st.store().set_google_account(None)?;
        update_status(&app, |s| *s = Status::default());
        crate::refresh_windows(&app);
        crate::maybe_hide_reminders_window(&app);
        Ok(())
    })
    .await
}

/// A Google calendar, and the Hodie calendar it's synced with (if any).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GoogleCalendarChoice {
    #[serde(flatten)]
    pub calendar: GoogleCalendar,
    pub read_only: bool,
    pub linked_to: Option<String>,
}

#[tauri::command]
pub async fn google_calendars(app: AppHandle) -> Result<Vec<GoogleCalendarChoice>, String> {
    blocking(move || {
        let calendars = with_client(&app, |c| c.list_calendars())?;
        let st = app.state::<AppState>();
        let store = st.store();
        Ok(calendars
            .into_iter()
            .map(|calendar| {
                let linked_to = store
                    .data()
                    .calendars
                    .iter()
                    .find(|h| h.google.as_ref().is_some_and(|g| g.calendar_id == calendar.id))
                    .map(|h| h.id.clone());
                GoogleCalendarChoice { read_only: calendar.read_only(), calendar, linked_to }
            })
            .collect())
    })
    .await
}

/// Add Google calendars to Hodie, each as a new Hodie calendar synced with it.
#[tauri::command]
pub async fn google_add_calendars(app: AppHandle, ids: Vec<String>) -> Result<(), String> {
    blocking(move || {
        let calendars = with_client(&app, |c| c.list_calendars())?;
        {
            let st = app.state::<AppState>();
            let mut store = st.store();
            for calendar in calendars.iter().filter(|c| ids.contains(&c.id)) {
                let already = store
                    .data()
                    .calendars
                    .iter()
                    .any(|h| h.google.as_ref().is_some_and(|g| g.calendar_id == calendar.id));
                if !already {
                    store.create_linked_calendar(&calendar.name, &calendar.color, link_for(calendar))?;
                }
            }
        }
        crate::refresh_windows(&app);
        wake(&app, Wake::Now);
        Ok(())
    })
    .await
}

/// Sync a Hodie calendar with a Google calendar: an existing one
/// (`google_id`), a new one named after the Hodie calendar (`create_new`),
/// or none (both empty) to stop syncing it.
#[tauri::command]
pub async fn set_calendar_google(
    app: AppHandle,
    calendar_id: String,
    google_id: Option<String>,
    create_new: bool,
) -> Result<(), String> {
    blocking(move || {
        let st = app.state::<AppState>();
        let (name, current) = {
            let store = st.store();
            let calendar = store
                .data()
                .calendars
                .iter()
                .find(|c| c.id == calendar_id)
                .ok_or("That calendar no longer exists.")?;
            (calendar.name.clone(), calendar.google.as_ref().map(|g| g.calendar_id.clone()))
        };
        let link = if create_new {
            let time_zone = crate::calendar::system_time_zone();
            Some(link_for(&with_client(&app, |c| c.create_calendar(&name, &time_zone))?))
        } else if let Some(google_id) = google_id {
            if current.as_deref() == Some(google_id.as_str()) {
                return Ok(()); // No change.
            }
            let calendars = with_client(&app, |c| c.list_calendars())?;
            let calendar = calendars
                .iter()
                .find(|c| c.id == google_id)
                .ok_or("That Google calendar no longer exists.")?;
            if calendar.read_only() {
                return Err("You can only view that Google calendar, so Hodie can't sync its events to it.".into());
            }
            let store = st.store();
            if let Some(other) = store
                .data()
                .calendars
                .iter()
                .find(|h| h.id != calendar_id && h.google.as_ref().is_some_and(|g| g.calendar_id == google_id))
            {
                return Err(format!("That Google calendar is already synced with \"{}\".", other.name));
            }
            Some(link_for(calendar))
        } else {
            None
        };
        st.store().set_google_link(&calendar_id, link)?;
        crate::refresh_windows(&app);
        wake(&app, Wake::Now);
        Ok(())
    })
    .await
}

#[tauri::command]
pub fn google_sync_now(app: AppHandle) {
    wake(&app, Wake::Now);
}
