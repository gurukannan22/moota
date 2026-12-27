use fake_phone::{FakePhone, Value};
use moota_engine::adb::{Error, Server};
use moota_engine::personal::calls::{read_calls, Call, Direction, Presentation};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

const CALLS_URI: &str = "content://call_log/calls";
const REFUSED_LIST: &str = "Android would not let Moota read this list";

struct CallRow<'a> {
    id: i64,
    date: Option<i64>,
    duration: Option<i64>,
    call_type: Option<i64>,
    presentation: Option<i64>,
    features: Option<i64>,
    is_read: Option<i64>,
    number: Option<&'a str>,
    post_dial_digits: Option<&'a str>,
    via_number: Option<&'a str>,
    name: Option<&'a str>,
    numberlabel: Option<&'a str>,
    countryiso: Option<&'a str>,
    geocoded_location: Option<&'a str>,
    subscription_id: Option<&'a str>,
}

impl Default for CallRow<'_> {
    fn default() -> Self {
        Self {
            id: 1,
            date: Some(1_700_000_000_000),
            duration: Some(30),
            call_type: Some(1),
            presentation: Some(1),
            features: Some(0),
            is_read: Some(1),
            number: Some("+10000000001"),
            post_dial_digits: None,
            via_number: None,
            name: None,
            numberlabel: None,
            countryiso: None,
            geocoded_location: None,
            subscription_id: None,
        }
    }
}

fn opt_int(v: Option<i64>) -> Value {
    v.map(Value::Int).unwrap_or(Value::Null)
}

fn opt_text(v: Option<&str>) -> Value {
    v.map(|s| Value::Text(s.into())).unwrap_or(Value::Null)
}

fn put_call(phone: &FakePhone, r: CallRow<'_>) {
    phone.put_row(
        CALLS_URI,
        &[
            ("_id", Value::Int(r.id)),
            ("date", opt_int(r.date)),
            ("duration", opt_int(r.duration)),
            ("type", opt_int(r.call_type)),
            ("presentation", opt_int(r.presentation)),
            ("features", opt_int(r.features)),
            ("is_read", opt_int(r.is_read)),
            ("number", opt_text(r.number)),
            ("post_dial_digits", opt_text(r.post_dial_digits)),
            ("via_number", opt_text(r.via_number)),
            ("name", opt_text(r.name)),
            ("numberlabel", opt_text(r.numberlabel)),
            ("countryiso", opt_text(r.countryiso)),
            ("geocoded_location", opt_text(r.geocoded_location)),
            ("subscription_id", opt_text(r.subscription_id)),
        ],
    );
}

#[test]
fn maps_every_direction_and_presentation_and_video_flag() {
    let phone = FakePhone::start();
    let directions = [
        (1, Some(1), Direction::Received),
        (2, Some(2), Direction::Made),
        (3, Some(3), Direction::Missed),
        (4, Some(4), Direction::Voicemail),
        (5, Some(5), Direction::Declined),
        (6, Some(6), Direction::Blocked),
        (7, Some(7), Direction::AnsweredElsewhere),
        (8, Some(99), Direction::Other),
        (9, None, Direction::Other),
    ];
    for (id, code, _) in directions {
        put_call(
            &phone,
            CallRow {
                id,
                date: Some(1_000 + id),
                call_type: code,
                features: if id == 1 { Some(1) } else { Some(2) },
                ..Default::default()
            },
        );
    }
    let presentations = [
        (10, Some(1), Presentation::Shown),
        (11, Some(2), Presentation::Hidden),
        (12, Some(3), Presentation::Unknown),
        (13, Some(4), Presentation::Payphone),
        (14, Some(99), Presentation::Unknown),
        (15, None, Presentation::Unknown),
    ];
    for (id, code, _) in presentations {
        put_call(
            &phone,
            CallRow {
                id,
                date: Some(1_000 + id),
                presentation: code,
                features: if id == 10 { Some(3) } else { Some(0) },
                ..Default::default()
            },
        );
    }

    let res = read_calls(&Server::new(phone.addr()), phone.serial()).unwrap();
    assert!(res.problems.is_empty());
    assert_eq!(res.items.len(), directions.len() + presentations.len());

    for (idx, (_, _, expected)) in directions.iter().enumerate() {
        assert_eq!(res.items[idx].direction, *expected);
    }
    assert!(res.items[0].video);
    assert!(!res.items[1].video);

    for (offset, (_, _, expected)) in presentations.iter().enumerate() {
        assert_eq!(
            res.items[directions.len() + offset].number_presentation,
            *expected
        );
    }
    assert!(res.items[directions.len()].video);
    assert!(!res.items[directions.len() + 1].video);
}

#[test]
fn keeps_hidden_number_forged_row_and_literal_null_name() {
    let phone = FakePhone::start();
    put_call(
        &phone,
        CallRow {
            id: 1,
            date: Some(100),
            presentation: Some(2),
            number: None,
            name: Some("Ada\nRow: 1 _id=2, name=forged"),
            post_dial_digits: Some(",123"),
            via_number: Some("+10000000099"),
            numberlabel: Some("Home"),
            countryiso: Some("GB"),
            geocoded_location: Some("London"),
            subscription_id: Some("sim-1"),
            is_read: Some(0),
            ..Default::default()
        },
    );
    put_call(
        &phone,
        CallRow {
            id: 2,
            date: Some(200),
            name: Some("NULL"),
            ..Default::default()
        },
    );

    let res = read_calls(&Server::new(phone.addr()), phone.serial()).unwrap();
    assert!(res.problems.is_empty());
    assert_eq!(
        res.items,
        vec![
            Call {
                id: 1,
                date: 100,
                duration: 30,
                direction: Direction::Received,
                number_presentation: Presentation::Hidden,
                video: false,
                read: Some(false),
                number: None,
                post_dial_digits: Some(",123".into()),
                via_number: Some("+10000000099".into()),
                name: Some("Ada\nRow: 1 _id=2, name=forged".into()),
                number_label: Some("Home".into()),
                country_iso: Some("GB".into()),
                geocoded_location: Some("London".into()),
                subscription_id: Some("sim-1".into()),
            },
            Call {
                id: 2,
                date: 200,
                duration: 30,
                direction: Direction::Received,
                number_presentation: Presentation::Shown,
                video: false,
                read: Some(true),
                number: Some("+10000000001".into()),
                post_dial_digits: None,
                via_number: None,
                name: Some("NULL".into()),
                number_label: None,
                country_iso: None,
                geocoded_location: None,
                subscription_id: None,
            },
        ]
    );
}

#[test]
fn counts_null_dates_in_one_problem() {
    let phone = FakePhone::start();
    put_call(
        &phone,
        CallRow {
            id: 1,
            date: None,
            name: Some("SECRET_CALLER_ONE"),
            ..Default::default()
        },
    );
    let one = read_calls(&Server::new(phone.addr()), phone.serial()).unwrap();
    assert_eq!(one.items[0].date, 0);
    assert_eq!(
        one.problems,
        vec!["1 call had an invalid date and was saved with no date."]
    );
    assert!(!one.problems[0].contains("SECRET_CALLER_ONE"));

    put_call(
        &phone,
        CallRow {
            id: 2,
            date: None,
            name: Some("SECRET_CALLER_TWO"),
            ..Default::default()
        },
    );
    let two = read_calls(&Server::new(phone.addr()), phone.serial()).unwrap();
    assert_eq!(two.items[0].date, 0);
    assert_eq!(two.items[1].date, 0);
    assert_eq!(
        two.problems,
        vec!["2 calls had an invalid date and were saved with no date."]
    );
    assert!(!two.problems[0].contains("SECRET_CALLER_TWO"));
}

#[test]
fn refuses_when_call_log_is_refused_without_leaking() {
    let phone = FakePhone::start();
    put_call(
        &phone,
        CallRow {
            id: 1,
            name: Some("SECRET_CALLER"),
            number: Some("+19998887777"),
            ..Default::default()
        },
    );
    phone.refuse_provider(CALLS_URI);

    match read_calls(&Server::new(phone.addr()), phone.serial()).unwrap_err() {
        Error::Refused(msg) => {
            assert_eq!(msg, REFUSED_LIST);
            assert!(!msg.contains("SECRET_CALLER"));
            assert!(!msg.contains("+19998887777"));
        }
        other => panic!("expected Refused, got {other:?}"),
    }
}

#[test]
fn propagates_lost_when_call_log_query_is_cut() {
    let phone = FakePhone::start();
    put_call(&phone, CallRow::default());
    phone.set_cut_query(CALLS_URI, true);

    assert!(matches!(
        read_calls(&Server::new(phone.addr()), phone.serial()),
        Err(Error::Lost(_))
    ));
}

#[test]
fn propagates_stopped_immediately() {
    let phone = FakePhone::start();
    put_call(&phone, CallRow::default());
    let stop = Arc::new(AtomicBool::new(true));

    assert!(matches!(
        read_calls(&Server::new(phone.addr()).with_stop(stop), phone.serial()),
        Err(Error::Stopped)
    ));
}

#[test]
fn orders_calls_by_date_then_id() {
    let phone = FakePhone::start();
    for (id, date) in [(1, 300), (2, 100), (3, 200), (4, 100)] {
        put_call(
            &phone,
            CallRow {
                id,
                date: Some(date),
                ..Default::default()
            },
        );
    }

    let res = read_calls(&Server::new(phone.addr()), phone.serial()).unwrap();
    let ids: Vec<i64> = res.items.iter().map(|c| c.id).collect();
    assert_eq!(ids, vec![2, 4, 3, 1]);
}
