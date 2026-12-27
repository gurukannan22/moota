use fake_phone::{FakePhone, TableChange, Value};
use moota_engine::adb::{Error, Server};
use moota_engine::personal::contacts::{
    read_contacts, read_photo, AddressKind, Contact, Detail, EmailKind, EventKind, ImProtocol,
    Name, PhoneKind, Photo,
};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

const CONTACTS_URI: &str = "content://com.android.contacts/contacts";
const DATA_URI: &str = "content://com.android.contacts/data";
const GROUPS_URI: &str = "content://com.android.contacts/groups";
const REFUSED_LIST: &str = "Android would not let Moota read this list";
const REFUSED_ITEM: &str = "Android would not let Moota read this attachment";
const EMPTY_PHOTO: &str = "the contact picture was empty";
const KEPT_CHANGING: &str = "this list kept changing on the phone while it was being read";
const MISSING_CONTACTS: &str =
    "Some contacts were missing from the phone's main contact list, so their star and picture could not be saved";

fn opt_text(value: Option<&str>) -> Value {
    value.map(|s| Value::Text(s.into())).unwrap_or(Value::Null)
}

fn opt_int(value: Option<i64>) -> Value {
    value.map(Value::Int).unwrap_or(Value::Null)
}

/// Builds `data1..data10` from 1-based `(column, value)` pairs.
fn cols<'a>(values: &[(usize, &'a str)]) -> [Option<&'a str>; 10] {
    let mut out = [None; 10];
    for &(col, val) in values {
        assert!((1..=10).contains(&col), "data column out of range: {col}");
        out[col - 1] = Some(val);
    }
    out
}

fn contact_row(
    phone: &FakePhone,
    id: i64,
    display_name: Option<&str>,
    starred: i64,
    photo_id: Option<i64>,
    photo_file_id: Option<i64>,
) {
    phone.put_row(
        CONTACTS_URI,
        &[
            ("_id", Value::Int(id)),
            ("starred", Value::Int(starred)),
            ("photo_id", opt_int(photo_id)),
            ("photo_file_id", opt_int(photo_file_id)),
            ("display_name", opt_text(display_name)),
        ],
    );
}

struct DataRow<'a> {
    id: i64,
    contact_id: Option<i64>,
    raw_contact_id: i64,
    name_raw_contact_id: i64,
    is_primary: i64,
    is_super_primary: i64,
    mimetype: &'a str,
    d: [Option<&'a str>; 10],
}

impl Default for DataRow<'_> {
    fn default() -> Self {
        Self {
            id: 1,
            contact_id: Some(1),
            raw_contact_id: 1,
            name_raw_contact_id: 1,
            is_primary: 0,
            is_super_primary: 0,
            mimetype: "vnd.android.cursor.item/note",
            d: [None; 10],
        }
    }
}

fn data_row(phone: &FakePhone, r: DataRow<'_>) {
    let mut row = vec![
        ("_id", Value::Int(r.id)),
        ("contact_id", opt_int(r.contact_id)),
        ("raw_contact_id", Value::Int(r.raw_contact_id)),
        ("name_raw_contact_id", Value::Int(r.name_raw_contact_id)),
        ("is_primary", Value::Int(r.is_primary)),
        ("is_super_primary", Value::Int(r.is_super_primary)),
        ("mimetype", Value::Text(r.mimetype.into())),
    ];
    let names = [
        "data1", "data2", "data3", "data4", "data5", "data6", "data7", "data8", "data9", "data10",
    ];
    for (name, val) in names.into_iter().zip(r.d) {
        row.push((name, opt_text(val)));
    }
    phone.put_row(DATA_URI, &row);
}

fn non_null_data_columns(id: i64, contact_id: i64, note: &str) -> Vec<(String, Value)> {
    let mut row = vec![
        ("_id".into(), Value::Int(id)),
        ("contact_id".into(), Value::Int(contact_id)),
        ("raw_contact_id".into(), Value::Int(contact_id)),
        ("name_raw_contact_id".into(), Value::Int(contact_id)),
        ("is_primary".into(), Value::Int(0)),
        ("is_super_primary".into(), Value::Int(0)),
        (
            "mimetype".into(),
            Value::Text("vnd.android.cursor.item/note".into()),
        ),
        ("data1".into(), Value::Text(note.into())),
    ];
    for idx in 2..=10 {
        row.push((format!("data{idx}"), Value::Text(String::new())));
    }
    row
}

fn group_row(phone: &FakePhone, id: i64, deleted: i64, title: Option<&str>) {
    phone.put_row(
        GROUPS_URI,
        &[
            ("_id", Value::Int(id)),
            ("deleted", Value::Int(deleted)),
            ("title", opt_text(title)),
        ],
    );
}

/// Builds a phone whose contacts, data, and groups tables are all valid so a
/// refusal test only fails for the single table it refuses.
fn valid_phone() -> FakePhone {
    let phone = FakePhone::start();
    contact_row(&phone, 1, Some("SECRET_NAME"), 0, None, None);
    data_row(
        &phone,
        DataRow {
            id: 1,
            mimetype: "vnd.android.cursor.item/phone_v2",
            d: cols(&[(1, "+10000000099"), (2, "2")]),
            ..Default::default()
        },
    );
    group_row(&phone, 10, 0, Some("SECRET_GROUP"));
    phone
}

#[test]
fn reads_full_contact_every_detail_as_whole_value() {
    let phone = FakePhone::start();
    contact_row(&phone, 1, Some("Ada Lovelace"), 1, Some(50), Some(60));
    group_row(&phone, 10, 0, Some("Friends"));
    group_row(&phone, 11, 1, Some("Deleted"));
    group_row(&phone, 12, 0, None);

    data_row(
        &phone,
        DataRow {
            id: 1,
            mimetype: "vnd.android.cursor.item/name",
            d: cols(&[
                (1, "Ada Lovelace"),
                (2, "Ada"),
                (3, "Lovelace"),
                (4, "Dr."),
                (5, "Byron"),
                (6, "Jr."),
                (7, "Ay-da"),
                (8, "By"),
                (9, "Love"),
            ]),
            ..Default::default()
        },
    );
    data_row(
        &phone,
        DataRow {
            id: 2,
            mimetype: "vnd.android.cursor.item/phone_v2",
            d: cols(&[(1, "+10000000001"), (2, "1")]),
            ..Default::default()
        },
    );
    data_row(
        &phone,
        DataRow {
            id: 3,
            is_primary: 1,
            mimetype: "vnd.android.cursor.item/phone_v2",
            d: cols(&[(1, "+10000000002"), (2, "2")]),
            ..Default::default()
        },
    );
    data_row(
        &phone,
        DataRow {
            id: 4,
            is_super_primary: 1,
            mimetype: "vnd.android.cursor.item/email_v2",
            d: cols(&[(1, "ada@example.test"), (2, "2")]),
            ..Default::default()
        },
    );
    data_row(
        &phone,
        DataRow {
            id: 5,
            mimetype: "vnd.android.cursor.item/postal-address_v2",
            d: cols(&[
                (1, "10 Main St, Town"),
                (2, "1"),
                (4, "10 Main St"),
                (5, "PO 1"),
                (6, "Old Quarter"),
                (7, "Town"),
                (8, "State"),
                (9, "12345"),
                (10, "Country"),
            ]),
            ..Default::default()
        },
    );
    data_row(
        &phone,
        DataRow {
            id: 6,
            mimetype: "vnd.android.cursor.item/organization",
            d: cols(&[(1, "Analytical"), (4, "Engineer"), (5, "Math")]),
            ..Default::default()
        },
    );
    data_row(
        &phone,
        DataRow {
            id: 7,
            mimetype: "vnd.android.cursor.item/im",
            d: cols(&[(1, "ada_im"), (5, "3")]),
            ..Default::default()
        },
    );
    data_row(
        &phone,
        DataRow {
            id: 8,
            mimetype: "vnd.android.cursor.item/website",
            d: cols(&[(1, "https://example.test")]),
            ..Default::default()
        },
    );
    data_row(
        &phone,
        DataRow {
            id: 9,
            mimetype: "vnd.android.cursor.item/note",
            d: cols(&[(1, "line1\nRow: 9 _id=10, data1=fake")]),
            ..Default::default()
        },
    );
    data_row(
        &phone,
        DataRow {
            id: 10,
            mimetype: "vnd.android.cursor.item/nickname",
            d: cols(&[(1, "Countess")]),
            ..Default::default()
        },
    );
    data_row(
        &phone,
        DataRow {
            id: 11,
            mimetype: "vnd.android.cursor.item/sip_address",
            d: cols(&[(1, "sip:ada@example.test")]),
            ..Default::default()
        },
    );
    data_row(
        &phone,
        DataRow {
            id: 12,
            mimetype: "vnd.android.cursor.item/contact_event",
            d: cols(&[(1, "1815-12-10"), (2, "3")]),
            ..Default::default()
        },
    );
    data_row(
        &phone,
        DataRow {
            id: 13,
            mimetype: "vnd.android.cursor.item/relation",
            d: cols(&[(1, "Charles"), (2, "1")]),
            ..Default::default()
        },
    );
    data_row(
        &phone,
        DataRow {
            id: 14,
            mimetype: "vnd.android.cursor.item/group_membership",
            d: cols(&[(1, "10")]),
            ..Default::default()
        },
    );
    // Deleted group, private app mimetype, photo row, and deleted-contact row are skipped.
    data_row(
        &phone,
        DataRow {
            id: 15,
            mimetype: "vnd.android.cursor.item/group_membership",
            d: cols(&[(1, "11")]),
            ..Default::default()
        },
    );
    data_row(
        &phone,
        DataRow {
            id: 16,
            mimetype: "vnd.android.cursor.item/vnd.com.example.call",
            d: cols(&[(1, "private")]),
            ..Default::default()
        },
    );
    data_row(
        &phone,
        DataRow {
            id: 17,
            mimetype: "vnd.android.cursor.item/photo",
            ..Default::default()
        },
    );
    data_row(
        &phone,
        DataRow {
            id: 18,
            contact_id: None,
            mimetype: "vnd.android.cursor.item/note",
            d: cols(&[(1, "deleted")]),
            ..Default::default()
        },
    );

    let server = Server::new(phone.addr());
    let res = read_contacts(&server, phone.serial()).unwrap();
    assert!(res.problems.is_empty());
    assert!(phone
        .query_log()
        .iter()
        .all(|q| !String::from_utf8_lossy(q).contains("data15")));

    assert_eq!(
        res.items,
        vec![Contact {
            id: 1,
            display_name: Some("Ada Lovelace".into()),
            starred: true,
            photo: Some(Photo {
                data_id: 50,
                file_id: Some(60),
            }),
            details: vec![
                Detail::Phone {
                    number: "+10000000002".into(),
                    phone_kind: PhoneKind::Mobile,
                    label: None,
                    primary: true,
                },
                Detail::Email {
                    address: "ada@example.test".into(),
                    email_kind: EmailKind::Work,
                    label: None,
                    primary: true,
                },
                Detail::Name(Name {
                    display: Some("Ada Lovelace".into()),
                    given: Some("Ada".into()),
                    family: Some("Lovelace".into()),
                    prefix: Some("Dr.".into()),
                    middle: Some("Byron".into()),
                    suffix: Some("Jr.".into()),
                    phonetic_given: Some("Ay-da".into()),
                    phonetic_middle: Some("By".into()),
                    phonetic_family: Some("Love".into()),
                }),
                Detail::Phone {
                    number: "+10000000001".into(),
                    phone_kind: PhoneKind::Home,
                    label: None,
                    primary: false,
                },
                Detail::Address {
                    formatted: Some("10 Main St, Town".into()),
                    address_kind: AddressKind::Home,
                    label: None,
                    street: Some("10 Main St".into()),
                    po_box: Some("PO 1".into()),
                    neighborhood: Some("Old Quarter".into()),
                    city: Some("Town".into()),
                    region: Some("State".into()),
                    postcode: Some("12345".into()),
                    country: Some("Country".into()),
                },
                Detail::Organization {
                    company: Some("Analytical".into()),
                    title: Some("Engineer".into()),
                    department: Some("Math".into()),
                },
                Detail::Im {
                    handle: "ada_im".into(),
                    protocol: ImProtocol::Skype,
                    custom_protocol: None,
                },
                Detail::Website {
                    url: "https://example.test".into(),
                },
                Detail::Note {
                    text: "line1\nRow: 9 _id=10, data1=fake".into(),
                },
                Detail::Nickname {
                    name: "Countess".into(),
                },
                Detail::SipAddress {
                    address: "sip:ada@example.test".into(),
                },
                Detail::Event {
                    date: "1815-12-10".into(),
                    event_kind: EventKind::Birthday,
                    label: None,
                },
                Detail::Relation {
                    name: "Charles".into(),
                    relation_kind: Some(1),
                    label: None,
                },
                Detail::Group {
                    title: "Friends".into(),
                },
            ],
        }]
    );
}

#[test]
fn merges_two_accounts_prefers_matching_name_dedups_and_keeps_empty_contact() {
    let phone = FakePhone::start();
    contact_row(&phone, 1, Some("Preferred"), 0, None, None);
    contact_row(&phone, 2, None, 0, None, None);
    group_row(&phone, 99, 1, Some("Deleted"));

    data_row(
        &phone,
        DataRow {
            id: 1,
            raw_contact_id: 10,
            name_raw_contact_id: 20,
            mimetype: "vnd.android.cursor.item/name",
            d: cols(&[(1, "Fallback")]),
            ..Default::default()
        },
    );
    data_row(
        &phone,
        DataRow {
            id: 2,
            raw_contact_id: 20,
            name_raw_contact_id: 20,
            mimetype: "vnd.android.cursor.item/name",
            d: cols(&[(1, "Preferred")]),
            ..Default::default()
        },
    );
    data_row(
        &phone,
        DataRow {
            id: 3,
            mimetype: "vnd.android.cursor.item/phone_v2",
            d: cols(&[(1, "+10000000001"), (2, "2")]),
            ..Default::default()
        },
    );
    data_row(
        &phone,
        DataRow {
            id: 4,
            mimetype: "vnd.android.cursor.item/phone_v2",
            d: cols(&[(1, "+10000000001"), (2, "2")]),
            ..Default::default()
        },
    );

    let server = Server::new(phone.addr());
    let res = read_contacts(&server, phone.serial()).unwrap();
    assert!(res.problems.is_empty());
    assert_eq!(
        res.items,
        vec![
            Contact {
                id: 1,
                display_name: Some("Preferred".into()),
                starred: false,
                photo: None,
                details: vec![
                    Detail::Name(Name {
                        display: Some("Preferred".into()),
                        ..Default::default()
                    }),
                    Detail::Phone {
                        number: "+10000000001".into(),
                        phone_kind: PhoneKind::Mobile,
                        label: None,
                        primary: false,
                    },
                ],
            },
            Contact {
                id: 2,
                display_name: None,
                starred: false,
                photo: None,
                details: vec![],
            },
        ]
    );
}

#[test]
fn dedups_phone_ignoring_primary_in_both_orders() {
    for (first_primary, second_primary) in [(1, 0), (0, 1)] {
        let phone = FakePhone::start();
        contact_row(&phone, 1, Some("One"), 0, None, None);
        group_row(&phone, 99, 1, Some("Deleted"));
        data_row(
            &phone,
            DataRow {
                id: 1,
                raw_contact_id: 10,
                is_primary: first_primary,
                mimetype: "vnd.android.cursor.item/phone_v2",
                d: cols(&[(1, "+10000000001"), (2, "2")]),
                ..Default::default()
            },
        );
        data_row(
            &phone,
            DataRow {
                id: 2,
                raw_contact_id: 20,
                is_primary: second_primary,
                mimetype: "vnd.android.cursor.item/phone_v2",
                d: cols(&[(1, "+10000000001"), (2, "2")]),
                ..Default::default()
            },
        );

        let res = read_contacts(&Server::new(phone.addr()), phone.serial()).unwrap();
        assert!(res.problems.is_empty());
        assert_eq!(
            res.items[0].details,
            vec![Detail::Phone {
                number: "+10000000001".into(),
                phone_kind: PhoneKind::Mobile,
                label: None,
                primary: true,
            }]
        );
    }
}

#[test]
fn dedups_email_ignoring_primary_in_both_orders() {
    for (first_primary, second_primary) in [(1, 0), (0, 1)] {
        let phone = FakePhone::start();
        contact_row(&phone, 1, Some("One"), 0, None, None);
        group_row(&phone, 99, 1, Some("Deleted"));
        data_row(
            &phone,
            DataRow {
                id: 1,
                raw_contact_id: 10,
                is_primary: first_primary,
                mimetype: "vnd.android.cursor.item/email_v2",
                d: cols(&[(1, "ada@example.test"), (2, "2")]),
                ..Default::default()
            },
        );
        data_row(
            &phone,
            DataRow {
                id: 2,
                raw_contact_id: 20,
                is_primary: second_primary,
                mimetype: "vnd.android.cursor.item/email_v2",
                d: cols(&[(1, "ada@example.test"), (2, "2")]),
                ..Default::default()
            },
        );

        let res = read_contacts(&Server::new(phone.addr()), phone.serial()).unwrap();
        assert!(res.problems.is_empty());
        assert_eq!(
            res.items[0].details,
            vec![Detail::Email {
                address: "ada@example.test".into(),
                email_kind: EmailKind::Work,
                label: None,
                primary: true,
            }]
        );
    }
}

#[test]
fn keeps_same_phone_number_when_kind_or_label_differs() {
    let phone = FakePhone::start();
    contact_row(&phone, 1, Some("One"), 0, None, None);
    group_row(&phone, 99, 1, Some("Deleted"));
    data_row(
        &phone,
        DataRow {
            id: 1,
            mimetype: "vnd.android.cursor.item/phone_v2",
            d: cols(&[(1, "+10000000001"), (2, "1")]),
            ..Default::default()
        },
    );
    data_row(
        &phone,
        DataRow {
            id: 2,
            mimetype: "vnd.android.cursor.item/phone_v2",
            d: cols(&[(1, "+10000000001"), (2, "2")]),
            ..Default::default()
        },
    );
    data_row(
        &phone,
        DataRow {
            id: 3,
            mimetype: "vnd.android.cursor.item/phone_v2",
            d: cols(&[(1, "+10000000001"), (2, "0"), (3, "Desk")]),
            ..Default::default()
        },
    );
    data_row(
        &phone,
        DataRow {
            id: 4,
            mimetype: "vnd.android.cursor.item/phone_v2",
            d: cols(&[(1, "+10000000001"), (2, "0"), (3, "Lab")]),
            ..Default::default()
        },
    );

    let res = read_contacts(&Server::new(phone.addr()), phone.serial()).unwrap();
    assert!(res.problems.is_empty());
    assert_eq!(
        res.items[0].details,
        vec![
            Detail::Phone {
                number: "+10000000001".into(),
                phone_kind: PhoneKind::Home,
                label: None,
                primary: false,
            },
            Detail::Phone {
                number: "+10000000001".into(),
                phone_kind: PhoneKind::Mobile,
                label: None,
                primary: false,
            },
            Detail::Phone {
                number: "+10000000001".into(),
                phone_kind: PhoneKind::Custom,
                label: Some("Desk".into()),
                primary: false,
            },
            Detail::Phone {
                number: "+10000000001".into(),
                phone_kind: PhoneKind::Custom,
                label: Some("Lab".into()),
                primary: false,
            },
        ]
    );
}

#[test]
fn refuses_when_contacts_list_is_refused() {
    let phone = valid_phone();
    phone.refuse_provider(CONTACTS_URI);

    let err = read_contacts(&Server::new(phone.addr()), phone.serial()).unwrap_err();
    match err {
        Error::Refused(msg) => {
            assert_eq!(msg, REFUSED_LIST);
            assert!(!msg.contains("SECRET_NAME"));
        }
        other => panic!("expected Refused, got {other:?}"),
    }
    assert!(phone
        .query_log()
        .iter()
        .all(|q| !String::from_utf8_lossy(q).contains("content://com.android.contacts/data'")));
}

#[test]
fn refuses_when_data_list_is_refused() {
    let phone = valid_phone();
    phone.refuse_provider(DATA_URI);

    let err = read_contacts(&Server::new(phone.addr()), phone.serial()).unwrap_err();
    match err {
        Error::Refused(msg) => {
            assert_eq!(msg, REFUSED_LIST);
            assert!(!msg.contains("SECRET_NAME"));
            assert!(!msg.contains("+10000000099"));
        }
        other => panic!("expected Refused, got {other:?}"),
    }
}

#[test]
fn keeps_contacts_with_exact_problem_when_groups_list_is_refused() {
    let phone = valid_phone();
    phone.refuse_provider(GROUPS_URI);

    let res = read_contacts(&Server::new(phone.addr()), phone.serial()).unwrap();
    assert_eq!(res.items.len(), 1);
    assert_eq!(
        res.problems,
        vec![format!("Contact groups could not be read: {REFUSED_LIST}")]
    );
    assert!(!res.problems[0].contains("SECRET_NAME"));
    assert!(!res.problems[0].contains("+10000000099"));
    assert!(!res.problems[0].contains("SECRET_GROUP"));
}

#[test]
fn retries_when_contact_appears_on_second_read_without_problems() {
    let phone = FakePhone::start();
    contact_row(&phone, 1, Some("One"), 0, None, None);
    group_row(&phone, 99, 1, Some("Deleted"));
    data_row(
        &phone,
        DataRow {
            id: 1,
            contact_id: Some(2),
            mimetype: "vnd.android.cursor.item/note",
            d: cols(&[(1, "second")]),
            ..Default::default()
        },
    );
    // `read_table` on contacts sends 4 queries (_id, numbers, display_name, closing _id),
    // so adding contact 2 after query 4 lands strictly between contacts and data.
    phone.after_queries(
        CONTACTS_URI,
        4,
        TableChange::PutRow {
            columns: vec![
                ("_id".into(), Value::Int(2)),
                ("starred".into(), Value::Int(0)),
                ("photo_id".into(), Value::Null),
                ("photo_file_id".into(), Value::Null),
                ("display_name".into(), Value::Text("Two".into())),
            ],
        },
    );

    let res = read_contacts(&Server::new(phone.addr()), phone.serial()).unwrap();
    assert!(res.problems.is_empty());
    assert_eq!(res.items.len(), 2);
    assert_eq!(res.items[1].display_name.as_deref(), Some("Two"));
    assert_eq!(
        res.items[1].details,
        vec![Detail::Note {
            text: "second".into()
        }]
    );
}

#[test]
fn keeps_consistently_missing_contact_with_exact_problem() {
    let phone = FakePhone::start();
    contact_row(&phone, 1, Some("One"), 1, Some(10), Some(20));
    group_row(&phone, 99, 1, Some("Deleted"));
    data_row(
        &phone,
        DataRow {
            id: 1,
            contact_id: Some(1),
            mimetype: "vnd.android.cursor.item/note",
            d: cols(&[(1, "present")]),
            ..Default::default()
        },
    );
    data_row(
        &phone,
        DataRow {
            id: 2,
            contact_id: Some(77),
            mimetype: "vnd.android.cursor.item/note",
            d: cols(&[(1, "orphan")]),
            ..Default::default()
        },
    );

    let res = read_contacts(&Server::new(phone.addr()), phone.serial()).unwrap();
    assert_eq!(res.problems, vec![MISSING_CONTACTS]);
    assert_eq!(
        res.items,
        vec![
            Contact {
                id: 1,
                display_name: Some("One".into()),
                starred: true,
                photo: Some(Photo {
                    data_id: 10,
                    file_id: Some(20),
                }),
                details: vec![Detail::Note {
                    text: "present".into()
                }],
            },
            Contact {
                id: 77,
                display_name: None,
                starred: false,
                photo: None,
                details: vec![Detail::Note {
                    text: "orphan".into()
                }],
            },
        ]
    );
}

#[test]
fn refuses_when_missing_contact_ids_keep_changing() {
    let phone = FakePhone::start();
    contact_row(&phone, 1, Some("One"), 0, None, None);
    group_row(&phone, 99, 1, Some("Deleted"));
    // Every data1..data10 value is non-NULL so `read_table` fires no `IS NULL` queries.
    // For the data table it sends 14 queries per call:
    // 1 (_id) + 1 (5 numbers) + 11 (mimetype + data1..data10) + 1 (closing _id) = 14.
    phone.put_row(
        DATA_URI,
        &non_null_data_columns(1, 10, "m1")
            .iter()
            .map(|(k, v)| (k.as_str(), v.clone()))
            .collect::<Vec<_>>(),
    );
    phone.after_queries(
        DATA_URI,
        14,
        TableChange::PutRow {
            columns: non_null_data_columns(2, 20, "m2"),
        },
    );
    phone.after_queries(
        DATA_URI,
        28,
        TableChange::PutRow {
            columns: non_null_data_columns(3, 30, "m3"),
        },
    );

    let err = read_contacts(&Server::new(phone.addr()), phone.serial()).unwrap_err();
    match err {
        Error::Refused(msg) => assert_eq!(msg, KEPT_CHANGING),
        other => panic!("expected Refused, got {other:?}"),
    }
    let data_queries = phone
        .query_log()
        .iter()
        .filter(|q| String::from_utf8_lossy(q).contains("content://com.android.contacts/data'"))
        .count();
    assert_eq!(data_queries, 42);
}

#[test]
fn propagates_lost_when_contacts_query_is_cut() {
    let phone = valid_phone();
    phone.set_cut_query(CONTACTS_URI, true);

    assert!(matches!(
        read_contacts(&Server::new(phone.addr()), phone.serial()),
        Err(Error::Lost(_))
    ));
}

#[test]
fn propagates_stopped_immediately() {
    let phone = valid_phone();
    let stop = Arc::new(AtomicBool::new(true));

    assert!(matches!(
        read_contacts(&Server::new(phone.addr()).with_stop(stop), phone.serial()),
        Err(Error::Stopped)
    ));
}

#[test]
fn read_photo_prefers_large_and_falls_back_to_small_on_refusal() {
    let phone = FakePhone::start();
    let server = Server::new(phone.addr());
    let large = Photo {
        data_id: 10,
        file_id: Some(20),
    };
    phone.put_item("content://com.android.contacts/display_photo/20", b"BIG");
    phone.put_item("content://com.android.contacts/data/10", b"SMALL");
    assert_eq!(read_photo(&server, phone.serial(), &large).unwrap(), b"BIG");

    phone.refuse_provider("content://com.android.contacts/display_photo/20");
    assert_eq!(
        read_photo(&server, phone.serial(), &large).unwrap(),
        b"SMALL"
    );
}

#[test]
fn read_photo_refuses_with_exact_reason_when_both_refused() {
    let phone = FakePhone::start();
    let server = Server::new(phone.addr());
    let large = Photo {
        data_id: 10,
        file_id: Some(20),
    };
    phone.put_item("content://com.android.contacts/display_photo/20", b"BIG");
    phone.put_item("content://com.android.contacts/data/10", b"SMALL");
    phone.refuse_provider("content://com.android.contacts/display_photo/20");
    phone.refuse_provider("content://com.android.contacts/data/10");

    match read_photo(&server, phone.serial(), &large).unwrap_err() {
        Error::Refused(msg) => assert_eq!(msg, REFUSED_ITEM),
        other => panic!("expected Refused, got {other:?}"),
    }
}

#[test]
fn read_photo_refuses_with_exact_reason_when_empty() {
    let phone = FakePhone::start();
    let server = Server::new(phone.addr());
    let empty = Photo {
        data_id: 30,
        file_id: None,
    };
    phone.put_item("content://com.android.contacts/data/30", b"");

    match read_photo(&server, phone.serial(), &empty).unwrap_err() {
        Error::Refused(msg) => assert_eq!(msg, EMPTY_PHOTO),
        other => panic!("expected Refused, got {other:?}"),
    }
}

#[test]
fn read_photo_propagates_lost_without_falling_back_to_small() {
    let phone = FakePhone::start();
    let server = Server::new(phone.addr());
    let large = Photo {
        data_id: 10,
        file_id: Some(20),
    };
    phone.put_item(
        "content://com.android.contacts/display_photo/20",
        b"BIGPHOTO",
    );
    phone.put_item("content://com.android.contacts/data/10", b"SMALL");
    phone.set_cut_query("content://com.android.contacts/display_photo/20", true);

    assert!(matches!(
        read_photo(&server, phone.serial(), &large),
        Err(Error::Lost(_))
    ));
}
