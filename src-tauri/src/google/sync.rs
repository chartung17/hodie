//! The two-way sync between one Hodie calendar and one Google calendar.
//!
//! Each sync first **pulls**: it asks Google for everything that changed
//! since the last sync (Google hands out a "sync token" bookmark for this)
//! and applies it to Hodie. Then it **pushes**: events changed in Hodie since
//! they were last sent (marked `dirty`) are sent to Google, and events
//! deleted in Hodie are deleted there.
//!
//! When the same event was changed in both places, the newer change wins.
//! The store's lock is only held while reading or applying changes, never
//! while waiting for Google, so Hodie stays responsive during a sync.

use super::convert::{
    CalendarContext, RemoteEvent, instance_id, merge_reminders, new_google_id, read_google_event, write_google_event,
};
use crate::calendar::{Event, GoogleLink, Millis, local_to_utc};
use crate::store::{CalendarStore, new_id};
use chrono_tz::Tz;
use serde_json::Value;
use std::collections::HashSet;
use std::sync::{Mutex, MutexGuard};

/// What can go wrong talking to Google.
#[derive(Debug, Clone, PartialEq)]
pub enum ApiError {
    /// The sync token is too old; start again with a full sync.
    SyncTokenExpired,
    NotFound,
    /// An event with that id already exists.
    AlreadyExists,
    /// The sign-in is no longer valid.
    Unauthorized,
    Other(String),
}

impl ApiError {
    pub fn describe(&self) -> String {
        match self {
            ApiError::SyncTokenExpired => "Google asked for a full sync.".into(),
            ApiError::NotFound => "Google couldn't find that event or calendar.".into(),
            ApiError::AlreadyExists => "That event already exists on Google.".into(),
            ApiError::Unauthorized => "Hodie's Google sign-in has expired. Please sign in again.".into(),
            ApiError::Other(message) => message.clone(),
        }
    }
}

/// One page of `events.list`.
#[derive(Debug, Default, Clone)]
pub struct EventPage {
    pub items: Vec<Value>,
    pub next_page_token: Option<String>,
    pub next_sync_token: Option<String>,
    pub time_zone: Option<String>,
    pub default_reminders: Option<Vec<i32>>,
    /// "owner", "writer", "reader" or "freeBusyReader".
    pub access_role: Option<String>,
}

/// The Google Calendar API calls the sync needs.
pub trait GoogleApi {
    /// Events changed since `sync_token` (or all events, without one),
    /// including deleted ones.
    fn list_events(&mut self, calendar_id: &str, sync_token: Option<&str>, page_token: Option<&str>)
    -> Result<EventPage, ApiError>;
    fn insert_event(&mut self, calendar_id: &str, body: &Value) -> Result<Value, ApiError>;
    /// Change only the fields in `body` (Google's "patch"), leaving others
    /// (guests, video calls, colors...) as they are.
    fn patch_event(&mut self, calendar_id: &str, event_id: &str, body: &Value) -> Result<Value, ApiError>;
    fn delete_event(&mut self, calendar_id: &str, event_id: &str) -> Result<(), ApiError>;
}

/// What a sync did.
#[derive(Debug, Default, PartialEq)]
pub struct SyncOutcome {
    /// Something in Hodie changed, so the windows should refresh.
    pub changed_locally: bool,
    /// Problems with individual events (the rest still synced).
    pub errors: Vec<String>,
}

fn lock(store: &Mutex<CalendarStore>) -> MutexGuard<'_, CalendarStore> {
    store.lock().unwrap_or_else(|e| e.into_inner())
}

/// Sync one Hodie calendar with the Google calendar it's linked to.
pub fn sync_calendar(
    api: &mut dyn GoogleApi,
    store: &Mutex<CalendarStore>,
    calendar_id: &str,
    now: Millis,
) -> Result<SyncOutcome, ApiError> {
    let link = lock(store)
        .data()
        .calendars
        .iter()
        .find(|c| c.id == calendar_id)
        .and_then(|c| c.google.clone())
        .ok_or_else(|| ApiError::Other("That calendar isn't linked to Google.".into()))?;

    let google_calendar = link.calendar_id.clone();

    // ---- Pull ----
    let (pages, full) = match pull(api, &google_calendar, link.sync_token.as_deref()) {
        Err(ApiError::SyncTokenExpired) => (pull(api, &google_calendar, None)?, true),
        other => (other?, link.sync_token.is_none()),
    };
    let mut outcome = SyncOutcome::default();
    let read_only;
    {
        let mut guard = lock(store);
        let link = refresh_link(&mut guard, calendar_id, &pages, link);
        read_only = link.read_only;
        outcome.changed_locally |= apply_remote(&mut guard, calendar_id, &link, &pages, full, now);
        if let Some(l) = guard.link_mut(calendar_id) {
            l.sync_token = pages.iter().rev().find_map(|p| p.next_sync_token.clone()).or(l.sync_token.take());
        }
        guard.persist().map_err(ApiError::Other)?;
    }

    // ---- Push ----
    if !read_only {
        push(api, store, calendar_id, &google_calendar, &mut outcome)?;
    }

    let mut guard = lock(store);
    if let Some(l) = guard.link_mut(calendar_id) {
        l.last_synced = Some(now);
        l.last_error = outcome.errors.first().cloned();
    }
    guard.persist().map_err(ApiError::Other)?;
    Ok(outcome)
}

/// Every page of changes from Google.
fn pull(api: &mut dyn GoogleApi, google_calendar: &str, sync_token: Option<&str>) -> Result<Vec<EventPage>, ApiError> {
    let mut pages = Vec::new();
    let mut page_token: Option<String> = None;
    loop {
        let page = api.list_events(google_calendar, sync_token, page_token.as_deref())?;
        page_token = page.next_page_token.clone();
        pages.push(page);
        if page_token.is_none() {
            return Ok(pages);
        }
    }
}

/// Update what we know about the Google calendar (time zone, default
/// reminders, whether it's read-only) from the latest response.
fn refresh_link(store: &mut CalendarStore, calendar_id: &str, pages: &[EventPage], mut link: GoogleLink) -> GoogleLink {
    if let Some(first) = pages.first() {
        if let Some(tz) = &first.time_zone {
            link.time_zone = tz.clone();
        }
        if let Some(defaults) = &first.default_reminders {
            link.default_reminders = defaults.clone();
        }
        if let Some(role) = &first.access_role {
            link.read_only = !matches!(role.as_str(), "owner" | "writer");
        }
    }
    if let Some(l) = store.link_mut(calendar_id) {
        l.time_zone = link.time_zone.clone();
        l.default_reminders = link.default_reminders.clone();
        l.read_only = link.read_only;
    }
    link
}

/// Apply changes from Google to Hodie. Returns whether anything changed.
fn apply_remote(
    store: &mut CalendarStore,
    calendar_id: &str,
    link: &GoogleLink,
    pages: &[EventPage],
    full: bool,
    now: Millis,
) -> bool {
    let tz: Tz = link.time_zone.parse().unwrap_or_else(|_| crate::calendar::system_time_zone().parse().unwrap_or(Tz::UTC));
    let ctx = CalendarContext { time_zone: tz, default_reminders: &link.default_reminders };
    // Events Hodie is about to delete on Google can still come back in this
    // pull (e.g. our own earlier upload of them); don't bring them back.
    let deleting: HashSet<String> = store
        .data()
        .pending_deletions
        .iter()
        .filter(|d| d.google_calendar_id == link.calendar_id)
        .map(|d| d.google_event_id.clone())
        .collect();
    let remote: Vec<RemoteEvent> = pages
        .iter()
        .flat_map(|p| p.items.iter())
        .filter_map(|v| read_google_event(v, &ctx).ok())
        .filter(|r| !deleting.contains(&r.google_id))
        .collect();

    let mut changed_ids: Vec<String> = Vec::new();
    let mut changed = false;

    // Whole events first, then changed single occurrences (which need their
    // repeating event).
    for r in remote.iter().filter(|r| r.recurring_event_id.is_none()) {
        changed |= apply_whole(store, calendar_id, r, full, &mut changed_ids);
    }
    for r in remote.iter().filter(|r| r.recurring_event_id.is_some()) {
        changed |= apply_single(store, calendar_id, r, &mut changed_ids);
    }

    if changed {
        // Reminder records for events that no longer exist.
        let data = store.data_mut();
        let ids: HashSet<String> = data.events.iter().map(|e| e.id.clone()).collect();
        data.reminders.retain(|r| ids.contains(&r.event_id));
    }
    for id in changed_ids {
        store.catch_up(&id, now);
    }
    changed
}

/// Apply a whole (not single-occurrence) event from Google.
fn apply_whole(
    store: &mut CalendarStore,
    calendar_id: &str,
    r: &RemoteEvent,
    full: bool,
    changed_ids: &mut Vec<String>,
) -> bool {
    let data = store.data_mut();
    let mut index = data
        .events
        .iter()
        .position(|e| e.calendar_id == calendar_id && e.google_id.as_deref() == Some(r.google_id.as_str()));
    // On a first (full) sync, an event already in Hodie with the same UID
    // (e.g. imported from a Google export earlier) is the same event.
    if index.is_none() && full && let Some(uid) = &r.ical_uid {
        index = data.events.iter().position(|e| {
            e.calendar_id == calendar_id && e.google_id.is_none() && e.series_id.is_none() && &e.uid() == uid
        });
    }

    if r.cancelled {
        let Some(i) = index else { return false };
        if data.events[i].dirty {
            // Deleted on Google but changed in Hodie: keep Hodie's version
            // and add it to Google again.
            data.events[i].google_id = None;
            return false;
        }
        let id = data.events[i].id.clone();
        data.events.retain(|e| e.id != id && e.series_id.as_deref() != Some(id.as_str()));
        return true;
    }

    let Some(mut event) = r.event.clone() else { return false };
    event.calendar_id = calendar_id.to_string();
    event.dirty = false;
    match index {
        Some(i) => {
            let local = &data.events[i];
            if local.dirty && local.changed_at > r.updated {
                // Changed in both places; Hodie's change is newer. Remember
                // the Google id so the push updates the right event.
                data.events[i].google_id = Some(r.google_id.clone());
                return false;
            }
            event.id = local.id.clone();
            event.reminders = merge_reminders(&event.reminders, &local.reminders);
            if event.uid.is_none() {
                event.uid = local.uid.clone();
            }
            if same_content(local, &event) && local.google_id == event.google_id && !local.dirty {
                return false;
            }
            changed_ids.push(event.id.clone());
            data.events[i] = event;
        }
        None => {
            event.id = new_id();
            changed_ids.push(event.id.clone());
            data.events.push(event);
        }
    }
    true
}

/// Apply a changed or cancelled single occurrence from Google.
fn apply_single(store: &mut CalendarStore, calendar_id: &str, r: &RemoteEvent, changed_ids: &mut Vec<String>) -> bool {
    let data = store.data_mut();
    let series_google_id = r.recurring_event_id.as_deref().unwrap_or_default();
    let series = data
        .events
        .iter()
        .find(|e| e.calendar_id == calendar_id && e.google_id.as_deref() == Some(series_google_id))
        .map(|e| (e.id.clone(), e.tz(), e.all_day));
    let Some((series_id, series_tz, series_all_day)) = series else {
        // Its repeating event isn't in Hodie: keep it as a one-time event.
        return if r.cancelled { false } else { apply_whole(store, calendar_id, r, false, changed_ids) };
    };
    let Some(original) = r.original_start.map(|t| t.local_in(series_tz)) else { return false };
    let existing = data.events.iter().position(|e| {
        e.calendar_id == calendar_id
            && (e.google_id.as_deref() == Some(r.google_id.as_str())
                || (e.series_id.as_deref() == Some(series_id.as_str()) && e.original_start == Some(original)))
    });

    if r.cancelled {
        let mut changed = false;
        if let Some(i) = existing {
            data.events.remove(i);
            changed = true;
        }
        if let Some(series) = data.events.iter_mut().find(|e| e.id == series_id)
            && !series.exdates.contains(&original)
        {
            series.exdates.push(original);
            changed = true;
        }
        return changed;
    }

    let Some(mut event) = r.event.clone() else { return false };
    // Single occurrences are kept in their repeating event's time zone.
    if !series_all_day && event.tz() != series_tz {
        event.start = local_to_utc(event.tz(), event.start).with_timezone(&series_tz).naive_local();
        event.end = local_to_utc(event.tz(), event.end).with_timezone(&series_tz).naive_local();
        event.time_zone = series_tz.name().to_string();
    }
    event.calendar_id = calendar_id.to_string();
    event.series_id = Some(series_id);
    event.original_start = Some(original);
    event.recurrence = None;
    event.uid = None;
    event.dirty = false;
    match existing {
        Some(i) => {
            let local = &data.events[i];
            if local.dirty && local.changed_at > r.updated {
                data.events[i].google_id = Some(r.google_id.clone());
                return false;
            }
            event.id = local.id.clone();
            event.reminders = merge_reminders(&event.reminders, &local.reminders);
            if same_content(local, &event) && local.google_id == event.google_id && !local.dirty {
                return false;
            }
            changed_ids.push(event.id.clone());
            data.events[i] = event;
        }
        None => {
            event.id = new_id();
            changed_ids.push(event.id.clone());
            data.events.push(event);
        }
    }
    true
}

/// Whether two versions of an event look the same to the user.
fn same_content(a: &Event, b: &Event) -> bool {
    a.title == b.title
        && a.notes == b.notes
        && a.all_day == b.all_day
        && a.start == b.start
        && a.end == b.end
        && a.time_zone == b.time_zone
        && a.recurrence == b.recurrence
        && a.exdates == b.exdates
        && a.reminders == b.reminders
}

/// An event sent to Google, to record the result afterwards.
struct Sent {
    event_id: String,
    /// The event's `changed_at` when it was sent: if it changed again in the
    /// meantime, it stays marked as needing another push.
    changed_at: Millis,
    google_id: String,
}

/// Send Hodie's changes to Google.
fn push(
    api: &mut dyn GoogleApi,
    store: &Mutex<CalendarStore>,
    calendar_id: &str,
    google_calendar: &str,
    outcome: &mut SyncOutcome,
) -> Result<(), ApiError> {
    // Deletions.
    let deletions: Vec<String> = lock(store)
        .data()
        .pending_deletions
        .iter()
        .filter(|d| d.google_calendar_id == google_calendar)
        .map(|d| d.google_event_id.clone())
        .collect();
    let mut deleted = Vec::new();
    for id in deletions {
        match api.delete_event(google_calendar, &id) {
            Ok(()) | Err(ApiError::NotFound) => deleted.push(id),
            Err(ApiError::Unauthorized) => return Err(ApiError::Unauthorized),
            Err(e) => outcome.errors.push(e.describe()),
        }
    }
    {
        let mut guard = lock(store);
        guard
            .data_mut()
            .pending_deletions
            .retain(|d| !(d.google_calendar_id == google_calendar && deleted.contains(&d.google_event_id)));
        guard.persist().map_err(ApiError::Other)?;
    }

    // Whole events first, so changed single occurrences can refer to them.
    for singles in [false, true] {
        let to_send: Vec<(Event, Option<(Event, String)>)> = {
            let guard = lock(store);
            let events = &guard.data().events;
            events
                .iter()
                .filter(|e| e.calendar_id == calendar_id && (e.dirty || e.google_id.is_none()))
                .filter(|e| e.series_id.is_some() == singles)
                .filter_map(|e| {
                    if !singles {
                        return Some((e.clone(), None));
                    }
                    // A single occurrence needs its repeating event to be on Google.
                    let series = events.iter().find(|s| Some(&s.id) == e.series_id.as_ref())?;
                    let series_google_id = series.google_id.clone()?;
                    Some((e.clone(), Some((series.clone(), series_google_id))))
                })
                .collect()
        };

        let mut sent = Vec::new();
        for (event, series) in to_send {
            match send(api, google_calendar, &event, series.as_ref().map(|(s, g)| (s, g.as_str()))) {
                Ok(google_id) => sent.push(Sent { event_id: event.id.clone(), changed_at: event.changed_at, google_id }),
                Err(ApiError::Unauthorized) => return Err(ApiError::Unauthorized),
                Err(e) => outcome.errors.push(format!("\"{}\": {}", event.title, e.describe())),
            }
        }

        let mut guard = lock(store);
        for s in sent {
            if let Some(e) = guard.data_mut().events.iter_mut().find(|e| e.id == s.event_id) {
                e.google_id = Some(s.google_id);
                if e.changed_at == s.changed_at {
                    e.dirty = false;
                }
            }
        }
        guard.persist().map_err(ApiError::Other)?;
    }
    Ok(())
}

/// Send one event to Google; returns its Google id.
fn send(
    api: &mut dyn GoogleApi,
    google_calendar: &str,
    event: &Event,
    series: Option<(&Event, &str)>,
) -> Result<String, ApiError> {
    let body = write_google_event(event, series);

    // A single occurrence always exists on Google (as part of its repeating
    // event), so it's always an update.
    if let (Some((series, series_google_id)), Some(original)) = (series, event.original_start) {
        let id = event.google_id.clone().unwrap_or_else(|| instance_id(series_google_id, series, original));
        api.patch_event(google_calendar, &id, &body)?;
        return Ok(id);
    }

    if let Some(id) = &event.google_id {
        match api.patch_event(google_calendar, id, &body) {
            Ok(_) => return Ok(id.clone()),
            // Gone from Google (e.g. deleted there and not seen yet): add it again.
            Err(ApiError::NotFound) => {}
            Err(e) => return Err(e),
        }
    }
    let id = new_google_id(event);
    let mut insert = body.clone();
    insert["id"] = Value::String(id.clone());
    match api.insert_event(google_calendar, &insert) {
        Ok(_) => Ok(id),
        // Sent before, but we didn't hear back: update it instead.
        Err(ApiError::AlreadyExists) => api.patch_event(google_calendar, &id, &body).map(|_| id),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calendar::{CalendarInfo, EventInput, parse_local};
    use serde_json::json;
    use std::collections::BTreeMap;

    const TZ: &str = "America/Chicago";

    /// A pretend Google Calendar that behaves like the real API for the
    /// calls the sync makes.
    #[derive(Default)]
    struct FakeGoogle {
        calendars: BTreeMap<String, FakeCalendar>,
        /// The time Google uses for "updated".
        now: Millis,
        /// Make the next `list_events` with a sync token fail as expired.
        expire_token: bool,
        calls: Vec<String>,
    }

    #[derive(Default)]
    struct FakeCalendar {
        events: BTreeMap<String, Value>,
        /// Change counter; sync tokens are "tok<n>".
        seq: u64,
        changed_at: BTreeMap<String, u64>,
        access_role: String,
    }

    impl FakeGoogle {
        fn with_calendar(id: &str) -> Self {
            let mut g = FakeGoogle::default();
            g.calendars.insert(id.into(), FakeCalendar { access_role: "owner".into(), ..Default::default() });
            g
        }

        fn stamp(&self) -> String {
            chrono::DateTime::from_timestamp_millis(self.now).unwrap().to_rfc3339()
        }

        fn touch(&mut self, cal: &str, id: &str) {
            let stamp = self.stamp();
            let c = self.calendars.get_mut(cal).unwrap();
            c.seq += 1;
            c.changed_at.insert(id.into(), c.seq);
            if let Some(e) = c.events.get_mut(id) {
                e["updated"] = json!(stamp);
            }
        }

        /// Someone changes or adds an event on Google directly.
        fn put(&mut self, cal: &str, id: &str, mut event: Value) {
            event["id"] = json!(id);
            if event.get("iCalUID").is_none() {
                event["iCalUID"] = json!(format!("{id}@google.com"));
            }
            event["status"] = json!("confirmed");
            self.calendars.get_mut(cal).unwrap().events.insert(id.into(), event);
            self.touch(cal, id);
        }

        fn get(&self, cal: &str, id: &str) -> Option<&Value> {
            self.calendars[cal].events.get(id).filter(|e| e["status"] != "cancelled")
        }

        fn live(&self, cal: &str) -> Vec<&Value> {
            self.calendars[cal].events.values().filter(|e| e["status"] != "cancelled").collect()
        }
    }

    impl GoogleApi for FakeGoogle {
        fn list_events(&mut self, cal: &str, sync_token: Option<&str>, _page: Option<&str>) -> Result<EventPage, ApiError> {
            self.calls.push(format!("list {}", sync_token.unwrap_or("-")));
            if sync_token.is_some() && std::mem::take(&mut self.expire_token) {
                return Err(ApiError::SyncTokenExpired);
            }
            let c = self.calendars.get(cal).ok_or(ApiError::NotFound)?;
            let since: u64 = sync_token.and_then(|t| t.strip_prefix("tok")).and_then(|n| n.parse().ok()).unwrap_or(0);
            let items = c
                .events
                .iter()
                .filter(|(id, e)| c.changed_at[*id] > since && (sync_token.is_some() || e["status"] != "cancelled" || e.get("recurringEventId").is_some()))
                .map(|(_, e)| e.clone())
                .collect();
            Ok(EventPage {
                items,
                next_page_token: None,
                next_sync_token: Some(format!("tok{}", c.seq)),
                time_zone: Some(TZ.into()),
                default_reminders: Some(vec![10]),
                access_role: Some(c.access_role.clone()),
            })
        }

        fn insert_event(&mut self, cal: &str, body: &Value) -> Result<Value, ApiError> {
            let id = body["id"].as_str().unwrap().to_string();
            self.calls.push(format!("insert {id}"));
            if self.calendars[cal].events.contains_key(&id) {
                return Err(ApiError::AlreadyExists);
            }
            self.put(cal, &id, body.clone());
            Ok(self.calendars[cal].events[&id].clone())
        }

        fn patch_event(&mut self, cal: &str, id: &str, body: &Value) -> Result<Value, ApiError> {
            self.calls.push(format!("patch {id}"));
            let exists = self.get(cal, id).is_some();
            // Patching an occurrence of a repeating event creates the change.
            let is_instance = id.contains('_') && self.get(cal, id.split('_').next().unwrap()).is_some();
            if !exists && !is_instance {
                return Err(ApiError::NotFound);
            }
            let mut event = self.calendars[cal].events.get(id).cloned().unwrap_or(json!({}));
            for (k, v) in body.as_object().unwrap() {
                event[k] = v.clone();
            }
            self.put(cal, id, event);
            Ok(self.calendars[cal].events[id].clone())
        }

        fn delete_event(&mut self, cal: &str, id: &str) -> Result<(), ApiError> {
            self.calls.push(format!("delete {id}"));
            if self.get(cal, id).is_none() {
                return Err(ApiError::NotFound);
            }
            let c = self.calendars.get_mut(cal).unwrap();
            c.events.get_mut(id).unwrap()["status"] = json!("cancelled");
            self.touch(cal, id);
            Ok(())
        }
    }

    fn at(text: &str) -> Millis {
        local_to_utc(TZ.parse().unwrap(), parse_local(text).unwrap()).timestamp_millis()
    }

    fn timed(title: &str, start: &str, end: &str, rule: Option<&str>, cal: &str) -> EventInput {
        EventInput {
            title: title.into(),
            notes: String::new(),
            all_day: false,
            start: start.into(),
            end: end.into(),
            recurrence: rule.map(String::from),
            reminders: vec![15],
            time_zone: Some(TZ.into()),
            calendar_id: Some(cal.into()),
        }
    }

    /// A store with one calendar linked to the fake Google calendar "g".
    fn linked_store() -> (Mutex<CalendarStore>, String) {
        let mut store = CalendarStore::in_memory(0);
        let cal = store.calendars()[0].id.clone();
        store
            .set_google_link(&cal, Some(GoogleLink { calendar_id: "g".into(), time_zone: TZ.into(), ..Default::default() }))
            .unwrap();
        (Mutex::new(store), cal)
    }

    fn titles(store: &Mutex<CalendarStore>) -> Vec<String> {
        let mut list: Vec<String> = lock(store).data().events.iter().map(|e| e.title.clone()).collect();
        list.sort();
        list
    }

    fn google_event(title: &str, start: &str, end: &str) -> Value {
        json!({
            "summary": title,
            "start": { "dateTime": format!("{start}:00"), "timeZone": TZ },
            "end": { "dateTime": format!("{end}:00"), "timeZone": TZ },
            "reminders": { "useDefault": true },
        })
    }

    #[test]
    fn first_sync_merges_both_ways_without_duplicates() {
        let (store, cal) = linked_store();
        lock(&store).create_event(&timed("From Hodie", "2026-12-01T09:00", "2026-12-01T10:00", None, &cal), TZ, 0).unwrap();
        let mut google = FakeGoogle::with_calendar("g");
        google.put("g", "remote1", google_event("From Google", "2026-12-02T09:00", "2026-12-02T10:00"));

        let outcome = sync_calendar(&mut google, &store, &cal, 1000).unwrap();
        assert!(outcome.changed_locally && outcome.errors.is_empty(), "{outcome:?}");
        assert_eq!(titles(&store), ["From Google", "From Hodie"]);
        assert_eq!(google.live("g").len(), 2);
        let pulled = lock(&store).data().events.iter().find(|e| e.title == "From Google").cloned().unwrap();
        assert_eq!(pulled.reminders, [10], "Google's default reminders");

        // A second sync changes nothing.
        let outcome = sync_calendar(&mut google, &store, &cal, 2000).unwrap();
        assert!(!outcome.changed_locally);
        assert_eq!(titles(&store).len(), 2);
        assert_eq!(google.live("g").len(), 2);
        assert!(lock(&store).data().events.iter().all(|e| !e.dirty && e.google_id.is_some()));
    }

    #[test]
    fn changes_flow_both_ways() {
        let (store, cal) = linked_store();
        let mut google = FakeGoogle::with_calendar("g");
        let e = lock(&store).create_event(&timed("Dentist", "2026-12-01T09:00", "2026-12-01T10:00", None, &cal), TZ, 0).unwrap();
        sync_calendar(&mut google, &store, &cal, 1000).unwrap();
        let gid = lock(&store).data().events[0].google_id.clone().unwrap();

        // Changed in Hodie.
        lock(&store).update_event(&e.id, &timed("Dentist (Dr. Lee)", "2026-12-01T09:00", "2026-12-01T10:00", None, &cal), None, 2000).unwrap();
        sync_calendar(&mut google, &store, &cal, 3000).unwrap();
        assert_eq!(google.get("g", &gid).unwrap()["summary"], "Dentist (Dr. Lee)");

        // Changed on Google.
        google.now = 4000;
        let mut v = google.get("g", &gid).unwrap().clone();
        v["summary"] = json!("Dentist moved");
        v["start"] = json!({ "dateTime": "2026-12-01T11:00:00", "timeZone": TZ });
        v["end"] = json!({ "dateTime": "2026-12-01T12:00:00", "timeZone": TZ });
        google.put("g", &gid, v);
        assert!(sync_calendar(&mut google, &store, &cal, 5000).unwrap().changed_locally);
        let local = lock(&store).data().events[0].clone();
        assert_eq!(local.title, "Dentist moved");
        assert_eq!(local.start, parse_local("2026-12-01T11:00").unwrap());
    }

    #[test]
    fn when_changed_in_both_places_the_newer_change_wins() {
        for hodie_is_newer in [true, false] {
            let (store, cal) = linked_store();
            let mut google = FakeGoogle::with_calendar("g");
            let e = lock(&store).create_event(&timed("Original", "2026-12-01T09:00", "2026-12-01T10:00", None, &cal), TZ, 0).unwrap();
            sync_calendar(&mut google, &store, &cal, 1000).unwrap();
            let gid = lock(&store).data().events[0].google_id.clone().unwrap();

            let (hodie_time, google_time) = if hodie_is_newer { (3000, 2000) } else { (2000, 3000) };
            lock(&store).update_event(&e.id, &timed("Hodie's change", "2026-12-01T09:00", "2026-12-01T10:00", None, &cal), None, hodie_time).unwrap();
            google.now = google_time;
            let mut v = google.get("g", &gid).unwrap().clone();
            v["summary"] = json!("Google's change");
            google.put("g", &gid, v);

            sync_calendar(&mut google, &store, &cal, 4000).unwrap();
            let expected = if hodie_is_newer { "Hodie's change" } else { "Google's change" };
            assert_eq!(lock(&store).data().events[0].title, expected);
            assert_eq!(google.get("g", &gid).unwrap()["summary"], expected, "both sides agree");
        }
    }

    #[test]
    fn deletions_flow_both_ways() {
        let (store, cal) = linked_store();
        let mut google = FakeGoogle::with_calendar("g");
        let a = lock(&store).create_event(&timed("A", "2026-12-01T09:00", "2026-12-01T10:00", None, &cal), TZ, 0).unwrap();
        lock(&store).create_event(&timed("B", "2026-12-02T09:00", "2026-12-02T10:00", None, &cal), TZ, 0).unwrap();
        sync_calendar(&mut google, &store, &cal, 1000).unwrap();

        // Deleted in Hodie.
        lock(&store).delete_event(&a.id, 2000).unwrap();
        sync_calendar(&mut google, &store, &cal, 3000).unwrap();
        assert_eq!(google.live("g").len(), 1);
        assert!(lock(&store).data().pending_deletions.is_empty());

        // Deleted on Google.
        let gid = lock(&store).data().events[0].google_id.clone().unwrap();
        google.delete_event("g", &gid).unwrap();
        assert!(sync_calendar(&mut google, &store, &cal, 4000).unwrap().changed_locally);
        assert!(lock(&store).data().events.is_empty());
    }

    /// Google's "changes since" bookmark is taken before Hodie's own upload,
    /// so the next pull includes that upload. An event deleted in Hodie in
    /// between must not reappear.
    #[test]
    fn an_event_deleted_right_after_syncing_does_not_come_back() {
        let (store, cal) = linked_store();
        let mut google = FakeGoogle::with_calendar("g");
        let e = lock(&store).create_event(&timed("Oops", "2026-12-01T09:00", "2026-12-01T10:00", None, &cal), TZ, 0).unwrap();
        sync_calendar(&mut google, &store, &cal, 1000).unwrap();
        lock(&store).delete_event(&e.id, 2000).unwrap();
        sync_calendar(&mut google, &store, &cal, 3000).unwrap();
        assert!(lock(&store).data().events.is_empty());
        assert!(google.live("g").is_empty());
        sync_calendar(&mut google, &store, &cal, 4000).unwrap();
        assert!(lock(&store).data().events.is_empty());
    }

    #[test]
    fn single_occurrences_changed_in_hodie_and_on_google() {
        let (store, cal) = linked_store();
        let mut google = FakeGoogle::with_calendar("g");
        let series = lock(&store)
            .create_event(&timed("Standup", "2026-12-01T08:00", "2026-12-01T08:15", Some("FREQ=DAILY;COUNT=5"), &cal), TZ, 0)
            .unwrap();
        sync_calendar(&mut google, &store, &cal, 1000).unwrap();
        let sgid = lock(&store).data().events[0].google_id.clone().unwrap();

        // Changed in Hodie: Dec 2 moved to 9:00.
        lock(&store)
            .update_occurrence(&series.id, "2026-12-02T08:00:00", &timed("Standup (late)", "2026-12-02T09:00", "2026-12-02T09:15", None, &cal), 2000)
            .unwrap();
        // Deleted in Hodie: Dec 3.
        lock(&store).delete_occurrence(&series.id, "2026-12-03T08:00:00", 2000).unwrap();
        let outcome = sync_calendar(&mut google, &store, &cal, 3000).unwrap();
        assert!(outcome.errors.is_empty(), "{outcome:?}");
        // Dec 2 8:00 Chicago = 14:00 UTC.
        let instance = google.get("g", &format!("{sgid}_20261202T140000Z")).expect("the changed occurrence");
        assert_eq!(instance["summary"], "Standup (late)");
        assert_eq!(instance["recurringEventId"], json!(sgid));
        let rec = google.get("g", &sgid).unwrap()["recurrence"].clone();
        assert!(rec.to_string().contains("EXDATE;TZID=America/Chicago:20261203T080000"), "{rec}");

        // Changed on Google: Dec 4 renamed; Dec 5 cancelled.
        google.now = 4000;
        let mut moved = google_event("Standup (Thu)", "2026-12-04T08:30", "2026-12-04T08:45");
        moved["recurringEventId"] = json!(sgid);
        moved["originalStartTime"] = json!({ "dateTime": "2026-12-04T08:00:00", "timeZone": TZ });
        google.put("g", &format!("{sgid}_20261204T140000Z"), moved);
        google.put("g", &format!("{sgid}_20261205T140000Z"), json!({
            "recurringEventId": sgid, "originalStartTime": { "dateTime": "2026-12-05T08:00:00", "timeZone": TZ }
        }));
        google.delete_event("g", &format!("{sgid}_20261205T140000Z")).unwrap();
        sync_calendar(&mut google, &store, &cal, 5000).unwrap();

        let guard = lock(&store);
        let mut shown: Vec<(String, String)> = guard
            .occurrences(at("2026-12-01T00:00"), at("2026-12-08T00:00"))
            .into_iter()
            .map(|o| (o.original_start, o.title))
            .collect();
        shown.sort();
        let titles: Vec<&str> = shown.iter().map(|(_, t)| t.as_str()).collect();
        assert_eq!(titles, ["Standup", "Standup (late)", "Standup (Thu)"], "Dec 1, 2, 4; Dec 3 and 5 deleted");
    }

    #[test]
    fn expired_sync_token_falls_back_to_a_full_sync_without_duplicates() {
        let (store, cal) = linked_store();
        let mut google = FakeGoogle::with_calendar("g");
        google.put("g", "r1", google_event("Remote", "2026-12-02T09:00", "2026-12-02T10:00"));
        lock(&store).create_event(&timed("Local", "2026-12-01T09:00", "2026-12-01T10:00", None, &cal), TZ, 0).unwrap();
        sync_calendar(&mut google, &store, &cal, 1000).unwrap();

        google.expire_token = true;
        sync_calendar(&mut google, &store, &cal, 2000).unwrap();
        assert!(google.calls.iter().filter(|c| *c == "list -").count() >= 2, "{:?}", google.calls);
        assert_eq!(titles(&store), ["Local", "Remote"]);
        assert_eq!(google.live("g").len(), 2);
    }

    #[test]
    fn read_only_google_calendars_are_pulled_but_not_changed() {
        let (store, cal) = linked_store();
        let mut google = FakeGoogle::with_calendar("g");
        google.calendars.get_mut("g").unwrap().access_role = "reader".into();
        google.put("g", "h1", google_event("Holiday", "2026-12-25T00:00", "2026-12-25T23:00"));
        sync_calendar(&mut google, &store, &cal, 1000).unwrap();
        assert_eq!(titles(&store), ["Holiday"]);

        let id = lock(&store).data().events[0].id.clone();
        let err = lock(&store).update_event(&id, &timed("Mine now", "2026-12-25T00:00", "2026-12-25T23:00", None, &cal), None, 2000);
        assert!(err.unwrap_err().contains("only view"));
        assert!(lock(&store).delete_event(&id, 2000).is_err());
        assert!(lock(&store).create_event(&timed("New", "2026-12-26T09:00", "2026-12-26T10:00", None, &cal), TZ, 2000).is_err());
        sync_calendar(&mut google, &store, &cal, 3000).unwrap();
        assert!(!google.calls.iter().any(|c| c.starts_with("insert") || c.starts_with("patch") || c.starts_with("delete")));
    }

    #[test]
    fn events_already_imported_from_google_are_matched_by_uid() {
        let (store, cal) = linked_store();
        let mut google = FakeGoogle::with_calendar("g");
        let mut remote = google_event("Dentist", "2026-12-01T09:00", "2026-12-01T10:00");
        remote["iCalUID"] = json!("same-uid@google.com");
        google.put("g", "r1", remote);
        // The same event, imported earlier from an .ics export of Google.
        let ics = "BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:same-uid@google.com\nDTSTART;TZID=America/Chicago:20261201T090000\n\
            DTEND;TZID=America/Chicago:20261201T100000\nSUMMARY:Dentist\nEND:VEVENT\nEND:VCALENDAR\n";
        lock(&store).import_ics(ics, TZ, Some(&cal), 0).unwrap();

        sync_calendar(&mut google, &store, &cal, 1000).unwrap();
        assert_eq!(titles(&store), ["Dentist"], "not duplicated in Hodie");
        assert_eq!(google.live("g").len(), 1, "not duplicated on Google");
    }

    #[test]
    fn moving_an_event_between_synced_calendars() {
        let (store, home) = linked_store();
        let work = {
            let mut s = lock(&store);
            let w = s.create_calendar("Work", "#0b8043").unwrap();
            s.set_google_link(&w.id, Some(GoogleLink { calendar_id: "gw".into(), time_zone: TZ.into(), ..Default::default() })).unwrap();
            w.id
        };
        let mut google = FakeGoogle::with_calendar("g");
        google.calendars.insert("gw".into(), FakeCalendar { access_role: "owner".into(), ..Default::default() });
        let e = lock(&store).create_event(&timed("Review", "2026-12-01T09:00", "2026-12-01T10:00", None, &home), TZ, 0).unwrap();
        sync_calendar(&mut google, &store, &home, 1000).unwrap();

        lock(&store).update_event(&e.id, &timed("Review", "2026-12-01T09:00", "2026-12-01T10:00", None, &work), None, 2000).unwrap();
        sync_calendar(&mut google, &store, &home, 3000).unwrap();
        sync_calendar(&mut google, &store, &work, 3000).unwrap();
        assert!(google.live("g").is_empty(), "removed from the old calendar");
        assert_eq!(google.live("gw").len(), 1, "added to the new one");
        assert_eq!(titles(&store), ["Review"]);
    }

    #[test]
    fn reminders_google_cannot_store_survive_a_round_trip() {
        let (store, cal) = linked_store();
        let mut google = FakeGoogle::with_calendar("g");
        let mut input = timed("Birthday", "2026-12-03", "2026-12-03", None, &cal);
        input.all_day = true;
        input.reminders = vec![-540, 900]; // 9:00 AM on the day, and the day before
        lock(&store).create_event(&input, TZ, 0).unwrap();
        sync_calendar(&mut google, &store, &cal, 1000).unwrap();
        let gid = lock(&store).data().events[0].google_id.clone().unwrap();
        assert_eq!(google.get("g", &gid).unwrap()["reminders"]["overrides"], json!([{ "method": "popup", "minutes": 900 }]));

        // Google changes the title; Hodie keeps its "on the day" reminder.
        google.now = 2000;
        let mut v = google.get("g", &gid).unwrap().clone();
        v["summary"] = json!("Mom's birthday");
        google.put("g", &gid, v);
        sync_calendar(&mut google, &store, &cal, 3000).unwrap();
        let local = lock(&store).data().events[0].clone();
        assert_eq!(local.title, "Mom's birthday");
        assert_eq!(local.reminders, [-540, 900]);
    }

    #[test]
    fn unlinking_keeps_events_as_ordinary_ones() {
        let (store, cal) = linked_store();
        let mut google = FakeGoogle::with_calendar("g");
        google.put("g", "r1", google_event("Remote", "2026-12-02T09:00", "2026-12-02T10:00"));
        sync_calendar(&mut google, &store, &cal, 1000).unwrap();
        lock(&store).set_google_link(&cal, None).unwrap();
        let guard = lock(&store);
        assert_eq!(guard.data().events.len(), 1);
        assert!(guard.data().events[0].google_id.is_none());
        let info: &CalendarInfo = &guard.data().calendars[0];
        assert!(info.google.is_none());
    }

    #[test]
    fn delete_following_occurrences_syncs_to_google() {
        let (store, cal) = linked_store();
        let mut google = FakeGoogle::with_calendar("g");
        let series = lock(&store)
            .create_event(&timed("Standup", "2026-12-01T08:00", "2026-12-01T08:15", Some("FREQ=DAILY;COUNT=5"), &cal), TZ, 0)
            .unwrap();
        sync_calendar(&mut google, &store, &cal, 1000).unwrap();
        let sgid = lock(&store).data().events[0].google_id.clone().unwrap();

        // Change Dec 4 individually and sync it.
        lock(&store)
            .update_occurrence(
                &series.id,
                "2026-12-04T08:00:00",
                &timed("Standup (late)", "2026-12-04T09:00", "2026-12-04T09:15", None, &cal),
                2000,
            )
            .unwrap();
        sync_calendar(&mut google, &store, &cal, 3000).unwrap();
        let late_id = format!("{sgid}_20261204T140000Z");
        assert!(google.get("g", &late_id).is_some());

        // Delete Dec 3 and all following occurrences.
        lock(&store).delete_following_occurrences(&series.id, "2026-12-03T08:00:00", 4000).unwrap();
        let outcome = sync_calendar(&mut google, &store, &cal, 5000).unwrap();
        assert!(outcome.errors.is_empty(), "{outcome:?}");
        assert!(google.get("g", &late_id).is_none(), "future changed occurrence deleted on Google");
        let rec = google.get("g", &sgid).unwrap()["recurrence"].as_array().unwrap();
        assert!(
            rec.iter().any(|l| l.as_str() == Some("RRULE:FREQ=DAILY;UNTIL=20261203T055959Z")),
            "series truncated on Google: {rec:?}"
        );
    }
}
