//! Formats contacts as vCard 3.0 with RFC-compliant escaping and UTF-8-safe folding.

use crate::personal::contacts::{
    AddressKind, Contact, Detail, EmailKind, EventKind, ImProtocol, Name, PhoneKind,
};
use std::io::{self, Write};

const MAX_LINE_BYTES: usize = 75;
const JPEG_MAGIC: [u8; 3] = [0xFF, 0xD8, 0xFF];
const PNG_MAGIC: [u8; 8] = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];

pub fn write_contact(
    out: &mut dyn Write,
    contact: &Contact,
    photo: Option<&[u8]>,
) -> io::Result<()> {
    let name_detail = contact.details.iter().find_map(|d| match d {
        Detail::Name(n) => Some(n),
        _ => None,
    });

    write_line(out, "BEGIN:VCARD")?;
    write_line(out, "VERSION:3.0")?;
    write_line(out, &format_n(name_detail))?;
    write_line(
        out,
        &format!("FN:{}", escape_text(&resolve_fn(contact, name_detail))),
    )?;

    if let Some(name) = name_detail {
        if let Some(v) = name.phonetic_given.as_deref() {
            write_line(out, &format!("X-PHONETIC-FIRST-NAME:{}", escape_text(v)))?;
        }
        if let Some(v) = name.phonetic_middle.as_deref() {
            write_line(out, &format!("X-PHONETIC-MIDDLE-NAME:{}", escape_text(v)))?;
        }
        if let Some(v) = name.phonetic_family.as_deref() {
            write_line(out, &format!("X-PHONETIC-LAST-NAME:{}", escape_text(v)))?;
        }
    }

    let mut item_index = 0usize;
    let mut categories = Vec::new();

    for detail in &contact.details {
        match detail {
            Detail::Name(_) => {}
            Detail::Phone {
                number,
                phone_kind,
                label,
                primary,
            } => {
                let mut types = phone_types(*phone_kind);
                if *primary {
                    types.push("PREF".to_string());
                }
                let custom = custom_label(*phone_kind == PhoneKind::Custom, label.as_deref());
                if let Some(lbl) = custom.as_deref().filter(|l| is_safe_type_token(l)) {
                    types.push(format!("X-{lbl}"));
                }
                let params = format_types(&types);
                write_with_optional_label(
                    out,
                    &mut item_index,
                    &format!("TEL{params}:{}", escape_text(number)),
                    custom.as_deref(),
                )?;
            }
            Detail::Email {
                address,
                email_kind,
                label,
                primary,
            } => {
                let mut types = email_types(*email_kind);
                if *primary {
                    types.push("PREF".to_string());
                }
                let custom = custom_label(*email_kind == EmailKind::Custom, label.as_deref());
                if let Some(lbl) = custom.as_deref().filter(|l| is_safe_type_token(l)) {
                    types.push(format!("X-{lbl}"));
                }
                let params = format_types(&types);
                write_with_optional_label(
                    out,
                    &mut item_index,
                    &format!("EMAIL{params}:{}", escape_text(address)),
                    custom.as_deref(),
                )?;
            }
            Detail::Address {
                formatted,
                address_kind,
                label,
                street,
                po_box,
                neighborhood,
                city,
                region,
                postcode,
                country,
            } => {
                let mut types = address_types(*address_kind);
                let custom = custom_label(*address_kind == AddressKind::Custom, label.as_deref());
                if let Some(lbl) = custom.as_deref().filter(|l| is_safe_type_token(l)) {
                    types.push(format!("X-{lbl}"));
                }
                let only_formatted = street.is_none()
                    && po_box.is_none()
                    && neighborhood.is_none()
                    && city.is_none()
                    && region.is_none()
                    && postcode.is_none()
                    && country.is_none();
                let street_val = if only_formatted {
                    formatted.as_deref()
                } else {
                    street.as_deref()
                };
                let value = [
                    po_box.as_deref().unwrap_or(""),
                    neighborhood.as_deref().unwrap_or(""),
                    street_val.unwrap_or(""),
                    city.as_deref().unwrap_or(""),
                    region.as_deref().unwrap_or(""),
                    postcode.as_deref().unwrap_or(""),
                    country.as_deref().unwrap_or(""),
                ]
                .into_iter()
                .map(escape_text)
                .collect::<Vec<_>>()
                .join(";");
                let params = format_types(&types);
                write_with_optional_label(
                    out,
                    &mut item_index,
                    &format!("ADR{params}:{value}"),
                    custom.as_deref(),
                )?;
            }
            Detail::Organization {
                company,
                title,
                department,
            } => {
                if company.is_some() || department.is_some() {
                    write_line(
                        out,
                        &format!(
                            "ORG:{};{}",
                            escape_text(company.as_deref().unwrap_or("")),
                            escape_text(department.as_deref().unwrap_or(""))
                        ),
                    )?;
                }
                if let Some(t) = title.as_deref() {
                    write_line(out, &format!("TITLE:{}", escape_text(t)))?;
                }
            }
            Detail::Im {
                handle,
                protocol,
                custom_protocol,
            } => {
                let line = match protocol {
                    ImProtocol::Aim => format!("X-AIM:{}", escape_text(handle)),
                    ImProtocol::Msn => format!("X-MSN:{}", escape_text(handle)),
                    ImProtocol::Yahoo => format!("X-YAHOO:{}", escape_text(handle)),
                    ImProtocol::Skype => format!("X-SKYPE-USERNAME:{}", escape_text(handle)),
                    ImProtocol::Qq => format!("X-QQ:{}", escape_text(handle)),
                    ImProtocol::GoogleTalk => format!("X-GOOGLE-TALK:{}", escape_text(handle)),
                    ImProtocol::Icq => format!("X-ICQ:{}", escape_text(handle)),
                    ImProtocol::Jabber => format!("X-JABBER:{}", escape_text(handle)),
                    ImProtocol::Custom => match custom_protocol.as_deref() {
                        Some(proto) if !proto.is_empty() => format!(
                            "IMPP;X-SERVICE-TYPE={}:{}",
                            escape_param(proto),
                            escape_text(handle)
                        ),
                        _ => format!("IMPP:{}", escape_text(handle)),
                    },
                };
                write_line(out, &line)?;
            }
            Detail::Website { url } => {
                write_line(out, &format!("URL:{}", escape_text(url)))?;
            }
            Detail::Note { text } => {
                write_line(out, &format!("NOTE:{}", escape_text(text)))?;
            }
            Detail::Nickname { name } => {
                write_line(out, &format!("NICKNAME:{}", escape_text(name)))?;
            }
            Detail::SipAddress { address } => {
                write_line(out, &format!("X-SIP:{}", escape_text(address)))?;
            }
            Detail::Event {
                date,
                event_kind,
                label,
            } => {
                if *event_kind == EventKind::Birthday && is_vcard_birthday(date) {
                    write_line(out, &format!("BDAY:{date}"))?;
                } else {
                    let kind_code = event_kind_code(*event_kind).to_string();
                    let mut fields = [""; 15];
                    fields[0] = date;
                    fields[1] = &kind_code;
                    fields[2] = label.as_deref().unwrap_or("");
                    write_android_custom(out, "vnd.android.cursor.item/contact_event", &fields)?;
                }
            }
            Detail::Relation {
                name,
                relation_kind,
                label,
            } => {
                let kind_code = relation_kind.map(|v| v.to_string()).unwrap_or_default();
                let mut fields = [""; 15];
                fields[0] = name;
                fields[1] = &kind_code;
                fields[2] = label.as_deref().unwrap_or("");
                write_android_custom(out, "vnd.android.cursor.item/relation", &fields)?;
            }
            Detail::Group { title } => {
                categories.push(escape_text(title));
            }
        }
    }

    if !categories.is_empty() {
        write_line(out, &format!("CATEGORIES:{}", categories.join(",")))?;
    }
    if contact.starred {
        write_line(out, "X-MOOTA-STARRED:1")?;
    }
    if let Some(bytes) = photo {
        let encoded = encode_base64(bytes);
        let line = match detect_photo_type(bytes) {
            Some(kind) => format!("PHOTO;ENCODING=b;TYPE={kind}:{encoded}"),
            None => format!("PHOTO;ENCODING=b:{encoded}"),
        };
        write_line(out, &line)?;
    }

    write_line(out, "END:VCARD")
}

fn write_with_optional_label(
    out: &mut dyn Write,
    item_index: &mut usize,
    property: &str,
    custom_label: Option<&str>,
) -> io::Result<()> {
    match custom_label {
        Some(lbl) => {
            *item_index += 1;
            let prefix = format!("item{item_index}.");
            write_line(out, &format!("{prefix}{property}"))?;
            write_line(out, &format!("{prefix}X-ABLabel:{}", escape_text(lbl)))
        }
        None => write_line(out, property),
    }
}

fn write_android_custom(
    out: &mut dyn Write,
    mimetype: &str,
    fields: &[&str; 15],
) -> io::Result<()> {
    let mut line = format!("X-ANDROID-CUSTOM:{mimetype}");
    for field in fields {
        line.push(';');
        line.push_str(&escape_text(field));
    }
    write_line(out, &line)
}

fn format_n(name: Option<&Name>) -> String {
    let Some(n) = name else {
        return "N:;;;;".to_string();
    };
    let parts = [
        n.family.as_deref().unwrap_or(""),
        n.given.as_deref().unwrap_or(""),
        n.middle.as_deref().unwrap_or(""),
        n.prefix.as_deref().unwrap_or(""),
        n.suffix.as_deref().unwrap_or(""),
    ]
    .into_iter()
    .map(escape_text)
    .collect::<Vec<_>>()
    .join(";");
    format!("N:{parts}")
}

fn resolve_fn(contact: &Contact, name: Option<&Name>) -> String {
    if let Some(n) = name {
        if let Some(display) = n.display.as_deref().filter(|s| !s.is_empty()) {
            return display.to_string();
        }
    }
    if let Some(display) = contact.display_name.as_deref().filter(|s| !s.is_empty()) {
        return display.to_string();
    }
    if let Some(n) = name {
        let joined: Vec<&str> = [
            n.prefix.as_deref(),
            n.given.as_deref(),
            n.middle.as_deref(),
            n.family.as_deref(),
            n.suffix.as_deref(),
        ]
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty())
        .collect();
        if !joined.is_empty() {
            return joined.join(" ");
        }
    }
    for detail in &contact.details {
        if let Detail::Phone { number, .. } = detail {
            if !number.is_empty() {
                return number.clone();
            }
        }
    }
    for detail in &contact.details {
        if let Detail::Email { address, .. } = detail {
            if !address.is_empty() {
                return address.clone();
            }
        }
    }
    for detail in &contact.details {
        if let Detail::Organization {
            company: Some(company),
            ..
        } = detail
        {
            if !company.is_empty() {
                return company.clone();
            }
        }
    }
    "Unnamed contact".to_string()
}

fn custom_label(is_custom: bool, label: Option<&str>) -> Option<String> {
    if !is_custom {
        return None;
    }
    label.filter(|s| !s.is_empty()).map(str::to_string)
}

fn is_safe_type_token(label: &str) -> bool {
    !label.is_empty()
        && label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn format_types(types: &[String]) -> String {
    if types.is_empty() {
        String::new()
    } else {
        format!(";TYPE={}", types.join(","))
    }
}

fn phone_types(kind: PhoneKind) -> Vec<String> {
    let items: &[&str] = match kind {
        PhoneKind::Home => &["HOME", "VOICE"],
        PhoneKind::Mobile => &["CELL"],
        PhoneKind::Work => &["WORK", "VOICE"],
        PhoneKind::WorkFax => &["WORK", "FAX"],
        PhoneKind::HomeFax => &["HOME", "FAX"],
        PhoneKind::Pager => &["PAGER"],
        PhoneKind::Car => &["CAR"],
        PhoneKind::Main => &["MAIN"],
        PhoneKind::OtherFax => &["FAX"],
        PhoneKind::WorkMobile => &["WORK", "CELL"],
        PhoneKind::WorkPager => &["WORK", "PAGER"],
        PhoneKind::Custom | PhoneKind::Other => &[],
    };
    items.iter().map(|s| (*s).to_string()).collect()
}

fn email_types(kind: EmailKind) -> Vec<String> {
    match kind {
        EmailKind::Home => vec!["HOME".to_string()],
        EmailKind::Work => vec!["WORK".to_string()],
        EmailKind::Mobile => vec!["CELL".to_string()],
        EmailKind::Custom | EmailKind::Other => Vec::new(),
    }
}

fn address_types(kind: AddressKind) -> Vec<String> {
    match kind {
        AddressKind::Home => vec!["HOME".to_string()],
        AddressKind::Work => vec!["WORK".to_string()],
        AddressKind::Custom | AddressKind::Other => Vec::new(),
    }
}

fn event_kind_code(kind: EventKind) -> i64 {
    match kind {
        EventKind::Custom => 0,
        EventKind::Anniversary => 1,
        EventKind::Other => 2,
        EventKind::Birthday => 3,
    }
}

fn is_vcard_birthday(date: &str) -> bool {
    let b = date.as_bytes();
    let full = b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[8..10].iter().all(u8::is_ascii_digit);
    let yearless = b.len() == 7
        && &b[0..2] == b"--"
        && b[4] == b'-'
        && b[2..4].iter().all(u8::is_ascii_digit)
        && b[5..7].iter().all(u8::is_ascii_digit);
    full || yearless
}

fn escape_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.push_str("\\\\"),
            ',' => out.push_str("\\,"),
            ';' => out.push_str("\\;"),
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push_str("\\n");
            }
            '\n' => out.push_str("\\n"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

fn escape_param(input: &str) -> String {
    let mut cleaned = String::with_capacity(input.len());
    for c in input.chars() {
        if c.is_control() {
            continue;
        }
        if c == '"' {
            cleaned.push('\'');
        } else {
            cleaned.push(c);
        }
    }
    if cleaned.contains([';', ':', ',', ' ']) {
        format!("\"{cleaned}\"")
    } else {
        cleaned
    }
}

/// Writes one logical line folded to at most 75 UTF-8 bytes per physical line,
/// ending every physical line with CRLF and continuing with a single leading space.
fn write_line(out: &mut dyn Write, line: &str) -> io::Result<()> {
    let mut cur_len = 0usize;
    for ch in line.chars() {
        let ch_len = ch.len_utf8();
        if cur_len > 0 && cur_len + ch_len > MAX_LINE_BYTES {
            out.write_all(b"\r\n ")?;
            cur_len = 1;
        }
        let mut buf = [0u8; 4];
        out.write_all(ch.encode_utf8(&mut buf).as_bytes())?;
        cur_len += ch_len;
    }
    out.write_all(b"\r\n")
}

fn detect_photo_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&JPEG_MAGIC) {
        Some("JPEG")
    } else if bytes.starts_with(&PNG_MAGIC) {
        Some("PNG")
    } else {
        None
    }
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let (chunks, rem) = input.as_chunks::<3>();
    for chunk in chunks {
        let n = (u32::from(chunk[0]) << 16) | (u32::from(chunk[1]) << 8) | u32::from(chunk[2]);
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        out.push(TABLE[(n & 0x3F) as usize] as char);
    }
    if rem.len() == 1 {
        let n = u32::from(rem[0]) << 16;
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push('=');
        out.push('=');
    } else if rem.len() == 2 {
        let n = (u32::from(rem[0]) << 16) | (u32::from(rem[1]) << 8);
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        out.push('=');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(contact: &Contact, photo: Option<&[u8]>) -> String {
        let mut buf = Vec::new();
        write_contact(&mut buf, contact, photo).unwrap();
        String::from_utf8(buf).unwrap()
    }

    fn unfold(vcard: &str) -> String {
        vcard.replace("\r\n ", "")
    }

    #[test]
    fn writes_exact_empty_contact_vcard() {
        let contact = Contact {
            id: 1,
            display_name: None,
            starred: false,
            photo: None,
            details: vec![],
        };
        assert_eq!(
            render(&contact, None),
            "BEGIN:VCARD\r\nVERSION:3.0\r\nN:;;;;\r\nFN:Unnamed contact\r\nEND:VCARD\r\n"
        );
    }

    #[test]
    fn writes_exact_full_contact_vcard() {
        let contact = Contact {
            id: 1,
            display_name: Some("Dr. Ada Byron Lovelace Jr.".into()),
            starred: true,
            photo: None,
            details: vec![
                Detail::Name(Name {
                    display: Some("Dr. Ada Byron Lovelace Jr.".into()),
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
                    phone_kind: PhoneKind::Mobile,
                    label: None,
                    primary: true,
                },
                Detail::Phone {
                    number: "+10000000002".into(),
                    phone_kind: PhoneKind::Custom,
                    label: Some("Desk-2".into()),
                    primary: false,
                },
                Detail::Email {
                    address: "ada@example.test".into(),
                    email_kind: EmailKind::Work,
                    label: None,
                    primary: false,
                },
                Detail::Address {
                    formatted: Some("10 Main St".into()),
                    address_kind: AddressKind::Home,
                    label: None,
                    street: None,
                    po_box: None,
                    neighborhood: None,
                    city: None,
                    region: None,
                    postcode: None,
                    country: None,
                },
                Detail::Organization {
                    company: Some("Analytical".into()),
                    title: Some("Engineer".into()),
                    department: Some("Math".into()),
                },
                Detail::Im {
                    handle: "ada_im".into(),
                    protocol: ImProtocol::Custom,
                    custom_protocol: Some("Signal".into()),
                },
                Detail::Website {
                    url: "https://example.test".into(),
                },
                Detail::Note {
                    text: "Hello".into(),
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
                Detail::Event {
                    date: "1835-07-08".into(),
                    event_kind: EventKind::Anniversary,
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
                Detail::Group {
                    title: "Science, Math".into(),
                },
            ],
        };
        let expected = concat!(
            "BEGIN:VCARD\r\n",
            "VERSION:3.0\r\n",
            "N:Lovelace;Ada;Byron;Dr.;Jr.\r\n",
            "FN:Dr. Ada Byron Lovelace Jr.\r\n",
            "X-PHONETIC-FIRST-NAME:Ay-da\r\n",
            "X-PHONETIC-MIDDLE-NAME:By\r\n",
            "X-PHONETIC-LAST-NAME:Love\r\n",
            "TEL;TYPE=CELL,PREF:+10000000001\r\n",
            "item1.TEL;TYPE=X-Desk-2:+10000000002\r\n",
            "item1.X-ABLabel:Desk-2\r\n",
            "EMAIL;TYPE=WORK:ada@example.test\r\n",
            "ADR;TYPE=HOME:;;10 Main St;;;;\r\n",
            "ORG:Analytical;Math\r\n",
            "TITLE:Engineer\r\n",
            "IMPP;X-SERVICE-TYPE=Signal:ada_im\r\n",
            "URL:https://example.test\r\n",
            "NOTE:Hello\r\n",
            "NICKNAME:Countess\r\n",
            "X-SIP:sip:ada@example.test\r\n",
            "BDAY:1815-12-10\r\n",
            "X-ANDROID-CUSTOM:vnd.android.cursor.item/contact_event;1835-07-08;1;;;;;;;;;;;;;\r\n",
            "X-ANDROID-CUSTOM:vnd.android.cursor.item/relation;Charles;1;;;;;;;;;;;;;\r\n",
            "CATEGORIES:Friends,Science\\, Math\r\n",
            "X-MOOTA-STARRED:1\r\n",
            "END:VCARD\r\n",
        );
        assert_eq!(unfold(&render(&contact, None)), expected);
    }

    #[test]
    fn escapes_note_injection_and_awkward_labels() {
        let contact = Contact {
            id: 1,
            display_name: Some("Test".into()),
            starred: false,
            photo: None,
            details: vec![
                Detail::Note {
                    text: "a\\b,c;d\nEND:VCARD\r\nBEGIN:VCARD\rX\u{0007}".into(),
                },
                Detail::Phone {
                    number: "+10000000001".into(),
                    phone_kind: PhoneKind::Custom,
                    label: Some("q\"u:o;t\ne".into()),
                    primary: false,
                },
                Detail::Im {
                    handle: "h".into(),
                    protocol: ImProtocol::Custom,
                    custom_protocol: Some("a\"b;c:d\ne".into()),
                },
            ],
        };
        let card = unfold(&render(&contact, None));
        assert!(card.contains("NOTE:a\\\\b\\,c\\;d\\nEND:VCARD\\nBEGIN:VCARD\\nX\r\n"));
        assert!(card.contains("item1.TEL:+10000000001\r\n"));
        assert!(card.contains("item1.X-ABLabel:q\"u:o\\;t\\ne\r\n"));
        assert!(card.contains("IMPP;X-SERVICE-TYPE=\"a'b;c:de\":h\r\n"));
        assert_eq!(card.matches("\r\nBEGIN:VCARD\r\n").count(), 0);
        assert_eq!(card.matches("\r\nEND:VCARD\r\n").count(), 1);
    }

    #[test]
    fn folds_at_75_and_76_bytes_without_splitting_utf8() {
        let line75 = "A".repeat(75);
        let mut buf75 = Vec::new();
        write_line(&mut buf75, &line75).unwrap();
        assert_eq!(String::from_utf8(buf75).unwrap(), format!("{line75}\r\n"));

        let line76 = "B".repeat(76);
        let mut buf76 = Vec::new();
        write_line(&mut buf76, &line76).unwrap();
        let folded76 = String::from_utf8(buf76).unwrap();
        assert_eq!(folded76, format!("{}\r\n B\r\n", "B".repeat(75)));
        assert_eq!(unfold(&folded76), format!("{line76}\r\n"));

        // 73 ASCII bytes + 4-byte emoji forces the emoji onto the continuation line intact.
        let emoji_line = format!("{}\u{1F418}z", "C".repeat(73));
        let mut buf_e = Vec::new();
        write_line(&mut buf_e, &emoji_line).unwrap();
        let folded_e = String::from_utf8(buf_e).unwrap();
        for phys in folded_e.split("\r\n") {
            assert!(phys.len() <= 75, "line exceeded 75 bytes: {}", phys.len());
        }
        assert_eq!(unfold(&folded_e), format!("{emoji_line}\r\n"));

        // The leading space counts on every continuation line, not only the first.
        let long_line = "D".repeat(300);
        let mut buf_long = Vec::new();
        write_line(&mut buf_long, &long_line).unwrap();
        let folded_long = String::from_utf8(buf_long).unwrap();
        assert!(folded_long.split("\r\n").all(|phys| phys.len() <= 75));
        assert_eq!(unfold(&folded_long), format!("{long_line}\r\n"));
    }

    #[test]
    fn encodes_rfc4648_base64_examples_and_sniffs_photo_types() {
        let cases = [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ];
        for (input, expected) in cases {
            assert_eq!(encode_base64(input.as_bytes()), expected);
        }

        let contact = Contact {
            id: 1,
            display_name: Some("P".into()),
            starred: false,
            photo: None,
            details: vec![],
        };
        let jpeg = [0xFF, 0xD8, 0xFF, 0xE0];
        let png = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
        let other = [0x47, 0x49, 0x46, 0x38];
        assert!(unfold(&render(&contact, Some(&jpeg))).contains("PHOTO;ENCODING=b;TYPE=JPEG:"));
        assert!(unfold(&render(&contact, Some(&png))).contains("PHOTO;ENCODING=b;TYPE=PNG:"));
        assert!(unfold(&render(&contact, Some(&other))).contains("PHOTO;ENCODING=b:"));
    }
}
