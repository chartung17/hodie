//! Reminders for event occurrences.
//!
//! Design rule: a reminder is never "fired" at an exact moment. When a
//! reminder's time arrives, Hodie saves a record of it (a `ReminderInstance`)
//! with its own state: pending, snoozed until some time, or dismissed. Hodie
//! shows every record whose time has come and that hasn't been dismissed.
//!
//! To find reminders whose time has arrived, Hodie remembers how far it has
//! already checked ("checked until") and on each check looks at everything
//! between then and now. If the computer was asleep or off, that span simply
//! covers the whole time it was away, so nothing is skipped.

use crate::calendar::{Event, MINUTE_MS, Millis, utc_from_ms};
use chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// Longest snooze allowed: one week.
pub const MAX_SNOOZE_MINUTES: u32 = 7 * 24 * 60;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReminderInstance {
    pub id: String,
    pub event_id: String,
    /// The original start of the occurrence this reminder is for.
    pub occurrence_start: NaiveDateTime,
    /// Which of the event's reminders this is (minutes before the start).
    pub minutes_before: i32,
    /// When the reminder came due.
    pub remind_at: Millis,
    #[serde(default)]
    pub snoozed_until: Option<Millis>,
    #[serde(default)]
    pub dismissed: bool,
}

impl ReminderInstance {
    /// When the reminder should (next) appear.
    pub fn show_at(&self) -> Millis {
        self.snoozed_until.unwrap_or(self.remind_at)
    }

    /// Due once its time has come, for as long as it hasn't been dismissed.
    /// There is deliberately no cut-off for old reminders.
    pub fn is_due(&self, now: Millis) -> bool {
        !self.dismissed && self.show_at() <= now
    }

    /// Whether this record is for the same occurrence as another.
    pub fn same_occurrence(&self, event_id: &str, occurrence_start: NaiveDateTime) -> bool {
        self.event_id == event_id && self.occurrence_start == occurrence_start
    }
}

/// A due reminder, ready for the reminders window.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DueReminder {
    pub id: String,
    pub event_id: String,
    pub title: String,
    pub all_day: bool,
    /// When the occurrence starts (exact instant).
    pub starts_at: Millis,
    /// The occurrence's date as "YYYY-MM-DD" (used for all-day events).
    pub date: String,
    pub show_at: Millis,
    /// The color of the event's calendar.
    pub color: String,
}

/// A reminder time found for an event.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Found {
    pub occurrence_start: NaiveDateTime,
    pub minutes_before: i32,
    pub remind_at: Millis,
}

/// The most recent reminder of `event` whose time falls after `since` and at
/// or before `until`.
///
/// Only the most recent one is returned: if the computer was off for a week,
/// a daily event shows one reminder (for its latest occurrence), not seven.
pub fn latest_between(
    event: &Event,
    skip: &HashSet<NaiveDateTime>,
    since: Millis,
    until: Millis,
) -> Option<Found> {
    if until <= since {
        return None;
    }
    let max_before = i64::from(*event.reminders.iter().max()?);
    let min_before = i64::from(*event.reminders.iter().min()?);
    // A reminder at time T for "m minutes before" belongs to an occurrence
    // starting at T + m, so these are the only occurrences that can matter.
    let from = utc_from_ms(since + min_before * MINUTE_MS + 1);
    let to = utc_from_ms(until + max_before * MINUTE_MS);
    best_reminder(event, skip, from, to, |at| at > since && at <= until)
}

/// For a newly created or changed event: a reminder whose time has already
/// passed but whose occurrence hasn't started yet. (E.g. at 7:50 you add an
/// 8:00 event with a 15-minute reminder: you still want to be reminded.)
pub fn overdue_for_upcoming(event: &Event, skip: &HashSet<NaiveDateTime>, now: Millis) -> Option<Found> {
    let max_before = i64::from(*event.reminders.iter().max()?);
    if max_before <= 0 {
        return None;
    }
    let from = utc_from_ms(now + 1);
    let to = utc_from_ms(now + max_before * MINUTE_MS);
    best_reminder(event, skip, from, to, |at| at <= now)
}

/// Among occurrences starting between `from` and `to`, the latest reminder
/// time that satisfies `wanted`.
fn best_reminder(
    event: &Event,
    skip: &HashSet<NaiveDateTime>,
    from: chrono::DateTime<chrono::Utc>,
    to: chrono::DateTime<chrono::Utc>,
    wanted: impl Fn(Millis) -> bool,
) -> Option<Found> {
    let mut best: Option<Found> = None;
    for occurrence_start in event.occurrence_starts(from, to, skip) {
        let starts_at = event.instant(occurrence_start).timestamp_millis();
        for &minutes_before in &event.reminders {
            let remind_at = starts_at - i64::from(minutes_before) * MINUTE_MS;
            if wanted(remind_at) && best.is_none_or(|b| remind_at > b.remind_at) {
                best = Some(Found { occurrence_start, minutes_before, remind_at });
            }
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calendar::{local_to_utc, parse_local};

    const HOUR: Millis = 60 * MINUTE_MS;

    fn event(start: &str, rule: Option<&str>, reminders: &[i32]) -> Event {
        let start = parse_local(start).unwrap();
        Event {
            id: "e".into(),
            title: "Test".into(),
            notes: String::new(),
            all_day: false,
            start,
            end: start + chrono::Duration::hours(1),
            time_zone: "America/Chicago".into(),
            recurrence: rule.map(String::from),
            exdates: vec![],
            reminders: reminders.to_vec(),
            series_id: None,
            original_start: None,
            uid: None,
            calendar_id: "cal".into(),
            ..Default::default()
        }
    }

    /// Wall-clock time in Chicago, as Millis.
    fn at(text: &str) -> Millis {
        local_to_utc("America/Chicago".parse().unwrap(), parse_local(text).unwrap()).timestamp_millis()
    }

    #[test]
    fn finds_a_reminder_in_the_span() {
        let e = event("2026-12-01T08:00", None, &[15]);
        let found = latest_between(&e, &HashSet::new(), at("2026-12-01T07:40"), at("2026-12-01T07:46")).unwrap();
        assert_eq!(found.remind_at, at("2026-12-01T07:45"));
        assert_eq!(found.minutes_before, 15);
    }

    #[test]
    fn nothing_outside_the_span() {
        let e = event("2026-12-01T08:00", None, &[15]);
        assert!(latest_between(&e, &HashSet::new(), at("2026-12-01T07:00"), at("2026-12-01T07:44")).is_none());
        assert!(latest_between(&e, &HashSet::new(), at("2026-12-01T07:45"), at("2026-12-01T09:00")).is_none(), "start is exclusive");
    }

    /// Asleep from 7:40 to 9:30 with a reminder at 7:45 for an 8:00 event:
    /// the check at 9:30 still finds it, even though the event is over.
    #[test]
    fn finds_reminders_missed_while_asleep() {
        let e = event("2026-12-01T08:00", None, &[15]);
        let found = latest_between(&e, &HashSet::new(), at("2026-12-01T07:40"), at("2026-12-01T09:30"));
        assert!(found.is_some());
    }

    #[test]
    fn after_a_long_absence_only_the_latest_occurrence_is_reminded() {
        let e = event("2026-12-01T08:00", Some("FREQ=DAILY"), &[15]);
        let found = latest_between(&e, &HashSet::new(), at("2026-12-01T07:00"), at("2026-12-08T12:00")).unwrap();
        assert_eq!(found.occurrence_start, parse_local("2026-12-08T08:00").unwrap());
    }

    #[test]
    fn of_several_missed_reminders_the_latest_wins() {
        // A day before and 15 minutes before; both missed.
        let e = event("2026-12-02T08:00", None, &[15, 1440]);
        let found = latest_between(&e, &HashSet::new(), at("2026-11-30T12:00"), at("2026-12-02T09:00")).unwrap();
        assert_eq!(found.minutes_before, 15);
    }

    #[test]
    fn all_day_reminder_on_the_day_at_nine() {
        let mut e = event("2026-12-24T00:00", None, &[-540]);
        e.all_day = true;
        e.end = parse_local("2026-12-25T00:00").unwrap();
        let found = latest_between(&e, &HashSet::new(), at("2026-12-24T08:59"), at("2026-12-24T09:00")).unwrap();
        assert_eq!(found.remind_at, at("2026-12-24T09:00"));
    }

    #[test]
    fn overdue_reminder_for_an_event_that_has_not_started() {
        let e = event("2026-12-01T08:00", None, &[15]);
        let found = overdue_for_upcoming(&e, &HashSet::new(), at("2026-12-01T07:50")).unwrap();
        assert_eq!(found.remind_at, at("2026-12-01T07:45"));
        assert!(overdue_for_upcoming(&e, &HashSet::new(), at("2026-12-01T08:01")).is_none(), "already started");
        assert!(overdue_for_upcoming(&e, &HashSet::new(), at("2026-12-01T07:00")).is_none(), "not due yet");
    }

    #[test]
    fn events_without_reminders_have_none() {
        let e = event("2026-12-01T08:00", None, &[]);
        assert!(latest_between(&e, &HashSet::new(), 0, at("2027-01-01T00:00")).is_none());
    }

    #[test]
    fn instance_due_and_snooze() {
        let mut r = ReminderInstance {
            id: "r".into(),
            event_id: "e".into(),
            occurrence_start: parse_local("2026-12-01T08:00").unwrap(),
            minutes_before: 15,
            remind_at: HOUR,
            snoozed_until: None,
            dismissed: false,
        };
        assert!(!r.is_due(HOUR - 1));
        assert!(r.is_due(HOUR));
        assert!(r.is_due(1000 * HOUR), "no cut-off for old reminders");
        r.snoozed_until = Some(2 * HOUR);
        assert!(!r.is_due(HOUR + 1));
        assert!(r.is_due(2 * HOUR));
        r.dismissed = true;
        assert!(!r.is_due(3 * HOUR));
    }
}
