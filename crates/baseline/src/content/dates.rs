//! When and where an item happens, read from its type's fields: for calendars
//! (`listings::calendar`), calendar files (`content::ics`) and the dates of search results.
//!
//! | What | Which field of the type |
//! |---|---|
//! | the date | the first field that holds one date ([`of`]; `content_date_field` in SQL, migration 1220) |
//! | the time | that field, when it is a date with a time; else the text field named `time` (or `start_time`, `hora`, `horário`… [`TIME_NAMES`]) |
//! | the place | the text or list field named `place` or `location` (or `lugar`, `ort`… [`PLACE_NAMES`]) |
//!
//! **The time is often words.** "6 p.m.", "6:30–8:00 pm Eastern", "After the regular meeting":
//! visitors always see them as they were written. [`read_time`] turns them into a time to sort
//! by and to put in a calendar file, and only when they can be read one way: all of the words
//! must be understood, a bare "6:30" is not a time (morning or evening?), and a time in another
//! time zone than the site's is not one either. What cannot be read is never guessed: the item
//! sorts first on its day, and its calendar entry is for the whole day.

use super::schema::{FieldDef, FieldKind};
use chrono::{DateTime, Days, NaiveDate, NaiveDateTime, NaiveTime, Timelike, Utc};
use jiff::tz::TimeZone;
use serde_json::{Map, Value};

/// The time's field, by name, in the languages Baseline ships words for.
pub const TIME_NAMES: &[&str] = &[
    "time",
    "start_time",
    "starts_at",
    "event_time",
    "meeting_time",
    "hora",
    "heure",
    "uhrzeit",
    "horario",
];

/// The place's field, by name.
pub const PLACE_NAMES: &[&str] = &[
    "place", "location", "where", "venue", "lugar", "local", "lieu", "ort",
];

/// The fields that say when and where an item of a type happens.
#[derive(Clone, Copy, Debug)]
pub struct DateFields<'a> {
    pub date: &'a FieldDef,
    pub time: Option<&'a FieldDef>,
    pub place: Option<&'a FieldDef>,
}

/// A type's date, time and place fields; `None` for a type with no date field.
pub fn of(fields: &[FieldDef]) -> Option<DateFields<'_>> {
    let date = fields.iter().find(|f| {
        matches!(f.kind, FieldKind::Date { .. }) && f.cardinality == 1 && f.group.is_none()
    })?;
    Some(with_date(fields, date))
}

/// [`of`], with another of the type's date fields for the date (a listing shows the ones it
/// was told to).
pub fn with_date<'a>(fields: &'a [FieldDef], date: &'a FieldDef) -> DateFields<'a> {
    let named = |names: &[&str], list: bool| {
        names.iter().find_map(|n| {
            fields.iter().find(|f| {
                f.name == *n
                    && f.cardinality == 1
                    && match f.kind {
                        FieldKind::Text { .. } => true,
                        FieldKind::List { .. } => list,
                        _ => false,
                    }
            })
        })
    };
    let timed = matches!(date.kind, FieldKind::Date { with_time: true });
    DateFields {
        date,
        time: if timed {
            None
        } else {
            named(TIME_NAMES, false)
        },
        place: named(PLACE_NAMES, true),
    }
}

impl DateFields<'_> {
    /// Whether the type keeps a time of day as well as a day: a meeting does, a notice with the
    /// day it was posted does not. Only the first has "Add to calendar" on its own page.
    pub fn keeps_time(&self) -> bool {
        self.time.is_some() || matches!(self.date.kind, FieldKind::Date { with_time: true })
    }

    /// When and where an item with these values is; `None` when it has no date.
    pub fn read(&self, values: &Map<String, Value>, zone: &TimeZone) -> Option<When> {
        let text = |f: Option<&FieldDef>| {
            let Some(f) = f else { return String::new() };
            let v = values.get(&f.name).and_then(Value::as_str).unwrap_or("");
            let v = match &f.kind {
                FieldKind::List { options } => options
                    .iter()
                    .find(|o| o.value == v)
                    .map_or(v, |o| o.label.as_str()),
                _ => v,
            };
            v.split_whitespace().collect::<Vec<_>>().join(" ")
        };
        let raw = values.get(&self.date.name).and_then(Value::as_str)?;
        let (day, start) = day_of(raw, zone)?;
        let words = text(self.time);
        let read = match start {
            Some(t) => Some(Span {
                start: (t.hour() * 60 + t.minute()) as u16,
                end: None,
            }),
            None => read_time(&words, day, zone),
        };
        Some(When {
            day,
            time: read,
            from_date: start.is_some(),
            words,
            place: text(self.place),
        })
    }
}

/// The day a date field's value names on the site's clock, and the time when it holds one.
pub fn day_of(raw: &str, zone: &TimeZone) -> Option<(NaiveDate, Option<NaiveTime>)> {
    if let Ok(d) = NaiveDate::parse_from_str(raw, "%Y-%m-%d") {
        return Some((d, None));
    }
    let at = DateTime::parse_from_rfc3339(raw).ok()?;
    let here = crate::fmt::local(at.with_timezone(&Utc), zone);
    Some((here.date(), Some(here.time())))
}

/// When and where one item is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct When {
    pub day: NaiveDate,
    /// The time, when it can be read.
    pub time: Option<Span>,
    /// The time comes from the date field itself, so there are no words for it.
    pub from_date: bool,
    /// The time as an editor wrote it ("" when there is none).
    pub words: String,
    pub place: String,
}

/// Minutes after the day's midnight. An end past 1440 is on the next day.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub start: u16,
    pub end: Option<u16>,
}

impl When {
    /// A day, with nothing said of the time or the place.
    pub fn on(day: NaiveDate) -> When {
        When {
            day,
            time: None,
            from_date: false,
            words: String::new(),
            place: String::new(),
        }
    }

    /// Items sort by day, then by time: the ones with no time to read first.
    pub fn order(&self) -> (NaiveDate, Option<u16>) {
        (self.day, self.time.map(|t| t.start))
    }

    /// Start and end as instants, when the time can be read.
    pub fn instants(&self, zone: &TimeZone) -> Option<(DateTime<Utc>, Option<DateTime<Utc>>)> {
        let t = self.time?;
        let start = instant(self.day, t.start, zone)?;
        let end = t.end.and_then(|e| instant(self.day, e, zone));
        Some((start, end.filter(|e| *e > start)))
    }
}

/// `minutes` after `day`'s midnight on the zone's clock, as an instant.
fn instant(day: NaiveDate, minutes: u16, zone: &TimeZone) -> Option<DateTime<Utc>> {
    let day = day.checked_add_days(Days::new(u64::from(minutes / 1440)))?;
    let t = NaiveTime::from_hms_opt(u32::from(minutes % 1440 / 60), u32::from(minutes % 60), 0)?;
    crate::fmt::from_local(NaiveDateTime::new(day, t), zone)
}

/// The words of a time with their spaces kept from breaking a line: `6 p.m.` never ends one line
/// on "6" and starts the next with "p.m.".
pub fn keep_together(words: &str) -> String {
    let chars: Vec<char> = words.chars().collect();
    let mut out = String::with_capacity(words.len() + 2);
    for (i, c) in chars.iter().enumerate() {
        let after_digit = i > 0 && chars[i - 1].is_ascii_digit();
        // The two halves of "p. m." too.
        let inside = i >= 2
            && chars[i - 1] == '.'
            && matches!(chars[i - 2], 'a' | 'A' | 'p' | 'P')
            && (i == 2 || !chars[i - 3].is_alphabetic());
        let rest: String = chars[i + 1..]
            .iter()
            .take(4)
            .collect::<String>()
            .to_lowercase();
        let unit = ["a.m", "p.m", "am", "pm", "a. m", "p. m", "h", "uhr"]
            .iter()
            .any(|u| {
                rest.strip_prefix(u)
                    .is_some_and(|r| !r.starts_with(char::is_alphabetic))
            });
        let m = rest.starts_with("m.") || rest == "m";
        if *c == ' ' && ((after_digit && unit) || (inside && m)) {
            out.push('\u{a0}');
        } else {
            out.push(*c);
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Reading a time

/// One time as written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Clock {
    /// Certain: `6 p.m.`, `noon`. Minutes after midnight.
    At(u16),
    /// Certain, on the 24-hour clock: `18:30`, `06:30`, `9 h`, `18 Uhr`.
    Day(u16),
    /// An hour from 1 to 12 that does not say which half of the day: `6`, `6:30`.
    Half(u16),
    /// An hour from 13 on with nothing to say it is a time: `18`.
    Bare(u16),
    Midnight,
}

/// Words before a time that change nothing about it.
const LEAD: &[&str] = &[
    "from",
    "at",
    "starts at",
    "de las",
    "de la",
    "a las",
    "a la",
    "de",
    "das",
    "às",
    "à",
    "von",
    "um",
    "ab",
];
/// Between a start and an end, besides dashes.
const TO: &[&str] = &[
    "to",
    "until",
    "till",
    "a las",
    "a la",
    "hasta las",
    "hasta",
    "até as",
    "até",
    "às",
    "à",
    "a",
    "bis",
];
const NOON: &[&str] = &[
    "noon",
    "midday",
    "mediodía",
    "mediodia",
    "meio-dia",
    "midi",
    "mittag",
];
const MIDNIGHT: &[&str] = &[
    "midnight",
    "medianoche",
    "meia-noite",
    "minuit",
    "mitternacht",
];
/// Zones people write after a time, and where each is.
const ZONES: &[(&[&str], &str)] = &[
    (&["eastern", "et", "est", "edt"], "America/New_York"),
    (&["central", "ct", "cst", "cdt"], "America/Chicago"),
    (&["mountain", "mt", "mst", "mdt"], "America/Denver"),
    (&["pacific", "pt", "pst", "pdt"], "America/Los_Angeles"),
    (&["alaska", "akst", "akdt"], "America/Anchorage"),
    (&["hawaii", "hst"], "Pacific/Honolulu"),
    (&["atlantic", "ast", "adt"], "America/Halifax"),
    (&["utc", "gmt"], "UTC"),
];

/// `word` at the start of `s`, not running on into another word, and what follows it.
fn word<'a>(s: &'a str, w: &str) -> Option<&'a str> {
    let rest = s.strip_prefix(w)?;
    (!rest.starts_with(|c: char| c.is_alphanumeric())).then_some(rest)
}

fn any_word<'a>(s: &'a str, words: &[&str]) -> Option<&'a str> {
    words.iter().find_map(|w| word(s, w))
}

fn digits(s: &str) -> (Option<u16>, usize) {
    let n = s.bytes().take_while(u8::is_ascii_digit).count();
    (
        (1..=2).contains(&n).then(|| s[..n].parse().ok()).flatten(),
        n,
    )
}

/// "a.m.", "pm", "p. m.": whether it is the afternoon, and what follows.
fn half(s: &str) -> Option<(bool, &str)> {
    let s = s.trim_start();
    let pm = match s.as_bytes().first()? {
        b'a' => false,
        b'p' => true,
        _ => return None,
    };
    let rest = &s[1..];
    let rest = match rest.strip_prefix('.') {
        Some(r) => r.trim_start(),
        None => rest,
    };
    let rest = rest.strip_prefix('m')?;
    if rest.starts_with(|c: char| c.is_alphanumeric()) {
        return None;
    }
    Some((pm, rest.strip_prefix('.').unwrap_or(rest)))
}

fn clock(s: &str) -> Option<(Clock, &str)> {
    let s = s.trim_start();
    if let Some(r) = any_word(s, NOON) {
        return Some((Clock::At(720), r));
    }
    if let Some(r) = any_word(s, MIDNIGHT) {
        return Some((Clock::Midnight, r));
    }
    let (Some(h), n) = digits(s) else {
        return None;
    };
    let padded = n == 2 && s.starts_with('0');
    let mut rest = &s[n..];
    let mut minutes = None;
    // `6:30`, `18.30`, `18h30`, `18 h 30`.
    let mut hours_word = false;
    if let Some(r) = rest.strip_prefix(':').or_else(|| rest.strip_prefix('.')) {
        if let (Some(m), 2) = digits(r) {
            minutes = Some(m);
            rest = &r[2..];
        }
    } else if let Some(r) = rest.trim_start().strip_prefix('h') {
        let t = r.trim_start();
        match digits(t) {
            (Some(m), 2) => {
                minutes = Some(m);
                rest = &t[2..];
                hours_word = true;
            }
            _ if !r.starts_with(|c: char| c.is_alphanumeric()) => {
                rest = r;
                hours_word = true;
            }
            _ => return None,
        }
    }
    let m = minutes.unwrap_or(0);
    if h > 24 || m > 59 || rest.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    if let Some((pm, r)) = half(rest) {
        if !(1..=12).contains(&h) || hours_word {
            return None;
        }
        return Some((Clock::At((h % 12 + if pm { 12 } else { 0 }) * 60 + m), r));
    }
    // "12 noon".
    if h == 12
        && m == 0
        && let Some(r) = any_word(rest.trim_start(), NOON)
    {
        return Some((Clock::At(720), r));
    }
    if let Some(r) = any_word(rest.trim_start(), &["uhr", "hrs", "hours"]) {
        rest = r;
        hours_word = true;
    }
    if rest.starts_with(|c: char| c.is_alphanumeric()) {
        return None;
    }
    let at = h * 60 + m;
    if h == 24 {
        return (m == 0).then_some((Clock::Midnight, rest));
    }
    let kind = if hours_word || (minutes.is_some() && (h > 12 || h == 0 || padded)) {
        Clock::Day(at)
    } else if (1..=12).contains(&h) {
        Clock::Half(at)
    } else if h > 12 {
        Clock::Bare(at)
    } else {
        return None;
    };
    Some((kind, rest))
}

/// A time as people write it: "6 p.m.", "6:30–8:00 pm Eastern", "from 10 a.m. to noon", "18:30",
/// "18 h 30", "18 Uhr". `None` when any of it is not understood, or it could be more than one
/// time. `day` and `zone` are the item's: a time zone in the words must be the site's own.
pub fn read_time(words: &str, day: NaiveDate, zone: &TimeZone) -> Option<Span> {
    let s: String = words
        .to_lowercase()
        .chars()
        .filter(|c| !crate::fmt::is_unseen(*c))
        .map(|c| match c {
            '\u{a0}' | '\u{202f}' | '\u{2009}' => ' ',
            '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
            c => c,
        })
        .collect();
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let s = s.trim_end_matches('.').trim();
    let s = any_word(s, LEAD).unwrap_or(s);
    let (first, rest) = clock(s)?;
    let rest = rest.trim_start();
    let to = rest
        .strip_prefix('-')
        .or_else(|| any_word(rest, TO))
        .map(str::trim_start);
    let (second, rest) = match to {
        Some(r) => {
            let (c, r) = clock(r)?;
            (Some(c), r)
        }
        None => (None, rest),
    };
    let span = settle(first, second)?;
    in_this_zone(rest, day, span.start, zone).then_some(span)
}

/// The two halves of a range settle each other; a half of the day that neither gives is not a
/// time.
fn settle(first: Clock, second: Option<Clock>) -> Option<Span> {
    use Clock::{At, Bare, Day, Half, Midnight};
    let half_day = |h: u16| h % 720; // 12:30 without its half counts from 0:30
    let start = match (first, second) {
        (At(a) | Day(a), _) => a,
        // The 24-hour clock says both: "9:00–17:00", "18–20 Uhr".
        (Half(a) | Bare(a), Some(Day(b))) if a < b => a,
        (Half(a), Some(At(b))) => {
            // "6:30–8 pm": the same half of the day as the end, when that comes before it.
            // "11–1 pm": then it can only be the morning.
            let (am, pm) = (half_day(a), half_day(a) + 720);
            match b {
                b if b > 720 && pm < b => pm,
                b if am < b => am,
                _ => return None,
            }
        }
        // Midnight too: it starts one day and ends another.
        _ => return None,
    };
    let end = match second {
        None | Some(Half(_) | Bare(_)) => None,
        Some(Midnight) => Some(1440),
        Some(At(b) | Day(b)) if b > start => Some(b),
        // "8 p.m. to 1 a.m.": the next day.
        Some(At(b) | Day(b)) if b < start && matches!(first, At(_) | Day(_)) => Some(b + 1440),
        Some(At(_) | Day(_)) => None,
    };
    Some(Span { start, end })
}

/// What follows a time: nothing, or the site's own time zone ("Eastern", "ET", "(Eastern
/// Time)").
fn in_this_zone(rest: &str, day: NaiveDate, start: u16, zone: &TimeZone) -> bool {
    let rest = rest
        .trim()
        .trim_start_matches('(')
        .trim_end_matches(')')
        .trim();
    if rest.is_empty() {
        return true;
    }
    let name = rest
        .strip_suffix(" time")
        .unwrap_or(rest)
        .strip_suffix(" standard")
        .or_else(|| rest.strip_suffix(" daylight time"))
        .unwrap_or_else(|| rest.strip_suffix(" time").unwrap_or(rest));
    let Some((_, there)) = ZONES.iter().find(|(names, _)| names.contains(&name)) else {
        return false;
    };
    // The same moment on both clocks, on that day.
    instant(day, start, zone).is_some()
        && instant(day, start, zone) == instant(day, start, &crate::fmt::tz(there))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn day() -> NaiveDate {
        NaiveDate::from_ymd_opt(2027, 1, 11).unwrap()
    }

    fn at(words: &str) -> Option<(u16, Option<u16>)> {
        read_time(words, day(), &crate::fmt::tz("America/New_York")).map(|s| (s.start, s.end))
    }

    const fn hm(h: u16, m: u16) -> u16 {
        h * 60 + m
    }

    #[test]
    fn a_time_is_read_as_people_write_it() {
        for (words, start) in [
            ("6 p.m.", hm(18, 0)),
            ("6 pm", hm(18, 0)),
            ("6PM", hm(18, 0)),
            ("6\u{a0}p.m.", hm(18, 0)),
            ("6:30 p.m.", hm(18, 30)),
            ("6:30 p. m.", hm(18, 30)),
            ("6.30pm", hm(18, 30)),
            ("At 9 a.m.", hm(9, 0)),
            ("12 p.m.", hm(12, 0)),
            ("12:15 a.m.", hm(0, 15)),
            ("noon", hm(12, 0)),
            ("12 noon", hm(12, 0)),
            ("Mediodía", hm(12, 0)),
            ("18:30", hm(18, 30)),
            ("09:00", hm(9, 0)),
            ("00:15", hm(0, 15)),
            ("18h30", hm(18, 30)),
            ("18 h 30", hm(18, 30)),
            ("9 h", hm(9, 0)),
            ("à 18 h", hm(18, 0)),
            ("18 Uhr", hm(18, 0)),
            ("18.30 Uhr", hm(18, 30)),
            ("a las 6 p. m.", hm(18, 0)),
            ("6 p.m. Eastern", hm(18, 0)),
            ("6 p.m. ET", hm(18, 0)),
            ("6 p.m. (Eastern Time)", hm(18, 0)),
            ("6 p.m. Eastern Standard Time", hm(18, 0)),
        ] {
            assert_eq!(at(words), Some((start, None)), "{words}");
        }
    }

    #[test]
    fn characters_nobody_sees_do_not_hide_a_time() {
        let nine_to_one = Some((hm(9, 0), Some(hm(13, 0))));
        for words in [
            "9\u{a0}a.m.–\u{2060}1\u{a0}p.m.",
            "\u{feff}9 a.m.\u{2060}–\u{2060}1 p.m.\u{200b}",
            "9 a.\u{ad}m. to\u{200b} 1\u{202f}p.m.",
        ] {
            assert_eq!(at(words), nine_to_one, "{words:?}");
        }
        assert_eq!(at("\u{2060}"), None);
    }

    #[test]
    fn a_range_settles_what_either_half_leaves_open() {
        for (words, start, end) in [
            ("6:30–8:00 pm Eastern", hm(18, 30), hm(20, 0)),
            ("6:30 - 8:00 p.m.", hm(18, 30), hm(20, 0)),
            ("9:00 am–1:00 pm Eastern", hm(9, 0), hm(13, 0)),
            ("10:00 am–noon Eastern", hm(10, 0), hm(12, 0)),
            ("from 10 a.m. to noon", hm(10, 0), hm(12, 0)),
            ("11–1 pm", hm(11, 0), hm(13, 0)),
            ("11:30–12:30 pm", hm(11, 30), hm(12, 30)),
            ("12–1 pm", hm(12, 0), hm(13, 0)),
            ("9:00–17:00", hm(9, 0), hm(17, 0)),
            ("6:30–20:00", hm(6, 30), hm(20, 0)),
            ("8 p.m. to 1 a.m.", hm(20, 0), hm(25, 0)),
            ("8 p.m. to midnight", hm(20, 0), hm(24, 0)),
            ("9–11 a.m.", hm(9, 0), hm(11, 0)),
            ("de 18h às 20h", hm(18, 0), hm(20, 0)),
            ("18 h à 20 h", hm(18, 0), hm(20, 0)),
            ("von 18 bis 20 Uhr", hm(18, 0), hm(20, 0)),
        ] {
            assert_eq!(at(words), Some((start, Some(end))), "{words}");
        }
        assert_eq!(
            at("6 p.m. to 8"),
            Some((hm(18, 0), None)),
            "an end it cannot read"
        );
    }

    #[test]
    fn what_could_be_two_times_is_none() {
        for words in [
            "",
            "6",
            "6:30",
            "6–8",
            "18",
            "18–20",
            "12",
            "midnight",
            "12 midnight",
            "10–2 am",
            "After the regular meeting",
            "TBD",
            "All day",
            "6 p.m. (doors open 5:30)",
            "6 p.m. or after the hearing",
            "about 6 p.m.",
            "13 p.m.",
            "25:00",
            "6:75 p.m.",
            "6 p.m. Pacific",
            "6 p.m. UTC",
            "2027",
            "6 pmm",
            "6 people",
        ] {
            assert_eq!(at(words), None, "{words}");
        }
        // The site's own zone, whatever its name: Toronto keeps Eastern time.
        let toronto = crate::fmt::tz("America/Toronto");
        assert!(read_time("6 pm Eastern", day(), &toronto).is_some());
        // Phoenix keeps Mountain time in winter, and not in summer.
        let phoenix = crate::fmt::tz("America/Phoenix");
        assert!(read_time("6 pm Mountain", day(), &phoenix).is_some());
        let july = NaiveDate::from_ymd_opt(2027, 7, 11).unwrap();
        assert!(read_time("6 pm Mountain", july, &phoenix).is_none());
    }

    #[test]
    fn a_time_stays_on_one_line() {
        assert_eq!(keep_together("6 p.m."), "6\u{a0}p.m.");
        assert_eq!(
            keep_together("6:30–8:00 pm Eastern"),
            "6:30–8:00\u{a0}pm Eastern"
        );
        assert_eq!(keep_together("6 p. m."), "6\u{a0}p.\u{a0}m.");
        assert_eq!(keep_together("18 h 30"), "18\u{a0}h 30");
        assert_eq!(keep_together("18 Uhr"), "18\u{a0}Uhr");
        assert_eq!(keep_together("6 people"), "6 people");
        assert_eq!(keep_together("After the meeting"), "After the meeting");
    }

    fn fields(v: Value) -> Vec<FieldDef> {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn a_types_first_single_date_is_its_date() {
        let f = fields(json!([
            {"name": "title", "label": "Title", "kind": "text", "required": true},
            {"name": "dates", "label": "Dates", "kind": "date", "cardinality": 0},
            {"name": "x__on", "label": "On", "kind": "date", "group": {"field": "x", "label": "X", "field_type": "a.b"}},
            {"name": "meeting_date", "label": "Meeting date", "kind": "date"},
            {"name": "posted", "label": "Posted", "kind": "date"},
            {"name": "time", "label": "Time", "kind": "text"},
            {"name": "location", "label": "Where", "kind": "list", "options": [{"value": "th", "label": "Town Hall"}]},
        ]));
        let d = of(&f).unwrap();
        assert_eq!(d.date.name, "meeting_date");
        assert!(d.keeps_time());
        let v = json!({"meeting_date": "2027-01-11", "time": " 6  p.m. ", "location": "th"});
        let w = d
            .read(v.as_object().unwrap(), &crate::fmt::tz("America/New_York"))
            .unwrap();
        assert_eq!((w.day, w.time.map(|t| t.start)), (day(), Some(1080)));
        assert_eq!(
            (w.words.as_str(), w.place.as_str()),
            ("6 p.m.", "Town Hall")
        );
        assert!(
            of(&fields(
                json!([{"name": "title", "label": "T", "kind": "text"}])
            ))
            .is_none()
        );
        let posted = fields(json!([{"name": "posted", "label": "Posted", "kind": "date"}]));
        assert!(!of(&posted).unwrap().keeps_time(), "a day alone");
    }

    #[test]
    fn a_date_with_a_time_is_on_the_sites_clock() {
        let f = fields(json!([
            {"name": "starts", "label": "Starts", "kind": "date", "with_time": true},
            {"name": "time", "label": "Time", "kind": "text"},
        ]));
        let d = of(&f).unwrap();
        assert!(d.time.is_none(), "the date says it");
        let zone = crate::fmt::tz("America/New_York");
        // 2 a.m. in London on the 12th is 9 p.m. in New York on the 11th.
        let v = json!({"starts": "2027-01-12T02:00:00+00:00"});
        let w = d.read(v.as_object().unwrap(), &zone).unwrap();
        assert_eq!(w.day, day());
        assert_eq!(
            w.time,
            Some(Span {
                start: hm(21, 0),
                end: None
            })
        );
        assert!(
            d.read(json!({"starts": null}).as_object().unwrap(), &zone)
                .is_none()
        );
        assert!(
            d.read(json!({"starts": "soon"}).as_object().unwrap(), &zone)
                .is_none()
        );
    }

    #[test]
    fn instants_follow_daylight_saving() {
        let zone = crate::fmt::tz("America/New_York");
        let when = |y, m, d, start, end| When {
            day: NaiveDate::from_ymd_opt(y, m, d).unwrap(),
            time: Some(Span { start, end }),
            from_date: false,
            words: String::new(),
            place: String::new(),
        };
        let utc = |w: When| {
            let (s, e) = w.instants(&zone).unwrap();
            (s.to_rfc3339(), e.map(|e| e.to_rfc3339()))
        };
        // Winter is five hours behind UTC, summer four.
        assert_eq!(
            utc(when(2027, 3, 13, 1080, None)).0,
            "2027-03-13T23:00:00+00:00"
        );
        assert_eq!(
            utc(when(2027, 3, 14, 1080, None)).0,
            "2027-03-14T22:00:00+00:00"
        );
        // 2:30 a.m. on March 14 does not exist: the clocks go from 2 to 3. It is 3:30.
        assert_eq!(
            utc(when(2027, 3, 14, 150, None)).0,
            "2027-03-14T07:30:00+00:00"
        );
        // 1:30 a.m. on November 7 comes twice: the first one.
        assert_eq!(
            utc(when(2027, 11, 7, 90, None)).0,
            "2027-11-07T05:30:00+00:00"
        );
        // Over the change: 11 p.m. to 3 a.m. is five hours that night.
        let (s, e) = utc(when(2027, 11, 6, 1380, Some(1620)));
        assert_eq!(
            (s.as_str(), e.as_deref()),
            (
                "2027-11-07T03:00:00+00:00",
                Some("2027-11-07T08:00:00+00:00")
            )
        );
    }

    #[test]
    fn items_with_no_time_to_read_come_first() {
        let w = |words: &str| When {
            day: day(),
            time: read_time(words, day(), &TimeZone::UTC),
            from_date: false,
            words: words.into(),
            place: String::new(),
        };
        let mut l = [w("6 pm"), w("9 am"), w(""), w("After lunch")];
        l.sort_by_key(When::order);
        let words: Vec<&str> = l.iter().map(|w| w.words.as_str()).collect();
        assert_eq!(words, ["", "After lunch", "9 am", "6 pm"]);
    }
}
