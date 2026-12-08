//! Events, repeat rules, and turning them into concrete occurrences.
//!
//! Events are stored the way the iCalendar standard (and Google Calendar)
//! stores them: a wall-clock start and end in a named time zone, plus an
//! optional repeat rule (RRULE). So "every day at 8:00" stays at 8:00 when
//! daylight saving time starts or ends, and importing, exporting and syncing
//! later won't need any conversion.

use chrono::{DateTime, Duration, LocalResult, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Utc};
use chrono_tz::Tz;
use rrule::{RRule, Unvalidated};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};

/// A point in time as milliseconds since the Unix epoch (UTC), the same
/// representation JavaScript's `Date.getTime()` uses.
pub type Millis = i64;

pub const MINUTE_MS: Millis = 60_000;

/// The current time.
pub fn now_ms() -> Millis {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as Millis)
        .unwrap_or(0)
}

pub const MAX_TITLE_CHARS: usize = 200;
pub const MAX_NOTES_CHARS: usize = 10_000;
pub const MAX_REMINDERS: usize = 10;
/// Reminders can be up to a year before the start...
pub const MAX_MINUTES_BEFORE: i32 = 366 * 24 * 60;
/// ...or up to a day after it (for all-day events: "9:00 AM on the day").
pub const MIN_MINUTES_BEFORE: i32 = -24 * 60;

/// Most occurrences returned for one event in one query, so a broken or
/// extreme rule can't hang the app.
const MAX_OCCURRENCES: u16 = 5000;

/// The computer's time zone (e.g. "America/Chicago"), or UTC if unknown.
pub fn system_time_zone() -> String {
    iana_time_zone::get_timezone()
        .ok()
        .filter(|name| name.parse::<Tz>().is_ok())
        .unwrap_or_else(|| "UTC".to_string())
}

/// Turn a wall-clock time in `tz` into an exact instant. At daylight saving
/// changes, a time that happens twice (fall back) uses the first one, and a
/// time that doesn't exist (spring forward) moves an hour later, the way
/// most calendars handle it.
pub fn local_to_utc(tz: Tz, local: NaiveDateTime) -> DateTime<Utc> {
    match tz.from_local_datetime(&local) {
        LocalResult::Single(dt) => dt.with_timezone(&Utc),
        LocalResult::Ambiguous(first, _) => first.with_timezone(&Utc),
        LocalResult::None => tz
            .from_local_datetime(&(local + Duration::hours(1)))
            .earliest()
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or_else(|| Utc.from_utc_datetime(&local)),
    }
}

pub fn utc_from_ms(ms: Millis) -> DateTime<Utc> {
    DateTime::from_timestamp_millis(ms).unwrap_or_default()
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Event {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub all_day: bool,
    /// Start, as wall-clock time in `time_zone`. All-day events start at midnight.
    pub start: NaiveDateTime,
    /// End (exclusive). All-day events end at midnight after their last day.
    pub end: NaiveDateTime,
    /// IANA time zone name, e.g. "America/Chicago".
    pub time_zone: String,
    /// iCalendar repeat rule, e.g. "FREQ=WEEKLY;BYDAY=MO,WE". `None` = doesn't repeat.
    #[serde(default)]
    pub recurrence: Option<String>,
    /// Original starts of occurrences deleted from a repeating event.
    #[serde(default)]
    pub exdates: Vec<NaiveDateTime>,
    /// Reminders, as minutes before the start. Negative means after the start,
    /// which all-day events use for "on the day at 9:00 AM" (-540).
    #[serde(default)]
    pub reminders: Vec<i32>,
    /// Set on a single changed occurrence of a repeating event: the id of the
    /// repeating event...
    #[serde(default)]
    pub series_id: Option<String>,
    /// ...and the original start of the occurrence it replaces.
    #[serde(default)]
    pub original_start: Option<NaiveDateTime>,
    /// The iCalendar UID of an imported event, so importing the same file
    /// again updates it instead of adding a copy. See `Event::uid`.
    #[serde(default)]
    pub uid: Option<String>,
    /// Which of Hodie's calendars the event is in.
    #[serde(default)]
    pub calendar_id: String,
    /// Google Calendar's id for the event, once it has been synced.
    #[serde(default)]
    pub google_id: Option<String>,
    /// Changed in Hodie since it was last sent to Google.
    #[serde(default)]
    pub dirty: bool,
    /// When the event last changed (in Hodie, or on Google if that change
    /// was the latest one). Used to decide which side wins when an event was
    /// changed in both places.
    #[serde(default)]
    pub changed_at: Millis,
}

impl Event {
    /// The event's iCalendar UID: the imported one, or one made from its id.
    pub fn uid(&self) -> String {
        self.uid.clone().unwrap_or_else(|| format!("{}@hodie", self.id))
    }

    pub fn tz(&self) -> Tz {
        self.time_zone.parse().unwrap_or(Tz::UTC)
    }

    pub fn duration(&self) -> Duration {
        self.end - self.start
    }

    /// Exact instant of an occurrence that starts at `local` wall-clock time.
    pub fn instant(&self, local: NaiveDateTime) -> DateTime<Utc> {
        local_to_utc(self.tz(), local)
    }

    /// Original starts of the occurrences that start between `from` and `to`
    /// (both inclusive), leaving out deleted ones and any in `skip` (those
    /// replaced by a changed single occurrence).
    pub fn occurrence_starts(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
        skip: &HashSet<NaiveDateTime>,
    ) -> Vec<NaiveDateTime> {
        if to < from {
            return Vec::new();
        }
        let starts = match &self.recurrence {
            None => {
                let at = self.instant(self.start);
                if at >= from && at <= to { vec![self.start] } else { Vec::new() }
            }
            Some(rule) => {
                let tz = rrule::Tz::Tz(self.tz());
                let dt_start = self.instant(self.start).with_timezone(&tz);
                match parse_rule(rule).and_then(|r| r.build(dt_start).map_err(|e| e.to_string())) {
                    Ok(set) => set
                        .after(from.with_timezone(&tz))
                        .before(to.with_timezone(&tz))
                        .all(MAX_OCCURRENCES)
                        .dates
                        .into_iter()
                        .map(|dt| dt.naive_local())
                        .collect(),
                    Err(_) => Vec::new(),
                }
            }
        };
        starts
            .into_iter()
            .filter(|s| !self.exdates.contains(s) && !skip.contains(s))
            .collect()
    }

    /// The occurrence, as shown on the calendar, that originally starts at `original`.
    pub fn occurrence(&self, original: NaiveDateTime) -> Occurrence {
        let start = original;
        let end = original + self.duration();
        let (start_text, end_text) = if self.all_day {
            (start.date().to_string(), end.date().to_string())
        } else {
            (self.instant(start).to_rfc3339(), self.instant(end).to_rfc3339())
        };
        Occurrence {
            event_id: self.id.clone(),
            title: self.title.clone(),
            all_day: self.all_day,
            start: start_text,
            end: end_text,
            original_start: format_local(original),
            recurring: self.recurrence.is_some(),
            series_id: self.series_id.clone(),
            calendar_id: self.calendar_id.clone(),
            color: String::new(),
        }
    }

    /// The event as shown in the editor.
    pub fn details(&self) -> EventDetails {
        let (start, end) = if self.all_day {
            // The editor shows the last day; storage keeps the day after it.
            let last_day = (self.end - Duration::days(1)).date().max(self.start.date());
            (self.start.date().to_string(), last_day.to_string())
        } else {
            (format_input(self.start), format_input(self.end))
        };
        EventDetails {
            id: self.id.clone(),
            title: self.title.clone(),
            notes: self.notes.clone(),
            all_day: self.all_day,
            start,
            end,
            recurrence: self.recurrence.clone(),
            reminders: self.reminders.clone(),
            series_id: self.series_id.clone(),
            original_start: self.original_start.map(format_local),
            time_zone: self.time_zone.clone(),
            calendar_id: self.calendar_id.clone(),
        }
    }
}

/// One occurrence of an event, ready for the calendar view.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Occurrence {
    pub event_id: String,
    pub title: String,
    pub all_day: bool,
    /// All-day: "YYYY-MM-DD". Timed: an exact instant (RFC 3339).
    pub start: String,
    /// Exclusive, in the same format as `start`.
    pub end: String,
    /// The occurrence's original wall-clock start, which identifies it within
    /// a repeating event ("YYYY-MM-DDTHH:MM:SS").
    pub original_start: String,
    pub recurring: bool,
    pub series_id: Option<String>,
    pub calendar_id: String,
    /// The calendar's color.
    pub color: String,
}

/// An event as the editor shows it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EventDetails {
    pub id: String,
    pub title: String,
    pub notes: String,
    pub all_day: bool,
    /// All-day: "YYYY-MM-DD". Timed: "YYYY-MM-DDTHH:MM".
    pub start: String,
    /// All-day: the last day (inclusive). Timed: "YYYY-MM-DDTHH:MM".
    pub end: String,
    pub recurrence: Option<String>,
    pub reminders: Vec<i32>,
    pub series_id: Option<String>,
    pub original_start: Option<String>,
    pub time_zone: String,
    pub calendar_id: String,
}

/// What the editor sends when saving.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventInput {
    pub title: String,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub all_day: bool,
    /// All-day: "YYYY-MM-DD". Timed: "YYYY-MM-DDTHH:MM".
    pub start: String,
    /// All-day: the last day (inclusive). Timed: "YYYY-MM-DDTHH:MM".
    pub end: String,
    #[serde(default)]
    pub recurrence: Option<String>,
    #[serde(default)]
    pub reminders: Vec<i32>,
    /// For new events: the time zone the editor's times are in (the one the
    /// calendar is shown in). Ignored when changing an existing event, which
    /// keeps its own time zone.
    #[serde(default)]
    pub time_zone: Option<String>,
    /// Which calendar the event goes in (`None` = the first calendar, or for
    /// an existing event, unchanged).
    #[serde(default)]
    pub calendar_id: Option<String>,
}

/// One of Hodie's calendars (e.g. "Personal", "Work"), each with its own color.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CalendarInfo {
    pub id: String,
    pub name: String,
    /// "#rrggbb"
    pub color: String,
    /// Shown on the calendar. Hidden calendars still give reminders.
    #[serde(default = "shown")]
    pub visible: bool,
    /// Set if the calendar is synced with a Google calendar.
    #[serde(default)]
    pub google: Option<GoogleLink>,
}

/// How a Hodie calendar is linked to a Google calendar.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GoogleLink {
    /// Google's id for the calendar (often an email address).
    pub calendar_id: String,
    /// The Google calendar's name.
    #[serde(default)]
    pub name: String,
    /// You can only view this Google calendar, not change it.
    #[serde(default)]
    pub read_only: bool,
    /// The Google calendar's time zone, for times that don't name one.
    #[serde(default)]
    pub time_zone: String,
    /// The Google calendar's default reminders (minutes before).
    #[serde(default)]
    pub default_reminders: Vec<i32>,
    /// Google's bookmark for "changes since last time".
    #[serde(default)]
    pub sync_token: Option<String>,
    #[serde(default)]
    pub last_synced: Option<Millis>,
    /// The last sync problem, if the last sync failed.
    #[serde(default)]
    pub last_error: Option<String>,
}

fn shown() -> bool {
    true
}

pub const MAX_CALENDAR_NAME_CHARS: usize = 100;

/// Check a calendar's name and color; returns them cleaned up.
pub fn validate_calendar(name: &str, color: &str) -> Result<(String, String), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Please give the calendar a name.".into());
    }
    if name.chars().count() > MAX_CALENDAR_NAME_CHARS {
        return Err(format!("Calendar names can be at most {MAX_CALENDAR_NAME_CHARS} characters."));
    }
    let color = color.trim().to_ascii_lowercase();
    let valid = color.len() == 7 && color.starts_with('#') && color[1..].chars().all(|c| c.is_ascii_hexdigit());
    if !valid {
        return Err("That color isn't valid.".into());
    }
    Ok((name.to_string(), color))
}

/// An `EventInput` after checking it.
#[derive(Debug, Clone, PartialEq)]
pub struct ValidInput {
    pub title: String,
    pub notes: String,
    pub all_day: bool,
    pub start: NaiveDateTime,
    pub end: NaiveDateTime,
    pub recurrence: Option<String>,
    pub reminders: Vec<i32>,
}

impl EventInput {
    /// Check everything and convert to stored form. `tz` is the time zone
    /// the times are in (needed to normalize the repeat rule's end date).
    pub fn validate(&self, tz: Tz) -> Result<ValidInput, String> {
        let title = self.title.trim().to_string();
        if title.is_empty() {
            return Err("Please give the event a title.".into());
        }
        if title.chars().count() > MAX_TITLE_CHARS {
            return Err(format!("Titles can be at most {MAX_TITLE_CHARS} characters."));
        }
        if self.notes.chars().count() > MAX_NOTES_CHARS {
            return Err(format!("Notes can be at most {MAX_NOTES_CHARS} characters."));
        }

        let (start, end) = if self.all_day {
            let first = parse_date(&self.start)?;
            let last = parse_date(&self.end)?;
            if last < first {
                return Err("The event can't end before it starts.".into());
            }
            (first.and_time(NaiveTime::MIN), (last + Duration::days(1)).and_time(NaiveTime::MIN))
        } else {
            let start = parse_input_time(&self.start)?;
            let end = parse_input_time(&self.end)?;
            if end < start {
                return Err("The event can't end before it starts.".into());
            }
            (start, end)
        };

        let mut reminders = self.reminders.clone();
        reminders.sort_unstable();
        reminders.dedup();
        if reminders.len() > MAX_REMINDERS {
            return Err(format!("An event can have at most {MAX_REMINDERS} reminders."));
        }
        if reminders.iter().any(|m| !(MIN_MINUTES_BEFORE..=MAX_MINUTES_BEFORE).contains(m)) {
            return Err("Reminders can be up to a year before the event.".into());
        }

        let recurrence = match self.recurrence.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(rule) => Some(normalize_rule(rule, tz, start, false)?),
        };

        Ok(ValidInput { title, notes: self.notes.clone(), all_day: self.all_day, start, end, recurrence, reminders })
    }
}

fn parse_date(text: &str) -> Result<NaiveDate, String> {
    NaiveDate::parse_from_str(text.trim(), "%Y-%m-%d").map_err(|_| format!("\"{text}\" isn't a valid date."))
}

fn parse_input_time(text: &str) -> Result<NaiveDateTime, String> {
    let text = text.trim();
    NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M")
        .or_else(|_| NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S"))
        .map_err(|_| format!("\"{text}\" isn't a valid date and time."))
}

/// Parse an occurrence's original start ("YYYY-MM-DDTHH:MM:SS").
pub fn parse_local(text: &str) -> Result<NaiveDateTime, String> {
    parse_input_time(text)
}

pub fn format_local(dt: NaiveDateTime) -> String {
    dt.format("%Y-%m-%dT%H:%M:%S").to_string()
}

fn format_input(dt: NaiveDateTime) -> String {
    dt.format("%Y-%m-%dT%H:%M").to_string()
}

fn parse_rule(rule: &str) -> Result<RRule<Unvalidated>, String> {
    let rule = rule.trim();
    let rule = rule.strip_prefix("RRULE:").unwrap_or(rule);
    rule.parse::<RRule<Unvalidated>>().map_err(|e| e.to_string())
}

/// Check a repeat rule and put it in standard form:
/// - only daily, weekly, monthly and yearly repeats are allowed (imported
///   rules may also repeat hourly);
/// - an end date given as just a date (`UNTIL=20261231`) becomes the end of
///   that day in the event's time zone, and an end time without a time zone
///   is read in the event's time zone. Both are then written in UTC, as the
///   standard requires.
pub fn normalize_rule(rule: &str, tz: Tz, start: NaiveDateTime, imported: bool) -> Result<String, String> {
    let rule = rule.trim();
    let rule = rule.strip_prefix("RRULE:").unwrap_or(rule);
    let mut parts = Vec::new();
    let mut freq_ok = false;
    for part in rule.split(';').filter(|p| !p.trim().is_empty()) {
        let (key, value) = part.split_once('=').ok_or("That repeat rule isn't valid.")?;
        let key = key.trim().to_ascii_uppercase();
        let value = value.trim();
        match key.as_str() {
            "FREQ" => {
                let freq = value.to_ascii_uppercase();
                freq_ok = matches!(freq.as_str(), "DAILY" | "WEEKLY" | "MONTHLY" | "YEARLY")
                    || (imported && freq == "HOURLY");
                parts.push(format!("FREQ={freq}"));
            }
            "UNTIL" if value.len() == 8 => {
                let day = NaiveDate::parse_from_str(value, "%Y%m%d").map_err(|_| "That repeat end date isn't valid.")?;
                let end_of_day = day.and_hms_opt(23, 59, 59).unwrap_or_default();
                parts.push(format!("UNTIL={}", local_to_utc(tz, end_of_day).format("%Y%m%dT%H%M%SZ")));
            }
            "UNTIL" if value.len() == 15 => {
                let local = NaiveDateTime::parse_from_str(value, "%Y%m%dT%H%M%S")
                    .map_err(|_| "That repeat end date isn't valid.")?;
                parts.push(format!("UNTIL={}", local_to_utc(tz, local).format("%Y%m%dT%H%M%SZ")));
            }
            _ => parts.push(format!("{key}={value}")),
        }
    }
    if !freq_ok {
        return Err("Events can repeat daily, weekly, monthly or yearly.".into());
    }
    let normalized = parts.join(";");
    // Make sure the rule library accepts it with this start.
    let dt_start = local_to_utc(tz, start).with_timezone(&rrule::Tz::Tz(tz));
    parse_rule(&normalized)?
        .build(dt_start)
        .map_err(|e| format!("That repeat rule isn't valid: {e}"))?;
    Ok(normalized)
}

/// Whether `rule` repeats hourly (imported rules can; ones created in Hodie don't).
pub fn rule_is_hourly(rule: &str) -> bool {
    let rule = rule.trim();
    let rule = rule.strip_prefix("RRULE:").unwrap_or(rule);
    rule.split(';').any(|part| {
        part.split_once('=')
            .is_some_and(|(k, v)| k.trim().eq_ignore_ascii_case("FREQ") && v.trim().eq_ignore_ascii_case("HOURLY"))
    })
}

/// End `rule` at `until_utc`, replacing any existing `COUNT` or `UNTIL`.
pub fn truncate_rule(rule: &str, until_utc: DateTime<Utc>, tz: Tz, start: NaiveDateTime) -> Result<String, String> {
    let rule = rule.trim();
    let rule = rule.strip_prefix("RRULE:").unwrap_or(rule);
    let mut parts: Vec<String> = rule
        .split(';')
        .filter(|p| !p.trim().is_empty())
        .filter(|p| {
            !p.split_once('=')
                .is_some_and(|(k, _)| matches!(k.trim().to_ascii_uppercase().as_str(), "COUNT" | "UNTIL"))
        })
        .map(|p| p.trim().to_string())
        .collect();
    parts.push(format!("UNTIL={}", until_utc.format("%Y%m%dT%H%M%SZ")));
    let truncated = parts.join(";");
    let dt_start = local_to_utc(tz, start).with_timezone(&rrule::Tz::Tz(tz));
    parse_rule(&truncated)?
        .build(dt_start)
        .map_err(|e| format!("That repeat rule isn't valid: {e}"))?;
    Ok(truncated)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chicago() -> Tz {
        "America/Chicago".parse().unwrap()
    }

    fn local(text: &str) -> NaiveDateTime {
        parse_input_time(text).unwrap()
    }

    fn utc(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text).unwrap().with_timezone(&Utc)
    }

    fn event(start: &str, end: &str, rule: Option<&str>) -> Event {
        Event {
            id: "e".into(),
            title: "Test".into(),
            notes: String::new(),
            all_day: false,
            start: local(start),
            end: local(end),
            time_zone: "America/Chicago".into(),
            recurrence: rule.map(String::from),
            exdates: vec![],
            reminders: vec![15],
            series_id: None,
            original_start: None,
            uid: None,
            calendar_id: "cal".into(),
            ..Default::default()
        }
    }

    #[test]
    fn calendar_names_and_colors_are_checked() {
        assert_eq!(validate_calendar(" Work ", "#1A73E8").unwrap(), ("Work".into(), "#1a73e8".into()));
        assert!(validate_calendar("  ", "#1a73e8").is_err());
        assert!(validate_calendar("Work", "blue").is_err());
        assert!(validate_calendar("Work", "#12345").is_err());
        assert!(validate_calendar("Work", "#12345g").is_err());
    }

    #[test]
    fn one_time_event_has_one_occurrence() {
        let e = event("2026-12-01T08:00", "2026-12-01T09:00", None);
        let starts = e.occurrence_starts(utc("2026-11-01T00:00:00Z"), utc("2027-01-01T00:00:00Z"), &HashSet::new());
        assert_eq!(starts, [local("2026-12-01T08:00")]);
        let none = e.occurrence_starts(utc("2027-01-01T00:00:00Z"), utc("2027-02-01T00:00:00Z"), &HashSet::new());
        assert!(none.is_empty());
    }

    #[test]
    fn weekly_rule_on_chosen_days() {
        // 2026-11-30 is a Monday.
        let e = event("2026-11-30T08:00", "2026-11-30T09:00", Some("FREQ=WEEKLY;BYDAY=MO,WE"));
        let starts = e.occurrence_starts(utc("2026-11-30T00:00:00Z"), utc("2026-12-07T23:59:59Z"), &HashSet::new());
        assert_eq!(
            starts,
            [local("2026-11-30T08:00"), local("2026-12-02T08:00"), local("2026-12-07T08:00")]
        );
    }

    /// Daylight saving time ended in the US on 2026-11-01. A daily 8:00
    /// event must stay at 8:00 local time on both sides of the change.
    #[test]
    fn daily_event_keeps_its_local_time_across_daylight_saving() {
        let e = event("2026-10-30T08:00", "2026-10-30T09:00", Some("FREQ=DAILY"));
        let starts = e.occurrence_starts(utc("2026-10-30T00:00:00Z"), utc("2026-11-03T00:00:00Z"), &HashSet::new());
        assert_eq!(starts.len(), 4);
        assert!(starts.iter().all(|s| s.time() == NaiveTime::from_hms_opt(8, 0, 0).unwrap()));
        // ...which is 13:00 UTC before the change and 14:00 UTC after it.
        assert_eq!(e.instant(starts[0]), utc("2026-10-30T13:00:00Z"));
        assert_eq!(e.instant(starts[3]), utc("2026-11-02T14:00:00Z"));
    }

    #[test]
    fn monthly_on_the_nth_weekday() {
        // Second Tuesday of each month.
        let e = event("2026-12-08T19:00", "2026-12-08T20:00", Some("FREQ=MONTHLY;BYDAY=2TU"));
        let starts = e.occurrence_starts(utc("2026-12-01T00:00:00Z"), utc("2027-03-01T00:00:00Z"), &HashSet::new());
        assert_eq!(
            starts,
            [local("2026-12-08T19:00"), local("2027-01-12T19:00"), local("2027-02-09T19:00")]
        );
    }

    #[test]
    fn count_limits_the_number_of_occurrences() {
        let e = event("2026-12-01T08:00", "2026-12-01T09:00", Some("FREQ=DAILY;COUNT=3"));
        let starts = e.occurrence_starts(utc("2026-11-01T00:00:00Z"), utc("2027-01-01T00:00:00Z"), &HashSet::new());
        assert_eq!(starts.len(), 3);
    }

    #[test]
    fn deleted_and_replaced_occurrences_are_left_out() {
        let mut e = event("2026-12-01T08:00", "2026-12-01T09:00", Some("FREQ=DAILY;COUNT=4"));
        e.exdates.push(local("2026-12-02T08:00"));
        let replaced: HashSet<_> = [local("2026-12-03T08:00")].into();
        let starts = e.occurrence_starts(utc("2026-11-01T00:00:00Z"), utc("2027-01-01T00:00:00Z"), &replaced);
        assert_eq!(starts, [local("2026-12-01T08:00"), local("2026-12-04T08:00")]);
    }

    #[test]
    fn until_date_is_normalized_to_end_of_that_day() {
        let rule = normalize_rule("FREQ=DAILY;UNTIL=20261205", chicago(), local("2026-12-01T08:00"), false).unwrap();
        // 23:59:59 on Dec 5 in Chicago (UTC-6) is 05:59:59 UTC on Dec 6.
        assert_eq!(rule, "FREQ=DAILY;UNTIL=20261206T055959Z");

        let mut e = event("2026-12-01T08:00", "2026-12-01T09:00", None);
        e.recurrence = Some(rule);
        let starts = e.occurrence_starts(utc("2026-11-01T00:00:00Z"), utc("2027-01-01T00:00:00Z"), &HashSet::new());
        assert_eq!(starts.len(), 5, "Dec 1 through Dec 5");
    }

    #[test]
    fn local_until_time_is_converted_to_utc() {
        let rule = normalize_rule("FREQ=WEEKLY;UNTIL=20261215T080000", chicago(), local("2026-12-01T08:00"), true).unwrap();
        assert_eq!(rule, "FREQ=WEEKLY;UNTIL=20261215T140000Z");
    }

    #[test]
    fn rejects_bad_rules() {
        let start = local("2026-12-01T08:00");
        assert!(normalize_rule("FREQ=HOURLY", chicago(), start, false).is_err());
        assert!(normalize_rule("FREQ=HOURLY", chicago(), start, true).is_ok(), "allowed when imported");
        assert!(normalize_rule("FREQ=MINUTELY", chicago(), start, true).is_err());
        assert!(normalize_rule("FREQ=DAILY;BYDAY=XX", chicago(), start, false).is_err());
        assert!(normalize_rule("nonsense", chicago(), start, false).is_err());
    }

    fn input(all_day: bool, start: &str, end: &str) -> EventInput {
        EventInput {
            title: " Dentist ".into(),
            notes: String::new(),
            all_day,
            start: start.into(),
            end: end.into(),
            recurrence: None,
            reminders: vec![15, 60, 15],
            time_zone: None,
            calendar_id: None,
        }
    }

    #[test]
    fn input_is_cleaned_up() {
        let v = input(false, "2026-12-01T08:00", "2026-12-01T09:00").validate(chicago()).unwrap();
        assert_eq!(v.title, "Dentist");
        assert_eq!(v.reminders, [15, 60], "sorted, duplicates removed");
    }

    #[test]
    fn all_day_end_is_stored_as_the_next_midnight() {
        let v = input(true, "2026-12-24", "2026-12-25").validate(chicago()).unwrap();
        assert_eq!(v.start, local("2026-12-24T00:00"));
        assert_eq!(v.end, local("2026-12-26T00:00"));
    }

    #[test]
    fn rejects_invalid_input() {
        assert!(input(false, "2026-12-01T09:00", "2026-12-01T08:00").validate(chicago()).is_err(), "ends before start");
        assert!(input(true, "2026-12-02", "2026-12-01").validate(chicago()).is_err(), "ends before start");
        assert!(input(false, "tomorrow", "2026-12-01T08:00").validate(chicago()).is_err());
        let mut blank = input(false, "2026-12-01T08:00", "2026-12-01T09:00");
        blank.title = "  ".into();
        assert!(blank.validate(chicago()).is_err());
        let mut far = input(false, "2026-12-01T08:00", "2026-12-01T09:00");
        far.reminders = vec![MAX_MINUTES_BEFORE + 1];
        assert!(far.validate(chicago()).is_err());
    }

    #[test]
    fn all_day_details_show_the_last_day() {
        let mut e = event("2026-12-24T00:00", "2026-12-26T00:00", None);
        e.all_day = true;
        let d = e.details();
        assert_eq!((d.start.as_str(), d.end.as_str()), ("2026-12-24", "2026-12-25"));
        let occ = e.occurrence(e.start);
        assert_eq!((occ.start.as_str(), occ.end.as_str()), ("2026-12-24", "2026-12-26"), "calendar view uses an exclusive end");
    }

    #[test]
    fn spring_forward_gap_moves_an_hour_later() {
        // 2:30 AM doesn't exist on 2027-03-14 in Chicago.
        let at = local_to_utc(chicago(), local("2027-03-14T02:30"));
        assert_eq!(at, utc("2027-03-14T08:30:00Z"), "treated as 3:30 AM CDT");
    }

    #[test]
    fn truncate_rule_replaces_count_or_until() {
        let start = local("2026-12-01T08:00");
        let until = utc("2026-12-03T05:59:59Z");
        assert_eq!(
            truncate_rule("FREQ=DAILY;COUNT=10", until, chicago(), start).unwrap(),
            "FREQ=DAILY;UNTIL=20261203T055959Z"
        );
        assert_eq!(
            truncate_rule("FREQ=WEEKLY;BYDAY=MO,WE;UNTIL=20270101T055959Z", until, chicago(), start).unwrap(),
            "FREQ=WEEKLY;BYDAY=MO,WE;UNTIL=20261203T055959Z"
        );
        assert!(rule_is_hourly("FREQ=HOURLY;INTERVAL=2"));
        assert!(!rule_is_hourly("FREQ=DAILY"));
    }
}
