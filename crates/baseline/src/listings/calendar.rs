//! A listing as a calendar: one month at a time, as a grid and as a list of the same month
//! (docs/theme.md, Calendars).
//!
//! - **Which listings.** One of a single content type that has a date field
//!   (`content::dates::of`). The Listing section's `display` asks for it; any other listing is
//!   drawn as a list, whatever the section says.
//! - **Which month.** `?month=YYYY-MM`, else the month it is now on the site's clock. Previous
//!   and Next lead [`REACH`] months each way from now. An address further out still answers, says
//!   `noindex`, and leads only back towards now, so following links from any page never leaves
//!   that range.
//! - **Which items.** Live ones, by their published revision, that pass the listing's rules, on
//!   the day of the type's date field. The listing's sort, fields and number per page are for
//!   lists. Items of one day are in order of time, the ones with no time to read first.
//! - **Kept up to date.** The page as it is without `?month=` is stored like any page, and is
//!   drawn again when an item of the type changes (`listing:<type>`), when the type does
//!   (`type:<name>`) and at the site's midnight ([`super::DAY_KEY`], and `rendered_page.fresh_until`
//!   for the time until that job has run). Other months are drawn when they are asked for and
//!   never stored, as the later pages of a list are.

use super::{DRAWING, Listing, Status, push_where, section_class};
use crate::content::dates::{self, When};
use crate::content::error::Result;
use crate::content::html::escape;
use crate::content::schema::FieldDef;
use crate::theme::words::{self, Words, capital};
use crate::timing;
use chrono::{DateTime, Datelike, Days, NaiveDate, Utc};
use jiff::tz::TimeZone;
use serde_json::{Map, Value};
use sqlx::{PgConnection, QueryBuilder};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

/// How many months before and after this one the links of a calendar lead to.
pub const REACH: i32 = 24;

/// The most items drawn in one month.
const MOST: i64 = 500;

/// A page that shows times or addresses of the site's own (its clock, its origin) depends on
/// this: Site basics drops such pages when either changes.
pub const SITE_KEY: &str = "site:basics";

/// A month of a year.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Month(i32);

impl Month {
    pub fn of(day: NaiveDate) -> Month {
        Month(day.year() * 12 + day.month0() as i32)
    }

    /// `2027-01`, as an address has it. Years from 1000 to 9999.
    pub fn parse(s: &str) -> Option<Month> {
        let (y, m) = s.split_once('-')?;
        if y.len() != 4 || m.len() != 2 || !s.bytes().all(|b| b.is_ascii_digit() || b == b'-') {
            return None;
        }
        let (y, m): (i32, u32) = (y.parse().ok()?, m.parse().ok()?);
        (y >= 1000 && (1..=12).contains(&m)).then(|| Month(y * 12 + m as i32 - 1))
    }

    /// The month an address asks for (`?month=2027-01`); `None` for none, or for one that is not
    /// a month.
    pub fn asked(query: Option<&str>) -> Option<Month> {
        query
            .unwrap_or("")
            .split('&')
            .find_map(|kv| kv.strip_prefix("month="))
            .and_then(Month::parse)
    }

    pub fn first(self) -> NaiveDate {
        NaiveDate::from_ymd_opt(self.0.div_euclid(12), self.0.rem_euclid(12) as u32 + 1, 1)
            .unwrap_or_default()
    }

    pub fn plus(self, months: i32) -> Month {
        Month(self.0 + months)
    }

    fn days(self) -> u32 {
        (self.plus(1).first() - self.first()).num_days() as u32
    }
}

impl std::fmt::Display for Month {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.first().format("%Y-%m"))
    }
}

#[cfg(test)]
tokio::task_local! {
    /// Another "now", for tests.
    pub static NOW: DateTime<Utc>;
}

/// `now`, or the moment a test says it is.
pub fn now_or(now: DateTime<Utc>) -> DateTime<Utc> {
    #[cfg(test)]
    if let Ok(t) = NOW.try_with(|t| *t) {
        return t;
    }
    now
}

/// The first moment of the day after `now`'s on `zone`'s clock: how long a page that says which
/// day it is stays right.
pub fn next_midnight(now: DateTime<Utc>, zone: &TimeZone) -> DateTime<Utc> {
    crate::fmt::local(now, zone)
        .date()
        .succ_opt()
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .and_then(|t| crate::fmt::from_local(t, zone))
        .unwrap_or(now)
}

/// A site's clock and address, by the database's time, as the listings' rules compare with
/// today.
pub struct Site {
    pub now: DateTime<Utc>,
    pub today: NaiveDate,
    pub zone: TimeZone,
    /// The site's own address, with no slash at the end.
    pub origin: String,
    pub name: String,
}

pub async fn site(conn: &mut PgConnection, site: Uuid) -> Result<Site> {
    let (now, zone, origin, name): (DateTime<Utc>, String, String, String) = timing::db(
        sqlx::query_as("SELECT now(), time_zone, origin, name FROM site WHERE id = $1")
            .bind(site)
            .fetch_one(conn),
    )
    .await?;
    let now = now_or(now);
    let zone = crate::fmt::tz(&zone);
    Ok(Site {
        now,
        today: crate::fmt::local(now, &zone).date(),
        zone,
        origin: crate::sites::shown_origin(origin)
            .trim_end_matches('/')
            .to_owned(),
        name,
    })
}

/// One item of a calendar.
#[derive(Clone, Debug)]
pub struct Entry {
    pub id: Uuid,
    pub path: String,
    pub title: String,
    pub when: When,
    pub values: Map<String, Value>,
    /// When it last changed for visitors.
    pub stamp: DateTime<Utc>,
}

#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    path: String,
    title: String,
    field_values: Value,
    stamp: DateTime<Utc>,
}

/// The fields of the listing's content type; `None` when it lists every type, or one that is
/// gone.
pub async fn type_fields(
    conn: &mut PgConnection,
    site: Uuid,
    l: &Listing,
) -> Result<Option<Vec<FieldDef>>> {
    let Some(t) = &l.content_type else {
        return Ok(None);
    };
    let v: Option<Value> = timing::db(
        sqlx::query_scalar(
            "SELECT fields FROM content_type WHERE site_id = $1 AND machine_name = $2",
        )
        .bind(site)
        .bind(t)
        .fetch_optional(conn),
    )
    .await?;
    Ok(v.and_then(|v| serde_json::from_value(v).ok()))
}

/// The listing's live items from `from` up to `to` (not included), in order: by day, then by
/// time with the ones that have none first, then by title. At most `most`; of more, the last.
pub async fn entries(
    conn: &mut PgConnection,
    site: Uuid,
    l: &Listing,
    fields: &[FieldDef],
    (from, to): (NaiveDate, NaiveDate),
    zone: &TimeZone,
    most: i64,
) -> Result<Vec<Entry>> {
    let Some(f) = dates::of(fields) else {
        return Ok(Vec::new());
    };
    // `calendar_date` is the value as written: a time with an offset can be a day off the site's
    // own, so look a day further each way and keep what is in range on the site's clock.
    let mut q = QueryBuilder::new("WITH chosen AS (SELECT i.id");
    push_where(conn, &mut q, site, l, Status::Published).await?;
    q.push(" AND i.calendar_date >= ")
        .push_bind((from - Days::new(1)).to_string());
    q.push(" AND i.calendar_date < ")
        .push_bind((to + Days::new(1)).to_string());
    q.push(" ORDER BY i.calendar_date DESC, i.id DESC LIMIT ")
        .push_bind(most);
    q.push(
        ") SELECT i.id, i.path, r.title, r.field_values,
                  greatest(i.published_at, r.created_at) AS stamp
             FROM chosen JOIN content_item i ON i.id = chosen.id
             JOIN content_revision r ON r.id = i.published_revision_id",
    );
    let rows: Vec<Row> = timing::db(q.build_query_as().fetch_all(&mut *conn)).await?;
    let mut out: Vec<Entry> = rows
        .into_iter()
        .filter_map(|r| {
            let Value::Object(values) = r.field_values else {
                return None;
            };
            let when = f.read(&values, zone)?;
            (when.day >= from && when.day < to).then_some(Entry {
                id: r.id,
                path: r.path,
                title: r.title,
                when,
                values,
                stamp: r.stamp,
            })
        })
        .collect();
    out.sort_by(|a, b| (a.when.order(), &a.title, a.id).cmp(&(b.when.order(), &b.title, b.id)));
    Ok(out)
}

/// The listing as a calendar, or `None` when it can only be a list. `heading` is the section's
/// own. The caller records what the listing itself depends on (`super::keys`).
pub async fn html(
    conn: &mut PgConnection,
    site_id: Uuid,
    l: &Listing,
    heading: &str,
    heading_id: &str,
    deps: &mut BTreeSet<String>,
) -> Result<Option<String>> {
    if let Some(t) = &l.content_type {
        // Its first date field can become another one.
        deps.insert(format!("type:{t}"));
    }
    let Some(fields) = type_fields(conn, site_id, l).await? else {
        return Ok(None);
    };
    if dates::of(&fields).is_none() {
        return Ok(None);
    }
    deps.insert(super::DAY_KEY.to_owned());
    deps.insert(SITE_KEY.to_owned());
    let site = site(conn, site_id).await?;
    let now = Month::of(site.today);
    let month = DRAWING.try_with(|d| d.month).ok().flatten().unwrap_or(now);
    let entries = entries(
        conn,
        site_id,
        l,
        &fields,
        (month.first(), month.plus(1).first()),
        &site.zone,
        MOST,
    )
    .await?;
    let nth = DRAWING
        .try_with(|d| {
            if month != now {
                d.other.set(Some((month, (month.0 - now.0).abs() > REACH)));
            }
            d.drawn.set(d.drawn.get() + 1);
            d.drawn.get()
        })
        .unwrap_or(1);
    // The feed is an address under the page's own (`content::ics`).
    let page: Option<String> = match crate::theme::current_item() {
        Some(id) => {
            timing::db(
                sqlx::query_scalar("SELECT path FROM content_item WHERE id = $1")
                    .bind(id)
                    .fetch_optional(&mut *conn),
            )
            .await?
        }
        None => None,
    };
    let feed = page.map(|p| format!("{}{}", site.origin, feed_path(&p, l, nth)));
    let (w, lang) = words::current();
    Ok(Some(draw(&View {
        month,
        now,
        today: site.today,
        tails: told_apart(
            &entries
                .iter()
                .map(|e| (e.title.as_str(), Some(&e.when)))
                .collect::<Vec<_>>(),
            Tell::Always,
            w,
        ),
        entries: &entries,
        class: format!(
            "{} listing-calendar",
            section_class(l.content_type.as_deref())
        ),
        heading,
        heading_id,
        feed: feed.as_deref(),
        w,
        lang: &lang,
    })))
}

/// The address of the feed of the page's `nth` calendar: `/meetings/calendar.ics` for the
/// first; for another, the listing's name too (`/meetings/calendar-library-events.ics`), so it
/// stays the same when sections move. A page's address has no dots, so none can be taken.
pub fn feed_path(page: &str, l: &Listing, nth: u32) -> String {
    let base = page.trim_end_matches('/');
    if nth <= 1 {
        return format!("{base}/calendar.ics");
    }
    format!("{base}/calendar-{}.ics", feed_name(l))
}

/// A calendar's name in the address of its feed.
pub fn feed_name(l: &Listing) -> String {
    let name = if l.machine_name.is_empty() {
        l.content_type.as_deref().unwrap_or("")
    } else {
        &l.machine_name
    };
    crate::theme::class_of(name)
}

/// When [`told_apart`] says a link's date.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tell {
    /// Every link, without the year: a calendar shows one month.
    Always,
    /// Links that share their words with another, with the year: a list can go over several.
    Shared,
}

/// The words that tell links with the same title apart, for a reader who hears a page's links
/// one after another (WCAG 2.4.4): a board's meetings all have the board's name. For each
/// `(title, when)`: "January 11", or "January 11, 6 p.m." when another has its title and its
/// day; "" for one that needs none, or has no date. A title that says its day already ("Select
/// Board, January 11") does not say it twice. Two with the same title, day and time stay as
/// they are.
pub fn told_apart(items: &[(&str, Option<&When>)], tell: Tell, w: &Words) -> Vec<String> {
    let same = |a: &str, b: &str| a.trim().to_lowercase() == b.trim().to_lowercase();
    items
        .iter()
        .enumerate()
        .map(|(i, (title, when))| {
            let Some(when) = when else {
                return String::new();
            };
            let mut others = items
                .iter()
                .enumerate()
                .filter(|(j, (t, _))| *j != i && same(t, title))
                .map(|(_, (_, o))| o)
                .peekable();
            if tell == Tell::Shared && others.peek().is_none() {
                return String::new();
            }
            let day = match tell {
                Tell::Always => w.month_day(when.day),
                Tell::Shared => w.long_day(when.day),
            };
            let mut tail = Vec::new();
            if !title
                .to_lowercase()
                .contains(&w.month_day(when.day).to_lowercase())
            {
                tail.push(day);
            }
            let time = time_words(when, w);
            if !time.is_empty() && others.flatten().any(|o| o.day == when.day) {
                tail.push(time);
            }
            tail.join(", ")
        })
        .collect()
}

/// A link to an item: its title, and `tail` for screen readers ([`told_apart`]).
pub fn item_link(path: &str, title: &str, tail: &str, w: &Words, lang: &str) -> String {
    let tail = if tail.is_empty() {
        String::new()
    } else {
        format!(
            "<span class=\"sr-only\"{}>, {}</span>",
            w.attr(lang),
            escape(tail)
        )
    };
    format!("<a href=\"{}\">{}{tail}</a>", escape(path), escape(title))
}

/// Everything a calendar's markup is made of.
struct View<'a> {
    month: Month,
    now: Month,
    today: NaiveDate,
    entries: &'a [Entry],
    /// For each entry, the words its links say after its title ([`told_apart`]).
    tails: Vec<String>,
    class: String,
    heading: &'a str,
    heading_id: &'a str,
    /// The feed's whole address; none where the calendar is on no page.
    feed: Option<&'a str>,
    w: &'static Words,
    lang: &'a str,
}

impl View<'_> {
    /// Whether a calendar links to `m`: a month in [`REACH`] of now, or one closer to now than
    /// the month shown is.
    fn leads_to(&self, m: Month) -> bool {
        let far = |m: Month| (m.0 - self.now.0).abs();
        far(m) <= REACH || far(m) < far(self.month)
    }
}

/// An entry's time as visitors see it: in the words it was written in, or worked out from the
/// date. "" when there is none.
pub fn time_words(when: &When, w: &Words) -> String {
    match when.time {
        Some(t) if when.from_date => w.time(t.start),
        _ => dates::keep_together(&when.words),
    }
}

/// The markup (docs/theme.md).
fn draw(v: &View<'_>) -> String {
    let w = v.w;
    let first = v.month.first();
    let name = w.month_year(first);
    // ` lang="en"` where Baseline has no words in the page's language.
    let a = w.attr(v.lang);
    let title = capital(&name);
    let h2 = if v.heading.is_empty() {
        format!("<h2 id=\"{}\"{a}>{}</h2>\n", v.heading_id, escape(&title))
    } else {
        format!(
            "<h2 id=\"{}\">{}: {}</h2>\n",
            v.heading_id,
            escape(v.heading),
            w.html(&name, v.lang)
        )
    };
    let mut nav = String::new();
    for (step, rel, words) in [(-1, "prev", w.previous_month), (1, "next", w.next_month)] {
        let to = v.month.plus(step);
        if v.leads_to(to) {
            nav.push_str(&format!(
                "<li><a rel=\"{rel}\" href=\"?month={to}\"{a}>{}<span class=\"sr-only\">{}</span></a></li>",
                escape(words),
                escape(&w.to_month.replace("{month}", &w.month_year(to.first())))
            ));
        }
    }
    let mut out = format!(
        "<section class=\"{}\" aria-labelledby=\"{}\">\n{h2}<nav class=\"cal-nav\" aria-label=\"{}\"><ul>{nav}</ul></nav>\n",
        v.class,
        v.heading_id,
        escape(w.month)
    );
    out.push_str(&grid(v, &title));
    out.push_str(&list(v));
    if let Some(feed) = v.feed {
        // Calendar apps subscribe to a `webcal:` address. Where none is set up for those, and
        // for services that ask for an address, the file itself.
        let bare = feed.split_once("://").map_or(feed, |(_, rest)| rest);
        out.push_str(&format!(
            "<p class=\"cal-feed\"><a class=\"cal-subscribe\" href=\"webcal://{}\"{a}>{}</a> <a class=\"cal-feed-url\" href=\"{}\"{a}>{}</a></p>\n",
            escape(bare),
            escape(w.subscribe),
            escape(feed),
            escape(w.calendar_file)
        ));
    }
    out.push_str("</section>\n");
    out
}

/// `table.cal`: weeks from Sunday to Saturday.
fn grid(v: &View<'_>, title: &str) -> String {
    let w = v.w;
    let a = w.attr(v.lang);
    let first = v.month.first();
    let mut out = format!(
        "<table class=\"cal\"><caption class=\"sr-only\"{a}>{}</caption>\n<thead><tr{a}>",
        escape(title)
    );
    for (long, short) in w.weekdays.iter().zip(w.weekdays_short) {
        out.push_str(&format!(
            "<th scope=\"col\"><abbr title=\"{}\">{}</abbr></th>",
            escape(&capital(long)),
            escape(&capital(short))
        ));
    }
    out.push_str("</tr></thead>\n<tbody>\n<tr>");
    let empty = "<td class=\"cal-empty\"></td>";
    let mut column = first.weekday().num_days_from_sunday();
    out.push_str(&empty.repeat(column as usize));
    let mut entries = v.entries.iter().zip(&v.tails).peekable();
    for d in 0..v.month.days() {
        if column == 7 {
            out.push_str("</tr>\n<tr>");
            column = 0;
        }
        let day = first + Days::new(u64::from(d));
        let today = if day == v.today {
            " class=\"cal-today\" aria-current=\"date\""
        } else {
            ""
        };
        out.push_str(&format!(
            "<td{today}><time datetime=\"{day}\">{}</time>",
            day.day()
        ));
        let mut li = String::new();
        while let Some((e, tail)) = entries.next_if(|(e, _)| e.when.day == day) {
            li.push_str(&format!(
                "<li>{}{}</li>",
                item_link(&e.path, &e.title, tail, w, v.lang),
                time_span(&e.when, w)
            ));
        }
        if !li.is_empty() {
            out.push_str(&format!("<ul>{li}</ul>"));
        }
        out.push_str("</td>");
        column += 1;
    }
    out.push_str(&empty.repeat(7 - column as usize));
    out.push_str("</tr>\n</tbody></table>\n");
    out
}

/// ` <span class="cal-time">6 p.m.</span>`, or nothing.
fn time_span(when: &When, w: &Words) -> String {
    let t = time_words(when, w);
    if t.is_empty() {
        return t;
    }
    format!(" <span class=\"cal-time\">{}</span>", escape(&t))
}

/// `ol.cal-list`: the month's items one after another, with their place and calendar file.
fn list(v: &View<'_>) -> String {
    let w = v.w;
    let a = w.attr(v.lang);
    if v.entries.is_empty() {
        return format!(
            "<p class=\"cal-none\"{a}>{}</p>\n",
            escape(
                &w.calendar_empty
                    .replace("{month}", &w.month_year(v.month.first()))
            )
        );
    }
    let mut out = String::from("<ol class=\"cal-list\">\n");
    for (e, tail) in v.entries.iter().zip(&v.tails) {
        let place = if e.when.place.is_empty() {
            String::new()
        } else {
            format!("<p class=\"cal-where\">{}</p>", escape(&e.when.place))
        };
        out.push_str(&format!(
            "<li><div class=\"cal-when\"><time datetime=\"{}\"{a}>{}</time>{}</div><div class=\"cal-what\">{}{place}{}</div></li>\n",
            e.when.day,
            escape(&w.weekday_day(e.when.day)),
            time_span(&e.when, w),
            item_link(&e.path, &e.title, tail, w, v.lang),
            add_link(&e.path, &e.title, tail, w, v.lang)
        ));
    }
    out.push_str("</ol>\n");
    out
}

/// `a.cal-add`: the calendar file of the item at `path` (`content::ics`), named for screen
/// readers by the item and its day (`tail`: "January 11"). Nothing for the home page, whose address has no name to put
/// `.ics` after.
pub fn add_link(path: &str, title: &str, tail: &str, w: &Words, lang: &str) -> String {
    if path == "/" {
        return String::new();
    }
    let tail = if tail.is_empty() {
        String::new()
    } else {
        format!(", {}", w.html(tail, lang))
    };
    format!(
        "<a class=\"cal-add\" href=\"{}.ics\">{}<span class=\"sr-only\">: {}{tail}</span></a>",
        escape(path),
        w.html(w.add_to_calendar, lang),
        escape(title)
    )
}

/// What a site's content types and saved listings can be shown as and narrowed by: the Listing
/// section offers no other choice.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Listable {
    pub types: BTreeMap<String, ListableType>,
    /// Saved listings of one content type: its machine name.
    pub listings: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct ListableType {
    /// It has a date field.
    pub calendar: bool,
    /// Its fields with a set of values, `(name, label)` (`super::filter::field`).
    pub filters: Vec<(String, String)>,
}

/// SQL for [`Listable`] as JSON; `$site` is the site's id as SQL.
macro_rules! listable_sql {
    ($site:literal) => {
        concat!(
            "jsonb_build_object(
               'types', (SELECT coalesce(jsonb_object_agg(ct.machine_name, jsonb_build_object(
                            'calendar', content_date_field(ct.fields) IS NOT NULL,
                            'filters', (SELECT coalesce(jsonb_agg(jsonb_build_array(
                                                   f.value ->> 'name', f.value ->> 'label') ORDER BY f.n), '[]')
                                          FROM jsonb_array_elements(ct.fields) WITH ORDINALITY AS f (value, n)
                                         WHERE (f.value ->> 'kind' = 'list'
                                                OR (f.value ->> 'kind' = 'reference'
                                                    AND f.value ->> 'target' = 'term'))
                                           AND coalesce(jsonb_typeof(f.value -> 'group'), 'null') = 'null'))),
                            '{}')
                           FROM content_type ct WHERE ct.site_id = ",
            $site,
            "),
               'listings', (SELECT coalesce(jsonb_object_agg(li.machine_name, li.content_type), '{}')
                              FROM listing li
                             WHERE li.content_type IS NOT NULL AND li.site_id = ",
            $site,
            "))"
        )
    };
}
pub(crate) use listable_sql;

pub async fn listable(conn: &mut PgConnection, site: Uuid) -> Result<Listable> {
    let v: Value = timing::db(
        sqlx::query_scalar(concat!("SELECT ", listable_sql!("$1")))
            .bind(site)
            .fetch_one(conn),
    )
    .await?;
    Ok(serde_json::from_value(v)?)
}

impl Listable {
    /// The content type a Listing section with these values lists, when it is one.
    pub fn of(&self, values: &Map<String, Value>) -> Option<&ListableType> {
        let s = |k: &str| values.get(k).and_then(Value::as_str).unwrap_or("").trim();
        let name = match s("listing") {
            "" => s("content_type"),
            l => self.listings.get(l)?,
        };
        self.types.get(name)
    }
}

/// Whether a Listing section's values ask for a calendar.
pub fn wanted(values: &Map<String, Value>) -> bool {
    values.get("display").and_then(Value::as_str) == Some("calendar")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::words::{EN, ES};

    fn m(s: &str) -> Month {
        Month::parse(s).unwrap()
    }

    #[test]
    fn a_month_is_read_strictly() {
        assert_eq!(Month::asked(Some("month=2027-01")), Some(m("2027-01")));
        assert_eq!(
            Month::asked(Some("page=2&month=2027-12")),
            Some(m("2027-12"))
        );
        for bad in [
            "month=",
            "month=2027",
            "month=2027-13",
            "month=2027-00",
            "month=27-01",
            "month=2027-1",
            "month=+027-01",
            "month=0999-01",
            "month=2027-01-01",
            "q=1",
        ] {
            assert_eq!(Month::asked(Some(bad)), None, "{bad}");
        }
        assert_eq!(Month::asked(None), None);
        assert_eq!(m("2026-12").plus(1).to_string(), "2027-01");
        assert_eq!(m("2027-01").plus(-1).to_string(), "2026-12");
        assert_eq!(
            (
                m("2028-02").days(),
                m("2027-02").days(),
                m("2027-12").days()
            ),
            (29, 28, 31)
        );
        assert!(m("2026-12") < m("2027-01"));
    }

    #[test]
    fn midnight_is_the_sites_own() {
        let zone = crate::fmt::tz("America/New_York");
        let at = |s: &str| s.parse::<DateTime<Utc>>().unwrap();
        // The last evening of January there is already February in UTC.
        assert_eq!(
            next_midnight(at("2027-02-01T03:00:00Z"), &zone),
            at("2027-02-01T05:00:00Z")
        );
        assert_eq!(
            next_midnight(at("2027-02-01T05:00:00Z"), &zone),
            at("2027-02-02T05:00:00Z")
        );
        // The days the clocks change are 23 and 25 hours long.
        assert_eq!(
            next_midnight(at("2027-03-14T05:00:00Z"), &zone),
            at("2027-03-15T04:00:00Z")
        );
        assert_eq!(
            next_midnight(at("2027-11-07T04:00:00Z"), &zone),
            at("2027-11-08T05:00:00Z")
        );
    }

    fn entry(day: &str, title: &str, words: &str, place: &str) -> Entry {
        let day: NaiveDate = day.parse().unwrap();
        Entry {
            id: Uuid::nil(),
            path: format!("/meetings/{}", title.to_lowercase().replace(' ', "-")),
            title: title.into(),
            when: When {
                day,
                time: dates::read_time(words, day, &TimeZone::UTC),
                from_date: false,
                words: words.into(),
                place: place.into(),
            },
            values: Map::new(),
            stamp: DateTime::default(),
        }
    }

    fn tails(entries: &[Entry], w: &Words) -> Vec<String> {
        let items: Vec<(&str, Option<&When>)> = entries
            .iter()
            .map(|e| (e.title.as_str(), Some(&e.when)))
            .collect();
        told_apart(&items, Tell::Always, w)
    }

    fn view<'a>(month: &str, today: &str, entries: &'a [Entry], heading: &'a str) -> View<'a> {
        let today: NaiveDate = today.parse().unwrap();
        View {
            month: m(month),
            now: Month::of(today),
            today,
            entries,
            tails: tails(entries, &EN),
            class: "listing listing-meeting listing-calendar".into(),
            heading,
            heading_id: "s-1",
            feed: Some("https://town.example/meetings/calendar.ics"),
            w: &EN,
            lang: "en",
        }
    }

    #[test]
    fn the_markup_is_the_contracts() {
        let e = [entry(
            "2027-01-11",
            "Select Board",
            "6 p.m.",
            "Town Hall, 12 Harbor Street",
        )];
        let html = draw(&view("2027-01", "2027-01-04", &e, ""));
        for part in [
            "<section class=\"listing listing-meeting listing-calendar\" aria-labelledby=\"s-1\">\n<h2 id=\"s-1\">January 2027</h2>\n",
            "<nav class=\"cal-nav\" aria-label=\"Month\"><ul><li><a rel=\"prev\" href=\"?month=2026-12\">Previous<span class=\"sr-only\"> month, December 2026</span></a></li><li><a rel=\"next\" href=\"?month=2027-02\">Next<span class=\"sr-only\"> month, February 2027</span></a></li></ul></nav>",
            "<table class=\"cal\"><caption class=\"sr-only\">January 2027</caption>\n<thead><tr><th scope=\"col\"><abbr title=\"Sunday\">Sun</abbr></th>",
            "<td class=\"cal-empty\"></td><td><time datetime=\"2027-01-01\">1</time></td><td><time datetime=\"2027-01-02\">2</time></td></tr>",
            "<td class=\"cal-today\" aria-current=\"date\"><time datetime=\"2027-01-04\">4</time></td>",
            "<td><time datetime=\"2027-01-11\">11</time><ul><li><a href=\"/meetings/select-board\">Select Board<span class=\"sr-only\">, January 11</span></a> <span class=\"cal-time\">6\u{a0}p.m.</span></li></ul></td>",
            "<ol class=\"cal-list\">\n<li><div class=\"cal-when\"><time datetime=\"2027-01-11\">Monday, January 11</time> <span class=\"cal-time\">6\u{a0}p.m.</span></div><div class=\"cal-what\"><a href=\"/meetings/select-board\">Select Board<span class=\"sr-only\">, January 11</span></a><p class=\"cal-where\">Town Hall, 12 Harbor Street</p><a class=\"cal-add\" href=\"/meetings/select-board.ics\">Add to calendar<span class=\"sr-only\">: Select Board, January 11</span></a></div></li>\n</ol>",
            "<p class=\"cal-feed\"><a class=\"cal-subscribe\" href=\"webcal://town.example/meetings/calendar.ics\">Subscribe to this calendar</a> <a class=\"cal-feed-url\" href=\"https://town.example/meetings/calendar.ics\">Calendar file (.ics)</a></p>",
        ] {
            assert!(html.contains(part), "{part}\n---\n{html}");
        }
        // Whole weeks: January 2027 starts on a Friday and ends on a Sunday.
        assert_eq!(html.matches("<tr>").count(), 1 + 6);
        assert_eq!(html.matches("<td").count(), 42);
        assert_eq!(html.matches("cal-empty").count(), 5 + 6);
        assert_eq!(html.matches("cal-today").count(), 1);
    }

    #[test]
    fn a_month_that_fits_its_weeks_has_no_empty_days() {
        // February 2026 is four weeks from a Sunday.
        let html = draw(&view("2026-02", "2027-01-04", &[], ""));
        assert_eq!(html.matches("<td").count(), 28);
        assert!(!html.contains("cal-empty") && !html.contains("cal-today"));
        assert!(
            html.contains("<p class=\"cal-none\">Nothing on the calendar in February 2026.</p>")
        );
        assert!(!html.contains("cal-list"));
    }

    #[test]
    fn links_lead_no_further_than_two_years() {
        let links = |month: &str| {
            let html = draw(&view(month, "2027-01-04", &[], ""));
            (
                html.contains(&format!(
                    "rel=\"prev\" href=\"?month={}\"",
                    m(month).plus(-1)
                )),
                html.contains(&format!(
                    "rel=\"next\" href=\"?month={}\"",
                    m(month).plus(1)
                )),
            )
        };
        assert_eq!(links("2027-01"), (true, true));
        assert_eq!(links("2025-02"), (true, true));
        assert_eq!(links("2025-01"), (false, true), "the first month");
        assert_eq!(links("2029-01"), (true, false), "the last month");
        // Further out: only back towards now.
        assert_eq!(links("2019-06"), (false, true));
        assert_eq!(links("2040-06"), (true, false));
        assert_eq!(links("2024-12"), (false, true));
    }

    #[test]
    fn another_language_and_a_heading() {
        let e = [entry("2027-01-11", "Select Board", "", "")];
        let mut v = view("2027-01", "2027-01-04", &e, "Reuniones & más");
        v.w = &ES;
        v.tails = tails(&e, &ES);
        v.lang = "es";
        let html = draw(&v);
        assert!(
            html.contains("<h2 id=\"s-1\">Reuniones &amp; más: enero de 2027</h2>"),
            "{html}"
        );
        assert!(html.contains("<caption class=\"sr-only\">Enero de 2027</caption>"));
        assert!(html.contains("<time datetime=\"2027-01-11\">Lunes, 11 de enero</time></div>"));
        assert!(html.contains(
            ">Añadir al calendario<span class=\"sr-only\">: Select Board, 11 de enero</span>"
        ));
        assert!(!html.contains("cal-time") && !html.contains("cal-where"));
        // A language Baseline has no words in: English, and it says so.
        v.w = &EN;
        v.lang = "vi";
        let html = draw(&v);
        assert!(
            html.contains("más: <span lang=\"en\">January 2027</span></h2>"),
            "{html}"
        );
        assert!(html.contains("<caption class=\"sr-only\" lang=\"en\">"));
    }

    #[test]
    fn links_that_share_a_title_say_their_day() {
        let e = [
            entry("2027-01-11", "Select Board", "9 a.m.", ""),
            entry("2027-01-11", "Select board ", "6 p.m.", ""),
            entry("2027-01-25", "Select Board", "6 p.m.", ""),
            entry("2028-01-25", "Select Board", "", ""),
            entry("2027-01-07", "Harbor Committee", "5 p.m.", ""),
            entry("2027-02-01", "Budget", "", ""),
            entry("2027-02-01", "Budget", "", ""),
        ];
        let mut items: Vec<(&str, Option<&When>)> = e
            .iter()
            .map(|e| (e.title.as_str(), Some(&e.when)))
            .collect();
        items.push(("Budget", None));
        assert_eq!(
            told_apart(&items, Tell::Shared, &EN),
            [
                "January 11, 2027, 9\u{a0}a.m.",
                "January 11, 2027, 6\u{a0}p.m.",
                "January 25, 2027",
                "January 25, 2028",
                "",
                "February 1, 2027",
                "February 1, 2027",
                ""
            ]
        );
        assert_eq!(told_apart(&items[4..5], Tell::Always, &EN), ["January 7"]);
        // A title that has its day in it.
        let e = [
            entry("2027-01-11", "Select Board, January 11", "9 a.m.", ""),
            entry("2027-01-11", "Select Board, January 11", "6 p.m.", ""),
            entry("2027-01-12", "Budget, January 12", "6 p.m.", ""),
        ];
        assert_eq!(tails(&e, &EN), ["9\u{a0}a.m.", "6\u{a0}p.m.", ""]);
        assert_eq!(told_apart(&items[4..5], Tell::Always, &ES), ["7 de enero"]);
    }

    #[test]
    fn a_feeds_address_is_under_the_pages() {
        let l = Listing {
            machine_name: "library_events".into(),
            content_type: Some("event".into()),
            ..Listing::default()
        };
        assert_eq!(feed_path("/meetings", &l, 1), "/meetings/calendar.ics");
        assert_eq!(feed_path("/", &l, 1), "/calendar.ics");
        assert_eq!(
            feed_path("/meetings", &l, 2),
            "/meetings/calendar-library-events.ics"
        );
        let t = Listing {
            machine_name: String::new(),
            ..l
        };
        assert_eq!(
            feed_path("/meetings", &t, 2),
            "/meetings/calendar-event.ics"
        );
    }
}
