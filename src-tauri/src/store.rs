//! Everything Hodie saves: events, reminder records, and how far reminders
//! have been checked. Stored as one JSON file in the app data folder.

use crate::calendar::{
    self, CalendarInfo, Event, EventDetails, EventInput, GoogleLink, MINUTE_MS, Millis, Occurrence, local_to_utc,
    parse_local, rule_is_hourly, truncate_rule, utc_from_ms, validate_calendar,
};
use crate::ics;
use crate::reminders::{self, DueReminder, Found, MAX_SNOOZE_MINUTES, ReminderInstance};
use chrono::{Duration, NaiveDateTime, Timelike};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const FILE_NAME: &str = "calendar.json";
/// Hodie 0.1 kept standalone reminders here; they're converted on first run.
const OLD_FILE_NAME: &str = "reminders.json";
const STORE_VERSION: u32 = 3;

/// The calendar existing events are put in when upgrading from a version
/// of Hodie that had only one.
const DEFAULT_CALENDAR_NAME: &str = "Personal";
const DEFAULT_CALENDAR_COLOR: &str = "#2f6fde";

/// Dismissed reminder records are kept this long (so they can't come back),
/// then cleaned up.
const KEEP_DISMISSED_MS: Millis = 30 * 24 * 60 * MINUTE_MS;
/// Save "checked until" at least this often even when nothing else changed.
const SAVE_PROGRESS_EVERY_MS: Millis = 5 * MINUTE_MS;

/// What happened during an import, to tell the user.
#[derive(Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportSummary {
    pub added: usize,
    pub updated: usize,
    pub skipped: usize,
    pub warnings: Vec<String>,
    /// The calendar new events went into.
    pub calendar_id: String,
}

/// An event deleted in Hodie that still has to be deleted on Google.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PendingDeletion {
    pub google_calendar_id: String,
    pub google_event_id: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StoreData {
    pub version: u32,
    /// Reminders due up to this time have already been recorded.
    pub checked_until: Millis,
    #[serde(default)]
    pub calendars: Vec<CalendarInfo>,
    pub events: Vec<Event>,
    pub reminders: Vec<ReminderInstance>,
    /// The Google account Hodie is signed in to, if any.
    #[serde(default)]
    pub google_account: Option<String>,
    #[serde(default)]
    pub pending_deletions: Vec<PendingDeletion>,
    #[serde(default)]
    pub settings: Settings,
}

/// App settings that Hodie keeps itself (starting at login is kept by the
/// operating system instead).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    /// Closing the main window keeps Hodie running in the tray (`true`), or
    /// quits it (`false`).
    pub close_to_tray: bool,
    /// Show reminders in a compact single-line layout so more fit at once.
    pub compact_reminders: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self { close_to_tray: true, compact_reminders: true }
    }
}

pub struct CalendarStore {
    /// `None` keeps everything in memory only (used by tests).
    path: Option<PathBuf>,
    data: StoreData,
    last_saved_checked_until: Millis,
}

fn check_snooze(minutes: u32) -> Result<(), String> {
    if minutes == 0 || minutes > MAX_SNOOZE_MINUTES {
        return Err("Snooze must be between 1 minute and 1 week.".into());
    }
    Ok(())
}

impl CalendarStore {
    #[cfg(test)]
    pub fn in_memory(now: Millis) -> Self {
        let mut store = Self { path: None, data: new_data(now), last_saved_checked_until: now };
        store.ensure_calendars();
        store
    }

    /// Load from `dir`. On first run, converts reminders saved by Hodie 0.1.
    /// A damaged file is set aside (renamed, not deleted) and Hodie starts fresh.
    pub fn load(dir: &Path, now: Millis) -> Self {
        let path = dir.join(FILE_NAME);
        let data = match fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str::<StoreData>(&text) {
                Ok(data) => data,
                Err(err) => {
                    let backup = set_aside(&path);
                    eprintln!("Hodie: couldn't read {} ({err}); moved it to {}", path.display(), backup.display());
                    new_data(now)
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => new_data(now),
            Err(err) => {
                eprintln!("Hodie: couldn't open {} ({err}); starting fresh", path.display());
                new_data(now)
            }
        };
        let mut store = Self { last_saved_checked_until: data.checked_until, path: Some(path), data };
        if store.ensure_calendars() {
            let _ = store.save();
        }

        let old = dir.join(OLD_FILE_NAME);
        if old.exists() {
            match store.migrate_v1(&old, now) {
                Ok(()) => {
                    let _ = fs::rename(&old, old.with_extension("json.migrated"));
                }
                Err(err) => eprintln!("Hodie: couldn't convert {} ({err})", old.display()),
            }
        }
        store
    }

    /// Write everything to disk: to a temporary file first, then swapped in,
    /// so a crash mid-save can't leave a half-written file.
    fn save(&mut self) -> Result<(), String> {
        let Some(path) = &self.path else { return Ok(()) };
        let json = serde_json::to_string_pretty(&self.data).map_err(|e| e.to_string())?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, json).map_err(|e| format!("Couldn't save: {e}"))?;
        fs::rename(&tmp, path).map_err(|e| format!("Couldn't save: {e}"))?;
        self.last_saved_checked_until = self.data.checked_until;
        Ok(())
    }

    // ---- Reading -----------------------------------------------------------

    /// Every occurrence that overlaps the span from `from` to `to`.
    /// Every occurrence that overlaps the span from `from` to `to`, leaving
    /// out calendars that are hidden.
    pub fn occurrences(&self, from: Millis, to: Millis) -> Vec<Occurrence> {
        let shown: HashMap<&str, &CalendarInfo> =
            self.data.calendars.iter().filter(|c| c.visible).map(|c| (c.id.as_str(), c)).collect();
        let mut list = Vec::new();
        for event in &self.data.events {
            let Some(calendar) = shown.get(event.calendar_id.as_str()) else { continue };
            let skip = self.replaced_starts(&event.id);
            // Include occurrences that start before the span but run into it.
            let earliest = utc_from_ms(from) - event.duration();
            let latest = utc_from_ms(to - 1);
            for start in event.occurrence_starts(earliest, latest, &skip) {
                let mut occurrence = event.occurrence(start);
                occurrence.color = calendar.color.clone();
                let ends_at = event.instant(start + event.duration()).timestamp_millis();
                // A zero-length event exactly at `from` still counts.
                if ends_at > from || event.duration().is_zero() {
                    list.push(occurrence);
                }
            }
        }
        list
    }

    pub fn details(&self, id: &str) -> Result<EventDetails, String> {
        Ok(self.event(id)?.details())
    }

    /// Reminders that are due at `now`, oldest first.
    pub fn due(&self, now: Millis) -> Vec<DueReminder> {
        let mut list: Vec<DueReminder> = self
            .data
            .reminders
            .iter()
            .filter(|r| r.is_due(now))
            .filter_map(|r| {
                let event = self.event(&r.event_id).ok()?;
                Some(DueReminder {
                    id: r.id.clone(),
                    event_id: r.event_id.clone(),
                    title: event.title.clone(),
                    all_day: event.all_day,
                    starts_at: event.instant(r.occurrence_start).timestamp_millis(),
                    date: r.occurrence_start.date().to_string(),
                    show_at: r.show_at(),
                    color: self.calendar(&event.calendar_id).map(|c| c.color.clone()).unwrap_or_default(),
                })
            })
            .collect();
        list.sort_by_key(|r| (r.show_at, r.starts_at));
        list
    }

    // ---- Changing events -----------------------------------------------------

    /// Create an event. Its times are in the time zone the editor says it
    /// used, or `fallback_time_zone` if that's missing or unknown.
    pub fn create_event(&mut self, input: &EventInput, fallback_time_zone: &str, now: Millis) -> Result<EventDetails, String> {
        let tz: Tz = input
            .time_zone
            .as_deref()
            .and_then(|name| name.parse().ok())
            .or_else(|| fallback_time_zone.parse().ok())
            .unwrap_or(Tz::UTC);
        let v = input.validate(tz)?;
        let calendar_id = self.calendar_or_first(input.calendar_id.as_deref())?;
        self.check_writable(&calendar_id)?;
        let event = Event {
            id: new_id(),
            title: v.title,
            notes: v.notes,
            all_day: v.all_day,
            start: v.start,
            end: v.end,
            time_zone: tz.name().to_string(),
            recurrence: v.recurrence,
            exdates: Vec::new(),
            reminders: v.reminders,
            series_id: None,
            original_start: None,
            uid: None,
            calendar_id,
            dirty: true,
            changed_at: now,
            ..Default::default()
        };
        let details = event.details();
        let id = event.id.clone();
        self.data.events.push(event);
        self.catch_up(&id, now);
        self.save()?;
        Ok(details)
    }

    /// Change an event. For a repeating event edited from one of its
    /// occurrences, pass that occurrence's original start: any change to the
    /// date or time is then applied to every occurrence as a shift (moving
    /// one Tuesday's 8:00 to 9:00 moves them all to 9:00).
    pub fn update_event(
        &mut self,
        id: &str,
        input: &EventInput,
        from_occurrence: Option<&str>,
        now: Millis,
    ) -> Result<EventDetails, String> {
        let from_occurrence = from_occurrence.map(parse_local).transpose()?;
        let index = self.index_of(id)?;
        let old = self.data.events[index].clone();
        let v = input.validate(old.tz())?;
        let calendar_id = match input.calendar_id.as_deref() {
            Some(cal) => self.calendar(cal).map(|c| c.id.clone()).ok_or("That calendar no longer exists.")?,
            None => old.calendar_id.clone(),
        };
        self.check_writable(&old.calendar_id)?;
        self.check_writable(&calendar_id)?;
        // Moving to another calendar: on Google that means deleting it from
        // the old calendar and adding it to the new one.
        let moved = calendar_id != old.calendar_id;
        if moved {
            self.queue_remote_delete(&old);
        }

        // Work out the new series start, and how far everything shifted.
        let (start, shift) = match (from_occurrence, &old.recurrence, &v.recurrence) {
            (Some(occ), Some(_), Some(_)) => {
                let shift = v.start - occ;
                (old.start + shift, shift)
            }
            _ => (v.start, Duration::zero()),
        };
        let end = start + (v.end - v.start);

        let event = &mut self.data.events[index];
        event.title = v.title;
        event.notes = v.notes;
        event.all_day = v.all_day;
        event.start = start;
        event.end = end;
        event.reminders = v.reminders;
        event.recurrence = v.recurrence;
        event.calendar_id = calendar_id.clone();
        event.dirty = true;
        event.changed_at = now;
        if moved {
            event.google_id = None;
        }
        if event.recurrence.is_some() {
            for d in &mut event.exdates {
                *d += shift;
            }
        } else {
            event.exdates.clear();
        }
        let still_repeats = event.recurrence.is_some();
        let details = event.details();

        // Keep changed single occurrences attached to the right dates, or
        // make them ordinary events if the event no longer repeats.
        for exception in self.data.events.iter_mut().filter(|e| e.series_id.as_deref() == Some(id)) {
            // Changed occurrences stay in the same calendar as their event.
            exception.calendar_id = calendar_id.clone();
            exception.dirty = true;
            exception.changed_at = now;
            if moved || !still_repeats {
                exception.google_id = None;
            }
            if still_repeats {
                exception.original_start = exception.original_start.map(|s| s + shift);
            } else {
                exception.series_id = None;
                exception.original_start = None;
            }
        }
        self.catch_up(id, now);
        self.save()?;
        Ok(details)
    }

    /// Change just one occurrence of a repeating event, leaving the rest alone.
    pub fn update_occurrence(
        &mut self,
        series_id: &str,
        original_start: &str,
        input: &EventInput,
        now: Millis,
    ) -> Result<EventDetails, String> {
        let original = parse_local(original_start)?;
        let series = self.event(series_id)?.clone();
        if series.recurrence.is_none() {
            return Err("That event doesn't repeat.".into());
        }
        self.check_writable(&series.calendar_id)?;
        let mut single = input.clone();
        single.recurrence = None;
        let v = single.validate(series.tz())?;

        let existing = self
            .data
            .events
            .iter()
            .position(|e| e.series_id.as_deref() == Some(series_id) && e.original_start == Some(original));
        let id = match existing {
            Some(i) => self.data.events[i].id.clone(),
            None => new_id(),
        };
        let event = Event {
            id: id.clone(),
            title: v.title,
            notes: v.notes,
            all_day: v.all_day,
            start: v.start,
            end: v.end,
            time_zone: series.time_zone.clone(),
            recurrence: None,
            exdates: Vec::new(),
            reminders: v.reminders,
            series_id: Some(series_id.to_string()),
            original_start: Some(original),
            uid: None,
            calendar_id: series.calendar_id.clone(),
            // Keep Google's id for this occurrence if it already has one.
            google_id: existing.and_then(|i| self.data.events[i].google_id.clone()),
            dirty: true,
            changed_at: now,
        };
        let details = event.details();
        match existing {
            Some(i) => self.data.events[i] = event,
            None => self.data.events.push(event),
        }
        self.catch_up(&id, now);
        self.save()?;
        Ok(details)
    }

    /// Delete an event. Deleting a repeating event deletes all its
    /// occurrences, including ones changed individually.
    pub fn delete_event(&mut self, id: &str, now: Millis) -> Result<(), String> {
        let event = self.event(id)?.clone();
        self.check_writable(&event.calendar_id)?;
        // On Google, deleting a repeating event deletes its changed
        // occurrences too, so only the event itself needs deleting there.
        self.queue_remote_delete(&event);
        // A changed single occurrence: also make sure the series doesn't
        // show the original occurrence again.
        if let (Some(series_id), Some(original)) = (&event.series_id, event.original_start)
            && let Ok(i) = self.index_of(series_id)
        {
            let series = &mut self.data.events[i];
            series.exdates.push(original);
            series.dirty = true;
            series.changed_at = now;
        }
        let removed: HashSet<String> = self
            .data
            .events
            .iter()
            .filter(|e| e.id == id || e.series_id.as_deref() == Some(id))
            .map(|e| e.id.clone())
            .collect();
        self.data.events.retain(|e| !removed.contains(&e.id));
        self.data.reminders.retain(|r| !removed.contains(&r.event_id));
        self.save()
    }

    /// Delete one occurrence of a repeating event.
    pub fn delete_occurrence(&mut self, series_id: &str, original_start: &str, now: Millis) -> Result<(), String> {
        let original = parse_local(original_start)?;
        let i = self.index_of(series_id)?;
        self.check_writable(&self.data.events[i].calendar_id.clone())?;
        let series = &mut self.data.events[i];
        if !series.exdates.contains(&original) {
            series.exdates.push(original);
        }
        series.dirty = true;
        series.changed_at = now;
        let removed_events: Vec<Event> = self
            .data
            .events
            .iter()
            .filter(|e| e.series_id.as_deref() == Some(series_id) && e.original_start == Some(original))
            .cloned()
            .collect();
        for e in &removed_events {
            self.queue_remote_delete(e);
        }
        let removed: HashSet<String> = removed_events.into_iter().map(|e| e.id).collect();
        self.data.events.retain(|e| !removed.contains(&e.id));
        self.data
            .reminders
            .retain(|r| !removed.contains(&r.event_id) && !r.same_occurrence(series_id, original));
        self.save()
    }

    /// Delete one occurrence and every occurrence after it. If `original_start`
    /// is at or before the series start, deletes the entire repeating event.
    pub fn delete_following_occurrences(
        &mut self,
        series_id: &str,
        original_start: &str,
        now: Millis,
    ) -> Result<(), String> {
        let original = parse_local(original_start)?;
        let i = self.index_of(series_id)?;
        let series = self.data.events[i].clone();
        self.check_writable(&series.calendar_id)?;
        let Some(rule) = series.recurrence.as_deref() else {
            return Err("That event doesn't repeat.".into());
        };
        if original <= series.start {
            return self.delete_event(series_id, now);
        }

        let cut_utc = series.instant(original);
        let until_utc = if rule_is_hourly(rule) {
            cut_utc - Duration::seconds(1)
        } else {
            let prev_day_end = (original.date() - Duration::days(1))
                .and_hms_opt(23, 59, 59)
                .unwrap_or(original);
            local_to_utc(series.tz(), prev_day_end).min(cut_utc - Duration::seconds(1))
        };
        let truncated = truncate_rule(rule, until_utc, series.tz(), series.start)?;

        let series_mut = &mut self.data.events[i];
        series_mut.recurrence = Some(truncated);
        series_mut.exdates.retain(|d| *d < original);
        series_mut.dirty = true;
        series_mut.changed_at = now;

        let removed_events: Vec<Event> = self
            .data
            .events
            .iter()
            .filter(|e| e.series_id.as_deref() == Some(series_id) && e.original_start.is_some_and(|s| s >= original))
            .cloned()
            .collect();
        for e in &removed_events {
            self.queue_remote_delete(e);
        }
        let removed: HashSet<String> = removed_events.into_iter().map(|e| e.id).collect();
        self.data.events.retain(|e| !removed.contains(&e.id));
        self.data.reminders.retain(|r| {
            !removed.contains(&r.event_id) && !(r.event_id == series_id && r.occurrence_start >= original)
        });
        self.save()
    }

    // ---- Import and export -----------------------------------------------------

    /// Import events from an .ics file's text. Events whose UID matches one
    /// already in the calendar (e.g. from importing the same file before)
    /// are updated instead of added again. `default_time_zone` is used for
    /// times that don't say which time zone they're in.
    ///
    /// New events go into `into`: an existing calendar's id, or `None` for a
    /// new calendar named after the file. Updated events stay where they are.
    pub fn import_ics(
        &mut self,
        text: &str,
        default_time_zone: &str,
        into: Option<&str>,
        now: Millis,
    ) -> Result<ImportSummary, String> {
        let tz: Tz = default_time_zone.parse().unwrap_or(Tz::UTC);
        let parsed = ics::read_events(text, tz)?;
        let created_calendar = into.is_none();
        let target = match into {
            Some(id) => self.calendar(id).map(|c| c.id.clone()).ok_or("That calendar no longer exists.")?,
            None => {
                let name = parsed.calendar_name.clone().unwrap_or_else(|| "Imported".to_string());
                let name: String = name.chars().take(calendar::MAX_CALENDAR_NAME_CHARS).collect();
                let color = self.next_color();
                self.add_calendar(&name, &color)?.id
            }
        };
        self.check_writable(&target)?;
        let mut summary = ImportSummary {
            skipped: parsed.skipped,
            warnings: parsed.warnings,
            calendar_id: target.clone(),
            ..Default::default()
        };
        let mut changed_ids = Vec::new();

        // Whole events first, then changed single occurrences (which need
        // their repeating event to exist).
        let (whole, singles): (Vec<_>, Vec<_>) = parsed.events.into_iter().partition(|e| e.recurrence_id.is_none());

        for imported in whole {
            if imported.cancelled {
                summary.skipped += 1;
                continue;
            }
            let mut event = imported.event;
            event.dirty = true;
            event.changed_at = now;
            let existing = event.uid.as_deref().and_then(|uid| {
                self.data.events.iter().position(|e| {
                    e.series_id.is_none() && e.uid() == uid && self.check_writable(&e.calendar_id).is_ok()
                })
            });
            match existing {
                Some(i) => {
                    event.id = self.data.events[i].id.clone();
                    event.calendar_id = self.data.events[i].calendar_id.clone();
                    event.google_id = self.data.events[i].google_id.clone();
                    changed_ids.push(event.id.clone());
                    self.data.events[i] = event;
                    summary.updated += 1;
                }
                None => {
                    event.id = new_id();
                    event.calendar_id = target.clone();
                    changed_ids.push(event.id.clone());
                    self.data.events.push(event);
                    summary.added += 1;
                }
            }
        }

        for imported in singles {
            let Some(original) = imported.recurrence_id else { continue };
            let series = imported.event.uid.as_deref().and_then(|uid| {
                self.data
                    .events
                    .iter()
                    .find(|e| e.series_id.is_none() && e.recurrence.is_some() && e.uid() == uid)
                    .map(|e| (e.id.clone(), e.tz(), e.calendar_id.clone()))
            });
            let mut event = imported.event;
            event.dirty = true;
            event.changed_at = now;
            // It belongs to the repeating event now, not to its UID.
            event.uid = None;

            let Some((series_id, series_tz, series_calendar)) = series else {
                // Its repeating event isn't here: keep it as a one-time event.
                if imported.cancelled {
                    summary.skipped += 1;
                } else {
                    event.id = new_id();
                    event.calendar_id = target.clone();
                    changed_ids.push(event.id.clone());
                    self.data.events.push(event);
                    summary.added += 1;
                }
                continue;
            };
            // The original start, in the repeating event's time zone.
            let original = if event.tz() == series_tz {
                original
            } else {
                local_to_utc(event.tz(), original).with_timezone(&series_tz).naive_local()
            };
            let existing = self
                .data
                .events
                .iter()
                .position(|e| e.series_id.as_deref() == Some(series_id.as_str()) && e.original_start == Some(original));

            if imported.cancelled {
                // A cancelled occurrence: delete it from the series.
                if let Some(i) = existing {
                    let removed = self.data.events.remove(i);
                    self.queue_remote_delete(&removed);
                }
                if let Ok(i) = self.index_of(&series_id)
                    && !self.data.events[i].exdates.contains(&original)
                {
                    self.data.events[i].exdates.push(original);
                    self.data.events[i].dirty = true;
                    self.data.events[i].changed_at = now;
                }
                summary.updated += 1;
                continue;
            }
            event.series_id = Some(series_id);
            event.original_start = Some(original);
            event.calendar_id = series_calendar;
            match existing {
                Some(i) => {
                    event.id = self.data.events[i].id.clone();
                    event.google_id = self.data.events[i].google_id.clone();
                    changed_ids.push(event.id.clone());
                    self.data.events[i] = event;
                    summary.updated += 1;
                }
                None => {
                    event.id = new_id();
                    changed_ids.push(event.id.clone());
                    self.data.events.push(event);
                    summary.added += 1;
                }
            }
        }

        // Everything was already here (re-importing the same file): don't
        // leave an empty new calendar behind.
        if created_calendar && !self.data.events.iter().any(|e| e.calendar_id == target) {
            self.data.calendars.retain(|c| c.id != target);
            summary.calendar_id = changed_ids
                .first()
                .and_then(|id| self.event(id).ok())
                .map(|e| e.calendar_id.clone())
                .or_else(|| self.data.calendars.first().map(|c| c.id.clone()))
                .unwrap_or_default();
        }

        for id in changed_ids {
            self.catch_up(&id, now);
        }
        self.save()?;
        Ok(summary)
    }

    /// One calendar (or all of them, for `None`) as .ics text, and how many
    /// events it contains.
    pub fn export_ics(&self, calendar_id: Option<&str>, now: Millis) -> Result<(String, usize), String> {
        let (events, name): (Vec<Event>, String) = match calendar_id {
            Some(id) => {
                let calendar = self.calendar(id).ok_or("That calendar no longer exists.")?;
                (self.data.events.iter().filter(|e| e.calendar_id == id).cloned().collect(), calendar.name.clone())
            }
            None => (self.data.events.clone(), "Hodie".to_string()),
        };
        Ok((ics::write_calendar(&events, &name, now), events.len()))
    }

    // ---- Calendars -------------------------------------------------------------

    pub fn calendars(&self) -> Vec<CalendarInfo> {
        self.data.calendars.clone()
    }

    pub fn create_calendar(&mut self, name: &str, color: &str) -> Result<CalendarInfo, String> {
        let calendar = self.add_calendar(name, color)?;
        self.save()?;
        Ok(calendar)
    }

    pub fn update_calendar(&mut self, id: &str, name: &str, color: &str, visible: bool) -> Result<CalendarInfo, String> {
        let (name, color) = validate_calendar(name, color)?;
        let calendar = self
            .data
            .calendars
            .iter_mut()
            .find(|c| c.id == id)
            .ok_or("That calendar no longer exists.")?;
        calendar.name = name;
        calendar.color = color;
        calendar.visible = visible;
        let updated = calendar.clone();
        self.save()?;
        Ok(updated)
    }

    /// Delete a calendar. Its events move to `move_to` if given, otherwise
    /// they're deleted too. The last calendar can't be deleted.
    pub fn delete_calendar(&mut self, id: &str, move_to: Option<&str>) -> Result<(), String> {
        self.calendar(id).ok_or("That calendar no longer exists.")?;
        if self.data.calendars.len() <= 1 {
            return Err("Hodie needs at least one calendar.".into());
        }
        // Deleting a calendar in Hodie never deletes anything on Google.
        if let Some(link) = self.calendar(id).and_then(|c| c.google.clone()) {
            self.data.pending_deletions.retain(|d| d.google_calendar_id != link.calendar_id);
        }
        match move_to {
            Some(target) if target != id => {
                self.calendar(target).ok_or("That calendar no longer exists.")?;
                self.check_writable(target)?;
                for e in self.data.events.iter_mut().filter(|e| e.calendar_id == id) {
                    e.calendar_id = target.to_string();
                    // New to the target calendar (and to its Google calendar).
                    e.google_id = None;
                    e.dirty = true;
                }
            }
            Some(_) => return Err("Choose a different calendar to move the events to.".into()),
            None => {
                let removed: HashSet<String> =
                    self.data.events.iter().filter(|e| e.calendar_id == id).map(|e| e.id.clone()).collect();
                self.data.events.retain(|e| !removed.contains(&e.id));
                self.data.reminders.retain(|r| !removed.contains(&r.event_id));
            }
        }
        self.data.calendars.retain(|c| c.id != id);
        self.save()
    }

    // ---- Reminders -----------------------------------------------------------

    /// Record every reminder whose time has arrived since the last check.
    /// Returns whether any new reminder was recorded.
    pub fn check_reminders(&mut self, now: Millis) -> Result<bool, String> {
        let since = self.data.checked_until;
        if now <= since {
            // The clock went backwards (or no time passed); try again later.
            return Ok(false);
        }
        let found: Vec<(String, Found)> = self
            .data
            .events
            .iter()
            .filter_map(|event| {
                let skip = self.replaced_starts(&event.id);
                reminders::latest_between(event, &skip, since, now).map(|f| (event.id.clone(), f))
            })
            .collect();
        self.data.checked_until = now;

        let mut added = false;
        for (event_id, f) in found {
            added |= self.record(&event_id, f);
        }
        if added {
            self.prune(now);
        }
        if added || now - self.last_saved_checked_until >= SAVE_PROGRESS_EVERY_MS {
            self.save()?;
        }
        Ok(added)
    }

    pub fn dismiss(&mut self, id: &str) -> Result<(), String> {
        self.reminder_mut(id)?.dismissed = true;
        self.save()
    }

    pub fn dismiss_all_due(&mut self, now: Millis) -> Result<(), String> {
        for r in self.data.reminders.iter_mut().filter(|r| r.is_due(now)) {
            r.dismissed = true;
        }
        self.save()
    }

    pub fn snooze(&mut self, id: &str, minutes: u32, now: Millis) -> Result<(), String> {
        check_snooze(minutes)?;
        self.reminder_mut(id)?.snoozed_until = Some(now + Millis::from(minutes) * MINUTE_MS);
        self.save()
    }

    /// Snooze every reminder that's showing.
    pub fn snooze_all_due(&mut self, minutes: u32, now: Millis) -> Result<(), String> {
        check_snooze(minutes)?;
        for r in self.data.reminders.iter_mut().filter(|r| r.is_due(now)) {
            r.snoozed_until = Some(now + Millis::from(minutes) * MINUTE_MS);
        }
        self.save()
    }

    // ---- Helpers -------------------------------------------------------------

    /// Refuse changes to a Google calendar that can only be viewed.
    fn check_writable(&self, calendar_id: &str) -> Result<(), String> {
        match self.calendar(calendar_id) {
            Some(c) if c.google.as_ref().is_some_and(|g| g.read_only) => Err(format!(
                "\"{}\" is a Google calendar you can only view, so its events can't be changed in Hodie.",
                c.name
            )),
            _ => Ok(()),
        }
    }

    /// If `event` exists on Google, remember to delete it there.
    fn queue_remote_delete(&mut self, event: &Event) {
        let Some(google_id) = &event.google_id else { return };
        let Some(link) = self.calendar(&event.calendar_id).and_then(|c| c.google.as_ref()) else { return };
        let deletion =
            PendingDeletion { google_calendar_id: link.calendar_id.clone(), google_event_id: google_id.clone() };
        if !self.data.pending_deletions.contains(&deletion) {
            self.data.pending_deletions.push(deletion);
        }
    }

    // ---- For the Google sync -------------------------------------------------

    pub(crate) fn data(&self) -> &StoreData {
        &self.data
    }

    pub(crate) fn data_mut(&mut self) -> &mut StoreData {
        &mut self.data
    }

    /// Save after the sync changed things.
    pub(crate) fn persist(&mut self) -> Result<(), String> {
        self.save()
    }

    pub(crate) fn link_mut(&mut self, calendar_id: &str) -> Option<&mut GoogleLink> {
        self.data.calendars.iter_mut().find(|c| c.id == calendar_id).and_then(|c| c.google.as_mut())
    }

    /// Connect a Hodie calendar to a Google calendar (or disconnect it, for
    /// `None`). Disconnecting keeps the events in Hodie as ordinary events.
    pub fn set_google_link(&mut self, calendar_id: &str, link: Option<GoogleLink>) -> Result<(), String> {
        let calendar = self
            .data
            .calendars
            .iter_mut()
            .find(|c| c.id == calendar_id)
            .ok_or("That calendar no longer exists.")?;
        let old = std::mem::replace(&mut calendar.google, link.clone());
        if let Some(old) = old
            && link.as_ref().map(|l| &l.calendar_id) != Some(&old.calendar_id)
        {
            self.data.pending_deletions.retain(|d| d.google_calendar_id != old.calendar_id);
            for e in self.data.events.iter_mut().filter(|e| e.calendar_id == calendar_id) {
                e.google_id = None;
                e.dirty = true;
            }
        }
        self.save()
    }

    /// Add a calendar synced with a Google calendar.
    pub fn create_linked_calendar(&mut self, name: &str, color: &str, link: GoogleLink) -> Result<CalendarInfo, String> {
        let color = if validate_calendar("x", color).is_ok() { color.to_string() } else { self.next_color() };
        let name: String = name.chars().take(calendar::MAX_CALENDAR_NAME_CHARS).collect();
        let mut calendar = self.add_calendar(if name.trim().is_empty() { "Google" } else { &name }, &color)?;
        calendar.google = Some(link.clone());
        if let Some(c) = self.data.calendars.iter_mut().find(|c| c.id == calendar.id) {
            c.google = Some(link);
        }
        self.save()?;
        Ok(calendar)
    }

    pub fn settings(&self) -> Settings {
        self.data.settings.clone()
    }

    pub fn set_settings(&mut self, settings: Settings) -> Result<(), String> {
        self.data.settings = settings;
        self.save()
    }

    pub fn google_account(&self) -> Option<String> {
        self.data.google_account.clone()
    }

    /// Remember the signed-in account, or forget it and disconnect every
    /// calendar (for `None`).
    pub fn set_google_account(&mut self, account: Option<String>) -> Result<(), String> {
        if account.is_none() {
            let linked: Vec<String> =
                self.data.calendars.iter().filter(|c| c.google.is_some()).map(|c| c.id.clone()).collect();
            for id in linked {
                self.set_google_link(&id, None)?;
            }
            self.data.pending_deletions.clear();
        }
        self.data.google_account = account;
        self.save()
    }

    fn calendar(&self, id: &str) -> Option<&CalendarInfo> {
        self.data.calendars.iter().find(|c| c.id == id)
    }

    /// The given calendar's id (if it exists), or the first calendar's.
    fn calendar_or_first(&self, id: Option<&str>) -> Result<String, String> {
        match id {
            Some(id) => self.calendar(id).map(|c| c.id.clone()).ok_or_else(|| "That calendar no longer exists.".into()),
            None => self.data.calendars.first().map(|c| c.id.clone()).ok_or_else(|| "There are no calendars.".into()),
        }
    }

    fn add_calendar(&mut self, name: &str, color: &str) -> Result<CalendarInfo, String> {
        let (name, color) = validate_calendar(name, color)?;
        let calendar = CalendarInfo { id: new_id(), name, color, visible: true, google: None };
        self.data.calendars.push(calendar.clone());
        Ok(calendar)
    }

    /// A color for a new calendar: the first from the palette not in use yet.
    fn next_color(&self) -> String {
        let used: HashSet<&str> = self.data.calendars.iter().map(|c| c.color.as_str()).collect();
        CALENDAR_COLORS
            .iter()
            .find(|c| !used.contains(*c))
            .unwrap_or(&CALENDAR_COLORS[self.data.calendars.len() % CALENDAR_COLORS.len()])
            .to_string()
    }

    /// Make sure there's at least one calendar and every event is in one.
    /// (Data from before Hodie had several calendars has none.) Returns
    /// whether anything changed.
    fn ensure_calendars(&mut self) -> bool {
        let mut changed = false;
        if self.data.calendars.is_empty() {
            self.data.calendars.push(CalendarInfo {
                id: new_id(),
                name: DEFAULT_CALENDAR_NAME.into(),
                color: DEFAULT_CALENDAR_COLOR.into(),
                visible: true,
                google: None,
            });
            changed = true;
        }
        let first = self.data.calendars[0].id.clone();
        let known: HashSet<String> = self.data.calendars.iter().map(|c| c.id.clone()).collect();
        for e in self.data.events.iter_mut().filter(|e| !known.contains(&e.calendar_id)) {
            e.calendar_id = first.clone();
            changed = true;
        }
        if self.data.version < STORE_VERSION {
            self.data.version = STORE_VERSION;
            changed = true;
        }
        changed
    }

    fn event(&self, id: &str) -> Result<&Event, String> {
        self.data.events.iter().find(|e| e.id == id).ok_or_else(|| "That event no longer exists.".to_string())
    }

    fn index_of(&self, id: &str) -> Result<usize, String> {
        self.data.events.iter().position(|e| e.id == id).ok_or_else(|| "That event no longer exists.".to_string())
    }

    fn reminder_mut(&mut self, id: &str) -> Result<&mut ReminderInstance, String> {
        self.data
            .reminders
            .iter_mut()
            .find(|r| r.id == id)
            .ok_or_else(|| "That reminder no longer exists.".to_string())
    }

    /// Original starts of a repeating event's occurrences that were changed
    /// individually (they're shown as their own events instead).
    fn replaced_starts(&self, series_id: &str) -> HashSet<NaiveDateTime> {
        self.data
            .events
            .iter()
            .filter(|e| e.series_id.as_deref() == Some(series_id))
            .filter_map(|e| e.original_start)
            .collect()
    }

    /// After an event is created or changed: if one of its reminders has
    /// already passed but the occurrence hasn't started, remind right away.
    pub(crate) fn catch_up(&mut self, event_id: &str, now: Millis) {
        let Ok(event) = self.event(event_id) else { return };
        let skip = self.replaced_starts(event_id);
        if let Some(found) = reminders::overdue_for_upcoming(event, &skip, now) {
            // Only if this occurrence doesn't already have a reminder showing.
            let showing = self.data.reminders.iter().any(|r| {
                !r.dismissed && r.same_occurrence(event_id, found.occurrence_start)
            });
            if !showing {
                self.record(event_id, found);
            }
        }
    }

    /// Save a reminder record, unless this exact reminder was already
    /// recorded. A newer reminder for the same occurrence replaces an older
    /// one that's still showing (e.g. "15 minutes before" replaces "1 hour
    /// before"). Returns whether a record was added.
    fn record(&mut self, event_id: &str, f: Found) -> bool {
        let exists = self.data.reminders.iter().any(|r| {
            r.same_occurrence(event_id, f.occurrence_start) && r.minutes_before == f.minutes_before
        });
        if exists {
            return false;
        }
        for r in self.data.reminders.iter_mut() {
            if !r.dismissed && r.same_occurrence(event_id, f.occurrence_start) {
                r.dismissed = true;
            }
        }
        self.data.reminders.push(ReminderInstance {
            id: new_id(),
            event_id: event_id.to_string(),
            occurrence_start: f.occurrence_start,
            minutes_before: f.minutes_before,
            remind_at: f.remind_at,
            snoozed_until: None,
            dismissed: false,
        });
        true
    }

    /// Clean up old dismissed records and records for deleted events.
    fn prune(&mut self, now: Millis) {
        let ids: HashSet<&str> = self.data.events.iter().map(|e| e.id.as_str()).collect();
        self.data.reminders.retain(|r| {
            ids.contains(r.event_id.as_str()) && !(r.dismissed && r.remind_at < now - KEEP_DISMISSED_MS)
        });
    }

    /// Convert Hodie 0.1's standalone reminders into one-time events with a
    /// reminder at their start, keeping any that were still showing.
    fn migrate_v1(&mut self, old: &Path, now: Millis) -> Result<(), String> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct OldReminder {
            title: String,
            remind_at: Millis,
            #[serde(default)]
            snoozed_until: Option<Millis>,
            #[serde(default)]
            dismissed: bool,
        }
        #[derive(Deserialize)]
        struct OldFile {
            reminders: Vec<OldReminder>,
        }

        let text = fs::read_to_string(old).map_err(|e| e.to_string())?;
        let file: OldFile = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        let tz_name = calendar::system_time_zone();
        let tz: Tz = tz_name.parse().unwrap_or(Tz::UTC);
        for old in file.reminders {
            let start = utc_from_ms(old.remind_at).with_timezone(&tz).naive_local();
            let start = start.with_second(0).and_then(|s| s.with_nanosecond(0)).unwrap_or(start);
            let event = Event {
                id: new_id(),
                title: old.title,
                notes: String::new(),
                all_day: false,
                start,
                end: start + Duration::minutes(30),
                time_zone: tz_name.clone(),
                recurrence: None,
                exdates: Vec::new(),
                reminders: vec![0],
                series_id: None,
                original_start: None,
                uid: None,
                calendar_id: self.data.calendars.first().map(|c| c.id.clone()).unwrap_or_default(),
                dirty: true,
                changed_at: now,
                ..Default::default()
            };
            let remind_at = local_to_utc(tz, start).timestamp_millis();
            if !old.dismissed && old.remind_at <= now {
                self.data.reminders.push(ReminderInstance {
                    id: new_id(),
                    event_id: event.id.clone(),
                    occurrence_start: start,
                    minutes_before: 0,
                    remind_at,
                    snoozed_until: old.snoozed_until,
                    dismissed: false,
                });
            }
            self.data.events.push(event);
        }
        self.save()
    }
}

fn new_data(now: Millis) -> StoreData {
    StoreData {
        version: STORE_VERSION,
        checked_until: now,
        calendars: Vec::new(),
        events: Vec::new(),
        reminders: Vec::new(),
        google_account: None,
        pending_deletions: Vec::new(),
        settings: Settings::default(),
    }
}

/// Colors offered for calendars (and given to new ones in turn).
pub const CALENDAR_COLORS: [&str; 10] = [
    "#2f6fde", // blue
    "#0b8043", // green
    "#d50000", // red
    "#f4511e", // orange
    "#8e24aa", // purple
    "#039be5", // light blue
    "#e67c73", // pink
    "#f6bf26", // yellow
    "#33b679", // mint
    "#616161", // gray
];

/// A unique id: the current time plus a counter, in hex.
pub(crate) fn new_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    format!("{:x}-{:x}", calendar::now_ms(), COUNTER.fetch_add(1, Ordering::Relaxed))
}

/// Rename a damaged file to `<name>.corrupt-<time>` and return the new path.
fn set_aside(path: &Path) -> PathBuf {
    let backup = path.with_extension(format!("json.corrupt-{}", calendar::now_ms()));
    let _ = fs::rename(path, &backup);
    backup
}

#[cfg(test)]
mod tests {
    use super::*;

    const TZ: &str = "America/Chicago";

    /// Wall-clock time in Chicago, as Millis.
    fn at(text: &str) -> Millis {
        local_to_utc(TZ.parse().unwrap(), parse_local(text).unwrap()).timestamp_millis()
    }

    fn timed(title: &str, start: &str, end: &str, rule: Option<&str>, reminders: &[i32]) -> EventInput {
        EventInput {
            title: title.into(),
            notes: String::new(),
            all_day: false,
            start: start.into(),
            end: end.into(),
            recurrence: rule.map(String::from),
            reminders: reminders.to_vec(),
            time_zone: None,
            calendar_id: None,
        }
    }

    fn first_calendar(store: &CalendarStore) -> String {
        store.calendars()[0].id.clone()
    }

    fn due_titles(store: &CalendarStore, now: Millis) -> Vec<String> {
        store.due(now).into_iter().map(|r| r.title).collect()
    }

    /// The bug that started this project: an 8:00 event with a 15-minute
    /// reminder, and the computer asleep from 7:40 until 9:30.
    #[test]
    fn reminder_missed_during_sleep_appears_after_waking() {
        let mut store = CalendarStore::in_memory(at("2026-12-01T07:00"));
        store.create_event(&timed("Event at 8:00", "2026-12-01T08:00", "2026-12-01T08:30", None, &[15]), TZ, at("2026-12-01T07:00")).unwrap();
        store.check_reminders(at("2026-12-01T07:40")).unwrap();
        assert!(store.due(at("2026-12-01T07:40")).is_empty());

        // Asleep... then the first check after waking:
        assert!(store.check_reminders(at("2026-12-01T09:30")).unwrap());
        assert_eq!(due_titles(&store, at("2026-12-01T09:30")), ["Event at 8:00"]);
    }

    #[test]
    fn each_reminder_is_recorded_once_and_stays_until_dismissed() {
        let mut store = CalendarStore::in_memory(at("2026-12-01T07:00"));
        store.create_event(&timed("Call", "2026-12-01T08:00", "2026-12-01T08:30", None, &[15]), TZ, at("2026-12-01T07:00")).unwrap();
        assert!(store.check_reminders(at("2026-12-01T07:45")).unwrap());
        assert!(!store.check_reminders(at("2026-12-01T07:46")).unwrap(), "not recorded twice");
        assert_eq!(store.due(at("2026-12-02T12:00")).len(), 1, "still showing the next day");

        let id = store.due(at("2026-12-01T07:46"))[0].id.clone();
        store.dismiss(&id).unwrap();
        store.check_reminders(at("2026-12-01T07:47")).unwrap();
        assert!(store.due(at("2026-12-01T07:47")).is_empty(), "dismissed reminders don't come back");
    }

    #[test]
    fn repeating_event_reminds_for_each_occurrence() {
        let mut store = CalendarStore::in_memory(at("2026-12-01T07:00"));
        store.create_event(&timed("Pills", "2026-12-01T08:00", "2026-12-01T08:05", Some("FREQ=DAILY"), &[0]), TZ, at("2026-12-01T07:00")).unwrap();
        store.check_reminders(at("2026-12-01T08:00")).unwrap();
        let first = store.due(at("2026-12-01T08:00"));
        store.dismiss(&first[0].id).unwrap();

        store.check_reminders(at("2026-12-02T08:00")).unwrap();
        assert_eq!(store.due(at("2026-12-02T08:00")).len(), 1, "the next day's occurrence");
    }

    #[test]
    fn after_a_week_away_a_daily_event_shows_one_reminder() {
        let mut store = CalendarStore::in_memory(at("2026-12-01T07:00"));
        store.create_event(&timed("Pills", "2026-12-01T08:00", "2026-12-01T08:05", Some("FREQ=DAILY"), &[0]), TZ, at("2026-12-01T07:00")).unwrap();
        store.check_reminders(at("2026-12-08T12:00")).unwrap();
        let due = store.due(at("2026-12-08T12:00"));
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].starts_at, at("2026-12-08T08:00"), "for the latest occurrence");
    }

    #[test]
    fn a_later_reminder_replaces_an_earlier_one_for_the_same_occurrence() {
        let mut store = CalendarStore::in_memory(at("2026-12-01T06:00"));
        store.create_event(&timed("Meeting", "2026-12-01T08:00", "2026-12-01T09:00", None, &[15, 60]), TZ, at("2026-12-01T06:00")).unwrap();
        store.check_reminders(at("2026-12-01T07:00")).unwrap();
        assert_eq!(store.due(at("2026-12-01T07:00")).len(), 1);
        store.check_reminders(at("2026-12-01T07:45")).unwrap();
        assert_eq!(store.due(at("2026-12-01T07:45")).len(), 1, "one entry, not two");
    }

    #[test]
    fn creating_an_event_whose_reminder_just_passed_reminds_right_away() {
        let mut store = CalendarStore::in_memory(at("2026-12-01T07:50"));
        store.create_event(&timed("Soon", "2026-12-01T08:00", "2026-12-01T08:30", None, &[15]), TZ, at("2026-12-01T07:50")).unwrap();
        assert_eq!(due_titles(&store, at("2026-12-01T07:50")), ["Soon"]);

        // ...but not for an event that's already over.
        store.create_event(&timed("Past", "2026-12-01T07:00", "2026-12-01T07:30", None, &[15]), TZ, at("2026-12-01T07:50")).unwrap();
        assert_eq!(store.due(at("2026-12-01T07:50")).len(), 1);
    }

    #[test]
    fn snooze_hides_a_reminder_until_later() {
        let mut store = CalendarStore::in_memory(at("2026-12-01T07:00"));
        store.create_event(&timed("Call", "2026-12-01T08:00", "2026-12-01T08:30", None, &[15]), TZ, at("2026-12-01T07:00")).unwrap();
        store.check_reminders(at("2026-12-01T07:45")).unwrap();
        let id = store.due(at("2026-12-01T07:45"))[0].id.clone();
        store.snooze(&id, 10, at("2026-12-01T07:45")).unwrap();
        assert!(store.due(at("2026-12-01T07:54")).is_empty());
        assert_eq!(store.due(at("2026-12-01T07:55")).len(), 1);
        assert!(store.snooze(&id, 0, at("2026-12-01T07:55")).is_err());
    }

    #[test]
    fn snooze_all_snoozes_only_what_is_showing() {
        let mut store = CalendarStore::in_memory(at("2026-12-01T06:00"));
        let made = at("2026-12-01T06:00");
        store.create_event(&timed("A", "2026-12-01T07:00", "2026-12-01T07:30", None, &[0]), TZ, made).unwrap();
        store.create_event(&timed("B", "2026-12-01T07:10", "2026-12-01T07:30", None, &[5]), TZ, made).unwrap();
        store.create_event(&timed("Later", "2026-12-01T09:00", "2026-12-01T09:30", None, &[0]), TZ, made).unwrap();
        store.check_reminders(at("2026-12-01T07:06")).unwrap();
        assert_eq!(store.due(at("2026-12-01T07:06")).len(), 2);

        store.snooze_all_due(15, at("2026-12-01T07:06")).unwrap();
        assert!(store.due(at("2026-12-01T07:20")).is_empty());
        assert_eq!(store.due(at("2026-12-01T07:21")).len(), 2);
        // The reminder that wasn't due yet isn't affected.
        store.check_reminders(at("2026-12-01T09:00")).unwrap();
        let titles: Vec<_> = store.due(at("2026-12-01T09:00")).iter().map(|r| r.title.clone()).collect();
        assert!(titles.contains(&"Later".to_string()));
        assert!(store.snooze_all_due(0, at("2026-12-01T09:00")).is_err());
    }

    #[test]
    fn dismiss_all_only_touches_due_reminders() {
        let mut store = CalendarStore::in_memory(at("2026-12-01T06:00"));
        store.create_event(&timed("A", "2026-12-01T07:00", "2026-12-01T07:30", None, &[0]), TZ, at("2026-12-01T06:00")).unwrap();
        store.create_event(&timed("B", "2026-12-01T07:10", "2026-12-01T07:30", None, &[0]), TZ, at("2026-12-01T06:00")).unwrap();
        store.check_reminders(at("2026-12-01T07:10")).unwrap();
        let b = store.due(at("2026-12-01T07:10")).into_iter().find(|r| r.title == "B").unwrap();
        store.snooze(&b.id, 30, at("2026-12-01T07:10")).unwrap();
        store.dismiss_all_due(at("2026-12-01T07:11")).unwrap();
        assert_eq!(due_titles(&store, at("2026-12-01T07:40")), ["B"], "the snoozed one survives");
    }

    #[test]
    fn new_events_use_the_editors_time_zone() {
        let mut store = CalendarStore::in_memory(0);
        let mut input = timed("Call", "2026-12-01T09:00", "2026-12-01T10:00", None, &[]);
        input.time_zone = Some("Europe/London".into());
        let e = store.create_event(&input, TZ, 0).unwrap();
        assert_eq!(e.time_zone, "Europe/London");

        // Unknown names fall back to the computer's time zone.
        input.time_zone = Some("Not/AZone".into());
        let e = store.create_event(&input, TZ, 0).unwrap();
        assert_eq!(e.time_zone, TZ);
    }

    #[test]
    fn calendar_shows_occurrences_in_range() {
        let mut store = CalendarStore::in_memory(at("2026-11-01T00:00"));
        store.create_event(&timed("Gym", "2026-11-30T18:00", "2026-11-30T19:00", Some("FREQ=WEEKLY;BYDAY=MO,TH"), &[]), TZ, 0).unwrap();
        let week = store.occurrences(at("2026-11-29T00:00"), at("2026-12-06T00:00"));
        assert_eq!(week.len(), 2, "Monday and Thursday");
    }

    #[test]
    fn overnight_event_shows_on_the_next_day_too() {
        let mut store = CalendarStore::in_memory(0);
        store.create_event(&timed("Party", "2026-12-31T21:00", "2027-01-01T01:00", None, &[]), TZ, 0).unwrap();
        assert_eq!(store.occurrences(at("2027-01-01T00:00"), at("2027-01-02T00:00")).len(), 1);
    }

    #[test]
    fn delete_one_occurrence() {
        let mut store = CalendarStore::in_memory(0);
        let e = store.create_event(&timed("Daily", "2026-12-01T08:00", "2026-12-01T09:00", Some("FREQ=DAILY;COUNT=3"), &[]), TZ, 0).unwrap();
        store.delete_occurrence(&e.id, "2026-12-02T08:00:00", 0).unwrap();
        let left: Vec<String> = store.occurrences(at("2026-12-01T00:00"), at("2026-12-05T00:00")).into_iter().map(|o| o.original_start).collect();
        assert_eq!(left, ["2026-12-01T08:00:00", "2026-12-03T08:00:00"]);
    }

    #[test]
    fn delete_following_occurrences_truncates_series_and_cleans_up_future_changes() {
        let mut store = CalendarStore::in_memory(at("2026-12-01T07:00"));
        let e = store
            .create_event(&timed("Daily", "2026-12-01T08:00", "2026-12-01T09:00", Some("FREQ=DAILY;COUNT=5"), &[0]), TZ, at("2026-12-01T07:00"))
            .unwrap();
        // Change Dec 2 (before cut) and Dec 4 (after cut).
        store
            .update_occurrence(&e.id, "2026-12-02T08:00:00", &timed("Moved early", "2026-12-02T10:00", "2026-12-02T11:00", None, &[]), 0)
            .unwrap();
        store
            .update_occurrence(&e.id, "2026-12-04T08:00:00", &timed("Moved late", "2026-12-04T10:00", "2026-12-04T11:00", None, &[]), 0)
            .unwrap();
        // Trigger reminders for Dec 1 and Dec 3.
        store.check_reminders(at("2026-12-01T08:00")).unwrap();
        store.check_reminders(at("2026-12-03T08:00")).unwrap();
        assert_eq!(store.due(at("2026-12-03T08:00")).len(), 2);

        // Delete Dec 3 and all following.
        store.delete_following_occurrences(&e.id, "2026-12-03T08:00:00", at("2026-12-03T08:01")).unwrap();
        let mut left: Vec<(String, String)> = store
            .occurrences(at("2026-12-01T00:00"), at("2026-12-10T00:00"))
            .into_iter()
            .map(|o| (o.title, o.original_start))
            .collect();
        left.sort_by(|a, b| a.1.cmp(&b.1));
        assert_eq!(
            left,
            [
                ("Daily".to_string(), "2026-12-01T08:00:00".to_string()),
                ("Moved early".to_string(), "2026-12-02T10:00:00".to_string()),
            ]
        );
        // Reminder for Dec 1 survives; reminder for Dec 3 was removed.
        let due = store.due(at("2026-12-03T08:01"));
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].starts_at, at("2026-12-01T08:00"));
    }

    #[test]
    fn delete_following_from_first_occurrence_deletes_whole_series() {
        let mut store = CalendarStore::in_memory(0);
        let e = store.create_event(&timed("Daily", "2026-12-01T08:00", "2026-12-01T09:00", Some("FREQ=DAILY"), &[]), TZ, 0).unwrap();
        store.delete_following_occurrences(&e.id, "2026-12-01T08:00:00", 0).unwrap();
        assert!(store.data().events.is_empty());
    }

    #[test]
    fn settings_default_uses_compact_reminders() {
        let from_old_json: Settings = serde_json::from_str(r#"{"closeToTray":false}"#).unwrap();
        assert!(!from_old_json.close_to_tray);
        assert!(from_old_json.compact_reminders);
    }

    #[test]
    fn change_one_occurrence_only() {
        let mut store = CalendarStore::in_memory(0);
        let e = store.create_event(&timed("Daily", "2026-12-01T08:00", "2026-12-01T09:00", Some("FREQ=DAILY;COUNT=3"), &[]), TZ, 0).unwrap();
        store.update_occurrence(&e.id, "2026-12-02T08:00:00", &timed("Moved", "2026-12-02T10:00", "2026-12-02T11:00", None, &[]), 0).unwrap();

        let mut list: Vec<(String, String)> = store
            .occurrences(at("2026-12-01T00:00"), at("2026-12-05T00:00"))
            .into_iter()
            .map(|o| (o.title, o.start))
            .collect();
        list.sort_by(|a, b| a.1.cmp(&b.1));
        let titles: Vec<&str> = list.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(titles, ["Daily", "Moved", "Daily"]);

        // Changing it again updates the same single occurrence.
        store.update_occurrence(&e.id, "2026-12-02T08:00:00", &timed("Moved again", "2026-12-02T10:00", "2026-12-02T11:00", None, &[]), 0).unwrap();
        assert_eq!(store.occurrences(at("2026-12-01T00:00"), at("2026-12-05T00:00")).len(), 3);

        // Deleting the whole series deletes the changed occurrence too.
        store.delete_event(&e.id, 0).unwrap();
        assert!(store.occurrences(at("2026-12-01T00:00"), at("2026-12-05T00:00")).is_empty());
    }

    #[test]
    fn deleting_a_changed_occurrence_does_not_bring_back_the_original() {
        let mut store = CalendarStore::in_memory(0);
        let e = store.create_event(&timed("Daily", "2026-12-01T08:00", "2026-12-01T09:00", Some("FREQ=DAILY;COUNT=3"), &[]), TZ, 0).unwrap();
        let moved = store.update_occurrence(&e.id, "2026-12-02T08:00:00", &timed("Moved", "2026-12-02T10:00", "2026-12-02T11:00", None, &[]), 0).unwrap();
        store.delete_event(&moved.id, 0).unwrap();
        assert_eq!(store.occurrences(at("2026-12-01T00:00"), at("2026-12-05T00:00")).len(), 2);
    }

    #[test]
    fn editing_all_occurrences_from_a_later_one_shifts_the_series() {
        let mut store = CalendarStore::in_memory(0);
        let e = store.create_event(&timed("Daily", "2026-12-01T08:00", "2026-12-01T09:00", Some("FREQ=DAILY;COUNT=5"), &[]), TZ, 0).unwrap();
        store.delete_occurrence(&e.id, "2026-12-04T08:00:00", 0).unwrap();
        // Opened from the Dec 3 occurrence; moved from 8:00 to 9:30.
        let updated = store
            .update_event(&e.id, &timed("Daily", "2026-12-03T09:30", "2026-12-03T10:30", Some("FREQ=DAILY;COUNT=5"), &[]), Some("2026-12-03T08:00:00"), 0)
            .unwrap();
        assert_eq!(updated.start, "2026-12-01T09:30", "the series still starts on Dec 1");
        let starts: Vec<String> = store.occurrences(at("2026-12-01T00:00"), at("2026-12-07T00:00")).into_iter().map(|o| o.original_start).collect();
        assert_eq!(
            starts,
            ["2026-12-01T09:30:00", "2026-12-02T09:30:00", "2026-12-03T09:30:00", "2026-12-05T09:30:00"],
            "the deleted Dec 4 occurrence stays deleted"
        );
    }

    #[test]
    fn deleting_an_event_removes_its_reminders() {
        let mut store = CalendarStore::in_memory(at("2026-12-01T07:00"));
        let e = store.create_event(&timed("Call", "2026-12-01T08:00", "2026-12-01T08:30", None, &[15]), TZ, at("2026-12-01T07:00")).unwrap();
        store.check_reminders(at("2026-12-01T07:45")).unwrap();
        store.delete_event(&e.id, 0).unwrap();
        assert!(store.due(at("2026-12-01T07:45")).is_empty());
    }

    const SAMPLE_ICS: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\n\
        BEGIN:VEVENT\r\nUID:series-1\r\nDTSTART;TZID=America/Chicago:20261201T080000\r\n\
        DTEND;TZID=America/Chicago:20261201T090000\r\nRRULE:FREQ=DAILY;COUNT=5\r\nSUMMARY:Daily\r\n\
        BEGIN:VALARM\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\nEND:VEVENT\r\n\
        BEGIN:VEVENT\r\nUID:series-1\r\nRECURRENCE-ID;TZID=America/Chicago:20261202T080000\r\n\
        DTSTART;TZID=America/Chicago:20261202T100000\r\nDTEND;TZID=America/Chicago:20261202T110000\r\nSUMMARY:Moved\r\nEND:VEVENT\r\n\
        BEGIN:VEVENT\r\nUID:series-1\r\nRECURRENCE-ID;TZID=America/Chicago:20261204T080000\r\nSTATUS:CANCELLED\r\n\
        DTSTART;TZID=America/Chicago:20261204T080000\r\nSUMMARY:Daily\r\nEND:VEVENT\r\n\
        BEGIN:VEVENT\r\nUID:one-time\r\nDTSTART:20261203T150000Z\r\nDTEND:20261203T160000Z\r\nSUMMARY:Lunch\r\nEND:VEVENT\r\n\
        END:VCALENDAR\r\n";

    fn titles_between(store: &CalendarStore, from: &str, to: &str) -> Vec<(String, String)> {
        let mut list: Vec<(String, String)> =
            store.occurrences(at(from), at(to)).into_iter().map(|o| (o.start, o.title)).collect();
        list.sort();
        list
    }

    #[test]
    fn importing_an_ics_file() {
        let mut store = CalendarStore::in_memory(0);
        let summary = store.import_ics(SAMPLE_ICS, TZ, None, 0).unwrap();
        assert_eq!((summary.added, summary.updated, summary.skipped), (3, 1, 0));
        assert!(summary.warnings.is_empty());

        let titles: Vec<String> =
            titles_between(&store, "2026-12-01T00:00", "2026-12-07T00:00").into_iter().map(|(_, t)| t).collect();
        // Dec 1 Daily, Dec 2 Moved, Dec 3 Daily + Lunch, Dec 4 cancelled, Dec 5 Daily.
        assert_eq!(titles, ["Daily", "Moved", "Daily", "Lunch", "Daily"]);
    }

    #[test]
    fn importing_the_same_file_again_updates_instead_of_duplicating() {
        let mut store = CalendarStore::in_memory(0);
        let first = store.import_ics(SAMPLE_ICS, TZ, None, 0).unwrap();
        let before = titles_between(&store, "2026-12-01T00:00", "2026-12-07T00:00");

        let changed = SAMPLE_ICS.replace("SUMMARY:Lunch", "SUMMARY:Lunch with Sam");
        let summary = store.import_ics(&changed, TZ, Some(&first.calendar_id), 0).unwrap();
        assert_eq!(summary.added, 0);
        let after = titles_between(&store, "2026-12-01T00:00", "2026-12-07T00:00");
        assert_eq!(after.len(), before.len());
        assert!(after.iter().any(|(_, t)| t == "Lunch with Sam"));
    }

    #[test]
    fn exported_calendar_imports_into_a_new_calendar_unchanged() {
        let mut store = CalendarStore::in_memory(0);
        let first = first_calendar(&store);
        store.import_ics(SAMPLE_ICS, TZ, Some(&first), 0).unwrap();
        store.create_event(&timed("Gym", "2026-12-01T18:00", "2026-12-01T19:00", Some("FREQ=WEEKLY;BYDAY=TU,TH"), &[30]), TZ, 0).unwrap();
        let (text, count) = store.export_ics(None, 0).unwrap();
        assert_eq!(count, 4);

        let mut copy = CalendarStore::in_memory(0);
        copy.import_ics(&text, TZ, None, 0).unwrap();
        assert_eq!(
            titles_between(&copy, "2026-11-01T00:00", "2027-01-01T00:00"),
            titles_between(&store, "2026-11-01T00:00", "2027-01-01T00:00")
        );

        // ...and importing it back into the original changes nothing.
        let summary = store.import_ics(&text, TZ, Some(&first), 0).unwrap();
        assert_eq!(summary.added, 0);
        assert_eq!(store.data.events.len(), 4);
    }

    #[test]
    fn imported_events_get_reminders() {
        let now = at("2026-12-01T07:00");
        let mut store = CalendarStore::in_memory(now);
        store.import_ics(SAMPLE_ICS, TZ, None, now).unwrap();
        store.check_reminders(at("2026-12-01T07:45")).unwrap();
        assert_eq!(due_titles(&store, at("2026-12-01T07:45")), ["Daily"]);
    }

    #[test]
    fn a_changed_occurrence_without_its_series_becomes_a_one_time_event() {
        let mut store = CalendarStore::in_memory(0);
        let text = "BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:missing\nRECURRENCE-ID:20261202T140000Z\n\
            DTSTART:20261202T160000Z\nSUMMARY:Orphan\nEND:VEVENT\nEND:VCALENDAR\n";
        let summary = store.import_ics(text, TZ, None, 0).unwrap();
        assert_eq!(summary.added, 1);
        assert_eq!(titles_between(&store, "2026-12-02T00:00", "2026-12-03T00:00").len(), 1);
    }

    // ---- Calendars ----

    #[test]
    fn there_is_always_a_default_calendar() {
        let store = CalendarStore::in_memory(0);
        let calendars = store.calendars();
        assert_eq!(calendars.len(), 1);
        assert_eq!(calendars[0].name, "Personal");
    }

    #[test]
    fn new_events_go_in_the_chosen_calendar_or_the_first() {
        let mut store = CalendarStore::in_memory(0);
        let work = store.create_calendar("Work", "#0b8043").unwrap();
        let a = store.create_event(&timed("A", "2026-12-01T08:00", "2026-12-01T09:00", None, &[]), TZ, 0).unwrap();
        let mut input = timed("B", "2026-12-01T10:00", "2026-12-01T11:00", None, &[]);
        input.calendar_id = Some(work.id.clone());
        let b = store.create_event(&input, TZ, 0).unwrap();
        assert_eq!(a.calendar_id, first_calendar(&store));
        assert_eq!(b.calendar_id, work.id);

        input.calendar_id = Some("nope".into());
        assert!(store.create_event(&input, TZ, 0).is_err());
    }

    #[test]
    fn occurrences_carry_their_calendars_color_and_hidden_calendars_are_left_out() {
        let mut store = CalendarStore::in_memory(at("2026-12-01T07:00"));
        let work = store.create_calendar("Work", "#0b8043").unwrap();
        let mut input = timed("Standup", "2026-12-01T08:00", "2026-12-01T08:15", None, &[15]);
        input.calendar_id = Some(work.id.clone());
        store.create_event(&input, TZ, at("2026-12-01T07:00")).unwrap();

        let shown = store.occurrences(at("2026-12-01T00:00"), at("2026-12-02T00:00"));
        assert_eq!(shown[0].color, "#0b8043");

        store.update_calendar(&work.id, "Work", "#0b8043", false).unwrap();
        assert!(store.occurrences(at("2026-12-01T00:00"), at("2026-12-02T00:00")).is_empty());

        // Hidden calendars still give reminders.
        store.check_reminders(at("2026-12-01T07:45")).unwrap();
        let due = store.due(at("2026-12-01T07:45"));
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].color, "#0b8043");
    }

    #[test]
    fn moving_a_repeating_event_moves_its_changed_occurrences_too() {
        let mut store = CalendarStore::in_memory(0);
        let work = store.create_calendar("Work", "#0b8043").unwrap();
        let e = store.create_event(&timed("Daily", "2026-12-01T08:00", "2026-12-01T09:00", Some("FREQ=DAILY;COUNT=3"), &[]), TZ, 0).unwrap();
        store.update_occurrence(&e.id, "2026-12-02T08:00:00", &timed("Moved", "2026-12-02T10:00", "2026-12-02T11:00", None, &[]), 0).unwrap();

        let mut input = timed("Daily", "2026-12-01T08:00", "2026-12-01T09:00", Some("FREQ=DAILY;COUNT=3"), &[]);
        input.calendar_id = Some(work.id.clone());
        store.update_event(&e.id, &input, None, 0).unwrap();
        assert!(store.data.events.iter().all(|e| e.calendar_id == work.id));
    }

    #[test]
    fn deleting_a_calendar_moves_or_deletes_its_events() {
        let mut store = CalendarStore::in_memory(0);
        let personal = first_calendar(&store);
        let work = store.create_calendar("Work", "#0b8043").unwrap();
        let old = store.create_calendar("Old", "#616161").unwrap();
        for (title, cal) in [("W", &work.id), ("O", &old.id)] {
            let mut input = timed(title, "2026-12-01T08:00", "2026-12-01T09:00", None, &[]);
            input.calendar_id = Some(cal.clone());
            store.create_event(&input, TZ, 0).unwrap();
        }

        store.delete_calendar(&work.id, Some(&personal)).unwrap();
        assert!(store.data.events.iter().any(|e| e.title == "W" && e.calendar_id == personal));

        store.delete_calendar(&old.id, None).unwrap();
        assert!(!store.data.events.iter().any(|e| e.title == "O"));
        assert_eq!(store.calendars().len(), 1);

        assert!(store.delete_calendar(&personal, None).is_err(), "can't delete the last calendar");
    }

    #[test]
    fn importing_into_a_new_calendar_names_it_after_the_file() {
        let mut store = CalendarStore::in_memory(0);
        let text = SAMPLE_ICS.replace("VERSION:2.0\r\n", "VERSION:2.0\r\nX-WR-CALNAME:Family\r\n");
        let summary = store.import_ics(&text, TZ, None, 0).unwrap();
        let calendar = store.calendars().into_iter().find(|c| c.id == summary.calendar_id).unwrap();
        assert_eq!(calendar.name, "Family");
        assert_ne!(calendar.color, store.calendars()[0].color, "gets its own color");
        assert!(store.data.events.iter().all(|e| e.calendar_id == calendar.id));
    }

    #[test]
    fn reimporting_into_a_new_calendar_does_not_leave_an_empty_one() {
        let mut store = CalendarStore::in_memory(0);
        let first = store.import_ics(SAMPLE_ICS, TZ, None, 0).unwrap();
        let count = store.calendars().len();
        let again = store.import_ics(SAMPLE_ICS, TZ, None, 0).unwrap();
        assert_eq!(again.added, 0);
        assert_eq!(store.calendars().len(), count, "no empty calendar added");
        assert_eq!(again.calendar_id, first.calendar_id, "points at where the events are");
    }

    #[test]
    fn exporting_one_calendar() {
        let mut store = CalendarStore::in_memory(0);
        let work = store.create_calendar("Work", "#0b8043").unwrap();
        store.create_event(&timed("Home thing", "2026-12-01T08:00", "2026-12-01T09:00", None, &[]), TZ, 0).unwrap();
        let mut input = timed("Work thing", "2026-12-01T10:00", "2026-12-01T11:00", None, &[]);
        input.calendar_id = Some(work.id.clone());
        store.create_event(&input, TZ, 0).unwrap();

        let (text, count) = store.export_ics(Some(&work.id), 0).unwrap();
        assert_eq!(count, 1);
        assert!(text.contains("SUMMARY:Work thing") && !text.contains("Home thing"));
        assert!(text.contains("X-WR-CALNAME:Work"));
    }

    #[test]
    fn data_from_before_calendars_existed_gets_a_default_calendar() {
        let dir = temp_dir("v2");
        fs::write(
            dir.join(FILE_NAME),
            r#"{"version":2,"checkedUntil":0,"events":[{"id":"e","title":"Old event","start":"2026-12-01T08:00:00",
               "end":"2026-12-01T09:00:00","timeZone":"America/Chicago"}],"reminders":[]}"#,
        )
        .unwrap();
        let store = CalendarStore::load(&dir, 0);
        let personal = first_calendar(&store);
        assert_eq!(store.data.events[0].calendar_id, personal);
        assert_eq!(store.data.version, STORE_VERSION);
        // ...and that was saved.
        let again = CalendarStore::load(&dir, 0);
        assert_eq!(again.calendars(), store.calendars());
        let _ = fs::remove_dir_all(dir);
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hodie-test-{name}-{}", new_id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn everything_survives_a_restart() {
        let dir = temp_dir("restart");
        let now = at("2026-12-01T07:00");
        {
            let mut store = CalendarStore::load(&dir, now);
            store.create_event(&timed("Call", "2026-12-01T08:00", "2026-12-01T08:30", None, &[15]), TZ, now).unwrap();
            store.check_reminders(at("2026-12-01T07:45")).unwrap();
        }
        let store = CalendarStore::load(&dir, at("2026-12-01T09:00"));
        assert_eq!(due_titles(&store, at("2026-12-01T09:00")), ["Call"]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn close_setting_defaults_to_tray_and_is_saved() {
        let dir = temp_dir("settings");
        let now = at("2026-12-01T07:00");
        {
            let mut store = CalendarStore::load(&dir, now);
            assert!(store.settings().close_to_tray);
            assert!(store.settings().compact_reminders);
            store.set_settings(Settings { close_to_tray: false, compact_reminders: false }).unwrap();
        }
        let loaded = CalendarStore::load(&dir, now).settings();
        assert!(!loaded.close_to_tray);
        assert!(!loaded.compact_reminders);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn settings_missing_from_an_older_file_use_the_defaults() {
        let data: StoreData =
            serde_json::from_str(r#"{"version":2,"checkedUntil":0,"events":[],"reminders":[]}"#).unwrap();
        assert!(data.settings.close_to_tray);
        assert!(data.settings.compact_reminders);
    }

    #[test]
    fn hodie_0_1_reminders_are_converted() {
        let dir = temp_dir("migrate");
        let now = at("2026-12-01T12:00");
        let old = format!(
            r#"{{"version":1,"reminders":[
                {{"id":"a","title":"Was showing","remindAt":{},"snoozedUntil":null,"dismissed":false}},
                {{"id":"b","title":"Dismissed","remindAt":{},"snoozedUntil":null,"dismissed":true}},
                {{"id":"c","title":"Upcoming","remindAt":{},"snoozedUntil":null,"dismissed":false}}]}}"#,
            at("2026-12-01T09:00"),
            at("2026-12-01T10:00"),
            at("2026-12-01T15:00")
        );
        fs::write(dir.join(OLD_FILE_NAME), old).unwrap();

        let mut store = CalendarStore::load(&dir, now);
        assert_eq!(store.data.events.len(), 3, "each old reminder becomes an event");
        assert_eq!(due_titles(&store, now), ["Was showing"]);
        assert!(!dir.join(OLD_FILE_NAME).exists(), "old file is renamed, not left to convert again");
        assert!(dir.join("reminders.json.migrated").exists());

        // The upcoming one still reminds at its time.
        store.check_reminders(at("2026-12-01T15:00")).unwrap();
        assert_eq!(store.due(at("2026-12-01T15:00")).len(), 2);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn damaged_file_is_set_aside_not_deleted() {
        let dir = temp_dir("corrupt");
        fs::write(dir.join(FILE_NAME), "{ not json").unwrap();
        let store = CalendarStore::load(&dir, 0);
        assert!(store.data.events.is_empty());
        let backups = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".corrupt-"))
            .count();
        assert_eq!(backups, 1);
        let _ = fs::remove_dir_all(dir);
    }
}

