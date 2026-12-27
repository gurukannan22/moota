//! Formats calendar data as RFC 5545 iCalendar (`.ics`) with bundled VTIMEZONE blocks.

use crate::personal::calendar::{
    AccessLevel, AttendeeStatus, Availability, Calendar, Calendars, Event, EventStatus,
};
use crate::personal::lines::{escape_text, write_line};
use jiff::civil::{Date, DateTime};
use jiff::tz::{Offset, TimeZone};
use jiff::{Timestamp, Zoned};
use std::collections::{BTreeMap, HashMap};
use std::io::{self, Write};

const SECONDS_PER_MINUTE: u64 = 60;
const SECONDS_PER_HOUR: u64 = 3_600;
const SECONDS_PER_DAY: u64 = 86_400;
const DAYS_PER_WEEK: u64 = 7;

struct ZoneSpan {
    tz: TimeZone,
    min_ms: i64,
    max_ms: i64,
}

impl ZoneSpan {
    fn include(&mut self, ms: i64) {
        self.min_ms = self.min_ms.min(ms);
        self.max_ms = self.max_ms.max(ms);
    }
}

struct EventPlan {
    uid: String,
    recurrence_id: Option<String>,
    dtstart_line: String,
    dtend_or_duration: Option<String>,
    rule_lines: Vec<String>,
}

#[derive(PartialEq, Eq)]
enum DateValueGroup {
    Date,
    TimedUtc,
    TimedZone(String),
}

/// The named zone a date list is written in, if any, and its values.
type ParsedDateList<'a> = (Option<(&'a str, TimeZone)>, Vec<ParsedDateValue>);

enum ParsedDateValue {
    Date(String),
    TimedFloating(String, DateTime),
    TimedUtc(String),
}

/// Writes one `VCALENDAR` containing every writable event and every `VTIMEZONE` it uses.
///
/// `dtstamp_ms` is passed in explicitly so output is reproducible without reading the clock.
/// Returns plain-word problems for unreadable times, durations, unknown time zones, or unsafe
/// repeat rules left out.
pub fn write_calendar(
    out: &mut dyn Write,
    calendars: &Calendars,
    dtstamp_ms: i64,
) -> io::Result<Vec<String>> {
    let dtstamp_ts = timestamp_from_ms(dtstamp_ms)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid DTSTAMP time"))?;

    let cal_by_id: HashMap<i64, &Calendar> =
        calendars.calendars.iter().map(|c| (c.id, c)).collect();
    let events_by_id: HashMap<i64, &Event> = calendars
        .events
        .iter()
        .filter(|e| e.dtstart.and_then(timestamp_from_ms).is_some())
        .map(|e| (e.id, e))
        .collect();

    let mut used_zones: BTreeMap<String, ZoneSpan> = BTreeMap::new();
    let mut plans: Vec<(&Event, EventPlan)> = Vec::new();
    let mut unknown_zone_events = 0usize;
    let mut bad_rules = 0usize;
    let mut bad_starts = 0usize;
    let mut bad_durations = 0usize;

    for event in &calendars.events {
        let Some(dtstart_ms) = event.dtstart else {
            continue;
        };
        let Some(dtstart_ts) = timestamp_from_ms(dtstart_ms) else {
            bad_starts += 1;
            continue;
        };

        let cal_tz = event
            .calendar_id
            .and_then(|cid| cal_by_id.get(&cid))
            .and_then(|c| c.timezone.as_deref());
        let orig = event
            .original_id
            .and_then(|oid| events_by_id.get(&oid).copied())
            .filter(|_| {
                event
                    .original_instance_time
                    .and_then(timestamp_from_ms)
                    .is_some()
            });

        let repeating = is_repeating(event);
        let mut unknown_zone_for_event = false;

        let event_tz_name = event.timezone.as_deref().or(cal_tz).or_else(|| {
            orig.and_then(|o| {
                o.timezone.as_deref().or_else(|| {
                    o.calendar_id
                        .and_then(|cid| cal_by_id.get(&cid))
                        .and_then(|c| c.timezone.as_deref())
                })
            })
        });

        let use_local_zone = !event.all_day && (repeating || orig.is_some());
        let resolved_zone = if use_local_zone {
            match lookup_zone(event_tz_name) {
                Some((name, tz)) => Some((name.to_string(), tz)),
                None => {
                    unknown_zone_for_event = true;
                    None
                }
            }
        } else {
            None
        };

        if let Some((ref name, ref tz)) = resolved_zone {
            if !in_valid_year(dtstart_ts, tz) {
                bad_starts += 1;
                continue;
            }
            record_zone(&mut used_zones, name, tz.clone(), dtstart_ms);
        }

        let dtstart_line = format_dt_prop("DTSTART", dtstart_ts, event.all_day, &resolved_zone);
        let dtend_or_duration = if let Some(end_ms) = event.dtend {
            match timestamp_from_ms(end_ms) {
                Some(end_ts) if is_valid_end(dtstart_ts, end_ts, event.all_day) => {
                    if let Some((ref name, ref tz)) = resolved_zone {
                        if in_valid_year(end_ts, tz) {
                            record_zone(&mut used_zones, name, tz.clone(), end_ms);
                            Some(format_dt_prop(
                                "DTEND",
                                end_ts,
                                event.all_day,
                                &resolved_zone,
                            ))
                        } else {
                            None
                        }
                    } else {
                        Some(format_dt_prop(
                            "DTEND",
                            end_ts,
                            event.all_day,
                            &resolved_zone,
                        ))
                    }
                }
                _ => None,
            }
        } else if let Some(raw_dur) = event.duration.as_deref() {
            match normalize_duration(raw_dur, event.all_day) {
                Some(dur) => Some(format!("DURATION:{dur}")),
                None => {
                    bad_durations += 1;
                    None
                }
            }
        } else {
            None
        };

        let (uid, recurrence_id) = match (orig, event.original_instance_time) {
            (Some(orig_event), Some(orig_ms)) => {
                if let Some(orig_ts) = timestamp_from_ms(orig_ms) {
                    let rec_id = if orig_event.all_day {
                        format!("RECURRENCE-ID;VALUE=DATE:{}", format_utc_date(orig_ts))
                    } else if is_repeating(orig_event) {
                        let orig_tz_name = orig_event.timezone.as_deref().or_else(|| {
                            orig_event
                                .calendar_id
                                .and_then(|cid| cal_by_id.get(&cid))
                                .and_then(|c| c.timezone.as_deref())
                        });
                        match lookup_zone(orig_tz_name) {
                            Some((name, tz)) if in_valid_year(orig_ts, &tz) => {
                                record_zone(&mut used_zones, name, tz.clone(), orig_ms);
                                format!(
                                    "RECURRENCE-ID;TZID={name}:{}",
                                    format_local_datetime(orig_ts, &tz)
                                )
                            }
                            _ => {
                                unknown_zone_for_event = true;
                                format!("RECURRENCE-ID:{}", format_utc_datetime(orig_ts))
                            }
                        }
                    } else {
                        format!("RECURRENCE-ID:{}", format_utc_datetime(orig_ts))
                    };
                    (event_uid(orig_event), Some(rec_id))
                } else {
                    (event_uid(event), None)
                }
            }
            _ => (event_uid(event), None),
        };

        if unknown_zone_for_event {
            unknown_zone_events += 1;
        }

        let mut rule_lines = Vec::new();
        collect_recur_prop(
            &mut rule_lines,
            "RRULE",
            event.rrule.as_deref(),
            event.all_day,
            &mut bad_rules,
        );
        collect_recur_prop(
            &mut rule_lines,
            "EXRULE",
            event.exrule.as_deref(),
            event.all_day,
            &mut bad_rules,
        );
        collect_date_list_prop(
            &mut rule_lines,
            "RDATE",
            event.rdate.as_deref(),
            event.all_day,
            &mut used_zones,
            &mut bad_rules,
        );
        collect_date_list_prop(
            &mut rule_lines,
            "EXDATE",
            event.exdate.as_deref(),
            event.all_day,
            &mut used_zones,
            &mut bad_rules,
        );

        plans.push((
            event,
            EventPlan {
                uid,
                recurrence_id,
                dtstart_line,
                dtend_or_duration,
                rule_lines,
            },
        ));
    }

    write_line(out, "BEGIN:VCALENDAR")?;
    write_line(out, "VERSION:2.0")?;
    write_line(out, "PRODID:-//Moota//Phone backup//EN")?;

    for (tzid, span) in &used_zones {
        write_vtimezone(out, tzid, span, dtstamp_ts)?;
    }

    let dtstamp = format!("DTSTAMP:{}", format_utc_datetime(dtstamp_ts));
    for (event, plan) in plans {
        write_line(out, "BEGIN:VEVENT")?;
        write_line(out, &format!("UID:{}", escape_text(&plan.uid)))?;
        write_line(out, &dtstamp)?;
        if let Some(rec_id) = &plan.recurrence_id {
            write_line(out, rec_id)?;
        }
        write_line(out, &plan.dtstart_line)?;
        if let Some(end_or_dur) = &plan.dtend_or_duration {
            write_line(out, end_or_dur)?;
        }
        for line in &plan.rule_lines {
            write_line(out, line)?;
        }

        if let Some(status) = event.status {
            let value = match status {
                EventStatus::Tentative => "TENTATIVE",
                EventStatus::Confirmed => "CONFIRMED",
                EventStatus::Cancelled => "CANCELLED",
            };
            write_line(out, &format!("STATUS:{value}"))?;
        }
        if event.availability == Some(Availability::Free) {
            write_line(out, "TRANSP:TRANSPARENT")?;
        }
        if let Some(level) = event.access_level {
            let class = match level {
                AccessLevel::Confidential => Some("CONFIDENTIAL"),
                AccessLevel::Private => Some("PRIVATE"),
                AccessLevel::Public => Some("PUBLIC"),
                AccessLevel::Default => None,
            };
            if let Some(value) = class {
                write_line(out, &format!("CLASS:{value}"))?;
            }
        }
        if let Some(title) = event.title.as_deref() {
            write_line(out, &format!("SUMMARY:{}", escape_text(title)))?;
        }
        if let Some(description) = event.description.as_deref() {
            write_line(out, &format!("DESCRIPTION:{}", escape_text(description)))?;
        }
        if let Some(location) = event.location.as_deref() {
            write_line(out, &format!("LOCATION:{}", escape_text(location)))?;
        }
        if let Some(cal_name) = event
            .calendar_id
            .and_then(|cid| cal_by_id.get(&cid))
            .and_then(|c| c.display_name.as_deref())
        {
            write_line(out, &format!("CATEGORIES:{}", escape_text(cal_name)))?;
        }
        if let Some(organizer) = event.organizer.as_deref().filter(|a| is_valid_email(a)) {
            write_line(out, &format!("ORGANIZER:mailto:{organizer}"))?;
        }
        for attendee in &event.attendees {
            let Some(email) = attendee.email.as_deref().filter(|a| is_valid_email(a)) else {
                continue;
            };
            let mut params = Vec::new();
            if let Some(cn) = attendee.name.as_deref().and_then(quote_param) {
                params.push(format!("CN={cn}"));
            }
            if let Some(status) = attendee.status {
                let partstat = match status {
                    AttendeeStatus::Accepted => Some("ACCEPTED"),
                    AttendeeStatus::Declined => Some("DECLINED"),
                    AttendeeStatus::Invited => Some("NEEDS-ACTION"),
                    AttendeeStatus::Tentative => Some("TENTATIVE"),
                    AttendeeStatus::None => None,
                };
                if let Some(value) = partstat {
                    params.push(format!("PARTSTAT={value}"));
                }
            }
            if params.is_empty() {
                write_line(out, &format!("ATTENDEE:mailto:{email}"))?;
            } else {
                write_line(
                    out,
                    &format!("ATTENDEE;{}:mailto:{email}", params.join(";")),
                )?;
            }
        }
        for reminder in &event.reminders {
            // -1 means the calendar's default reminder, which we do not know.
            if reminder.minutes < 0 {
                continue;
            }
            write_line(out, "BEGIN:VALARM")?;
            write_line(out, "ACTION:DISPLAY")?;
            write_line(out, "DESCRIPTION:Reminder")?;
            write_line(out, &format!("TRIGGER:-PT{}M", reminder.minutes))?;
            write_line(out, "END:VALARM")?;
        }
        write_line(out, "END:VEVENT")?;
    }

    write_line(out, "END:VCALENDAR")?;

    let mut problems = Vec::new();
    if bad_starts == 1 {
        problems
            .push("1 event had a start time that could not be read and was not saved.".to_string());
    } else if bad_starts > 1 {
        problems.push(format!(
            "{bad_starts} events had a start time that could not be read and were not saved."
        ));
    }
    if bad_durations == 1 {
        problems.push(
            "1 event had a length that could not be read, so it was saved without one.".to_string(),
        );
    } else if bad_durations > 1 {
        problems.push(format!(
            "{bad_durations} events had a length that could not be read, so they were saved without one."
        ));
    }
    if unknown_zone_events == 1 {
        problems.push(
            "1 repeating event used an unknown time zone, so it was saved in UTC and its times may be off by an hour when clocks change."
                .to_string(),
        );
    } else if unknown_zone_events > 1 {
        problems.push(format!(
            "{unknown_zone_events} repeating events used an unknown time zone, so they were saved in UTC and their times may be off by an hour when clocks change."
        ));
    }
    if bad_rules == 1 {
        problems.push("1 calendar repeat rule could not be saved safely.".to_string());
    } else if bad_rules > 1 {
        problems.push(format!(
            "{bad_rules} calendar repeat rules could not be saved safely."
        ));
    }

    Ok(problems)
}

fn is_repeating(event: &Event) -> bool {
    event.rrule.is_some() || event.rdate.is_some()
}

fn event_uid(event: &Event) -> String {
    event
        .uid2445
        .clone()
        .unwrap_or_else(|| format!("moota-{}@phone", event.id))
}

fn lookup_zone(name: Option<&str>) -> Option<(&str, TimeZone)> {
    let zone_name = name?;
    // Android uses `Etc/Unknown` when a zone is unset, and jiff accepts it as a valid alias.
    if zone_name.eq_ignore_ascii_case("Etc/Unknown") {
        return None;
    }
    TimeZone::get(zone_name).ok().map(|tz| (zone_name, tz))
}

fn record_zone(used: &mut BTreeMap<String, ZoneSpan>, name: &str, tz: TimeZone, ms: i64) {
    used.entry(name.to_string())
        .and_modify(|span| span.include(ms))
        .or_insert(ZoneSpan {
            tz,
            min_ms: ms,
            max_ms: ms,
        });
}

fn timestamp_from_ms(ms: i64) -> Option<Timestamp> {
    let ts = Timestamp::from_millisecond(ms).ok()?;
    let year = ts.to_zoned(TimeZone::UTC).year();
    (1..=9999).contains(&year).then_some(ts)
}

fn in_valid_year(ts: Timestamp, tz: &TimeZone) -> bool {
    let year = ts.to_zoned(tz.clone()).year();
    (1..=9999).contains(&year)
}

fn is_valid_end(start_ts: Timestamp, end_ts: Timestamp, all_day: bool) -> bool {
    if all_day {
        end_ts.to_zoned(TimeZone::UTC).date() > start_ts.to_zoned(TimeZone::UTC).date()
    } else {
        end_ts > start_ts
    }
}

fn format_dt_prop(
    prop: &str,
    ts: Timestamp,
    all_day: bool,
    zone: &Option<(String, TimeZone)>,
) -> String {
    if all_day {
        format!("{prop};VALUE=DATE:{}", format_utc_date(ts))
    } else if let Some((name, tz)) = zone {
        format!("{prop};TZID={name}:{}", format_local_datetime(ts, tz))
    } else {
        format!("{prop}:{}", format_utc_datetime(ts))
    }
}

fn format_utc_date(ts: Timestamp) -> String {
    let z = ts.to_zoned(TimeZone::UTC);
    format!("{:04}{:02}{:02}", z.year(), z.month(), z.day())
}

fn format_utc_datetime(ts: Timestamp) -> String {
    let z = ts.to_zoned(TimeZone::UTC);
    format!("{}Z", format_zoned_datetime(&z))
}

fn format_local_datetime(ts: Timestamp, tz: &TimeZone) -> String {
    let z = ts.to_zoned(tz.clone());
    format_zoned_datetime(&z)
}

fn format_zoned_datetime(z: &Zoned) -> String {
    format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}",
        z.year(),
        z.month(),
        z.day(),
        z.hour(),
        z.minute(),
        z.second()
    )
}

fn format_offset(offset: Offset) -> String {
    let total = offset.seconds();
    let sign = if total < 0 { '-' } else { '+' };
    let abs = total.unsigned_abs();
    let hours = abs / 3600;
    let minutes = (abs % 3600) / 60;
    let seconds = abs % 60;
    if seconds == 0 {
        format!("{sign}{hours:02}{minutes:02}")
    } else {
        format!("{sign}{hours:02}{minutes:02}{seconds:02}")
    }
}

fn write_vtimezone(
    out: &mut dyn Write,
    tzid: &str,
    span: &ZoneSpan,
    dtstamp_ts: Timestamp,
) -> io::Result<()> {
    let Some(min_ts) = timestamp_from_ms(span.min_ms) else {
        return Ok(());
    };
    let latest_ms = span.max_ms.max(dtstamp_ts.as_millisecond());
    let Some(max_ts) = timestamp_from_ms(latest_ms) else {
        return Ok(());
    };

    let min_year = min_ts
        .to_zoned(TimeZone::UTC)
        .year()
        .saturating_sub(1)
        .clamp(1, 9999);
    let max_year = max_ts
        .to_zoned(TimeZone::UTC)
        .year()
        .saturating_add(10)
        .clamp(1, 9999);

    let start_ts = Date::new(min_year, 1, 1)
        .and_then(|d| TimeZone::UTC.to_timestamp(d.at(0, 0, 0, 0)))
        .unwrap_or(min_ts);
    let end_ts = Date::new(max_year, 12, 31)
        .and_then(|d| TimeZone::UTC.to_timestamp(d.at(23, 59, 59, 0)))
        .unwrap_or(max_ts);

    write_line(out, "BEGIN:VTIMEZONE")?;
    write_line(out, &format!("TZID:{tzid}"))?;

    let initial = span.tz.to_offset_info(start_ts);
    let initial_offset = format_offset(initial.offset());
    let initial_local = start_ts.to_zoned(TimeZone::fixed(initial.offset()));
    write_observance(
        out,
        initial.dst().is_dst(),
        &initial_local,
        &initial_offset,
        &initial_offset,
        initial.abbreviation(),
    )?;

    let mut previous_offset = initial.offset();
    for tr in span.tz.following(start_ts) {
        let ts = tr.timestamp();
        if ts > end_ts {
            break;
        }
        // RFC 5545 requires transition DTSTART in the local time before the shift.
        let local_dt = ts.to_zoned(TimeZone::fixed(previous_offset));
        let from_off = format_offset(previous_offset);
        let to_off = format_offset(tr.offset());
        write_observance(
            out,
            tr.dst().is_dst(),
            &local_dt,
            &from_off,
            &to_off,
            tr.abbreviation(),
        )?;
        previous_offset = tr.offset();
    }

    write_line(out, "END:VTIMEZONE")
}

fn write_observance(
    out: &mut dyn Write,
    is_dst: bool,
    local_dt: &Zoned,
    offset_from: &str,
    offset_to: &str,
    abbrev: &str,
) -> io::Result<()> {
    let kind = if is_dst { "DAYLIGHT" } else { "STANDARD" };
    write_line(out, &format!("BEGIN:{kind}"))?;
    write_line(out, &format!("DTSTART:{}", format_zoned_datetime(local_dt)))?;
    write_line(out, &format!("TZOFFSETFROM:{offset_from}"))?;
    write_line(out, &format!("TZOFFSETTO:{offset_to}"))?;
    let clean_name: String = abbrev
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-'))
        .collect();
    if !clean_name.is_empty() {
        write_line(out, &format!("TZNAME:{clean_name}"))?;
    }
    write_line(out, &format!("END:{kind}"))
}

fn collect_recur_prop(
    out: &mut Vec<String>,
    prop: &str,
    raw: Option<&str>,
    all_day: bool,
    bad_rules: &mut usize,
) {
    let Some(value) = raw else {
        return;
    };
    for line in value.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() {
            continue;
        }
        match normalize_recur_line(line, all_day) {
            Some(clean) => out.push(format!("{prop}:{clean}")),
            None => *bad_rules += 1,
        }
    }
}

fn normalize_recur_line(line: &str, all_day: bool) -> Option<String> {
    if !is_safe_rule_chars(line) {
        return None;
    }
    let mut has_freq = false;
    let mut parts = Vec::new();
    for part in line.split(';') {
        // Reject lines such as `SUMMARY:x` that share the allowed character set but are not rules.
        let (key, val) = part.split_once('=')?;
        if key.is_empty()
            || val.is_empty()
            || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return None;
        }
        if key.eq_ignore_ascii_case("FREQ") {
            has_freq = true;
        }
        let rewritten = if all_day && key.eq_ignore_ascii_case("UNTIL") {
            match parse_ical_date_value(val) {
                Some(ParsedDateValue::Date(d)) => d,
                Some(ParsedDateValue::TimedFloating(s, _)) | Some(ParsedDateValue::TimedUtc(s)) => {
                    s[..8].to_string()
                }
                None => return None,
            }
        } else {
            val.to_string()
        };
        parts.push(format!("{key}={rewritten}"));
    }
    has_freq.then(|| parts.join(";"))
}

fn collect_date_list_prop(
    out: &mut Vec<String>,
    prop: &str,
    raw: Option<&str>,
    all_day: bool,
    used_zones: &mut BTreeMap<String, ZoneSpan>,
    bad_rules: &mut usize,
) {
    let Some(value) = raw else {
        return;
    };
    for line in value.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() {
            continue;
        }
        match parse_date_list_line(line) {
            Some((zone, parsed_values)) => {
                let mut groups: Vec<(DateValueGroup, Vec<String>)> = Vec::new();
                let mut pending_zone_times: Vec<(String, TimeZone, i64)> = Vec::new();
                let mut line_ok = true;

                for parsed in parsed_values {
                    if all_day {
                        let date_only = match parsed {
                            ParsedDateValue::Date(d) => d,
                            ParsedDateValue::TimedFloating(s, _) | ParsedDateValue::TimedUtc(s) => {
                                s[..8].to_string()
                            }
                        };
                        push_grouped(&mut groups, DateValueGroup::Date, date_only);
                        continue;
                    }
                    match parsed {
                        ParsedDateValue::Date(d) => {
                            push_grouped(&mut groups, DateValueGroup::Date, d);
                        }
                        ParsedDateValue::TimedUtc(s) => {
                            push_grouped(&mut groups, DateValueGroup::TimedUtc, s);
                        }
                        ParsedDateValue::TimedFloating(s, dt) => match zone {
                            Some((name, ref tz)) => {
                                let Some(ts) = tz
                                    .to_ambiguous_timestamp(dt)
                                    .compatible()
                                    .ok()
                                    .and_then(|t| timestamp_from_ms(t.as_millisecond()))
                                else {
                                    line_ok = false;
                                    break;
                                };
                                pending_zone_times.push((
                                    name.to_string(),
                                    tz.clone(),
                                    ts.as_millisecond(),
                                ));
                                push_grouped(
                                    &mut groups,
                                    DateValueGroup::TimedZone(name.to_string()),
                                    s,
                                );
                            }
                            None => {
                                // Android treats floating EXDATE/RDATE times as UTC.
                                push_grouped(
                                    &mut groups,
                                    DateValueGroup::TimedUtc,
                                    format!("{s}Z"),
                                );
                            }
                        },
                    }
                }

                if !line_ok {
                    *bad_rules += 1;
                    continue;
                }
                for (name, tz, ms) in pending_zone_times {
                    record_zone(used_zones, &name, tz, ms);
                }
                for (group, values) in groups {
                    let joined = values.join(",");
                    let formatted = match group {
                        DateValueGroup::Date => format!("{prop};VALUE=DATE:{joined}"),
                        DateValueGroup::TimedUtc => format!("{prop}:{joined}"),
                        DateValueGroup::TimedZone(name) => format!("{prop};TZID={name}:{joined}"),
                    };
                    out.push(formatted);
                }
            }
            None => *bad_rules += 1,
        }
    }
}

fn push_grouped(
    groups: &mut Vec<(DateValueGroup, Vec<String>)>,
    group: DateValueGroup,
    value: String,
) {
    if let Some((_, list)) = groups.iter_mut().find(|(g, _)| *g == group) {
        list.push(value);
    } else {
        groups.push((group, vec![value]));
    }
}

fn parse_date_list_line(line: &str) -> Option<ParsedDateList<'_>> {
    let (zone, list_str) = if let Some((zone_str, rest)) = line.split_once(';') {
        if rest.contains(';') {
            return None;
        }
        let zone = lookup_zone(Some(zone_str))?;
        (Some(zone), rest)
    } else {
        (None, line)
    };
    if list_str.is_empty() {
        return None;
    }
    let mut values = Vec::new();
    for item in list_str.split(',') {
        values.push(parse_ical_date_value(item)?);
    }
    Some((zone, values))
}

fn parse_ical_date_value(raw: &str) -> Option<ParsedDateValue> {
    let b = raw.as_bytes();
    match b.len() {
        8 => {
            parse_ymd(&raw[0..8])?;
            Some(ParsedDateValue::Date(raw.to_string()))
        }
        15 => {
            if b[8] != b'T' {
                return None;
            }
            let dt = parse_ymdhms(&raw[0..8], &raw[9..15])?;
            Some(ParsedDateValue::TimedFloating(raw.to_string(), dt))
        }
        16 => {
            if b[8] != b'T' || b[15] != b'Z' {
                return None;
            }
            parse_ymdhms(&raw[0..8], &raw[9..15])?;
            Some(ParsedDateValue::TimedUtc(raw.to_string()))
        }
        _ => None,
    }
}

fn parse_ymd(raw: &str) -> Option<Date> {
    if raw.len() != 8 || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let year: i16 = raw[0..4].parse().ok()?;
    let month: i8 = raw[4..6].parse().ok()?;
    let day: i8 = raw[6..8].parse().ok()?;
    if !(1..=9999).contains(&year) {
        return None;
    }
    Date::new(year, month, day).ok()
}

fn parse_ymdhms(date_raw: &str, time_raw: &str) -> Option<DateTime> {
    let date = parse_ymd(date_raw)?;
    if time_raw.len() != 6 || !time_raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let hour: i8 = time_raw[0..2].parse().ok()?;
    let minute: i8 = time_raw[2..4].parse().ok()?;
    let second: i8 = time_raw[4..6].parse().ok()?;
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    Some(date.at(hour, minute, second, 0))
}

fn is_safe_rule_chars(line: &str) -> bool {
    line.bytes().all(|b| {
        b.is_ascii_alphanumeric()
            || matches!(b, b'=' | b',' | b';' | b':' | b'+' | b'-' | b'/' | b'_')
    })
}

fn normalize_duration(raw: &str, all_day: bool) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('-') {
        return None;
    }
    let rest = trimmed.strip_prefix('+').unwrap_or(trimmed);
    let after_p = rest.strip_prefix('P')?;
    if after_p.is_empty() {
        return None;
    }

    let (weeks, days, hours, minutes, seconds) =
        if let Some((date_part, time_part)) = after_p.split_once('T') {
            if time_part.is_empty() {
                return None;
            }
            let days = if date_part.is_empty() {
                None
            } else {
                let num = date_part.strip_suffix('D')?;
                if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                Some(num.parse::<u64>().ok()?)
            };
            let (h, m, s) = parse_hms_duration(time_part)?;
            (None, days, h, m, s)
        } else if let Some(num) = after_p.strip_suffix('W') {
            if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            (Some(num.parse::<u64>().ok()?), None, None, None, None)
        } else if let Some(num) = after_p.strip_suffix('D') {
            if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            (None, Some(num.parse::<u64>().ok()?), None, None, None)
        } else {
            // Android sometimes omits `T` in duration strings such as `P3600S`.
            let (h, m, s) = parse_hms_duration(after_p)?;
            (None, None, h, m, s)
        };

    if all_day {
        let extra_secs = hours
            .unwrap_or(0)
            .checked_mul(SECONDS_PER_HOUR)?
            .checked_add(minutes.unwrap_or(0).checked_mul(SECONDS_PER_MINUTE)?)?
            .checked_add(seconds.unwrap_or(0))?;
        if extra_secs % SECONDS_PER_DAY != 0 {
            return None;
        }
        if let Some(w) = weeks {
            let _ = w.checked_mul(DAYS_PER_WEEK)?;
            return Some(format!("P{w}W"));
        }
        let total_days = days
            .unwrap_or(0)
            .checked_add(extra_secs / SECONDS_PER_DAY)?;
        return Some(format!("P{total_days}D"));
    }

    if let Some(w) = weeks {
        let _ = w.checked_mul(DAYS_PER_WEEK)?;
        return Some(format!("P{w}W"));
    }
    let mut out = String::from("P");
    if let Some(d) = days {
        out.push_str(&format!("{d}D"));
    }
    if hours.is_some() || minutes.is_some() || seconds.is_some() {
        out.push('T');
        if let Some(h) = hours {
            out.push_str(&format!("{h}H"));
        }
        if let Some(m) = minutes {
            out.push_str(&format!("{m}M"));
        }
        if let Some(s) = seconds {
            out.push_str(&format!("{s}S"));
        }
    }
    Some(out)
}

fn parse_hms_duration(input: &str) -> Option<(Option<u64>, Option<u64>, Option<u64>)> {
    let mut rest = input;
    let mut hours = None;
    let mut minutes = None;
    let mut seconds = None;

    if let Some((num, after)) = take_unit(rest, 'H') {
        hours = Some(num);
        rest = after;
    }
    if let Some((num, after)) = take_unit(rest, 'M') {
        minutes = Some(num);
        rest = after;
    }
    if let Some((num, after)) = take_unit(rest, 'S') {
        seconds = Some(num);
        rest = after;
    }
    if !rest.is_empty() || (hours.is_none() && minutes.is_none() && seconds.is_none()) {
        return None;
    }
    Some((hours, minutes, seconds))
}

fn take_unit(input: &str, unit: char) -> Option<(u64, &str)> {
    let digits_len = input.bytes().take_while(u8::is_ascii_digit).count();
    if digits_len == 0 {
        return None;
    }
    let after_digits = &input[digits_len..];
    let after_unit = after_digits.strip_prefix(unit)?;
    let num = input[..digits_len].parse::<u64>().ok()?;
    Some((num, after_unit))
}

fn quote_param(input: &str) -> Option<String> {
    let cleaned: String = input
        .chars()
        .filter(|&c| c != '"' && !c.is_control())
        .collect();
    if cleaned.is_empty() {
        None
    } else {
        Some(format!("\"{cleaned}\""))
    }
}

fn is_valid_email(addr: &str) -> bool {
    if addr.is_empty() || addr.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    addr.split_once('@').is_some_and(|(local, domain)| {
        !local.is_empty() && !domain.is_empty() && !domain.contains('@')
    })
}
