//! Hodie's app shell: windows, the system tray, plugins, the commands the
//! frontend can call, and the background loop that checks for due reminders.

mod reminders;

use reminders::{now_ms, Millis, Reminder, ReminderStore};
use std::collections::HashSet;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, State, WindowEvent};
use tauri_plugin_autostart::MacosLauncher;

/// Window labels, as set in `tauri.conf.json`.
const MAIN_WINDOW: &str = "main";
const REMINDERS_WINDOW: &str = "reminders";

/// How often to check for due reminders. A reminder can appear up to this
/// long after its time, including right after the computer wakes up.
const CHECK_INTERVAL: Duration = Duration::from_secs(15);

/// Passed to Hodie when it's launched at login, so it starts hidden in the tray.
const AUTOSTART_FLAG: &str = "--autostart";

/// Event sent to the windows whenever reminders change, so they refresh.
const REMINDERS_CHANGED: &str = "reminders-changed";

struct AppState {
    store: Mutex<ReminderStore>,
    /// Ids of the reminders that were due at the last check. Used to pop up
    /// the reminders window only when something *new* comes due, so a window
    /// you've minimized stays minimized until there's a new reminder.
    due_at_last_check: Mutex<HashSet<String>>,
}

impl AppState {
    fn store(&self) -> MutexGuard<'_, ReminderStore> {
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

/// See what's due, update the windows, and pop up the reminders window if
/// anything newly came due. Runs every `CHECK_INTERVAL` and after every change.
fn check_reminders(app: &AppHandle) {
    let state = app.state::<AppState>();
    let due_now: HashSet<String> =
        state.store().due(now_ms()).into_iter().map(|r| r.id).collect();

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
    } else if outcome.hide {
        // Everything was dismissed or snoozed: put the window away.
        if let Some(window) = app.get_webview_window(REMINDERS_WINDOW) {
            let _ = window.hide();
        }
    }
}

/// Call after any change to the reminders.
fn reminders_changed(app: &AppHandle) {
    let _ = app.emit(REMINDERS_CHANGED, ());
    check_reminders(app);
}

// ---- Commands the frontend can call -------------------------------------

/// All reminders that haven't been dismissed, soonest first.
#[tauri::command]
fn list_reminders(state: State<'_, AppState>) -> Vec<Reminder> {
    state.store().active()
}

/// Reminders that are due right now, oldest first.
#[tauri::command]
fn due_reminders(state: State<'_, AppState>) -> Vec<Reminder> {
    state.store().due(now_ms())
}

#[tauri::command]
fn add_reminder(
    app: AppHandle,
    state: State<'_, AppState>,
    title: String,
    remind_at: Millis,
) -> Result<Reminder, String> {
    let reminder = state.store().add(&title, remind_at)?;
    reminders_changed(&app);
    Ok(reminder)
}

#[tauri::command]
fn delete_reminder(app: AppHandle, state: State<'_, AppState>, id: String) -> Result<(), String> {
    state.store().delete(&id)?;
    reminders_changed(&app);
    Ok(())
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
fn snooze_reminder(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    minutes: u32,
) -> Result<(), String> {
    state.store().snooze(&id, minutes, now_ms())?;
    reminders_changed(&app);
    Ok(())
}

// ---- Tray ---------------------------------------------------------------

fn build_tray(app: &AppHandle) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open", "Open Hodie", true, None::<&str>)?;
    let reminders = MenuItem::with_id(app, "reminders", "Show reminders", true, None::<&str>)?;
    let separator = PredefinedMenuItem::separator(app)?;
    let quit = MenuItem::with_id(app, "quit", "Quit Hodie", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &reminders, &separator, &quit])?;

    let mut tray = TrayIconBuilder::with_id("main")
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
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    Ok(())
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
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            Some(vec![AUTOSTART_FLAG]),
        ))
        .setup(|app| {
            let data_dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&data_dir)?;
            app.manage(AppState {
                store: Mutex::new(ReminderStore::load(data_dir.join("reminders.json"))),
                due_at_last_check: Mutex::new(HashSet::new()),
            });

            build_tray(app.handle())?;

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
            // Closing a window hides it; Hodie keeps running in the tray so
            // reminders still appear. Quit from the tray menu.
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .invoke_handler(tauri::generate_handler![
            list_reminders,
            due_reminders,
            add_reminder,
            delete_reminder,
            dismiss_reminder,
            dismiss_all_reminders,
            snooze_reminder,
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
