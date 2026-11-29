//! The real Google Calendar API (v3), over HTTPS.

use super::auth::{self, Tokens};
use super::sync::{ApiError, EventPage, GoogleApi};
use reqwest::Method;
use reqwest::blocking::Client;
use serde::Serialize;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const BASE: &str = "https://www.googleapis.com/calendar/v3/";

/// One of the user's Google calendars.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GoogleCalendar {
    pub id: String,
    pub name: String,
    pub color: String,
    /// "owner", "writer", "reader" or "freeBusyReader".
    pub access_role: String,
    pub primary: bool,
    pub time_zone: String,
    pub default_reminders: Vec<i32>,
}

impl GoogleCalendar {
    pub fn read_only(&self) -> bool {
        !matches!(self.access_role.as_str(), "owner" | "writer")
    }

    fn from_json(v: &Value) -> Option<Self> {
        Some(GoogleCalendar {
            id: v.get("id")?.as_str()?.to_string(),
            name: v
                .get("summaryOverride")
                .or_else(|| v.get("summary"))
                .and_then(Value::as_str)
                .unwrap_or("(Untitled)")
                .to_string(),
            color: v.get("backgroundColor").and_then(Value::as_str).unwrap_or("#2f6fde").to_string(),
            access_role: v.get("accessRole").and_then(Value::as_str).unwrap_or("owner").to_string(),
            primary: v.get("primary").and_then(Value::as_bool).unwrap_or(false),
            time_zone: v.get("timeZone").and_then(Value::as_str).unwrap_or_default().to_string(),
            default_reminders: read_default_reminders(v),
        })
    }
}

fn read_default_reminders(v: &Value) -> Vec<i32> {
    let mut list: Vec<i32> = v
        .get("defaultReminders")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|r| r.get("minutes").and_then(Value::as_i64))
        .filter_map(|m| i32::try_from(m).ok())
        .collect();
    list.sort_unstable();
    list.dedup();
    list
}

/// A signed-in connection to Google Calendar.
pub struct GoogleClient {
    http: Client,
    refresh_token: String,
    access: Option<(String, Instant)>,
}

impl GoogleClient {
    pub fn new(refresh_token: String, tokens: Option<&Tokens>) -> Self {
        let http = Client::builder().timeout(Duration::from_secs(60)).build().unwrap_or_default();
        let access = tokens.map(|t| (t.access_token.clone(), Instant::now() + t.expires_in));
        GoogleClient { http, refresh_token, access }
    }

    pub fn refresh_token(&self) -> &str {
        &self.refresh_token
    }

    /// A valid access token, refreshed if it's about to expire.
    fn token(&mut self) -> Result<String, ApiError> {
        if let Some((token, expires)) = &self.access
            && Instant::now() + Duration::from_secs(60) < *expires
        {
            return Ok(token.clone());
        }
        let tokens = auth::refresh(&self.http, &self.refresh_token)?;
        if let Some(new_refresh) = &tokens.refresh_token {
            self.refresh_token = new_refresh.clone();
        }
        self.access = Some((tokens.access_token.clone(), Instant::now() + tokens.expires_in));
        Ok(tokens.access_token)
    }

    fn url(path: &[&str], query: &[(&str, &str)]) -> Result<reqwest::Url, ApiError> {
        let mut url = reqwest::Url::parse(BASE).map_err(|e| ApiError::Other(e.to_string()))?;
        {
            let mut segments = url.path_segments_mut().map_err(|_| ApiError::Other("bad URL".into()))?;
            segments.pop_if_empty();
            // Calendar ids contain characters like '@' and '#'; this encodes them.
            segments.extend(path);
        }
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        Ok(url)
    }

    /// Send a request, refreshing the sign-in once if Google says it expired.
    fn call(&mut self, method: Method, url: reqwest::Url, body: Option<&Value>) -> Result<Value, ApiError> {
        for attempt in 0..2 {
            let token = self.token()?;
            let mut request = self.http.request(method.clone(), url.clone()).bearer_auth(token);
            if let Some(body) = body {
                request = request.json(body);
            }
            let response = request.send().map_err(|e| ApiError::Other(format!("Couldn't reach Google: {e}")))?;
            let status = response.status().as_u16();
            if status == 401 && attempt == 0 {
                self.access = None;
                continue;
            }
            let text = response.text().unwrap_or_default();
            let json: Value = if text.trim().is_empty() { Value::Null } else { serde_json::from_str(&text).unwrap_or(Value::Null) };
            return match status {
                200..=299 => Ok(json),
                401 => Err(ApiError::Unauthorized),
                404 => Err(ApiError::NotFound),
                409 => Err(ApiError::AlreadyExists),
                410 => Err(ApiError::SyncTokenExpired),
                _ => {
                    let message = json["error"]["message"].as_str().unwrap_or("unknown error");
                    Err(ApiError::Other(format!("Google Calendar error {status}: {message}")))
                }
            };
        }
        Err(ApiError::Unauthorized)
    }

    /// The user's email address (the id of their main calendar).
    pub fn account_email(&mut self) -> Result<String, ApiError> {
        let v = self.call(Method::GET, Self::url(&["calendars", "primary"], &[])?, None)?;
        v["id"].as_str().map(String::from).ok_or(ApiError::Other("Couldn't read the Google account.".into()))
    }

    pub fn list_calendars(&mut self) -> Result<Vec<GoogleCalendar>, ApiError> {
        let mut calendars = Vec::new();
        let mut page: Option<String> = None;
        loop {
            let mut query = vec![("maxResults", "250")];
            if let Some(p) = &page {
                query.push(("pageToken", p));
            }
            let v = self.call(Method::GET, Self::url(&["users", "me", "calendarList"], &query)?, None)?;
            calendars.extend(v["items"].as_array().into_iter().flatten().filter_map(GoogleCalendar::from_json));
            page = v["nextPageToken"].as_str().map(String::from);
            if page.is_none() {
                break;
            }
        }
        // Main calendar first, then by name.
        calendars.sort_by(|a, b| b.primary.cmp(&a.primary).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        Ok(calendars)
    }

    /// Create a new Google calendar.
    pub fn create_calendar(&mut self, name: &str, time_zone: &str) -> Result<GoogleCalendar, ApiError> {
        let v = self.call(Method::POST, Self::url(&["calendars"], &[])?, Some(&json!({ "summary": name, "timeZone": time_zone })))?;
        let mut calendar = GoogleCalendar::from_json(&v).ok_or(ApiError::Other("Couldn't create the calendar.".into()))?;
        calendar.access_role = "owner".into();
        Ok(calendar)
    }
}

impl GoogleApi for GoogleClient {
    fn list_events(&mut self, calendar_id: &str, sync_token: Option<&str>, page_token: Option<&str>) -> Result<EventPage, ApiError> {
        let mut query = vec![("maxResults", "2500"), ("singleEvents", "false"), ("showDeleted", "true")];
        if let Some(t) = sync_token {
            query.push(("syncToken", t));
        }
        if let Some(p) = page_token {
            query.push(("pageToken", p));
        }
        let url = Self::url(&["calendars", calendar_id, "events"], &query)?;
        let v = self.call(Method::GET, url, None)?;
        Ok(EventPage {
            items: v["items"].as_array().cloned().unwrap_or_default(),
            next_page_token: v["nextPageToken"].as_str().map(String::from),
            next_sync_token: v["nextSyncToken"].as_str().map(String::from),
            time_zone: v["timeZone"].as_str().map(String::from),
            default_reminders: v.get("defaultReminders").map(|_| read_default_reminders(&v)),
            access_role: v["accessRole"].as_str().map(String::from),
        })
    }

    fn insert_event(&mut self, calendar_id: &str, body: &Value) -> Result<Value, ApiError> {
        self.call(Method::POST, Self::url(&["calendars", calendar_id, "events"], &[])?, Some(body))
    }

    fn patch_event(&mut self, calendar_id: &str, event_id: &str, body: &Value) -> Result<Value, ApiError> {
        self.call(Method::PATCH, Self::url(&["calendars", calendar_id, "events", event_id], &[])?, Some(body))
    }

    fn delete_event(&mut self, calendar_id: &str, event_id: &str) -> Result<(), ApiError> {
        match self.call(Method::DELETE, Self::url(&["calendars", calendar_id, "events", event_id], &[])?, None) {
            Ok(_) => Ok(()),
            // Already deleted.
            Err(ApiError::SyncTokenExpired) => Err(ApiError::NotFound),
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calendar_ids_are_encoded_in_urls() {
        let url = GoogleClient::url(&["calendars", "en.usa#holiday@group.v.calendar.google.com", "events"], &[("syncToken", "a b")]).unwrap();
        assert_eq!(
            url.as_str(),
            "https://www.googleapis.com/calendar/v3/calendars/en.usa%23holiday@group.v.calendar.google.com/events?syncToken=a+b"
        );
    }

    #[test]
    fn reads_a_calendar_list_entry() {
        let v = json!({ "id": "me@gmail.com", "summary": "Me", "backgroundColor": "#9fe1e7", "accessRole": "owner",
            "primary": true, "timeZone": "America/Chicago", "defaultReminders": [{ "method": "popup", "minutes": 30 }] });
        let c = GoogleCalendar::from_json(&v).unwrap();
        assert_eq!((c.name.as_str(), c.color.as_str(), c.primary, c.read_only()), ("Me", "#9fe1e7", true, false));
        assert_eq!(c.default_reminders, [30]);
        let holidays = json!({ "id": "h", "summary": "Holidays", "accessRole": "reader" });
        assert!(GoogleCalendar::from_json(&holidays).unwrap().read_only());
    }
}
