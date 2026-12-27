use fake_phone::{FakePhone, TableChange, Value};
use moota_engine::adb::{Error, Server};
use moota_engine::personal::calendar::{
    read_calendars, AccessLevel, Attendee, AttendeeStatus, Availability, Calendar, Calendars,
    Event, EventStatus, Reminder,
};
use moota_engine::personal::ical::write_calendar;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

const CALENDARS_URI: &str = "content://com.android.calendar/calendars";
const EVENTS_URI: &str = "content://com.android.calendar/events";
const REMINDERS_URI: &str = "content://com.android.calendar/reminders";
const ATTENDEES_URI: &str = "content://com.android.calendar/attendees";
const REFUSED_LIST: &str = "Android would not let Moota read this list";
const KEPT_CHANGING: &str = "this list kept changing on the phone while it was being read";
const MISSING_CALENDARS: &str =
    "Some events belonged to a calendar missing from the phone's list, so their calendar name could not be saved.";

// 2026-01-01T00:00:00Z
const DTSTAMP_MS: i64 = 1_767_225_600_000;
// 2026-03-22T09:00:00Z (Sunday before UK DST shift)
const LONDON_BEFORE_DST_MS: i64 = 1_774_170_000_000;
// 2026-03-29T08:00:00Z (09:00 BST after UK DST shift)
const LONDON_AFTER_DST_MS: i64 = 1_774_771_200_000;

struct CalRow<'a> {
    id: i64,
    deleted: i64,
    display_name: Option<&'a str>,
    account_name: Option<&'a str>,
    account_type: Option<&'a str>,
    timezone: Option<&'a str>,
}

impl Default for CalRow<'_> {
    fn default() -> Self {
        Self {
            id: 1,
            deleted: 0,
            display_name: Some("Personal"),
            account_name: Some("ada@example.test"),
            account_type: Some("LOCAL"),
            timezone: Some("Europe/London"),
        }
    }
}

struct EventRow<'a> {
    id: i64,
    calendar_id: Option<i64>,
    dtstart: Option<i64>,
    dtend: Option<i64>,
    all_day: i64,
    status: Option<i64>,
    availability: Option<i64>,
    access_level: Option<i64>,
    original_id: Option<i64>,
    original_instance_time: Option<i64>,
    original_all_day: Option<i64>,
    deleted: i64,
    title: Option<&'a str>,
    description: Option<&'a str>,
    location: Option<&'a str>,
    timezone: Option<&'a str>,
    end_timezone: Option<&'a str>,
    duration: Option<&'a str>,
    rrule: Option<&'a str>,
    rdate: Option<&'a str>,
    exrule: Option<&'a str>,
    exdate: Option<&'a str>,
    organizer: Option<&'a str>,
    uid2445: Option<&'a str>,
}

impl Default for EventRow<'_> {
    fn default() -> Self {
        Self {
            id: 1,
            calendar_id: Some(1),
            dtstart: Some(DTSTAMP_MS),
            dtend: Some(DTSTAMP_MS + 3_600_000),
            all_day: 0,
            status: Some(1),
            availability: Some(0),
            access_level: Some(0),
            original_id: None,
            original_instance_time: None,
            original_all_day: None,
            deleted: 0,
            title: Some("Meeting"),
            description: None,
            location: None,
            timezone: Some("Europe/London"),
            end_timezone: None,
            duration: None,
            rrule: None,
            rdate: None,
            exrule: None,
            exdate: None,
            organizer: None,
            uid2445: None,
        }
    }
}

fn opt_int(v: Option<i64>) -> Value {
    v.map(Value::Int).unwrap_or(Value::Null)
}

fn opt_text(v: Option<&str>) -> Value {
    v.map(|s| Value::Text(s.into())).unwrap_or(Value::Null)
}

fn put_cal(phone: &FakePhone, r: CalRow<'_>) {
    phone.put_row(
        CALENDARS_URI,
        &[
            ("_id", Value::Int(r.id)),
            ("deleted", Value::Int(r.deleted)),
            ("calendar_displayName", opt_text(r.display_name)),
            ("account_name", opt_text(r.account_name)),
            ("account_type", opt_text(r.account_type)),
            ("calendar_timezone", opt_text(r.timezone)),
        ],
    );
}

fn put_event(phone: &FakePhone, r: EventRow<'_>) {
    phone.put_row(
        EVENTS_URI,
        &[
            ("_id", Value::Int(r.id)),
            ("calendar_id", opt_int(r.calendar_id)),
            ("dtstart", opt_int(r.dtstart)),
            ("dtend", opt_int(r.dtend)),
            ("allDay", Value::Int(r.all_day)),
            ("eventStatus", opt_int(r.status)),
            ("availability", opt_int(r.availability)),
            ("accessLevel", opt_int(r.access_level)),
            ("original_id", opt_int(r.original_id)),
            ("originalInstanceTime", opt_int(r.original_instance_time)),
            ("originalAllDay", opt_int(r.original_all_day)),
            ("deleted", Value::Int(r.deleted)),
            ("title", opt_text(r.title)),
            ("description", opt_text(r.description)),
            ("eventLocation", opt_text(r.location)),
            ("eventTimezone", opt_text(r.timezone)),
            ("eventEndTimezone", opt_text(r.end_timezone)),
            ("duration", opt_text(r.duration)),
            ("rrule", opt_text(r.rrule)),
            ("rdate", opt_text(r.rdate)),
            ("exrule", opt_text(r.exrule)),
            ("exdate", opt_text(r.exdate)),
            ("organizer", opt_text(r.organizer)),
            ("uid2445", opt_text(r.uid2445)),
        ],
    );
}

fn non_null_event_columns(id: i64, calendar_id: i64, title: &str) -> Vec<(String, Value)> {
    let mut row = vec![
        ("_id".into(), Value::Int(id)),
        ("calendar_id".into(), Value::Int(calendar_id)),
        ("dtstart".into(), Value::Int(DTSTAMP_MS)),
        ("dtend".into(), Value::Int(DTSTAMP_MS + 3_600_000)),
        ("allDay".into(), Value::Int(0)),
        ("eventStatus".into(), Value::Int(1)),
        ("availability".into(), Value::Int(0)),
        ("accessLevel".into(), Value::Int(0)),
        ("original_id".into(), Value::Null),
        ("originalInstanceTime".into(), Value::Null),
        ("originalAllDay".into(), Value::Null),
        ("deleted".into(), Value::Int(0)),
        ("title".into(), Value::Text(title.into())),
    ];
    for col in [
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
    ] {
        row.push((col.into(), Value::Text(String::new())));
    }
    row
}

fn put_reminder(phone: &FakePhone, id: i64, event_id: i64, minutes: i64, method: Option<i64>) {
    phone.put_row(
        REMINDERS_URI,
        &[
            ("_id", Value::Int(id)),
            ("event_id", Value::Int(event_id)),
            ("minutes", Value::Int(minutes)),
            ("method", opt_int(method)),
        ],
    );
}

struct AttendeeRow<'a> {
    id: i64,
    event_id: i64,
    status: Option<i64>,
    relationship: Option<i64>,
    attendee_type: Option<i64>,
    name: Option<&'a str>,
    email: Option<&'a str>,
}

impl Default for AttendeeRow<'_> {
    fn default() -> Self {
        Self {
            id: 1,
            event_id: 1,
            status: Some(1),
            relationship: Some(1),
            attendee_type: Some(1),
            name: Some("Ada"),
            email: Some("ada@example.test"),
        }
    }
}

fn put_attendee(phone: &FakePhone, r: AttendeeRow<'_>) {
    phone.put_row(
        ATTENDEES_URI,
        &[
            ("_id", Value::Int(r.id)),
            ("event_id", Value::Int(r.event_id)),
            ("attendeeStatus", opt_int(r.status)),
            ("attendeeRelationship", opt_int(r.relationship)),
            ("attendeeType", opt_int(r.attendee_type)),
            ("attendeeName", opt_text(r.name)),
            ("attendeeEmail", opt_text(r.email)),
        ],
    );
}

/// Builds a phone where calendars, events, reminders, and attendees are all valid
/// so each refusal or interruption test fails only for the single table it targets.
fn valid_phone() -> FakePhone {
    let phone = FakePhone::start();
    put_cal(
        &phone,
        CalRow {
            id: 1,
            display_name: Some("SECRET_CAL"),
            ..Default::default()
        },
    );
    put_event(
        &phone,
        EventRow {
            id: 1,
            calendar_id: Some(1),
            title: Some("SECRET_EVENT"),
            organizer: Some("secret@example.test"),
            ..Default::default()
        },
    );
    put_reminder(&phone, 1, 1, 10, Some(1));
    put_attendee(
        &phone,
        AttendeeRow {
            name: Some("SECRET_PERSON"),
            email: Some("person@example.test"),
            ..Default::default()
        },
    );
    phone
}

fn base_event(id: i64) -> Event {
    Event {
        id,
        calendar_id: Some(1),
        dtstart: Some(DTSTAMP_MS),
        dtend: Some(DTSTAMP_MS + 3_600_000),
        all_day: false,
        status: None,
        availability: None,
        access_level: None,
        original_id: None,
        original_instance_time: None,
        original_all_day: None,
        title: None,
        description: None,
        location: None,
        timezone: None,
        end_timezone: None,
        duration: None,
        rrule: None,
        rdate: None,
        exrule: None,
        exdate: None,
        organizer: None,
        uid2445: None,
        reminders: vec![],
        attendees: vec![],
    }
}

fn render_ics(calendars: &Calendars) -> (String, Vec<String>) {
    let mut buf = Vec::new();
    let problems = write_calendar(&mut buf, calendars, DTSTAMP_MS).unwrap();
    (String::from_utf8(buf).unwrap(), problems)
}

#[test]
fn reads_whole_calendar_skips_deleted_and_keeps_changed_occurrence() {
    let phone = FakePhone::start();
    put_cal(&phone, CalRow::default());
    put_cal(
        &phone,
        CalRow {
            id: 2,
            deleted: 1,
            display_name: Some("Deleted"),
            ..Default::default()
        },
    );
    put_event(
        &phone,
        EventRow {
            id: 1,
            dtstart: Some(LONDON_BEFORE_DST_MS),
            dtend: None,
            duration: Some("PT1H"),
            rrule: Some("FREQ=WEEKLY"),
            title: Some("Series"),
            description: Some("Desc"),
            location: Some("Room 1"),
            organizer: Some("lead@example.test"),
            uid2445: Some("series@example.test"),
            ..Default::default()
        },
    );
    put_event(
        &phone,
        EventRow {
            id: 2,
            dtstart: Some(LONDON_AFTER_DST_MS + 3_600_000),
            dtend: Some(LONDON_AFTER_DST_MS + 7_200_000),
            original_id: Some(1),
            original_instance_time: Some(LONDON_AFTER_DST_MS),
            original_all_day: Some(0),
            title: Some("Moved"),
            availability: Some(1),
            access_level: Some(2),
            ..Default::default()
        },
    );
    // Deleted event and event of deleted calendar must be skipped along with their children.
    put_event(
        &phone,
        EventRow {
            id: 3,
            deleted: 1,
            title: Some("Gone"),
            ..Default::default()
        },
    );
    put_event(
        &phone,
        EventRow {
            id: 4,
            calendar_id: Some(2),
            title: Some("GoneCal"),
            ..Default::default()
        },
    );
    put_reminder(&phone, 1, 1, 15, Some(1));
    put_reminder(&phone, 2, 3, 5, Some(1));
    put_reminder(&phone, 3, 4, 5, Some(1));
    put_attendee(&phone, AttendeeRow::default());
    put_attendee(
        &phone,
        AttendeeRow {
            id: 2,
            event_id: 3,
            name: Some("Gone"),
            email: Some("gone@example.test"),
            ..Default::default()
        },
    );
    put_attendee(
        &phone,
        AttendeeRow {
            id: 3,
            event_id: 4,
            name: Some("GoneCal"),
            email: Some("gonecal@example.test"),
            ..Default::default()
        },
    );

    let res = read_calendars(&Server::new(phone.addr()), phone.serial()).unwrap();
    assert_eq!(
        res,
        Calendars {
            calendars: vec![Calendar {
                id: 1,
                display_name: Some("Personal".into()),
                account_name: Some("ada@example.test".into()),
                account_type: Some("LOCAL".into()),
                timezone: Some("Europe/London".into()),
            }],
            events: vec![
                Event {
                    id: 1,
                    calendar_id: Some(1),
                    dtstart: Some(LONDON_BEFORE_DST_MS),
                    dtend: None,
                    all_day: false,
                    status: Some(EventStatus::Confirmed),
                    availability: Some(Availability::Busy),
                    access_level: Some(AccessLevel::Default),
                    original_id: None,
                    original_instance_time: None,
                    original_all_day: None,
                    title: Some("Series".into()),
                    description: Some("Desc".into()),
                    location: Some("Room 1".into()),
                    timezone: Some("Europe/London".into()),
                    end_timezone: None,
                    duration: Some("PT1H".into()),
                    rrule: Some("FREQ=WEEKLY".into()),
                    rdate: None,
                    exrule: None,
                    exdate: None,
                    organizer: Some("lead@example.test".into()),
                    uid2445: Some("series@example.test".into()),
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
                },
                Event {
                    id: 2,
                    calendar_id: Some(1),
                    dtstart: Some(LONDON_AFTER_DST_MS + 3_600_000),
                    dtend: Some(LONDON_AFTER_DST_MS + 7_200_000),
                    all_day: false,
                    status: Some(EventStatus::Confirmed),
                    availability: Some(Availability::Free),
                    access_level: Some(AccessLevel::Private),
                    original_id: Some(1),
                    original_instance_time: Some(LONDON_AFTER_DST_MS),
                    original_all_day: Some(false),
                    title: Some("Moved".into()),
                    description: None,
                    location: None,
                    timezone: Some("Europe/London".into()),
                    end_timezone: None,
                    duration: None,
                    rrule: None,
                    rdate: None,
                    exrule: None,
                    exdate: None,
                    organizer: None,
                    uid2445: None,
                    reminders: vec![],
                    attendees: vec![],
                },
            ],
            problems: vec![],
        }
    );
}

#[test]
fn refuses_when_calendars_list_is_refused() {
    let phone = valid_phone();
    phone.refuse_provider(CALENDARS_URI);

    match read_calendars(&Server::new(phone.addr()), phone.serial()).unwrap_err() {
        Error::Refused(msg) => {
            assert_eq!(msg, REFUSED_LIST);
            assert!(!msg.contains("SECRET_CAL"));
        }
        other => panic!("expected Refused, got {other:?}"),
    }
    assert!(phone
        .query_log()
        .iter()
        .all(|q| !String::from_utf8_lossy(q).contains("content://com.android.calendar/events'")));
}

#[test]
fn refuses_when_events_list_is_refused() {
    let phone = valid_phone();
    phone.refuse_provider(EVENTS_URI);

    match read_calendars(&Server::new(phone.addr()), phone.serial()).unwrap_err() {
        Error::Refused(msg) => {
            assert_eq!(msg, REFUSED_LIST);
            assert!(!msg.contains("SECRET_EVENT"));
        }
        other => panic!("expected Refused, got {other:?}"),
    }
}

#[test]
fn keeps_events_with_problem_when_reminders_refused() {
    let phone = valid_phone();
    phone.refuse_provider(REMINDERS_URI);

    let res = read_calendars(&Server::new(phone.addr()), phone.serial()).unwrap();
    assert_eq!(res.events.len(), 1);
    assert!(res.events[0].reminders.is_empty());
    assert_eq!(res.events[0].attendees.len(), 1);
    assert_eq!(
        res.problems,
        vec![format!("Event reminders could not be read: {REFUSED_LIST}")]
    );
}

#[test]
fn keeps_events_with_problem_when_attendees_refused() {
    let phone = valid_phone();
    phone.refuse_provider(ATTENDEES_URI);

    let res = read_calendars(&Server::new(phone.addr()), phone.serial()).unwrap();
    assert_eq!(res.events.len(), 1);
    assert_eq!(res.events[0].reminders.len(), 1);
    assert!(res.events[0].attendees.is_empty());
    assert_eq!(
        res.problems,
        vec![format!("Event attendees could not be read: {REFUSED_LIST}")]
    );
}

#[test]
fn propagates_lost_on_reminders_and_attendees() {
    let phone_r = valid_phone();
    phone_r.set_cut_query(REMINDERS_URI, true);
    assert!(matches!(
        read_calendars(&Server::new(phone_r.addr()), phone_r.serial()),
        Err(Error::Lost(_))
    ));

    let phone_a = valid_phone();
    phone_a.set_cut_query(ATTENDEES_URI, true);
    assert!(matches!(
        read_calendars(&Server::new(phone_a.addr()), phone_a.serial()),
        Err(Error::Lost(_))
    ));
}

#[test]
fn propagates_stopped_immediately() {
    let phone = valid_phone();
    let stop = Arc::new(AtomicBool::new(true));
    assert!(matches!(
        read_calendars(&Server::new(phone.addr()).with_stop(stop), phone.serial()),
        Err(Error::Stopped)
    ));
}

#[test]
fn retries_when_calendar_appears_on_second_read_without_problems() {
    let phone = FakePhone::start();
    put_cal(&phone, CalRow::default());
    put_event(
        &phone,
        EventRow {
            id: 1,
            calendar_id: Some(2),
            title: Some("NewCalEvent"),
            ..Default::default()
        },
    );
    put_reminder(&phone, 1, 1, 10, Some(1));
    put_attendee(&phone, AttendeeRow::default());
    // `read_table` on calendars sends 7 queries (1 _id + 1 numbers + 4 texts + 1 closing _id).
    // All 4 text columns are non-NULL in row 1 so no IS NULL queries fire.
    phone.after_queries(
        CALENDARS_URI,
        7,
        TableChange::PutRow {
            columns: vec![
                ("_id".into(), Value::Int(2)),
                ("deleted".into(), Value::Int(0)),
                ("calendar_displayName".into(), Value::Text("Work".into())),
                ("account_name".into(), Value::Text("w@example.test".into())),
                ("account_type".into(), Value::Text("LOCAL".into())),
                ("calendar_timezone".into(), Value::Text("UTC".into())),
            ],
        },
    );

    let res = read_calendars(&Server::new(phone.addr()), phone.serial()).unwrap();
    assert!(res.problems.is_empty());
    assert_eq!(res.calendars.len(), 2);
    assert_eq!(res.calendars[1].display_name.as_deref(), Some("Work"));
}

#[test]
fn keeps_consistently_missing_calendar_with_exact_problem() {
    let phone = FakePhone::start();
    put_cal(&phone, CalRow::default());
    put_event(
        &phone,
        EventRow {
            id: 1,
            calendar_id: Some(77),
            title: Some("SECRET_ORPHAN"),
            ..Default::default()
        },
    );
    put_reminder(&phone, 1, 1, 10, Some(1));
    put_attendee(&phone, AttendeeRow::default());

    let res = read_calendars(&Server::new(phone.addr()), phone.serial()).unwrap();
    assert_eq!(res.events.len(), 1);
    assert_eq!(res.events[0].calendar_id, Some(77));
    assert_eq!(res.problems, vec![MISSING_CALENDARS]);
    assert!(!res.problems[0].contains("SECRET_ORPHAN"));
}

#[test]
fn refuses_when_missing_calendar_ids_keep_changing() {
    let phone = FakePhone::start();
    put_cal(&phone, CalRow::default());
    // Every text column is non-NULL so `read_table` fires no `IS NULL` queries.
    // For the events table it sends 15 queries per call:
    // 1 (_id) + 1 (11 numbers) + 12 (texts) + 1 (closing _id) = 15.
    phone.put_row(
        EVENTS_URI,
        &non_null_event_columns(1, 10, "e1")
            .iter()
            .map(|(k, v)| (k.as_str(), v.clone()))
            .collect::<Vec<_>>(),
    );
    phone.after_queries(
        EVENTS_URI,
        15,
        TableChange::PutRow {
            columns: non_null_event_columns(2, 20, "e2"),
        },
    );
    phone.after_queries(
        EVENTS_URI,
        30,
        TableChange::PutRow {
            columns: non_null_event_columns(3, 30, "e3"),
        },
    );

    match read_calendars(&Server::new(phone.addr()), phone.serial()).unwrap_err() {
        Error::Refused(msg) => assert_eq!(msg, KEPT_CHANGING),
        other => panic!("expected Refused, got {other:?}"),
    }
    let event_queries = phone
        .query_log()
        .iter()
        .filter(|q| String::from_utf8_lossy(q).contains("content://com.android.calendar/events'"))
        .count();
    assert_eq!(event_queries, 45);
}

#[test]
fn writes_exact_one_off_event_with_alarm_and_skips_default_alarm() {
    let mut ev = base_event(1);
    ev.title = Some("Lunch".into());
    ev.description = Some("Catch up".into());
    ev.location = Some("Cafe".into());
    ev.status = Some(EventStatus::Confirmed);
    ev.availability = Some(Availability::Free);
    ev.access_level = Some(AccessLevel::Confidential);
    ev.organizer = Some("boss@example.test".into());
    ev.reminders = vec![
        Reminder {
            minutes: -1,
            method: Some(1),
        },
        Reminder {
            minutes: 15,
            method: Some(1),
        },
    ];
    ev.attendees = vec![Attendee {
        name: Some("Bob".into()),
        email: Some("bob@example.test".into()),
        status: Some(AttendeeStatus::Invited),
        relationship: Some(1),
        attendee_type: Some(1),
    }];
    let cals = Calendars {
        calendars: vec![Calendar {
            id: 1,
            display_name: Some("Personal".into()),
            account_name: None,
            account_type: None,
            timezone: Some("Europe/London".into()),
        }],
        events: vec![ev],
        problems: vec![],
    };

    let (ics, problems) = render_ics(&cals);
    assert!(problems.is_empty());
    let expected = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "PRODID:-//Moota//Phone backup//EN\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:moota-1@phone\r\n",
        "DTSTAMP:20260101T000000Z\r\n",
        "DTSTART:20260101T000000Z\r\n",
        "DTEND:20260101T010000Z\r\n",
        "STATUS:CONFIRMED\r\n",
        "TRANSP:TRANSPARENT\r\n",
        "CLASS:CONFIDENTIAL\r\n",
        "SUMMARY:Lunch\r\n",
        "DESCRIPTION:Catch up\r\n",
        "LOCATION:Cafe\r\n",
        "CATEGORIES:Personal\r\n",
        "ORGANIZER:mailto:boss@example.test\r\n",
        "ATTENDEE;CN=\"Bob\";PARTSTAT=NEEDS-ACTION:mailto:bob@example.test\r\n",
        "BEGIN:VALARM\r\n",
        "ACTION:DISPLAY\r\n",
        "DESCRIPTION:Reminder\r\n",
        "TRIGGER:-PT15M\r\n",
        "END:VALARM\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n",
    );
    assert_eq!(ics, expected);
}

#[test]
fn writes_exact_two_day_all_day_event() {
    let mut ev = base_event(2);
    ev.calendar_id = None;
    ev.all_day = true;
    ev.dtstart = Some(DTSTAMP_MS);
    ev.dtend = Some(DTSTAMP_MS + 2 * 86_400_000);
    ev.title = Some("Holiday".into());
    let cals = Calendars {
        calendars: vec![],
        events: vec![ev],
        problems: vec![],
    };

    let (ics, problems) = render_ics(&cals);
    assert!(problems.is_empty());
    let expected = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "PRODID:-//Moota//Phone backup//EN\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:moota-2@phone\r\n",
        "DTSTAMP:20260101T000000Z\r\n",
        "DTSTART;VALUE=DATE:20260101\r\n",
        "DTEND;VALUE=DATE:20260103\r\n",
        "SUMMARY:Holiday\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n",
    );
    assert_eq!(ics, expected);
}

#[test]
fn writes_exact_weekly_europe_london_event_with_vtimezone() {
    let mut ev = base_event(3);
    ev.dtstart = Some(LONDON_BEFORE_DST_MS);
    ev.dtend = None;
    ev.duration = Some("PT1H".into());
    ev.timezone = Some("Europe/London".into());
    ev.rrule = Some("FREQ=WEEKLY".into());
    ev.title = Some("Sunday Walk".into());
    ev.calendar_id = None;
    let cals = Calendars {
        calendars: vec![],
        events: vec![ev],
        problems: vec![],
    };

    let (ics, problems) = render_ics(&cals);
    assert!(problems.is_empty());
    let expected = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "PRODID:-//Moota//Phone backup//EN\r\n",
        "BEGIN:VTIMEZONE\r\n",
        "TZID:Europe/London\r\n",
        "BEGIN:STANDARD\r\n",
        "DTSTART:20250101T000000\r\n",
        "TZOFFSETFROM:+0000\r\n",
        "TZOFFSETTO:+0000\r\n",
        "TZNAME:GMT\r\n",
        "END:STANDARD\r\n",
        "BEGIN:DAYLIGHT\r\n",
        "DTSTART:20250330T010000\r\n",
        "TZOFFSETFROM:+0000\r\n",
        "TZOFFSETTO:+0100\r\n",
        "TZNAME:BST\r\n",
        "END:DAYLIGHT\r\n",
        "BEGIN:STANDARD\r\n",
        "DTSTART:20251026T020000\r\n",
        "TZOFFSETFROM:+0100\r\n",
        "TZOFFSETTO:+0000\r\n",
        "TZNAME:GMT\r\n",
        "END:STANDARD\r\n",
        "BEGIN:DAYLIGHT\r\n",
        "DTSTART:20260329T010000\r\n",
        "TZOFFSETFROM:+0000\r\n",
        "TZOFFSETTO:+0100\r\n",
        "TZNAME:BST\r\n",
        "END:DAYLIGHT\r\n",
        "BEGIN:STANDARD\r\n",
        "DTSTART:20261025T020000\r\n",
        "TZOFFSETFROM:+0100\r\n",
        "TZOFFSETTO:+0000\r\n",
        "TZNAME:GMT\r\n",
        "END:STANDARD\r\n",
        "BEGIN:DAYLIGHT\r\n",
        "DTSTART:20270328T010000\r\n",
        "TZOFFSETFROM:+0000\r\n",
        "TZOFFSETTO:+0100\r\n",
        "TZNAME:BST\r\n",
        "END:DAYLIGHT\r\n",
        "BEGIN:STANDARD\r\n",
        "DTSTART:20271031T020000\r\n",
        "TZOFFSETFROM:+0100\r\n",
        "TZOFFSETTO:+0000\r\n",
        "TZNAME:GMT\r\n",
        "END:STANDARD\r\n",
        "BEGIN:DAYLIGHT\r\n",
        "DTSTART:20280326T010000\r\n",
        "TZOFFSETFROM:+0000\r\n",
        "TZOFFSETTO:+0100\r\n",
        "TZNAME:BST\r\n",
        "END:DAYLIGHT\r\n",
        "BEGIN:STANDARD\r\n",
        "DTSTART:20281029T020000\r\n",
        "TZOFFSETFROM:+0100\r\n",
        "TZOFFSETTO:+0000\r\n",
        "TZNAME:GMT\r\n",
        "END:STANDARD\r\n",
        "BEGIN:DAYLIGHT\r\n",
        "DTSTART:20290325T010000\r\n",
        "TZOFFSETFROM:+0000\r\n",
        "TZOFFSETTO:+0100\r\n",
        "TZNAME:BST\r\n",
        "END:DAYLIGHT\r\n",
        "BEGIN:STANDARD\r\n",
        "DTSTART:20291028T020000\r\n",
        "TZOFFSETFROM:+0100\r\n",
        "TZOFFSETTO:+0000\r\n",
        "TZNAME:GMT\r\n",
        "END:STANDARD\r\n",
        "BEGIN:DAYLIGHT\r\n",
        "DTSTART:20300331T010000\r\n",
        "TZOFFSETFROM:+0000\r\n",
        "TZOFFSETTO:+0100\r\n",
        "TZNAME:BST\r\n",
        "END:DAYLIGHT\r\n",
        "BEGIN:STANDARD\r\n",
        "DTSTART:20301027T020000\r\n",
        "TZOFFSETFROM:+0100\r\n",
        "TZOFFSETTO:+0000\r\n",
        "TZNAME:GMT\r\n",
        "END:STANDARD\r\n",
        "BEGIN:DAYLIGHT\r\n",
        "DTSTART:20310330T010000\r\n",
        "TZOFFSETFROM:+0000\r\n",
        "TZOFFSETTO:+0100\r\n",
        "TZNAME:BST\r\n",
        "END:DAYLIGHT\r\n",
        "BEGIN:STANDARD\r\n",
        "DTSTART:20311026T020000\r\n",
        "TZOFFSETFROM:+0100\r\n",
        "TZOFFSETTO:+0000\r\n",
        "TZNAME:GMT\r\n",
        "END:STANDARD\r\n",
        "BEGIN:DAYLIGHT\r\n",
        "DTSTART:20320328T010000\r\n",
        "TZOFFSETFROM:+0000\r\n",
        "TZOFFSETTO:+0100\r\n",
        "TZNAME:BST\r\n",
        "END:DAYLIGHT\r\n",
        "BEGIN:STANDARD\r\n",
        "DTSTART:20321031T020000\r\n",
        "TZOFFSETFROM:+0100\r\n",
        "TZOFFSETTO:+0000\r\n",
        "TZNAME:GMT\r\n",
        "END:STANDARD\r\n",
        "BEGIN:DAYLIGHT\r\n",
        "DTSTART:20330327T010000\r\n",
        "TZOFFSETFROM:+0000\r\n",
        "TZOFFSETTO:+0100\r\n",
        "TZNAME:BST\r\n",
        "END:DAYLIGHT\r\n",
        "BEGIN:STANDARD\r\n",
        "DTSTART:20331030T020000\r\n",
        "TZOFFSETFROM:+0100\r\n",
        "TZOFFSETTO:+0000\r\n",
        "TZNAME:GMT\r\n",
        "END:STANDARD\r\n",
        "BEGIN:DAYLIGHT\r\n",
        "DTSTART:20340326T010000\r\n",
        "TZOFFSETFROM:+0000\r\n",
        "TZOFFSETTO:+0100\r\n",
        "TZNAME:BST\r\n",
        "END:DAYLIGHT\r\n",
        "BEGIN:STANDARD\r\n",
        "DTSTART:20341029T020000\r\n",
        "TZOFFSETFROM:+0100\r\n",
        "TZOFFSETTO:+0000\r\n",
        "TZNAME:GMT\r\n",
        "END:STANDARD\r\n",
        "BEGIN:DAYLIGHT\r\n",
        "DTSTART:20350325T010000\r\n",
        "TZOFFSETFROM:+0000\r\n",
        "TZOFFSETTO:+0100\r\n",
        "TZNAME:BST\r\n",
        "END:DAYLIGHT\r\n",
        "BEGIN:STANDARD\r\n",
        "DTSTART:20351028T020000\r\n",
        "TZOFFSETFROM:+0100\r\n",
        "TZOFFSETTO:+0000\r\n",
        "TZNAME:GMT\r\n",
        "END:STANDARD\r\n",
        "BEGIN:DAYLIGHT\r\n",
        "DTSTART:20360330T010000\r\n",
        "TZOFFSETFROM:+0000\r\n",
        "TZOFFSETTO:+0100\r\n",
        "TZNAME:BST\r\n",
        "END:DAYLIGHT\r\n",
        "BEGIN:STANDARD\r\n",
        "DTSTART:20361026T020000\r\n",
        "TZOFFSETFROM:+0100\r\n",
        "TZOFFSETTO:+0000\r\n",
        "TZNAME:GMT\r\n",
        "END:STANDARD\r\n",
        "END:VTIMEZONE\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:moota-3@phone\r\n",
        "DTSTAMP:20260101T000000Z\r\n",
        "DTSTART;TZID=Europe/London:20260322T090000\r\n",
        "DURATION:PT1H\r\n",
        "RRULE:FREQ=WEEKLY\r\n",
        "SUMMARY:Sunday Walk\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n",
    );
    assert_eq!(ics, expected);
}

#[test]
fn writes_exact_cancelled_occurrence() {
    let mut ev = base_event(4);
    ev.calendar_id = None;
    ev.status = Some(EventStatus::Cancelled);
    ev.title = Some("Called off".into());
    let cals = Calendars {
        calendars: vec![],
        events: vec![ev],
        problems: vec![],
    };
    let (ics, problems) = render_ics(&cals);
    assert!(problems.is_empty());
    let expected = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "PRODID:-//Moota//Phone backup//EN\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:moota-4@phone\r\n",
        "DTSTAMP:20260101T000000Z\r\n",
        "DTSTART:20260101T000000Z\r\n",
        "DTEND:20260101T010000Z\r\n",
        "STATUS:CANCELLED\r\n",
        "SUMMARY:Called off\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n",
    );
    assert_eq!(ics, expected);
}

#[test]
fn writes_exact_changed_occurrence_and_orphan_changed_occurrence() {
    let mut orig = base_event(10);
    orig.calendar_id = None;
    orig.uid2445 = Some("orig-10@example.test".into());
    orig.dtstart = Some(DTSTAMP_MS);
    orig.dtend = None;
    orig.duration = Some("PT1H".into());
    orig.rrule = Some("FREQ=WEEKLY".into());
    orig.timezone = Some("UTC".into());
    orig.title = Some("Weekly".into());

    let mut moved = base_event(11);
    moved.calendar_id = None;
    moved.original_id = Some(10);
    moved.original_instance_time = Some(DTSTAMP_MS + 7 * 86_400_000);
    moved.dtstart = Some(DTSTAMP_MS + 7 * 86_400_000 + 3_600_000);
    moved.dtend = Some(DTSTAMP_MS + 7 * 86_400_000 + 7_200_000);
    moved.timezone = Some("UTC".into());
    moved.title = Some("Moved".into());

    let mut orphan = base_event(12);
    orphan.calendar_id = None;
    orphan.original_id = Some(999);
    orphan.original_instance_time = Some(DTSTAMP_MS + 86_400_000);
    orphan.title = Some("Orphan".into());

    let cals = Calendars {
        calendars: vec![],
        events: vec![orig, moved, orphan],
        problems: vec![],
    };
    let (ics, problems) = render_ics(&cals);
    assert!(problems.is_empty());
    let expected = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "PRODID:-//Moota//Phone backup//EN\r\n",
        "BEGIN:VTIMEZONE\r\n",
        "TZID:UTC\r\n",
        "BEGIN:STANDARD\r\n",
        "DTSTART:20250101T000000\r\n",
        "TZOFFSETFROM:+0000\r\n",
        "TZOFFSETTO:+0000\r\n",
        "TZNAME:UTC\r\n",
        "END:STANDARD\r\n",
        "END:VTIMEZONE\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:orig-10@example.test\r\n",
        "DTSTAMP:20260101T000000Z\r\n",
        "DTSTART;TZID=UTC:20260101T000000\r\n",
        "DURATION:PT1H\r\n",
        "RRULE:FREQ=WEEKLY\r\n",
        "SUMMARY:Weekly\r\n",
        "END:VEVENT\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:orig-10@example.test\r\n",
        "DTSTAMP:20260101T000000Z\r\n",
        "RECURRENCE-ID;TZID=UTC:20260108T000000\r\n",
        "DTSTART;TZID=UTC:20260108T010000\r\n",
        "DTEND;TZID=UTC:20260108T020000\r\n",
        "SUMMARY:Moved\r\n",
        "END:VEVENT\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:moota-12@phone\r\n",
        "DTSTAMP:20260101T000000Z\r\n",
        "DTSTART:20260101T000000Z\r\n",
        "DTEND:20260101T010000Z\r\n",
        "SUMMARY:Orphan\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n",
    );
    assert_eq!(ics, expected);
}

#[test]
fn escapes_text_injection_and_folds_emoji_at_75_bytes() {
    let mut ev = base_event(5);
    ev.calendar_id = None;
    ev.title = Some("A, B; C\nEND:VEVENT".into());
    // "DESCRIPTION:" is 12 bytes + 61 'x' = 73 bytes, so the 4-byte emoji wraps cleanly.
    let desc = format!("{}\u{1F418}!", "x".repeat(61));
    ev.description = Some(desc);
    let cals = Calendars {
        calendars: vec![],
        events: vec![ev],
        problems: vec![],
    };

    let (ics, problems) = render_ics(&cals);
    assert!(problems.is_empty());
    let expected = format!(
        concat!(
            "BEGIN:VCALENDAR\r\n",
            "VERSION:2.0\r\n",
            "PRODID:-//Moota//Phone backup//EN\r\n",
            "BEGIN:VEVENT\r\n",
            "UID:moota-5@phone\r\n",
            "DTSTAMP:20260101T000000Z\r\n",
            "DTSTART:20260101T000000Z\r\n",
            "DTEND:20260101T010000Z\r\n",
            "SUMMARY:A\\, B\\; C\\nEND:VEVENT\r\n",
            "DESCRIPTION:{}\r\n \u{1F418}!\r\n",
            "END:VEVENT\r\n",
            "END:VCALENDAR\r\n",
        ),
        "x".repeat(61)
    );
    assert_eq!(ics, expected);
    assert_eq!(ics.matches("\r\nEND:VEVENT\r\n").count(), 1);
}

#[test]
fn rejects_injected_summary_in_rrule_and_reports_one_problem() {
    let mut ev = base_event(6);
    ev.calendar_id = None;
    ev.dtend = None;
    ev.duration = Some("PT1H".into());
    ev.timezone = Some("UTC".into());
    ev.rrule = Some("FREQ=WEEKLY\nSUMMARY:x".into());
    let cals = Calendars {
        calendars: vec![],
        events: vec![ev],
        problems: vec![],
    };

    let (ics, problems) = render_ics(&cals);
    assert_eq!(
        problems,
        vec!["1 calendar repeat rule could not be saved safely."]
    );
    assert!(!ics.contains("SUMMARY:x"));
    assert!(!problems[0].contains("SUMMARY"));
    let expected = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "PRODID:-//Moota//Phone backup//EN\r\n",
        "BEGIN:VTIMEZONE\r\n",
        "TZID:UTC\r\n",
        "BEGIN:STANDARD\r\n",
        "DTSTART:20250101T000000\r\n",
        "TZOFFSETFROM:+0000\r\n",
        "TZOFFSETTO:+0000\r\n",
        "TZNAME:UTC\r\n",
        "END:STANDARD\r\n",
        "END:VTIMEZONE\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:moota-6@phone\r\n",
        "DTSTAMP:20260101T000000Z\r\n",
        "DTSTART;TZID=UTC:20260101T000000\r\n",
        "DURATION:PT1H\r\n",
        "RRULE:FREQ=WEEKLY\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n",
    );
    assert_eq!(ics, expected);
}

#[test]
fn normalizes_android_p3600s_duration_to_pt3600s() {
    let mut ev = base_event(7);
    ev.calendar_id = None;
    ev.dtend = None;
    ev.duration = Some("P3600S".into());
    let cals = Calendars {
        calendars: vec![],
        events: vec![ev],
        problems: vec![],
    };

    let (ics, problems) = render_ics(&cals);
    assert!(problems.is_empty());
    let expected = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "PRODID:-//Moota//Phone backup//EN\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:moota-7@phone\r\n",
        "DTSTAMP:20260101T000000Z\r\n",
        "DTSTART:20260101T000000Z\r\n",
        "DURATION:PT3600S\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n",
    );
    assert_eq!(ics, expected);
}

#[test]
fn falls_back_to_utc_for_unknown_zone_with_counted_problem() {
    let mut ev = base_event(8);
    ev.calendar_id = None;
    ev.dtend = None;
    ev.duration = Some("PT1H".into());
    ev.rrule = Some("FREQ=DAILY".into());
    ev.timezone = Some("Mars/Olympus".into());
    ev.title = Some("SECRET_TITLE".into());
    let cals = Calendars {
        calendars: vec![],
        events: vec![ev],
        problems: vec![],
    };

    let (ics, problems) = render_ics(&cals);
    assert_eq!(
        problems,
        vec![
            "1 repeating event used an unknown time zone, so it was saved in UTC and its times may be off by an hour when clocks change."
        ]
    );
    assert!(!problems[0].contains("Mars/Olympus"));
    assert!(!problems[0].contains("SECRET_TITLE"));
    let expected = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "PRODID:-//Moota//Phone backup//EN\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:moota-8@phone\r\n",
        "DTSTAMP:20260101T000000Z\r\n",
        "DTSTART:20260101T000000Z\r\n",
        "DURATION:PT1H\r\n",
        "RRULE:FREQ=DAILY\r\n",
        "SUMMARY:SECRET_TITLE\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n",
    );
    assert_eq!(ics, expected);
}

#[test]
fn counts_missing_dtstart_and_omits_event_from_ics() {
    let phone = FakePhone::start();
    put_cal(&phone, CalRow::default());
    put_event(
        &phone,
        EventRow {
            id: 1,
            dtstart: None,
            title: Some("SECRET_NO_START"),
            ..Default::default()
        },
    );
    put_reminder(&phone, 1, 1, 10, Some(1));
    put_attendee(&phone, AttendeeRow::default());

    let res = read_calendars(&Server::new(phone.addr()), phone.serial()).unwrap();
    assert_eq!(
        res.problems,
        vec!["1 event had no start time and could not be saved."]
    );
    assert!(!res.problems[0].contains("SECRET_NO_START"));

    let (ics, write_problems) = render_ics(&res);
    assert!(write_problems.is_empty());
    assert_eq!(
        ics,
        concat!(
            "BEGIN:VCALENDAR\r\n",
            "VERSION:2.0\r\n",
            "PRODID:-//Moota//Phone backup//EN\r\n",
            "END:VCALENDAR\r\n",
        )
    );
}

#[test]
fn strips_quotes_from_attendee_name_and_omits_invalid_emails() {
    let mut ev = base_event(9);
    ev.calendar_id = None;
    ev.organizer = Some("bad address@example.test".into());
    ev.attendees = vec![
        Attendee {
            name: Some("Ada \"Countess\"\nLovelace".into()),
            email: Some("ada@example.test".into()),
            status: Some(AttendeeStatus::Tentative),
            relationship: None,
            attendee_type: None,
        },
        Attendee {
            name: Some("MissingLocal".into()),
            email: Some("@example.test".into()),
            status: Some(AttendeeStatus::Accepted),
            relationship: None,
            attendee_type: None,
        },
        Attendee {
            name: Some("MissingDomain".into()),
            email: Some("user@".into()),
            status: Some(AttendeeStatus::Accepted),
            relationship: None,
            attendee_type: None,
        },
        Attendee {
            name: Some("HasControl".into()),
            email: Some("a\nb@example.test".into()),
            status: Some(AttendeeStatus::Accepted),
            relationship: None,
            attendee_type: None,
        },
    ];
    let cals = Calendars {
        calendars: vec![],
        events: vec![ev],
        problems: vec![],
    };

    let (ics, problems) = render_ics(&cals);
    assert!(problems.is_empty());
    let expected = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "PRODID:-//Moota//Phone backup//EN\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:moota-9@phone\r\n",
        "DTSTAMP:20260101T000000Z\r\n",
        "DTSTART:20260101T000000Z\r\n",
        "DTEND:20260101T010000Z\r\n",
        "ATTENDEE;CN=\"Ada CountessLovelace\";PARTSTAT=TENTATIVE:mailto:ada@example.te\r\n st\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n",
    );
    assert_eq!(ics, expected);
}

fn paris_vtimezone_2025_2036() -> &'static str {
    concat!(
        "BEGIN:VTIMEZONE\r\n",
        "TZID:Europe/Paris\r\n",
        "BEGIN:STANDARD\r\n",
        "DTSTART:20250101T010000\r\n",
        "TZOFFSETFROM:+0100\r\n",
        "TZOFFSETTO:+0100\r\n",
        "TZNAME:CET\r\n",
        "END:STANDARD\r\n",
        "BEGIN:DAYLIGHT\r\n",
        "DTSTART:20250330T020000\r\n",
        "TZOFFSETFROM:+0100\r\n",
        "TZOFFSETTO:+0200\r\n",
        "TZNAME:CEST\r\n",
        "END:DAYLIGHT\r\n",
        "BEGIN:STANDARD\r\n",
        "DTSTART:20251026T030000\r\n",
        "TZOFFSETFROM:+0200\r\n",
        "TZOFFSETTO:+0100\r\n",
        "TZNAME:CET\r\n",
        "END:STANDARD\r\n",
        "BEGIN:DAYLIGHT\r\n",
        "DTSTART:20260329T020000\r\n",
        "TZOFFSETFROM:+0100\r\n",
        "TZOFFSETTO:+0200\r\n",
        "TZNAME:CEST\r\n",
        "END:DAYLIGHT\r\n",
        "BEGIN:STANDARD\r\n",
        "DTSTART:20261025T030000\r\n",
        "TZOFFSETFROM:+0200\r\n",
        "TZOFFSETTO:+0100\r\n",
        "TZNAME:CET\r\n",
        "END:STANDARD\r\n",
        "BEGIN:DAYLIGHT\r\n",
        "DTSTART:20270328T020000\r\n",
        "TZOFFSETFROM:+0100\r\n",
        "TZOFFSETTO:+0200\r\n",
        "TZNAME:CEST\r\n",
        "END:DAYLIGHT\r\n",
        "BEGIN:STANDARD\r\n",
        "DTSTART:20271031T030000\r\n",
        "TZOFFSETFROM:+0200\r\n",
        "TZOFFSETTO:+0100\r\n",
        "TZNAME:CET\r\n",
        "END:STANDARD\r\n",
        "BEGIN:DAYLIGHT\r\n",
        "DTSTART:20280326T020000\r\n",
        "TZOFFSETFROM:+0100\r\n",
        "TZOFFSETTO:+0200\r\n",
        "TZNAME:CEST\r\n",
        "END:DAYLIGHT\r\n",
        "BEGIN:STANDARD\r\n",
        "DTSTART:20281029T030000\r\n",
        "TZOFFSETFROM:+0200\r\n",
        "TZOFFSETTO:+0100\r\n",
        "TZNAME:CET\r\n",
        "END:STANDARD\r\n",
        "BEGIN:DAYLIGHT\r\n",
        "DTSTART:20290325T020000\r\n",
        "TZOFFSETFROM:+0100\r\n",
        "TZOFFSETTO:+0200\r\n",
        "TZNAME:CEST\r\n",
        "END:DAYLIGHT\r\n",
        "BEGIN:STANDARD\r\n",
        "DTSTART:20291028T030000\r\n",
        "TZOFFSETFROM:+0200\r\n",
        "TZOFFSETTO:+0100\r\n",
        "TZNAME:CET\r\n",
        "END:STANDARD\r\n",
        "BEGIN:DAYLIGHT\r\n",
        "DTSTART:20300331T020000\r\n",
        "TZOFFSETFROM:+0100\r\n",
        "TZOFFSETTO:+0200\r\n",
        "TZNAME:CEST\r\n",
        "END:DAYLIGHT\r\n",
        "BEGIN:STANDARD\r\n",
        "DTSTART:20301027T030000\r\n",
        "TZOFFSETFROM:+0200\r\n",
        "TZOFFSETTO:+0100\r\n",
        "TZNAME:CET\r\n",
        "END:STANDARD\r\n",
        "BEGIN:DAYLIGHT\r\n",
        "DTSTART:20310330T020000\r\n",
        "TZOFFSETFROM:+0100\r\n",
        "TZOFFSETTO:+0200\r\n",
        "TZNAME:CEST\r\n",
        "END:DAYLIGHT\r\n",
        "BEGIN:STANDARD\r\n",
        "DTSTART:20311026T030000\r\n",
        "TZOFFSETFROM:+0200\r\n",
        "TZOFFSETTO:+0100\r\n",
        "TZNAME:CET\r\n",
        "END:STANDARD\r\n",
        "BEGIN:DAYLIGHT\r\n",
        "DTSTART:20320328T020000\r\n",
        "TZOFFSETFROM:+0100\r\n",
        "TZOFFSETTO:+0200\r\n",
        "TZNAME:CEST\r\n",
        "END:DAYLIGHT\r\n",
        "BEGIN:STANDARD\r\n",
        "DTSTART:20321031T030000\r\n",
        "TZOFFSETFROM:+0200\r\n",
        "TZOFFSETTO:+0100\r\n",
        "TZNAME:CET\r\n",
        "END:STANDARD\r\n",
        "BEGIN:DAYLIGHT\r\n",
        "DTSTART:20330327T020000\r\n",
        "TZOFFSETFROM:+0100\r\n",
        "TZOFFSETTO:+0200\r\n",
        "TZNAME:CEST\r\n",
        "END:DAYLIGHT\r\n",
        "BEGIN:STANDARD\r\n",
        "DTSTART:20331030T030000\r\n",
        "TZOFFSETFROM:+0200\r\n",
        "TZOFFSETTO:+0100\r\n",
        "TZNAME:CET\r\n",
        "END:STANDARD\r\n",
        "BEGIN:DAYLIGHT\r\n",
        "DTSTART:20340326T020000\r\n",
        "TZOFFSETFROM:+0100\r\n",
        "TZOFFSETTO:+0200\r\n",
        "TZNAME:CEST\r\n",
        "END:DAYLIGHT\r\n",
        "BEGIN:STANDARD\r\n",
        "DTSTART:20341029T030000\r\n",
        "TZOFFSETFROM:+0200\r\n",
        "TZOFFSETTO:+0100\r\n",
        "TZNAME:CET\r\n",
        "END:STANDARD\r\n",
        "BEGIN:DAYLIGHT\r\n",
        "DTSTART:20350325T020000\r\n",
        "TZOFFSETFROM:+0100\r\n",
        "TZOFFSETTO:+0200\r\n",
        "TZNAME:CEST\r\n",
        "END:DAYLIGHT\r\n",
        "BEGIN:STANDARD\r\n",
        "DTSTART:20351028T030000\r\n",
        "TZOFFSETFROM:+0200\r\n",
        "TZOFFSETTO:+0100\r\n",
        "TZNAME:CET\r\n",
        "END:STANDARD\r\n",
        "BEGIN:DAYLIGHT\r\n",
        "DTSTART:20360330T020000\r\n",
        "TZOFFSETFROM:+0100\r\n",
        "TZOFFSETTO:+0200\r\n",
        "TZNAME:CEST\r\n",
        "END:DAYLIGHT\r\n",
        "BEGIN:STANDARD\r\n",
        "DTSTART:20361026T030000\r\n",
        "TZOFFSETFROM:+0200\r\n",
        "TZOFFSETTO:+0100\r\n",
        "TZNAME:CET\r\n",
        "END:STANDARD\r\n",
        "END:VTIMEZONE\r\n",
    )
}

#[test]
fn writes_exdate_with_zone_and_emits_vtimezone() {
    let mut ev = base_event(20);
    ev.calendar_id = None;
    ev.exdate = Some("Europe/Paris;20260101T090000,20260108T090000".into());
    let cals = Calendars {
        calendars: vec![],
        events: vec![ev],
        problems: vec![],
    };

    let (ics, problems) = render_ics(&cals);
    assert!(problems.is_empty());
    let expected = format!(
        concat!(
            "BEGIN:VCALENDAR\r\n",
            "VERSION:2.0\r\n",
            "PRODID:-//Moota//Phone backup//EN\r\n",
            "{}",
            "BEGIN:VEVENT\r\n",
            "UID:moota-20@phone\r\n",
            "DTSTAMP:20260101T000000Z\r\n",
            "DTSTART:20260101T000000Z\r\n",
            "DTEND:20260101T010000Z\r\n",
            "EXDATE;TZID=Europe/Paris:20260101T090000,20260108T090000\r\n",
            "END:VEVENT\r\n",
            "END:VCALENDAR\r\n",
        ),
        paris_vtimezone_2025_2036()
    );
    assert_eq!(ics, expected);
}

#[test]
fn writes_floating_and_utc_exdate_as_utc() {
    let mut ev = base_event(21);
    ev.calendar_id = None;
    ev.exdate = Some("20260101T090000,20260102T100000Z".into());
    let cals = Calendars {
        calendars: vec![],
        events: vec![ev],
        problems: vec![],
    };

    let (ics, problems) = render_ics(&cals);
    assert!(problems.is_empty());
    let expected = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "PRODID:-//Moota//Phone backup//EN\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:moota-21@phone\r\n",
        "DTSTAMP:20260101T000000Z\r\n",
        "DTSTART:20260101T000000Z\r\n",
        "DTEND:20260101T010000Z\r\n",
        "EXDATE:20260101T090000Z,20260102T100000Z\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n",
    );
    assert_eq!(ics, expected);
}

#[test]
fn splits_mixed_exdate_line_by_value_type() {
    let mut ev = base_event(22);
    ev.calendar_id = None;
    ev.exdate = Some("Europe/Paris;20260101,20260102T090000,20260103T100000Z".into());
    let cals = Calendars {
        calendars: vec![],
        events: vec![ev],
        problems: vec![],
    };

    let (ics, problems) = render_ics(&cals);
    assert!(problems.is_empty());
    let expected = format!(
        concat!(
            "BEGIN:VCALENDAR\r\n",
            "VERSION:2.0\r\n",
            "PRODID:-//Moota//Phone backup//EN\r\n",
            "{}",
            "BEGIN:VEVENT\r\n",
            "UID:moota-22@phone\r\n",
            "DTSTAMP:20260101T000000Z\r\n",
            "DTSTART:20260101T000000Z\r\n",
            "DTEND:20260101T010000Z\r\n",
            "EXDATE;VALUE=DATE:20260101\r\n",
            "EXDATE;TZID=Europe/Paris:20260102T090000\r\n",
            "EXDATE:20260103T100000Z\r\n",
            "END:VEVENT\r\n",
            "END:VCALENDAR\r\n",
        ),
        paris_vtimezone_2025_2036()
    );
    assert_eq!(ics, expected);
}

#[test]
fn writes_all_day_exdate_as_dates_only() {
    let mut ev = base_event(23);
    ev.calendar_id = None;
    ev.all_day = true;
    ev.dtstart = Some(DTSTAMP_MS);
    ev.dtend = Some(DTSTAMP_MS + 86_400_000);
    ev.exdate = Some("Europe/Paris;20260102T090000,20260103,20260104T000000Z".into());
    let cals = Calendars {
        calendars: vec![],
        events: vec![ev],
        problems: vec![],
    };

    let (ics, problems) = render_ics(&cals);
    assert!(problems.is_empty());
    let expected = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "PRODID:-//Moota//Phone backup//EN\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:moota-23@phone\r\n",
        "DTSTAMP:20260101T000000Z\r\n",
        "DTSTART;VALUE=DATE:20260101\r\n",
        "DTEND;VALUE=DATE:20260102\r\n",
        "EXDATE;VALUE=DATE:20260102,20260103,20260104\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n",
    );
    assert_eq!(ics, expected);
}

#[test]
fn rejects_bad_rdate_and_exdate_lines_and_counts_them() {
    let mut ev = base_event(24);
    ev.calendar_id = None;
    ev.timezone = Some("Europe/Paris".into());
    ev.rdate = Some("Mars/Olympus;20260101T090000\n20260230".into());
    ev.exdate = Some("Europe/Paris;20260101;extra\n20260101T090000,BAD".into());
    let cals = Calendars {
        calendars: vec![],
        events: vec![ev],
        problems: vec![],
    };

    let (ics, problems) = render_ics(&cals);
    assert_eq!(
        problems,
        vec!["4 calendar repeat rules could not be saved safely."]
    );
    let expected = format!(
        concat!(
            "BEGIN:VCALENDAR\r\n",
            "VERSION:2.0\r\n",
            "PRODID:-//Moota//Phone backup//EN\r\n",
            "{}",
            "BEGIN:VEVENT\r\n",
            "UID:moota-24@phone\r\n",
            "DTSTAMP:20260101T000000Z\r\n",
            "DTSTART;TZID=Europe/Paris:20260101T010000\r\n",
            "DTEND;TZID=Europe/Paris:20260101T020000\r\n",
            "END:VEVENT\r\n",
            "END:VCALENDAR\r\n",
        ),
        paris_vtimezone_2025_2036()
    );
    assert_eq!(ics, expected);
}

#[test]
fn writes_rdate_with_zone_and_emits_vtimezone() {
    let mut ev = base_event(25);
    ev.calendar_id = None;
    ev.timezone = Some("Europe/Paris".into());
    ev.rdate = Some("Europe/Paris;20260105T090000".into());
    let cals = Calendars {
        calendars: vec![],
        events: vec![ev],
        problems: vec![],
    };

    let (ics, problems) = render_ics(&cals);
    assert!(problems.is_empty());
    let expected = format!(
        concat!(
            "BEGIN:VCALENDAR\r\n",
            "VERSION:2.0\r\n",
            "PRODID:-//Moota//Phone backup//EN\r\n",
            "{}",
            "BEGIN:VEVENT\r\n",
            "UID:moota-25@phone\r\n",
            "DTSTAMP:20260101T000000Z\r\n",
            "DTSTART;TZID=Europe/Paris:20260101T010000\r\n",
            "DTEND;TZID=Europe/Paris:20260101T020000\r\n",
            "RDATE;TZID=Europe/Paris:20260105T090000\r\n",
            "END:VEVENT\r\n",
            "END:VCALENDAR\r\n",
        ),
        paris_vtimezone_2025_2036()
    );
    assert_eq!(ics, expected);
}

#[test]
fn extends_vtimezone_past_dtstamp_for_2010_weekly_event() {
    // 2010-01-03T09:00:00Z
    let jan_2010_ms = 1_262_509_200_000;
    let mut ev = base_event(26);
    ev.calendar_id = None;
    ev.dtstart = Some(jan_2010_ms);
    ev.dtend = None;
    ev.duration = Some("PT1H".into());
    ev.timezone = Some("Europe/London".into());
    ev.rrule = Some("FREQ=WEEKLY".into());
    let cals = Calendars {
        calendars: vec![],
        events: vec![ev],
        problems: vec![],
    };

    let (ics, problems) = render_ics(&cals);
    assert!(problems.is_empty());
    assert!(ics.contains("DTSTART:20090101T000000\r\n"));
    assert!(ics.contains(concat!(
        "BEGIN:DAYLIGHT\r\n",
        "DTSTART:20300331T010000\r\n",
        "TZOFFSETFROM:+0000\r\n",
        "TZOFFSETTO:+0100\r\n",
        "TZNAME:BST\r\n",
        "END:DAYLIGHT\r\n",
    )));
    assert!(ics.contains(concat!(
        "BEGIN:STANDARD\r\n",
        "DTSTART:20361026T020000\r\n",
        "TZOFFSETFROM:+0100\r\n",
        "TZOFFSETTO:+0000\r\n",
        "TZNAME:GMT\r\n",
        "END:STANDARD\r\n",
        "END:VTIMEZONE\r\n",
    )));
    assert!(ics.contains("DTSTART;TZID=Europe/London:20100103T090000\r\n"));
    assert_eq!(ics.matches("BEGIN:DAYLIGHT\r\n").count(), 28);
    assert_eq!(ics.matches("BEGIN:STANDARD\r\n").count(), 29);
}

#[test]
fn omits_events_with_unreadable_start_times_without_1970_fallback() {
    let mut overflow = base_event(27);
    overflow.calendar_id = None;
    overflow.dtstart = Some(i64::MAX);
    overflow.title = Some("SECRET_OVERFLOW".into());

    // Year 0 (0000-01-01T00:00:00Z = -62167219200000 ms) is outside 1..=9999.
    let mut year_zero = base_event(28);
    year_zero.calendar_id = None;
    year_zero.dtstart = Some(-62_167_219_200_000);
    year_zero.title = Some("SECRET_YEAR_ZERO".into());

    let cals = Calendars {
        calendars: vec![],
        events: vec![overflow, year_zero],
        problems: vec![],
    };

    let (ics, problems) = render_ics(&cals);
    assert_eq!(
        problems,
        vec!["2 events had a start time that could not be read and were not saved."]
    );
    assert!(!ics.contains("1970"));
    assert_eq!(
        ics,
        concat!(
            "BEGIN:VCALENDAR\r\n",
            "VERSION:2.0\r\n",
            "PRODID:-//Moota//Phone backup//EN\r\n",
            "END:VCALENDAR\r\n",
        )
    );
}

#[test]
fn omits_unreadable_dtend_while_keeping_event() {
    let mut ev = base_event(29);
    ev.calendar_id = None;
    ev.dtend = Some(i64::MAX);
    let cals = Calendars {
        calendars: vec![],
        events: vec![ev],
        problems: vec![],
    };

    let (ics, problems) = render_ics(&cals);
    assert!(problems.is_empty());
    let expected = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "PRODID:-//Moota//Phone backup//EN\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:moota-29@phone\r\n",
        "DTSTAMP:20260101T000000Z\r\n",
        "DTSTART:20260101T000000Z\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n",
    );
    assert_eq!(ics, expected);
}

#[test]
fn drops_invalid_and_negative_durations_with_counted_problem() {
    let mut bad_word = base_event(30);
    bad_word.calendar_id = None;
    bad_word.dtend = None;
    bad_word.duration = Some("PFOO".into());

    let mut missing_t = base_event(31);
    missing_t.calendar_id = None;
    missing_t.dtend = None;
    missing_t.duration = Some("P1D2H".into());

    let mut negative = base_event(32);
    negative.calendar_id = None;
    negative.dtend = None;
    negative.duration = Some("-PT1H".into());

    let cals = Calendars {
        calendars: vec![],
        events: vec![bad_word, missing_t, negative],
        problems: vec![],
    };

    let (ics, problems) = render_ics(&cals);
    assert_eq!(
        problems,
        vec!["3 events had a length that could not be read, so they were saved without one."]
    );
    let expected = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "PRODID:-//Moota//Phone backup//EN\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:moota-30@phone\r\n",
        "DTSTAMP:20260101T000000Z\r\n",
        "DTSTART:20260101T000000Z\r\n",
        "END:VEVENT\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:moota-31@phone\r\n",
        "DTSTAMP:20260101T000000Z\r\n",
        "DTSTART:20260101T000000Z\r\n",
        "END:VEVENT\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:moota-32@phone\r\n",
        "DTSTAMP:20260101T000000Z\r\n",
        "DTSTART:20260101T000000Z\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n",
    );
    assert_eq!(ics, expected);
}

#[test]
fn normalizes_all_day_whole_day_durations_and_drops_fractional() {
    let mut from_secs = base_event(33);
    from_secs.calendar_id = None;
    from_secs.all_day = true;
    from_secs.dtend = None;
    from_secs.duration = Some("P86400S".into());

    let mut from_hours = base_event(34);
    from_hours.calendar_id = None;
    from_hours.all_day = true;
    from_hours.dtend = None;
    from_hours.duration = Some("PT24H".into());

    let mut fractional = base_event(35);
    fractional.calendar_id = None;
    fractional.all_day = true;
    fractional.dtend = None;
    fractional.duration = Some("PT1H".into());

    let cals = Calendars {
        calendars: vec![],
        events: vec![from_secs, from_hours, fractional],
        problems: vec![],
    };

    let (ics, problems) = render_ics(&cals);
    assert_eq!(
        problems,
        vec!["1 event had a length that could not be read, so it was saved without one."]
    );
    let expected = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "PRODID:-//Moota//Phone backup//EN\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:moota-33@phone\r\n",
        "DTSTAMP:20260101T000000Z\r\n",
        "DTSTART;VALUE=DATE:20260101\r\n",
        "DURATION:P1D\r\n",
        "END:VEVENT\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:moota-34@phone\r\n",
        "DTSTAMP:20260101T000000Z\r\n",
        "DTSTART;VALUE=DATE:20260101\r\n",
        "DURATION:P1D\r\n",
        "END:VEVENT\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:moota-35@phone\r\n",
        "DTSTAMP:20260101T000000Z\r\n",
        "DTSTART;VALUE=DATE:20260101\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n",
    );
    assert_eq!(ics, expected);
}

#[test]
fn omits_dtend_when_not_after_dtstart() {
    let mut equal_timed = base_event(36);
    equal_timed.calendar_id = None;
    equal_timed.dtend = equal_timed.dtstart;

    let mut earlier_timed = base_event(37);
    earlier_timed.calendar_id = None;
    earlier_timed.dtend = Some(DTSTAMP_MS - 1_000);

    let mut same_all_day = base_event(38);
    same_all_day.calendar_id = None;
    same_all_day.all_day = true;
    same_all_day.dtend = Some(DTSTAMP_MS + 3_600_000);

    let cals = Calendars {
        calendars: vec![],
        events: vec![equal_timed, earlier_timed, same_all_day],
        problems: vec![],
    };

    let (ics, problems) = render_ics(&cals);
    assert!(problems.is_empty());
    let expected = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "PRODID:-//Moota//Phone backup//EN\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:moota-36@phone\r\n",
        "DTSTAMP:20260101T000000Z\r\n",
        "DTSTART:20260101T000000Z\r\n",
        "END:VEVENT\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:moota-37@phone\r\n",
        "DTSTAMP:20260101T000000Z\r\n",
        "DTSTART:20260101T000000Z\r\n",
        "END:VEVENT\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:moota-38@phone\r\n",
        "DTSTAMP:20260101T000000Z\r\n",
        "DTSTART;VALUE=DATE:20260101\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n",
    );
    assert_eq!(ics, expected);
}

#[test]
fn rejects_rrule_without_freq_part() {
    let mut ev = base_event(39);
    ev.calendar_id = None;
    ev.dtend = None;
    ev.duration = Some("PT1H".into());
    ev.timezone = Some("UTC".into());
    ev.rrule = Some("INTERVAL=2;BYDAY=MO".into());
    let cals = Calendars {
        calendars: vec![],
        events: vec![ev],
        problems: vec![],
    };

    let (ics, problems) = render_ics(&cals);
    assert_eq!(
        problems,
        vec!["1 calendar repeat rule could not be saved safely."]
    );
    let expected = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "PRODID:-//Moota//Phone backup//EN\r\n",
        "BEGIN:VTIMEZONE\r\n",
        "TZID:UTC\r\n",
        "BEGIN:STANDARD\r\n",
        "DTSTART:20250101T000000\r\n",
        "TZOFFSETFROM:+0000\r\n",
        "TZOFFSETTO:+0000\r\n",
        "TZNAME:UTC\r\n",
        "END:STANDARD\r\n",
        "END:VTIMEZONE\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:moota-39@phone\r\n",
        "DTSTAMP:20260101T000000Z\r\n",
        "DTSTART;TZID=UTC:20260101T000000\r\n",
        "DURATION:PT1H\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n",
    );
    assert_eq!(ics, expected);
}

#[test]
fn cuts_all_day_rrule_until_to_date() {
    let mut ev = base_event(40);
    ev.calendar_id = None;
    ev.all_day = true;
    ev.dtend = None;
    ev.duration = Some("P1D".into());
    ev.rrule = Some("FREQ=DAILY;UNTIL=20260101T000000Z".into());
    let cals = Calendars {
        calendars: vec![],
        events: vec![ev],
        problems: vec![],
    };

    let (ics, problems) = render_ics(&cals);
    assert!(problems.is_empty());
    let expected = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "PRODID:-//Moota//Phone backup//EN\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:moota-40@phone\r\n",
        "DTSTAMP:20260101T000000Z\r\n",
        "DTSTART;VALUE=DATE:20260101\r\n",
        "DURATION:P1D\r\n",
        "RRULE:FREQ=DAILY;UNTIL=20260101\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n",
    );
    assert_eq!(ics, expected);
}

#[test]
fn escapes_uid_as_text() {
    let mut ev = base_event(41);
    ev.calendar_id = None;
    ev.uid2445 = Some("a,b;c\\d\ne".into());
    let cals = Calendars {
        calendars: vec![],
        events: vec![ev],
        problems: vec![],
    };

    let (ics, problems) = render_ics(&cals);
    assert!(problems.is_empty());
    let expected = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "PRODID:-//Moota//Phone backup//EN\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:a\\,b\\;c\\\\d\\ne\r\n",
        "DTSTAMP:20260101T000000Z\r\n",
        "DTSTART:20260101T000000Z\r\n",
        "DTEND:20260101T010000Z\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n",
    );
    assert_eq!(ics, expected);
}

#[test]
fn treats_etc_unknown_as_unknown_zone() {
    let mut ev = base_event(42);
    ev.calendar_id = None;
    ev.dtend = None;
    ev.duration = Some("PT1H".into());
    ev.rrule = Some("FREQ=DAILY".into());
    ev.timezone = Some("Etc/Unknown".into());
    let cals = Calendars {
        calendars: vec![],
        events: vec![ev],
        problems: vec![],
    };

    let (ics, problems) = render_ics(&cals);
    assert_eq!(
        problems,
        vec![
            "1 repeating event used an unknown time zone, so it was saved in UTC and its times may be off by an hour when clocks change."
        ]
    );
    let expected = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "PRODID:-//Moota//Phone backup//EN\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:moota-42@phone\r\n",
        "DTSTAMP:20260101T000000Z\r\n",
        "DTSTART:20260101T000000Z\r\n",
        "DURATION:PT1H\r\n",
        "RRULE:FREQ=DAILY\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n",
    );
    assert_eq!(ics, expected);
}

#[test]
fn writes_changed_day_of_all_day_series_as_a_date() {
    let mut series = base_event(43);
    series.calendar_id = None;
    series.all_day = true;
    series.dtend = None;
    series.duration = Some("P1D".into());
    series.rrule = Some("FREQ=DAILY".into());
    let mut changed = base_event(44);
    changed.calendar_id = None;
    changed.all_day = true;
    changed.dtend = None;
    changed.original_id = Some(43);
    changed.original_instance_time = Some(DTSTAMP_MS + 86_400_000);
    let cals = Calendars {
        calendars: vec![],
        events: vec![series, changed],
        problems: vec![],
    };

    let (ics, problems) = render_ics(&cals);
    assert!(problems.is_empty());
    assert!(ics.contains(concat!(
        "UID:moota-43@phone\r\n",
        "DTSTAMP:20260101T000000Z\r\n",
        "RECURRENCE-ID;VALUE=DATE:20260102\r\n",
        "DTSTART;VALUE=DATE:20260101\r\n",
    )));
}

#[test]
fn counts_impossible_clock_times_in_exdate_instead_of_crashing() {
    let mut ev = base_event(45);
    ev.calendar_id = None;
    ev.exdate = Some("20260101T240000Z\n20260101T096000Z\n20260101T090060Z".into());
    let cals = Calendars {
        calendars: vec![],
        events: vec![ev],
        problems: vec![],
    };

    let (ics, problems) = render_ics(&cals);
    assert_eq!(
        problems,
        vec!["3 calendar repeat rules could not be saved safely."]
    );
    assert!(!ics.contains("EXDATE"));
}
