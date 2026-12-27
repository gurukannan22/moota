//! Reads calendars, events, reminders, and attendees through Android's `content` providers.

use crate::adb::{self, Error, Server};
use crate::content::{read_table, Row, Table};
use crate::personal::read_linked_tables;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

const CALENDARS_URI: &str = "content://com.android.calendar/calendars";
const EVENTS_URI: &str = "content://com.android.calendar/events";
const REMINDERS_URI: &str = "content://com.android.calendar/reminders";
const ATTENDEES_URI: &str = "content://com.android.calendar/attendees";
const MISSING_CALENDARS: &str =
    "Some events belonged to a calendar missing from the phone's list, so their calendar name could not be saved.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EventStatus {
    Tentative,
    Confirmed,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Availability {
    Busy,
    Free,
    Tentative,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AccessLevel {
    Default,
    Confidential,
    Private,
    Public,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AttendeeStatus {
    None,
    Accepted,
    Declined,
    Invited,
    Tentative,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Calendar {
    pub id: i64,
    pub display_name: Option<String>,
    pub account_name: Option<String>,
    pub account_type: Option<String>,
    pub timezone: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reminder {
    pub minutes: i64,
    pub method: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Attendee {
    pub name: Option<String>,
    pub email: Option<String>,
    pub status: Option<AttendeeStatus>,
    pub relationship: Option<i64>,
    pub attendee_type: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Event {
    pub id: i64,
    pub calendar_id: Option<i64>,
    pub dtstart: Option<i64>,
    pub dtend: Option<i64>,
    pub all_day: bool,
    pub status: Option<EventStatus>,
    pub availability: Option<Availability>,
    pub access_level: Option<AccessLevel>,
    pub original_id: Option<i64>,
    pub original_instance_time: Option<i64>,
    pub original_all_day: Option<bool>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub location: Option<String>,
    pub timezone: Option<String>,
    pub end_timezone: Option<String>,
    pub duration: Option<String>,
    pub rrule: Option<String>,
    pub rdate: Option<String>,
    pub exrule: Option<String>,
    pub exdate: Option<String>,
    pub organizer: Option<String>,
    pub uid2445: Option<String>,
    pub reminders: Vec<Reminder>,
    pub attendees: Vec<Attendee>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Calendars {
    pub calendars: Vec<Calendar>,
    pub events: Vec<Event>,
    pub problems: Vec<String>,
}

pub fn read_calendars(server: &Server, serial: &str) -> adb::Result<Calendars> {
    let (calendar_rows, event_rows, has_missing_calendars) =
        read_calendars_and_events(server, serial)?;

    let mut problems = Vec::new();
    if has_missing_calendars {
        problems.push(MISSING_CALENDARS.to_string());
    }

    let mut calendars = Vec::new();
    let mut deleted_calendars = HashSet::new();
    for row in calendar_rows {
        let deleted = row.numbers.first().copied().flatten().unwrap_or(0) != 0;
        if deleted {
            deleted_calendars.insert(row.id);
            continue;
        }
        let text =
            |idx: usize| -> Option<String> { non_empty(row.texts.get(idx).cloned().flatten()) };
        calendars.push(Calendar {
            id: row.id,
            display_name: text(0),
            account_name: text(1),
            account_type: text(2),
            timezone: text(3),
        });
    }
    calendars.sort_by_key(|c| c.id);

    let mut events = Vec::new();
    let mut kept_event_ids = HashSet::new();
    let mut missing_starts = 0usize;
    for row in event_rows {
        let deleted = row.numbers.get(10).copied().flatten().unwrap_or(0) != 0;
        let calendar_id = row.numbers.first().copied().flatten();
        if deleted || calendar_id.is_some_and(|cid| deleted_calendars.contains(&cid)) {
            continue;
        }
        let dtstart = row.numbers.get(1).copied().flatten();
        if dtstart.is_none() {
            missing_starts += 1;
        }
        let text =
            |idx: usize| -> Option<String> { non_empty(row.texts.get(idx).cloned().flatten()) };
        kept_event_ids.insert(row.id);
        events.push(Event {
            id: row.id,
            calendar_id,
            dtstart,
            dtend: row.numbers.get(2).copied().flatten(),
            all_day: row.numbers.get(3).copied().flatten().unwrap_or(0) != 0,
            status: event_status(row.numbers.get(4).copied().flatten()),
            availability: availability(row.numbers.get(5).copied().flatten()),
            access_level: access_level(row.numbers.get(6).copied().flatten()),
            original_id: row.numbers.get(7).copied().flatten(),
            original_instance_time: row.numbers.get(8).copied().flatten(),
            original_all_day: row.numbers.get(9).copied().flatten().map(|v| v != 0),
            title: text(0),
            description: text(1),
            location: text(2),
            timezone: text(3),
            end_timezone: text(4),
            duration: text(5),
            rrule: text(6),
            rdate: text(7),
            exrule: text(8),
            exdate: text(9),
            organizer: text(10),
            uid2445: text(11),
            reminders: Vec::new(),
            attendees: Vec::new(),
        });
    }

    let mut reminders_by_event = match read_reminders(server, serial, &kept_event_ids) {
        Ok(map) => map,
        Err(Error::Refused(reason)) => {
            problems.push(format!("Event reminders could not be read: {reason}"));
            HashMap::new()
        }
        Err(err) => return Err(err),
    };

    let mut attendees_by_event = match read_attendees(server, serial, &kept_event_ids) {
        Ok(map) => map,
        Err(Error::Refused(reason)) => {
            problems.push(format!("Event attendees could not be read: {reason}"));
            HashMap::new()
        }
        Err(err) => return Err(err),
    };

    for event in &mut events {
        if let Some(list) = reminders_by_event.remove(&event.id) {
            event.reminders = list;
        }
        if let Some(list) = attendees_by_event.remove(&event.id) {
            event.attendees = list;
        }
    }
    events.sort_by_key(|e| (e.dtstart, e.id));

    if missing_starts == 1 {
        problems.push("1 event had no start time and could not be saved.".to_string());
    } else if missing_starts > 1 {
        problems.push(format!(
            "{missing_starts} events had no start time and could not be saved."
        ));
    }

    Ok(Calendars {
        calendars,
        events,
        problems,
    })
}

fn read_calendars_and_events(
    server: &Server,
    serial: &str,
) -> adb::Result<(Vec<Row>, Vec<Row>, bool)> {
    // Deleted events may point to a calendar Android already purged; ignore them when checking.
    read_linked_tables(
        server,
        serial,
        &Table {
            uri: CALENDARS_URI,
            where_id: "_id",
            numbers: &["deleted"],
            texts: &[
                "calendar_displayName",
                "account_name",
                "account_type",
                "calendar_timezone",
            ],
        },
        &Table {
            uri: EVENTS_URI,
            where_id: "_id",
            numbers: &[
                "calendar_id",
                "dtstart",
                "dtend",
                "allDay",
                "eventStatus",
                "availability",
                "accessLevel",
                "original_id",
                "originalInstanceTime",
                "originalAllDay",
                "deleted",
            ],
            texts: &[
                "title",
                "description",
                "eventLocation",
                "eventTimezone",
                "eventEndTimezone",
                "duration",
                "rrule",
                "rdate",
                "exrule",
                "exdate",
                "organizer",
                "uid2445",
            ],
        },
        |row| row.numbers.get(10).copied().flatten().unwrap_or(0) == 0,
    )
}

fn read_reminders(
    server: &Server,
    serial: &str,
    kept_event_ids: &HashSet<i64>,
) -> adb::Result<HashMap<i64, Vec<Reminder>>> {
    let mut rows = read_table(
        server,
        serial,
        &Table {
            uri: REMINDERS_URI,
            where_id: "_id",
            numbers: &["event_id", "minutes", "method"],
            texts: &[],
        },
    )?;
    rows.sort_by_key(|r| r.id);

    let mut by_event: HashMap<i64, Vec<Reminder>> = HashMap::new();
    for row in rows {
        let Some(event_id) = row.numbers.first().copied().flatten() else {
            continue;
        };
        if !kept_event_ids.contains(&event_id) {
            continue;
        }
        let Some(minutes) = row.numbers.get(1).copied().flatten() else {
            continue;
        };
        let method = row.numbers.get(2).copied().flatten();
        by_event
            .entry(event_id)
            .or_default()
            .push(Reminder { minutes, method });
    }
    Ok(by_event)
}

fn read_attendees(
    server: &Server,
    serial: &str,
    kept_event_ids: &HashSet<i64>,
) -> adb::Result<HashMap<i64, Vec<Attendee>>> {
    // Android answers calendar/attendees from three joined tables, so plain `_id` in
    // `--where` is rejected as ambiguous; `Attendees._id` works.
    let mut rows = read_table(
        server,
        serial,
        &Table {
            uri: ATTENDEES_URI,
            where_id: "Attendees._id",
            numbers: &[
                "event_id",
                "attendeeStatus",
                "attendeeRelationship",
                "attendeeType",
            ],
            texts: &["attendeeName", "attendeeEmail"],
        },
    )?;
    rows.sort_by_key(|r| r.id);

    let mut by_event: HashMap<i64, Vec<Attendee>> = HashMap::new();
    for row in rows {
        let Some(event_id) = row.numbers.first().copied().flatten() else {
            continue;
        };
        if !kept_event_ids.contains(&event_id) {
            continue;
        }
        let name = non_empty(row.texts.first().cloned().flatten());
        let email = non_empty(row.texts.get(1).cloned().flatten());
        by_event.entry(event_id).or_default().push(Attendee {
            name,
            email,
            status: attendee_status(row.numbers.get(1).copied().flatten()),
            relationship: row.numbers.get(2).copied().flatten(),
            attendee_type: row.numbers.get(3).copied().flatten(),
        });
    }
    Ok(by_event)
}

fn event_status(code: Option<i64>) -> Option<EventStatus> {
    match code {
        Some(0) => Some(EventStatus::Tentative),
        Some(1) => Some(EventStatus::Confirmed),
        Some(2) => Some(EventStatus::Cancelled),
        _ => None,
    }
}

fn availability(code: Option<i64>) -> Option<Availability> {
    match code {
        Some(0) => Some(Availability::Busy),
        Some(1) => Some(Availability::Free),
        Some(2) => Some(Availability::Tentative),
        _ => None,
    }
}

fn access_level(code: Option<i64>) -> Option<AccessLevel> {
    match code {
        Some(0) => Some(AccessLevel::Default),
        Some(1) => Some(AccessLevel::Confidential),
        Some(2) => Some(AccessLevel::Private),
        Some(3) => Some(AccessLevel::Public),
        _ => None,
    }
}

fn attendee_status(code: Option<i64>) -> Option<AttendeeStatus> {
    match code {
        Some(0) => Some(AttendeeStatus::None),
        Some(1) => Some(AttendeeStatus::Accepted),
        Some(2) => Some(AttendeeStatus::Declined),
        Some(3) => Some(AttendeeStatus::Invited),
        Some(4) => Some(AttendeeStatus::Tentative),
        _ => None,
    }
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_json_uses_camel_case_fields_and_round_trips() {
        let event = Event {
            id: 9,
            calendar_id: Some(2),
            dtstart: Some(1_700_000_000_000),
            dtend: Some(1_700_000_060_000),
            all_day: false,
            status: Some(EventStatus::Confirmed),
            availability: Some(Availability::Free),
            access_level: Some(AccessLevel::Private),
            original_id: Some(4),
            original_instance_time: Some(1_699_999_000_000),
            original_all_day: Some(false),
            title: Some("Standup".into()),
            description: Some("Notes".into()),
            location: Some("Room 1".into()),
            timezone: Some("Europe/London".into()),
            end_timezone: Some("Europe/London".into()),
            duration: Some("PT1H".into()),
            rrule: Some("FREQ=WEEKLY".into()),
            rdate: None,
            exrule: None,
            exdate: None,
            organizer: Some("lead@example.test".into()),
            uid2445: Some("uid-9@example.test".into()),
            reminders: vec![Reminder {
                minutes: 15,
                method: Some(1),
            }],
            attendees: vec![Attendee {
                name: Some("Ada".into()),
                email: Some("ada@example.test".into()),
                status: Some(AttendeeStatus::Accepted),
                relationship: Some(1),
                attendee_type: Some(1),
            }],
        };

        let expected = serde_json::json!({
            "id": 9,
            "calendarId": 2,
            "dtstart": 1_700_000_000_000i64,
            "dtend": 1_700_000_060_000i64,
            "allDay": false,
            "status": "confirmed",
            "availability": "free",
            "accessLevel": "private",
            "originalId": 4,
            "originalInstanceTime": 1_699_999_000_000i64,
            "originalAllDay": false,
            "title": "Standup",
            "description": "Notes",
            "location": "Room 1",
            "timezone": "Europe/London",
            "endTimezone": "Europe/London",
            "duration": "PT1H",
            "rrule": "FREQ=WEEKLY",
            "rdate": null,
            "exrule": null,
            "exdate": null,
            "organizer": "lead@example.test",
            "uid2445": "uid-9@example.test",
            "reminders": [
                {
                    "minutes": 15,
                    "method": 1
                }
            ],
            "attendees": [
                {
                    "name": "Ada",
                    "email": "ada@example.test",
                    "status": "accepted",
                    "relationship": 1,
                    "attendeeType": 1
                }
            ]
        });

        let value = serde_json::to_value(&event).unwrap();
        assert_eq!(value, expected);
        let decoded: Event = serde_json::from_value(value).unwrap();
        assert_eq!(decoded, event);
    }
}
