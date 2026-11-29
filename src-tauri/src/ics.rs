//! Reading and writing iCalendar (.ics) files, the standard format calendar
//! apps use to exchange events (RFC 5545).
//!
//! Import understands events from Google Calendar, Outlook and other
//! Windows calendars (which name time zones like "Central Standard Time"),
//! Apple Calendar, Thunderbird and so on: one-time and repeating events,
//! deleted and changed occurrences, all-day events, and reminders (VALARM).

use crate::calendar::{Event, Millis, local_to_utc, normalize_rule, utc_from_ms};
use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveDateTime, NaiveTime, Offset, TimeZone, Utc, Weekday};
use chrono_tz::Tz;
use std::collections::{BTreeSet, HashMap};
use windows_timezones::WindowsTimezone;

// ---- Parsing the file format ------------------------------------------------

/// A block like `BEGIN:VEVENT ... END:VEVENT`.
#[derive(Debug, Clone, Default)]
pub struct Component {
    pub name: String,
    pub props: Vec<Property>,
    pub children: Vec<Component>,
}

/// A line like `DTSTART;TZID=America/Chicago:20261201T090000`.
#[derive(Debug, Clone)]
pub struct Property {
    pub name: String,
    pub params: Vec<(String, String)>,
    pub value: String,
}

impl Property {
    fn param(&self, name: &str) -> Option<&str> {
        self.params.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }
}

impl Component {
    fn prop(&self, name: &str) -> Option<&Property> {
        self.props.iter().find(|p| p.name == name)
    }

    fn props<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Property> + 'a {
        self.props.iter().filter(move |p| p.name == name)
    }

    fn text(&self, name: &str) -> Option<String> {
        self.prop(name).map(|p| unescape(&p.value))
    }
}

/// Parse an .ics file into its top-level components (usually one VCALENDAR).
pub fn parse(text: &str) -> Result<Vec<Component>, String> {
    let text = text.trim_start_matches('\u{feff}');

    // Long lines are "folded": continued on the next line, which starts with
    // a space or tab. Put them back together first.
    let mut lines: Vec<String> = Vec::new();
    for raw in text.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if let Some(rest) = line.strip_prefix(' ').or_else(|| line.strip_prefix('\t'))
            && let Some(last) = lines.last_mut()
        {
            last.push_str(rest);
            continue;
        }
        if !line.trim().is_empty() {
            lines.push(line.to_string());
        }
    }

    let mut stack = vec![Component { name: "ROOT".into(), ..Default::default() }];
    for line in &lines {
        let Some(prop) = parse_line(line) else { continue }; // skip malformed lines
        match prop.name.as_str() {
            "BEGIN" => stack.push(Component { name: prop.value.trim().to_ascii_uppercase(), ..Default::default() }),
            "END" if stack.len() > 1 => {
                let done = stack.pop().unwrap_or_default();
                if let Some(parent) = stack.last_mut() {
                    parent.children.push(done);
                }
            }
            "END" => {}
            _ => {
                if let Some(current) = stack.last_mut() {
                    current.props.push(prop);
                }
            }
        }
    }
    // Be forgiving about missing END lines.
    while stack.len() > 1 {
        let done = stack.pop().unwrap_or_default();
        if let Some(parent) = stack.last_mut() {
            parent.children.push(done);
        }
    }
    let root = stack.pop().unwrap_or_default();
    if !root.children.iter().any(|c| c.name == "VCALENDAR" || c.name == "VEVENT") {
        return Err("This doesn't look like a calendar (.ics) file.".into());
    }
    Ok(root.children)
}

/// Split `NAME;PARAM=value;PARAM="quoted":value` into its parts.
fn parse_line(line: &str) -> Option<Property> {
    let mut in_quotes = false;
    let mut colon = None;
    for (i, c) in line.char_indices() {
        match c {
            '"' => in_quotes = !in_quotes,
            ':' if !in_quotes => {
                colon = Some(i);
                break;
            }
            _ => {}
        }
    }
    let colon = colon?;
    let (head, value) = (&line[..colon], &line[colon + 1..]);

    let mut pieces = Vec::new();
    let mut current = String::new();
    in_quotes = false;
    for c in head.chars() {
        match c {
            '"' => {
                in_quotes = !in_quotes;
                current.push(c);
            }
            ';' if !in_quotes => pieces.push(std::mem::take(&mut current)),
            _ => current.push(c),
        }
    }
    pieces.push(current);

    let name = pieces.first()?.trim().to_ascii_uppercase();
    if name.is_empty() {
        return None;
    }
    let params = pieces[1..]
        .iter()
        .filter_map(|p| {
            let (k, v) = p.split_once('=')?;
            Some((k.trim().to_ascii_uppercase(), v.trim().trim_matches('"').to_string()))
        })
        .collect();
    Some(Property { name, params, value: value.to_string() })
}

/// Undo text escaping: `\n` -> new line, `\,` -> `,`, `\;` -> `;`, `\\` -> `\`.
fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n' | 'N') => out.push('\n'),
                Some(other) => out.push(other),
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace(';', "\\;").replace(',', "\\,").replace("\r\n", "\\n").replace('\n', "\\n").replace('\r', "")
}

/// A duration like `-PT15M`, `P1D`, `PT1H30M` or `P2W`, in minutes.
fn parse_duration_minutes(s: &str) -> Option<i64> {
    let s = s.trim();
    let (sign, s) = match s.as_bytes().first()? {
        b'-' => (-1, &s[1..]),
        b'+' => (1, &s[1..]),
        _ => (1, s),
    };
    let s = s.strip_prefix('P').or_else(|| s.strip_prefix('p'))?;
    let mut total_seconds: i64 = 0;
    let mut number = String::new();
    let mut in_time = false;
    let mut any = false;
    for c in s.chars() {
        match c.to_ascii_uppercase() {
            'T' => in_time = true,
            d if d.is_ascii_digit() => number.push(d),
            unit => {
                let n: i64 = number.parse().ok()?;
                number.clear();
                any = true;
                total_seconds += n * match (unit, in_time) {
                    ('W', false) => 7 * 86_400,
                    ('D', false) => 86_400,
                    ('H', true) => 3_600,
                    ('M', true) => 60,
                    ('S', true) => 1,
                    _ => return None,
                };
            }
        }
    }
    if !any || !number.is_empty() {
        return None;
    }
    Some(sign * (total_seconds as f64 / 60.0).round() as i64)
}

// ---- Times and time zones -----------------------------------------------------

/// The kinds of date/time values an .ics file can contain.
#[derive(Debug, Clone, Copy, PartialEq)]
enum IcsTime {
    /// An all-day date.
    Date(NaiveDate),
    /// A time with no time zone ("floating"): taken as the user's time zone.
    Floating(NaiveDateTime),
    Utc(DateTime<Utc>),
    Zoned(NaiveDateTime, Tz),
}

impl IcsTime {
    /// The time zone the event should be stored in.
    fn zone(self, default: Tz) -> Tz {
        match self {
            IcsTime::Zoned(_, tz) => tz,
            _ => default,
        }
    }

    /// Wall-clock time in `tz`. All-day dates become midnight.
    fn local_in(self, tz: Tz) -> NaiveDateTime {
        match self {
            IcsTime::Date(d) => d.and_time(NaiveTime::MIN),
            IcsTime::Floating(t) => t,
            IcsTime::Utc(t) => t.with_timezone(&tz).naive_local(),
            IcsTime::Zoned(t, zone) if zone == tz => t,
            IcsTime::Zoned(t, zone) => local_to_utc(zone, t).with_timezone(&tz).naive_local(),
        }
    }
}

/// Works out which real time zone a TZID refers to.
struct TzResolver {
    /// TZIDs defined in the file's VTIMEZONE blocks, with the IANA name some
    /// apps include (X-LIC-LOCATION).
    defined: HashMap<String, Option<Tz>>,
    unknown: BTreeSet<String>,
}

impl TzResolver {
    fn new(calendar: &Component) -> Self {
        let defined = calendar
            .children
            .iter()
            .filter(|c| c.name == "VTIMEZONE")
            .filter_map(|c| {
                let id = c.prop("TZID")?.value.trim().to_string();
                let location = c.prop("X-LIC-LOCATION").and_then(|p| p.value.trim().parse::<Tz>().ok());
                Some((id, location))
            })
            .collect();
        Self { defined, unknown: BTreeSet::new() }
    }

    fn resolve(&mut self, tzid: &str) -> Option<Tz> {
        let id = tzid.trim().trim_matches('"');
        if let Ok(tz) = id.parse::<Tz>() {
            return Some(tz);
        }
        // Names like "/mozilla.org/20050126_1/America/New_York": try the end.
        let parts: Vec<&str> = id.split('/').filter(|p| !p.is_empty()).collect();
        for k in (1..=3).rev() {
            if parts.len() > k
                && let Ok(tz) = parts[parts.len() - k..].join("/").parse::<Tz>()
            {
                return Some(tz);
            }
        }
        // Windows names, used by Outlook and other Windows calendars.
        if let Ok(windows) = id.parse::<WindowsTimezone>() {
            return Some(windows.into());
        }
        if let Some(Some(tz)) = self.defined.get(id) {
            return Some(*tz);
        }
        self.unknown.insert(id.to_string());
        None
    }

    fn time(&mut self, prop: &Property) -> Option<IcsTime> {
        let value = prop.value.trim();
        if prop.param("VALUE").is_some_and(|v| v.eq_ignore_ascii_case("DATE")) || value.len() == 8 {
            return NaiveDate::parse_from_str(&value[..value.len().min(8)], "%Y%m%d").ok().map(IcsTime::Date);
        }
        if let Some(utc) = value.strip_suffix('Z').or_else(|| value.strip_suffix('z')) {
            let t = NaiveDateTime::parse_from_str(utc, "%Y%m%dT%H%M%S").ok()?;
            return Some(IcsTime::Utc(Utc.from_utc_datetime(&t)));
        }
        let t = NaiveDateTime::parse_from_str(value, "%Y%m%dT%H%M%S").ok()?;
        match prop.param("TZID").and_then(|id| self.resolve(id)) {
            Some(tz) => Some(IcsTime::Zoned(t, tz)),
            None => Some(IcsTime::Floating(t)),
        }
    }

    /// All times in a property that can hold a list (EXDATE).
    fn times(&mut self, prop: &Property) -> Vec<IcsTime> {
        prop.value
            .split(',')
            .filter_map(|v| self.time(&Property { name: prop.name.clone(), params: prop.params.clone(), value: v.to_string() }))
            .collect()
    }
}

/// Read one `EXDATE...` line (as Google Calendar stores them in an event's
/// `recurrence` list) into wall-clock starts in `tz`. A date-only EXDATE on a
/// timed event means that day's occurrence, at `start_time`.
pub fn read_exdate_line(line: &str, tz: Tz, all_day: bool, start_time: NaiveTime) -> Vec<NaiveDateTime> {
    let Some(prop) = parse_line(line) else { return Vec::new() };
    if prop.name != "EXDATE" {
        return Vec::new();
    }
    let mut zones = TzResolver::new(&Component::default());
    zones
        .times(&prop)
        .into_iter()
        .map(|t| match t {
            IcsTime::Date(d) if !all_day => d.and_time(start_time),
            other => other.local_in(tz),
        })
        .collect()
}

// ---- Import -------------------------------------------------------------------

/// An event read from a file, before it's merged into the calendar.
#[derive(Debug, Clone)]
pub struct ImportedEvent {
    /// The event, with an empty `id` (given one when it's added).
    pub event: Event,
    /// For a changed single occurrence: the original start it replaces
    /// (RECURRENCE-ID), in the event's time zone.
    pub recurrence_id: Option<NaiveDateTime>,
    /// The file marks it as cancelled.
    pub cancelled: bool,
}

#[derive(Debug, Default)]
pub struct ParsedFile {
    pub events: Vec<ImportedEvent>,
    /// Things worth telling the user about (unknown time zones, ...).
    pub warnings: Vec<String>,
    /// Events that couldn't be read at all.
    pub skipped: usize,
    /// The calendar's name, if the file gives one (X-WR-CALNAME).
    pub calendar_name: Option<String>,
}

const MAX_TITLE_CHARS: usize = crate::calendar::MAX_TITLE_CHARS;
const MAX_NOTES_CHARS: usize = crate::calendar::MAX_NOTES_CHARS;

/// Read every event in an .ics file. `default_tz` is used for times that
/// don't say which time zone they're in.
pub fn read_events(text: &str, default_tz: Tz) -> Result<ParsedFile, String> {
    let components = parse(text)?;
    let mut result = ParsedFile::default();
    let mut bad_rules = 0;
    let mut extra_dates = 0;

    // Events can be inside VCALENDAR blocks or (rarely) at the top level.
    let mut calendars: Vec<&Component> = components.iter().filter(|c| c.name == "VCALENDAR").collect();
    let loose = Component {
        name: "VCALENDAR".into(),
        children: components.iter().filter(|c| c.name == "VEVENT").cloned().collect(),
        ..Default::default()
    };
    if !loose.children.is_empty() {
        calendars.push(&loose);
    }

    result.calendar_name = calendars
        .first()
        .and_then(|c| c.text("X-WR-CALNAME"))
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty());

    let mut unknown_zones = BTreeSet::new();
    for calendar in calendars {
        let mut zones = TzResolver::new(calendar);
        for vevent in calendar.children.iter().filter(|c| c.name == "VEVENT") {
            match read_event(vevent, &mut zones, default_tz) {
                Some((imported, rule_dropped, has_rdate)) => {
                    bad_rules += usize::from(rule_dropped);
                    extra_dates += usize::from(has_rdate);
                    result.events.push(imported);
                }
                None => result.skipped += 1,
            }
        }
        unknown_zones.extend(zones.unknown);
    }

    if !unknown_zones.is_empty() {
        let names: Vec<String> = unknown_zones.into_iter().collect();
        result.warnings.push(format!(
            "Unknown time zone{} {}: those times were read as your own time zone.",
            if names.len() == 1 { "" } else { "s" },
            names.join(", ")
        ));
    }
    if bad_rules > 0 {
        result.warnings.push(format!(
            "{bad_rules} event{} had a repeat rule Hodie can't use and {} imported as one-time events.",
            if bad_rules == 1 { "" } else { "s" },
            if bad_rules == 1 { "was" } else { "were" }
        ));
    }
    if extra_dates > 0 {
        result.warnings.push(format!(
            "{extra_dates} repeating event{} had extra individual dates (RDATE), which were left out.",
            if extra_dates == 1 { "" } else { "s" }
        ));
    }
    Ok(result)
}

/// Read one VEVENT. Returns the event, whether its repeat rule had to be
/// dropped, and whether it had extra dates (RDATE) that were left out.
fn read_event(vevent: &Component, zones: &mut TzResolver, default_tz: Tz) -> Option<(ImportedEvent, bool, bool)> {
    let start = zones.time(vevent.prop("DTSTART")?)?;
    let all_day = matches!(start, IcsTime::Date(_));
    let tz = start.zone(default_tz);
    let start_local = start.local_in(tz);

    // End: DTEND, or DTSTART + DURATION, or the standard defaults.
    let end_local = if let Some(end) = vevent.prop("DTEND").and_then(|p| zones.time(p)) {
        end.local_in(tz)
    } else if let Some(minutes) = vevent.prop("DURATION").and_then(|p| parse_duration_minutes(&p.value)) {
        start_local + Duration::minutes(minutes)
    } else if all_day {
        start_local + Duration::days(1)
    } else {
        start_local
    };
    let mut end_local = end_local.max(start_local);
    if all_day {
        // All-day events cover whole days.
        end_local = end_local.date().and_time(NaiveTime::MIN).max(start_local + Duration::days(1));
    }

    let mut title = vevent.text("SUMMARY").map(|t| t.trim().to_string()).unwrap_or_default();
    if title.is_empty() {
        title = "(No title)".into();
    }
    let title: String = title.chars().take(MAX_TITLE_CHARS).collect();
    let notes: String = vevent.text("DESCRIPTION").unwrap_or_default().chars().take(MAX_NOTES_CHARS).collect();

    // Repeat rule.
    let mut rule_dropped = false;
    let recurrence = vevent.prop("RRULE").and_then(|p| match normalize_rule(&p.value, tz, start_local, true) {
        Ok(rule) => Some(rule),
        Err(_) => {
            rule_dropped = true;
            None
        }
    });
    let has_rdate = recurrence.is_some() && vevent.prop("RDATE").is_some();

    // Deleted occurrences.
    let mut exdates: Vec<NaiveDateTime> = Vec::new();
    if recurrence.is_some() {
        for prop in vevent.props("EXDATE") {
            for t in zones.times(prop) {
                let local = match t {
                    // A date-only EXDATE on a timed event means that day's occurrence.
                    IcsTime::Date(d) if !all_day => d.and_time(start_local.time()),
                    other => other.local_in(tz),
                };
                if !exdates.contains(&local) {
                    exdates.push(local);
                }
            }
        }
    }

    // Reminders.
    let length_minutes = (end_local - start_local).num_minutes();
    let start_instant = local_to_utc(tz, start_local);
    let mut reminders: Vec<i32> = vevent
        .children
        .iter()
        .filter(|c| c.name == "VALARM")
        .filter_map(|alarm| {
            let trigger = alarm.prop("TRIGGER")?;
            let minutes_before = if trigger.param("VALUE").is_some_and(|v| v.eq_ignore_ascii_case("DATE-TIME")) {
                let at = zones.time(trigger)?;
                let at = local_to_utc(tz, at.local_in(tz));
                (start_instant - at).num_minutes()
            } else {
                let offset = parse_duration_minutes(&trigger.value)?;
                if trigger.param("RELATED").is_some_and(|r| r.eq_ignore_ascii_case("END")) {
                    -(length_minutes + offset)
                } else {
                    -offset
                }
            };
            i32::try_from(minutes_before).ok()
        })
        .filter(|m| (crate::calendar::MIN_MINUTES_BEFORE..=crate::calendar::MAX_MINUTES_BEFORE).contains(m))
        .collect();
    reminders.sort_unstable();
    reminders.dedup();
    reminders.truncate(crate::calendar::MAX_REMINDERS);

    let recurrence_id = vevent.prop("RECURRENCE-ID").and_then(|p| zones.time(p)).map(|t| t.local_in(tz));
    let cancelled = vevent.prop("STATUS").is_some_and(|p| p.value.trim().eq_ignore_ascii_case("CANCELLED"));
    let uid = vevent.prop("UID").map(|p| p.value.trim().to_string()).filter(|u| !u.is_empty());

    let event = Event {
        id: String::new(),
        title,
        notes,
        all_day,
        start: start_local,
        end: end_local,
        time_zone: tz.name().to_string(),
        recurrence: if recurrence_id.is_some() { None } else { recurrence },
        exdates,
        reminders,
        series_id: None,
        original_start: None,
        uid,
        // Set when the event is added to a calendar.
        calendar_id: String::new(),
        ..Default::default()
    };
    Some((ImportedEvent { event, recurrence_id, cancelled }, rule_dropped, has_rdate))
}

// ---- Export -------------------------------------------------------------------

/// Write events as an .ics file. Changed single occurrences are written with
/// their series' UID and a RECURRENCE-ID, as the standard expects.
pub fn write_calendar(events: &[Event], name: &str, now: Millis) -> String {
    let mut out = Writer::default();
    out.line("BEGIN:VCALENDAR");
    out.line("VERSION:2.0");
    out.line("PRODID:-//Hodie//Hodie Calendar//EN");
    out.line("CALSCALE:GREGORIAN");
    out.line(&format!("X-WR-CALNAME:{}", escape(name)));

    // Time zone definitions, for apps that need them.
    let year = utc_from_ms(now).year();
    let zones: BTreeSet<String> = events.iter().filter(|e| !e.all_day).map(|e| e.time_zone.clone()).collect();
    for name in zones {
        if let Ok(tz) = name.parse::<Tz>()
            && tz != Tz::UTC
            && tz != Tz::Etc__UTC
        {
            write_vtimezone(&mut out, tz, year);
        }
    }

    let stamp = utc_from_ms(now).format("%Y%m%dT%H%M%SZ").to_string();
    let by_id: HashMap<&str, &Event> = events.iter().map(|e| (e.id.as_str(), e)).collect();
    for event in events {
        out.line("BEGIN:VEVENT");
        // A changed occurrence shares its series' UID.
        let series = event.series_id.as_deref().and_then(|id| by_id.get(id));
        let uid = series.map(|s| s.uid()).unwrap_or_else(|| event.uid());
        out.line(&format!("UID:{uid}"));
        out.line(&format!("DTSTAMP:{stamp}"));
        out.line(&time_line("DTSTART", event, event.start));
        out.line(&time_line("DTEND", event, event.end));
        out.line(&format!("SUMMARY:{}", escape(&event.title)));
        if !event.notes.is_empty() {
            out.line(&format!("DESCRIPTION:{}", escape(&event.notes)));
        }
        if let Some(rule) = &event.recurrence {
            out.line(&format!("RRULE:{rule}"));
            for exdate in &event.exdates {
                out.line(&time_line("EXDATE", event, *exdate));
            }
        }
        if let (Some(series), Some(original)) = (series, event.original_start) {
            out.line(&time_line("RECURRENCE-ID", series, original));
        }
        for &minutes_before in &event.reminders {
            out.line("BEGIN:VALARM");
            out.line("ACTION:DISPLAY");
            out.line(&format!("DESCRIPTION:{}", escape(&event.title)));
            out.line(&format!("TRIGGER:{}", format_trigger(minutes_before)));
            out.line("END:VALARM");
        }
        out.line("END:VEVENT");
    }
    out.line("END:VCALENDAR");
    out.text
}

/// A DTSTART-style line for a wall-clock time of `event`.
fn time_line(name: &str, event: &Event, local: NaiveDateTime) -> String {
    if event.all_day {
        format!("{name};VALUE=DATE:{}", local.format("%Y%m%d"))
    } else {
        let tz = event.tz();
        if tz == Tz::UTC || tz == Tz::Etc__UTC {
            format!("{name}:{}", local.format("%Y%m%dT%H%M%SZ"))
        } else {
            format!("{name};TZID={}:{}", tz.name(), local.format("%Y%m%dT%H%M%S"))
        }
    }
}

/// "15 minutes before" -> `-PT15M`; "9 hours after" -> `PT9H`.
fn format_trigger(minutes_before: i32) -> String {
    let sign = if minutes_before > 0 { "-" } else { "" };
    let m = minutes_before.unsigned_abs();
    if m > 0 && m.is_multiple_of(7 * 1440) {
        return format!("{sign}P{}W", m / (7 * 1440));
    }
    let (days, hours, minutes) = (m / 1440, (m % 1440) / 60, m % 60);
    let mut s = format!("{sign}P");
    if days > 0 {
        s.push_str(&format!("{days}D"));
    }
    if hours > 0 || minutes > 0 || days == 0 {
        s.push('T');
        if hours > 0 {
            s.push_str(&format!("{hours}H"));
        }
        if minutes > 0 || hours == 0 {
            s.push_str(&format!("{minutes}M"));
        }
    }
    s
}

/// Builds the file text: CRLF line endings, lines folded at 75 bytes.
#[derive(Default)]
struct Writer {
    text: String,
}

impl Writer {
    fn line(&mut self, line: &str) {
        let mut width = 0;
        for c in line.chars() {
            if width + c.len_utf8() > 75 {
                self.text.push_str("\r\n ");
                width = 1;
            }
            self.text.push(c);
            width += c.len_utf8();
        }
        self.text.push_str("\r\n");
    }
}

/// Describe a time zone's daylight saving rules (as of `year`) in a
/// VTIMEZONE block, for calendar apps that don't know IANA names.
fn write_vtimezone(out: &mut Writer, tz: Tz, year: i32) {
    let offset_at = |t: DateTime<Utc>| tz.offset_from_utc_datetime(&t.naive_utc()).fix().local_minus_utc();
    let year_start = Utc.with_ymd_and_hms(year, 1, 1, 0, 0, 0).single();
    let Some(year_start) = year_start else { return };

    // Find the moments in the year when the UTC offset changes.
    let mut transitions = Vec::new();
    let mut day = year_start;
    let mut previous = offset_at(day);
    while day.year() == year {
        let next = day + Duration::days(1);
        let offset = offset_at(next);
        if offset != previous {
            // Narrow it down to the exact minute.
            let (mut lo, mut hi) = (0i64, 24 * 60);
            while hi - lo > 1 {
                let mid = (lo + hi) / 2;
                if offset_at(day + Duration::minutes(mid)) == previous { lo = mid } else { hi = mid }
            }
            transitions.push((day + Duration::minutes(hi), previous, offset));
            previous = offset;
        }
        day = next;
    }

    out.line("BEGIN:VTIMEZONE");
    out.line(&format!("TZID:{}", tz.name()));
    out.line(&format!("X-LIC-LOCATION:{}", tz.name()));
    if transitions.len() == 2 {
        for (at, from, to) in transitions {
            // The rule, in local time before the change, e.g. "2nd Sunday of March, 2:00".
            let local = (at + Duration::seconds(i64::from(from))).naive_utc();
            let weekday = local.weekday();
            let days_in_month = days_in_month(local.year(), local.month());
            let nth: i32 = if local.day() + 7 > days_in_month { -1 } else { ((local.day() - 1) / 7 + 1) as i32 };
            let first = nth_weekday(1970, local.month(), weekday, nth).unwrap_or(local.date());
            let kind = if to > from { "DAYLIGHT" } else { "STANDARD" };
            out.line(&format!("BEGIN:{kind}"));
            out.line(&format!("DTSTART:{}", first.and_time(local.time()).format("%Y%m%dT%H%M%S")));
            out.line(&format!("TZOFFSETFROM:{}", format_offset(from)));
            out.line(&format!("TZOFFSETTO:{}", format_offset(to)));
            out.line(&format!(
                "RRULE:FREQ=YEARLY;BYMONTH={};BYDAY={nth}{}",
                local.month(),
                weekday_code(weekday)
            ));
            out.line(&format!("END:{kind}"));
        }
    } else {
        // No daylight saving (or rules too unusual to describe): one offset.
        let offset = offset_at(Utc::now());
        out.line("BEGIN:STANDARD");
        out.line("DTSTART:19700101T000000");
        out.line(&format!("TZOFFSETFROM:{}", format_offset(offset)));
        out.line(&format!("TZOFFSETTO:{}", format_offset(offset)));
        out.line("END:STANDARD");
    }
    out.line("END:VTIMEZONE");
}

fn format_offset(seconds: i32) -> String {
    let sign = if seconds < 0 { '-' } else { '+' };
    let s = seconds.unsigned_abs();
    format!("{sign}{:02}{:02}", s / 3600, (s % 3600) / 60)
}

fn weekday_code(day: Weekday) -> &'static str {
    ["MO", "TU", "WE", "TH", "FR", "SA", "SU"][day.num_days_from_monday() as usize]
}

fn days_in_month(year: i32, month: u32) -> u32 {
    let next = if month == 12 { NaiveDate::from_ymd_opt(year + 1, 1, 1) } else { NaiveDate::from_ymd_opt(year, month + 1, 1) };
    next.and_then(|n| n.pred_opt()).map(|d| d.day()).unwrap_or(28)
}

/// The nth `weekday` of a month (n = -1 for the last one).
fn nth_weekday(year: i32, month: u32, weekday: Weekday, n: i32) -> Option<NaiveDate> {
    if n == -1 {
        let last = NaiveDate::from_ymd_opt(year, month, days_in_month(year, month))?;
        let back = (7 + last.weekday().num_days_from_monday() - weekday.num_days_from_monday()) % 7;
        return last.checked_sub_signed(Duration::days(i64::from(back)));
    }
    NaiveDate::from_weekday_of_month_opt(year, month, weekday, u8::try_from(n).ok()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chicago() -> Tz {
        "America/Chicago".parse().unwrap()
    }

    fn local(text: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M").unwrap()
    }

    fn read(text: &str) -> ParsedFile {
        read_events(text, chicago()).unwrap()
    }

    #[test]
    fn reads_a_simple_event() {
        let file = read(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:abc@example.com\r\n\
             DTSTART;TZID=America/Chicago:20261201T090000\r\nDTEND;TZID=America/Chicago:20261201T100000\r\n\
             SUMMARY:Dentist\\, Dr. Lee\r\nDESCRIPTION:Bring forms\\nand insurance card\r\n\
             END:VEVENT\r\nEND:VCALENDAR\r\n",
        );
        assert_eq!(file.events.len(), 1);
        let e = &file.events[0].event;
        assert_eq!(e.title, "Dentist, Dr. Lee");
        assert_eq!(e.notes, "Bring forms\nand insurance card");
        assert_eq!((e.start, e.end), (local("2026-12-01T09:00"), local("2026-12-01T10:00")));
        assert_eq!(e.time_zone, "America/Chicago");
        assert_eq!(e.uid.as_deref(), Some("abc@example.com"));
        assert!(file.warnings.is_empty());
    }

    /// Windows calendars (Outlook, and probably VueMinder) name time zones
    /// like "Central Standard Time".
    #[test]
    fn understands_windows_time_zone_names() {
        let file = read(
            "BEGIN:VCALENDAR\nBEGIN:VTIMEZONE\nTZID:Central Standard Time\nEND:VTIMEZONE\nBEGIN:VEVENT\n\
             DTSTART;TZID=\"Central Standard Time\":20261201T080000\nDURATION:PT30M\nSUMMARY:Standup\n\
             END:VEVENT\nEND:VCALENDAR\n",
        );
        let e = &file.events[0].event;
        assert_eq!(e.time_zone, "America/Chicago");
        assert_eq!(e.end, local("2026-12-01T08:30"));
    }

    #[test]
    fn understands_x_lic_location_and_long_tzids() {
        let file = read(
            "BEGIN:VCALENDAR\nBEGIN:VTIMEZONE\nTZID:My Custom Zone\nX-LIC-LOCATION:Europe/Paris\nEND:VTIMEZONE\n\
             BEGIN:VEVENT\nDTSTART;TZID=My Custom Zone:20261201T080000\nSUMMARY:A\nEND:VEVENT\n\
             BEGIN:VEVENT\nDTSTART;TZID=/mozilla.org/20050126_1/America/New_York:20261201T080000\nSUMMARY:B\nEND:VEVENT\n\
             END:VCALENDAR\n",
        );
        assert_eq!(file.events[0].event.time_zone, "Europe/Paris");
        assert_eq!(file.events[1].event.time_zone, "America/New_York");
    }

    #[test]
    fn unknown_time_zones_fall_back_with_a_warning() {
        let file = read("BEGIN:VCALENDAR\nBEGIN:VEVENT\nDTSTART;TZID=Mars Time:20261201T080000\nSUMMARY:A\nEND:VEVENT\nEND:VCALENDAR\n");
        assert_eq!(file.events[0].event.time_zone, "America/Chicago");
        assert_eq!(file.events[0].event.start, local("2026-12-01T08:00"));
        assert_eq!(file.warnings.len(), 1);
        assert!(file.warnings[0].contains("Mars Time"));
    }

    #[test]
    fn utc_times_become_local_times() {
        let file = read("BEGIN:VCALENDAR\nBEGIN:VEVENT\nDTSTART:20261201T150000Z\nDTEND:20261201T160000Z\nSUMMARY:A\nEND:VEVENT\nEND:VCALENDAR\n");
        let e = &file.events[0].event;
        assert_eq!(e.start, local("2026-12-01T09:00"), "15:00 UTC is 9:00 in Chicago");
        assert_eq!(e.time_zone, "America/Chicago");
    }

    #[test]
    fn all_day_events_and_their_reminders() {
        let file = read(
            "BEGIN:VCALENDAR\nBEGIN:VEVENT\nDTSTART;VALUE=DATE:20261203\nDTEND;VALUE=DATE:20261204\n\
             RRULE:FREQ=YEARLY\nSUMMARY:Mom's birthday\n\
             BEGIN:VALARM\nACTION:DISPLAY\nTRIGGER:-PT15H\nEND:VALARM\n\
             BEGIN:VALARM\nACTION:DISPLAY\nTRIGGER:PT9H\nEND:VALARM\n\
             END:VEVENT\nEND:VCALENDAR\n",
        );
        let e = &file.events[0].event;
        assert!(e.all_day);
        assert_eq!((e.start, e.end), (local("2026-12-03T00:00"), local("2026-12-04T00:00")));
        assert_eq!(e.recurrence.as_deref(), Some("FREQ=YEARLY"));
        // 9:00 AM the day before, and 9:00 AM on the day.
        assert_eq!(e.reminders, [-540, 900]);
    }

    #[test]
    fn reminder_variations() {
        let file = read(
            "BEGIN:VCALENDAR\nBEGIN:VEVENT\nDTSTART:20261201T150000Z\nDTEND:20261201T160000Z\nSUMMARY:A\n\
             BEGIN:VALARM\nTRIGGER:-P1D\nEND:VALARM\n\
             BEGIN:VALARM\nTRIGGER;RELATED=END:-PT30M\nEND:VALARM\n\
             BEGIN:VALARM\nTRIGGER;VALUE=DATE-TIME:20261201T144500Z\nEND:VALARM\n\
             BEGIN:VALARM\nTRIGGER:-PT10M\nEND:VALARM\n\
             BEGIN:VALARM\nTRIGGER:-PT10M\nEND:VALARM\n\
             END:VEVENT\nEND:VCALENDAR\n",
        );
        // 1 day before; 30 minutes before the end of a 1-hour event (= 30
        // minutes after the start); an exact time 15 minutes before; and 10
        // minutes before (twice, kept once).
        assert_eq!(file.events[0].event.reminders, [-30, 10, 15, 1440]);
    }

    #[test]
    fn deleted_and_changed_occurrences() {
        let file = read(
            "BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:series-1\nDTSTART;TZID=America/Chicago:20261201T080000\n\
             DTEND;TZID=America/Chicago:20261201T090000\nRRULE:FREQ=DAILY;UNTIL=20261210T140000Z\n\
             EXDATE;TZID=America/Chicago:20261203T080000,20261204T080000\nEXDATE:20261205T140000Z\nSUMMARY:Daily\nEND:VEVENT\n\
             BEGIN:VEVENT\nUID:series-1\nRECURRENCE-ID;TZID=America/Chicago:20261202T080000\n\
             DTSTART;TZID=America/Chicago:20261202T100000\nDTEND;TZID=America/Chicago:20261202T110000\nSUMMARY:Moved\nEND:VEVENT\n\
             END:VCALENDAR\n",
        );
        assert_eq!(file.events.len(), 2);
        let series = &file.events[0];
        assert_eq!(
            series.event.exdates,
            [local("2026-12-03T08:00"), local("2026-12-04T08:00"), local("2026-12-05T08:00")]
        );
        let moved = &file.events[1];
        assert_eq!(moved.recurrence_id, Some(local("2026-12-02T08:00")));
        assert_eq!(moved.event.start, local("2026-12-02T10:00"));
        assert!(moved.event.recurrence.is_none());
    }

    #[test]
    fn folded_lines_and_quoted_params() {
        let file = read(
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nDTSTART;TZID=\"America/Chicago\":20261201T080000\r\n\
             SUMMARY:A very long title that was folded\r\n  across two lines\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
        );
        assert_eq!(file.events[0].event.title, "A very long title that was folded across two lines");
    }

    #[test]
    fn unusable_rules_become_one_time_events() {
        let file = read("BEGIN:VCALENDAR\nBEGIN:VEVENT\nDTSTART:20261201T150000Z\nRRULE:FREQ=MINUTELY\nSUMMARY:A\nEND:VEVENT\nEND:VCALENDAR\n");
        assert!(file.events[0].event.recurrence.is_none());
        assert_eq!(file.warnings.len(), 1);
    }

    #[test]
    fn events_without_a_start_are_skipped() {
        let file = read("BEGIN:VCALENDAR\nBEGIN:VEVENT\nSUMMARY:No start\nEND:VEVENT\nEND:VCALENDAR\n");
        assert!(file.events.is_empty());
        assert_eq!(file.skipped, 1);
    }

    #[test]
    fn rejects_files_that_are_not_calendars() {
        assert!(read_events("hello world", chicago()).is_err());
        assert!(read_events("", chicago()).is_err());
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration_minutes("-PT15M"), Some(-15));
        assert_eq!(parse_duration_minutes("PT1H30M"), Some(90));
        assert_eq!(parse_duration_minutes("P1DT2H"), Some(26 * 60));
        assert_eq!(parse_duration_minutes("P2W"), Some(2 * 7 * 1440));
        assert_eq!(parse_duration_minutes("-P0D"), Some(0));
        assert_eq!(parse_duration_minutes("15M"), None);
        assert_eq!(parse_duration_minutes("PT"), None);
    }

    #[test]
    fn triggers() {
        assert_eq!(format_trigger(15), "-PT15M");
        assert_eq!(format_trigger(0), "PT0M");
        assert_eq!(format_trigger(90), "-PT1H30M");
        assert_eq!(format_trigger(1440), "-P1D");
        assert_eq!(format_trigger(900), "-PT15H");
        assert_eq!(format_trigger(-540), "PT9H");
        assert_eq!(format_trigger(2 * 7 * 1440), "-P2W");
        assert_eq!(format_trigger(1500), "-P1DT1H");
        for m in [15, 0, 90, 1440, 900, -540, 20160, 1500, 61] {
            assert_eq!(parse_duration_minutes(&format_trigger(m)), Some(-i64::from(m)), "round trip {m}");
        }
    }

    #[test]
    fn writes_folded_crlf_lines() {
        let mut w = Writer::default();
        w.line(&format!("SUMMARY:{}", "é".repeat(60)));
        for line in w.text.split("\r\n").filter(|l| !l.is_empty()) {
            assert!(line.len() <= 75, "line too long: {} bytes", line.len());
        }
        let parsed = parse(&format!("BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\n{}END:VEVENT\r\nEND:VCALENDAR\r\n", w.text)).unwrap();
        assert_eq!(parsed[0].children[0].prop("SUMMARY").unwrap().value, "é".repeat(60));
    }

    #[test]
    fn vtimezone_describes_daylight_saving() {
        let mut w = Writer::default();
        write_vtimezone(&mut w, chicago(), 2026);
        let text = w.text;
        assert!(text.contains("BEGIN:DAYLIGHT"));
        assert!(text.contains("RRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=2SU"), "{text}");
        assert!(text.contains("RRULE:FREQ=YEARLY;BYMONTH=11;BYDAY=1SU"), "{text}");
        assert!(text.contains("TZOFFSETFROM:-0600\r\nTZOFFSETTO:-0500"));
        // Changes happen at 2:00 AM exactly (no stray seconds), on dates
        // that follow the rule.
        assert!(text.contains("DTSTART:19700308T020000"), "{text}");
        assert!(text.contains("DTSTART:19701101T020000"), "{text}");

        let mut w = Writer::default();
        write_vtimezone(&mut w, "Asia/Tokyo".parse().unwrap(), 2026);
        assert!(w.text.contains("TZOFFSETTO:+0900") && !w.text.contains("DAYLIGHT"));
    }

    fn sample_events() -> Vec<Event> {
        let base = Event {
            id: "a".into(),
            title: "Book club; bring snacks, chairs".into(),
            notes: "Line one\nLine two".into(),
            all_day: false,
            start: local("2026-12-01T09:00"),
            end: local("2026-12-01T10:30"),
            time_zone: "America/Chicago".into(),
            recurrence: Some("FREQ=MONTHLY;BYDAY=1TU;COUNT=10".into()),
            exdates: vec![local("2027-01-05T09:00")],
            reminders: vec![15, 1440],
            series_id: None,
            original_start: None,
            uid: None,
            calendar_id: "cal".into(),
            ..Default::default()
        };
        let exception = Event {
            id: "b".into(),
            title: "Book club (moved)".into(),
            notes: String::new(),
            recurrence: None,
            exdates: vec![],
            start: local("2027-02-03T18:00"),
            end: local("2027-02-03T19:30"),
            series_id: Some("a".into()),
            original_start: Some(local("2027-02-02T09:00")),
            ..base.clone()
        };
        let birthday = Event {
            id: "c".into(),
            title: "Mom's birthday".into(),
            notes: String::new(),
            all_day: true,
            start: local("2026-12-03T00:00"),
            end: local("2026-12-04T00:00"),
            recurrence: Some("FREQ=YEARLY".into()),
            exdates: vec![],
            reminders: vec![-540, 900],
            uid: Some("imported@example.com".into()),
            ..base.clone()
        };
        vec![base, exception, birthday]
    }

    /// Exporting and importing again gives back the same events.
    #[test]
    fn export_then_import_round_trip() {
        let events = sample_events();
        let text = write_calendar(&events, "Hodie", 0);
        let back = read(&text);
        assert_eq!(back.events.len(), 3);
        assert!(back.warnings.is_empty(), "{:?}", back.warnings);

        let series = &back.events[0];
        assert_eq!(series.event.title, events[0].title);
        assert_eq!(series.event.notes, events[0].notes);
        assert_eq!((series.event.start, series.event.end), (events[0].start, events[0].end));
        assert_eq!(series.event.recurrence, events[0].recurrence);
        assert_eq!(series.event.exdates, events[0].exdates);
        assert_eq!(series.event.reminders, events[0].reminders);
        assert_eq!(series.event.uid.as_deref(), Some("a@hodie"));

        let moved = &back.events[1];
        assert_eq!(moved.event.uid.as_deref(), Some("a@hodie"), "shares the series' UID");
        assert_eq!(moved.recurrence_id, Some(local("2027-02-02T09:00")));
        assert_eq!(moved.event.start, local("2027-02-03T18:00"));

        let birthday = &back.events[2];
        assert!(birthday.event.all_day);
        assert_eq!(birthday.event.reminders, [-540, 900]);
        assert_eq!(birthday.event.uid.as_deref(), Some("imported@example.com"));
    }
}
