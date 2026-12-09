//! Hodie's app shell: windows, the system tray, plugins, the commands the
//! frontend can call, and the background loop that checks for due reminders.

mod calendar;
mod reminders;
mod google;
mod ics;
mod store;
mod updater;

use calendar::{CalendarInfo, EventDetails, EventInput, Millis, Occurrence, now_ms};
use reminders::DueReminder;
use std::collections::HashSet;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
use store::{CalendarStore, ImportSummary};
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, State, WindowEvent};
use tauri_plugin_autostart::MacosLauncher;
use tauri_plugin_window_state::{AppHandleExt, StateFlags};

/// Window labels, as set in `tauri.conf.json`.
const MAIN_WINDOW: &str = "main";
const REMINDERS_WINDOW: &str = "reminders";

/// How often to check for due reminders. A reminder can appear up to this
/// long after its time, including right after the computer wakes up.
const CHECK_INTERVAL: Duration = Duration::from_secs(15);

/// Passed to Hodie when it's launched at login, so it starts hidden in the tray.
const AUTOSTART_FLAG: &str = "--autostart";

/// Events sent to the windows so they refresh.
const REMINDERS_CHANGED: &str = "reminders-changed";
const CALENDAR_CHANGED: &str = "calendar-changed";
const SETTINGS_CHANGED: &str = "settings-changed";

pub(crate) struct AppState {
    pub(crate) store: Mutex<CalendarStore>,
    /// Ids of the reminders that were due at the last check. Used to pop up
    /// the reminders window only when something *new* comes due, so a window
    /// you've minimized stays minimized until there's a new reminder.
    due_at_last_check: Mutex<HashSet<String>>,
    pub(crate) google: google::GoogleState,
    pub(crate) updater: updater::UpdaterState,
}

impl AppState {
    pub(crate) fn store(&self) -> MutexGuard<'_, CalendarStore> {
        // A poisoned lock means some other code panicked while holding it;
        // the data itself is still usable, so carry on with it.
        self.store.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Show a window, bringing it back if it's hidden or minimized.
fn show_window(app: &AppHandle, label: &str) {
    if let Some(window) = app.get_webview_window(label) {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

pub(crate) fn show_reminders_window(app: &AppHandle) {
    show_window(app, REMINDERS_WINDOW);
}

/// Hide the reminders window if nothing is due and no sync-stopped alert is showing.
pub(crate) fn maybe_hide_reminders_window(app: &AppHandle) {
    if google::has_sync_alert(app) {
        return;
    }
    let state = app.state::<AppState>();
    if state.store().due(now_ms()).is_empty() {
        save_window_state(app);
        if let Some(window) = app.get_webview_window(REMINDERS_WINDOW) {
            let _ = window.hide();
        }
    }
}

/// What a check should do, given what was due last time and what's due now.
#[derive(Debug, PartialEq)]
struct CheckOutcome {
    /// The set of due reminders changed, so the windows should refresh.
    changed: bool,
    /// At least one reminder newly came due, so pop up the reminders window
    /// (even if the user had minimized it).
    pop_up: bool,
    /// Nothing is due any more, so the reminders window can be put away.
    hide: bool,
}

fn compare_due(last: &HashSet<String>, now: &HashSet<String>) -> CheckOutcome {
    let changed = last != now;
    let pop_up = now.iter().any(|id| !last.contains(id));
    CheckOutcome { changed, pop_up, hide: changed && now.is_empty() }
}

/// Record reminders whose time has come, update the windows, and pop up the
/// reminders window if anything newly came due. Runs every `CHECK_INTERVAL`
/// and after every change.
fn check_reminders(app: &AppHandle) {
    let state = app.state::<AppState>();
    let now = now_ms();
    let due_now: HashSet<String> = {
        let mut store = state.store();
        if let Err(err) = store.check_reminders(now) {
            eprintln!("Hodie: {err}");
        }
        store.due(now).into_iter().map(|r| r.id).collect()
    };

    let outcome = {
        let mut last = state.due_at_last_check.lock().unwrap_or_else(|e| e.into_inner());
        let outcome = compare_due(&last, &due_now);
        *last = due_now;
        outcome
    };

    if outcome.changed {
        let _ = app.emit(REMINDERS_CHANGED, ());
    }
    if outcome.pop_up {
        show_window(app, REMINDERS_WINDOW);
    } else if outcome.hide && !google::has_sync_alert(app) {
        // Everything was dismissed or snoozed: put the window away.
        save_window_state(app);
        if let Some(window) = app.get_webview_window(REMINDERS_WINDOW) {
            let _ = window.hide();
        }
    }
}

/// Call after any change to events made in Hodie.
fn calendar_changed(app: &AppHandle) {
    refresh_windows(app);
    google::request_sync(app);
}

/// Update the windows after events changed (in Hodie or from a sync).
pub(crate) fn refresh_windows(app: &AppHandle) {
    let _ = app.emit(CALENDAR_CHANGED, ());
    reminders_changed(app);
}

/// Call after any change to reminders.
fn reminders_changed(app: &AppHandle) {
    let _ = app.emit(REMINDERS_CHANGED, ());
    check_reminders(app);
}

// ---- Commands the frontend can call -------------------------------------

/// Every occurrence that overlaps the span from `start` to `end`.
#[tauri::command]
fn list_occurrences(state: State<'_, AppState>, start: Millis, end: Millis) -> Vec<Occurrence> {
    state.store().occurrences(start, end)
}

#[tauri::command]
fn get_event(state: State<'_, AppState>, id: String) -> Result<EventDetails, String> {
    state.store().details(&id)
}

#[tauri::command]
fn create_event(app: AppHandle, state: State<'_, AppState>, input: EventInput) -> Result<EventDetails, String> {
    let details = state.store().create_event(&input, &calendar::system_time_zone(), now_ms())?;
    calendar_changed(&app);
    Ok(details)
}

/// Change an event (all occurrences, if it repeats). `from_occurrence` is
/// the original start of the occurrence it was opened from, if any.
#[tauri::command]
fn update_event(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    input: EventInput,
    from_occurrence: Option<String>,
) -> Result<EventDetails, String> {
    let details = state.store().update_event(&id, &input, from_occurrence.as_deref(), now_ms())?;
    calendar_changed(&app);
    Ok(details)
}

/// Change just one occurrence of a repeating event.
#[tauri::command]
fn update_occurrence(
    app: AppHandle,
    state: State<'_, AppState>,
    series_id: String,
    original_start: String,
    input: EventInput,
) -> Result<EventDetails, String> {
    let details = state.store().update_occurrence(&series_id, &original_start, &input, now_ms())?;
    calendar_changed(&app);
    Ok(details)
}

#[tauri::command]
fn delete_event(app: AppHandle, state: State<'_, AppState>, id: String) -> Result<(), String> {
    state.store().delete_event(&id, now_ms())?;
    calendar_changed(&app);
    Ok(())
}

#[tauri::command]
fn delete_occurrence(
    app: AppHandle,
    state: State<'_, AppState>,
    series_id: String,
    original_start: String,
) -> Result<(), String> {
    state.store().delete_occurrence(&series_id, &original_start, now_ms())?;
    calendar_changed(&app);
    Ok(())
}

#[tauri::command]
fn delete_following_occurrences(
    app: AppHandle,
    state: State<'_, AppState>,
    series_id: String,
    original_start: String,
) -> Result<(), String> {
    state.store().delete_following_occurrences(&series_id, &original_start, now_ms())?;
    calendar_changed(&app);
    Ok(())
}

#[tauri::command]
fn get_settings(state: State<'_, AppState>) -> store::Settings {
    state.store().settings()
}

#[tauri::command]
fn set_settings(app: AppHandle, state: State<'_, AppState>, settings: store::Settings) -> Result<(), String> {
    state.store().set_settings(settings)?;
    let _ = app.emit(SETTINGS_CHANGED, ());
    Ok(())
}

#[tauri::command]
fn list_calendars(state: State<'_, AppState>) -> Vec<CalendarInfo> {
    state.store().calendars()
}

#[tauri::command]
fn create_calendar(app: AppHandle, state: State<'_, AppState>, name: String, color: String) -> Result<CalendarInfo, String> {
    let calendar = state.store().create_calendar(&name, &color)?;
    calendar_changed(&app);
    Ok(calendar)
}

#[tauri::command]
fn update_calendar(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    name: String,
    color: String,
    visible: bool,
) -> Result<CalendarInfo, String> {
    let calendar = state.store().update_calendar(&id, &name, &color, visible)?;
    calendar_changed(&app);
    Ok(calendar)
}

/// Delete a calendar, moving its events to `move_to` or (if `None`) deleting them.
#[tauri::command]
fn delete_calendar(app: AppHandle, state: State<'_, AppState>, id: String, move_to: Option<String>) -> Result<(), String> {
    state.store().delete_calendar(&id, move_to.as_deref())?;
    calendar_changed(&app);
    Ok(())
}

/// Largest .ics file Hodie will import.
const MAX_IMPORT_BYTES: u64 = 50 * 1024 * 1024;

/// Import an .ics file the user picked into a calendar (`None` = a new
/// calendar named after the file). `time_zone` is the one the calendar is
/// shown in, used for times in the file that don't name a time zone.
#[tauri::command]
fn import_ics(
    app: AppHandle,
    state: State<'_, AppState>,
    path: String,
    time_zone: Option<String>,
    calendar_id: Option<String>,
) -> Result<ImportSummary, String> {
    let size = std::fs::metadata(&path).map_err(|e| format!("Couldn't open the file: {e}"))?.len();
    if size > MAX_IMPORT_BYTES {
        return Err("That file is too large to import (over 50 MB).".into());
    }
    let bytes = std::fs::read(&path).map_err(|e| format!("Couldn't read the file: {e}"))?;
    let text = String::from_utf8_lossy(&bytes);
    let time_zone = time_zone.unwrap_or_else(calendar::system_time_zone);
    let summary = state.store().import_ics(&text, &time_zone, calendar_id.as_deref(), now_ms())?;
    calendar_changed(&app);
    Ok(summary)
}

/// Save one calendar (or all, for `None`) as an .ics file where the user
/// chose. Returns how many events were saved.
#[tauri::command]
fn export_ics(state: State<'_, AppState>, path: String, calendar_id: Option<String>) -> Result<usize, String> {
    let (text, count) = state.store().export_ics(calendar_id.as_deref(), now_ms())?;
    std::fs::write(&path, text).map_err(|e| format!("Couldn't save the file: {e}"))?;
    Ok(count)
}

/// Reminders that are due right now, oldest first.
#[tauri::command]
fn due_reminders(state: State<'_, AppState>) -> Vec<DueReminder> {
    state.store().due(now_ms())
}

#[tauri::command]
fn dismiss_reminder(app: AppHandle, state: State<'_, AppState>, id: String) -> Result<(), String> {
    state.store().dismiss(&id)?;
    reminders_changed(&app);
    Ok(())
}

#[tauri::command]
fn dismiss_all_reminders(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    state.store().dismiss_all_due(now_ms())?;
    reminders_changed(&app);
    Ok(())
}

#[tauri::command]
fn snooze_reminder(app: AppHandle, state: State<'_, AppState>, id: String, minutes: u32) -> Result<(), String> {
    state.store().snooze(&id, minutes, now_ms())?;
    reminders_changed(&app);
    Ok(())
}

#[tauri::command]
fn snooze_all_reminders(app: AppHandle, state: State<'_, AppState>, minutes: u32) -> Result<(), String> {
    state.store().snooze_all_due(minutes, now_ms())?;
    reminders_changed(&app);
    Ok(())
}

// ---- Window size and position ------------------------------------------------

/// What Hodie remembers about each window between runs. Whether a window is
/// showing is left out: Hodie decides that itself (the main window starts
/// hidden when Hodie starts with your computer).
fn window_state_flags() -> StateFlags {
    StateFlags::all() - StateFlags::VISIBLE
}

/// Save every window's size and position now, not only when Hodie quits, so
/// they're kept even if the computer shuts down with Hodie still running.
pub(crate) fn save_window_state(app: &AppHandle) {
    if let Err(err) = app.save_window_state(window_state_flags()) {
        eprintln!("Couldn't save the window size and position: {err}");
    }
}

// ---- Tray ---------------------------------------------------------------

fn build_tray(app: &AppHandle) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open", "Open Hodie", true, None::<&str>)?;
    let reminders = MenuItem::with_id(app, "reminders", "Show reminders", true, None::<&str>)?;
    let separator = PredefinedMenuItem::separator(app)?;
    let quit = MenuItem::with_id(app, "quit", "Quit Hodie", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &reminders, &separator, &quit])?;

    let tray = TrayIconBuilder::with_id("main")
        .tooltip("Hodie")
        .menu(&menu)
        // Left-click opens the app; right-click shows the menu.
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "open" => show_window(app, MAIN_WINDOW),
            "reminders" => show_window(app, REMINDERS_WINDOW),
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_window(tray.app_handle(), MAIN_WINDOW);
            }
        })
        // A simpler version of the logo that stays readable at tray size.
        .icon(tauri::include_image!("icons/tray.png"));
    tray.build(app)?;
    Ok(())
}

/// Record panics in `crash.log` inside Hodie's app data folder, since release
/// builds on Windows don't attach a console window.
fn install_crash_log_hook(data_dir: std::path::PathBuf) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let log_path = data_dir.join("crash.log");
        let thread = std::thread::current();
        let thread_name = thread.name().unwrap_or("unnamed");
        let location = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "unknown location".to_string());
        let message = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "panic".to_string()
        };
        let entry = format!(
            "[{} ms] v{} panic on thread '{thread_name}' at {location}: {message}\n",
            now_ms(),
            env!("CARGO_PKG_VERSION"),
        );
        if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(&log_path) {
            use std::io::Write;
            let _ = file.write_all(entry.as_bytes());
        }
        previous(info);
    }));
}

// ---- Startup ------------------------------------------------------------

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        // Must be registered first: if Hodie is already running, launching it
        // again just brings up the existing window instead of a second copy.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_window(app, MAIN_WINDOW);
        }))
        .plugin(
            tauri_plugin_window_state::Builder::new()
                .with_state_flags(window_state_flags())
                .build(),
        )
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            Some(vec![AUTOSTART_FLAG]),
        ))
        .setup(|app| {
            let data_dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&data_dir)?;
            install_crash_log_hook(data_dir.clone());
            app.manage(AppState {
                store: Mutex::new(CalendarStore::load(&data_dir, now_ms())),
                due_at_last_check: Mutex::new(HashSet::new()),
                google: google::GoogleState::new(),
                updater: updater::UpdaterState::new(),
            });

            build_tray(app.handle())?;
            google::start(app.handle(), refresh_windows);
            updater::start(app.handle());

            // At login, start quietly in the tray; otherwise show the window.
            let started_at_login = std::env::args().any(|arg| arg == AUTOSTART_FLAG);
            if !started_at_login {
                show_window(app.handle(), MAIN_WINDOW);
            }

            // Check for due reminders now and then every CHECK_INTERVAL. After
            // the computer wakes from sleep, the next check (within
            // CHECK_INTERVAL) shows anything that came due in the meantime.
            let handle = app.handle().clone();
            std::thread::spawn(move || loop {
                check_reminders(&handle);
                std::thread::sleep(CHECK_INTERVAL);
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            // Closing a window normally hides it: Hodie keeps running in the
            // tray so reminders still appear, and you quit from the tray menu.
            // The "When I close the window" setting can make closing the main
            // window quit instead. Closing the reminders window always just
            // hides it.
            if let WindowEvent::Focused(false) = event {
                // Probably done moving or resizing it.
                save_window_state(window.app_handle());
            }
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let app = window.app_handle();
                save_window_state(app);
                let quit = window.label() == MAIN_WINDOW
                    && !app.state::<AppState>().store().settings().close_to_tray;
                if quit {
                    app.exit(0);
                } else {
                    let _ = window.hide();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            list_occurrences,
            get_event,
            create_event,
            update_event,
            update_occurrence,
            delete_event,
            delete_occurrence,
            delete_following_occurrences,
            import_ics,
            export_ics,
            get_settings,
            set_settings,
            list_calendars,
            create_calendar,
            update_calendar,
            delete_calendar,
            due_reminders,
            dismiss_reminder,
            dismiss_all_reminders,
            snooze_reminder,
            snooze_all_reminders,
            google::google_status,
            google::google_sign_in,
            google::google_cancel_sign_in,
            google::google_dismiss_sync_alert,
            google::google_sign_out,
            google::google_calendars,
            google::google_add_calendars,
            google::set_calendar_google,
            google::google_sync_now,
            updater::update_status,
            updater::check_for_update,
            updater::install_update,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Hodie");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(list: &[&str]) -> HashSet<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn nothing_due_does_nothing() {
        let outcome = compare_due(&ids(&[]), &ids(&[]));
        assert_eq!(outcome, CheckOutcome { changed: false, pop_up: false, hide: false });
    }

    #[test]
    fn new_reminder_pops_up_the_window() {
        let outcome = compare_due(&ids(&[]), &ids(&["a"]));
        assert!(outcome.changed && outcome.pop_up && !outcome.hide);
    }

    /// If you minimize the reminders window, it must not keep popping back up
    /// every 15 seconds for the same reminders.
    #[test]
    fn same_reminders_still_due_does_not_pop_up_again() {
        let outcome = compare_due(&ids(&["a", "b"]), &ids(&["a", "b"]));
        assert!(!outcome.changed && !outcome.pop_up);
    }

    /// ...but it does pop up when another reminder comes due.
    #[test]
    fn another_reminder_coming_due_pops_up_again() {
        let outcome = compare_due(&ids(&["a"]), &ids(&["a", "b"]));
        assert!(outcome.pop_up);
    }

    #[test]
    fn dismissing_one_of_several_refreshes_without_popping_up() {
        let outcome = compare_due(&ids(&["a", "b"]), &ids(&["b"]));
        assert!(outcome.changed && !outcome.pop_up && !outcome.hide);
    }

    #[test]
    fn dismissing_the_last_one_hides_the_window() {
        let outcome = compare_due(&ids(&["a"]), &ids(&[]));
        assert!(outcome.changed && !outcome.pop_up && outcome.hide);
    }
}
