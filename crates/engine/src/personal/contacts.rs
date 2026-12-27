//! Reads contacts, details, group names, and photos through Android's `content` providers.

use crate::adb::{self, Error, Server};
use crate::content::{self, read_table, Row, Table};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};

const CONTACTS_URI: &str = "content://com.android.contacts/contacts";
const DATA_URI: &str = "content://com.android.contacts/data";
const GROUPS_URI: &str = "content://com.android.contacts/groups";
const DISPLAY_PHOTO_PREFIX: &str = "content://com.android.contacts/display_photo/";
const DATA_PHOTO_PREFIX: &str = "content://com.android.contacts/data/";
const MIME_PREFIX: &str = "vnd.android.cursor.item/";
const KEPT_CHANGING: &str = "this list kept changing on the phone while it was being read";
const MISSING_CONTACTS: &str =
    "Some contacts were missing from the phone's main contact list, so their star and picture could not be saved";
const EMPTY_PHOTO: &str = "the contact picture was empty";
const MAX_TRIES: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Photo {
    pub data_id: i64,
    pub file_id: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PhoneKind {
    Custom,
    Home,
    Mobile,
    Work,
    WorkFax,
    HomeFax,
    Pager,
    Other,
    Car,
    Main,
    OtherFax,
    WorkMobile,
    WorkPager,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EmailKind {
    Custom,
    Home,
    Work,
    Other,
    Mobile,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AddressKind {
    Custom,
    Home,
    Work,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EventKind {
    Custom,
    Anniversary,
    Other,
    Birthday,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ImProtocol {
    Custom,
    Aim,
    Msn,
    Yahoo,
    Skype,
    Qq,
    GoogleTalk,
    Icq,
    Jabber,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Name {
    pub display: Option<String>,
    pub given: Option<String>,
    pub family: Option<String>,
    pub prefix: Option<String>,
    pub middle: Option<String>,
    pub suffix: Option<String>,
    pub phonetic_given: Option<String>,
    pub phonetic_middle: Option<String>,
    pub phonetic_family: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Detail {
    Name(Name),
    Phone {
        number: String,
        phone_kind: PhoneKind,
        label: Option<String>,
        primary: bool,
    },
    Email {
        address: String,
        email_kind: EmailKind,
        label: Option<String>,
        primary: bool,
    },
    Address {
        formatted: Option<String>,
        address_kind: AddressKind,
        label: Option<String>,
        street: Option<String>,
        po_box: Option<String>,
        neighborhood: Option<String>,
        city: Option<String>,
        region: Option<String>,
        postcode: Option<String>,
        country: Option<String>,
    },
    Organization {
        company: Option<String>,
        title: Option<String>,
        department: Option<String>,
    },
    Im {
        handle: String,
        protocol: ImProtocol,
        custom_protocol: Option<String>,
    },
    Website {
        url: String,
    },
    Note {
        text: String,
    },
    Nickname {
        name: String,
    },
    SipAddress {
        address: String,
    },
    Event {
        date: String,
        event_kind: EventKind,
        label: Option<String>,
    },
    Relation {
        name: String,
        relation_kind: Option<i64>,
        label: Option<String>,
    },
    Group {
        title: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Contact {
    pub id: i64,
    pub display_name: Option<String>,
    pub starred: bool,
    pub photo: Option<Photo>,
    pub details: Vec<Detail>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Contacts {
    pub items: Vec<Contact>,
    pub problems: Vec<String>,
}

pub fn read_contacts(server: &Server, serial: &str) -> adb::Result<Contacts> {
    let (contact_rows, data_rows, has_missing_contacts) = read_contacts_and_data(server, serial)?;

    let mut problems = Vec::new();
    if has_missing_contacts {
        problems.push(MISSING_CONTACTS.to_string());
    }
    let groups = match read_groups(server, serial) {
        Ok(map) => map,
        Err(Error::Refused(reason)) => {
            problems.push(format!("Contact groups could not be read: {reason}"));
            HashMap::new()
        }
        Err(err) => return Err(err),
    };

    let mut data_by_contact: HashMap<i64, Vec<Row>> = HashMap::new();
    for row in data_rows {
        let Some(contact_id) = row.numbers.first().copied().flatten() else {
            // Rows with NULL contact_id belong to deleted contacts.
            continue;
        };
        data_by_contact.entry(contact_id).or_default().push(row);
    }

    let mut items = Vec::with_capacity(contact_rows.len());
    for row in contact_rows {
        let id = row.id;
        let starred = row.numbers.first().copied().flatten().unwrap_or(0) != 0;
        let photo_id = row.numbers.get(1).copied().flatten().filter(|&v| v > 0);
        let photo_file_id = row.numbers.get(2).copied().flatten().filter(|&v| v > 0);
        let photo = photo_id.map(|data_id| Photo {
            data_id,
            file_id: photo_file_id,
        });
        let display_name = non_empty(row.texts.first().cloned().flatten());
        let rows = data_by_contact.remove(&id).unwrap_or_default();
        let details = build_details(rows, &groups);
        items.push(Contact {
            id,
            display_name,
            starred,
            photo,
            details,
        });
    }

    // Build placeholder contacts for any data rows whose contact id stayed missing.
    for (id, rows) in data_by_contact {
        let details = build_details(rows, &groups);
        items.push(Contact {
            id,
            display_name: None,
            starred: false,
            photo: None,
            details,
        });
    }
    items.sort_by_key(|c| c.id);

    Ok(Contacts { items, problems })
}

fn read_contacts_and_data(
    server: &Server,
    serial: &str,
) -> adb::Result<(Vec<Row>, Vec<Row>, bool)> {
    let mut prev_missing: Option<BTreeSet<i64>> = None;
    for _attempt in 0..MAX_TRIES {
        server.check_stopped()?;
        let contact_rows = read_table(
            server,
            serial,
            &Table {
                uri: CONTACTS_URI,
                numbers: &["starred", "photo_id", "photo_file_id"],
                texts: &["display_name"],
            },
        )?;
        // Never request data15: it holds the raw picture blob and prints as "BLOB".
        let data_rows = read_table(
            server,
            serial,
            &Table {
                uri: DATA_URI,
                numbers: &[
                    "contact_id",
                    "raw_contact_id",
                    "name_raw_contact_id",
                    "is_primary",
                    "is_super_primary",
                ],
                texts: &[
                    "mimetype", "data1", "data2", "data3", "data4", "data5", "data6", "data7",
                    "data8", "data9", "data10",
                ],
            },
        )?;

        let known_ids: HashSet<i64> = contact_rows.iter().map(|r| r.id).collect();
        let missing: BTreeSet<i64> = data_rows
            .iter()
            .filter_map(|row| row.numbers.first().copied().flatten())
            .filter(|cid| !known_ids.contains(cid))
            .collect();
        if missing.is_empty() {
            return Ok((contact_rows, data_rows, false));
        }
        // If the exact same ids are missing on two reads in a row, treat them as orphans
        // rather than failing the whole backup for one odd row.
        if prev_missing.as_ref() == Some(&missing) {
            return Ok((contact_rows, data_rows, true));
        }
        prev_missing = Some(missing);
    }
    Err(Error::Refused(KEPT_CHANGING.to_string()))
}

fn read_groups(server: &Server, serial: &str) -> adb::Result<HashMap<i64, String>> {
    let rows = read_table(
        server,
        serial,
        &Table {
            uri: GROUPS_URI,
            numbers: &["deleted"],
            texts: &["title"],
        },
    )?;
    let mut map = HashMap::new();
    for row in rows {
        let deleted = row.numbers.first().copied().flatten().unwrap_or(0) != 0;
        if deleted {
            continue;
        }
        if let Some(title) = non_empty(row.texts.first().cloned().flatten()) {
            map.insert(row.id, title);
        }
    }
    Ok(map)
}

fn build_details(mut rows: Vec<Row>, groups: &HashMap<i64, String>) -> Vec<Detail> {
    rows.sort_by_key(|r| r.id);

    let mut chosen_name: Option<Name> = None;
    let mut chosen_name_matches = false;
    let mut details: Vec<Detail> = Vec::new();
    let mut name_insert_pos: Option<usize> = None;

    for row in rows {
        let raw_contact_id = row.numbers.get(1).copied().flatten();
        let name_raw_contact_id = row.numbers.get(2).copied().flatten();
        let primary = row.numbers.get(3).copied().flatten().unwrap_or(0) != 0
            || row.numbers.get(4).copied().flatten().unwrap_or(0) != 0;
        let mimetype = row.texts.first().and_then(|v| v.as_deref()).unwrap_or("");
        let Some(short_type) = mimetype.strip_prefix(MIME_PREFIX) else {
            // Other mimetypes belong to private third-party apps (for example,
            // "call with" buttons) and are intentionally left out.
            continue;
        };
        let d =
            |index: usize| -> Option<String> { non_empty(row.texts.get(index).cloned().flatten()) };

        let detail = match short_type {
            "name" => {
                let name = Name {
                    display: d(1),
                    given: d(2),
                    family: d(3),
                    prefix: d(4),
                    middle: d(5),
                    suffix: d(6),
                    phonetic_given: d(7),
                    phonetic_middle: d(8),
                    phonetic_family: d(9),
                };
                if name != Name::default() {
                    let matches_preferred =
                        raw_contact_id.is_some() && raw_contact_id == name_raw_contact_id;
                    if chosen_name.is_none() || (matches_preferred && !chosen_name_matches) {
                        chosen_name = Some(name);
                        chosen_name_matches = matches_preferred;
                        if name_insert_pos.is_none() {
                            name_insert_pos = Some(details.len());
                        }
                    }
                }
                continue;
            }
            "phone_v2" => d(1).map(|number| Detail::Phone {
                number,
                phone_kind: phone_kind(parse_opt_i64(d(2))),
                label: d(3),
                primary,
            }),
            "email_v2" => d(1).map(|address| Detail::Email {
                address,
                email_kind: email_kind(parse_opt_i64(d(2))),
                label: d(3),
                primary,
            }),
            "postal-address_v2" => {
                let formatted = d(1);
                let street = d(4);
                let po_box = d(5);
                let neighborhood = d(6);
                let city = d(7);
                let region = d(8);
                let postcode = d(9);
                let country = d(10);
                if formatted.is_none()
                    && street.is_none()
                    && po_box.is_none()
                    && neighborhood.is_none()
                    && city.is_none()
                    && region.is_none()
                    && postcode.is_none()
                    && country.is_none()
                {
                    None
                } else {
                    Some(Detail::Address {
                        formatted,
                        address_kind: address_kind(parse_opt_i64(d(2))),
                        label: d(3),
                        street,
                        po_box,
                        neighborhood,
                        city,
                        region,
                        postcode,
                        country,
                    })
                }
            }
            "organization" => {
                let company = d(1);
                let title = d(4);
                let department = d(5);
                if company.is_none() && title.is_none() && department.is_none() {
                    None
                } else {
                    Some(Detail::Organization {
                        company,
                        title,
                        department,
                    })
                }
            }
            "im" => d(1).map(|handle| Detail::Im {
                handle,
                protocol: im_protocol(parse_opt_i64(d(5))),
                custom_protocol: d(6),
            }),
            "website" => d(1).map(|url| Detail::Website { url }),
            "note" => d(1).map(|text| Detail::Note { text }),
            "nickname" => d(1).map(|name| Detail::Nickname { name }),
            "sip_address" => d(1).map(|address| Detail::SipAddress { address }),
            "contact_event" => d(1).map(|date| Detail::Event {
                date,
                event_kind: event_kind(parse_opt_i64(d(2))),
                label: d(3),
            }),
            "relation" => d(1).map(|name| Detail::Relation {
                name,
                relation_kind: parse_opt_i64(d(2)),
                label: d(3),
            }),
            "group_membership" => {
                parse_opt_i64(d(1))
                    .and_then(|gid| groups.get(&gid))
                    .map(|title| Detail::Group {
                        title: title.clone(),
                    })
            }
            // Photo rows are skipped because the contact row already names the photo.
            // Unknown mimetypes are private entries of other apps.
            _ => None,
        };

        if let Some(item) = detail {
            push_detail(&mut details, item);
        }
    }

    if let (Some(name), Some(pos)) = (chosen_name, name_insert_pos) {
        details.insert(pos, Detail::Name(name));
    }

    details.sort_by_key(|d| match d {
        Detail::Phone { primary: true, .. } | Detail::Email { primary: true, .. } => 0u8,
        _ => 1u8,
    });
    details
}

/// Reads one contact photo at a time so all photos are never held in memory together.
pub fn read_photo(server: &Server, serial: &str, photo: &Photo) -> adb::Result<Vec<u8>> {
    if let Some(file_id) = photo.file_id {
        let uri = format!("{DISPLAY_PHOTO_PREFIX}{file_id}");
        match content::read_item(server, serial, &uri) {
            Ok(bytes) => {
                if bytes.is_empty() {
                    return Err(Error::Refused(EMPTY_PHOTO.to_string()));
                }
                return Ok(bytes);
            }
            Err(Error::Refused(_)) => {}
            Err(err) => return Err(err),
        }
    }
    let uri = format!("{DATA_PHOTO_PREFIX}{}", photo.data_id);
    let bytes = content::read_item(server, serial, &uri)?;
    if bytes.is_empty() {
        return Err(Error::Refused(EMPTY_PHOTO.to_string()));
    }
    Ok(bytes)
}

fn push_detail(details: &mut Vec<Detail>, item: Detail) {
    match item {
        Detail::Phone {
            number,
            phone_kind,
            label,
            primary,
        } => {
            if let Some(Detail::Phone {
                primary: existing, ..
            }) = details.iter_mut().find(|d| {
                matches!(
                    d,
                    Detail::Phone {
                        number: n,
                        phone_kind: k,
                        label: l,
                        ..
                    } if n == &number && k == &phone_kind && l == &label
                )
            }) {
                *existing |= primary;
            } else {
                details.push(Detail::Phone {
                    number,
                    phone_kind,
                    label,
                    primary,
                });
            }
        }
        Detail::Email {
            address,
            email_kind,
            label,
            primary,
        } => {
            if let Some(Detail::Email {
                primary: existing, ..
            }) = details.iter_mut().find(|d| {
                matches!(
                    d,
                    Detail::Email {
                        address: a,
                        email_kind: k,
                        label: l,
                        ..
                    } if a == &address && k == &email_kind && l == &label
                )
            }) {
                *existing |= primary;
            } else {
                details.push(Detail::Email {
                    address,
                    email_kind,
                    label,
                    primary,
                });
            }
        }
        other => {
            if !details.contains(&other) {
                details.push(other);
            }
        }
    }
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|s| !s.is_empty())
}

fn parse_opt_i64(value: Option<String>) -> Option<i64> {
    value.and_then(|s| s.trim().parse::<i64>().ok())
}

fn phone_kind(code: Option<i64>) -> PhoneKind {
    match code {
        Some(0) => PhoneKind::Custom,
        Some(1) => PhoneKind::Home,
        Some(2) => PhoneKind::Mobile,
        Some(3) => PhoneKind::Work,
        Some(4) => PhoneKind::WorkFax,
        Some(5) => PhoneKind::HomeFax,
        Some(6) => PhoneKind::Pager,
        Some(9) => PhoneKind::Car,
        Some(12) => PhoneKind::Main,
        Some(13) => PhoneKind::OtherFax,
        Some(17) => PhoneKind::WorkMobile,
        Some(18) => PhoneKind::WorkPager,
        _ => PhoneKind::Other,
    }
}

fn email_kind(code: Option<i64>) -> EmailKind {
    match code {
        Some(0) => EmailKind::Custom,
        Some(1) => EmailKind::Home,
        Some(2) => EmailKind::Work,
        Some(4) => EmailKind::Mobile,
        _ => EmailKind::Other,
    }
}

fn address_kind(code: Option<i64>) -> AddressKind {
    match code {
        Some(0) => AddressKind::Custom,
        Some(1) => AddressKind::Home,
        Some(2) => AddressKind::Work,
        _ => AddressKind::Other,
    }
}

fn event_kind(code: Option<i64>) -> EventKind {
    match code {
        Some(0) => EventKind::Custom,
        Some(1) => EventKind::Anniversary,
        Some(3) => EventKind::Birthday,
        _ => EventKind::Other,
    }
}

fn im_protocol(code: Option<i64>) -> ImProtocol {
    match code {
        Some(-1) => ImProtocol::Custom,
        Some(0) => ImProtocol::Aim,
        Some(1) => ImProtocol::Msn,
        Some(2) => ImProtocol::Yahoo,
        Some(3) => ImProtocol::Skype,
        Some(4) => ImProtocol::Qq,
        Some(5) => ImProtocol::GoogleTalk,
        Some(6) => ImProtocol::Icq,
        Some(7) => ImProtocol::Jabber,
        _ => ImProtocol::Custom,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contact_json_uses_camel_case_fields_and_round_trips() {
        let contact = Contact {
            id: 7,
            display_name: Some("Ada Lovelace".into()),
            starred: true,
            photo: Some(Photo {
                data_id: 11,
                file_id: Some(22),
            }),
            details: vec![
                Detail::Name(Name {
                    display: Some("Ada Lovelace".into()),
                    given: Some("Ada".into()),
                    family: Some("Lovelace".into()),
                    prefix: None,
                    middle: None,
                    suffix: None,
                    phonetic_given: Some("Ay-da".into()),
                    phonetic_middle: None,
                    phonetic_family: None,
                }),
                Detail::Phone {
                    number: "+10000000001".into(),
                    phone_kind: PhoneKind::WorkMobile,
                    label: Some("Desk".into()),
                    primary: true,
                },
                Detail::Address {
                    formatted: Some("10 Main St".into()),
                    address_kind: AddressKind::Home,
                    label: None,
                    street: Some("10 Main St".into()),
                    po_box: Some("PO 42".into()),
                    neighborhood: Some("Old Town".into()),
                    city: Some("London".into()),
                    region: None,
                    postcode: Some("SW1".into()),
                    country: Some("UK".into()),
                },
                Detail::Im {
                    handle: "ada_im".into(),
                    protocol: ImProtocol::Custom,
                    custom_protocol: Some("Signal".into()),
                },
                Detail::Relation {
                    name: "Charles".into(),
                    relation_kind: Some(1),
                    label: Some("Colleague".into()),
                },
            ],
        };

        let expected = serde_json::json!({
            "id": 7,
            "displayName": "Ada Lovelace",
            "starred": true,
            "photo": {
                "dataId": 11,
                "fileId": 22
            },
            "details": [
                {
                    "kind": "name",
                    "display": "Ada Lovelace",
                    "given": "Ada",
                    "family": "Lovelace",
                    "prefix": null,
                    "middle": null,
                    "suffix": null,
                    "phoneticGiven": "Ay-da",
                    "phoneticMiddle": null,
                    "phoneticFamily": null
                },
                {
                    "kind": "phone",
                    "number": "+10000000001",
                    "phoneKind": "workMobile",
                    "label": "Desk",
                    "primary": true
                },
                {
                    "kind": "address",
                    "formatted": "10 Main St",
                    "addressKind": "home",
                    "label": null,
                    "street": "10 Main St",
                    "poBox": "PO 42",
                    "neighborhood": "Old Town",
                    "city": "London",
                    "region": null,
                    "postcode": "SW1",
                    "country": "UK"
                },
                {
                    "kind": "im",
                    "handle": "ada_im",
                    "protocol": "custom",
                    "customProtocol": "Signal"
                },
                {
                    "kind": "relation",
                    "name": "Charles",
                    "relationKind": 1,
                    "label": "Colleague"
                }
            ]
        });

        let value = serde_json::to_value(&contact).unwrap();
        assert_eq!(value, expected);
        let decoded: Contact = serde_json::from_value(value).unwrap();
        assert_eq!(decoded, contact);
    }
}
