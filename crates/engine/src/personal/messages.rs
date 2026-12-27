//! Reads SMS and MMS messages through Android's `content` providers.

use crate::adb::{self, Error, Server};
use crate::content::{self, read_lines, read_single_text, read_table, Row, Table};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

const SMS_URI: &str = "content://sms";
const MMS_URI: &str = "content://mms";
const MMS_PART_URI: &str = "content://mms/part";
const CONVERSATIONS_URI: &str = "content://mms-sms/conversations?simple=true";
const CANONICAL_ADDRESSES_URI: &str = "content://mms-sms/canonical-addresses";
const MMS_CHARSET_UTF8: i64 = 106;
const MMS_TYPE_NOTIFICATION_IND: i64 = 130;
const MMS_ADDR_FROM: i64 = 137;
const OWN_NUMBER_TOKEN: &str = "insert-address-token";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Service {
    Text,
    Picture,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Folder {
    Received,
    Sent,
    Draft,
    Outbox,
    Failed,
    Queued,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Attachment {
    pub part: i64,
    pub content_type: String,
    pub name: Option<String>,
    pub file: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Message {
    pub service: Service,
    pub id: i64,
    pub thread: Option<i64>,
    pub date: i64,
    pub folder: Folder,
    pub read: Option<bool>,
    pub people: Vec<String>,
    pub sender: Option<String>,
    pub subject: Option<String>,
    pub text: Option<String>,
    pub attachments: Vec<Attachment>,
    pub downloaded: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Messages {
    pub items: Vec<Message>,
    pub problems: Vec<String>,
}

struct ThreadPeople {
    people: Vec<String>,
    complete_single: bool,
    has_unresolved: bool,
}

#[derive(Default)]
struct ProblemCounts {
    bad_sms_dates: usize,
    bad_mms_dates: usize,
    unreadable_text_messages: usize,
    unresolved_threads: usize,
    refused_senders: usize,
}

impl ProblemCounts {
    fn push_into(self, problems: &mut Vec<String>) {
        if self.bad_sms_dates == 1 {
            problems
                .push("1 text message had an invalid date and was saved with no date.".to_string());
        } else if self.bad_sms_dates > 1 {
            problems.push(format!(
                "{} text messages had an invalid date and were saved with no date.",
                self.bad_sms_dates
            ));
        }

        if self.bad_mms_dates == 1 {
            problems.push(
                "1 picture message had an invalid date and was saved with no date.".to_string(),
            );
        } else if self.bad_mms_dates > 1 {
            problems.push(format!(
                "{} picture messages had an invalid date and were saved with no date.",
                self.bad_mms_dates
            ));
        }

        if self.unreadable_text_messages == 1 {
            problems.push("Text inside 1 picture message could not be read.".to_string());
        } else if self.unreadable_text_messages > 1 {
            problems.push(format!(
                "Text inside {} picture messages could not be read.",
                self.unreadable_text_messages
            ));
        }

        if self.unresolved_threads == 1 {
            problems.push("Some people in 1 chat could not be named.".to_string());
        } else if self.unresolved_threads > 1 {
            problems.push(format!(
                "Some people in {} chats could not be named.",
                self.unresolved_threads
            ));
        }

        if self.refused_senders == 1 {
            problems.push("The sender of 1 group picture message could not be read.".to_string());
        } else if self.refused_senders > 1 {
            problems.push(format!(
                "The sender of {} group picture messages could not be read.",
                self.refused_senders
            ));
        }
    }
}

struct Stepper<'a> {
    done: u64,
    total: u64,
    step: &'a mut dyn FnMut(u64, u64),
}

impl Stepper<'_> {
    fn tick(&mut self) {
        self.done += 1;
        (self.step)(self.done, self.total);
    }
}

pub fn read_messages(
    server: &Server,
    serial: &str,
    step: &mut dyn FnMut(u64, u64),
) -> adb::Result<Messages> {
    let mut items = Vec::new();
    let mut problems = Vec::new();
    let mut counts = ProblemCounts::default();

    let sms_err = match read_sms(server, serial, &mut counts) {
        Ok(mut sms) => {
            items.append(&mut sms);
            None
        }
        Err(Error::Refused(reason)) => {
            problems.push(format!("Text messages could not be read: {reason}"));
            Some(Error::Refused(reason))
        }
        Err(err) => return Err(err),
    };

    let mms_rows = match read_mms_rows(server, serial) {
        Ok(rows) => rows,
        Err(Error::Refused(reason)) => {
            problems.push(format!("Picture messages could not be read: {reason}"));
            if let Some(first_err) = sms_err {
                return Err(first_err);
            }
            counts.push_into(&mut problems);
            items.sort_by_key(|m| (m.date, m.service, m.id));
            return Ok(Messages { items, problems });
        }
        Err(err) => return Err(err),
    };

    if mms_rows.is_empty() {
        counts.push_into(&mut problems);
        items.sort_by_key(|m| (m.date, m.service, m.id));
        return Ok(Messages { items, problems });
    }

    let valid_mids: HashSet<i64> = mms_rows.iter().map(|r| r.id).collect();
    let part_rows = match read_mms_parts(server, serial) {
        Ok(rows) => rows,
        Err(Error::Refused(reason)) => {
            problems.push(format!(
                "Pictures and text inside picture messages could not be read: {reason}"
            ));
            Vec::new()
        }
        Err(err) => return Err(err),
    };

    let (thread_people, people_available) = match read_people(server, serial) {
        Ok(map) => (map, true),
        Err(Error::Refused(reason)) => {
            problems.push(format!(
                "The people in group chats could not be read: {reason}"
            ));
            (HashMap::new(), false)
        }
        Err(err) => return Err(err),
    };

    let (mut parts_by_mid, text_parts_to_fetch) = group_parts(part_rows, &valid_mids);

    let mut mms_items = Vec::with_capacity(mms_rows.len());
    let mut addr_indices = Vec::new();
    let mut unresolved_threads: HashSet<Option<i64>> = HashSet::new();
    for row in mms_rows {
        let (msg, needs_addr) = build_mms_message(
            row,
            &thread_people,
            people_available,
            &mut unresolved_threads,
            &mut counts,
        );
        if needs_addr {
            addr_indices.push(mms_items.len());
        }
        mms_items.push(msg);
    }
    counts.unresolved_threads = unresolved_threads.len();

    let mut stepper = Stepper {
        done: 0,
        total: text_parts_to_fetch + addr_indices.len() as u64,
        step,
    };

    fill_mms_texts(
        server,
        serial,
        &mut mms_items,
        &mut parts_by_mid,
        &mut counts,
        &mut stepper,
    )?;
    fill_mms_senders(
        server,
        serial,
        &mut mms_items,
        &addr_indices,
        &mut counts,
        &mut stepper,
    )?;

    counts.push_into(&mut problems);
    items.append(&mut mms_items);
    items.sort_by_key(|m| (m.date, m.service, m.id));
    Ok(Messages { items, problems })
}

fn read_sms(
    server: &Server,
    serial: &str,
    counts: &mut ProblemCounts,
) -> adb::Result<Vec<Message>> {
    let rows = read_table(
        server,
        serial,
        &Table {
            uri: SMS_URI,
            where_id: "_id",
            numbers: &["date", "type", "thread_id", "read"],
            texts: &["address", "body"],
        },
    )?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let date = match row.numbers.first().copied().flatten() {
            Some(ms) => ms,
            None => {
                counts.bad_sms_dates += 1;
                0
            }
        };
        let folder = sms_folder(row.numbers.get(1).copied().flatten());
        let thread = row.numbers.get(2).copied().flatten();
        let read = row.numbers.get(3).copied().flatten().map(|v| v != 0);
        let address = non_empty(row.texts.first().cloned().flatten());
        let people = address.iter().cloned().collect();
        let sender = if folder == Folder::Received {
            address
        } else {
            None
        };
        let text = row.texts.get(1).cloned().flatten();
        out.push(Message {
            service: Service::Text,
            id: row.id,
            thread,
            date,
            folder,
            read,
            people,
            sender,
            subject: None,
            text,
            attachments: Vec::new(),
            downloaded: true,
        });
    }
    Ok(out)
}

fn read_mms_rows(server: &Server, serial: &str) -> adb::Result<Vec<Row>> {
    read_table(
        server,
        serial,
        &Table {
            uri: MMS_URI,
            where_id: "_id",
            numbers: &["date", "msg_box", "thread_id", "read", "m_type", "sub_cs"],
            texts: &["sub"],
        },
    )
}

fn read_mms_parts(server: &Server, serial: &str) -> adb::Result<Vec<Row>> {
    read_table(
        server,
        serial,
        &Table {
            uri: MMS_PART_URI,
            where_id: "_id",
            numbers: &["mid", "seq", "chset"],
            texts: &["ct", "name", "cl", "text"],
        },
    )
}

fn read_people(server: &Server, serial: &str) -> adb::Result<HashMap<i64, ThreadPeople>> {
    let conversations = read_lines(server, serial, CONVERSATIONS_URI, "recipient_ids")?;
    let address_rows = read_lines(server, serial, CANONICAL_ADDRESSES_URI, "address")?;

    let mut addresses = HashMap::with_capacity(address_rows.len());
    for (id, address) in address_rows {
        if let Some(addr) = non_empty(address) {
            addresses.insert(id, addr);
        }
    }

    let mut by_thread = HashMap::with_capacity(conversations.len());
    for (thread_id, recipient_ids) in conversations {
        let tokens: Vec<&str> = recipient_ids
            .as_deref()
            .map(|list| list.split_whitespace().collect())
            .unwrap_or_default();
        if tokens.is_empty() {
            by_thread.insert(
                thread_id,
                ThreadPeople {
                    people: Vec::new(),
                    complete_single: false,
                    has_unresolved: true,
                },
            );
            continue;
        }
        let mut people = Vec::new();
        let mut has_unresolved = false;
        for token in &tokens {
            match token
                .parse::<i64>()
                .ok()
                .and_then(|rid| addresses.get(&rid))
            {
                Some(addr) => people.push(addr.clone()),
                None => has_unresolved = true,
            }
        }
        let complete_single = tokens.len() == 1 && !has_unresolved && people.len() == 1;
        by_thread.insert(
            thread_id,
            ThreadPeople {
                people,
                complete_single,
                has_unresolved,
            },
        );
    }
    Ok(by_thread)
}

fn group_parts(part_rows: Vec<Row>, valid_mids: &HashSet<i64>) -> (HashMap<i64, Vec<Row>>, u64) {
    let mut parts_by_mid: HashMap<i64, Vec<Row>> = HashMap::new();
    let mut text_parts_to_fetch = 0u64;
    for row in part_rows {
        let Some(mid) = row.numbers.first().copied().flatten() else {
            continue;
        };
        // Android keeps parts of drafts, unsent, and deleted messages that it hides
        // from us, so orphan parts are expected and are not a failed read.
        if !valid_mids.contains(&mid) {
            continue;
        }
        let ct = row.texts.first().and_then(|v| v.as_deref()).unwrap_or("");
        if ct.eq_ignore_ascii_case("application/smil") {
            continue;
        }
        if ct.eq_ignore_ascii_case("text/plain")
            && row.texts.get(3).and_then(|v| v.as_ref()).is_none()
        {
            text_parts_to_fetch += 1;
        }
        parts_by_mid.entry(mid).or_default().push(row);
    }
    (parts_by_mid, text_parts_to_fetch)
}

fn build_mms_message(
    row: Row,
    thread_people: &HashMap<i64, ThreadPeople>,
    people_available: bool,
    unresolved_threads: &mut HashSet<Option<i64>>,
    counts: &mut ProblemCounts,
) -> (Message, bool) {
    let date = match row.numbers.first().copied().flatten() {
        Some(secs) => match secs.checked_mul(1000) {
            Some(ms) => ms,
            None => {
                counts.bad_mms_dates += 1;
                0
            }
        },
        None => {
            counts.bad_mms_dates += 1;
            0
        }
    };
    let folder = mms_folder(row.numbers.get(1).copied().flatten());
    let thread = row.numbers.get(2).copied().flatten();
    let read = row.numbers.get(3).copied().flatten().map(|v| v != 0);
    let m_type = row.numbers.get(4).copied().flatten();
    let sub_cs = row.numbers.get(5).copied().flatten();
    let subject = decode_mms_subject(row.texts.first().cloned().flatten(), sub_cs);
    let downloaded = m_type != Some(MMS_TYPE_NOTIFICATION_IND);

    let (people, complete_single) = match thread.and_then(|tid| thread_people.get(&tid)) {
        Some(info) => {
            if people_available && info.has_unresolved {
                unresolved_threads.insert(thread);
            }
            (info.people.clone(), info.complete_single)
        }
        None => {
            if people_available {
                unresolved_threads.insert(thread);
            }
            (Vec::new(), false)
        }
    };

    // Only skip the per-message addr query when the thread had exactly one recipient id
    // and it resolved to an address; otherwise an unresolved group could look like 1-to-1.
    let (sender, needs_addr_query) = if folder == Folder::Received {
        if complete_single {
            (Some(people[0].clone()), false)
        } else {
            (None, true)
        }
    } else {
        (None, false)
    };

    (
        Message {
            service: Service::Picture,
            id: row.id,
            thread,
            date,
            folder,
            read,
            people,
            sender,
            subject,
            text: None,
            attachments: Vec::new(),
            downloaded,
        },
        needs_addr_query,
    )
}

fn fill_mms_texts(
    server: &Server,
    serial: &str,
    mms_items: &mut [Message],
    parts_by_mid: &mut HashMap<i64, Vec<Row>>,
    counts: &mut ProblemCounts,
    stepper: &mut Stepper<'_>,
) -> adb::Result<()> {
    for msg in mms_items {
        let Some(mut parts) = parts_by_mid.remove(&msg.id) else {
            continue;
        };
        parts.sort_by_key(|r| (r.numbers.get(1).copied().flatten().unwrap_or(0), r.id));
        let mut texts = Vec::new();
        let mut had_unreadable_text = false;
        for part in parts {
            let ct = part
                .texts
                .first()
                .and_then(|v| v.as_deref())
                .unwrap_or("")
                .to_string();
            if ct.eq_ignore_ascii_case("text/plain") {
                if let Some(inline) = part.texts.get(3).cloned().flatten() {
                    texts.push(inline);
                } else {
                    let part_uri = format!("{MMS_PART_URI}/{}", part.id);
                    match content::read_item(server, serial, &part_uri) {
                        Ok(bytes) => {
                            texts.push(String::from_utf8_lossy(&bytes).into_owned());
                        }
                        Err(Error::Refused(_)) => {
                            had_unreadable_text = true;
                        }
                        Err(err) => return Err(err),
                    }
                    stepper.tick();
                }
            } else {
                let name = non_empty(part.texts.get(1).cloned().flatten())
                    .or_else(|| non_empty(part.texts.get(2).cloned().flatten()));
                msg.attachments.push(Attachment {
                    part: part.id,
                    content_type: ct,
                    name,
                    file: None,
                });
            }
        }
        if had_unreadable_text {
            counts.unreadable_text_messages += 1;
        }
        if !texts.is_empty() {
            msg.text = Some(texts.join("\n"));
        }
    }
    Ok(())
}

fn fill_mms_senders(
    server: &Server,
    serial: &str,
    mms_items: &mut [Message],
    addr_indices: &[usize],
    counts: &mut ProblemCounts,
    stepper: &mut Stepper<'_>,
) -> adb::Result<()> {
    for &idx in addr_indices {
        let id = mms_items[idx].id;
        let addr_uri = format!("{MMS_URI}/{id}/addr");
        match read_single_text(
            server,
            serial,
            &addr_uri,
            "address",
            ("type", MMS_ADDR_FROM),
        ) {
            Ok(Some(Some(addr))) if !addr.is_empty() && addr != OWN_NUMBER_TOKEN => {
                mms_items[idx].sender = Some(addr);
            }
            Ok(_) => {}
            Err(Error::Refused(_)) => {
                counts.refused_senders += 1;
            }
            Err(err) => return Err(err),
        }
        stepper.tick();
    }
    Ok(())
}

// Android hides drafts, unsent messages, and undownloaded picture messages from the
// shell on most phones, but some phones do return them, so keep mapping every folder.
fn sms_folder(kind: Option<i64>) -> Folder {
    match kind {
        Some(1) => Folder::Received,
        Some(2) => Folder::Sent,
        Some(3) => Folder::Draft,
        Some(4) => Folder::Outbox,
        Some(5) => Folder::Failed,
        Some(6) => Folder::Queued,
        _ => Folder::Other,
    }
}

fn mms_folder(msg_box: Option<i64>) -> Folder {
    match msg_box {
        Some(1) => Folder::Received,
        Some(2) => Folder::Sent,
        Some(3) => Folder::Draft,
        Some(4) => Folder::Outbox,
        _ => Folder::Other,
    }
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|s| !s.is_empty())
}

/// Android often stores UTF-8 MMS subjects as if each byte were a Latin-1 code point.
fn decode_mms_subject(subject: Option<String>, charset: Option<i64>) -> Option<String> {
    let text = subject?;
    if charset != Some(MMS_CHARSET_UTF8) || !text.chars().all(|c| (c as u32) <= 0xFF) {
        return Some(text);
    }
    let bytes: Vec<u8> = text.chars().map(|c| c as u8).collect();
    String::from_utf8(bytes).ok().or(Some(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_sms_and_mms_folders() {
        assert_eq!(sms_folder(Some(1)), Folder::Received);
        assert_eq!(sms_folder(Some(2)), Folder::Sent);
        assert_eq!(sms_folder(Some(3)), Folder::Draft);
        assert_eq!(sms_folder(Some(4)), Folder::Outbox);
        assert_eq!(sms_folder(Some(5)), Folder::Failed);
        assert_eq!(sms_folder(Some(6)), Folder::Queued);
        assert_eq!(sms_folder(Some(9)), Folder::Other);
        assert_eq!(sms_folder(None), Folder::Other);

        assert_eq!(mms_folder(Some(1)), Folder::Received);
        assert_eq!(mms_folder(Some(4)), Folder::Outbox);
        assert_eq!(mms_folder(Some(5)), Folder::Other);
    }

    #[test]
    fn decodes_utf8_stored_as_latin1_and_preserves_real_latin1() {
        let emoji_utf8 = "hi \u{1F418}";
        let garbled: String = emoji_utf8.as_bytes().iter().map(|&b| b as char).collect();
        assert_eq!(
            decode_mms_subject(Some(garbled), Some(MMS_CHARSET_UTF8)),
            Some(emoji_utf8.to_string())
        );

        let real_latin1 = "caf\u{00E9}".to_string();
        assert_eq!(
            decode_mms_subject(Some(real_latin1.clone()), Some(MMS_CHARSET_UTF8)),
            Some(real_latin1)
        );
        assert_eq!(
            decode_mms_subject(Some("plain".into()), Some(3)),
            Some("plain".into())
        );
        assert_eq!(
            decode_mms_subject(Some("already \u{1F418}".into()), Some(MMS_CHARSET_UTF8)),
            Some("already \u{1F418}".into())
        );
        assert_eq!(decode_mms_subject(None, Some(MMS_CHARSET_UTF8)), None);
    }
}
