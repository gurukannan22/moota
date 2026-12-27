//! Reads call history through Android's `content://call_log/calls` provider.

use crate::adb::{self, Server};
use crate::content::{read_table, Table};
use serde::{Deserialize, Serialize};

const CALLS_URI: &str = "content://call_log/calls";
// CallLog.Calls.FEATURES_VIDEO is bit 0 (mask 1).
const FEATURES_VIDEO: i64 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Direction {
    Received,
    Made,
    Missed,
    Voicemail,
    Declined,
    Blocked,
    AnsweredElsewhere,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Presentation {
    Shown,
    Hidden,
    Unknown,
    Payphone,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Call {
    pub id: i64,
    pub date: i64,
    pub duration: i64,
    pub direction: Direction,
    pub number_presentation: Presentation,
    pub video: bool,
    pub read: Option<bool>,
    pub number: Option<String>,
    pub post_dial_digits: Option<String>,
    pub via_number: Option<String>,
    pub name: Option<String>,
    pub number_label: Option<String>,
    pub country_iso: Option<String>,
    pub geocoded_location: Option<String>,
    pub subscription_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Calls {
    pub items: Vec<Call>,
    pub problems: Vec<String>,
}

pub fn read_calls(server: &Server, serial: &str) -> adb::Result<Calls> {
    // Request only older, widely supported columns so older phones do not refuse the whole list.
    // Android leaves voicemail entries out of `content://call_log/calls`.
    let rows = read_table(
        server,
        serial,
        &Table {
            uri: CALLS_URI,
            where_id: "_id",
            numbers: &[
                "date",
                "duration",
                "type",
                "presentation",
                "features",
                "is_read",
            ],
            texts: &[
                "number",
                "post_dial_digits",
                "via_number",
                "name",
                "numberlabel",
                "countryiso",
                "geocoded_location",
                "subscription_id",
            ],
        },
    )?;

    let mut items = Vec::with_capacity(rows.len());
    let mut bad_dates = 0usize;

    for row in rows {
        let date = match row.numbers.first().copied().flatten() {
            Some(ms) => ms,
            None => {
                bad_dates += 1;
                0
            }
        };
        let duration = row.numbers.get(1).copied().flatten().unwrap_or(0);
        let direction = direction_from_code(row.numbers.get(2).copied().flatten());
        let number_presentation = presentation_from_code(row.numbers.get(3).copied().flatten());
        let features = row.numbers.get(4).copied().flatten().unwrap_or(0);
        let video = (features & FEATURES_VIDEO) != 0;
        let read = row.numbers.get(5).copied().flatten().map(|v| v != 0);

        let text =
            |idx: usize| -> Option<String> { non_empty(row.texts.get(idx).cloned().flatten()) };

        items.push(Call {
            id: row.id,
            date,
            duration,
            direction,
            number_presentation,
            video,
            read,
            number: text(0),
            post_dial_digits: text(1),
            via_number: text(2),
            name: text(3),
            number_label: text(4),
            country_iso: text(5),
            geocoded_location: text(6),
            subscription_id: text(7),
        });
    }

    items.sort_by_key(|c| (c.date, c.id));

    let mut problems = Vec::new();
    if bad_dates == 1 {
        problems.push("1 call had an invalid date and was saved with no date.".to_string());
    } else if bad_dates > 1 {
        problems.push(format!(
            "{bad_dates} calls had an invalid date and were saved with no date."
        ));
    }

    Ok(Calls { items, problems })
}

fn direction_from_code(code: Option<i64>) -> Direction {
    match code {
        Some(1) => Direction::Received,
        Some(2) => Direction::Made,
        Some(3) => Direction::Missed,
        Some(4) => Direction::Voicemail,
        Some(5) => Direction::Declined,
        Some(6) => Direction::Blocked,
        Some(7) => Direction::AnsweredElsewhere,
        _ => Direction::Other,
    }
}

fn presentation_from_code(code: Option<i64>) -> Presentation {
    match code {
        Some(1) => Presentation::Shown,
        Some(2) => Presentation::Hidden,
        Some(3) => Presentation::Unknown,
        Some(4) => Presentation::Payphone,
        _ => Presentation::Unknown,
    }
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn call_json_uses_camel_case_fields_and_round_trips() {
        let call = Call {
            id: 42,
            date: 1_700_000_000_000,
            duration: 95,
            direction: Direction::AnsweredElsewhere,
            number_presentation: Presentation::Payphone,
            video: true,
            read: Some(false),
            number: Some("+10000000042".into()),
            post_dial_digits: Some(",123".into()),
            via_number: Some("+10000000001".into()),
            name: Some("Ada Lovelace".into()),
            number_label: Some("Work".into()),
            country_iso: Some("GB".into()),
            geocoded_location: Some("London".into()),
            subscription_id: Some("sub1".into()),
        };

        let expected = serde_json::json!({
            "id": 42,
            "date": 1_700_000_000_000i64,
            "duration": 95,
            "direction": "answeredElsewhere",
            "numberPresentation": "payphone",
            "video": true,
            "read": false,
            "number": "+10000000042",
            "postDialDigits": ",123",
            "viaNumber": "+10000000001",
            "name": "Ada Lovelace",
            "numberLabel": "Work",
            "countryIso": "GB",
            "geocodedLocation": "London",
            "subscriptionId": "sub1"
        });

        let value = serde_json::to_value(&call).unwrap();
        assert_eq!(value, expected);
        let decoded: Call = serde_json::from_value(value).unwrap();
        assert_eq!(decoded, call);
    }
}
