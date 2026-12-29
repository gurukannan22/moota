use anyhow::{bail, Context, Result};
use rusqlite::{types::ValueRef, Connection, OpenFlags, Row};
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MessageType {
    Text,
    Image,
    Audio,
    Video,
    Contact,
    Location,
    System,
    Document,
    Gif,
    Deleted,
    Sticker,
    Unknown,
}
impl MessageType {
    fn from_value(value: ValueRef<'_>) -> Self {
        match value {
            ValueRef::Integer(0) => Self::Text,
            ValueRef::Integer(1) => Self::Image,
            ValueRef::Integer(2) => Self::Audio,
            ValueRef::Integer(3) => Self::Video,
            ValueRef::Integer(4) => Self::Contact,
            ValueRef::Integer(5) => Self::Location,
            ValueRef::Integer(7) => Self::System,
            ValueRef::Integer(9) => Self::Document,
            ValueRef::Integer(13) => Self::Gif,
            ValueRef::Integer(15) => Self::Deleted,
            ValueRef::Integer(20) => Self::Sticker,
            _ => Self::Unknown,
        }
    }
}
#[derive(Clone, Debug)]
pub(crate) struct Chat {
    pub id: i64,
    pub title: String,
    pub one_person: bool,
}
#[derive(Clone, Debug)]
pub(crate) struct Message {
    pub from_me: bool,
    pub sender: Option<String>,
    pub timestamp_value: Option<i64>,
    pub message_type: MessageType,
    pub text: Option<String>,
    pub text_damaged: bool,
    pub media: Vec<Media>,
    pub quoted: Option<String>,
}
#[derive(Clone, Debug)]
pub(crate) struct Media {
    pub file_path: Option<String>,
    pub mime: Option<String>,
    pub caption: Option<String>,
    pub caption_damaged: bool,
}
#[derive(Clone, Debug)]
pub(crate) struct Inspection {
    pub chats: Vec<Chat>,
    pub message_count: u64,
    pub notes: Vec<String>,
}

pub(crate) fn open(path: &Path) -> Result<Connection> {
    let uri = file_uri(path)?;
    let db = Connection::open_with_flags(
        uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .context("Could not read the WhatsApp database. Check the backup and try again.")?;
    db.execute_batch("PRAGMA temp_store=MEMORY")
        .context("Could not read the WhatsApp database. Check the backup and try again.")?;
    Ok(db)
}
fn file_uri(path: &Path) -> Result<String> {
    let raw = path.to_str().ok_or_else(|| {
        anyhow::anyhow!("Could not read the WhatsApp database. Check the backup and try again.")
    })?;
    let mut path = raw.replace('\\', "/");
    if path.starts_with("//") {
        path = format!("file:{path}");
    } else if path.as_bytes().get(1) == Some(&b':') {
        path = format!("file:/{path}");
    } else {
        path = format!("file:{path}");
    }
    let mut out = String::new();
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~:".contains(&b) {
            out.push(b as char)
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    Ok(format!("{out}?mode=ro&immutable=1"))
}

pub(crate) fn inspect_data(db: &Connection) -> Result<Inspection> {
    for (table, cols) in [
        (
            "message",
            &[
                "_id",
                "chat_row_id",
                "from_me",
                "key_id",
                "sender_jid_row_id",
                "timestamp",
                "message_type",
                "text_data",
            ][..],
        ),
        ("chat", &["_id", "jid_row_id", "subject"][..]),
        ("jid", &["_id", "user", "server", "raw_string"][..]),
        (
            "message_media",
            &[
                "message_row_id",
                "file_path",
                "mime_type",
                "media_caption",
                "file_size",
            ][..],
        ),
    ] {
        let found = columns_of(db, table)?;
        if found.is_empty() || cols.iter().any(|c| !found.iter().any(|f| f == c)) {
            bail!("This version of WhatsApp is not supported yet.");
        }
    }
    let quoted_cols = columns_of(db, "message_quoted")?;
    let quoted = quoted_cols.iter().any(|c| c == "message_row_id")
        && quoted_cols.iter().any(|c| c == "text_data");
    let chats = {
        let mut s=db.prepare("SELECT c._id,c.subject,j.raw_string,j.user,j.server FROM chat c LEFT JOIN jid j ON j._id=c.jid_row_id ORDER BY c._id")?;
        let rows = s.query_map([], |r| {
            let subject = opt_text(r, 1).value.filter(|text| !text.is_empty());
            let raw = opt_text(r, 2).value.filter(|text| !text.is_empty());
            let user = opt_text(r, 3).value.filter(|text| !text.is_empty());
            let server = opt_text(r, 4).value.filter(|text| !text.is_empty());
            let title = subject
                .or(raw)
                .or_else(|| {
                    user.zip(server.clone())
                        .map(|(user, server)| format!("{user}@{server}"))
                })
                .unwrap_or_else(|| "Chat".into());
            Ok(Chat {
                id: r.get(0)?,
                title,
                one_person: matches!(server.as_deref(), Some("s.whatsapp.net" | "lid")),
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let count: i64 = db.query_row("SELECT count(*) FROM message", [], |r| r.get(0))?;
    let mut notes = Vec::new();
    if !quoted {
        notes.push("Quoted message details are not available in this backup.".into());
    }
    Ok(Inspection {
        chats,
        message_count: u64::try_from(count).unwrap_or(0),
        notes,
    })
}
fn columns_of(db: &Connection, table: &str) -> Result<Vec<String>> {
    let mut s = db.prepare(&format!("PRAGMA table_info({table})"))?;
    let rows = s.query_map([], |r| r.get(1))?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}
fn opt_i64(r: &Row<'_>, i: usize) -> Option<i64> {
    match r.get_ref(i).ok()? {
        ValueRef::Integer(v) => Some(v),
        _ => None,
    }
}
#[derive(Default)]
struct TextValue {
    value: Option<String>,
    damaged: bool,
}
fn opt_text(r: &Row<'_>, i: usize) -> TextValue {
    match r.get_ref(i) {
        Ok(ValueRef::Text(v)) => match std::str::from_utf8(v) {
            Ok(text) => TextValue {
                value: Some(text.to_owned()),
                damaged: false,
            },
            Err(_) => TextValue {
                value: Some(String::from_utf8_lossy(v).into_owned()),
                damaged: true,
            },
        },
        Ok(ValueRef::Blob(v)) => TextValue {
            value: Some(String::from_utf8_lossy(v).into_owned()),
            damaged: true,
        },
        Ok(ValueRef::Integer(v)) => TextValue {
            value: Some(v.to_string()),
            damaged: false,
        },
        Ok(ValueRef::Real(v)) => TextValue {
            value: Some(v.to_string()),
            damaged: false,
        },
        _ => TextValue::default(),
    }
}
fn bool_value(r: &Row<'_>, i: usize) -> bool {
    matches!(r.get_ref(i),Ok(ValueRef::Integer(v)) if v!=0)
}
fn type_value(r: &Row<'_>, i: usize) -> MessageType {
    r.get_ref(i)
        .map(MessageType::from_value)
        .unwrap_or(MessageType::Unknown)
}
fn collect_message(db: &Connection, r: &Row<'_>, quoted_available: bool) -> Result<Message> {
    let id = opt_i64(r, 0);
    let message_type = type_value(r, 4);
    let mut media_stmt = db.prepare_cached(
        "SELECT file_path,mime_type,media_caption FROM message_media WHERE message_row_id=?1",
    )?;
    let mut text_damaged = false;
    let media = if let Some(id) = id {
        media_stmt
            .query_map([id], |x| {
                let caption = opt_text(x, 2);
                Ok(Media {
                    file_path: opt_text(x, 0).value,
                    mime: opt_text(x, 1).value,
                    caption: caption.value,
                    caption_damaged: caption.damaged,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        Vec::new()
    };
    let quoted_value = if quoted_available && id.is_some() {
        let mut q = db.prepare_cached(
            "SELECT text_data FROM message_quoted WHERE message_row_id=?1 LIMIT 1",
        )?;
        q.query_row([id.unwrap_or_default()], |x| Ok(opt_text(x, 0)))
            .optional()?
            .unwrap_or_default()
    } else {
        TextValue::default()
    };
    let sender_raw = opt_text(r, 6);
    let sender_user = opt_text(r, 7);
    let sender_server = opt_text(r, 8);
    let sender = sender_raw.value.or_else(|| {
        sender_user
            .value
            .zip(sender_server.value)
            .map(|(u, s)| format!("{u}@{s}"))
    });
    let text = opt_text(r, 5);
    text_damaged |= text.damaged
        || quoted_value.damaged
        || sender_raw.damaged
        || sender_user.damaged
        || sender_server.damaged
        || media.iter().any(|item| item.caption_damaged);
    let quoted = quoted_value.value;
    Ok(Message {
        from_me: bool_value(r, 1),
        sender,
        timestamp_value: opt_i64(r, 3),
        message_type,
        text: text.value,
        text_damaged,
        media,
        quoted,
    })
}
use rusqlite::OptionalExtension;
pub(crate) fn stream(
    db: &Connection,
    chat: i64,
    mut visit: impl FnMut(Message) -> Result<()>,
) -> Result<()> {
    stream_with_database_error(db, "m.chat_row_id=?1", chat, &mut visit)
}
pub(crate) fn stream_orphans(
    db: &Connection,
    mut visit: impl FnMut(Message) -> Result<()>,
) -> Result<()> {
    stream_with_database_error(db, "(m.chat_row_id IS NULL OR NOT EXISTS(SELECT 1 FROM chat c WHERE c._id=m.chat_row_id)) AND ?1=?1", 0, &mut visit)
}
fn stream_with_database_error(
    db: &Connection,
    filter: &str,
    chat: i64,
    visit: &mut impl FnMut(Message) -> Result<()>,
) -> Result<()> {
    let mut visit_error = None;
    let result = stream_where(db, filter, chat, &mut |message| {
        if let Err(error) = visit(message) {
            visit_error = Some(error);
            return Err(anyhow::anyhow!("WhatsApp message visit stopped."));
        }
        Ok(())
    });
    if let Some(error) = visit_error {
        return Err(error);
    }
    result.map_err(|_| {
        anyhow::anyhow!("Could not read the WhatsApp messages. Check the backup and try again.")
    })?;
    Ok(())
}
fn stream_where(
    db: &Connection,
    filter: &str,
    chat: i64,
    visit: &mut impl FnMut(Message) -> Result<()>,
) -> Result<()> {
    let quoted_cols = columns_of(db, "message_quoted")?;
    let quoted_available = quoted_cols.iter().any(|c| c == "message_row_id")
        && quoted_cols.iter().any(|c| c == "text_data");
    let sql=format!("SELECT m._id,m.from_me,m.sender_jid_row_id,m.timestamp,m.message_type,m.text_data,j.raw_string,j.user,j.server FROM message m LEFT JOIN jid j ON j._id=m.sender_jid_row_id WHERE {filter} ORDER BY m.timestamp IS NULL,m.timestamp,m._id");
    let mut stmt = db.prepare_cached(&sql)?;
    let mut rows = stmt.query([chat])?;
    while let Some(r) = rows.next()? {
        visit(collect_message(db, r, quoted_available)?)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;
    use tempfile::tempdir;

    fn db() -> Connection {
        let db = Connection::open_in_memory().expect("memory database");
        db.execute_batch("CREATE TABLE chat(_id INTEGER,jid_row_id INTEGER,subject TEXT); CREATE TABLE jid(_id INTEGER,user TEXT,server TEXT,raw_string TEXT); CREATE TABLE message(_id INTEGER,chat_row_id INTEGER,from_me INTEGER,key_id INTEGER,sender_jid_row_id INTEGER,timestamp INTEGER,message_type INTEGER,text_data TEXT); CREATE TABLE message_media(message_row_id INTEGER,file_path TEXT,mime_type TEXT,media_caption TEXT,file_size INTEGER);").expect("schema");
        db
    }
    fn add_message(
        db: &Connection,
        id: i64,
        chat: Option<i64>,
        kind: rusqlite::types::Value,
        text: rusqlite::types::Value,
        timestamp: rusqlite::types::Value,
        sender: rusqlite::types::Value,
    ) {
        db.execute(
            "INSERT INTO message VALUES(?1,?2,0,1,?3,?4,?5,?6)",
            params![id, chat, sender, timestamp, kind, text],
        )
        .expect("insert message");
    }

    #[test]
    fn enumerates_fixed_types_unknowns_nulls_and_wrong_storage_types() {
        let db = db();
        db.execute("INSERT INTO jid VALUES(1,'group','g.us','group@g.us')", [])
            .expect("jid");
        for (i, k) in [0, 1, 2, 3, 4, 5, 7, 9, 13, 15, 20, 88]
            .into_iter()
            .enumerate()
        {
            add_message(
                &db,
                i as i64 + 1,
                Some(1),
                rusqlite::types::Value::Integer(k),
                rusqlite::types::Value::Text("body".into()),
                rusqlite::types::Value::Integer(i as i64),
                rusqlite::types::Value::Integer(1),
            );
        }
        add_message(
            &db,
            20,
            None,
            rusqlite::types::Value::Null,
            rusqlite::types::Value::Null,
            rusqlite::types::Value::Null,
            rusqlite::types::Value::Null,
        );
        add_message(
            &db,
            21,
            Some(999),
            rusqlite::types::Value::Text("not a number".into()),
            rusqlite::types::Value::Integer(3),
            rusqlite::types::Value::Text("odd timestamp".into()),
            rusqlite::types::Value::Null,
        );
        db.execute("INSERT INTO chat VALUES(1,1,'Same')", [])
            .expect("chat");
        let mut types = Vec::new();
        stream(&db, 1, |m| {
            types.push(m.message_type);
            assert_eq!(m.sender.as_deref(), Some("group@g.us"));
            Ok(())
        })
        .expect("stream");
        assert_eq!(types.len(), 12);
        assert_eq!(
            types.iter().filter(|t| **t == MessageType::Unknown).count(),
            1
        );
        let mut orphan = Vec::new();
        stream_orphans(&db, |m| {
            orphan.push(m);
            Ok(())
        })
        .expect("orphans");
        assert_eq!(orphan.len(), 2);
        assert_eq!(orphan[0].timestamp_value, None);
        assert_eq!(orphan[0].message_type, MessageType::Unknown);
        assert_eq!(inspect_data(&db).expect("inspect").message_count, 14);
    }
    #[test]
    fn missing_chat_or_quoted_schema_is_handled_and_required_column_refused() {
        let db = db();
        db.execute("INSERT INTO chat VALUES(1,NULL,'Same'),(2,NULL,'Same')", [])
            .expect("duplicate titles");
        let info = inspect_data(&db).expect("inspect");
        assert_eq!(info.chats.len(), 2);
        assert_eq!(info.chats[0].title, info.chats[1].title);
        assert!(info.notes.iter().any(|n| n.contains("Quoted")));
        let bad = Connection::open_in_memory().expect("db");
        bad.execute_batch("CREATE TABLE message(_id); CREATE TABLE chat(_id,jid_row_id,subject); CREATE TABLE jid(_id,user,server,raw_string); CREATE TABLE message_media(message_row_id,file_path,mime_type,media_caption,file_size);").expect("bad schema");
        assert!(inspect_data(&bad)
            .expect_err("missing column refused")
            .to_string()
            .contains("not supported"));
    }
    #[test]
    fn quoted_text_and_null_media_path_are_preserved() {
        let db = db();
        db.execute_batch("CREATE TABLE message_quoted(message_row_id INTEGER,text_data TEXT);")
            .expect("quoted schema");
        db.execute("INSERT INTO chat VALUES(1,NULL,'x')", [])
            .expect("chat");
        add_message(
            &db,
            5,
            Some(1),
            rusqlite::types::Value::Integer(1),
            rusqlite::types::Value::Null,
            rusqlite::types::Value::Integer(9),
            rusqlite::types::Value::Null,
        );
        db.execute("INSERT INTO message_quoted VALUES(5,'quoted')", [])
            .expect("quote");
        db.execute(
            "INSERT INTO message_media VALUES(5,NULL,'image/jpeg',NULL,NULL)",
            [],
        )
        .expect("media");
        let mut found = None;
        stream(&db, 1, |m| {
            found = Some(m);
            Ok(())
        })
        .expect("stream");
        let m = found.expect("message");
        assert_eq!(m.quoted.as_deref(), Some("quoted"));
        assert_eq!(m.media[0].file_path, None);
        assert_eq!(m.text, None);
    }
    #[test]
    fn immutable_uri_opens_wal_database_in_encoded_folder() {
        let dir = tempdir().expect("temp folder");
        let folder = dir.path().join("a ?#% b");
        std::fs::create_dir(&folder).expect("folder");
        let path = folder.join("chat.db");
        let writer = Connection::open(&path).expect("writer");
        writer.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE message(_id); INSERT INTO message VALUES(1); PRAGMA wal_checkpoint(TRUNCATE);").expect("wal data");
        let reader = open(&path).expect("immutable reader");
        let count: i64 = reader
            .query_row("SELECT count(*) FROM message", [], |r| r.get(0))
            .expect("query");
        assert_eq!(count, 1);
        assert!(file_uri(Path::new(r"C:\a ?#% b\chat.db"))
            .expect("windows URI")
            .contains("%3F%23%25"));
    }
    #[test]
    fn open_keeps_sqlite_temporary_data_in_memory() {
        let dir = tempdir().expect("temp folder");
        let path = dir.path().join("chat.db");
        Connection::open(&path)
            .expect("create database")
            .close()
            .expect("close database");
        let db = open(&path).expect("read database");
        let mode: i64 = db
            .query_row("PRAGMA temp_store", [], |row| row.get(0))
            .expect("temp store");
        assert_eq!(mode, 2);
    }
    #[test]
    fn null_message_id_never_uses_zero_for_media_or_quotes() {
        let db = db();
        db.execute_batch("CREATE TABLE message_quoted(message_row_id INTEGER,text_data TEXT); INSERT INTO chat VALUES(1,NULL,'chat'); INSERT INTO message VALUES(NULL,1,0,0,NULL,1,1,'invented'); INSERT INTO message_media VALUES(0,'Media/zero.jpg','image/jpeg','caption',1); INSERT INTO message_quoted VALUES(0,'wrong quote');").expect("fixture rows");
        let mut messages = Vec::new();
        stream(&db, 1, |m| {
            messages.push(m);
            Ok(())
        })
        .expect("stream");
        assert_eq!(messages.len(), 1);
        assert!(messages[0].media.is_empty());
        assert!(messages[0].quoted.is_none());
    }

    #[test]
    fn damaged_text_quote_caption_and_sender_are_kept_and_marked() {
        let db = db();
        db.execute_batch("CREATE TABLE message_quoted(message_row_id INTEGER,text_data); INSERT INTO chat VALUES(1,NULL,'chat'); INSERT INTO jid VALUES(2,NULL,NULL,NULL);")
            .expect("schema additions");
        db.execute(
            "INSERT INTO message VALUES(1,1,0,0,2,1,0,?1)",
            [rusqlite::types::Value::Blob(vec![b'a', 0xff])],
        )
        .expect("blob message text");
        db.execute(
            "INSERT INTO message_quoted VALUES(1,?1)",
            [rusqlite::types::Value::Blob(vec![b'q', 0xff])],
        )
        .expect("blob quote");
        db.execute(
            "INSERT INTO message_media VALUES(1,NULL,NULL,?1,NULL)",
            [rusqlite::types::Value::Blob(vec![b'c', 0xff])],
        )
        .expect("blob caption");
        let mut messages = Vec::new();
        stream(&db, 1, |message| {
            messages.push(message);
            Ok(())
        })
        .expect("stream");
        let message = &messages[0];
        assert_eq!(message.text.as_deref(), Some("a�"));
        assert_eq!(message.quoted.as_deref(), Some("q�"));
        assert_eq!(message.media[0].caption.as_deref(), Some("c�"));
        assert!(message.text_damaged);
        assert!(message.media[0].caption_damaged);
    }

    #[test]
    fn numeric_text_is_preserved_without_marking_damage() {
        let db = db();
        db.execute("INSERT INTO chat VALUES(1,NULL,'chat')", [])
            .expect("chat");
        db.execute("INSERT INTO message VALUES(1,1,0,0,NULL,1,0,42)", [])
            .expect("message");
        let mut found = None;
        stream(&db, 1, |message| {
            found = Some(message);
            Ok(())
        })
        .expect("stream");
        let message = found.expect("message");
        assert_eq!(message.text.as_deref(), Some("42"));
        assert!(!message.text_damaged);
    }

    #[test]
    fn stream_keeps_visit_errors_including_stopped() {
        let db = db();
        db.execute("INSERT INTO chat VALUES(1,NULL,'chat')", [])
            .expect("chat");
        db.execute("INSERT INTO message VALUES(1,1,0,0,NULL,1,0,'body')", [])
            .expect("message");
        db.execute(
            "INSERT INTO message VALUES(2,NULL,0,0,NULL,2,0,'orphan')",
            [],
        )
        .expect("orphan message");
        let own = anyhow::anyhow!("page write failed");
        let error =
            stream(&db, 1, |_| Err(anyhow::anyhow!("page write failed"))).expect_err("visit error");
        assert_eq!(error.to_string(), own.to_string());
        let error =
            stream_orphans(&db, |_| Err(crate::adb::Error::Stopped.into())).expect_err("stop");
        assert!(matches!(
            error.downcast_ref::<crate::adb::Error>(),
            Some(crate::adb::Error::Stopped)
        ));
    }

    #[test]
    fn messages_come_in_time_order_with_unknown_times_last() {
        let db = db();
        db.execute_batch("INSERT INTO message VALUES(1,1,0,0,NULL,NULL,0,'no time'),(2,1,0,0,NULL,30,0,'third'),(3,1,0,0,NULL,10,0,'first'),(4,1,0,0,NULL,20,0,'second'),(5,1,0,0,NULL,20,0,'second again');")
            .expect("messages");
        let mut texts = Vec::new();
        stream(&db, 1, |message| {
            texts.push(message.text.expect("text"));
            Ok(())
        })
        .expect("stream");
        assert_eq!(
            texts,
            ["first", "second", "second again", "third", "no time"]
        );
    }

    #[test]
    fn each_damaged_field_marks_the_message_by_itself() {
        // CAST makes text that is not valid UTF-8; the plain X'..' values stay blobs.
        for (text, quote, caption) in [
            ("X'61FF'", "'q'", "'c'"),
            ("CAST(X'61FF' AS TEXT)", "'q'", "'c'"),
            ("'t'", "X'71FF'", "'c'"),
            ("'t'", "'q'", "X'63FF'"),
        ] {
            let db = db();
            db.execute_batch(&format!("CREATE TABLE message_quoted(message_row_id INTEGER,text_data); INSERT INTO message VALUES(1,1,0,0,NULL,1,0,{text}); INSERT INTO message_quoted VALUES(1,{quote}); INSERT INTO message_media VALUES(1,NULL,NULL,{caption},NULL);"))
                .expect("one damaged field");
            let mut marked = Vec::new();
            stream(&db, 1, |message| {
                marked.push(message.text_damaged);
                Ok(())
            })
            .expect("stream");
            assert_eq!(marked, [true], "{text} {quote} {caption}");
        }
    }

    #[test]
    fn a_failed_read_is_an_error_and_not_an_empty_chat() {
        let db = db();
        db.execute_batch("DROP TABLE message").expect("drop table");
        let error = stream(&db, 1, |_| Ok(())).expect_err("read refused");
        assert_eq!(
            error.to_string(),
            "Could not read the WhatsApp messages. Check the backup and try again."
        );
    }
}
