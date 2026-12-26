//! The Cabot Cove demo site (`baseline demo load`, docs/demo.md).
//!
//! Cabot Cove is a fictional town. Its content types, section types, taxonomies, pictures,
//! documents, forms, listings, pages, menus and page frame are in `demo/cabot/` and are built
//! into the binary, so the command works wherever the server does.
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
//!   old address redirects), a page the demo no longer has goes to the trash, and the menus,
//!   listings, forms, types, files' titles and page frame are put back.
//! - **Its dates follow the day it is loaded** ([`dates`]). The data names a day ("the next
//!   Select Board meeting") and the loader works it out. Only `reset` moves the dates of pages
//!   that are there already.
//! - **A board's meetings are a page each**, made from one entry of the data for as many
//!   meetings as it names (`slots`). A section can be for a meeting that is still to come or
//!   for one that has been held (`when`).
//! - **Its look is a stylesheet, when there is one** ([`Theme`]). A build made with a
//!   `demo/cabot/theme/` folder (`site.css`, and woff2 fonts in `fonts/`) carries it, and the
//!   loader gives it to the site (`crate::theme::stylesheet`); so does a folder named at run
//!   time (`--theme <dir>`). Without either the demo is plain HTML, as the default theme
//!   draws it. A site that already has a stylesheet keeps it; `reset` puts the demo's back.
//!   [`set_theme`] (`baseline demo theme`) gives a site a stylesheet and touches nothing else,
//!   for a site whose pages are not to be loaded or put back.

use crate::admin::content::checks;
use crate::content::details::Details;
use crate::content::items::{self, CreateInput, SaveInput, TransitionInput};
use crate::content::schema::{ContentType, FieldDef, SectionType};
use crate::content::validate::{self, Section, SectionInput};
use crate::content::workflow::Action;
use crate::content::{Actor, Problem, page, redirects, render, types};
use crate::theme::frame;
use crate::{forms, jobs, listings, media, menus, sites, taxonomy};
use anyhow::{Context, anyhow, bail};
use axum::body::Bytes;
use axum::http::StatusCode;
use chrono::NaiveDate;
use dates::Dates;
use serde::Deserialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::collections::{BTreeMap, HashMap, HashSet};
use uuid::Uuid;

mod dates;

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

/// The demo's files, by file name: its pictures, and the documents its pages link to (where
/// each came from is in `demo/cabot/CREDITS.md`).
const FILES: &[(&str, &[u8])] = &[
    built_in!("morning-harbor.jpg"),
    built_in!("ferry-float.jpg"),
    built_in!("east-landing.jpg"),
    built_in!("harbor-street-sidewalk.jpg"),
    built_in!("quarry-road-station.jpg"),
    built_in!("harbor.jpg"),
    built_in!("boat.jpg"),
    built_in!("woods.jpg"),
    built_in!("select-board-packet.pdf"),
    built_in!("select-board-minutes.pdf"),
    built_in!("harbor-street-sidewalk-plan.pdf"),
    built_in!("town-meeting-warrant.pdf"),
    built_in!("annual-meeting-draft-articles.pdf"),
    built_in!("mooring-checklist.pdf"),
    built_in!("harbor-mooring-map.pdf"),
    built_in!("harbor-ordinance.pdf"),
    built_in!("land-use-ordinance.pdf"),
    built_in!("planning-board-agenda.pdf"),
    built_in!("planning-board-last-agenda.pdf"),
    built_in!("planning-board-draft-minutes.pdf"),
    built_in!("planning-board-approved-minutes.pdf"),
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
    section_types: Vec<SectionType>,
    media: Vec<MediaIn>,
    forms: Vec<forms::Form>,
    listings: Vec<Value>,
    menus: Vec<MenuIn>,
    /// The default page frame: its header's blocks and its footer's. The footer's last block
    /// says that the town is fictional.
    frame: BTreeMap<String, Vec<frame::BlockInput>>,
    /// How the footer notice began in earlier versions, to know a site loaded then.
    earlier_notice: String,
    /// Addresses the demo used before, and where those pages are now.
    #[serde(default)]
    moved: Vec<MovedIn>,
    /// Pages the demo had before and has no longer, and the page that answers for each.
    #[serde(default)]
    retired: Vec<MovedIn>,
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
    /// A document's title: the words of the link to it (`media::html::file_link`). It can
    /// hold a date, like a page's words.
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
    label: String,
    #[serde(default)]
    description: String,
    links: Vec<LinkIn>,
}

#[derive(Deserialize)]
struct LinkIn {
    label: String,
    /// A page of the demo, by its address.
    path: String,
}

#[derive(Deserialize)]
struct PageIn {
    #[serde(rename = "type")]
    type_name: String,
    path: String,
    /// The page's title for search engines and browser tabs, where its own is not enough to
    /// tell it from another: every meeting of a board has the board's name.
    #[serde(default)]
    search_title: Option<String>,
    values: Map<String, Value>,
    sections: Vec<SectionIn>,
}

#[derive(Clone, Deserialize)]
struct SectionIn {
    /// Only while the page's meeting is still to come, or once it has been held.
    #[serde(default)]
    when: Option<When>,
    #[serde(flatten)]
    section: SectionInput,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum When {
    ToCome,
    Held,
}

/// Every page of the demo, in the order they are made. An entry with `slots` is a page for each
/// number in it, with `{n}` in its words the number and `{place}` where that is from the page
/// the numbers count from: `earlier-2`, `later-1`.
fn pages() -> anyhow::Result<Vec<PageIn>> {
    let entries: Vec<Value> = serde_json::from_str(PAGES).context("demo/cabot/pages.json")?;
    let mut out = Vec::new();
    for mut entry in entries {
        let slots: Option<Vec<i64>> = entry
            .as_object_mut()
            .and_then(|e| e.remove("slots"))
            .map(serde_json::from_value)
            .transpose()
            .context("slots in demo/cabot/pages.json")?;
        let copies = match slots {
            None => vec![entry],
            Some(slots) => slots
                .into_iter()
                .map(|n| {
                    let mut e = entry.clone();
                    let side = if n < 0 { "earlier" } else { "later" };
                    swap(&mut e, "{n}", &n.to_string());
                    swap(&mut e, "{place}", &format!("{side}-{}", n.abs()));
                    e
                })
                .collect(),
        };
        for e in copies {
            let what = format!("demo/cabot/pages.json: {}", e["path"]);
            out.push(serde_json::from_value(e).context(what)?);
        }
    }
    Ok(out)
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
    /// is run: a new revision for each page that differs, none for a page that does not. Its
    /// menus, listings, forms, types, files' titles and page frame are put back too.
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

/// What the data's references stand for: `media:harbor`, `term:topics/Services`,
/// `item:/library`; and its dates, worked out for the day of loading ([`Dates`]).
struct Refs {
    dates: Dates,
    media: HashMap<String, Uuid>,
    terms: HashMap<String, Uuid>,
    items: HashMap<String, Uuid>,
    /// Addresses of pages that were left out (someone else's page has the address): what points
    /// at one is left empty.
    left_out: HashSet<String>,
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

    /// Words of the data as they are stored: their dates written out, their times kept on a line.
    fn words(&self, s: &str) -> anyhow::Result<String> {
        Ok(dates::keep_times(&self.dates.fill(s)?))
    }

    /// Whether the meeting a page is about, by its `meeting_date`, has been held.
    fn held_or_to_come(&self, values: &Map<String, Value>) -> anyhow::Result<When> {
        let day = values
            .get("meeting_date")
            .and_then(Value::as_str)
            .context("only a meeting's page has sections for before and after it")?;
        let day = NaiveDate::parse_from_str(day, "%Y-%m-%d")?;
        Ok(if day < self.dates.today {
            When::Held
        } else {
            When::ToCome
        })
    }

    /// Swaps every reference in `v` for the id it stands for, and every date for the day it
    /// falls on.
    fn resolve(&self, v: &mut Value) -> anyhow::Result<()> {
        match v {
            Value::String(s) => {
                if s.strip_prefix("item:")
                    .is_some_and(|path| self.left_out.contains(path))
                {
                    *v = Value::Null;
                } else if let Some(id) = self.one(s)? {
                    *s = id.to_string();
                } else {
                    *s = self.words(s)?;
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
    let pages = pages()?;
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
    let mut s: Structure = serde_json::from_str(STRUCTURE).context("demo/cabot/structure.json")?;
    let pages = pages()?;
    let actor = Actor::system(owner(db).await?);
    let mut report = Report::default();
    let mut refs = Refs {
        dates: Dates::on(today),
        media: HashMap::new(),
        terms: HashMap::new(),
        items: HashMap::new(),
        left_out: HashSet::new(),
    };
    for block in s.frame.values_mut().flatten() {
        block.body = refs.words(&block.body)?;
    }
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

    // The site is the demo's own: what differs from the data can be put back.
    let own = others == 0;
    let put_back = opts.reset && own;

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
                // The demo's fields in its order, then any the site has besides.
                let has = |list: &[FieldDef], f: &FieldDef| list.iter().any(|x| x.name == f.name);
                let missing = ty.fields.iter().any(|f| !has(&current.fields, f));
                let mut fields = ty.fields.clone();
                fields.extend(
                    current
                        .fields
                        .iter()
                        .filter(|f| !has(&ty.fields, f))
                        .cloned(),
                );
                if !missing && !(put_back && current.fields != fields) {
                    report.kept("content types");
                    continue;
                }
                report.made(if missing {
                    "content types given fields"
                } else {
                    "content types put back"
                });
                current.fields = fields;
                let (_, purge) = types::save_content_type(&mut conn, actor.id, current, true)
                    .await
                    .explain(format_args!("content type {}", ty.machine_name))?;
                purge.send();
            }
        }
    }
    // Section types made on the site: an agenda's items, files to open.
    let have = types::section_types(&mut conn)
        .await
        .explain("section types")?;
    for ty in &s.section_types {
        if have.contains_key(&ty.machine_name) {
            report.kept("section types");
            continue;
        }
        let (_, purge) = types::save_section_type(&mut conn, actor.id, ty.clone(), false)
            .await
            .explain(format_args!("section type {}", ty.machine_name))?;
        purge.send();
        report.made("section types");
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
        let title = refs.dates.fill(&m.title)?;
        let found: Option<(Uuid, String, String, String)> = sqlx::query_as(
            "SELECT id, title, alt_text, credit FROM media WHERE site_id = $1 AND sha256 = $2
              ORDER BY created_at LIMIT 1",
        )
        .bind(site)
        .bind(sha256(bytes))
        .fetch_optional(&mut *conn)
        .await?;
        let id = match found {
            Some((id, has_title, has_alt, has_credit)) => {
                // The words with a file: a document's title moves with the meeting it names.
                let differ = (what == "documents" && has_title != title)
                    || has_alt != m.alt_text
                    || has_credit != m.credit;
                if put_back && differ {
                    let input = media::UpdateInput {
                        title: (what == "documents").then_some(title),
                        alt_text: (what == "pictures").then(|| m.alt_text.clone()),
                        credit: Some(m.credit.clone()),
                        ..Default::default()
                    };
                    media::update(db, &actor, id, input)
                        .await
                        .explain(format_args!("the words with {}", m.file))?;
                    report.made("files' words put back");
                } else {
                    report.kept(what);
                }
                id
            }
            None => {
                report.made(what);
                media::upload(
                    db,
                    &actor,
                    media::UploadInput {
                        filename: m.file.clone(),
                        title,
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
        let now = forms::find(&mut conn, site, &f.machine_name)
            .await
            .explain("form")?
            .map(|row| row.form());
        if let Some(now) = &now {
            let mut wanted = f.clone();
            forms::tidy(&mut wanted);
            wanted.id = now.id;
            if !put_back || *now == wanted {
                report.kept("forms");
                continue;
            }
        }
        let (_, purge) = forms::save(&mut conn, site, &actor, f.clone(), now.is_some())
            .await
            .explain(format_args!("form {}", f.machine_name))?;
        purge.send();
        report.made(if now.is_some() {
            "forms put back"
        } else {
            "forms"
        });
    }

    // Listings (their rules name terms).
    for l in &s.listings {
        let mut l = l.clone();
        refs.resolve(&mut l)?;
        let l: listings::Listing = serde_json::from_value(l).context("a listing")?;
        let now = listings::find(&mut conn, site, &l.machine_name)
            .await
            .explain("listing")?;
        if let Some(now) = &now {
            let wanted = listings::Listing {
                id: now.id,
                ..l.clone()
            };
            if !put_back || serde_json::to_value(now)? == serde_json::to_value(&wanted)? {
                report.kept("listings");
                continue;
            }
        }
        let name = l.machine_name.clone();
        let (_, purge) = listings::save(&mut conn, site, &actor, l, now.is_some())
            .await
            .explain(format_args!("listing {name}"))?;
        purge.send();
        report.made(if now.is_some() {
            "listings put back"
        } else {
            "listings"
        });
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
    if opts.reset {
        for m in &s.retired {
            if retire(db, site, &actor, m).await? {
                report.made("pages retired");
            }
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
        let mut sections = Vec::new();
        for SectionIn { when, mut section } in page.sections {
            if let Some(when) = when
                && when != refs.held_or_to_come(&values)?
            {
                continue;
            }
            let mut v = Value::Object(std::mem::take(&mut section.values));
            refs.resolve(&mut v)?;
            if let Value::Object(m) = v {
                section.values = m;
            }
            sections.push(section);
        }
        let search_title = page
            .search_title
            .as_deref()
            .map(|t| refs.dates.fill(t))
            .transpose()?;
        let id = match existing {
            Some((_, message, _)) if message != MARK => {
                report.notes.push(format!(
                    "{} is used by a page the demo did not make; the demo's page was left out",
                    page.path
                ));
                refs.left_out.insert(page.path);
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
                title_for_search(db, &actor, id, search_title).await?;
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
                title_for_search(db, &actor, item.id, search_title).await?;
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

    let mut conn = db.acquire().await?;
    for m in &s.menus {
        set_menu(
            &mut conn,
            site,
            &actor,
            m,
            &refs,
            own,
            put_back,
            &mut report,
        )
        .await?;
    }
    set_frame(&mut conn, site, &actor, &s, own, put_back, &mut report).await?;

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
        let ct = content_types
            .get(&item.type_name)
            .ok_or_else(|| anyhow!("the demo has no content type called {}", item.type_name))?;
        // Each section is drawn on its own, so it is told which page it is on.
        let (html, _) = Details::new(*id, ct.clone(), values.clone())
            .scope(crate::theme::CURRENT_ITEM.scope(
                *id,
                checks::render_sections(
                    &mut conn,
                    site,
                    &item.latest_revision.title,
                    &values,
                    &sections,
                    &section_types,
                ),
            ))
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
            let (from, to) = (&refs.words(from)?, &refs.words(to)?);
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
                sections: Some(
                    new.page
                        .sections
                        .iter()
                        .map(|s| s.section.clone())
                        .collect(),
                ),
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

/// Gives a page its title for search engines and browser tabs, if the data has one.
async fn title_for_search(
    db: &PgPool,
    actor: &Actor,
    id: Uuid,
    title: Option<String>,
) -> anyhow::Result<()> {
    if title.is_some() {
        let input = page::SettingsInput {
            search_title: title,
            ..Default::default()
        };
        let (_, purge) = page::update(db, actor, id, input)
            .await
            .explain("a page's title for search")?;
        purge.send();
    }
    Ok(())
}

/// Takes a page the demo no longer has off the site: it goes to the trash, and its address
/// sends visitors to the page that answers for it now. `false` when there is no such page of
/// the demo's.
async fn retire(db: &PgPool, site: Uuid, actor: &Actor, m: &MovedIn) -> anyhow::Result<bool> {
    let found: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT i.id, r.message FROM content_item i
           JOIN content_revision r ON r.item_id = i.id AND r.number = 1
          WHERE i.site_id = $1 AND i.path = $2 AND i.trashed_at IS NULL",
    )
    .bind(site)
    .bind(&m.from)
    .fetch_optional(db)
    .await?;
    let Some((id, message)) = found else {
        return Ok(false);
    };
    if message != MARK {
        return Ok(false);
    }
    // An address belongs to its page, in the trash too, so the page gives it up first.
    let (_, purge) = items::set_path(db, actor, id, &format!("{}-retired", m.from))
        .await
        .explain(format_args!("retiring {}", m.from))?;
    purge.send();
    let (_, purge) = items::trash(db, actor, id)
        .await
        .explain(format_args!("retiring {}", m.from))?;
    purge.send();
    let input = redirects::CreateInput {
        from_path: m.from.clone(),
        to_path: m.to.clone(),
        status_code: 301,
    };
    // Moving a live page left a redirect at its old address; a draft leaves none.
    let left: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM redirect WHERE site_id = $1 AND from_path = $2")
            .bind(site)
            .bind(&m.from)
            .fetch_optional(db)
            .await?;
    match left {
        Some(r) => redirects::update(db, actor, r, input).await,
        None => redirects::create(db, actor, input).await,
    }
    .explain(format_args!("sending {} to {}", m.from, m.to))?;
    Ok(true)
}

/// Makes a menu's links. `own`: the site has no pages but the demo's. There a menu that has
/// links already is kept, or put back as shipped (`put_back`); beside someone else's pages the
/// demo's links are added to it.
#[allow(clippy::too_many_arguments)]
async fn set_menu(
    conn: &mut sqlx::PgConnection,
    site: Uuid,
    actor: &Actor,
    m: &MenuIn,
    refs: &Refs,
    own: bool,
    put_back: bool,
    report: &mut Report,
) -> anyhow::Result<()> {
    let what = format!("menu {}", m.machine_name);
    let menu = match menus::get(conn, site, &m.machine_name).await {
        Err(p) if p.status == StatusCode::NOT_FOUND => {
            report.made("menus");
            let input = menus::MenuInput {
                machine_name: m.machine_name.clone(),
                label: m.label.clone(),
                description: m.description.clone(),
            };
            menus::create(conn, site, actor, input).await
        }
        found => found,
    }
    .explain(&what)?;
    let mut links = Vec::new();
    for l in &m.links {
        match refs.items.get(&l.path) {
            Some(id) => links.push((l.label.as_str(), *id)),
            // Its page was left out (the address was taken): so is the link.
            None => report.notes.push(format!(
                "the {} menu's link \"{}\" was left out: the demo has no page at {} here",
                m.machine_name, l.label, l.path
            )),
        }
    }
    let have = menus::links(conn, menu.id).await.explain(&what)?;
    let same = have.len() == links.len()
        && have.iter().zip(&links).all(|(h, (label, id))| {
            h.depth == 0 && h.link.label == *label && h.link.item_id == Some(*id)
        });
    let mut kind = "menu links";
    if same || (own && !have.is_empty() && !put_back) {
        if !same {
            report.notes.push(format!(
                "the {} menu is not as the demo ships it now; --reset puts it back",
                m.machine_name
            ));
        }
        for _ in &have {
            report.kept(kind);
        }
        return Ok(());
    } else if put_back && !have.is_empty() {
        for l in have.iter().filter(|l| l.depth == 0) {
            let purge = menus::delete_link(conn, site, actor, l.link.id)
                .await
                .explain(&what)?;
            purge.send();
        }
        kind = "menu links put back";
    }
    for (label, id) in links {
        let there = have
            .iter()
            .any(|h| h.depth == 0 && h.link.label == label && h.link.item_id == Some(id));
        if there && !put_back {
            report.kept(kind);
            continue;
        }
        let input = menus::LinkInput {
            label: label.to_owned(),
            item_id: Some(id),
            ..Default::default()
        };
        let (_, purge) = menus::add_link(conn, site, actor, &m.machine_name, input)
            .await
            .explain(format_args!("menu link {label}"))?;
        purge.send();
        report.made(kind);
    }
    Ok(())
}

/// Sets the header and footer of the default page frame. On a site of the demo's own, one that
/// is as the installer left it gets them, and `put_back` puts them back. Any other frame is
/// left alone, but for the line that says the town is fictional, which every site with the
/// demo's pages has at its foot.
async fn set_frame(
    conn: &mut sqlx::PgConnection,
    site: Uuid,
    actor: &Actor,
    s: &Structure,
    own: bool,
    put_back: bool,
    report: &mut Report,
) -> anyhow::Result<()> {
    type Row<'a> = (&'a str, &'a str, &'a str, &'a str, &'a str);
    let default = frame::get(conn, site, "default")
        .await
        .explain("the default page frame")?;
    let blocks = frame::blocks(conn, default.id)
        .await
        .explain("the page frame's blocks")?;
    let now: Vec<Row> = blocks
        .iter()
        .filter(|b| b.region != "side")
        .map(|b| {
            let shows = b.menu.as_deref().or(b.listing.as_deref()).unwrap_or("");
            (&*b.region, &*b.kind, &*b.heading, &*b.body, shows)
        })
        .collect();
    let mut wanted: Vec<Row> = Vec::new();
    for region in ["header", "footer"] {
        for b in s.frame.get(region).into_iter().flatten() {
            let shows = b.menu.as_deref().or(b.listing.as_deref()).unwrap_or("");
            wanted.push((region, &b.kind, &b.heading, &b.body, shows));
        }
    }
    if now == wanted {
        report.kept("page frames");
        return Ok(());
    }
    let installed = now
        == [
            ("header", "menu", "", "", "main"),
            ("footer", "menu", "", "", "footer"),
        ];
    if own && (installed || put_back) {
        let purge = frame::replace(conn, site, actor, "default", &s.frame)
            .await
            .explain("the page frame")?;
        purge.send();
        report.made(if installed {
            "page frames"
        } else {
            "page frames put back"
        });
        return Ok(());
    }
    report.kept("page frames");
    report.notes.push(if own {
        "the header and footer are not as the demo ships them now; --reset puts them back".into()
    } else {
        "the site has pages of its own, so its header and footer were left as they are".to_owned()
    });
    let notice = s
        .frame
        .get("footer")
        .and_then(|f| f.last())
        .context("the demo's footer ends with its notice")?;
    let says = |b: &Row| {
        b.0 == "footer" && (b.3 == notice.body || b.3.starts_with(s.earlier_notice.as_str()))
    };
    if !now.iter().any(says) {
        let (_, purge) = frame::add_block(conn, site, actor, "default", "footer", notice.clone())
            .await
            .explain("the footer notice")?;
        purge.send();
        report.made("footer notices");
    }
    Ok(())
}

#[cfg(test)]
mod tests;
