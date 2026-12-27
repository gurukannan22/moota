use fake_phone::{FakePhone, TableChange, Value};
use moota_engine::adb::{Error, Server};
use moota_engine::content::{read_item, read_table, Row, Table};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

#[test]
fn reads_numbers_texts_null_literal_null_emoji_and_awkward_newlines() {
    let phone = FakePhone::start();
    let uri = "content://sms";
    phone.put_row(
        uri,
        &[
            ("_id", Value::Int(1)),
            ("date", Value::Int(1_700_000_001)),
            ("kind", Value::Null),
            ("body", Value::Null),
        ],
    );
    phone.put_row(
        uri,
        &[
            ("_id", Value::Int(2)),
            ("date", Value::Int(1_700_000_002)),
            ("kind", Value::Int(2)),
            ("body", Value::Text("NULL".into())),
        ],
    );
    phone.put_row(
        uri,
        &[
            ("_id", Value::Int(3)),
            ("date", Value::Int(1_700_000_003)),
            ("kind", Value::Int(1)),
            ("body", Value::Text(String::new())),
        ],
    );
    phone.put_row(
        uri,
        &[
            ("_id", Value::Int(4)),
            ("date", Value::Int(-7)),
            ("kind", Value::Int(1)),
            (
                "body",
                Value::Text("hi \u{1F418}, date=5\r\nend\n\n".into()),
            ),
        ],
    );

    let server = Server::new(phone.addr());
    let rows = read_table(
        &server,
        phone.serial(),
        &Table {
            uri,
            where_id: "_id",
            numbers: &["date", "kind"],
            texts: &["body"],
        },
    )
    .unwrap();

    assert_eq!(
        rows,
        vec![
            Row {
                id: 1,
                numbers: vec![Some(1_700_000_001), None],
                texts: vec![None],
            },
            Row {
                id: 2,
                numbers: vec![Some(1_700_000_002), Some(2)],
                texts: vec![Some("NULL".into())],
            },
            Row {
                id: 3,
                numbers: vec![Some(1_700_000_003), Some(1)],
                texts: vec![Some(String::new())],
            },
            Row {
                id: 4,
                numbers: vec![Some(-7), Some(1)],
                texts: vec![Some("hi \u{1F418}, date=5\r\nend\n\n".into())],
            },
        ]
    );
}

#[test]
fn recovers_forged_row_starts_and_rereads_only_doubtful_rows() {
    let phone = FakePhone::start();
    let uri = "content://sms";
    let bodies = [
        "row zero\nRow: 1 _id=2, body=forged-one\nRow: 2 _id=3, body=forged-two",
        "real one\nRow: 1 _id=2, body=forged-self",
        "real two",
        "clean three",
        "last row\nRow: 4 _id=5, body=forged-last",
    ];
    for (i, body) in bodies.iter().enumerate() {
        phone.put_row(
            uri,
            &[
                ("_id", Value::Int(i as i64 + 1)),
                ("body", Value::Text((*body).into())),
            ],
        );
    }

    let server = Server::new(phone.addr());
    let rows = read_table(
        &server,
        phone.serial(),
        &Table {
            uri,
            where_id: "_id",
            numbers: &[],
            texts: &["body"],
        },
    )
    .unwrap();

    for (i, body) in bodies.iter().enumerate() {
        assert_eq!(rows[i].id, i as i64 + 1);
        assert_eq!(rows[i].texts, vec![Some((*body).into())]);
    }

    let single_queries: Vec<String> = phone
        .query_log()
        .into_iter()
        .map(|q| String::from_utf8_lossy(&q).into_owned())
        .filter(|q| q.contains(" --where '_id="))
        .collect();
    assert_eq!(
        single_queries,
        vec![
            "content query --uri 'content://sms' --user 0 --projection '_id:body' --where '_id=1' --sort '_id ASC'",
            "content query --uri 'content://sms' --user 0 --projection '_id:body' --where '_id=2' --sort '_id ASC'",
            "content query --uri 'content://sms' --user 0 --projection '_id:body' --where '_id=3' --sort '_id ASC'",
            "content query --uri 'content://sms' --user 0 --projection '_id:body' --where '_id=4' --sort '_id ASC'",
            "content query --uri 'content://sms' --user 0 --projection '_id:body' --where '_id=5' --sort '_id ASC'",
        ]
    );
}

#[test]
fn forged_row_in_middle_leaves_unrelated_rows_untouched() {
    let phone = FakePhone::start();
    let uri = "content://sms";
    let bodies = [
        "ok zero",
        "ok one",
        "forger\nRow: 3 _id=4, body=fake",
        "victim three",
        "ok four",
        "ok five",
    ];
    for (i, body) in bodies.iter().enumerate() {
        phone.put_row(
            uri,
            &[
                ("_id", Value::Int(i as i64 + 1)),
                ("body", Value::Text((*body).into())),
            ],
        );
    }

    let server = Server::new(phone.addr());
    let rows = read_table(
        &server,
        phone.serial(),
        &Table {
            uri,
            where_id: "_id",
            numbers: &[],
            texts: &["body"],
        },
    )
    .unwrap();
    for (i, body) in bodies.iter().enumerate() {
        assert_eq!(rows[i].texts, vec![Some((*body).into())]);
    }
    let singles: Vec<String> = phone
        .query_log()
        .into_iter()
        .map(|q| String::from_utf8_lossy(&q).into_owned())
        .filter(|q| q.contains(" --where '_id="))
        .collect();
    assert_eq!(singles.len(), 2);
    assert!(singles[0].contains("--where '_id=3'"));
    assert!(singles[1].contains("--where '_id=4'"));
}

#[test]
fn reads_5000_rows_in_a_fixed_small_number_of_queries() {
    let phone = FakePhone::start();
    let uri = "content://sms";
    for i in 1..=5_000i64 {
        phone.put_row(
            uri,
            &[
                ("_id", Value::Int(i)),
                ("date", Value::Int(1_700_000_000 + i)),
                ("body", Value::Text(format!("message {i}"))),
            ],
        );
    }
    let server = Server::new(phone.addr());
    let rows = read_table(
        &server,
        phone.serial(),
        &Table {
            uri,
            where_id: "_id",
            numbers: &["date"],
            texts: &["body"],
        },
    )
    .unwrap();
    assert_eq!(rows.len(), 5_000);
    assert_eq!(rows[0].id, 1);
    assert_eq!(rows[4_999].id, 5_000);
    assert_eq!(rows[4_999].texts, vec![Some("message 5000".into())]);
    // 1 ids + 1 numbers + 1 text + 1 final ids check.
    assert_eq!(phone.query_log().len(), 4);
}

#[test]
fn handles_empty_refused_partial_refusal_cut_and_stop_without_leaking_text() {
    let phone = FakePhone::start();
    let server = Server::new(phone.addr());

    // Empty table: create then remove one row so the uri exists.
    phone.put_row("content://empty", &[("_id", Value::Int(1))]);
    phone.remove_row("content://empty", 1);
    assert_eq!(
        read_table(
            &server,
            phone.serial(),
            &Table {
                uri: "content://empty",
                where_id: "_id",
                numbers: &[],
                texts: &[],
            },
        )
        .unwrap(),
        Vec::new()
    );

    // Refused provider with private row text must not leak text and must not be retried.
    let secret = "PRIVATE_SECRET_TEXT_12345";
    phone.put_row(
        "content://blocked",
        &[("_id", Value::Int(1)), ("body", Value::Text(secret.into()))],
    );
    phone.refuse_provider("content://blocked");
    let err = read_table(
        &server,
        phone.serial(),
        &Table {
            uri: "content://blocked",
            where_id: "_id",
            numbers: &[],
            texts: &["body"],
        },
    )
    .unwrap_err();
    match err {
        Error::Refused(msg) => {
            assert_eq!(msg, "Android would not let Moota read this list");
            assert!(!msg.contains(secret));
        }
        other => panic!("expected Refused, got {other:?}"),
    }
    let blocked_queries = phone
        .query_log()
        .into_iter()
        .filter(|q| String::from_utf8_lossy(q).contains("'content://blocked'"))
        .count();
    assert_eq!(blocked_queries, 1);

    // Refused after printing some rows must still be an error, not a shorter list.
    phone.put_row(
        "content://partial",
        &[("_id", Value::Int(1)), ("body", Value::Text(secret.into()))],
    );
    phone.put_row(
        "content://partial",
        &[("_id", Value::Int(2)), ("body", Value::Text("two".into()))],
    );
    phone.refuse_provider_after_rows("content://partial", 1);
    let err = read_table(
        &server,
        phone.serial(),
        &Table {
            uri: "content://partial",
            where_id: "_id",
            numbers: &[],
            texts: &["body"],
        },
    )
    .unwrap_err();
    match err {
        Error::Refused(msg) => {
            assert_eq!(msg, "Android would not let Moota read this list");
            assert!(!msg.contains(secret));
        }
        other => panic!("expected Refused, got {other:?}"),
    }

    // Cut query is Lost.
    phone.put_row(
        "content://cut",
        &[
            ("_id", Value::Int(1)),
            ("body", Value::Text("abcdef".into())),
        ],
    );
    phone.set_cut_query("content://cut", true);
    let err = read_table(
        &server,
        phone.serial(),
        &Table {
            uri: "content://cut",
            where_id: "_id",
            numbers: &[],
            texts: &["body"],
        },
    )
    .unwrap_err();
    assert!(matches!(err, Error::Lost(_)));

    // Stop flag gives Stopped.
    let stop = Arc::new(AtomicBool::new(true));
    let stopping = Server::new(phone.addr()).with_stop(stop);
    let err = read_table(
        &stopping,
        phone.serial(),
        &Table {
            uri: "content://empty",
            where_id: "_id",
            numbers: &[],
            texts: &[],
        },
    )
    .unwrap_err();
    assert!(matches!(err, Error::Stopped));
}

#[test]
fn handles_arrival_removal_and_continuously_changing_tables() {
    // A row arriving during the read is left out because later queries pin _id<=M.
    let phone = FakePhone::start();
    let uri = "content://arriving";
    phone.put_row(
        uri,
        &[("_id", Value::Int(1)), ("body", Value::Text("a".into()))],
    );
    phone.put_row(
        uri,
        &[("_id", Value::Int(2)), ("body", Value::Text("b".into()))],
    );
    phone.after_queries(
        uri,
        1,
        TableChange::PutRow {
            columns: vec![
                ("_id".into(), Value::Int(3)),
                ("body".into(), Value::Text("late".into())),
            ],
        },
    );
    let server = Server::new(phone.addr());
    let rows = read_table(
        &server,
        phone.serial(),
        &Table {
            uri,
            where_id: "_id",
            numbers: &[],
            texts: &["body"],
        },
    )
    .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].id, 1);
    assert_eq!(rows[1].id, 2);

    // A row removed during the read triggers a restart and returns the consistent result.
    let uri2 = "content://removing";
    phone.put_row(
        uri2,
        &[("_id", Value::Int(1)), ("body", Value::Text("a".into()))],
    );
    phone.put_row(
        uri2,
        &[("_id", Value::Int(2)), ("body", Value::Text("b".into()))],
    );
    phone.put_row(
        uri2,
        &[("_id", Value::Int(3)), ("body", Value::Text("c".into()))],
    );
    phone.after_queries(uri2, 1, TableChange::RemoveRow { id: 2 });
    let rows2 = read_table(
        &server,
        phone.serial(),
        &Table {
            uri: uri2,
            where_id: "_id",
            numbers: &[],
            texts: &["body"],
        },
    )
    .unwrap();
    assert_eq!(rows2.len(), 2);
    assert_eq!(rows2[0].id, 1);
    assert_eq!(rows2[1].id, 3);

    // Continuously changing table fails after 3 tries with the exact message.
    let uri3 = "content://churn";
    for i in 1..=20i64 {
        phone.put_row(
            uri3,
            &[
                ("_id", Value::Int(i)),
                ("body", Value::Text(format!("m{i}"))),
            ],
        );
    }
    phone.keep_removing_per_query(uri3);
    let err = read_table(
        &server,
        phone.serial(),
        &Table {
            uri: uri3,
            where_id: "_id",
            numbers: &[],
            texts: &["body"],
        },
    )
    .unwrap_err();
    match err {
        Error::Refused(msg) => {
            assert_eq!(
                msg,
                "this list kept changing on the phone while it was being read"
            );
        }
        other => panic!("expected Refused, got {other:?}"),
    }
    let first_id_queries = phone
        .query_log()
        .into_iter()
        .map(|q| String::from_utf8_lossy(&q).into_owned())
        .filter(|q| {
            q == "content query --uri 'content://churn' --user 0 --projection '_id' --sort '_id ASC'"
        })
        .count();
    assert_eq!(first_id_queries, 3);
}

#[test]
fn detects_row_removed_before_closing_id_check_and_after_numbers_first_query() {
    let phone = FakePhone::start();
    let server = Server::new(phone.addr());

    // Text only: query 1 is _id, query 2 is _id:body; remove row 2 right after query 2
    // so only the closing _id check can notice the change.
    let uri = "content://late-removal";
    phone.put_row(
        uri,
        &[("_id", Value::Int(1)), ("body", Value::Text("a".into()))],
    );
    phone.put_row(
        uri,
        &[("_id", Value::Int(2)), ("body", Value::Text("b".into()))],
    );
    phone.put_row(
        uri,
        &[("_id", Value::Int(3)), ("body", Value::Text("c".into()))],
    );
    phone.after_queries(uri, 2, TableChange::RemoveRow { id: 2 });

    let rows = read_table(
        &server,
        phone.serial(),
        &Table {
            uri,
            where_id: "_id",
            numbers: &[],
            texts: &["body"],
        },
    )
    .unwrap();
    assert_eq!(
        rows,
        vec![
            Row {
                id: 1,
                numbers: vec![],
                texts: vec![Some("a".into())],
            },
            Row {
                id: 3,
                numbers: vec![],
                texts: vec![Some("c".into())],
            },
        ]
    );

    // With number columns: remove row 2 right after query 1 (_id).
    let uri_nums = "content://nums-removal";
    phone.put_row(
        uri_nums,
        &[("_id", Value::Int(1)), ("date", Value::Int(10))],
    );
    phone.put_row(
        uri_nums,
        &[("_id", Value::Int(2)), ("date", Value::Int(20))],
    );
    phone.put_row(
        uri_nums,
        &[("_id", Value::Int(3)), ("date", Value::Int(30))],
    );
    phone.after_queries(uri_nums, 1, TableChange::RemoveRow { id: 2 });

    let rows_nums = read_table(
        &server,
        phone.serial(),
        &Table {
            uri: uri_nums,
            where_id: "_id",
            numbers: &["date"],
            texts: &[],
        },
    )
    .unwrap();
    assert_eq!(
        rows_nums,
        vec![
            Row {
                id: 1,
                numbers: vec![Some(10)],
                texts: vec![],
            },
            Row {
                id: 3,
                numbers: vec![Some(30)],
                texts: vec![],
            },
        ]
    );
}

#[test]
fn refuses_partial_failure_on_text_query_without_leaking_text() {
    let phone = FakePhone::start();
    let server = Server::new(phone.addr());
    let secret = "PRIVATE_TEXT_QUERY_SECRET";
    let uri = "content://text-refused";
    phone.put_row(
        uri,
        &[("_id", Value::Int(1)), ("body", Value::Text(secret.into()))],
    );
    phone.put_row(
        uri,
        &[("_id", Value::Int(2)), ("body", Value::Text("two".into()))],
    );
    // Query 1 (_id) succeeds; query 2 (_id:body) prints 1 row then refuses.
    phone.refuse_provider_after_queries(uri, 1, 1);

    let err = read_table(
        &server,
        phone.serial(),
        &Table {
            uri,
            where_id: "_id",
            numbers: &[],
            texts: &["body"],
        },
    )
    .unwrap_err();
    match err {
        Error::Refused(msg) => {
            assert_eq!(msg, "Android would not let Moota read this list");
            assert!(!msg.contains(secret));
        }
        other => panic!("expected Refused, got {other:?}"),
    }
}

#[test]
fn rejects_bad_uri_and_bad_column_without_sending_any_command() {
    let phone = FakePhone::start();
    let server = Server::new(phone.addr());

    assert!(matches!(
        read_table(
            &server,
            phone.serial(),
            &Table {
                uri: "http://not-content",
                where_id: "_id",
                numbers: &[],
                texts: &[],
            },
        ),
        Err(Error::Refused(_))
    ));
    assert!(matches!(
        read_table(
            &server,
            phone.serial(),
            &Table {
                uri: "content://sms",
                where_id: "_id",
                numbers: &["bad-col"],
                texts: &[],
            },
        ),
        Err(Error::Refused(_))
    ));
    assert!(matches!(
        read_table(
            &server,
            phone.serial(),
            &Table {
                uri: "content://sms",
                where_id: "_id",
                numbers: &[],
                texts: &["a:b"],
            },
        ),
        Err(Error::Refused(_))
    ));
    assert!(matches!(
        read_item(&server, phone.serial(), "content://bad uri"),
        Err(Error::Refused(_))
    ));
    assert!(phone.query_log().is_empty());
}

#[test]
fn read_item_covers_success_empty_corrupt_once_always_refused_and_cut() {
    let phone = FakePhone::start();
    let server = Server::new(phone.addr());

    phone.put_item("content://mms/part/1", b"image-bytes");
    assert_eq!(
        read_item(&server, phone.serial(), "content://mms/part/1").unwrap(),
        b"image-bytes"
    );

    phone.put_item("content://mms/part/empty", b"");
    assert_eq!(
        read_item(&server, phone.serial(), "content://mms/part/empty").unwrap(),
        b""
    );

    phone.put_item("content://mms/part/once", b"good-data");
    phone.corrupt_item_once("content://mms/part/once");
    assert_eq!(
        read_item(&server, phone.serial(), "content://mms/part/once").unwrap(),
        b"good-data"
    );

    phone.put_item("content://mms/part/always", b"good-data");
    phone.corrupt_item_always("content://mms/part/always");
    let err = read_item(&server, phone.serial(), "content://mms/part/always").unwrap_err();
    match err {
        Error::Refused(msg) => {
            assert_eq!(
                msg,
                "this attachment kept changing while it was being copied"
            );
        }
        other => panic!("expected Refused, got {other:?}"),
    }

    phone.put_item("content://mms/part/refused", b"SECRET_ITEM_BYTES");
    phone.refuse_provider("content://mms/part/refused");
    let err = read_item(&server, phone.serial(), "content://mms/part/refused").unwrap_err();
    match err {
        Error::Refused(msg) => {
            assert_eq!(msg, "Android would not let Moota read this attachment");
            assert!(!msg.contains("SECRET_ITEM_BYTES"));
        }
        other => panic!("expected Refused, got {other:?}"),
    }

    phone.put_item("content://mms/part/cut", b"0123456789abcdef");
    phone.set_cut_query("content://mms/part/cut", true);
    let err = read_item(&server, phone.serial(), "content://mms/part/cut").unwrap_err();
    assert!(matches!(err, Error::Lost(_)));
}

#[test]
fn reads_calendar_attendees_with_qualified_where_id_and_refuses_plain_id() {
    let phone = FakePhone::start();
    let uri = "content://com.android.calendar/attendees";
    phone.put_row(
        uri,
        &[
            ("_id", Value::Int(1)),
            ("event_id", Value::Int(10)),
            (
                "attendeeName",
                Value::Text("Ada\nRow: 1 _id=2, attendeeName=fake".into()),
            ),
        ],
    );
    phone.put_row(
        uri,
        &[
            ("_id", Value::Int(2)),
            ("event_id", Value::Int(10)),
            ("attendeeName", Value::Null),
        ],
    );
    phone.put_row(
        uri,
        &[
            ("_id", Value::Int(3)),
            ("event_id", Value::Int(10)),
            ("attendeeName", Value::Text("NULL".into())),
        ],
    );

    let server = Server::new(phone.addr());
    let err = read_table(
        &server,
        phone.serial(),
        &Table {
            uri,
            where_id: "_id",
            numbers: &["event_id"],
            texts: &["attendeeName"],
        },
    )
    .unwrap_err();
    assert!(
        matches!(err, Error::Refused(msg) if msg == "Android would not let Moota read this list")
    );

    let rows = read_table(
        &server,
        phone.serial(),
        &Table {
            uri,
            where_id: "Attendees._id",
            numbers: &["event_id"],
            texts: &["attendeeName"],
        },
    )
    .unwrap();
    assert_eq!(
        rows,
        vec![
            Row {
                id: 1,
                numbers: vec![Some(10)],
                texts: vec![Some("Ada\nRow: 1 _id=2, attendeeName=fake".into())],
            },
            Row {
                id: 2,
                numbers: vec![Some(10)],
                texts: vec![None],
            },
            Row {
                id: 3,
                numbers: vec![Some(10)],
                texts: vec![Some("NULL".into())],
            },
        ]
    );
}
