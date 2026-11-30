//! Converting between Google Calendar's event format (JSON from the Calendar
//! API) and Hodie's events.
//!
//! Google stores events much like iCalendar does: a start and end that are
//! either a date (all-day) or a time with a time zone, repeat rules and
//! deleted dates as iCalendar lines, and changed single occurrences as their
//! own events pointing back at their repeating event.

use crate::calendar::{Event, MAX_REMINDERS, Millis, local_to_utc, normalize_rule};
use crate::ics::read_exdate_line;
use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use chrono_tz::Tz;
use serde_json::{Value, json};

/// Google allows at most 5 reminders per event...
pub const GOOGLE_MAX_REMINDERS: usize = 5;
/// ...each between 0 minutes and 4 weeks before the start.
pub const GOOGLE_MAX_REMINDER_MINUTES: i32 = 40_320;

/// What we know about the Google calendar an event comes from.
pub struct CalendarContext<'a> {
    /// For times that don't name a time zone.
    pub time_zone: Tz,
    /// Used when an event says "use the calendar's default reminders".
    pub default_reminders: &'a [i32],
}

/// A date or an exact time, as Google gives them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GoogleTime {
    Date(NaiveDate),
    Instant(DateTime<Utc>),
}

impl GoogleTime {
    /// Wall-clock time in `tz` (dates become midnight).
    pub fn local_in(self, tz: Tz) -> NaiveDateTime {
        match self {
            GoogleTime::Date(d) => d.and_time(NaiveTime::MIN),
            GoogleTime::Instant(t) => t.with_timezone(&tz).naive_local(),
        }
    }
}

/// A Google event, read into Hodie's terms.
#[derive(Debug, Clone)]
pub struct RemoteEvent {
    pub google_id: String,
    pub cancelled: bool,
    /// For a changed (or cancelled) single occurrence: its repeating event...
    pub recurring_event_id: Option<String>,
    /// ...and the occurrence's original start.
    pub original_start: Option<GoogleTime>,
    pub ical_uid: Option<String>,
    /// When it last changed on Google.
    pub updated: Millis,
    /// The event (missing for cancelled ones, which carry little else).
    /// Its `id`, `calendar_id` and sync fields still need filling in.
    pub event: Option<Event>,
}

fn read_time(v: &Value, default_tz: Tz) -> Option<(GoogleTime, Tz)> {
    let tz = v
        .get("timeZone")
        .and_then(Value::as_str)
        .and_then(|name| name.parse::<Tz>().ok())
        .unwrap_or(default_tz);
    if let Some(date) = v.get("date").and_then(Value::as_str) {
        return NaiveDate::parse_from_str(date, "%Y-%m-%d").ok().map(|d| (GoogleTime::Date(d), tz));
    }
    let text = v.get("dateTime").and_then(Value::as_str)?;
    let instant = match DateTime::parse_from_rfc3339(text) {
        Ok(t) => t.with_timezone(&Utc),
        // A time without an offset is in the given time zone.
        Err(_) => local_to_utc(tz, NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S").ok()?),
    };
    Some((GoogleTime::Instant(instant), tz))
}

fn read_updated(v: &Value) -> Millis {
    v.get("updated")
        .and_then(Value::as_str)
        .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
        .map(|t| t.timestamp_millis())
        .unwrap_or(0)
}

/// Read a Google event. Returns an error only if it can't be read at all.
pub fn read_google_event(v: &Value, ctx: &CalendarContext) -> Result<RemoteEvent, String> {
    let google_id = v.get("id").and_then(Value::as_str).ok_or("Event without an id")?.to_string();
    let cancelled = v.get("status").and_then(Value::as_str) == Some("cancelled");
    let recurring_event_id = v.get("recurringEventId").and_then(Value::as_str).map(String::from);
    let original_start = v.get("originalStartTime").and_then(|t| read_time(t, ctx.time_zone)).map(|(t, _)| t);
    let ical_uid = v.get("iCalUID").and_then(Value::as_str).map(String::from);
    let updated = read_updated(v);
    let base = RemoteEvent { google_id, cancelled, recurring_event_id, original_start, ical_uid, updated, event: None };
    if cancelled {
        return Ok(base);
    }

    let (start, tz) = v.get("start").and_then(|t| read_time(t, ctx.time_zone)).ok_or("Event without a start")?;
    let all_day = matches!(start, GoogleTime::Date(_));
    let start_local = start.local_in(tz);
    let end_local = v
        .get("end")
        .and_then(|t| read_time(t, tz))
        .map(|(t, _)| t.local_in(tz))
        .unwrap_or(if all_day { start_local + Duration::days(1) } else { start_local });
    let mut end_local = end_local.max(start_local);
    if all_day {
        end_local = end_local.max(start_local + Duration::days(1));
    }

    // Repeat rule and deleted dates.
    let mut recurrence = None;
    let mut exdates = Vec::new();
    for line in v.get("recurrence").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
        if let Some(rule) = line.strip_prefix("RRULE:") {
            recurrence = normalize_rule(rule, tz, start_local, true).ok();
        } else if line.starts_with("EXDATE") {
            for d in read_exdate_line(line, tz, all_day, start_local.time()) {
                if !exdates.contains(&d) {
                    exdates.push(d);
                }
            }
        }
    }
    if recurrence.is_none() {
        exdates.clear();
    }

    let title: String = v
        .get("summary")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .unwrap_or("(No title)")
        .chars()
        .take(crate::calendar::MAX_TITLE_CHARS)
        .collect();
    let notes: String = v
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .chars()
        .take(crate::calendar::MAX_NOTES_CHARS)
        .collect();

    let event = Event {
        title,
        notes,
        all_day,
        start: start_local,
        end: end_local,
        time_zone: tz.name().to_string(),
        recurrence,
        exdates,
        reminders: read_reminders(v, ctx),
        uid: base.ical_uid.clone(),
        google_id: Some(base.google_id.clone()),
        changed_at: updated,
        ..Default::default()
    };
    Ok(RemoteEvent { event: Some(event), ..base })
}

fn read_reminders(v: &Value, ctx: &CalendarContext) -> Vec<i32> {
    let reminders = v.get("reminders");
    let use_default = reminders.and_then(|r| r.get("useDefault")).and_then(Value::as_bool).unwrap_or(true);
    let mut list: Vec<i32> = if use_default {
        ctx.default_reminders.to_vec()
    } else {
        reminders
            .and_then(|r| r.get("overrides"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|o| o.get("minutes").and_then(Value::as_i64))
            .filter_map(|m| i32::try_from(m).ok())
            .collect()
    };
    list.sort_unstable();
    list.dedup();
    list
}

/// The reminders Google can store for an event: up to 5, between 0 and
/// 4 weeks before the start (the soonest ones are kept).
pub fn google_reminders(reminders: &[i32]) -> Vec<i32> {
    let mut list: Vec<i32> =
        reminders.iter().copied().filter(|m| (0..=GOOGLE_MAX_REMINDER_MINUTES).contains(m)).collect();
    list.sort_unstable();
    list.dedup();
    list.truncate(GOOGLE_MAX_REMINDERS);
    list
}

/// Combine reminders from Google with the ones Hodie keeps that Google
/// can't store (e.g. "9:00 AM on the day" for all-day events, or a 6th
/// reminder), so syncing doesn't lose them.
pub fn merge_reminders(remote: &[i32], local: &[i32]) -> Vec<i32> {
    let stored_on_google = google_reminders(local);
    let mut list: Vec<i32> = remote.to_vec();
    list.extend(local.iter().copied().filter(|m| !stored_on_google.contains(m)));
    list.sort_unstable();
    list.dedup();
    list.truncate(MAX_REMINDERS);
    list
}

fn write_time(event: &Event, local: NaiveDateTime) -> Value {
    if event.all_day {
        json!({ "date": local.date().format("%Y-%m-%d").to_string() })
    } else {
        let tz = event.tz();
        let name = if tz == Tz::Etc__UTC { "UTC" } else { tz.name() };
        json!({ "dateTime": local.format("%Y-%m-%dT%H:%M:%S").to_string(), "timeZone": name })
    }
}

/// The Google version of an event. For a changed single occurrence, pass its
/// repeating event and that event's Google id.
pub fn write_google_event(event: &Event, series: Option<(&Event, &str)>) -> Value {
    let overrides: Vec<Value> =
        google_reminders(&event.reminders).into_iter().map(|m| json!({ "method": "popup", "minutes": m })).collect();
    let mut v = json!({
        "summary": event.title,
        "description": event.notes,
        "start": write_time(event, event.start),
        "end": write_time(event, event.end),
        "reminders": { "useDefault": false, "overrides": overrides },
    });
    if let Some(rule) = &event.recurrence {
        let mut lines = vec![format!("RRULE:{rule}")];
        if !event.exdates.is_empty() {
            let mut dates = event.exdates.clone();
            dates.sort();
            if event.all_day {
                let list: Vec<String> = dates.iter().map(|d| d.format("%Y%m%d").to_string()).collect();
                lines.push(format!("EXDATE;VALUE=DATE:{}", list.join(",")));
            } else {
                let list: Vec<String> = dates.iter().map(|d| d.format("%Y%m%dT%H%M%S").to_string()).collect();
                lines.push(format!("EXDATE;TZID={}:{}", event.tz().name(), list.join(",")));
            }
        }
        v["recurrence"] = json!(lines);
    }
    if let (Some((series, series_google_id)), Some(original)) = (series, event.original_start) {
        v["recurringEventId"] = json!(series_google_id);
        v["originalStartTime"] = write_time(series, original);
    }
    v
}

/// Google's id for one occurrence of a repeating event: the event's id plus
/// the occurrence's original start (in UTC, or the date for all-day events).
pub fn instance_id(series_google_id: &str, series: &Event, original: NaiveDateTime) -> String {
    if series.all_day {
        format!("{series_google_id}_{}", original.format("%Y%m%d"))
    } else {
        format!("{series_google_id}_{}", series.instant(original).format("%Y%m%dT%H%M%SZ"))
    }
}

/// A Google id for a new event. Google allows the letters a-v and digits;
/// Hodie's ids are hex, so they fit. Including the change time means an
/// event deleted on Google and added again gets a fresh id.
pub fn new_google_id(event: &Event) -> String {
    format!("hodie{}{:x}", event.id.replace('-', ""), event.changed_at.max(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> CalendarContext<'static> {
        CalendarContext { time_zone: "America/Chicago".parse().unwrap(), default_reminders: &[10] }
    }

    fn local(text: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M").unwrap()
    }

    #[test]
    fn reads_a_timed_event() {
        let v = json!({
            "id": "abc", "status": "confirmed", "summary": "Dentist", "description": "Bring forms",
            "iCalUID": "abc@google.com", "updated": "2026-11-20T10:00:00.000Z",
            "start": { "dateTime": "2026-12-01T09:00:00-06:00", "timeZone": "America/Chicago" },
            "end": { "dateTime": "2026-12-01T10:00:00-06:00", "timeZone": "America/Chicago" },
            "reminders": { "useDefault": false, "overrides": [{ "method": "popup", "minutes": 30 }, { "method": "email", "minutes": 1440 }] }
        });
        let r = read_google_event(&v, &ctx()).unwrap();
        let e = r.event.unwrap();
        assert_eq!((e.title.as_str(), e.notes.as_str()), ("Dentist", "Bring forms"));
        assert_eq!((e.start, e.end), (local("2026-12-01T09:00"), local("2026-12-01T10:00")));
        assert_eq!(e.time_zone, "America/Chicago");
        assert_eq!(e.reminders, [30, 1440]);
        assert_eq!(e.uid.as_deref(), Some("abc@google.com"));
        assert_eq!(r.updated, DateTime::parse_from_rfc3339("2026-11-20T10:00:00Z").unwrap().timestamp_millis());
    }

    #[test]
    fn times_in_another_zone_keep_that_zone() {
        let v = json!({
            "id": "x", "summary": "Call London",
            "start": { "dateTime": "2026-12-01T15:00:00Z", "timeZone": "Europe/London" },
            "end": { "dateTime": "2026-12-01T15:30:00Z", "timeZone": "Europe/London" }
        });
        let e = read_google_event(&v, &ctx()).unwrap().event.unwrap();
        assert_eq!((e.time_zone.as_str(), e.start), ("Europe/London", local("2026-12-01T15:00")));
    }

    #[test]
    fn default_reminders_and_all_day_events() {
        let v = json!({
            "id": "b", "summary": "Mom's birthday",
            "start": { "date": "2026-12-03" }, "end": { "date": "2026-12-04" },
            "recurrence": ["RRULE:FREQ=YEARLY"], "reminders": { "useDefault": true }
        });
        let e = read_google_event(&v, &ctx()).unwrap().event.unwrap();
        assert!(e.all_day);
        assert_eq!((e.start, e.end), (local("2026-12-03T00:00"), local("2026-12-04T00:00")));
        assert_eq!(e.recurrence.as_deref(), Some("FREQ=YEARLY"));
        assert_eq!(e.reminders, [10], "the calendar's default");
    }

    #[test]
    fn repeat_rules_and_deleted_dates() {
        let v = json!({
            "id": "r", "summary": "Standup",
            "start": { "dateTime": "2026-12-01T08:00:00-06:00", "timeZone": "America/Chicago" },
            "end": { "dateTime": "2026-12-01T08:15:00-06:00", "timeZone": "America/Chicago" },
            "recurrence": ["RRULE:FREQ=DAILY;UNTIL=20261231T235959Z", "EXDATE;TZID=America/Chicago:20261202T080000,20261203T080000", "EXDATE:20261204T140000Z"]
        });
        let e = read_google_event(&v, &ctx()).unwrap().event.unwrap();
        assert_eq!(e.recurrence.as_deref(), Some("FREQ=DAILY;UNTIL=20261231T235959Z"));
        assert_eq!(e.exdates, [local("2026-12-02T08:00"), local("2026-12-03T08:00"), local("2026-12-04T08:00")]);
    }

    #[test]
    fn changed_and_cancelled_occurrences() {
        let changed = json!({
            "id": "r_20261202T140000Z", "recurringEventId": "r", "summary": "Standup (moved)",
            "originalStartTime": { "dateTime": "2026-12-02T08:00:00-06:00", "timeZone": "America/Chicago" },
            "start": { "dateTime": "2026-12-02T09:00:00-06:00" }, "end": { "dateTime": "2026-12-02T09:15:00-06:00" }
        });
        let r = read_google_event(&changed, &ctx()).unwrap();
        assert_eq!(r.recurring_event_id.as_deref(), Some("r"));
        assert_eq!(r.original_start.unwrap().local_in(ctx().time_zone), local("2026-12-02T08:00"));
        assert_eq!(r.event.unwrap().start, local("2026-12-02T09:00"));

        let cancelled = json!({ "id": "r_20261203T140000Z", "status": "cancelled", "recurringEventId": "r",
            "originalStartTime": { "dateTime": "2026-12-03T08:00:00-06:00" } });
        let r = read_google_event(&cancelled, &ctx()).unwrap();
        assert!(r.cancelled && r.event.is_none());
        assert_eq!(r.original_start.unwrap().local_in(ctx().time_zone), local("2026-12-03T08:00"));
    }

    fn sample(all_day: bool) -> Event {
        Event {
            id: "1a2b-3".into(),
            title: "Book club".into(),
            notes: "Bring snacks".into(),
            all_day,
            start: if all_day { local("2026-12-03T00:00") } else { local("2026-12-01T09:00") },
            end: if all_day { local("2026-12-04T00:00") } else { local("2026-12-01T10:30") },
            time_zone: "America/Chicago".into(),
            recurrence: Some("FREQ=MONTHLY;BYDAY=1TU".into()),
            exdates: if all_day { vec![local("2027-12-03T00:00")] } else { vec![local("2027-01-05T09:00")] },
            reminders: vec![15, 60],
            changed_at: 255,
            ..Default::default()
        }
    }

    #[test]
    fn writes_an_event_google_reads_back_the_same() {
        for all_day in [false, true] {
            let original = sample(all_day);
            let mut v = write_google_event(&original, None);
            v["id"] = json!("x");
            let back = read_google_event(&v, &ctx()).unwrap().event.unwrap();
            assert_eq!(back.title, original.title);
            assert_eq!(back.notes, original.notes);
            assert_eq!((back.start, back.end), (original.start, original.end));
            assert_eq!(back.recurrence, original.recurrence);
            assert_eq!(back.exdates, original.exdates, "all_day = {all_day}");
            assert_eq!(back.reminders, original.reminders);
        }
    }

    #[test]
    fn writes_timed_events_with_their_time_zone() {
        let v = write_google_event(&sample(false), None);
        assert_eq!(v["start"], json!({ "dateTime": "2026-12-01T09:00:00", "timeZone": "America/Chicago" }));
        assert_eq!(v["recurrence"], json!(["RRULE:FREQ=MONTHLY;BYDAY=1TU", "EXDATE;TZID=America/Chicago:20270105T090000"]));
    }

    #[test]
    fn writes_a_changed_occurrence() {
        let series = sample(false);
        let mut single = sample(false);
        single.recurrence = None;
        single.series_id = Some(series.id.clone());
        single.original_start = Some(local("2027-02-02T09:00"));
        let v = write_google_event(&single, Some((&series, "gseries")));
        assert_eq!(v["recurringEventId"], json!("gseries"));
        assert_eq!(v["originalStartTime"], json!({ "dateTime": "2027-02-02T09:00:00", "timeZone": "America/Chicago" }));
        assert!(v.get("recurrence").is_none());
        // 9:00 in Chicago in February is 15:00 UTC.
        assert_eq!(instance_id("gseries", &series, local("2027-02-02T09:00")), "gseries_20270202T150000Z");
        assert_eq!(instance_id("gb", &sample(true), local("2027-12-03T00:00")), "gb_20271203");
    }

    #[test]
    fn reminders_google_cannot_store_are_kept_in_hodie() {
        // All-day "9:00 AM on the day" (-540) and a 6th reminder.
        let local_list = vec![-540, 5, 10, 15, 30, 60, 120];
        let on_google = google_reminders(&local_list);
        assert_eq!(on_google, [5, 10, 15, 30, 60]);
        // Google sends back what it has; Hodie adds back what it couldn't store.
        assert_eq!(merge_reminders(&on_google, &local_list), local_list);
        // A reminder removed on Google stays removed.
        assert_eq!(merge_reminders(&[5, 10, 15, 30], &local_list), [-540, 5, 10, 15, 30, 120]);
    }

    #[test]
    fn new_ids_use_only_letters_google_accepts() {
        let id = new_google_id(&sample(false));
        assert_eq!(id, "hodie1a2b3ff");
        assert!(id.chars().all(|c| matches!(c, 'a'..='v' | '0'..='9')));
    }
}
