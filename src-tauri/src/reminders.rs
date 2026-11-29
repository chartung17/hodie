//! Reminder data, storage, and the "what's due right now?" logic.
//!
//! Design rule: a reminder is never "fired" at an exact moment. Instead every
//! reminder carries its own state (pending, snoozed until some time, or
//! dismissed), and the app regularly asks "which reminders have reached their
//! time and haven't been dismissed?". That question has the same answer
//! whether the app has been running all along or the computer was asleep or
//! off when the reminder came due, so reminders can be late but never lost.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// A point in time as milliseconds since the Unix epoch (UTC). This is the
/// same representation JavaScript's `Date.getTime()` uses, so values can be
/// passed to and from the frontend unchanged.
pub type Millis = i64;

/// The current time.
pub fn now_ms() -> Millis {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as Millis)
        .unwrap_or(0)
}

/// Longest snooze allowed: one week.
pub const MAX_SNOOZE_MINUTES: u32 = 7 * 24 * 60;

/// Longest reminder title allowed.
pub const MAX_TITLE_CHARS: usize = 200;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reminder {
    pub id: String,
    pub title: String,
    /// When the reminder should first appear.
    pub remind_at: Millis,
    /// If the reminder was snoozed, when it should appear again.
    #[serde(default)]
    pub snoozed_until: Option<Millis>,
    /// Dismissed reminders never appear again.
    #[serde(default)]
    pub dismissed: bool,
}

impl Reminder {
    /// The time this reminder should (next) appear.
    pub fn show_at(&self) -> Millis {
        self.snoozed_until.unwrap_or(self.remind_at)
    }

    /// A reminder is due once its time has come, for as long as it hasn't
    /// been dismissed. There is deliberately no cut-off: a reminder that came
    /// due while the computer was asleep, even one whose event is long over,
    /// is still shown.
    pub fn is_due(&self, now: Millis) -> bool {
        !self.dismissed && self.show_at() <= now
    }
}

/// What's written to disk. `version` lets future releases change the format
/// and still read old files.
#[derive(Debug, Serialize, Deserialize)]
struct StoreFile {
    version: u32,
    reminders: Vec<Reminder>,
}

const STORE_VERSION: u32 = 1;

/// All reminders, saved to a JSON file after every change.
pub struct ReminderStore {
    /// `None` keeps everything in memory only (used by tests).
    path: Option<PathBuf>,
    reminders: Vec<Reminder>,
}

impl ReminderStore {
    /// A store that is never saved to disk.
    #[cfg(test)]
    pub fn in_memory() -> Self {
        Self { path: None, reminders: Vec::new() }
    }

    /// Load reminders from `path`. A missing file means "no reminders yet".
    /// An unreadable or damaged file is set aside (renamed, not deleted) so
    /// its contents can be recovered by hand, and Hodie starts fresh.
    pub fn load(path: PathBuf) -> Self {
        let reminders = match fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str::<StoreFile>(&text) {
                Ok(file) => file.reminders,
                Err(err) => {
                    let backup = set_aside(&path);
                    eprintln!(
                        "Hodie: couldn't read {} ({err}); moved it to {} and started fresh",
                        path.display(),
                        backup.display()
                    );
                    Vec::new()
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(err) => {
                eprintln!("Hodie: couldn't open {} ({err}); starting fresh", path.display());
                Vec::new()
            }
        };
        Self { path: Some(path), reminders }
    }

    /// Write all reminders to disk. Writes to a temporary file first and then
    /// swaps it in, so a crash or power cut mid-save can't leave a half-written
    /// file behind.
    fn save(&self) -> Result<(), String> {
        let Some(path) = &self.path else { return Ok(()) };
        let file = StoreFile { version: STORE_VERSION, reminders: self.reminders.clone() };
        let json = serde_json::to_string_pretty(&file).map_err(|e| e.to_string())?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, json).map_err(|e| format!("Couldn't save reminders: {e}"))?;
        fs::rename(&tmp, path).map_err(|e| format!("Couldn't save reminders: {e}"))?;
        Ok(())
    }

    /// Every reminder that hasn't been dismissed, soonest first.
    pub fn active(&self) -> Vec<Reminder> {
        let mut list: Vec<Reminder> =
            self.reminders.iter().filter(|r| !r.dismissed).cloned().collect();
        list.sort_by_key(|r| r.show_at());
        list
    }

    /// Every reminder that is due at `now`, oldest first.
    pub fn due(&self, now: Millis) -> Vec<Reminder> {
        let mut list: Vec<Reminder> =
            self.reminders.iter().filter(|r| r.is_due(now)).cloned().collect();
        list.sort_by_key(|r| r.show_at());
        list
    }

    pub fn add(&mut self, title: &str, remind_at: Millis) -> Result<Reminder, String> {
        let title = title.trim();
        if title.is_empty() {
            return Err("Please give the reminder a title.".into());
        }
        if title.chars().count() > MAX_TITLE_CHARS {
            return Err(format!("Titles can be at most {MAX_TITLE_CHARS} characters."));
        }
        let reminder = Reminder {
            id: new_id(),
            title: title.to_string(),
            remind_at,
            snoozed_until: None,
            dismissed: false,
        };
        self.reminders.push(reminder.clone());
        self.save()?;
        Ok(reminder)
    }

    pub fn delete(&mut self, id: &str) -> Result<(), String> {
        let before = self.reminders.len();
        self.reminders.retain(|r| r.id != id);
        if self.reminders.len() == before {
            return Err("That reminder no longer exists.".into());
        }
        self.save()
    }

    pub fn dismiss(&mut self, id: &str) -> Result<(), String> {
        self.find_mut(id)?.dismissed = true;
        self.save()
    }

    /// Dismiss everything that is due at `now`. Reminders that aren't due yet
    /// are left alone.
    pub fn dismiss_all_due(&mut self, now: Millis) -> Result<(), String> {
        for r in self.reminders.iter_mut().filter(|r| r.is_due(now)) {
            r.dismissed = true;
        }
        self.save()
    }

    /// Hide a reminder until `minutes` after `now`.
    pub fn snooze(&mut self, id: &str, minutes: u32, now: Millis) -> Result<(), String> {
        if minutes == 0 || minutes > MAX_SNOOZE_MINUTES {
            return Err("Snooze must be between 1 minute and 1 week.".into());
        }
        self.find_mut(id)?.snoozed_until = Some(now + Millis::from(minutes) * 60_000);
        self.save()
    }

    fn find_mut(&mut self, id: &str) -> Result<&mut Reminder, String> {
        self.reminders
            .iter_mut()
            .find(|r| r.id == id)
            .ok_or_else(|| "That reminder no longer exists.".to_string())
    }
}

/// A unique id: the current time plus a counter, in hex.
fn new_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    format!("{:x}-{:x}", now_ms(), COUNTER.fetch_add(1, Ordering::Relaxed))
}

/// Rename a damaged file to `<name>.corrupt-<time>` and return the new path.
fn set_aside(path: &Path) -> PathBuf {
    let backup = path.with_extension(format!("json.corrupt-{}", now_ms()));
    let _ = fs::rename(path, &backup);
    backup
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: Millis = 60_000;
    const HOUR: Millis = 60 * MINUTE;

    #[test]
    fn not_due_before_its_time() {
        let mut store = ReminderStore::in_memory();
        store.add("Call Mom", 10 * HOUR).unwrap();
        assert!(store.due(10 * HOUR - 1).is_empty());
    }

    #[test]
    fn due_once_its_time_comes() {
        let mut store = ReminderStore::in_memory();
        store.add("Call Mom", 10 * HOUR).unwrap();
        assert_eq!(store.due(10 * HOUR).len(), 1);
    }

    /// The bug that started this project: an 8:00 event with a 15-minute
    /// reminder (7:45), and the computer asleep from 7:45 until 9:30. The
    /// reminder must still appear when the computer wakes up.
    #[test]
    fn reminder_missed_during_sleep_still_appears_after_waking() {
        let mut store = ReminderStore::in_memory();
        let seven_45 = 7 * HOUR + 45 * MINUTE;
        let nine_30 = 9 * HOUR + 30 * MINUTE;
        store.add("Event at 8:00", seven_45).unwrap();

        let due = store.due(nine_30);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].title, "Event at 8:00");
    }

    #[test]
    fn stays_due_until_dismissed() {
        let mut store = ReminderStore::in_memory();
        let r = store.add("Pay rent", HOUR).unwrap();
        assert_eq!(store.due(30 * 24 * HOUR).len(), 1, "still due a month later");

        store.dismiss(&r.id).unwrap();
        assert!(store.due(30 * 24 * HOUR).is_empty());
        assert!(store.active().is_empty());
    }

    #[test]
    fn snoozed_reminder_hides_then_comes_back() {
        let mut store = ReminderStore::in_memory();
        let r = store.add("Stretch", HOUR).unwrap();

        store.snooze(&r.id, 10, HOUR).unwrap();
        assert!(store.due(HOUR + 9 * MINUTE).is_empty());
        assert_eq!(store.due(HOUR + 10 * MINUTE).len(), 1);
    }

    #[test]
    fn snooze_rejects_silly_lengths() {
        let mut store = ReminderStore::in_memory();
        let r = store.add("Stretch", HOUR).unwrap();
        assert!(store.snooze(&r.id, 0, HOUR).is_err());
        assert!(store.snooze(&r.id, MAX_SNOOZE_MINUTES + 1, HOUR).is_err());
    }

    #[test]
    fn dismiss_all_only_touches_due_reminders() {
        let mut store = ReminderStore::in_memory();
        store.add("Due", HOUR).unwrap();
        store.add("Not yet", 3 * HOUR).unwrap();

        store.dismiss_all_due(2 * HOUR).unwrap();
        let left = store.active();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].title, "Not yet");
    }

    #[test]
    fn due_list_is_oldest_first() {
        let mut store = ReminderStore::in_memory();
        store.add("Second", 2 * HOUR).unwrap();
        store.add("First", HOUR).unwrap();
        let titles: Vec<String> = store.due(3 * HOUR).into_iter().map(|r| r.title).collect();
        assert_eq!(titles, ["First", "Second"]);
    }

    #[test]
    fn rejects_blank_and_overlong_titles() {
        let mut store = ReminderStore::in_memory();
        assert!(store.add("   ", HOUR).is_err());
        assert!(store.add(&"x".repeat(MAX_TITLE_CHARS + 1), HOUR).is_err());
    }

    #[test]
    fn unknown_ids_are_errors() {
        let mut store = ReminderStore::in_memory();
        assert!(store.dismiss("nope").is_err());
        assert!(store.delete("nope").is_err());
        assert!(store.snooze("nope", 5, 0).is_err());
    }

    fn temp_file(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hodie-test-{name}-{}", new_id()));
        fs::create_dir_all(&dir).unwrap();
        dir.join("reminders.json")
    }

    #[test]
    fn changes_survive_a_restart() {
        let path = temp_file("restart");
        {
            let mut store = ReminderStore::load(path.clone());
            let a = store.add("Keep", HOUR).unwrap();
            let b = store.add("Dismiss me", HOUR).unwrap();
            store.snooze(&a.id, 30, HOUR).unwrap();
            store.dismiss(&b.id).unwrap();
        }
        let store = ReminderStore::load(path.clone());
        let active = store.active();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].title, "Keep");
        assert_eq!(active[0].snoozed_until, Some(HOUR + 30 * MINUTE));
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn damaged_file_is_set_aside_not_deleted() {
        let path = temp_file("corrupt");
        fs::write(&path, "{ this is not json").unwrap();

        let store = ReminderStore::load(path.clone());
        assert!(store.active().is_empty());

        let dir = path.parent().unwrap();
        let backups: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".corrupt-"))
            .collect();
        assert_eq!(backups.len(), 1, "the damaged file should be kept as a backup");
        let _ = fs::remove_dir_all(dir);
    }
}
