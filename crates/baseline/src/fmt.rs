//! Words and numbers as the frames write them (moved from `admin::content::fmt`, which re-exports it): "12 min ago", "1,284", "In review".

use chrono::{DateTime, Datelike, Timelike, Utc};
use std::collections::HashMap;
use uuid::Uuid;

/// People's and agents' names for one page, fetched together (one query).
#[derive(Default)]
pub struct Names(HashMap<Uuid, (String, bool)>);

impl Names {
    pub async fn load(db: &sqlx::PgPool, ids: &[Uuid]) -> Result<Names, sqlx::Error> {
        if ids.is_empty() {
            return Ok(Names::default());
        }
        let rows: Vec<(Uuid, String, bool)> = crate::timing::db(
            sqlx::query_as(
                "SELECT p.id, COALESCE(NULLIF(pe.name, ''), pe.email, a.name, '') AS name,
                        p.kind = 'agent' AS agent
                   FROM principal p
                   LEFT JOIN person pe ON pe.id = p.id
                   LEFT JOIN agent a ON a.id = p.id
                  WHERE p.id = ANY($1)",
            )
            .bind(ids)
            .fetch_all(db),
        )
        .await?;
        Ok(Names(
            rows.into_iter().map(|(id, n, a)| (id, (n, a))).collect(),
        ))
    }

    /// The name, or "A removed person" for a principal whose account is gone (as the audit
    /// log says it).
    pub fn name(&self, id: Uuid) -> String {
        name_or_removed(self.0.get(&id).map_or("", |(n, _)| n.as_str()))
    }

    /// Whether the id is an agent (drawn with the bot icon).
    pub fn agent(&self, id: Uuid) -> bool {
        self.0.get(&id).is_some_and(|(_, a)| *a)
    }
}

/// A name a page read for itself, as [`Names::name`] gives one: "A removed person" when there
/// is none.
pub fn name_or_removed(name: &str) -> String {
    if name.is_empty() {
        "A removed person".into()
    } else {
        name.to_owned()
    }
}

/// `1284` → `1,284`.
pub fn num(n: i64) -> String {
    let digits = n.unsigned_abs().to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + 1);
    if n < 0 {
        out.push('-');
    }
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// "1 item", "3 items".
pub fn count(n: i64, one: &str, many: &str) -> String {
    format!("{} {}", num(n), if n == 1 { one } else { many })
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Sets the zone every admin time is shown in (the site's, from Site basics), for this request's
/// site. Called at start-up, once a minute and when Site basics saves.
pub fn set_site_zone(name: &str) {
    crate::settings::runtime::set_zone(name);
}

/// The site's time zone name (`UTC` until set).
pub fn site_zone_name() -> String {
    crate::settings::runtime::zone().unwrap_or_else(|| "UTC".into())
}

/// `at` on the site's clock.
fn here(at: DateTime<Utc>) -> chrono::NaiveDateTime {
    local(at, &tz(&site_zone_name()))
}

/// "Dec 1", or "Dec 1, 2025" in another year, in the site's time zone.
pub fn day(at: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let (at, now) = (here(at), here(now));
    let m = MONTHS[at.month0() as usize];
    if at.year() == now.year() {
        format!("{m} {}", at.day())
    } else {
        format!("{m} {}, {}", at.day(), at.year())
    }
}

/// "9:42 am", in the site's time zone.
pub fn clock(at: DateTime<Utc>) -> String {
    let (pm, h) = here(at).hour12();
    format!(
        "{h}:{:02} {}",
        here(at).minute(),
        if pm { "pm" } else { "am" }
    )
}

/// For lists: "Just now", "12 min ago", "3 hr ago", "Yesterday", "Dec 1" (site's time zone).
pub fn ago(at: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let secs = (now - at).num_seconds();
    let (d, today) = (here(at).date(), here(now).date());
    if secs < 60 {
        "Just now".into()
    } else if secs < 3600 {
        format!("{} min ago", secs / 60)
    } else if secs < 86_400 && d == today {
        format!("{} hr ago", secs / 3600)
    } else if today.pred_opt() == Some(d) {
        "Yesterday".into()
    } else if secs < 86_400 {
        format!("{} hr ago", secs / 3600)
    } else {
        day(at, now)
    }
}

/// True when `at` is today on the site's clock.
pub fn is_today(at: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    here(at).date() == here(now).date()
}

/// True when `at` was yesterday on the site's clock.
pub fn is_yesterday(at: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    here(now).date().pred_opt() == Some(here(at).date())
}

/// For revisions: "Today, 9:42 am", "Dec 2, 4:10 pm" (site's time zone).
pub fn when(at: DateTime<Utc>, now: DateTime<Utc>) -> String {
    if is_today(at, now) {
        format!("Today, {}", clock(at))
    } else {
        format!("{}, {}", day(at, now), clock(at))
    }
}

/// A status as the kit's mark kind: `in_review` → `in-review`.
pub fn status_kind(status: &str) -> &'static str {
    match status {
        "draft" => "draft",
        "in_review" => "in-review",
        "scheduled" => "scheduled",
        "published" => "published",
        "archived" => "archived",
        _ => "draft",
    }
}

/// "In review"
pub fn status_label(status: &str) -> &'static str {
    match status {
        "draft" => "Draft",
        "in_review" => "In review",
        "scheduled" => "Scheduled",
        "published" => "Published",
        "archived" => "Archived",
        _ => "Draft",
    }
}

/// The site's time zone (UTC if the name is unknown).
/// A character nobody sees that pasted text can hold, inside a word or beside one: a word
/// joiner, a zero-width space or no-break space, a soft hyphen. It is left out wherever words
/// are read by a program: a time, a search, a calendar file.
pub fn is_unseen(c: char) -> bool {
    matches!(c, '\u{2060}' | '\u{200b}' | '\u{feff}' | '\u{ad}')
}

pub fn tz(name: &str) -> jiff::tz::TimeZone {
    jiff::tz::TimeZone::get(name).unwrap_or(jiff::tz::TimeZone::UTC)
}

/// "UTC", or "Toronto time (America/Toronto)": the zone, named for editors.
pub fn tz_words(name: &str) -> String {
    match name.rsplit_once('/') {
        Some((_, city)) => format!("{} time ({name})", city.replace('_', " ")),
        None => name.to_string(),
    }
}

/// "Los Angeles time", or "UTC": the zone, short, for one line under a page's times.
/// "Los Angeles" for `America/Los_Angeles`; the name itself for `UTC`.
pub fn zone_place(name: &str) -> String {
    match name.rsplit_once('/') {
        Some((_, city)) => city.replace('_', " "),
        None => name.to_string(),
    }
}

pub fn zone_short(name: &str) -> String {
    match name.rsplit_once('/') {
        Some((_, city)) => format!("{} time", city.replace('_', " ")),
        None => name.to_string(),
    }
}

/// "Times are Los Angeles time.": the line on each page that shows times (site's time zone).
pub fn zone_line() -> String {
    format!("Times are {}.", zone_short(&site_zone_name()))
}

/// The status of an item whose live page has a newer version over it: "Published, newer
/// draft", "Published, draft in review", "Published, update scheduled Jan 12" (the day it goes
/// live, `publish_at`, as [`day`] writes it). `None` for an item that is live as it is, or not
/// live: [`status_label`] says those. The one place for these words.
pub fn live_label(
    status: &str,
    live: bool,
    publish_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Option<String> {
    if !live {
        return None;
    }
    match status {
        "draft" => Some("Published, newer draft".into()),
        "in_review" => Some("Published, draft in review".into()),
        "scheduled" => Some(match publish_at {
            Some(at) => format!("Published, update scheduled {}", day(at, now)),
            None => "Published, update scheduled".into(),
        }),
        _ => None,
    }
}

/// An item's status as every admin screen shows it: the mark's kind and the words beside it. A
/// page visitors can see has the published mark, also with a newer version over it
/// ([`live_label`]). `live`: it has a published revision; `publish_at`: when a scheduled one
/// goes out (`None` leaves the day out, where there is no room for it).
pub fn item_status(
    status: &str,
    live: bool,
    publish_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> (&'static str, String) {
    match live_label(status, live, publish_at, now) {
        Some(words) => ("published", words),
        None => (status_kind(status), status_label(status).to_owned()),
    }
}

/// The day a live page's scheduled update goes out, on its own ("Jan 12"): for a screen that
/// shows it after [`item_status`]'s words, so the two can sit on two lines on a phone. Empty
/// when there is no such day.
pub fn status_day(
    status: &str,
    live: bool,
    publish_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> String {
    match publish_at {
        Some(at) if live && status == "scheduled" => day(at, now),
        _ => String::new(),
    }
}

/// [`item_status`] in a word or two, for a phone's header, beside the mark that says a page is
/// live: "Newer draft", "In review", "Update scheduled". The full words go with it for screen
/// readers.
pub fn status_short(status: &str, live: bool) -> &'static str {
    match (live, status) {
        (true, "draft") => "Newer draft",
        (true, "scheduled") => "Update scheduled",
        _ => status_label(status),
    }
}

/// How an item is on the site, or on its way there, in brackets after its title: "live",
/// "live, with a newer draft", "scheduled". Empty for one that is neither.
pub fn live_words(status: &str, live: bool, scheduled: bool) -> &'static str {
    match (live, status) {
        (true, "draft") => "live, with a newer draft",
        (true, "in_review") => "live, with a draft in review",
        (true, "scheduled") => "live, with an update scheduled",
        (true, _) => "live",
        (false, _) if scheduled => "scheduled",
        _ => "",
    }
}

/// An instant as the wall-clock time in the zone.
pub fn local(at: DateTime<Utc>, zone: &jiff::tz::TimeZone) -> chrono::NaiveDateTime {
    let fallback = at.naive_utc();
    let Ok(ts) = jiff::Timestamp::from_microsecond(at.timestamp_micros()) else {
        return fallback;
    };
    let dt = zone.to_datetime(ts);
    chrono::NaiveDate::from_ymd_opt(i32::from(dt.year()), dt.month() as u32, dt.day() as u32)
        .and_then(|d| d.and_hms_opt(dt.hour() as u32, dt.minute() as u32, dt.second() as u32))
        .unwrap_or(fallback)
}

/// A wall-clock time in the zone as an instant (the earlier one when clocks go back; a time
/// skipped when clocks go forward moves forward by the gap).
pub fn from_local(n: chrono::NaiveDateTime, zone: &jiff::tz::TimeZone) -> Option<DateTime<Utc>> {
    let dt = jiff::civil::DateTime::new(
        i16::try_from(n.year()).ok()?,
        i8::try_from(n.month()).ok()?,
        i8::try_from(n.day()).ok()?,
        i8::try_from(n.hour()).ok()?,
        i8::try_from(n.minute()).ok()?,
        i8::try_from(n.second()).ok()?,
        0,
    )
    .ok()?;
    let ts = zone.to_timestamp(dt).ok()?;
    DateTime::from_timestamp_micros(ts.as_microsecond())
}

/// Percent-encodes a query value.
pub fn q(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn words() {
        assert_eq!(num(1284), "1,284");
        assert_eq!(num(12), "12");
        assert_eq!(num(1_000_000), "1,000,000");
        assert_eq!(count(1, "item", "items"), "1 item");
        let now = Utc.with_ymd_and_hms(2026, 12, 4, 14, 0, 0).unwrap();
        let on = Some(Utc.with_ymd_and_hms(2026, 12, 12, 14, 0, 0).unwrap());
        for (status, at, words) in [
            ("draft", None, Some("Published, newer draft")),
            ("in_review", None, Some("Published, draft in review")),
            ("scheduled", on, Some("Published, update scheduled Dec 12")),
            ("published", None, None),
        ] {
            assert_eq!(live_label(status, true, at, now).as_deref(), words);
            assert_eq!(live_label(status, false, at, now), None);
        }
        assert_eq!(
            item_status("draft", true, None, now),
            ("published", "Published, newer draft".into())
        );
        assert_eq!(
            item_status("draft", false, None, now),
            ("draft", "Draft".into())
        );
        assert_eq!(
            item_status("scheduled", false, on, now),
            ("scheduled", "Scheduled".into())
        );
        assert_eq!(status_day("scheduled", true, on, now), "Dec 12");
        assert_eq!(status_day("scheduled", false, on, now), "");
        assert_eq!(status_day("draft", true, None, now), "");
        assert_eq!(status_short("draft", true), "Newer draft");
        assert_eq!(status_short("in_review", true), "In review");
        assert_eq!(status_short("scheduled", true), "Update scheduled");
        assert_eq!(status_short("published", true), "Published");
        assert_eq!(status_short("draft", false), "Draft");
        assert_eq!(live_words("published", true, false), "live");
        assert_eq!(
            live_words("scheduled", true, true),
            "live, with an update scheduled"
        );
        assert_eq!(live_words("scheduled", false, true), "scheduled");
        assert_eq!(live_words("draft", false, false), "");
        assert_eq!(ago(now - chrono::Duration::minutes(12), now), "12 min ago");
        assert_eq!(ago(now - chrono::Duration::hours(3), now), "3 hr ago");
        assert_eq!(ago(now - chrono::Duration::hours(20), now), "Yesterday");
        assert_eq!(ago(now - chrono::Duration::days(3), now), "Dec 1");
        assert_eq!(
            when(Utc.with_ymd_and_hms(2026, 12, 2, 16, 10, 0).unwrap(), now),
            "Dec 2, 4:10 pm"
        );
        assert_eq!(when(now, now), "Today, 2:00 pm");
        assert_eq!(status_kind("in_review"), "in-review");
        assert_eq!(q("a b/é"), "a%20b%2F%C3%A9");
        let toronto = tz("America/Toronto");
        let noon = Utc.with_ymd_and_hms(2026, 12, 4, 17, 0, 0).unwrap();
        let wall = local(noon, &toronto);
        assert_eq!(wall.to_string(), "2026-12-04 12:00:00");
        assert_eq!(from_local(wall, &toronto), Some(noon));
        assert_eq!(
            tz_words("America/Toronto"),
            "Toronto time (America/Toronto)"
        );
        assert_eq!(tz_words("UTC"), "UTC");
        assert_eq!(zone_short("America/Los_Angeles"), "Los Angeles time");
        assert_eq!(zone_short("UTC"), "UTC");
        assert_eq!(local(noon, &tz("Nowhere/Else")), noon.naive_utc());
    }
}
