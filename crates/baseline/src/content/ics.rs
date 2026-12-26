//! Calendar files (iCalendar, RFC 5545): what "Add to calendar" and "Subscribe to this
//! calendar" lead to.
//!
//! | Address | What |
//! |---|---|
//! | an item's address with `.ics` after it: `/meetings/select-board.ics` | the item, for one with a date (`content::dates`) |
//! | `/calendar.ics` under a page's address: `/meetings/calendar.ics` | the calendar on that page (`listings::calendar`): its items from [`REACH`] months back to as many ahead |
//! | `/meetings/calendar-library-events.ics` | another calendar on it, by its listing's name |
//!
//! - **What visitors see and nothing else.** The published revision of a live item; anything
//!   else (a draft, one in the trash, one with no date, a page with no calendar) is a 404. A
//!   page's address has no dots in it, so no page can be at one of these.
//! - **Kept and dropped like a page.** Drawn at the first request, kept in `calendar_file` with
//!   its keys (`render::invalidate` drops it with the pages that share one), and sent with the
//!   same `Cache-Control`. The public edition draws each one and keeps nothing.
//! - **Times are in UTC**, worked out on the site's clock on the day itself, so a file needs no
//!   time zone rules and is right on both sides of a clock change. An item with no time that can
//!   be read (`dates::read_time`) is on its whole day, and its description has the words.
//! - **An item is the same event wherever it is met**: its `UID` is the same in its own file, in
//!   every feed and after every change, so an app that has it changes it and adds no second one.
//! - An address that moved leads on: `/old.ics` goes where `/old` does.

use super::dates::{self, When};
use super::error::Result;
use super::html;
use super::render;
use super::validate::Section;
use crate::AppState;
use crate::listings::calendar::{self, REACH};
use crate::listings::{self, Listing};
use crate::timing;
use axum::http::HeaderMap;
use axum::response::Response;
use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use std::collections::BTreeSet;
use uuid::Uuid;

/// The most items in a feed; of more, the last ones.
const MOST: i64 = 1000;

/// What a file is served as.
pub const CONTENT_TYPE: &str = "text/calendar; charset=utf-8";

// ---------------------------------------------------------------------------------------------
// Writing

/// An iCalendar file: lines ending in CRLF, none over 75 octets.
struct Writer {
    out: String,
}

impl Writer {
    /// A property with a value that is not text (a date, an address).
    fn line(&mut self, name: &str, value: &str) {
        let mut room = 75;
        for c in name.chars().chain([':']).chain(value.chars()) {
            // A line that would be longer goes on in the next, which starts with a space.
            if c.len_utf8() > room {
                self.out.push_str("\r\n ");
                room = 74;
            }
            self.out.push(c);
            room -= c.len_utf8();
        }
        self.out.push_str("\r\n");
    }

    /// A property whose value is text. Some calendar apps draw a box for a no-break space or for
    /// a character that is not to be seen: the first is a plain space here, the others are left
    /// out.
    fn text(&mut self, name: &str, value: &str) {
        let value: String = value
            .replace("\r\n", "\n")
            .chars()
            .filter(|c| !crate::fmt::is_unseen(*c))
            .map(|c| {
                if matches!(c, '\u{a0}' | '\u{202f}') {
                    ' '
                } else {
                    c
                }
            })
            .collect();
        let mut v = String::with_capacity(value.len() + 8);
        for c in value.trim().chars() {
            match c {
                '\\' | ';' | ',' => {
                    v.push('\\');
                    v.push(c);
                }
                '\n' => v.push_str("\\n"),
                '\t' => v.push(' '),
                c if c.is_control() => {}
                c => v.push(c),
            }
        }
        self.line(name, &v);
    }

    fn event(&mut self, e: &Event<'_>) {
        self.line("BEGIN", "VEVENT");
        self.line("UID", &uid(e.id));
        self.line("DTSTAMP", &utc(e.stamp));
        let day = |d: chrono::NaiveDate| d.format("%Y%m%d").to_string();
        match e.when.instants(e.zone) {
            Some((start, end)) => {
                self.line("DTSTART", &utc(start));
                if let Some(end) = end {
                    self.line("DTEND", &utc(end));
                }
            }
            None => {
                self.line("DTSTART;VALUE=DATE", &day(e.when.day));
                self.line(
                    "DTEND;VALUE=DATE",
                    &day(e.when.day.succ_opt().unwrap_or(e.when.day)),
                );
                // A whole day in the calendar does not make the person busy that day.
                self.line("TRANSP", "TRANSPARENT");
            }
        }
        self.text("SUMMARY", e.title);
        if !e.when.place.is_empty() {
            self.text("LOCATION", &e.when.place);
        }
        let mut about = Vec::new();
        if e.when.time.is_none() && !e.when.words.is_empty() {
            about.push(e.when.words.clone());
        }
        if let Some(c) = e.summary.and_then(|s| html::check(s).ok()) {
            about.push(c.text.trim().to_owned());
        }
        about.retain(|a| !a.is_empty());
        if !about.is_empty() {
            self.text("DESCRIPTION", &about.join("\n"));
        }
        self.line("URL", &e.url);
        self.line("END", "VEVENT");
    }
}

/// `20270111T230000Z`.
fn utc(t: DateTime<Utc>) -> String {
    t.format("%Y%m%dT%H%M%SZ").to_string()
}

/// An item's `UID`: always the same for it, and it says nothing of the item's id.
fn uid(item: Uuid) -> String {
    let d = Sha256::digest(format!("calendar:{item}").as_bytes());
    let hex: String = d[..16].iter().map(|b| format!("{b:02x}")).collect();
    format!("{hex}@baseline")
}

/// One item as an event.
struct Event<'a> {
    id: Uuid,
    title: &'a str,
    /// Formatted text.
    summary: Option<&'a str>,
    when: &'a When,
    zone: &'a jiff::tz::TimeZone,
    /// When it last changed for visitors.
    stamp: DateTime<Utc>,
    url: String,
}

/// A whole file. A feed has a `name`, which apps show, and says to look again twice a day.
fn file(name: Option<&str>, events: &[Event<'_>]) -> String {
    let mut w = Writer {
        out: String::with_capacity(256 + events.len() * 400),
    };
    w.line("BEGIN", "VCALENDAR");
    w.line("VERSION", "2.0");
    w.line("PRODID", "-//Baseline//Baseline//EN");
    w.line("CALSCALE", "GREGORIAN");
    if let Some(name) = name {
        w.text("NAME", name);
        w.text("X-WR-CALNAME", name);
        w.line("REFRESH-INTERVAL;VALUE=DURATION", "PT12H");
        w.line("X-PUBLISHED-TTL", "PT12H");
    }
    for e in events {
        w.event(e);
    }
    if events.is_empty() {
        // A calendar holds at least one component. With no event to hold: the clock its times
        // are on.
        for (n, v) in [
            ("BEGIN", "VTIMEZONE"),
            ("TZID", "Etc/UTC"),
            ("BEGIN", "STANDARD"),
            ("DTSTART", "19700101T000000"),
            ("TZOFFSETFROM", "+0000"),
            ("TZOFFSETTO", "+0000"),
            ("TZNAME", "UTC"),
            ("END", "STANDARD"),
            ("END", "VTIMEZONE"),
        ] {
            w.line(n, v);
        }
    }
    w.line("END", "VCALENDAR");
    w.out
}

// ---------------------------------------------------------------------------------------------
// Drawing

/// A file drawn for an address.
struct Drawn {
    /// The item, or the page the calendar is on.
    item: Uuid,
    body: String,
    deps: BTreeSet<String>,
    fresh_until: Option<DateTime<Utc>>,
}

/// What an address comes to.
enum Outcome {
    File(Drawn),
    Redirect(String, i16),
    Nothing,
}

#[derive(sqlx::FromRow)]
struct Item {
    id: Uuid,
    type_name: String,
    title: String,
    field_values: Value,
    sections: Value,
    fields: Value,
    stamp: DateTime<Utc>,
}

/// The live item at `path`.
async fn live(conn: &mut PgConnection, site: Uuid, path: &str) -> Result<Option<Item>> {
    Ok(timing::db(
        sqlx::query_as(
            "SELECT i.id, i.type AS type_name, r.title, r.field_values, r.sections, ct.fields,
                    greatest(i.published_at, r.created_at) AS stamp
               FROM content_item i
               JOIN content_revision r ON r.id = i.published_revision_id
               JOIN content_type ct ON ct.site_id = i.site_id AND ct.machine_name = i.type
              WHERE i.site_id = $1 AND i.path = $2 AND i.trashed_at IS NULL",
        )
        .bind(site)
        .bind(path)
        .fetch_optional(conn),
    )
    .await?)
}

/// `/meetings/calendar-library` as the page and which of its calendars: `("/meetings",
/// Some("library"))`, or `None` for the first.
fn feed_of(base: &str) -> Option<(&str, Option<&str>)> {
    let (page, last) = base.rsplit_once('/')?;
    let page = if page.is_empty() { "/" } else { page };
    match last.strip_prefix("calendar")? {
        "" => Some((page, None)),
        rest => Some((page, Some(rest.strip_prefix('-')?))),
    }
}

/// Draws the file at `path` (which ends in `.ics`).
async fn draw(conn: &mut PgConnection, site_id: Uuid, path: &str) -> Result<Outcome> {
    let Some(whole) = path.strip_suffix(".ics").filter(|b| b.len() > 1) else {
        return Ok(Outcome::Nothing);
    };
    let langs = super::languages::load(conn, site_id).await?;
    let (lang, base) = match langs.split_path(whole) {
        Some((l, rest)) => (Some(l.code.clone()), rest),
        None => (None, whole),
    };
    if let Some(item) = live(conn, site_id, base).await?
        && let Some(o) = item_file(conn, site_id, base, item, lang.as_deref()).await?
    {
        return Ok(o);
    }
    if lang.is_none()
        && let Some((page, name)) = feed_of(base)
        && let Some(item) = live(conn, site_id, page).await?
        && let Some(d) = feed(conn, site_id, page, name, item).await?
    {
        return Ok(Outcome::File(d));
    }
    moved(conn, site_id, path, base, lang.as_deref()).await
}

/// One item's own file; `None` when it has no date.
async fn item_file(
    conn: &mut PgConnection,
    site_id: Uuid,
    path: &str,
    item: Item,
    lang: Option<&str>,
) -> Result<Option<Outcome>> {
    let site = calendar::site(conn, site_id).await?;
    let fields = serde_json::from_value::<Vec<_>>(item.fields)?;
    let mut values: Map<String, Value> = serde_json::from_value(item.field_values)?;
    let Some(when) = dates::of(&fields).and_then(|f| f.read(&values, &site.zone)) else {
        return Ok(None);
    };
    let mut title = item.title;
    let mut address = path.to_owned();
    if let Some(lang) = lang {
        // The translation's words. Without one, the original's file.
        let Some((_, words, _)) = super::translations::live_words(conn, item.id, lang).await?
        else {
            return Ok(Some(Outcome::Redirect(format!("{path}.ics"), 302)));
        };
        address = format!("/{lang}{path}");
        if let Some(t) = words
            .get("title")
            .and_then(Value::as_str)
            .filter(|t| !t.trim().is_empty())
        {
            title = t.to_owned();
        }
        if let Some(s) = words.get("summary").filter(|s| !s.is_null()) {
            values.insert("summary".into(), s.clone());
        }
    }
    let body = file(
        None,
        &[Event {
            id: item.id,
            title: &title,
            summary: values.get("summary").and_then(Value::as_str),
            when: &when,
            zone: &site.zone,
            stamp: item.stamp,
            url: format!("{}{address}", site.origin),
        }],
    );
    Ok(Some(Outcome::File(Drawn {
        item: item.id,
        body,
        deps: BTreeSet::from([
            format!("item:{}", item.id),
            format!("type:{}", item.type_name),
            super::languages::KEY.to_owned(),
            calendar::SITE_KEY.to_owned(),
        ]),
        fresh_until: None,
    })))
}

/// The feed of a page's first calendar, or of the one with this name; `None` when the page has
/// none.
async fn feed(
    conn: &mut PgConnection,
    site_id: Uuid,
    path: &str,
    name: Option<&str>,
    page: Item,
) -> Result<Option<Drawn>> {
    let mut deps = BTreeSet::from([
        format!("item:{}", page.id),
        format!("type:{}", page.type_name),
        super::languages::KEY.to_owned(),
        calendar::SITE_KEY.to_owned(),
        listings::DAY_KEY.to_owned(),
    ]);
    let sections: Vec<Section> = serde_json::from_value(page.sections)?;
    let s = |v: &Map<String, Value>, k: &str| -> String {
        v.get(k)
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned()
    };
    for section in sections
        .iter()
        .filter(|x| x.section_type == "listing" && calendar::wanted(&x.values))
    {
        // As `render::render_section` finds what the section lists.
        let saved = s(&section.values, "listing");
        let l = if saved.is_empty() {
            Listing {
                content_type: Some(s(&section.values, "content_type")),
                ..Listing::default()
            }
        } else {
            match listings::find(conn, site_id, &saved).await? {
                Some(l) => l,
                None => continue,
            }
        };
        let Some(fields) = calendar::type_fields(conn, site_id, &l).await? else {
            continue;
        };
        if dates::of(&fields).is_none() || name.is_some_and(|n| n != calendar::feed_name(&l)) {
            continue;
        }
        listings::keys(&l, &mut deps);
        if let Some(t) = &l.content_type {
            deps.insert(format!("type:{t}"));
        }
        if listings::is_related(&l) {
            let terms = listings::page_terms(conn, page.id).await?;
            deps.extend(terms.iter().map(|t| format!("term:{t}")));
        }
        let site = calendar::site(conn, site_id).await?;
        let now = calendar::Month::of(site.today);
        let range = (now.plus(-REACH).first(), now.plus(REACH + 1).first());
        // A listing of what is related reads the page it is on.
        let entries = crate::theme::CURRENT_ITEM
            .scope(
                page.id,
                calendar::entries(conn, site_id, &l, &fields, range, &site.zone, MOST),
            )
            .await?;
        let events: Vec<Event<'_>> = entries
            .iter()
            .map(|e| Event {
                id: e.id,
                title: &e.title,
                summary: e.values.get("summary").and_then(Value::as_str),
                when: &e.when,
                zone: &site.zone,
                stamp: e.stamp,
                url: format!("{}{}", site.origin, e.path),
            })
            .collect();
        let heading = s(&section.values, "heading");
        let title = if heading.is_empty() {
            &page.title
        } else {
            &heading
        };
        let name = if path == "/" && heading.is_empty() {
            site.name.clone()
        } else {
            format!("{title} | {}", site.name)
        };
        return Ok(Some(Drawn {
            item: page.id,
            body: file(Some(&name), &events),
            deps,
            fresh_until: Some(calendar::next_midnight(site.now, &site.zone)),
        }));
    }
    Ok(None)
}

/// Where an old address leads: the file of the item, or of the calendar, that moved. A redirect
/// from the whole address, `.ics` and all, is the site's own and is followed as any other.
async fn moved(
    conn: &mut PgConnection,
    site: Uuid,
    path: &str,
    base: &str,
    lang: Option<&str>,
) -> Result<Outcome> {
    if !crate::extensions::builtin::on(crate::extensions::builtin::REDIRECTS) {
        return Ok(Outcome::Nothing);
    }
    let own = super::path::normalise_legacy(path).unwrap_or_default();
    let mut tries = vec![(base, "")];
    if let Some((page, _)) = feed_of(base) {
        tries.push((page, &base[page.trim_end_matches('/').len()..]));
    }
    for (from, rest) in tries {
        let Ok(from) = super::path::normalise_legacy(from) else {
            continue;
        };
        let hit: Option<(String, i16)> = timing::db(
            sqlx::query_as(
                "SELECT to_path, status_code FROM redirect
                  WHERE site_id = $1 AND from_path = $2
                    AND NOT EXISTS (SELECT 1 FROM redirect WHERE site_id = $1 AND from_path = $3)",
            )
            .bind(site)
            .bind(from)
            .bind(&own)
            .fetch_optional(&mut *conn),
        )
        .await?;
        if let Some((to, code)) = hit
            && to.starts_with('/')
            && !to.contains(['?', '#', '.'])
        {
            let to = to.trim_end_matches('/');
            let prefix = lang.map(|l| format!("/{l}")).unwrap_or_default();
            if to.is_empty() && rest.is_empty() {
                continue;
            }
            return Ok(Outcome::Redirect(format!("{prefix}{to}{rest}.ics"), code));
        }
    }
    Ok(Outcome::Nothing)
}

// ---------------------------------------------------------------------------------------------
// Serving

/// Whether an address can be a calendar file's.
pub fn is_file(path: &str) -> bool {
    path.ends_with(".ics")
}

/// The calendar file at `path`; `None` when there is none, for the site's own redirects and its
/// not-found page.
pub(crate) async fn serve(
    state: &AppState,
    path: &str,
    headers: &HeaderMap,
) -> Result<Option<Response>> {
    #[allow(clippy::type_complexity)]
    let kept: Option<(String, String, Option<DateTime<Utc>>, DateTime<Utc>)> = timing::db(
        sqlx::query_as(
            "SELECT body, etag, fresh_until, now() FROM calendar_file
              WHERE site_id = COALESCE($2::uuid, site_only()) AND path = $1",
        )
        .bind(path)
        .bind(crate::sites::current())
        .fetch_optional(&state.db),
    )
    .await?;
    if let Some((body, etag, fresh_until, now)) = kept {
        let left = fresh_until.map(|t| (t - calendar::now_or(now)).num_milliseconds());
        if left.is_none_or(|ms| ms > 0) {
            return Ok(Some(render::response(
                body,
                CONTENT_TYPE,
                &etag,
                left.map(|ms| ms / 1000),
                headers,
            )));
        }
    }
    let mut tx = state.db.begin().await?;
    let site: Option<Uuid> = timing::db(
        sqlx::query_scalar("SELECT id FROM site WHERE id = COALESCE($1::uuid, site_only())")
            .bind(crate::sites::current())
            .fetch_optional(&mut *tx),
    )
    .await?;
    let Some(site) = site else {
        return Ok(None);
    };
    let d = match draw(&mut tx, site, path).await? {
        Outcome::File(d) => d,
        Outcome::Redirect(to, code) => return Ok(Some(render::redirect(&to, code))),
        Outcome::Nothing => return Ok(None),
    };
    let etag = render::etag_of(&d.body);
    #[cfg(feature = "manage")]
    {
        let mut deps = d.deps;
        // Another build may write files differently (`theme::forget_stale_pages`).
        deps.insert(crate::theme::fingerprint_key());
        timing::db(
            sqlx::query(
                "INSERT INTO calendar_file (site_id, path, item_id, body, etag, dependencies, fresh_until)
                 VALUES ($1, $2, $3, $4, $5, $6, $7)
                 ON CONFLICT (site_id, path) DO UPDATE SET item_id = excluded.item_id,
                    body = excluded.body, etag = excluded.etag, dependencies = excluded.dependencies,
                    fresh_until = excluded.fresh_until, drawn_at = now()",
            )
            .bind(site)
            .bind(path)
            .bind(d.item)
            .bind(&d.body)
            .bind(&etag)
            .bind(deps.into_iter().collect::<Vec<_>>())
            .bind(d.fresh_until)
            .execute(&mut *tx),
        )
        .await?;
        tx.commit().await?;
    }
    let left = d
        .fresh_until
        .map(|t| (t - calendar::now_or(Utc::now())).num_seconds());
    Ok(Some(render::response(
        d.body,
        CONTENT_TYPE,
        &etag,
        left,
        headers,
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn when(day: &str, words: &str) -> When {
        let day = day.parse().unwrap();
        When {
            words: words.into(),
            time: dates::read_time(words, day, &crate::fmt::tz("America/New_York")),
            ..When::on(day)
        }
    }

    #[test]
    fn a_file_is_exactly_this() {
        let w = When {
            place: "Town Hall, 12 Harbor Street".into(),
            ..when("2027-01-11", "6 p.m.")
        };
        let e = Event {
            id: Uuid::nil(),
            title: "Select Board",
            summary: Some("<p>Bring questions; we\u{2019}ll listen.</p>"),
            when: &w,
            zone: &crate::fmt::tz("America/New_York"),
            stamp: "2027-01-02T15:00:00.123Z".parse().unwrap(),
            url: "https://town.example/meetings/select-board".into(),
        };
        assert_eq!(
            file(None, &[e]),
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Baseline//Baseline//EN\r\nCALSCALE:GREGORIAN\r\n\
             BEGIN:VEVENT\r\nUID:7a9da2cea828356dcc808bd4b2393834@baseline\r\nDTSTAMP:20270102T150000Z\r\n\
             DTSTART:20270111T230000Z\r\nSUMMARY:Select Board\r\nLOCATION:Town Hall\\, 12 Harbor Street\r\n\
             DESCRIPTION:Bring questions\\; we\u{2019}ll listen.\r\n\
             URL:https://town.example/meetings/select-board\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        );
    }

    #[test]
    fn long_lines_fold_at_75_octets_and_never_inside_a_letter() {
        let mut w = Writer { out: String::new() };
        let title = "Réunion d\u{2019}été, à l\u{2019}hôtel de ville ; ".repeat(8);
        w.text("SUMMARY", &title);
        w.text("X", &"a".repeat(73));
        w.text("X", &"a".repeat(74));
        let lines: Vec<&str> = w.out.split("\r\n").collect();
        assert!(lines.iter().all(|l| l.len() <= 75), "{lines:?}");
        assert!(
            lines.iter().any(|l| l.len() >= 74),
            "and no shorter than they need be"
        );
        // Unfolded, it is what was written.
        let whole = w.out.replace("\r\n ", "");
        assert_eq!(
            whole.lines().next().unwrap(),
            format!(
                "SUMMARY:{}",
                title.trim().replace(',', "\\,").replace(';', "\\;")
            )
        );
        assert!(w.out.ends_with(&format!(
            "X:{}\r\nX:{}\r\n a\r\n",
            "a".repeat(73),
            "a".repeat(73)
        )));
    }

    #[test]
    fn text_cannot_start_a_property_of_its_own() {
        let mut w = Writer { out: String::new() };
        w.text(
            "SUMMARY",
            "One\r\nATTENDEE:mailto:x@y.example\nTwo\u{7}\tthree\r\\",
        );
        assert_eq!(
            w.out,
            "SUMMARY:One\\nATTENDEE:mailto:x@y.example\\nTwo three\\\\\r\n"
        );
    }

    #[test]
    fn text_has_no_character_an_app_would_draw_as_a_box() {
        let mut w = Writer { out: String::new() };
        w.text(
            "LOCATION",
            "\u{feff}\u{a0}Town\u{a0}Hall,\u{202f}room\u{2060} 2\u{200b}, Har\u{ad}bor Street\u{2060}\u{a0}",
        );
        assert_eq!(w.out, "LOCATION:Town Hall\\, room 2\\, Harbor Street\r\n");
    }

    #[test]
    fn an_address_names_a_page_and_its_calendar() {
        assert_eq!(feed_of("/meetings/calendar"), Some(("/meetings", None)));
        assert_eq!(feed_of("/calendar"), Some(("/", None)));
        assert_eq!(
            feed_of("/a/b/calendar-town-events"),
            Some(("/a/b", Some("town-events")))
        );
        assert_eq!(feed_of("/meetings/calendars"), None);
        assert_eq!(feed_of("/meetings"), None);
    }
}
