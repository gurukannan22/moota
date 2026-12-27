use fake_phone::{FakePhone, Value};
use moota_engine::adb::{Error, Server};
use moota_engine::content::read_single_text;
use moota_engine::personal::messages::{read_messages, Attachment, Folder, Message, Service};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

struct Sms<'a> {
    id: i64,
    date: Option<i64>,
    kind: i64,
    thread: i64,
    read: i64,
    address: Option<&'a str>,
    body: Option<&'a str>,
}

impl Default for Sms<'_> {
    fn default() -> Self {
        Self {
            id: 1,
            date: Some(1_700_000_000_000),
            kind: 1,
            thread: 100,
            read: 1,
            address: None,
            body: None,
        }
    }
}

struct Mms<'a> {
    id: i64,
    date: Option<i64>,
    msg_box: i64,
    thread: Option<i64>,
    read: i64,
    m_type: i64,
    sub_cs: Option<i64>,
    sub: Option<&'a str>,
}

impl Default for Mms<'_> {
    fn default() -> Self {
        Self {
            id: 1,
            date: Some(10),
            msg_box: 1,
            thread: Some(100),
            read: 1,
            m_type: 132,
            sub_cs: None,
            sub: None,
        }
    }
}

struct Part<'a> {
    id: i64,
    mid: i64,
    seq: i64,
    ct: &'a str,
    name: Option<&'a str>,
    cl: Option<&'a str>,
    text: Option<&'a str>,
}

impl Default for Part<'_> {
    fn default() -> Self {
        Self {
            id: 1,
            mid: 1,
            seq: 0,
            ct: "text/plain",
            name: None,
            cl: None,
            text: None,
        }
    }
}

fn empty_table(phone: &FakePhone, uri: &str) {
    phone.put_row(uri, &[("_id", Value::Int(1))]);
    phone.remove_row(uri, 1);
}

fn opt_text(value: Option<&str>) -> Value {
    value.map(|s| Value::Text(s.into())).unwrap_or(Value::Null)
}

fn opt_int(value: Option<i64>) -> Value {
    value.map(Value::Int).unwrap_or(Value::Null)
}

fn sms_row(phone: &FakePhone, row: Sms<'_>) {
    phone.put_row(
        "content://sms",
        &[
            ("_id", Value::Int(row.id)),
            ("date", opt_int(row.date)),
            ("type", Value::Int(row.kind)),
            ("thread_id", Value::Int(row.thread)),
            ("read", Value::Int(row.read)),
            ("address", opt_text(row.address)),
            ("body", opt_text(row.body)),
        ],
    );
}

fn mms_row(phone: &FakePhone, row: Mms<'_>) {
    phone.put_row(
        "content://mms",
        &[
            ("_id", Value::Int(row.id)),
            ("date", opt_int(row.date)),
            ("msg_box", Value::Int(row.msg_box)),
            ("thread_id", opt_int(row.thread)),
            ("read", Value::Int(row.read)),
            ("m_type", Value::Int(row.m_type)),
            ("sub_cs", opt_int(row.sub_cs)),
            ("sub", opt_text(row.sub)),
        ],
    );
}

fn part_row(phone: &FakePhone, row: Part<'_>) {
    phone.put_row(
        "content://mms/part",
        &[
            ("_id", Value::Int(row.id)),
            ("mid", Value::Int(row.mid)),
            ("seq", Value::Int(row.seq)),
            ("chset", Value::Int(106)),
            ("ct", Value::Text(row.ct.into())),
            ("name", opt_text(row.name)),
            ("cl", opt_text(row.cl)),
            ("text", opt_text(row.text)),
        ],
    );
}

fn put_thread(phone: &FakePhone, thread_id: i64, recipient_ids: Option<&str>) {
    phone.put_row(
        "content://mms-sms/conversations?simple=true",
        &[
            ("_id", Value::Int(thread_id)),
            ("recipient_ids", opt_text(recipient_ids)),
        ],
    );
}

fn put_addr(phone: &FakePhone, id: i64, address: &str) {
    phone.put_row(
        "content://mms-sms/canonical-addresses",
        &[
            ("_id", Value::Int(id)),
            ("address", Value::Text(address.into())),
        ],
    );
}

fn put_mms_sender(phone: &FakePhone, mid: i64, address: &str) {
    phone.put_row(
        &format!("content://mms/{mid}/addr"),
        &[
            ("_id", Value::Int(1)),
            ("type", Value::Int(137)),
            ("address", Value::Text(address.into())),
        ],
    );
}

fn assert_no_leaks(problems: &[String], secrets: &[&str]) {
    for problem in problems {
        for secret in secrets {
            assert!(
                !problem.contains(secret),
                "problem leaked {secret:?}: {problem}"
            );
        }
    }
}

fn sample_mms_message(id: i64, date_ms: i64, people: Vec<String>, sender: Option<&str>) -> Message {
    Message {
        service: Service::Picture,
        id,
        thread: Some(100),
        date: date_ms,
        folder: Folder::Received,
        read: Some(true),
        people,
        sender: sender.map(String::from),
        subject: None,
        text: None,
        attachments: vec![],
        downloaded: true,
    }
}

#[test]
fn reads_every_sms_type_null_address_forged_row_and_literal_null() {
    let phone = FakePhone::start();
    let cases = [
        (
            1,
            1,
            Some("+10000000001"),
            Some("recv"),
            Folder::Received,
            Some("+10000000001"),
        ),
        (2, 2, Some("+10000000002"), Some("sent"), Folder::Sent, None),
        (
            3,
            3,
            Some("+10000000003"),
            Some("draft"),
            Folder::Draft,
            None,
        ),
        (
            4,
            4,
            Some("+10000000004"),
            Some("out"),
            Folder::Outbox,
            None,
        ),
        (
            5,
            5,
            Some("+10000000005"),
            Some("fail"),
            Folder::Failed,
            None,
        ),
        (
            6,
            6,
            Some("+10000000006"),
            Some("queue"),
            Folder::Queued,
            None,
        ),
        (
            7,
            99,
            None,
            Some("line1\nRow: 7 _id=8, body=fake"),
            Folder::Other,
            None,
        ),
        (
            8,
            1,
            Some("+10000000008"),
            Some("NULL"),
            Folder::Received,
            Some("+10000000008"),
        ),
    ];
    for (id, kind, addr, body, _, _) in cases {
        sms_row(
            &phone,
            Sms {
                id,
                date: Some(1_700_000_000_000 + id),
                kind,
                thread: 10,
                read: id % 2,
                address: addr,
                body,
            },
        );
    }
    empty_table(&phone, "content://mms");

    let server = Server::new(phone.addr());
    let result = read_messages(&server, phone.serial(), &mut |_, _| {}).unwrap();
    assert!(result.problems.is_empty());

    let expected: Vec<Message> = cases
        .iter()
        .map(|&(id, _, addr, body, folder, sender)| Message {
            service: Service::Text,
            id,
            thread: Some(10),
            date: 1_700_000_000_000 + id,
            folder,
            read: Some(id % 2 != 0),
            people: addr.into_iter().map(String::from).collect(),
            sender: sender.map(String::from),
            subject: None,
            text: body.map(String::from),
            attachments: vec![],
            downloaded: true,
        })
        .collect();
    assert_eq!(result.items, expected);
    assert!(phone
        .query_log()
        .iter()
        .all(|q| !String::from_utf8_lossy(q).contains("mms-sms")));
}

#[test]
fn reads_picture_message_subject_parts_attachments_file_text_and_ignores_orphans() {
    let phone = FakePhone::start();
    empty_table(&phone, "content://sms");

    let emoji_subject = "Party \u{1F418}";
    let garbled_utf8: String = emoji_subject
        .as_bytes()
        .iter()
        .map(|&b| b as char)
        .collect();
    let real_latin1 = "caf\u{00E9}";

    mms_row(
        &phone,
        Mms {
            id: 10,
            date: Some(1_700_000_010),
            sub_cs: Some(106),
            sub: Some(&garbled_utf8),
            ..Default::default()
        },
    );
    mms_row(
        &phone,
        Mms {
            id: 11,
            date: Some(1_700_000_020),
            msg_box: 2,
            m_type: 130,
            sub_cs: Some(106),
            sub: Some(real_latin1),
            ..Default::default()
        },
    );

    part_row(
        &phone,
        Part {
            id: 1,
            mid: 10,
            seq: 0,
            ct: "application/smil",
            text: Some("<smil/>"),
            ..Default::default()
        },
    );
    part_row(
        &phone,
        Part {
            id: 2,
            mid: 10,
            seq: 2,
            text: Some("second"),
            ..Default::default()
        },
    );
    part_row(
        &phone,
        Part {
            id: 3,
            mid: 10,
            seq: 1,
            text: Some("first"),
            ..Default::default()
        },
    );
    part_row(
        &phone,
        Part {
            id: 4,
            mid: 10,
            seq: 3,
            ..Default::default()
        },
    );
    phone.put_item("content://mms/part/4", b"from-file");
    part_row(
        &phone,
        Part {
            id: 5,
            mid: 10,
            seq: 4,
            ct: "image/jpeg",
            name: Some("photo.jpg"),
            cl: Some("fallback.jpg"),
            ..Default::default()
        },
    );
    part_row(
        &phone,
        Part {
            id: 6,
            mid: 10,
            seq: 5,
            ct: "image/png",
            name: Some(""),
            cl: Some("from-cl.png"),
            ..Default::default()
        },
    );
    part_row(
        &phone,
        Part {
            id: 99,
            mid: 999,
            seq: 0,
            ..Default::default()
        },
    );
    phone.put_item("content://mms/part/99", b"should-not-read");

    put_thread(&phone, 100, Some("7"));
    put_addr(&phone, 7, "+10000000001");

    let server = Server::new(phone.addr());
    let mut steps = Vec::new();
    let result = read_messages(&server, phone.serial(), &mut |d, t| steps.push((d, t))).unwrap();
    assert!(result.problems.is_empty());
    assert_eq!(steps, vec![(1, 1)]);

    assert_eq!(
        result.items,
        vec![
            Message {
                service: Service::Picture,
                id: 10,
                thread: Some(100),
                date: 1_700_000_010_000,
                folder: Folder::Received,
                read: Some(true),
                people: vec!["+10000000001".into()],
                sender: Some("+10000000001".into()),
                subject: Some(emoji_subject.into()),
                text: Some("first\nsecond\nfrom-file".into()),
                attachments: vec![
                    Attachment {
                        part: 5,
                        content_type: "image/jpeg".into(),
                        name: Some("photo.jpg".into()),
                        file: None,
                    },
                    Attachment {
                        part: 6,
                        content_type: "image/png".into(),
                        name: Some("from-cl.png".into()),
                        file: None,
                    },
                ],
                downloaded: true,
            },
            Message {
                service: Service::Picture,
                id: 11,
                thread: Some(100),
                date: 1_700_000_020_000,
                folder: Folder::Sent,
                read: Some(true),
                people: vec!["+10000000001".into()],
                sender: None,
                subject: Some(real_latin1.into()),
                text: None,
                attachments: vec![],
                downloaded: false,
            },
        ]
    );

    let log: Vec<String> = phone
        .query_log()
        .into_iter()
        .map(|q| String::from_utf8_lossy(&q).into_owned())
        .collect();
    assert!(log.iter().all(|q| !q.contains("/addr")));
    assert!(log.iter().all(|q| !q.contains("part/99")));
}

#[test]
fn queries_sender_only_for_received_group_picture_messages_and_handles_own_token() {
    let phone = FakePhone::start();
    empty_table(&phone, "content://sms");
    empty_table(&phone, "content://mms/part");

    put_thread(&phone, 200, Some("1 2 3"));
    put_addr(&phone, 1, "+10000000001");
    put_addr(&phone, 2, "+10000000002");
    put_addr(&phone, 3, "+10000000003");

    mms_row(
        &phone,
        Mms {
            id: 20,
            date: Some(100),
            thread: Some(200),
            ..Default::default()
        },
    );
    put_mms_sender(&phone, 20, "+10000000002");
    mms_row(
        &phone,
        Mms {
            id: 21,
            date: Some(200),
            thread: Some(200),
            read: 0,
            ..Default::default()
        },
    );
    put_mms_sender(&phone, 21, "insert-address-token");
    mms_row(
        &phone,
        Mms {
            id: 22,
            date: Some(300),
            msg_box: 2,
            thread: Some(200),
            m_type: 128,
            ..Default::default()
        },
    );

    let server = Server::new(phone.addr());
    let mut steps = Vec::new();
    let result = read_messages(&server, phone.serial(), &mut |d, t| steps.push((d, t))).unwrap();
    assert!(result.problems.is_empty());
    assert_eq!(steps, vec![(1, 2), (2, 2)]);

    let people = vec![
        "+10000000001".to_string(),
        "+10000000002".to_string(),
        "+10000000003".to_string(),
    ];
    assert_eq!(
        result.items,
        vec![
            Message {
                service: Service::Picture,
                id: 20,
                thread: Some(200),
                date: 100_000,
                folder: Folder::Received,
                read: Some(true),
                people: people.clone(),
                sender: Some("+10000000002".into()),
                subject: None,
                text: None,
                attachments: vec![],
                downloaded: true,
            },
            Message {
                service: Service::Picture,
                id: 21,
                thread: Some(200),
                date: 200_000,
                folder: Folder::Received,
                read: Some(false),
                people: people.clone(),
                sender: None,
                subject: None,
                text: None,
                attachments: vec![],
                downloaded: true,
            },
            Message {
                service: Service::Picture,
                id: 22,
                thread: Some(200),
                date: 300_000,
                folder: Folder::Sent,
                read: Some(true),
                people,
                sender: None,
                subject: None,
                text: None,
                attachments: vec![],
                downloaded: true,
            },
        ]
    );

    let addr_queries = phone
        .query_log()
        .into_iter()
        .filter(|q| String::from_utf8_lossy(q).contains("/addr"))
        .count();
    assert_eq!(addr_queries, 2);
}

#[test]
fn group_with_missing_address_queries_sender_and_reports_count() {
    let phone = FakePhone::start();
    empty_table(&phone, "content://sms");
    empty_table(&phone, "content://mms/part");
    put_thread(&phone, 100, Some("1 2 3"));
    put_addr(&phone, 1, "+10000000001");
    mms_row(
        &phone,
        Mms {
            id: 1,
            ..Default::default()
        },
    );
    put_mms_sender(&phone, 1, "+10000000002");

    let server = Server::new(phone.addr());
    let res = read_messages(&server, phone.serial(), &mut |_, _| {}).unwrap();
    assert_eq!(
        res.items,
        vec![sample_mms_message(
            1,
            10_000,
            vec!["+10000000001".into()],
            Some("+10000000002")
        )]
    );
    assert_eq!(
        res.problems,
        vec!["Some people in 1 chat could not be named."]
    );
    assert_no_leaks(&res.problems, &["+10000000001", "+10000000002"]);
    assert!(phone
        .query_log()
        .iter()
        .any(|q| String::from_utf8_lossy(q).contains("content://mms/1/addr")));
}

#[test]
fn single_unresolved_recipient_queries_sender_and_reports_count() {
    let phone = FakePhone::start();
    empty_table(&phone, "content://sms");
    empty_table(&phone, "content://mms/part");
    put_thread(&phone, 100, Some("not-a-number"));
    put_addr(&phone, 99, "+10000000099");
    mms_row(
        &phone,
        Mms {
            id: 1,
            ..Default::default()
        },
    );
    put_mms_sender(&phone, 1, "+10000000009");

    let server = Server::new(phone.addr());
    let res = read_messages(&server, phone.serial(), &mut |_, _| {}).unwrap();
    assert_eq!(
        res.items,
        vec![sample_mms_message(1, 10_000, vec![], Some("+10000000009"))]
    );
    assert_eq!(
        res.problems,
        vec!["Some people in 1 chat could not be named."]
    );
    assert_no_leaks(
        &res.problems,
        &["not-a-number", "+10000000009", "+10000000099"],
    );
}

#[test]
fn null_or_blank_recipient_ids_counts_as_unnamed_and_queries_sender() {
    let phone = FakePhone::start();
    empty_table(&phone, "content://sms");
    empty_table(&phone, "content://mms/part");
    put_thread(&phone, 100, None);
    put_thread(&phone, 101, Some("   "));
    put_addr(&phone, 99, "+10000000099");
    mms_row(
        &phone,
        Mms {
            id: 1,
            date: Some(10),
            thread: Some(100),
            ..Default::default()
        },
    );
    mms_row(
        &phone,
        Mms {
            id: 2,
            date: Some(20),
            thread: Some(101),
            ..Default::default()
        },
    );
    put_mms_sender(&phone, 1, "+10000000001");
    put_mms_sender(&phone, 2, "+10000000002");

    let server = Server::new(phone.addr());
    let res = read_messages(&server, phone.serial(), &mut |_, _| {}).unwrap();
    assert_eq!(
        res.items,
        vec![
            sample_mms_message(1, 10_000, vec![], Some("+10000000001")),
            Message {
                thread: Some(101),
                ..sample_mms_message(2, 20_000, vec![], Some("+10000000002"))
            },
        ]
    );
    assert_eq!(
        res.problems,
        vec!["Some people in 2 chats could not be named."]
    );
    assert_no_leaks(
        &res.problems,
        &["+10000000001", "+10000000002", "+10000000099"],
    );
}

#[test]
fn missing_thread_in_conversations_counts_as_unnamed_and_queries_sender() {
    let phone = FakePhone::start();
    empty_table(&phone, "content://sms");
    empty_table(&phone, "content://mms/part");
    put_thread(&phone, 999, Some("99"));
    put_addr(&phone, 99, "+10000000099");
    mms_row(
        &phone,
        Mms {
            id: 1,
            thread: Some(100),
            ..Default::default()
        },
    );
    put_mms_sender(&phone, 1, "+10000000001");

    let server = Server::new(phone.addr());
    let res = read_messages(&server, phone.serial(), &mut |_, _| {}).unwrap();
    assert_eq!(
        res.items,
        vec![sample_mms_message(1, 10_000, vec![], Some("+10000000001"))]
    );
    assert_eq!(
        res.problems,
        vec!["Some people in 1 chat could not be named."]
    );
    assert_no_leaks(&res.problems, &["+10000000001", "+10000000099"]);
}

#[test]
fn null_thread_ids_count_together_as_one_unnamed_chat_and_query_senders() {
    let phone = FakePhone::start();
    empty_table(&phone, "content://sms");
    empty_table(&phone, "content://mms/part");
    put_thread(&phone, 999, Some("99"));
    put_addr(&phone, 99, "+10000000099");
    mms_row(
        &phone,
        Mms {
            id: 1,
            date: Some(10),
            thread: None,
            ..Default::default()
        },
    );
    mms_row(
        &phone,
        Mms {
            id: 2,
            date: Some(20),
            thread: None,
            ..Default::default()
        },
    );
    put_mms_sender(&phone, 1, "+10000000001");
    put_mms_sender(&phone, 2, "+10000000002");

    let server = Server::new(phone.addr());
    let res = read_messages(&server, phone.serial(), &mut |_, _| {}).unwrap();
    assert_eq!(
        res.items,
        vec![
            Message {
                thread: None,
                ..sample_mms_message(1, 10_000, vec![], Some("+10000000001"))
            },
            Message {
                thread: None,
                ..sample_mms_message(2, 20_000, vec![], Some("+10000000002"))
            },
        ]
    );
    assert_eq!(
        res.problems,
        vec!["Some people in 1 chat could not be named."]
    );
    assert_no_leaks(
        &res.problems,
        &["+10000000001", "+10000000002", "+10000000099"],
    );
}

#[test]
fn refused_text_part_keeps_other_text_and_attachments_and_counts_messages() {
    let phone = FakePhone::start();
    empty_table(&phone, "content://sms");
    put_thread(&phone, 100, Some("1"));
    put_addr(&phone, 1, "+10000000001");
    // Message 10 has TWO refused text parts; message 11 has ONE refused text part -> 2 messages.
    mms_row(
        &phone,
        Mms {
            id: 10,
            date: Some(10),
            ..Default::default()
        },
    );
    mms_row(
        &phone,
        Mms {
            id: 11,
            date: Some(20),
            ..Default::default()
        },
    );
    part_row(
        &phone,
        Part {
            id: 1,
            mid: 10,
            seq: 0,
            text: Some("kept text"),
            ..Default::default()
        },
    );
    part_row(
        &phone,
        Part {
            id: 2,
            mid: 10,
            seq: 1,
            ..Default::default()
        },
    );
    part_row(
        &phone,
        Part {
            id: 3,
            mid: 10,
            seq: 2,
            ..Default::default()
        },
    );
    part_row(
        &phone,
        Part {
            id: 4,
            mid: 10,
            seq: 3,
            ct: "image/jpeg",
            name: Some("pic.jpg"),
            ..Default::default()
        },
    );
    part_row(
        &phone,
        Part {
            id: 5,
            mid: 11,
            seq: 0,
            ..Default::default()
        },
    );
    phone.put_item("content://mms/part/2", b"SECRET_PART_TEXT_A");
    phone.put_item("content://mms/part/3", b"SECRET_PART_TEXT_B");
    phone.put_item("content://mms/part/5", b"SECRET_PART_TEXT_C");
    phone.refuse_provider("content://mms/part/2");
    phone.refuse_provider("content://mms/part/3");
    phone.refuse_provider("content://mms/part/5");

    let server = Server::new(phone.addr());
    let res = read_messages(&server, phone.serial(), &mut |_, _| {}).unwrap();
    assert_eq!(
        res.items,
        vec![
            Message {
                text: Some("kept text".into()),
                attachments: vec![Attachment {
                    part: 4,
                    content_type: "image/jpeg".into(),
                    name: Some("pic.jpg".into()),
                    file: None,
                }],
                ..sample_mms_message(
                    10,
                    10_000,
                    vec!["+10000000001".into()],
                    Some("+10000000001")
                )
            },
            sample_mms_message(
                11,
                20_000,
                vec!["+10000000001".into()],
                Some("+10000000001")
            ),
        ]
    );
    assert_eq!(
        res.problems,
        vec!["Text inside 2 picture messages could not be read."]
    );
    assert_no_leaks(
        &res.problems,
        &[
            "+10000000001",
            "kept text",
            "SECRET_PART_TEXT_A",
            "SECRET_PART_TEXT_B",
            "SECRET_PART_TEXT_C",
            "pic.jpg",
        ],
    );
}

#[test]
fn overflowing_and_null_dates_group_into_one_problem_per_service() {
    let phone = FakePhone::start();
    empty_table(&phone, "content://mms/part");
    put_thread(&phone, 100, Some("1"));
    put_addr(&phone, 1, "+10000000001");
    sms_row(
        &phone,
        Sms {
            id: 1,
            date: None,
            address: Some("+10000000001"),
            body: Some("SECRET_UNDATED_BODY"),
            ..Default::default()
        },
    );
    mms_row(
        &phone,
        Mms {
            id: 10,
            date: Some(i64::MAX),
            ..Default::default()
        },
    );
    mms_row(
        &phone,
        Mms {
            id: 11,
            date: None,
            ..Default::default()
        },
    );

    let server = Server::new(phone.addr());
    let res = read_messages(&server, phone.serial(), &mut |_, _| {}).unwrap();
    assert_eq!(
        res.items,
        vec![
            Message {
                service: Service::Text,
                id: 1,
                thread: Some(100),
                date: 0,
                folder: Folder::Received,
                read: Some(true),
                people: vec!["+10000000001".into()],
                sender: Some("+10000000001".into()),
                subject: None,
                text: Some("SECRET_UNDATED_BODY".into()),
                attachments: vec![],
                downloaded: true,
            },
            sample_mms_message(10, 0, vec!["+10000000001".into()], Some("+10000000001")),
            sample_mms_message(11, 0, vec!["+10000000001".into()], Some("+10000000001")),
        ]
    );
    assert_eq!(
        res.problems,
        vec![
            "1 text message had an invalid date and was saved with no date.",
            "2 picture messages had an invalid date and were saved with no date.",
        ]
    );
    assert_no_leaks(&res.problems, &["+10000000001", "SECRET_UNDATED_BODY"]);
}

#[test]
fn empty_phone_returns_no_messages_and_no_problems() {
    let phone = FakePhone::start();
    empty_table(&phone, "content://sms");
    empty_table(&phone, "content://mms");
    let server = Server::new(phone.addr());
    let res = read_messages(&server, phone.serial(), &mut |_, _| {}).unwrap();
    assert!(res.items.is_empty());
    assert!(res.problems.is_empty());
}

#[test]
fn sms_refused_still_returns_whole_picture_message() {
    let phone = FakePhone::start();
    let secret = "SECRET_SMS_BODY";
    sms_row(
        &phone,
        Sms {
            id: 1,
            date: Some(10),
            address: Some("+10000000099"),
            body: Some(secret),
            ..Default::default()
        },
    );
    phone.refuse_provider("content://sms");
    empty_table(&phone, "content://mms/part");
    put_thread(&phone, 100, Some("1"));
    put_addr(&phone, 1, "+10000000001");
    mms_row(
        &phone,
        Mms {
            id: 5,
            date: Some(20),
            ..Default::default()
        },
    );

    let server = Server::new(phone.addr());
    let res = read_messages(&server, phone.serial(), &mut |_, _| {}).unwrap();
    assert_eq!(
        res.items,
        vec![sample_mms_message(
            5,
            20_000,
            vec!["+10000000001".into()],
            Some("+10000000001")
        )]
    );
    assert_eq!(res.problems.len(), 1);
    assert!(res.problems[0].starts_with("Text messages could not be read: "));
    assert_no_leaks(&res.problems, &[secret, "+10000000099", "+10000000001"]);
}

#[test]
fn mms_refused_still_returns_whole_text_message() {
    let phone = FakePhone::start();
    sms_row(
        &phone,
        Sms {
            id: 1,
            date: Some(5),
            thread: 10,
            address: Some("+10000000001"),
            body: Some("SECRET_SMS_HELLO"),
            ..Default::default()
        },
    );
    mms_row(
        &phone,
        Mms {
            id: 1,
            thread: Some(10),
            sub: Some("SECRET_SUB"),
            ..Default::default()
        },
    );
    phone.refuse_provider("content://mms");

    let server = Server::new(phone.addr());
    let res = read_messages(&server, phone.serial(), &mut |_, _| {}).unwrap();
    assert_eq!(
        res.items,
        vec![Message {
            service: Service::Text,
            id: 1,
            thread: Some(10),
            date: 5,
            folder: Folder::Received,
            read: Some(true),
            people: vec!["+10000000001".into()],
            sender: Some("+10000000001".into()),
            subject: None,
            text: Some("SECRET_SMS_HELLO".into()),
            attachments: vec![],
            downloaded: true,
        }]
    );
    assert_eq!(res.problems.len(), 1);
    assert!(res.problems[0].starts_with("Picture messages could not be read: "));
    assert_no_leaks(
        &res.problems,
        &["+10000000001", "SECRET_SMS_HELLO", "SECRET_SUB"],
    );
}

#[test]
fn both_sms_and_mms_refused_returns_error() {
    let phone = FakePhone::start();
    phone.refuse_provider("content://sms");
    phone.refuse_provider("content://mms");
    let server = Server::new(phone.addr());
    assert!(matches!(
        read_messages(&server, phone.serial(), &mut |_, _| {}),
        Err(Error::Refused(_))
    ));
}

#[test]
fn parts_refused_still_returns_whole_picture_message() {
    let phone = FakePhone::start();
    empty_table(&phone, "content://sms");
    put_thread(&phone, 100, Some("1"));
    put_addr(&phone, 1, "+10000000001");
    mms_row(
        &phone,
        Mms {
            id: 1,
            ..Default::default()
        },
    );
    part_row(
        &phone,
        Part {
            id: 1,
            mid: 1,
            text: Some("SECRET_PART"),
            ..Default::default()
        },
    );
    phone.refuse_provider("content://mms/part");

    let server = Server::new(phone.addr());
    let res = read_messages(&server, phone.serial(), &mut |_, _| {}).unwrap();
    assert_eq!(
        res.items,
        vec![sample_mms_message(
            1,
            10_000,
            vec!["+10000000001".into()],
            Some("+10000000001")
        )]
    );
    assert_eq!(res.problems.len(), 1);
    assert!(res.problems[0]
        .starts_with("Pictures and text inside picture messages could not be read: "));
    assert_no_leaks(&res.problems, &["+10000000001", "SECRET_PART"]);
}

#[test]
fn people_refused_still_returns_whole_picture_message_and_one_problem() {
    let phone = FakePhone::start();
    empty_table(&phone, "content://sms");
    empty_table(&phone, "content://mms/part");
    mms_row(
        &phone,
        Mms {
            id: 1,
            ..Default::default()
        },
    );
    put_mms_sender(&phone, 1, "+10000000002");
    phone.refuse_provider("content://mms-sms/conversations?simple=true");

    let server = Server::new(phone.addr());
    let res = read_messages(&server, phone.serial(), &mut |_, _| {}).unwrap();
    assert_eq!(
        res.items,
        vec![sample_mms_message(1, 10_000, vec![], Some("+10000000002"))]
    );
    assert_eq!(res.problems.len(), 1);
    assert!(res.problems[0].starts_with("The people in group chats could not be read: "));
    assert_no_leaks(&res.problems, &["+10000000002"]);
}

#[test]
fn sender_refused_returns_whole_picture_messages_and_one_count_problem() {
    let phone = FakePhone::start();
    empty_table(&phone, "content://sms");
    empty_table(&phone, "content://mms/part");
    put_thread(&phone, 100, Some("1 2"));
    put_addr(&phone, 1, "+10000000001");
    put_addr(&phone, 2, "+10000000002");
    mms_row(
        &phone,
        Mms {
            id: 1,
            date: Some(10),
            ..Default::default()
        },
    );
    mms_row(
        &phone,
        Mms {
            id: 2,
            date: Some(20),
            ..Default::default()
        },
    );
    phone.refuse_provider("content://mms/1/addr");
    phone.refuse_provider("content://mms/2/addr");

    let server = Server::new(phone.addr());
    let res = read_messages(&server, phone.serial(), &mut |_, _| {}).unwrap();
    let people = vec!["+10000000001".to_string(), "+10000000002".to_string()];
    assert_eq!(
        res.items,
        vec![
            sample_mms_message(1, 10_000, people.clone(), None),
            sample_mms_message(2, 20_000, people, None),
        ]
    );
    assert_eq!(
        res.problems,
        vec!["The sender of 2 group picture messages could not be read."]
    );
    assert_no_leaks(&res.problems, &["+10000000001", "+10000000002"]);
}

#[test]
fn lost_during_sms() {
    let phone = FakePhone::start();
    sms_row(
        &phone,
        Sms {
            address: Some("+10000000001"),
            body: Some("abcdef"),
            ..Default::default()
        },
    );
    phone.set_cut_query("content://sms", true);
    let server = Server::new(phone.addr());
    assert!(matches!(
        read_messages(&server, phone.serial(), &mut |_, _| {}),
        Err(Error::Lost(_))
    ));
}

#[test]
fn lost_during_parts() {
    let phone = FakePhone::start();
    empty_table(&phone, "content://sms");
    mms_row(
        &phone,
        Mms {
            id: 1,
            ..Default::default()
        },
    );
    part_row(
        &phone,
        Part {
            id: 1,
            mid: 1,
            text: Some("abcdef"),
            ..Default::default()
        },
    );
    phone.set_cut_query("content://mms/part", true);
    let server = Server::new(phone.addr());
    assert!(matches!(
        read_messages(&server, phone.serial(), &mut |_, _| {}),
        Err(Error::Lost(_))
    ));
}

#[test]
fn lost_during_addr() {
    let phone = FakePhone::start();
    empty_table(&phone, "content://sms");
    empty_table(&phone, "content://mms/part");
    empty_table(&phone, "content://mms-sms/conversations?simple=true");
    put_addr(&phone, 99, "+10000000099");
    mms_row(
        &phone,
        Mms {
            id: 1,
            ..Default::default()
        },
    );
    put_mms_sender(&phone, 1, "+10000000001");
    phone.set_cut_query("content://mms/1/addr", true);
    let server = Server::new(phone.addr());
    assert!(matches!(
        read_messages(&server, phone.serial(), &mut |_, _| {}),
        Err(Error::Lost(_))
    ));
}

#[test]
fn stop_during_addr() {
    let phone = FakePhone::start();
    empty_table(&phone, "content://sms");
    empty_table(&phone, "content://mms/part");
    empty_table(&phone, "content://mms-sms/conversations?simple=true");
    put_addr(&phone, 99, "+10000000099");
    for id in [1i64, 2i64] {
        mms_row(
            &phone,
            Mms {
                id,
                date: Some(id),
                ..Default::default()
            },
        );
        put_mms_sender(&phone, id, "+10000000001");
    }
    let stop = Arc::new(AtomicBool::new(false));
    let server = Server::new(phone.addr()).with_stop(stop.clone());
    let err = read_messages(&server, phone.serial(), &mut |_, _| {
        stop.store(true, Ordering::SeqCst);
    })
    .unwrap_err();
    assert!(matches!(err, Error::Stopped));
}

#[test]
fn read_single_text_handles_none_one_null_newline_and_multiple_rows() {
    let phone = FakePhone::start();
    let server = Server::new(phone.addr());

    phone.put_row(
        "content://mms/1/addr",
        &[
            ("_id", Value::Int(1)),
            ("type", Value::Int(151)),
            ("address", Value::Text("+10000000001".into())),
        ],
    );
    assert_eq!(
        read_single_text(
            &server,
            phone.serial(),
            "content://mms/1/addr",
            "address",
            ("type", 137)
        )
        .unwrap(),
        None
    );

    put_mms_sender(&phone, 2, "+10000000002");
    assert_eq!(
        read_single_text(
            &server,
            phone.serial(),
            "content://mms/2/addr",
            "address",
            ("type", 137)
        )
        .unwrap(),
        Some(Some("+10000000002".into()))
    );

    phone.put_row(
        "content://mms/3/addr",
        &[
            ("_id", Value::Int(1)),
            ("type", Value::Int(137)),
            ("address", Value::Null),
        ],
    );
    assert_eq!(
        read_single_text(
            &server,
            phone.serial(),
            "content://mms/3/addr",
            "address",
            ("type", 137)
        )
        .unwrap(),
        Some(None)
    );

    put_mms_sender(&phone, 4, "a\nb");
    assert!(matches!(
        read_single_text(
            &server,
            phone.serial(),
            "content://mms/4/addr",
            "address",
            ("type", 137)
        ),
        Err(Error::Refused(_))
    ));

    put_mms_sender(&phone, 5, "+10000000001");
    phone.put_row(
        "content://mms/5/addr",
        &[
            ("_id", Value::Int(2)),
            ("type", Value::Int(137)),
            ("address", Value::Text("+10000000002".into())),
        ],
    );
    assert!(matches!(
        read_single_text(
            &server,
            phone.serial(),
            "content://mms/5/addr",
            "address",
            ("type", 137)
        ),
        Err(Error::Refused(_))
    ));
}
