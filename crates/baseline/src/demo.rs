//! The Cabot Cove demo site (`baseline demo load`, docs/demo.md).
//!
//! Cabot Cove is a fictional town. Its content types, taxonomies, pictures, the agenda its
//! meeting links to, form, listings, pages, menus and footer notice are in `demo/cabot/` and
//! are built into the binary, so the command works wherever the server does.
//!
//! Everything is made through the functions the admin screens, the JSON API and the MCP tools
//! call (`content::items`, `content::types`, `taxonomy`, `menus`, `listings`, `forms`,
//! `media`, `theme::frame`), acting as the install's first administrator: pages get real
//! revisions and audit entries, pictures get derivatives from the job queue, published pages
//! are drawn into the page store and checked for accessibility, and the search index is
//! brought up to date.
//!
//! - **It makes no person, password, token or secret.** The administrator comes from the
//!   installer; without one, [`load`] refuses.
//! - **It sends a few things for review, once** ([`review_samples`]), so the review queue has
//!   something in it: changes to three pages and one new page, some sent by an agent it makes
//!   for the purpose (no token, no role). Visitors see none of it.
//! - **Running it again changes nothing.** Each thing is found by its name (a type's or
//!   listing's machine name, a term's name, a file's hash, a page's address) and left alone
//!   when it is there.
//! - **It refuses a site that has other pages**, unless forced. A page is the demo's when its
//!   first revision carries [`MARK`].
//! - **`reset` brings a site loaded earlier up to date**: each of the demo's pages that
//!   differs from the data gets a new revision, a page whose address has changed is moved (the
//!   old address redirects), and the footer notice is put back.
//! - **Its dates follow the day it is loaded.** The events, the meeting and the news stories
//!   are dated in the data as the sample had them (late 2026); [`Dates`] moves them by whole
//!   weeks so the first event is a few days ahead and the newest story is this week's. A date
//!   in a sentence moves with them. Only `reset` moves the dates of pages that are there
//!   already.
//! - **Its look is a stylesheet, when there is one** ([`Theme`]). A build made with a
//!   `demo/cabot/theme/` folder (`site.css`, and woff2 fonts in `fonts/`) carries it, and the
//!   loader gives it to the site (`crate::theme::stylesheet`); so does a folder named at run
//!   time (`--theme <dir>`). Without either the demo is plain HTML, as the default theme
//!   draws it. A site that already has a stylesheet keeps it; `reset` puts the demo's back.
//!   [`set_theme`] (`baseline demo theme`) gives a site a stylesheet and touches nothing else,
//!   for a site whose pages are not to be loaded or put back.

use crate::admin::content::checks;
use crate::content::items::{self, CreateInput, SaveInput, TransitionInput};
use crate::content::schema::ContentType;
use crate::content::schema::SectionType;
use crate::content::validate::{self, Section, SectionInput};
use crate::content::workflow::Action;
use crate::content::{Actor, Problem, render, types};
use crate::theme::frame;
use crate::{forms, jobs, listings, media, menus, sites, taxonomy};
use anyhow::{Context, anyhow, bail};
use axum::body::Bytes;
use axum::http::StatusCode;
use chrono::{Duration, NaiveDate};
use serde::Deserialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::collections::{BTreeMap, HashMap};
use uuid::Uuid;

/// The message on the first revision of every page the demo makes.
pub const MARK: &str = "Loaded from the Cabot Cove demo";
const RESET_MARK: &str = "Put back by the Cabot Cove demo";

const STRUCTURE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../demo/cabot/structure.json"
));
const PAGES: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../demo/cabot/pages.json"
));

/// What the demo sends for review, so the review queue has something in it (C14).
const REVIEW: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../demo/cabot/review.json"
));
/// The message on each revision the demo sends for review.
pub const REVIEW_MARK: &str = "Sent for review by the Cabot Cove demo";

macro_rules! built_in {
    ($name:literal) => {
        (
            $name,
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../demo/cabot/media/",
                $name
            ))
            .as_slice(),
        )
    };
}

/// The demo's files, by file name: its pictures, and the agenda the Meeting page links to
/// (where each came from is in `demo/cabot/CREDITS.md`).
const FILES: &[(&str, &[u8])] = &[
    built_in!("harbor.jpg"),
    built_in!("boat.jpg"),
    built_in!("lighthouse.jpg"),
    built_in!("woods.jpg"),
    built_in!("select-board-agenda.pdf"),
];

/// A theme folder as `build.rs` writes it into the build: the stylesheet, and each font's file
/// name and bytes.
type BuiltInTheme = (&'static str, &'static [(&'static str, &'static [u8])]);

// `BUILT_IN_THEME`: `demo/cabot/theme/`, if the folder was there when this was built.
include!(concat!(env!("OUT_DIR"), "/demo_theme.rs"));

/// A stylesheet and its fonts for the demo site: what `crate::theme::stylesheet` keeps for a
/// site, as files. A folder holds one as `site.css` and, beside it, `fonts/` with the woff2
/// files the stylesheet names (`url("fonts/Name.woff2")`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Theme {
    css: String,
    /// (file name, bytes), in name order.
    fonts: Vec<(String, Vec<u8>)>,
}

impl Theme {
    pub fn new(css: &str, mut fonts: Vec<(String, Vec<u8>)>) -> Theme {
        fonts.sort_by(|a, b| a.0.cmp(&b.0));
        Theme {
            // As the site keeps it: without a byte-order mark.
            css: css.strip_prefix('\u{feff}').unwrap_or(css).to_owned(),
            fonts,
        }
    }

    /// The one this build carries: `demo/cabot/theme/`, when the folder was there at build
    /// time (`build.rs`). `None` otherwise: the build works without it.
    pub fn built_in() -> Option<Theme> {
        BUILT_IN_THEME.map(|(css, fonts)| {
            Theme::new(
                css,
                fonts
                    .iter()
                    .map(|(name, bytes)| ((*name).to_owned(), bytes.to_vec()))
                    .collect(),
            )
        })
    }

    /// The one in a folder, read now: `<dir>/site.css` and `<dir>/fonts/*.woff2`. Other files
    /// in `fonts/` (a licence, say) are left alone.
    pub fn from_dir(dir: &std::path::Path) -> anyhow::Result<Theme> {
        let file = dir.join("site.css");
        let css = std::fs::read_to_string(&file).with_context(|| {
            format!(
                "{}: a theme folder holds site.css and, beside it, fonts/ with its woff2 files",
                file.display()
            )
        })?;
        let mut fonts = Vec::new();
        match std::fs::read_dir(dir.join("fonts")) {
            Ok(entries) => {
                for entry in entries {
                    let path = entry?.path();
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    if name.ends_with(".woff2") && path.is_file() {
                        let bytes =
                            std::fs::read(&path).with_context(|| path.display().to_string())?;
                        fonts.push((name, bytes));
                    }
                }
            }
            // No fonts folder: a stylesheet that uses the visitor's own fonts.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| dir.join("fonts").display().to_string()),
        }
        Ok(Theme::new(&css, fonts))
    }

    /// The name `crate::theme::stylesheet` gives this bundle.
    fn hash(&self) -> String {
        crate::theme::stylesheet::hash_of(&self.css, &self.files())
    }

    fn files(&self) -> Vec<(String, Bytes)> {
        self.fonts
            .iter()
            .map(|(name, bytes)| (name.clone(), Bytes::from(bytes.clone())))
            .collect()
    }

    /// The whole bundle, as Settings › Stylesheet would send it: this stylesheet and exactly
    /// these fonts.
    fn input(&self) -> crate::theme::stylesheet::Input {
        use crate::theme::stylesheet::{FontInput, Input};
        Input {
            css: Some(Bytes::from(self.css.clone())),
            fonts: Some(
                self.files()
                    .into_iter()
                    .map(|(name, bytes)| FontInput {
                        name,
                        bytes: Some(bytes),
                    })
                    .collect(),
            ),
        }
    }
}

#[derive(Deserialize)]
struct Structure {
    vocabularies: Vec<VocabularyIn>,
    content_types: Vec<ContentType>,
    media: Vec<MediaIn>,
    forms: Vec<forms::Form>,
    listings: Vec<Value>,
    menus: Vec<MenuIn>,
    /// Addresses the demo used before, and where those pages are now.
    #[serde(default)]
    moved: Vec<MovedIn>,
    footer_notice: String,
}

#[derive(Deserialize)]
struct MovedIn {
    from: String,
    to: String,
}

#[derive(Deserialize)]
struct VocabularyIn {
    machine_name: String,
    label: String,
    description: String,
    terms: Vec<String>,
}

#[derive(Deserialize)]
struct MediaIn {
    key: String,
    /// The file in `demo/cabot/media/`.
    file: String,
    /// A document's title: the words of the link to it (`media::html::file_link`). Left out,
    /// it is worked out from the file's name, as for any upload.
    #[serde(default)]
    title: String,
    /// A picture's description.
    #[serde(default)]
    alt_text: String,
    #[serde(default)]
    credit: String,
}

#[derive(Deserialize)]
struct MenuIn {
    machine_name: String,
    links: Vec<LinkIn>,
}

#[derive(Deserialize)]
struct LinkIn {
    label: String,
    /// A page of the demo, by its address …
    #[serde(default)]
    path: Option<String>,
    /// … or any address.
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    children: Vec<LinkIn>,
}

#[derive(Deserialize)]
struct PageIn {
    #[serde(rename = "type")]
    type_name: String,
    path: String,
    values: Map<String, Value>,
    sections: Vec<SectionInput>,
}

/// `demo/cabot/review.json`: the agent that asks for some of the reviews, changes to pages of
/// the demo, and pages that are new.
#[derive(Deserialize)]
struct ReviewIn {
    agent: AgentIn,
    changes: Vec<ChangeIn>,
    pages: Vec<NewPageIn>,
}

#[derive(Deserialize)]
struct AgentIn {
    name: String,
    connects_as: String,
    description: String,
}

/// Who sends a sample for review: the demo's agent, or the administrator.
#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ByIn {
    Agent,
    Owner,
}

#[derive(Deserialize)]
struct ChangeIn {
    path: String,
    by: ByIn,
    /// Words of the page as shipped, and what they become: each must be there.
    replace: Vec<(String, String)>,
    /// `return`: the administrator then sends it back, so there is a decision to look at.
    #[serde(default)]
    then: Option<Action>,
}

#[derive(Deserialize)]
struct NewPageIn {
    #[serde(flatten)]
    page: PageIn,
    by: ByIn,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Options {
    /// Load even though the site has pages the demo did not make. A demo page whose address
    /// is taken is left out.
    pub force: bool,
    /// Put the demo's own pages back to the words in `demo/cabot/`, with dates for the day it
    /// is run: a new revision for each page that differs, none for a page that does not. The
    /// footer notice is put back too.
    pub reset: bool,
    /// Make the pictures' derivatives now, rather than leaving them to the server's worker.
    pub derivatives: bool,
}

/// What a run did.
#[derive(Debug, Default)]
pub struct Report {
    /// How many of each kind were made, by kind ("pages", "terms", …).
    pub made: BTreeMap<&'static str, usize>,
    /// How many were already there and left alone.
    pub kept: BTreeMap<&'static str, usize>,
    /// Pages `reset` put back: the ones whose words or dates differed.
    pub put_back: usize,
    /// Things worth a line: a page left out because its address was taken.
    pub notes: Vec<String>,
    /// Accessibility problems the product's checker found: on the demo's published pages as
    /// visitors get them, and section by section as the editor checks on save.
    pub problems: Vec<String>,
    /// The demo's published pages, by address.
    pub pages: Vec<String>,
}

impl Report {
    fn made(&mut self, kind: &'static str) {
        *self.made.entry(kind).or_default() += 1;
    }
    fn kept(&mut self, kind: &'static str) {
        *self.kept.entry(kind).or_default() += 1;
    }
    /// Whether the run changed anything.
    pub fn changed(&self) -> bool {
        self.made.values().any(|n| *n > 0) || self.put_back > 0
    }
}

impl std::fmt::Display for Report {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let line = |m: &BTreeMap<&'static str, usize>| {
            m.iter()
                .map(|(k, n)| format!("{n} {k}"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        if self.made.is_empty() {
            writeln!(f, "made: nothing")?;
        } else {
            writeln!(f, "made: {}", line(&self.made))?;
        }
        if !self.kept.is_empty() {
            writeln!(f, "already there: {}", line(&self.kept))?;
        }
        if self.put_back > 0 {
            writeln!(f, "put back: {} pages", self.put_back)?;
        }
        for n in &self.notes {
            writeln!(f, "note: {n}")?;
        }
        writeln!(f, "published pages: {}", self.pages.len())?;
        if self.problems.is_empty() {
            write!(f, "accessibility: no problems")
        } else {
            writeln!(f, "accessibility: {} problems", self.problems.len())?;
            write!(f, "{}", self.problems.join("\n"))
        }
    }
}

/// A [`Problem`] with its field errors, as an error a person can act on.
fn why(what: impl std::fmt::Display, p: Problem) -> anyhow::Error {
    anyhow!(
        "{what}: {}",
        serde_json::to_string(&p).unwrap_or_else(|_| p.to_string())
    )
}

trait Explain<T> {
    fn explain(self, what: impl std::fmt::Display) -> anyhow::Result<T>;
}

impl<T> Explain<T> for Result<T, Problem> {
    fn explain(self, what: impl std::fmt::Display) -> anyhow::Result<T> {
        self.map_err(|p| why(what, p))
    }
}

/// Days between loading and the first event, at least.
const LEAD_DAYS: i64 = 3;

/// How far the demo's dates are moved from the ones written in `demo/cabot/pages.json`, so a
/// loaded demo is current. Always whole weeks: every date keeps its weekday, and the days
/// between two dates stay the same.
///
/// The data marks each date: `{{date:2026-09-26}}` (an event's or meeting's date field) and,
/// in sentences, `{{day:2026-10-05}}` ("October 5") and `{{weekday:2026-10-10}}` ("Saturday,
/// October 10") move together; `{{news:2026-09-21}}` (a story's date field) moves on its own.
///
/// - Events and the meeting: the earliest `date` falls [`LEAD_DAYS`] to `LEAD_DAYS + 6` days
///   after the day of loading, so everything on the calendar is still to come.
/// - News: the latest `news` date is the day of loading or up to 6 days before it, so no
///   story is dated in the future.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Dates {
    events: Duration,
    news: Duration,
}

/// Rewrites every `{{kind:YYYY-MM-DD}}` in `s` with what `f` gives for it.
fn each_date(
    s: &str,
    mut f: impl FnMut(&str, NaiveDate) -> anyhow::Result<String>,
) -> anyhow::Result<String> {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let end = after
            .find("}}")
            .ok_or_else(|| anyhow!("a date in the demo data is not closed with }}}}"))?;
        let (kind, day) = after[..end]
            .split_once(':')
            .ok_or_else(|| anyhow!("{{{{{}}}}} is not a date the demo knows", &after[..end]))?;
        let day = NaiveDate::parse_from_str(day, "%Y-%m-%d")
            .with_context(|| format!("{{{{{}}}}} in the demo data", &after[..end]))?;
        out.push_str(&f(kind, day)?);
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    Ok(out)
}

impl Dates {
    /// The moves for a demo loaded (or put back) on `today`.
    fn on(today: NaiveDate) -> anyhow::Result<Dates> {
        let (mut first_event, mut newest_story) = (None::<NaiveDate>, None::<NaiveDate>);
        each_date(PAGES, |kind, day| {
            match kind {
                "date" => first_event = Some(first_event.map_or(day, |d| d.min(day))),
                "news" => newest_story = Some(newest_story.map_or(day, |d| d.max(day))),
                _ => {}
            }
            Ok(String::new())
        })?;
        let first_event = first_event.context("the demo data has no event date")?;
        let newest_story = newest_story.context("the demo data has no news date")?;
        // The fewest weeks that put the first event at least LEAD_DAYS ahead …
        let ahead = (today + Duration::days(LEAD_DAYS) - first_event).num_days();
        // … and the most weeks that keep the newest story no later than today.
        let behind = (today - newest_story).num_days();
        Ok(Dates {
            events: Duration::weeks((ahead + 6).div_euclid(7)),
            news: Duration::weeks(behind.div_euclid(7)),
        })
    }

    /// `s` with its dates moved and written out: a date field's as `2026-12-19`, a sentence's
    /// as `December 28` or `Saturday, December 26`.
    fn fill(&self, s: &str) -> anyhow::Result<String> {
        each_date(s, |kind, day| {
            Ok(match kind {
                "date" => (day + self.events).format("%Y-%m-%d").to_string(),
                "day" => (day + self.events).format("%B %-d").to_string(),
                "weekday" => (day + self.events).format("%A, %B %-d").to_string(),
                "news" => (day + self.news).format("%Y-%m-%d").to_string(),
                other => bail!("{{{{{other}:…}}}} is not a date the demo knows"),
            })
        })
    }
}

/// What the data's references stand for: `media:harbor`, `term:topics/Services`,
/// `item:/library`; and its dates, moved to follow the day of loading ([`Dates`]).
struct Refs {
    dates: Dates,
    media: HashMap<String, Uuid>,
    terms: HashMap<String, Uuid>,
    items: HashMap<String, Uuid>,
}

impl Refs {
    fn one(&self, s: &str) -> anyhow::Result<Option<Uuid>> {
        let (map, key) = if let Some(k) = s.strip_prefix("media:") {
            (&self.media, k)
        } else if let Some(k) = s.strip_prefix("term:") {
            (&self.terms, k)
        } else if let Some(k) = s.strip_prefix("item:") {
            (&self.items, k)
        } else {
            return Ok(None);
        };
        map.get(key)
            .copied()
            .map(Some)
            .ok_or_else(|| anyhow!("the demo data points at {s}, which is not there"))
    }

    /// Swaps every reference in `v` for the id it stands for, and every marked date for the
    /// day it falls on.
    fn resolve(&self, v: &mut Value) -> anyhow::Result<()> {
        match v {
            Value::String(s) => {
                if let Some(id) = self.one(s)? {
                    *s = id.to_string();
                } else if s.contains("{{") {
                    *s = self.dates.fill(s)?;
                }
            }
            Value::Array(a) => {
                for x in a {
                    self.resolve(x)?;
                }
            }
            Value::Object(o) => {
                for x in o.values_mut() {
                    self.resolve(x)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The install's first administrator: who the demo's pages are written by.
async fn owner(db: &PgPool) -> anyhow::Result<Uuid> {
    sqlx::query_scalar("SELECT id FROM person WHERE install_admin ORDER BY created_at, id LIMIT 1")
        .fetch_optional(db)
        .await?
        .ok_or_else(|| {
            anyhow!(
                "this install has no administrator yet: open /install in a browser, finish \
                 the installer (choose a blank site), then run this again"
            )
        })
}

/// The demo's public pages as a route manifest, in the shape `baseline routes` prints: one
/// entry per page (and one search), each drawn by the public theme. `tools/axe`, `tools/lhci`
/// and `baseline-loadtest run` take it with `--manifest`, so the gates can be pointed at a
/// site that has the demo loaded (docs/demo.md).
pub fn routes() -> anyhow::Result<Value> {
    let pages: Vec<PageIn> = serde_json::from_str(PAGES).context("demo/cabot/pages.json")?;
    let entry = |path: &str, sample: &str| {
        serde_json::json!({
            "method": "GET",
            "path": path,
            "sample_path": sample,
            "params": {},
            "body": null,
            "auth": "public",
            "kind": "html",
            // The raw theme's template: the tools size-check its pages as the browser's own.
            "templates": ["crates/baseline/templates/theme/default/page.html"],
            "load_test": true,
            "expect_status": 200,
        })
    };
    let mut out: Vec<Value> = pages.iter().map(|p| entry(&p.path, &p.path)).collect();
    out.push(entry("/search", "/search?q=harbor"));
    Ok(Value::Array(out))
}

/// Loads Cabot Cove into `site`, with the stylesheet this build carries, if it carries one
/// ([`Theme::built_in`]). See the module docs for what it will and will not do.
pub async fn load(db: &PgPool, site: Uuid, opts: Options) -> anyhow::Result<Report> {
    load_with(db, site, opts, Theme::built_in().as_ref()).await
}

/// [`load`], with the stylesheet to give the site named (`None`: none).
pub async fn load_with(
    db: &PgPool,
    site: Uuid,
    opts: Options,
    theme: Option<&Theme>,
) -> anyhow::Result<Report> {
    // Today on the site's clock, as listings reckon it.
    let today: NaiveDate =
        sqlx::query_scalar("SELECT (now() AT TIME ZONE time_zone)::date FROM site WHERE id = $1")
            .bind(site)
            .fetch_optional(db)
            .await?
            .context("there is no such site")?;
    sites::scope(site, load_scoped(db, site, opts, today, theme)).await
}

/// Gives the site the demo's stylesheet, the way Settings › Stylesheet does. A site that has
/// this very bundle, or any other, keeps what it has; `reset` puts the demo's back.
async fn install_theme(
    db: &PgPool,
    site: Uuid,
    actor: &Actor,
    theme: &Theme,
    reset: bool,
    report: &mut Report,
) -> anyhow::Result<()> {
    use crate::theme::stylesheet;
    let mut tx = db.begin().await?;
    let now = stylesheet::get(&mut tx, site)
        .await
        .explain("the site's stylesheet")?;
    match &now {
        Some(has) if has.hash == theme.hash() => {
            report.kept("stylesheets");
            return Ok(());
        }
        Some(_) if !reset => {
            report.kept("stylesheets");
            report.notes.push(
                "the site has a stylesheet of its own, so it was kept; `baseline demo theme` \
                 replaces it with the demo's and changes nothing else"
                    .into(),
            );
            return Ok(());
        }
        _ => {}
    }
    let (_, purge) = stylesheet::set(&mut tx, site, actor, theme.input())
        .await
        .explain("the demo's stylesheet")?;
    tx.commit().await?;
    purge.send();
    report.made(if now.is_some() {
        "stylesheets put back"
    } else {
        "stylesheets"
    });
    Ok(())
}

/// Gives `site` the stylesheet `theme` and changes nothing else (`baseline demo theme`): no
/// page, menu, picture or setting is read from the demo or written. Whatever stylesheet the
/// site has is replaced, as on Settings › Stylesheet, by the install's first administrator.
/// `false` when the site had this one already.
pub async fn set_theme(db: &PgPool, site: Uuid, theme: &Theme) -> anyhow::Result<bool> {
    use crate::theme::stylesheet;
    let actor = Actor::system(owner(db).await?);
    sites::scope(site, async {
        let mut tx = db.begin().await?;
        let before = stylesheet::get(&mut tx, site)
            .await
            .explain("the site's stylesheet")?;
        if before.is_some_and(|b| b.hash == theme.hash()) {
            return Ok(false);
        }
        let (_, purge) = stylesheet::set(&mut tx, site, &actor, theme.input())
            .await
            .explain("the stylesheet")?;
        tx.commit().await?;
        purge.send();
        Ok(true)
    })
    .await
}

/// Whether the page's latest revision is the live one and already holds these values and
/// sections (section ids apart): `reset` has nothing to put back. A page with one of the
/// demo's own changes waiting for review on top of that is as shipped too.
async fn as_shipped(
    conn: &mut sqlx::PgConnection,
    id: Uuid,
    ct: &ContentType,
    section_types: &HashMap<String, SectionType>,
    values: &Map<String, Value>,
    sections: &[SectionInput],
) -> anyhow::Result<bool> {
    // What saving these would store.
    let Ok(wanted) = validate::check_revision(
        ct,
        section_types,
        values.clone(),
        sections.to_vec(),
        validate::Mode::Draft,
    ) else {
        return Ok(false);
    };
    let item = items::view(conn, id).await.explain("a page")?;
    let shown = match &item.published_revision {
        Some(r) if r.id == item.latest_revision.id => item.latest_revision,
        // A change the demo itself sent for review waits on top ([`REVIEW_MARK`]): what
        // visitors see is still the page to compare.
        Some(r) if item.latest_revision.message == REVIEW_MARK => {
            items::revision_by_number(conn, id, r.number)
                .await
                .explain("a page")?
        }
        _ => return Ok(false),
    };
    let saved: Vec<Section> = serde_json::from_value(shown.sections)?;
    Ok(item.trashed_at.is_none()
        && shown.values == Value::Object(wanted.values)
        && saved.len() == wanted.sections.len()
        && saved
            .iter()
            .zip(&wanted.sections)
            .all(|(a, b)| a.section_type == b.section_type && a.values == b.values))
}

async fn load_scoped(
    db: &PgPool,
    site: Uuid,
    opts: Options,
    today: NaiveDate,
    theme: Option<&Theme>,
) -> anyhow::Result<Report> {
    let s: Structure = serde_json::from_str(STRUCTURE).context("demo/cabot/structure.json")?;
    let pages: Vec<PageIn> = serde_json::from_str(PAGES).context("demo/cabot/pages.json")?;
    let actor = Actor::system(owner(db).await?);
    let mut report = Report::default();
    let mut refs = Refs {
        dates: Dates::on(today)?,
        media: HashMap::new(),
        terms: HashMap::new(),
        items: HashMap::new(),
    };
    let mut conn = db.acquire().await?;

    let others: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM content_item i
           JOIN content_revision r ON r.item_id = i.id AND r.number = 1
          WHERE i.site_id = $1 AND r.message <> $2",
    )
    .bind(site)
    .bind(MARK)
    .fetch_one(&mut *conn)
    .await?;
    if others > 0 && !opts.force {
        bail!(
            "this site already has {others} pages the demo did not make (pages in the trash \
             count). The demo is for an empty site: choose a blank site in the installer. To \
             load it beside what is here, run again with --force"
        );
    }

    // The site's look, before its pages are drawn: each is then drawn once, with it.
    if let Some(theme) = theme {
        install_theme(db, site, &actor, theme, opts.reset, &mut report).await?;
    }

    // Taxonomies and their terms.
    for v in &s.vocabularies {
        let vocabulary = match taxonomy::get(&mut conn, site, &v.machine_name).await {
            Ok(found) => {
                report.kept("taxonomies");
                found
            }
            Err(p) if p.status == StatusCode::NOT_FOUND => {
                report.made("taxonomies");
                taxonomy::create(
                    &mut conn,
                    site,
                    &actor,
                    taxonomy::VocabularyInput {
                        machine_name: v.machine_name.clone(),
                        label: v.label.clone(),
                        description: v.description.clone(),
                    },
                )
                .await
                .explain(format_args!("taxonomy {}", v.machine_name))?
            }
            Err(p) => return Err(why(format_args!("taxonomy {}", v.machine_name), p)),
        };
        let mut have: HashMap<String, Uuid> = taxonomy::tree(&mut conn, vocabulary.id)
            .await
            .explain("terms")?
            .into_iter()
            .map(|t| (t.term.name, t.term.id))
            .collect();
        for name in &v.terms {
            let id = match have.remove(name) {
                Some(id) => {
                    report.kept("terms");
                    id
                }
                None => {
                    let (term, purge) = taxonomy::add_term(
                        &mut conn,
                        site,
                        &actor,
                        &v.machine_name,
                        taxonomy::TermInput {
                            name: name.clone(),
                            parent_id: None,
                        },
                    )
                    .await
                    .explain(format_args!("term {name}"))?;
                    purge.send();
                    report.made("terms");
                    term.id
                }
            };
            refs.terms.insert(format!("{}/{name}", v.machine_name), id);
        }
    }

    // Content types: made, or given the demo's fields when they are there already (Page and
    // News come with every site).
    for ty in &s.content_types {
        match types::content_type(&mut conn, &ty.machine_name)
            .await
            .explain("content type")?
        {
            None => {
                let (_, purge) = types::save_content_type(&mut conn, actor.id, ty.clone(), false)
                    .await
                    .explain(format_args!("content type {}", ty.machine_name))?;
                purge.send();
                report.made("content types");
            }
            Some(mut current) => {
                let missing: Vec<_> = ty
                    .fields
                    .iter()
                    .filter(|f| !current.fields.iter().any(|c| c.name == f.name))
                    .cloned()
                    .collect();
                if missing.is_empty() {
                    report.kept("content types");
                } else {
                    report.made("content types given fields");
                    current.fields.extend(missing);
                    let (_, purge) = types::save_content_type(&mut conn, actor.id, current, true)
                        .await
                        .explain(format_args!("content type {}", ty.machine_name))?;
                    purge.send();
                }
            }
        }
    }

    // Pictures and documents: uploaded like any file, then the pictures' derivatives from the
    // job queue.
    for m in &s.media {
        let bytes = FILES
            .iter()
            .find(|(name, _)| *name == m.file)
            .map(|(_, b)| *b)
            .ok_or_else(|| anyhow!("{} is not built in", m.file))?;
        let what = match media::sniff::sniff(bytes) {
            Some(t) if t.kind == media::Kind::Image => "pictures",
            _ => "documents",
        };
        let found: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM media WHERE site_id = $1 AND sha256 = $2 ORDER BY created_at LIMIT 1",
        )
        .bind(site)
        .bind(sha256(bytes))
        .fetch_optional(&mut *conn)
        .await?;
        let id = match found {
            Some(id) => {
                report.kept(what);
                id
            }
            None => {
                report.made(what);
                media::upload(
                    db,
                    &actor,
                    media::UploadInput {
                        filename: m.file.clone(),
                        title: m.title.clone(),
                        bytes: axum::body::Bytes::from_static(bytes),
                        alt_text: m.alt_text.clone(),
                        credit: m.credit.clone(),
                        ..Default::default()
                    },
                )
                .await
                .explain(format_args!("file {}", m.file))?
                .id
            }
        };
        refs.media.insert(m.key.clone(), id);
    }
    // Only for pictures this run uploaded: a later run has nothing to make. Jobs it leaves
    // (`derivatives` off) are the server's worker's, as for any upload.
    if opts.derivatives && report.made.contains_key("pictures") {
        jobs::drain(db, &media::handlers(jobs::Handlers::new())).await?;
    }

    // Forms.
    for f in &s.forms {
        if forms::find(&mut conn, site, &f.machine_name)
            .await
            .explain("form")?
            .is_some()
        {
            report.kept("forms");
            continue;
        }
        let (_, purge) = forms::save(&mut conn, site, &actor, f.clone(), false)
            .await
            .explain(format_args!("form {}", f.machine_name))?;
        purge.send();
        report.made("forms");
    }

    // Listings (their rules name terms).
    for l in &s.listings {
        let mut l = l.clone();
        refs.resolve(&mut l)?;
        let l: listings::Listing = serde_json::from_value(l).context("a listing")?;
        if listings::find(&mut conn, site, &l.machine_name)
            .await
            .explain("listing")?
            .is_some()
        {
            report.kept("listings");
            continue;
        }
        let name = l.machine_name.clone();
        let (_, purge) = listings::save(&mut conn, site, &actor, l, false)
            .await
            .explain(format_args!("listing {name}"))?;
        purge.send();
        report.made("listings");
    }
    // What saving a page checks it against (to tell whether one needs putting back).
    let section_types = types::section_types(&mut conn)
        .await
        .explain("section types")?;
    let mut content_types: HashMap<String, ContentType> = HashMap::new();
    for ty in &s.content_types {
        if let Some(ct) = types::content_type(&mut conn, &ty.machine_name)
            .await
            .explain("content type")?
        {
            content_types.insert(ty.machine_name.clone(), ct);
        }
    }
    drop(conn);

    // A page the demo kept at another address before moves to where it is now; the old
    // address sends visitors on.
    for m in &s.moved {
        let found: Option<(Uuid, String, bool)> = sqlx::query_as(
            "SELECT i.id, r.message,
                    EXISTS (SELECT 1 FROM content_item t WHERE t.site_id = i.site_id AND t.path = $3)
               FROM content_item i
               JOIN content_revision r ON r.item_id = i.id AND r.number = 1
              WHERE i.site_id = $1 AND i.path = $2",
        )
        .bind(site)
        .bind(&m.from)
        .bind(&m.to)
        .fetch_optional(db)
        .await?;
        if let Some((id, message, taken)) = found
            && message == MARK
            && !taken
        {
            let (_, purge) = items::set_path(db, &actor, id, &m.to)
                .await
                .explain(format_args!("moving {} to {}", m.from, m.to))?;
            purge.send();
            report.made("pages moved");
        }
    }

    // Pages: created as a draft, then published, as an editor would.
    let mut ours: Vec<Uuid> = Vec::new();
    for page in pages {
        let existing: Option<(Uuid, String, bool)> = sqlx::query_as(
            "SELECT i.id, r.message, i.trashed_at IS NOT NULL OR i.status = 'archived'
               FROM content_item i
               JOIN content_revision r ON r.item_id = i.id AND r.number = 1
              WHERE i.site_id = $1 AND i.path = $2",
        )
        .bind(site)
        .bind(&page.path)
        .fetch_optional(db)
        .await?;
        let mut values = Value::Object(page.values);
        refs.resolve(&mut values)?;
        let Value::Object(mut values) = values else {
            unreachable!("resolve keeps an object an object")
        };
        let ct = content_types
            .get(&page.type_name)
            .ok_or_else(|| anyhow!("the demo has no content type called {}", page.type_name))?;
        // As a new page gets them, so a page put back is saved the same way.
        validate::apply_defaults(&ct.fields, &mut values);
        let mut sections = page.sections;
        for sec in &mut sections {
            let mut v = Value::Object(std::mem::take(&mut sec.values));
            refs.resolve(&mut v)?;
            if let Value::Object(m) = v {
                sec.values = m;
            }
        }
        let id = match existing {
            Some((_, message, _)) if message != MARK => {
                report.notes.push(format!(
                    "{} is used by a page the demo did not make; the demo's page was left out",
                    page.path
                ));
                continue;
            }
            Some((id, _, away)) if !opts.reset || away => {
                if opts.reset {
                    report.notes.push(format!(
                        "{} is in the trash or archived, so it was not put back",
                        page.path
                    ));
                }
                report.kept("pages");
                id
            }
            Some((id, ..)) => {
                let mut conn = db.acquire().await?;
                let same =
                    as_shipped(&mut conn, id, ct, &section_types, &values, &sections).await?;
                drop(conn);
                if same {
                    report.kept("pages");
                    refs.items.insert(page.path, id);
                    ours.push(id);
                    continue;
                }
                items::save_draft(
                    db,
                    &actor,
                    id,
                    SaveInput {
                        values,
                        sections,
                        message: RESET_MARK.into(),
                        base_revision_id: None,
                    },
                )
                .await
                .explain(format_args!("putting {} back", page.path))?;
                let (_, purge) =
                    items::transition(db, &actor, id, TransitionInput::action(Action::Publish))
                        .await
                        .explain(format_args!("publishing {}", page.path))?;
                purge.send();
                report.put_back += 1;
                id
            }
            None => {
                let item = items::create(
                    db,
                    &actor,
                    CreateInput {
                        type_name: page.type_name.clone(),
                        values,
                        sections: Some(sections),
                        path: Some(page.path.clone()),
                        message: MARK.into(),
                    },
                )
                .await
                .explain(format_args!("page {}", page.path))?;
                let (_, purge) = items::transition(
                    db,
                    &actor,
                    item.id,
                    TransitionInput::action(Action::Publish),
                )
                .await
                .explain(format_args!("publishing {}", page.path))?;
                purge.send();
                report.made("pages");
                item.id
            }
        };
        refs.items.insert(page.path, id);
        ours.push(id);
    }

    // Menus: the links that are not there yet, by their words.
    let mut conn = db.acquire().await?;
    for m in &s.menus {
        let menu = menus::get(&mut conn, site, &m.machine_name)
            .await
            .explain(format_args!("menu {}", m.machine_name))?;
        let have = menus::links(&mut conn, menu.id).await.explain("links")?;
        let find = |label: &str, parent: Option<Uuid>| {
            have.iter()
                .find(|l| l.link.label == label && l.link.parent_id == parent)
                .map(|l| l.link.id)
        };
        for top in &m.links {
            let top_id = match find(&top.label, None) {
                Some(id) => {
                    report.kept("menu links");
                    Some(id)
                }
                None => add_link(&mut conn, site, &actor, m, top, None, &refs, &mut report).await?,
            };
            let Some(top_id) = top_id else { continue };
            for child in &top.children {
                if find(&child.label, Some(top_id)).is_some() {
                    report.kept("menu links");
                } else {
                    add_link(
                        &mut conn,
                        site,
                        &actor,
                        m,
                        child,
                        Some(top_id),
                        &refs,
                        &mut report,
                    )
                    .await?;
                }
            }
        }
    }

    // The footer line that says what this site is.
    let default = frame::get(&mut conn, site, "default")
        .await
        .explain("the default page frame")?;
    let blocks = frame::blocks(&mut conn, default.id)
        .await
        .explain("the page frame's blocks")?;
    // The demo's notice is the footer text that opens with the notice's first line; what
    // follows that line has changed between versions of the demo.
    let first_line = s
        .footer_notice
        .split_inclusive("</p>")
        .next()
        .unwrap_or(&s.footer_notice);
    let ours_now = blocks
        .iter()
        .find(|b| b.region == "footer" && b.kind == "text" && b.body.starts_with(first_line));
    if let Some(block) = ours_now {
        if block.body == s.footer_notice {
            report.kept("footer notices");
        } else if opts.reset {
            // An earlier version's words (or someone's edit): put back, like a page.
            let purge = frame::update_block(
                &mut conn,
                site,
                &actor,
                block.id,
                frame::BlockInput {
                    kind: "text".into(),
                    heading: block.heading.clone(),
                    body: s.footer_notice.clone(),
                    ..Default::default()
                },
            )
            .await
            .explain("the footer notice")?;
            purge.send();
            report.made("footer notices put back");
        } else {
            report.kept("footer notices");
            report.notes.push(
                "the footer notice is not as the demo ships it now; --reset puts it back".into(),
            );
        }
    } else {
        let (_, purge) = frame::add_block(
            &mut conn,
            site,
            &actor,
            "default",
            "footer",
            frame::BlockInput {
                kind: "text".into(),
                body: s.footer_notice.clone(),
                ..Default::default()
            },
        )
        .await
        .explain("the footer notice")?;
        purge.send();
        report.made("footer notices");
    }

    // Something for the review queue: changes to a few pages, and a new one, sent for review.
    let sent = review_samples(db, &mut conn, site, &actor, &refs, &mut report).await?;

    // Draw the pages that are not in the page store (a published page is checked for
    // accessibility as it is drawn), then say what the checker found.
    let stale: Vec<Uuid> = sqlx::query_scalar(
        "SELECT i.id FROM content_item i
          WHERE i.id = ANY ($1) AND i.published_revision_id IS NOT NULL AND i.trashed_at IS NULL
            AND NOT EXISTS (SELECT 1 FROM rendered_page p
                             WHERE p.item_id = i.id AND p.lang = ''
                               AND p.revision_id = i.published_revision_id)",
    )
    .bind(&ours)
    .fetch_all(&mut *conn)
    .await?;
    for id in stale {
        render::render_item(&mut conn, id)
            .await
            .explain("drawing a page")?;
    }
    report.pages = sqlx::query_scalar(
        "SELECT path FROM content_item
          WHERE id = ANY ($1) AND published_revision_id IS NOT NULL AND trashed_at IS NULL
          ORDER BY path",
    )
    .bind(&ours)
    .fetch_all(&mut *conn)
    .await?;
    let found: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT i.path, a.rule, a.message FROM a11y_issue a
           JOIN content_item i ON i.id = a.item_id
          WHERE a.item_id = ANY ($1) ORDER BY i.path, a.n",
    )
    .bind(&ours)
    .fetch_all(&mut *conn)
    .await?;
    report.problems = found
        .into_iter()
        .map(|(path, rule, message)| format!("{path}: {rule}: {message}"))
        .collect();
    // And the editor's check, as on every save: each section of the latest revision on its
    // own (a page can pass as a whole while one long section does not). The pages sent for
    // review are checked the same way.
    for id in ours.iter().chain(&sent) {
        let item = items::view(&mut conn, *id).await.explain("a page")?;
        let values: Map<String, Value> = serde_json::from_value(item.latest_revision.values)?;
        let sections: Vec<Section> = serde_json::from_value(item.latest_revision.sections)?;
        let (html, _) = crate::theme::CURRENT_ITEM
            .scope(
                *id,
                checks::render_sections(
                    &mut conn,
                    site,
                    &item.latest_revision.title,
                    &values,
                    &sections,
                    &section_types,
                ),
            )
            .await
            .explain(format_args!("drawing {} for the editor's check", item.path))?;
        let checked = checks::check_sections(&html);
        for issue in checked.problems() {
            let line = format!("{}: {}: {}", item.path, issue.rule, issue.message);
            if !report.problems.contains(&line) {
                report.problems.push(line);
            }
        }
    }
    drop(conn);

    // Findable by their words now, not in a minute.
    crate::search::index::sync(db).await?;
    Ok(report)
}

/// Every string in `v` with `from` in it has it swapped for `to`; how many did.
fn swap(v: &mut Value, from: &str, to: &str) -> usize {
    match v {
        Value::String(s) if s.contains(from) => {
            *s = s.replace(from, to);
            1
        }
        Value::Array(a) => a.iter_mut().map(|x| swap(x, from, to)).sum(),
        Value::Object(o) => o.values_mut().map(|x| swap(x, from, to)).sum(),
        _ => 0,
    }
}

/// The demo's agent: who asks for some of the sample reviews. Found by its name, or made, with
/// no token and no role: nothing can connect as it, and it can do nothing.
async fn review_agent(
    conn: &mut sqlx::PgConnection,
    site: Uuid,
    owner: Uuid,
    agent: &AgentIn,
    report: &mut Report,
) -> anyhow::Result<Uuid> {
    let found: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM agent WHERE site_id = $1 AND name = $2 LIMIT 1")
            .bind(site)
            .bind(&agent.name)
            .fetch_optional(&mut *conn)
            .await?;
    if let Some(id) = found {
        report.kept("agents");
        return Ok(id);
    }
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO principal (id, kind) VALUES ($1, 'agent')")
        .bind(id)
        .execute(&mut *conn)
        .await?;
    sqlx::query(
        "INSERT INTO agent (id, name, connects_as, description, policy, created_by, site_id)
         VALUES ($1, $2, $3, $4, 'suggest', $5, $6)",
    )
    .bind(id)
    .bind(&agent.name)
    .bind(&agent.connects_as)
    .bind(&agent.description)
    .bind(owner)
    .bind(site)
    .execute(&mut *conn)
    .await?;
    report.made("agents");
    Ok(id)
}

/// Sends the demo's samples for review (`demo/cabot/review.json`), each once: a change to a
/// page of the demo that is live as shipped, or a page that is new. A sample is there already
/// when the page has a revision marked [`REVIEW_MARK`] (or, for a new page, when its address is
/// taken), whatever became of it since. Returns the new pages, for the accessibility check.
async fn review_samples(
    db: &PgPool,
    conn: &mut sqlx::PgConnection,
    site: Uuid,
    owner: &Actor,
    refs: &Refs,
    report: &mut Report,
) -> anyhow::Result<Vec<Uuid>> {
    let data: ReviewIn = serde_json::from_str(REVIEW).context("demo/cabot/review.json")?;
    // Which samples are still to make.
    let mut changes = Vec::new();
    for change in &data.changes {
        // A page left out (its address was taken) has no sample either.
        let Some(&id) = refs.items.get(&change.path) else {
            continue;
        };
        let (made, as_live): (bool, bool) = sqlx::query_as(
            "SELECT EXISTS (SELECT 1 FROM content_revision r WHERE r.item_id = i.id AND r.message = $2),
                    i.status = 'published' AND i.trashed_at IS NULL
               FROM content_item i WHERE i.id = $1",
        )
        .bind(id)
        .bind(REVIEW_MARK)
        .fetch_one(&mut *conn)
        .await?;
        if made || !as_live {
            report.kept("review samples");
        } else {
            changes.push((id, change));
        }
    }
    let mut pages = Vec::new();
    let mut sent = Vec::new();
    for new in &data.pages {
        let found: Option<Uuid> =
            sqlx::query_scalar("SELECT id FROM content_item WHERE site_id = $1 AND path = $2")
                .bind(site)
                .bind(&new.page.path)
                .fetch_optional(&mut *conn)
                .await?;
        match found {
            Some(id) => {
                report.kept("review samples");
                sent.push(id);
            }
            None => pages.push(new),
        }
    }
    if changes.is_empty() && pages.is_empty() {
        return Ok(sent);
    }
    let agent = Actor::system(review_agent(conn, site, owner.id, &data.agent, report).await?);
    let who = |by: ByIn| if by == ByIn::Agent { &agent } else { owner };
    let submit = || TransitionInput::action(Action::Submit);

    for (id, change) in changes {
        let item = items::view(conn, id).await.explain("a page")?;
        let (mut values, mut sections) =
            (item.latest_revision.values, item.latest_revision.sections);
        for (from, to) in &change.replace {
            if swap(&mut values, from, to) + swap(&mut sections, from, to) == 0 {
                bail!(
                    "the demo's change for review to {} names words the page does not have: {from}",
                    change.path
                );
            }
        }
        let by = who(change.by);
        items::save_draft(
            db,
            by,
            id,
            SaveInput {
                values: serde_json::from_value(values)?,
                sections: serde_json::from_value(sections)?,
                message: REVIEW_MARK.into(),
                base_revision_id: None,
            },
        )
        .await
        .explain(format_args!("a change to {}", change.path))?;
        let (_, purge) = items::transition(db, by, id, submit())
            .await
            .explain(format_args!("sending {} for review", change.path))?;
        purge.send();
        if let Some(action) = change.then {
            let (_, purge) = items::transition(db, owner, id, TransitionInput::action(action))
                .await
                .explain(format_args!("deciding on {}", change.path))?;
            purge.send();
        }
        report.made("review samples");
    }
    for new in pages {
        let mut values = Value::Object(new.page.values.clone());
        refs.resolve(&mut values)?;
        let Value::Object(values) = values else {
            unreachable!("resolve keeps an object an object")
        };
        let by = who(new.by);
        let item = items::create(
            db,
            by,
            CreateInput {
                type_name: new.page.type_name.clone(),
                values,
                sections: Some(new.page.sections.clone()),
                path: Some(new.page.path.clone()),
                // The demo's own page, like the rest: a later load does not count it as
                // someone else's.
                message: MARK.into(),
            },
        )
        .await
        .explain(format_args!("page {}", new.page.path))?;
        let (_, purge) = items::transition(db, by, item.id, submit())
            .await
            .explain(format_args!("sending {} for review", new.page.path))?;
        purge.send();
        sent.push(item.id);
        report.made("review samples");
    }
    Ok(sent)
}

#[allow(clippy::too_many_arguments)]
async fn add_link(
    conn: &mut sqlx::PgConnection,
    site: Uuid,
    actor: &Actor,
    menu: &MenuIn,
    link: &LinkIn,
    parent: Option<Uuid>,
    refs: &Refs,
    report: &mut Report,
) -> anyhow::Result<Option<Uuid>> {
    let item_id = match &link.path {
        Some(path) => match refs.items.get(path) {
            Some(id) => Some(*id),
            None => {
                // Its page was left out (the address was taken): so is the link.
                report.notes.push(format!(
                    "the {} menu's link \"{}\" was left out: the demo has no page at {path} here",
                    menu.machine_name, link.label
                ));
                return Ok(None);
            }
        },
        None => None,
    };
    let (made, purge) = menus::add_link(
        conn,
        site,
        actor,
        &menu.machine_name,
        menus::LinkInput {
            label: link.label.clone(),
            item_id,
            url: link.url.clone(),
            parent_id: parent,
            translations: None,
        },
    )
    .await
    .explain(format_args!("menu link {}", link.label))?;
    purge.send();
    report.made("menu links");
    Ok(Some(made.id))
}

#[cfg(test)]
mod tests;
