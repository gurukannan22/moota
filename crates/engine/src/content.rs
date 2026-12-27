//! Reads tables and items from Android's `content` shell command.

use crate::adb::{self, quote, Error, Server, ShellOutput};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

const REFUSED_LIST: &str = "Android would not let Moota read this list";
const REFUSED_ITEM: &str = "Android would not let Moota read this attachment";
const BAD_ANSWER: &str = "the phone gave an answer Moota does not understand";
const KEPT_CHANGING_LIST: &str = "this list kept changing on the phone while it was being read";
const KEPT_CHANGING_ITEM: &str = "this attachment kept changing while it was being copied";
const AMBIGUOUS_SINGLE: &str = "this entry could not be read on its own";
const INVALID_QUERY: &str = "invalid content query";
const NO_RESULT: &[u8] = b"No result found.\n";
const MAX_TABLE_TRIES: usize = 3;

pub struct Table<'a> {
    pub uri: &'a str,
    pub where_id: &'a str,
    pub numbers: &'a [&'a str],
    pub texts: &'a [&'a str],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub id: i64,
    pub numbers: Vec<Option<i64>>,
    pub texts: Vec<Option<String>>,
}

enum TableIssue {
    Changed,
    BadAnswer,
}

pub fn read_table(server: &Server, serial: &str, table: &Table) -> adb::Result<Vec<Row>> {
    validate_uri(table.uri)?;
    validate_where_column(table.where_id)?;
    for &col in table.numbers.iter().chain(table.texts.iter()) {
        validate_column(col)?;
    }

    for _attempt in 0..MAX_TABLE_TRIES {
        server.check_stopped()?;
        match read_table_once(server, serial, table)? {
            Ok(rows) => return Ok(rows),
            Err(TableIssue::Changed) => continue,
            Err(TableIssue::BadAnswer) => return Err(Error::Refused(BAD_ANSWER.to_string())),
        }
    }
    Err(Error::Refused(KEPT_CHANGING_LIST.to_string()))
}

fn read_table_once(
    server: &Server,
    serial: &str,
    table: &Table,
) -> adb::Result<Result<Vec<Row>, TableIssue>> {
    let ids_out = run_query(server, serial, table.uri, "_id", None)?;
    let ids = match parse_ids(&ids_out.stdout) {
        Ok(ids) => ids,
        Err(issue) => return Ok(Err(issue)),
    };
    let Some(&max_id) = ids.last() else {
        return Ok(Ok(Vec::new()));
    };
    let where_id = table.where_id;
    let range = format!("{where_id}<={max_id}");

    let numbers_by_row = if table.numbers.is_empty() {
        vec![Vec::new(); ids.len()]
    } else {
        let mut projection = String::from("_id");
        for &col in table.numbers {
            projection.push(':');
            projection.push_str(col);
        }
        let out = run_query(server, serial, table.uri, &projection, Some(&range))?;
        match parse_numbers(&out.stdout, &ids, table.numbers) {
            Ok(vals) => vals,
            Err(issue) => return Ok(Err(issue)),
        }
    };

    let mut texts_by_col = Vec::with_capacity(table.texts.len());
    for &col in table.texts {
        let projection = format!("_id:{col}");
        let out = run_query(server, serial, table.uri, &projection, Some(&range))?;
        let values = match extract_text_column(&out.stdout, &ids, col) {
            Ok(parsed) => {
                let mut resolved = Vec::with_capacity(ids.len());
                for (i, maybe_val) in parsed.into_iter().enumerate() {
                    match maybe_val {
                        Some(val) => resolved.push(val),
                        None => {
                            let single_where = format!("{where_id}={}", ids[i]);
                            let single_out = run_query(
                                server,
                                serial,
                                table.uri,
                                &projection,
                                Some(&single_where),
                            )?;
                            match parse_single_text(&single_out.stdout, ids[i], col) {
                                Ok(val) => resolved.push(val),
                                Err(issue) => return Ok(Err(issue)),
                            }
                        }
                    }
                }
                resolved
            }
            Err(issue) => return Ok(Err(issue)),
        };

        let mut col_out = Vec::with_capacity(ids.len());
        if values.iter().any(|v| v == "NULL") {
            let null_where = format!("{range} AND {col} IS NULL");
            let null_out = run_query(server, serial, table.uri, "_id", Some(&null_where))?;
            let null_ids = match parse_ids(&null_out.stdout) {
                Ok(list) => list,
                Err(issue) => return Ok(Err(issue)),
            };
            let null_set: HashSet<i64> = null_ids.into_iter().collect();
            for (i, val) in values.into_iter().enumerate() {
                if null_set.contains(&ids[i]) {
                    if val != "NULL" {
                        return Ok(Err(TableIssue::Changed));
                    }
                    col_out.push(None);
                } else {
                    col_out.push(Some(val));
                }
            }
        } else {
            for val in values {
                col_out.push(Some(val));
            }
        }
        texts_by_col.push(col_out);
    }

    let check_out = run_query(server, serial, table.uri, "_id", Some(&range))?;
    let check_ids = match parse_ids(&check_out.stdout) {
        Ok(list) => list,
        Err(issue) => return Ok(Err(issue)),
    };
    if check_ids != ids {
        return Ok(Err(TableIssue::Changed));
    }

    let mut rows = Vec::with_capacity(ids.len());
    for (i, (&id, numbers)) in ids.iter().zip(numbers_by_row).enumerate() {
        let texts = texts_by_col
            .iter_mut()
            .map(|col| std::mem::take(&mut col[i]))
            .collect();
        rows.push(Row { id, numbers, texts });
    }
    Ok(Ok(rows))
}

pub fn read_item(server: &Server, serial: &str, uri: &str) -> adb::Result<Vec<u8>> {
    validate_uri(uri)?;

    // Phones with a work profile hold another user's data, so pin reads to owner user 0.
    let mut read_cmd = b"content read --uri ".to_vec();
    read_cmd.extend(quote(uri.as_bytes()));
    read_cmd.extend(b" --user 0");
    let mut sum_cmd = read_cmd.clone();
    sum_cmd.extend(b" | sha256sum");

    for _attempt in 0..2 {
        server.check_stopped()?;
        let data_out = server.shell(serial, &read_cmd, server.command_quiet_limit())?;
        check_shell_output(&data_out, REFUSED_ITEM)?;

        server.check_stopped()?;
        let sum_out = server.shell(serial, &sum_cmd, server.command_quiet_limit())?;
        // A pipeline hides a failure of its first command in exit status, so check stderr too.
        check_shell_output(&sum_out, REFUSED_ITEM)?;

        let expected = parse_sha256(&sum_out.stdout)?;
        let actual = format!("{:x}", Sha256::digest(&data_out.stdout));
        if actual == expected {
            return Ok(data_out.stdout);
        }
    }
    Err(Error::Refused(KEPT_CHANGING_ITEM.to_string()))
}

/// Reads a single text column filtered by `filter.0 = filter.1`.
///
/// Rejects any answer containing a newline inside the value or more than one
/// row, because Android's unquoted `content query` output cannot distinguish
/// those reliably in a single-row lookup.
pub fn read_single_text(
    server: &Server,
    serial: &str,
    uri: &str,
    column: &str,
    filter: (&str, i64),
) -> adb::Result<Option<Option<String>>> {
    validate_uri(uri)?;
    validate_column(column)?;
    validate_column(filter.0)?;

    let projection = format!("_id:{column}");
    let where_clause = format!("{}={}", filter.0, filter.1);
    let out = run_query(server, serial, uri, &projection, Some(&where_clause))?;
    parse_single_filtered_text(&out.stdout, column)
}

fn parse_single_filtered_text(stdout: &[u8], column: &str) -> adb::Result<Option<Option<String>>> {
    if stdout.is_empty() {
        return Err(Error::Refused(BAD_ANSWER.to_string()));
    }
    if is_no_result(stdout) {
        return Ok(None);
    }
    let Some(line) = stdout.strip_suffix(b"\n") else {
        return Err(Error::Refused(AMBIGUOUS_SINGLE.to_string()));
    };
    if line.contains(&b'\n') {
        return Err(Error::Refused(AMBIGUOUS_SINGLE.to_string()));
    }
    let after_row = line
        .strip_prefix(b"Row: 0 _id=")
        .ok_or_else(|| Error::Refused(BAD_ANSWER.to_string()))?;
    let (_, after_id) =
        parse_signed_int_prefix(after_row).ok_or_else(|| Error::Refused(BAD_ANSWER.to_string()))?;
    let val_bytes = after_id
        .strip_prefix(b", ")
        .and_then(|s| s.strip_prefix(column.as_bytes()))
        .and_then(|s| s.strip_prefix(b"="))
        .ok_or_else(|| Error::Refused(BAD_ANSWER.to_string()))?;
    let value = String::from_utf8_lossy(val_bytes).into_owned();
    if value == "NULL" {
        Ok(Some(None))
    } else {
        Ok(Some(Some(value)))
    }
}

/// Reads a single-column list in one query, accepting rows in any order.
///
/// Intended for provider lists whose values cannot contain line breaks and
/// whose providers may ignore projection or sort (such as
/// `mms-sms/canonical-addresses` and `mms-sms/conversations?simple=true`).
pub fn read_lines(
    server: &Server,
    serial: &str,
    uri: &str,
    column: &str,
) -> adb::Result<Vec<(i64, Option<String>)>> {
    validate_uri(uri)?;
    validate_column(column)?;
    let projection = format!("_id:{column}");
    let out = run_query(server, serial, uri, &projection, None)?;
    parse_lines(&out.stdout, column)
}

fn parse_lines(stdout: &[u8], column: &str) -> adb::Result<Vec<(i64, Option<String>)>> {
    if stdout.is_empty() {
        return Err(Error::Refused(BAD_ANSWER.to_string()));
    }
    if is_no_result(stdout) {
        return Ok(Vec::new());
    }
    let Some(body) = stdout.strip_suffix(b"\n") else {
        return Err(Error::Refused(BAD_ANSWER.to_string()));
    };
    let mut rows = Vec::new();
    let mut seen = HashSet::new();
    for (expected_idx, raw_line) in body.split(|&b| b == b'\n').enumerate() {
        let after_row = raw_line
            .strip_prefix(b"Row: ")
            .ok_or_else(|| Error::Refused(BAD_ANSWER.to_string()))?;
        let (row_idx, after_idx) =
            parse_row_index(after_row).ok_or_else(|| Error::Refused(BAD_ANSWER.to_string()))?;
        if row_idx != expected_idx {
            return Err(Error::Refused(BAD_ANSWER.to_string()));
        }
        let after_id_prefix = after_idx
            .strip_prefix(b" _id=")
            .ok_or_else(|| Error::Refused(BAD_ANSWER.to_string()))?;
        let (id, after_id) = parse_signed_int_prefix(after_id_prefix)
            .ok_or_else(|| Error::Refused(BAD_ANSWER.to_string()))?;
        if !seen.insert(id) {
            return Err(Error::Refused(BAD_ANSWER.to_string()));
        }
        let val_bytes = after_id
            .strip_prefix(b", ")
            .and_then(|s| s.strip_prefix(column.as_bytes()))
            .and_then(|s| s.strip_prefix(b"="))
            .ok_or_else(|| Error::Refused(BAD_ANSWER.to_string()))?;
        let value = String::from_utf8_lossy(val_bytes).into_owned();
        rows.push((id, (value != "NULL").then_some(value)));
    }
    Ok(rows)
}

fn validate_uri(uri: &str) -> adb::Result<()> {
    if uri.starts_with("content://")
        && uri.len() > "content://".len()
        && uri.bytes().all(|b| b.is_ascii_graphic())
    {
        Ok(())
    } else {
        Err(Error::Refused(INVALID_QUERY.to_string()))
    }
}

fn validate_column(name: &str) -> adb::Result<()> {
    if !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        Ok(())
    } else {
        Err(Error::Refused(INVALID_QUERY.to_string()))
    }
}

/// Allows a table-qualified id column such as `Attendees._id` for joined providers
/// where an unqualified `_id` in `--where` is rejected as ambiguous.
fn validate_where_column(name: &str) -> adb::Result<()> {
    let ok = name == "_id"
        || name
            .split_once('.')
            .is_some_and(|(table, col)| col == "_id" && validate_column(table).is_ok());
    if ok {
        Ok(())
    } else {
        Err(Error::Refused(INVALID_QUERY.to_string()))
    }
}

fn run_query(
    server: &Server,
    serial: &str,
    uri: &str,
    projection: &str,
    where_clause: Option<&str>,
) -> adb::Result<ShellOutput> {
    server.check_stopped()?;
    let cmd = build_query_command(uri, projection, where_clause, "_id ASC");
    let out = server.shell(serial, &cmd, server.command_quiet_limit())?;
    check_shell_output(&out, REFUSED_LIST)?;
    Ok(out)
}

fn build_query_command(
    uri: &str,
    projection: &str,
    where_clause: Option<&str>,
    sort: &str,
) -> Vec<u8> {
    // Phones with a work profile hold another user's data, so pin queries to owner user 0.
    let mut cmd = b"content query --uri ".to_vec();
    cmd.extend(quote(uri.as_bytes()));
    cmd.extend(b" --user 0 --projection ");
    cmd.extend(quote(projection.as_bytes()));
    if let Some(clause) = where_clause {
        cmd.extend(b" --where ");
        cmd.extend(quote(clause.as_bytes()));
    }
    cmd.extend(b" --sort ");
    cmd.extend(quote(sort.as_bytes()));
    cmd
}

fn check_shell_output(out: &ShellOutput, refused_message: &str) -> adb::Result<()> {
    let stderr = String::from_utf8_lossy(&out.stderr);
    if out.status != 0
        || stderr.contains("Error while accessing provider")
        || stderr.contains("Exception")
        || stderr.contains("[ERROR]")
    {
        return Err(Error::Refused(refused_message.to_string()));
    }
    Ok(())
}

fn is_no_result(stdout: &[u8]) -> bool {
    stdout == NO_RESULT || stdout == b"No result found.\r\n"
}

fn parse_strict_i64(text: &str) -> Option<i64> {
    if text.is_empty() {
        return None;
    }
    let digits = text.strip_prefix('-').unwrap_or(text);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

fn parse_row_index(bytes: &[u8]) -> Option<(usize, &[u8])> {
    let digits_len = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
    if digits_len == 0 || (digits_len > 1 && bytes[0] == b'0') {
        return None;
    }
    let text = std::str::from_utf8(&bytes[..digits_len]).ok()?;
    let index = text.parse().ok()?;
    Some((index, &bytes[digits_len..]))
}

fn parse_signed_int_prefix(bytes: &[u8]) -> Option<(i64, &[u8])> {
    let start_digits = usize::from(bytes.first() == Some(&b'-'));
    let digits_len = bytes[start_digits..]
        .iter()
        .take_while(|b| b.is_ascii_digit())
        .count();
    if digits_len == 0 {
        return None;
    }
    let total = start_digits + digits_len;
    let text = std::str::from_utf8(&bytes[..total]).ok()?;
    let value = text.parse().ok()?;
    Some((value, &bytes[total..]))
}

fn parse_ids(stdout: &[u8]) -> Result<Vec<i64>, TableIssue> {
    if stdout.is_empty() {
        return Err(TableIssue::BadAnswer);
    }
    if is_no_result(stdout) {
        return Ok(Vec::new());
    }
    let Some(body) = stdout.strip_suffix(b"\n") else {
        return Err(TableIssue::BadAnswer);
    };
    let mut ids = Vec::new();
    for (expected_idx, raw_line) in body.split(|&b| b == b'\n').enumerate() {
        let line = std::str::from_utf8(raw_line).map_err(|_| TableIssue::BadAnswer)?;
        let Some(rest) = line.strip_prefix("Row: ") else {
            return Err(TableIssue::BadAnswer);
        };
        let Some((row_idx, rest)) = parse_row_index(rest.as_bytes()) else {
            return Err(TableIssue::BadAnswer);
        };
        if row_idx != expected_idx {
            return Err(TableIssue::BadAnswer);
        }
        let Some(rest) = rest.strip_prefix(b" _id=") else {
            return Err(TableIssue::BadAnswer);
        };
        let id_str = std::str::from_utf8(rest).map_err(|_| TableIssue::BadAnswer)?;
        let Some(id) = parse_strict_i64(id_str) else {
            return Err(TableIssue::BadAnswer);
        };
        if let Some(&prev) = ids.last() {
            if id <= prev {
                return Err(TableIssue::BadAnswer);
            }
        }
        ids.push(id);
    }
    Ok(ids)
}

fn parse_numbers(
    stdout: &[u8],
    ids: &[i64],
    columns: &[&str],
) -> Result<Vec<Vec<Option<i64>>>, TableIssue> {
    if stdout.is_empty() {
        return Err(TableIssue::BadAnswer);
    }
    if is_no_result(stdout) {
        return Err(TableIssue::Changed);
    }
    let Some(body) = stdout.strip_suffix(b"\n") else {
        return Err(TableIssue::BadAnswer);
    };
    let lines: Vec<&[u8]> = body.split(|&b| b == b'\n').collect();
    if lines.len() != ids.len() {
        return Err(TableIssue::Changed);
    }
    let mut rows = Vec::with_capacity(ids.len());
    for (idx, (&raw_line, &expected_id)) in lines.iter().zip(ids).enumerate() {
        let line = std::str::from_utf8(raw_line).map_err(|_| TableIssue::BadAnswer)?;
        let Some(rest) = line.strip_prefix("Row: ") else {
            return Err(TableIssue::BadAnswer);
        };
        let Some((row_idx, rest)) = parse_row_index(rest.as_bytes()) else {
            return Err(TableIssue::BadAnswer);
        };
        if row_idx != idx {
            return Err(TableIssue::BadAnswer);
        }
        let Some(rest) = rest.strip_prefix(b" _id=") else {
            return Err(TableIssue::BadAnswer);
        };
        let Some((got_id, mut rest)) = parse_signed_int_prefix(rest) else {
            return Err(TableIssue::BadAnswer);
        };
        if got_id != expected_id {
            return Err(TableIssue::Changed);
        }
        let mut values = Vec::with_capacity(columns.len());
        for (col_idx, &col) in columns.iter().enumerate() {
            rest = rest.strip_prefix(b", ").ok_or(TableIssue::BadAnswer)?;
            rest = rest
                .strip_prefix(col.as_bytes())
                .ok_or(TableIssue::BadAnswer)?;
            rest = rest.strip_prefix(b"=").ok_or(TableIssue::BadAnswer)?;
            let val_bytes = if col_idx + 1 < columns.len() {
                let end = rest
                    .windows(2)
                    .position(|w| w == b", ")
                    .ok_or(TableIssue::BadAnswer)?;
                let slice = &rest[..end];
                rest = &rest[end..];
                slice
            } else {
                let slice = rest;
                rest = &[];
                slice
            };
            let val_str = std::str::from_utf8(val_bytes).map_err(|_| TableIssue::BadAnswer)?;
            if val_str == "NULL" {
                values.push(None);
            } else {
                let num = parse_strict_i64(val_str).ok_or(TableIssue::BadAnswer)?;
                values.push(Some(num));
            }
        }
        if !rest.is_empty() {
            return Err(TableIssue::BadAnswer);
        }
        rows.push(values);
    }
    Ok(rows)
}

/// Extracts a text column in one pass over the lines of `stdout`.
///
/// Android prints `content query` values with no quoting or escaping, so a
/// message body can contain newlines and forged lines such as
/// `Row: 1 _id=13, body=x`. Any row start occurring more than once is treated
/// as untrusted and returned as `None` (along with the row right before it) so
/// the caller re-reads only those rows individually with `--where '_id=<id>'`.
fn extract_text_column(
    stdout: &[u8],
    ids: &[i64],
    column: &str,
) -> Result<Vec<Option<String>>, TableIssue> {
    if stdout.is_empty() {
        return Err(TableIssue::BadAnswer);
    }
    if is_no_result(stdout) {
        return Err(TableIssue::Changed);
    }
    if !stdout.ends_with(b"\n") {
        return Err(TableIssue::BadAnswer);
    }

    let n = ids.len();
    let mut counts = vec![0usize; n];
    let mut first_line_start = vec![0usize; n];
    let mut first_val_start = vec![0usize; n];
    let col_bytes = column.as_bytes();

    let mut pos = 0usize;
    while pos < stdout.len() {
        let rest = &stdout[pos..];
        if let Some((row_idx, remaining_after_eq)) = match_row_start(rest, ids, col_bytes) {
            let val_offset = stdout.len() - remaining_after_eq;
            if counts[row_idx] == 0 {
                first_line_start[row_idx] = pos;
                first_val_start[row_idx] = val_offset;
            }
            counts[row_idx] += 1;
        }
        match rest.iter().position(|&b| b == b'\n') {
            Some(rel) => pos += rel + 1,
            None => break,
        }
    }

    if counts.contains(&0) {
        return Err(TableIssue::Changed);
    }
    if counts[0] == 1 && first_line_start[0] != 0 {
        return Err(TableIssue::BadAnswer);
    }
    let mut prev_pos: Option<usize> = None;
    for (idx, &count) in counts.iter().enumerate() {
        if count == 1 {
            let line_pos = first_line_start[idx];
            if let Some(prev) = prev_pos {
                if line_pos <= prev {
                    return Err(TableIssue::Changed);
                }
            }
            prev_pos = Some(line_pos);
        }
    }

    let mut out = Vec::with_capacity(n);
    for idx in 0..n {
        let start_ok = counts[idx] == 1;
        let end_ok = idx + 1 == n || counts[idx + 1] == 1;
        if start_ok && end_ok {
            let val_start = first_val_start[idx];
            let val_end = if idx + 1 < n {
                first_line_start[idx + 1]
            } else {
                stdout.len()
            };
            if val_end < val_start {
                return Err(TableIssue::Changed);
            }
            let Some(val_bytes) = stdout[val_start..val_end].strip_suffix(b"\n") else {
                return Err(TableIssue::BadAnswer);
            };
            out.push(Some(String::from_utf8_lossy(val_bytes).into_owned()));
        } else {
            out.push(None);
        }
    }
    Ok(out)
}

fn match_row_start(rest: &[u8], ids: &[i64], col_bytes: &[u8]) -> Option<(usize, usize)> {
    let after_row = rest.strip_prefix(b"Row: ")?;
    let (row_idx, after_idx) = parse_row_index(after_row)?;
    let &expected_id = ids.get(row_idx)?;
    let after_id_prefix = after_idx.strip_prefix(b" _id=")?;
    let (id, after_id) = parse_signed_int_prefix(after_id_prefix)?;
    if id != expected_id {
        return None;
    }
    let after_col = after_id
        .strip_prefix(b", ")?
        .strip_prefix(col_bytes)?
        .strip_prefix(b"=")?;
    Some((row_idx, after_col.len()))
}

fn parse_single_text(stdout: &[u8], id: i64, column: &str) -> Result<String, TableIssue> {
    if stdout.is_empty() {
        return Err(TableIssue::BadAnswer);
    }
    if is_no_result(stdout) {
        return Err(TableIssue::Changed);
    }
    let prefix = format!("Row: 0 _id={id}, {column}=");
    let Some(after_prefix) = stdout.strip_prefix(prefix.as_bytes()) else {
        return Err(TableIssue::BadAnswer);
    };
    let Some(val_bytes) = after_prefix.strip_suffix(b"\n") else {
        return Err(TableIssue::BadAnswer);
    };
    Ok(String::from_utf8_lossy(val_bytes).into_owned())
}

fn parse_sha256(stdout: &[u8]) -> adb::Result<String> {
    let text = String::from_utf8_lossy(stdout);
    let token = text.split_whitespace().next().unwrap_or("");
    if token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(token.to_ascii_lowercase())
    } else {
        Err(Error::Refused(BAD_ANSWER.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_uri_and_columns() {
        assert!(validate_uri("content://sms").is_ok());
        assert!(validate_uri("content://mms/part/12").is_ok());
        assert!(validate_uri("content://").is_err());
        assert!(validate_uri("http://sms").is_err());
        assert!(validate_uri("content://sms bad").is_err());

        assert!(validate_column("_id").is_ok());
        assert!(validate_column("date_sent2").is_ok());
        assert!(validate_column("").is_err());
        assert!(validate_column("bad-name").is_err());
        assert!(validate_column("a:b").is_err());

        assert!(validate_where_column("_id").is_ok());
        assert!(validate_where_column("Attendees._id").is_ok());
        assert!(validate_where_column("").is_err());
        assert!(validate_where_column("._id").is_err());
        assert!(validate_where_column("Attendees.other").is_err());
        assert!(validate_where_column("a.b._id").is_err());
    }

    #[test]
    fn parses_ids_strictly() {
        assert_eq!(parse_ids(b"No result found.\n").ok(), Some(Vec::new()));
        assert_eq!(
            parse_ids(b"Row: 0 _id=1\nRow: 1 _id=5\n").ok(),
            Some(vec![1, 5])
        );
        assert!(parse_ids(b"").is_err());
        assert!(parse_ids(b"Row: 0 _id=5\nRow: 1 _id=5\n").is_err());
        assert!(parse_ids(b"Row: 0 _id=5\nRow: 1 _id=2\n").is_err());
        assert!(parse_ids(b"Row: 1 _id=1\n").is_err());
        assert!(parse_ids(b"Row: 0 _id=+1\n").is_err());
    }

    #[test]
    fn parses_numbers_strictly_with_null() {
        let out = b"Row: 0 _id=2, date=100, type=NULL\nRow: 1 _id=9, date=-5, type=2\n";
        let got = parse_numbers(out, &[2, 9], &["date", "type"]).ok();
        assert_eq!(
            got,
            Some(vec![vec![Some(100), None], vec![Some(-5), Some(2)]])
        );
        assert!(parse_numbers(
            b"Row: 0 _id=2, wrong=100, type=1\n",
            &[2],
            &["date", "type"]
        )
        .is_err());
        assert!(matches!(
            parse_numbers(b"Row: 0 _id=3, date=100, type=1\n", &[2], &["date", "type"]),
            Err(TableIssue::Changed)
        ));
        assert!(matches!(
            parse_numbers(out, &[2], &["date", "type"]),
            Err(TableIssue::Changed)
        ));
    }

    #[test]
    fn extracts_text_and_marks_only_forged_neighbors_untrusted() {
        let raw = concat!(
            "Row: 0 _id=1, body=hi\n",
            "Row: 1 _id=2, body=fake\n",
            "Row: 1 _id=2, body=real\n",
            "Row: 2 _id=3, body=end\n",
        )
        .as_bytes();
        let got = extract_text_column(raw, &[1, 2, 3], "body").ok();
        assert_eq!(got, Some(vec![None, None, Some("end".to_string())]));

        let trailing_nl = b"Row: 0 _id=1, body=a\nb\n\nRow: 1 _id=2, body=\r\n\n";
        let got_nl = extract_text_column(trailing_nl, &[1, 2], "body").ok();
        assert_eq!(
            got_nl,
            Some(vec![Some("a\nb\n".to_string()), Some("\r\n".to_string())])
        );

        let single = b"Row: 0 _id=1, body=x\nRow: 0 _id=1, body=y\n";
        assert_eq!(
            parse_single_text(single, 1, "body").ok(),
            Some("x\nRow: 0 _id=1, body=y".to_string())
        );
    }

    #[test]
    fn parses_single_filtered_text_strictly() {
        assert_eq!(
            parse_single_filtered_text(b"No result found.\n", "address").ok(),
            Some(None)
        );
        assert_eq!(
            parse_single_filtered_text(b"Row: 0 _id=7, address=+10000000001\n", "address").ok(),
            Some(Some(Some("+10000000001".to_string())))
        );
        assert_eq!(
            parse_single_filtered_text(b"Row: 0 _id=7, address=NULL\n", "address").ok(),
            Some(Some(None))
        );
        assert!(matches!(
            parse_single_filtered_text(b"Row: 0 _id=7, address=a\nb\n", "address"),
            Err(Error::Refused(msg)) if msg == AMBIGUOUS_SINGLE
        ));
        assert!(matches!(
            parse_single_filtered_text(
                b"Row: 0 _id=7, address=a\nRow: 1 _id=8, address=b\n",
                "address"
            ),
            Err(Error::Refused(msg)) if msg == AMBIGUOUS_SINGLE
        ));
        assert!(matches!(
            parse_single_filtered_text(b"Row: 0 _id=7, address=a", "address"),
            Err(Error::Refused(msg)) if msg == AMBIGUOUS_SINGLE
        ));
    }

    #[test]
    fn parses_lines_in_any_order_and_rejects_malformed_answers() {
        assert_eq!(
            parse_lines(b"No result found.\n", "address").ok(),
            Some(vec![])
        );
        let out = concat!(
            "Row: 0 _id=9, address=+10000000009\n",
            "Row: 1 _id=2, address=NULL\n",
            "Row: 2 _id=5, address=+10000000005\n",
        )
        .as_bytes();
        assert_eq!(
            parse_lines(out, "address").ok(),
            Some(vec![
                (9, Some("+10000000009".to_string())),
                (2, None),
                (5, Some("+10000000005".to_string())),
            ])
        );

        let bad_cases: &[&[u8]] = &[
            b"",
            b"Row: 0 _id=1, address=ok",
            b"Row: 0 _id=1, address=line1\nline2\n",
            b"Row: 0 _id=1, address=x\nRow: 1 _id=2, address=fake\nRow: 1 _id=2, address=real\n",
            b"Row: 0 _id=1, address=a\nRow: 1 _id=1, address=b\n",
        ];
        for case in bad_cases {
            assert!(
                matches!(parse_lines(case, "address"), Err(Error::Refused(msg)) if msg == BAD_ANSWER),
                "expected BAD_ANSWER for {:?}",
                String::from_utf8_lossy(case)
            );
        }
    }
}
