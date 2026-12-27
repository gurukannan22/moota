pub mod calendar;
pub mod calls;
pub mod contacts;
pub mod ical;
mod lines;
pub mod messages;
pub mod save;
pub mod vcard;

use crate::adb::{self, Error, Server};
use crate::content::{read_table, Row, Table};
use std::collections::{BTreeSet, HashSet};

const KEPT_CHANGING: &str = "this list kept changing on the phone while it was being read";
const MAX_PAIR_TRIES: usize = 3;

/// Reads a parent table and a child table whose first number column references parent ids.
///
/// Retries up to 3 times while the set of missing parent ids changes. If the exact same
/// non-empty missing set repeats on two consecutive reads, accepts both tables and reports
/// `true` so one odd row never fails the whole read.
pub(super) fn read_linked_tables(
    server: &Server,
    serial: &str,
    parents: &Table<'_>,
    children: &Table<'_>,
    include_child: impl Fn(&Row) -> bool,
) -> adb::Result<(Vec<Row>, Vec<Row>, bool)> {
    let mut prev_missing: Option<BTreeSet<i64>> = None;
    for _attempt in 0..MAX_PAIR_TRIES {
        server.check_stopped()?;
        let parent_rows = read_table(server, serial, parents)?;
        let child_rows = read_table(server, serial, children)?;
        let known_ids: HashSet<i64> = parent_rows.iter().map(|r| r.id).collect();
        let missing: BTreeSet<i64> = child_rows
            .iter()
            .filter(|row| include_child(row))
            .filter_map(|row| row.numbers.first().copied().flatten())
            .filter(|pid| !known_ids.contains(pid))
            .collect();
        if missing.is_empty() {
            return Ok((parent_rows, child_rows, false));
        }
        if prev_missing.as_ref() == Some(&missing) {
            return Ok((parent_rows, child_rows, true));
        }
        prev_missing = Some(missing);
    }
    Err(Error::Refused(KEPT_CHANGING.to_string()))
}
