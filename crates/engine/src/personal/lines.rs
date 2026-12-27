//! Shared line folding and text escaping for vCard 3.0 and iCalendar 2.0.

use std::io::{self, Write};

const MAX_LINE_BYTES: usize = 75;

pub(super) fn escape_text(input: &str) -> String {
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

pub(super) fn escape_param(input: &str) -> String {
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
pub(super) fn write_line(out: &mut dyn Write, line: &str) -> io::Result<()> {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn unfold(text: &str) -> String {
        text.replace("\r\n ", "")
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
}
