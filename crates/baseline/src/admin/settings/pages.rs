//! The settings pages' handlers.
use super::runtime;
use super::store::{self, Basics, Cache, Formats, Mcp, Privacy, SearchSettings};
use crate::AppState;
use crate::admin::gate::{self, SignedIn};
use crate::auth::{CurrentPrincipal, permissions};
use crate::checks::activity::{self, Level};
use crate::fmt;
use crate::jobs::{self, Job};
use crate::search;
use askama::Template;
use axum::{
    Form,
    extract::{Path, RawQuery, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use baseline_ui::{Choice, Section, Shell};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use std::collections::HashMap;
use uuid::Uuid;

/// What every settings page has: the shell, its name, and a message after a change.
pub struct Frame {
    pub shell: Shell,
    pub page: &'static str,
    pub notice: String,
    pub error: String,
    /// The error summary's lines: (field id, words); each links to its field.
    pub problems: Vec<(String, String)>,
    /// Settings' own page list (desktop).
    pub side: Vec<crate::admin::sso::SideLink>,
    /// The page's own heading when it is below a settings page (T07's "Invitation").
    pub heading: String,
}

impl Frame {
    /// Settings' page list, as the menu has it for this person.
    fn with_side(mut self) -> Self {
        self.side = crate::admin::sso::side_nav(&self.shell, self.page);
        self
    }
}

/// The summary lines for `errors`, in form order: (field key, field id).
fn problems(errors: &Errors, order: &[(&str, &str)]) -> Vec<(String, String)> {
    order
        .iter()
        .filter_map(|(k, id)| errors.get(k).map(|m| ((*id).to_string(), m.clone())))
        .collect()
}

pub(super) async fn frame(
    s: &AppState,
    me: &CurrentPrincipal,
    page: &'static str,
    done: &str,
) -> Result<Frame, Response> {
    gate::require(s, me, permissions::SETTINGS_CHANGE, "Settings").await?;
    Ok(Frame {
        shell: gate::shell(s, me).await.at(Section::Settings, page),
        page,
        notice: notice(done),
        error: String::new(),
        problems: Vec::new(),
        side: Vec::new(),
        heading: String::new(),
    }
    .with_side())
}

pub(super) fn notice(done: &str) -> String {
    match done {
        "saved" => "Saved.",
        "size" => "Image size saved. New uploads get it; use Make copies again for older images.",
        "size-removed" => "Image size removed.",
        "remake" => "Making new copies of every image in the background.",
        "synonym" => "Synonym added.",
        "synonym-removed" => "Synonym removed.",
        "pin" => "Result pinned.",
        "pin-removed" => "Pin removed.",
        "rebuild" => {
            "Rebuilding the search index in the background. Search keeps working meanwhile."
        }
        "cleared" => "Cache cleared. The next visitor to each page waits a little longer.",
        "revoked" => "Token revoked. The agent can no longer use it.",
        "deleted" => "Their data was deleted.",
        "language-added" => "Language added. Turn on Live when its pages are ready for visitors.",
        "language-removed" => "Language removed, with its translations.",
        "language-default" => "Default language changed.",
        _ => "",
    }
    .to_string()
}

pub(super) fn done_of(q: &Option<String>) -> String {
    q.as_deref()
        .unwrap_or("")
        .split('&')
        .find_map(|kv| kv.strip_prefix("done="))
        .unwrap_or("")
        .to_string()
}

pub(super) fn param(q: &Option<String>, key: &str) -> String {
    url::form_urlencoded::parse(q.as_deref().unwrap_or("").as_bytes())
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
        .unwrap_or_default()
}

pub(super) fn check_origin(headers: &HeaderMap, s: &AppState) -> Result<(), Response> {
    gate::same_origin(headers, s)
}

pub(super) fn saved(path: &str, done: &str) -> Response {
    gate::see_other(&format!("{path}?done={done}"))
}

/// Field errors by field name.
type Errors = HashMap<&'static str, String>;

fn choices(list: &[(&str, &str)], current: &str) -> Vec<Choice> {
    list.iter()
        .map(|(v, l)| Choice::new(v, l, "", *v == current))
        .collect()
}

// ---- T01 Site basics -------------------------------------------------------------------------

/// Time zones offered (IANA names). TODO(sites): the full list once there is a picker.
pub const ZONES: &[(&str, &str)] = &[
    ("Pacific/Honolulu", "(UTC−10:00) Hawaii"),
    ("America/Anchorage", "(UTC−09:00) Alaska"),
    ("America/Los_Angeles", "(UTC−08:00) Pacific Time"),
    ("America/Denver", "(UTC−07:00) Mountain Time"),
    ("America/Phoenix", "(UTC−07:00) Arizona"),
    ("America/Chicago", "(UTC−06:00) Central Time"),
    ("America/New_York", "(UTC−05:00) Eastern Time"),
    ("America/Halifax", "(UTC−04:00) Atlantic Time"),
    ("America/St_Johns", "(UTC−03:30) Newfoundland"),
    ("America/Sao_Paulo", "(UTC−03:00) Brasília"),
    ("UTC", "(UTC) Coordinated Universal Time"),
    ("Europe/London", "(UTC+00:00) London, Dublin"),
    ("Europe/Paris", "(UTC+01:00) Paris, Berlin, Madrid"),
    ("Europe/Athens", "(UTC+02:00) Athens, Helsinki"),
    ("Africa/Nairobi", "(UTC+03:00) Nairobi"),
    ("Asia/Kolkata", "(UTC+05:30) India"),
    ("Asia/Singapore", "(UTC+08:00) Singapore, Perth"),
    ("Asia/Tokyo", "(UTC+09:00) Tokyo"),
    ("Australia/Sydney", "(UTC+10:00) Sydney"),
    ("Pacific/Auckland", "(UTC+12:00) Auckland"),
];

pub const LANGUAGES: &[(&str, &str)] = &[
    ("en", "English"),
    ("es", "Español"),
    ("fr", "Français"),
    ("de", "Deutsch"),
    ("pt", "Português"),
    ("zh", "中文"),
    ("vi", "Tiếng Việt"),
    ("ko", "한국어"),
    ("ar", "العربية"),
];

#[derive(Template)]
#[template(path = "admin/settings/basics.html")]
struct BasicsPage {
    shell: Shell,
    f: Frame,
    name: String,
    origin: String,
    zones: Vec<Choice>,
    languages: Vec<Choice>,
    home: Option<(Uuid, String, String, String)>,
    open: bool,
    /// The site's sharing image: id ("" for none), thumbnail, file name, a note.
    share_image: String,
    share_thumb: String,
    share_name: String,
    share_note: String,
    errors: Errors,
}

#[derive(Deserialize, Default)]
pub struct BasicsForm {
    #[serde(default)]
    name: String,
    #[serde(default)]
    origin: String,
    #[serde(default)]
    time_zone: String,
    #[serde(default)]
    language: String,
    #[serde(default)]
    visibility: String,
    #[serde(default)]
    share_image: String,
    #[serde(default)]
    share_remove: Option<String>,
}

async fn basics_page(
    s: &AppState,
    f: Frame,
    form: BasicsForm,
    errors: Errors,
    status: StatusCode,
) -> Response {
    type Home = (Uuid, String, String, String, bool, Option<DateTime<Utc>>);
    let home: Option<Home> = crate::timing::db(
        sqlx::query_as(
            "SELECT i.id, i.title, coalesce(t.label, i.type), i.status,
                    i.published_revision_id IS NOT NULL, i.publish_at FROM content_item i
               LEFT JOIN content_type t ON t.machine_name = i.type AND t.site_id = i.site_id
              WHERE i.path = '/' AND i.trashed_at IS NULL
                AND i.site_id = COALESCE($1::uuid, site_only())",
        )
        .bind(crate::sites::current())
        .fetch_optional(&s.db),
    )
    .await
    .unwrap_or(None);
    let stored: Basics = store::get(&s.db).await;
    let chosen = Uuid::parse_str(&form.share_image).ok();
    let (share_thumb, share_name) = match chosen {
        Some(id) => {
            let m: Option<crate::media::Media> = crate::timing::db(
                sqlx::query_as(&format!(
                    "SELECT {} FROM media WHERE id = $1 AND site_id = COALESCE($2::uuid, site_only())",
                    crate::media::COLUMNS
                ))
                .bind(id)
                .bind(crate::sites::current())
                .fetch_optional(&s.db),
            )
            .await
            .unwrap_or(None);
            m.map(|m| {
                (
                    crate::media::html::thumb(&m).map_or(m.url(), |d| d.url()),
                    match (m.width, m.height) {
                        (Some(w), Some(h)) => format!("{} · {w} × {h}", m.filename),
                        _ => m.filename.clone(),
                    },
                )
            })
            .unwrap_or_default()
        }
        None => (String::new(), String::new()),
    };
    let share_note = if chosen.is_none() && stored.share_image.is_some() {
        "Removed. Save to use no picture.".to_string()
    } else if chosen.is_none() {
        "None chosen: shared pages show no picture unless they have their own.".to_string()
    } else if chosen != stored.share_image {
        "Chosen. Save to use it.".to_string()
    } else {
        String::new()
    };
    gate::render_status(
        status,
        &BasicsPage {
            shell: f.shell.clone(),
            f,
            share_image: form.share_image.clone(),
            share_thumb,
            share_name,
            share_note,
            zones: choices(ZONES, &form.time_zone),
            languages: choices(LANGUAGES, &form.language),
            open: form.visibility != "signed_in",
            name: form.name,
            origin: form.origin,
            home: home.map(|(id, t, ty, st, live, at)| {
                (id, t, ty, fmt::item_status(&st, live, at, Utc::now()).1)
            }),
            errors,
        },
    )
}

pub async fn basics(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    RawQuery(q): RawQuery,
) -> Response {
    let f = match frame(&s, &me, "Site basics", &done_of(&q)).await {
        Ok(f) => f,
        Err(r) => return r,
    };
    let site: Option<(String, String, String)> = crate::timing::db(
        sqlx::query_as(
            "SELECT name, origin, time_zone FROM site WHERE id = COALESCE($1::uuid, site_only())",
        )
        .bind(crate::sites::current())
        .fetch_optional(&s.db),
    )
    .await
    .unwrap_or(None);
    let b: Basics = store::get(&s.db).await;
    let (name, origin, tz) = site.unwrap_or_default();
    basics_page(
        &s,
        f,
        BasicsForm {
            name,
            origin,
            time_zone: tz,
            language: b.language,
            visibility: b.visibility,
            // Back from the media picker (M06): the chosen image, not saved yet.
            share_image: match (param(&q, "pick").as_str(), param(&q, "media")) {
                ("share_image", m) if Uuid::parse_str(&m).is_ok() => m,
                ("share_image", m) if m == "none" => String::new(),
                _ => b.share_image.map(|m| m.to_string()).unwrap_or_default(),
            },
            share_remove: None,
        },
        Errors::new(),
        StatusCode::OK,
    )
    .await
}

pub async fn save_basics(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    headers: HeaderMap,
    Form(form): Form<BasicsForm>,
) -> Response {
    if let Err(r) = check_origin(&headers, &s) {
        return r;
    }
    let mut f = match frame(&s, &me, "Site basics", "").await {
        Ok(f) => f,
        Err(r) => return r,
    };
    let mut errors = Errors::new();
    let name = form.name.trim().to_string();
    if name.is_empty() || name.chars().count() > 120 {
        errors.insert(
            "name",
            "Enter the site's name, up to 120 characters.".into(),
        );
    }
    let origin = form.origin.trim().trim_end_matches('/').to_string();
    match url::Url::parse(&origin) {
        Ok(u)
            if matches!(u.scheme(), "https" | "http")
                && u.host_str().is_some()
                && u.path() == "/" => {}
        _ => {
            errors.insert(
                "origin",
                "Enter the full address, starting with https://, like https://portalder.gov."
                    .into(),
            );
        }
    }
    // Each site answers at its own address: one another site uses is refused.
    if !errors.contains_key("origin")
        && let Some((_, host)) = crate::sites::origin_and_host(&origin)
    {
        let taken: bool = crate::timing::db(
            sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM site_domain
                                 WHERE host = $1 AND site_id <> COALESCE($2::uuid, site_only()))",
            )
            .bind(&host)
            .bind(crate::sites::current())
            .fetch_one(&s.db),
        )
        .await
        .unwrap_or(false);
        if taken {
            errors.insert(
                "origin",
                format!(
                    "Another site on this install answers at {host}. Enter this site's own address."
                ),
            );
        }
    }
    if !ZONES.iter().any(|(z, _)| *z == form.time_zone) {
        errors.insert("time_zone", "Choose a time zone from the list.".into());
    }
    if !LANGUAGES.iter().any(|(l, _)| *l == form.language) {
        errors.insert("language", "Choose a language from the list.".into());
    }
    let mut form = form;
    if form.share_remove.is_some() {
        form.share_image.clear();
    }
    let share_image = Uuid::parse_str(form.share_image.trim()).ok();
    if let Some(id) = share_image {
        let kind: Option<String> = crate::timing::db(
            sqlx::query_scalar(
                "SELECT kind FROM media WHERE id = $1 AND site_id = COALESCE($2::uuid, site_only())",
            )
            .bind(id)
            .bind(crate::sites::current())
            .fetch_optional(&s.db),
        )
        .await
        .unwrap_or(None);
        if kind.as_deref() != Some("image") {
            errors.insert(
                "share_image",
                "Choose an image from the media library.".into(),
            );
        }
    }
    if !errors.is_empty() {
        f.error = "Check the fields marked below.".into();
        f.problems = problems(
            &errors,
            &[
                ("name", "name"),
                ("origin", "origin"),
                ("time_zone", "time_zone"),
                ("language", "language"),
                ("share_image", "share"),
            ],
        );
        return basics_page(&s, f, form, errors, StatusCode::UNPROCESSABLE_ENTITY).await;
    }
    // Whether the address or the time zone is another one than before.
    let r: Result<Option<bool>, sqlx::Error> = crate::timing::db(
        sqlx::query_scalar(
            "UPDATE site SET name = $1, origin = $2, time_zone = $3
               FROM (SELECT id, origin, time_zone FROM site
                      WHERE id = COALESCE($4::uuid, site_only()) FOR UPDATE) was
              WHERE site.id = was.id
              RETURNING was.origin <> site.origin OR was.time_zone <> site.time_zone",
        )
        .bind(&name)
        .bind(&origin)
        .bind(&form.time_zone)
        .bind(crate::sites::current())
        .fetch_optional(&s.db),
    )
    .await;
    let moved = match r {
        Ok(m) => m.unwrap_or(false),
        Err(e) => return gate::internal(e),
    };
    let before: Basics = store::get(&s.db).await;
    let b = Basics {
        language: form.language.clone(),
        home_item: None,
        share_image,
        visibility: if form.visibility == "signed_in" {
            "signed_in".into()
        } else {
            "open".into()
        },
    };
    if let Err(e) = store::put(&s.db, &b, me.id).await {
        return gate::internal(e);
    }
    runtime::apply_basics(&b);
    if before.language != b.language
        && let Err(p) = super::languages::set_default(&s, &me, &b.language).await
    {
        return gate::internal(p.title);
    }
    fmt::set_site_zone(&form.time_zone);
    let mut changed = Vec::new();
    if before.share_image != b.share_image {
        // Pages without their own sharing image show the site's.
        changed.push(crate::theme::SITE_SHARE_KEY.to_owned());
    }
    if moved {
        // Calendars, and lists of what is "today or later", follow the site's clock.
        changed.push(crate::listings::calendar::SITE_KEY.to_owned());
        changed.push(crate::listings::DAY_KEY.to_owned());
    }
    if !changed.is_empty() {
        match s.db.acquire().await {
            Ok(mut c) => match crate::content::render::invalidate(&mut c, None, &changed).await {
                Ok(purge) => purge.send(),
                Err(e) => return gate::internal(e.title),
            },
            Err(e) => return gate::internal(e),
        }
    }
    activity::log(
        &s.db,
        Level::Info,
        "Settings",
        &format!("{} changed Site basics.", me.name),
    )
    .await;
    saved("/admin/settings", "saved")
}

// ---- T03 Text formats ------------------------------------------------------------------------

#[derive(Template)]
#[template(path = "admin/settings/formats.html")]
struct FormatsPage {
    shell: Shell,
    f: Frame,
    v: Formats,
}

pub async fn formats(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    RawQuery(q): RawQuery,
) -> Response {
    let f = match frame(&s, &me, "Text formats", &done_of(&q)).await {
        Ok(f) => f,
        Err(r) => return r,
    };
    let v: Formats = store::get(&s.db).await;
    gate::render(&FormatsPage {
        shell: f.shell.clone(),
        f,
        v,
    })
}

pub async fn save_formats(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    headers: HeaderMap,
    body: String,
) -> Response {
    if let Err(r) = check_origin(&headers, &s) {
        return r;
    }
    let mut f = match frame(&s, &me, "Text formats", "").await {
        Ok(f) => f,
        Err(r) => return r,
    };
    let pairs: Vec<(String, String)> = url::form_urlencoded::parse(body.as_bytes())
        .into_owned()
        .collect();
    let known = ["headings", "bold", "links", "lists", "quotes", "save"];
    if let Some((k, _)) = pairs.iter().find(|(k, _)| !known.contains(&k.as_str())) {
        f.error = format!("{k} is not a text format Baseline knows.");
        let v: Formats = store::get(&s.db).await;
        return gate::render_status(
            StatusCode::UNPROCESSABLE_ENTITY,
            &FormatsPage {
                shell: f.shell.clone(),
                f,
                v,
            },
        );
    }
    let on = |k: &str| pairs.iter().any(|(n, _)| n == k);
    let v = Formats {
        headings: on("headings"),
        bold: on("bold"),
        links: on("links"),
        lists: on("lists"),
        quotes: on("quotes"),
    };
    if let Err(e) = store::put(&s.db, &v, me.id).await {
        return gate::internal(e);
    }
    runtime::apply_formats(&v);
    activity::log(
        &s.db,
        Level::Info,
        "Settings",
        &format!("{} changed Text formats.", me.name),
    )
    .await;
    saved("/admin/settings/text-formats", "saved")
}

// ---- T04 Image sizes -------------------------------------------------------------------------

pub struct SizeRow {
    pub name: String,
    pub label: String,
    pub size: String,
    pub used_by: &'static str,
    pub crop: bool,
    pub width: i32,
    pub height: i32,
    pub editing: bool,
    pub removable: bool,
    pub actions: Vec<baseline_ui::ActionItem>,
}

#[derive(Template)]
#[template(path = "admin/settings/sizes.html")]
struct SizesPage {
    shell: Shell,
    f: Frame,
    rows: Vec<SizeRow>,
    adding: bool,
    form: SizeForm,
    errors: Errors,
    images: i64,
}

#[derive(Deserialize, Default, Clone)]
pub struct SizeForm {
    /// The size being edited (`size:thumb`, `crop:card`), or empty for a new one.
    #[serde(default)]
    original: String,
    #[serde(default)]
    label: String,
    #[serde(default)]
    width: String,
    #[serde(default)]
    height: String,
    /// `scale` or `crop`.
    #[serde(default)]
    shape: String,
}

impl SizeForm {
    pub fn shapes(&self) -> Vec<Choice> {
        choices(
            &[("scale", "Scale to width"), ("crop", "Crop to fit")],
            if self.shape.is_empty() {
                "crop"
            } else {
                &self.shape
            },
        )
    }
}

fn used_by(name: &str) -> &'static str {
    match name {
        "thumb" => "Lists, search results, the media library",
        "medium" => "Images in text",
        "large" => "Full-width images",
        "card" => "Cards and listings",
        "banner" => "Page banners",
        "square" => "People and avatars",
        "social" => "Social previews",
        _ => "Chosen by editors",
    }
}

fn human_label(name: &str) -> String {
    let mut c = name.replace('_', " ").chars().collect::<Vec<_>>();
    if let Some(f) = c.first_mut() {
        *f = f.to_ascii_uppercase();
    }
    c.into_iter().collect()
}

async fn sizes_page(
    s: &AppState,
    f: Frame,
    editing: &str,
    form: Option<SizeForm>,
    errors: Errors,
    status: StatusCode,
) -> Response {
    let got = tokio::try_join!(
        crate::timing::db(
            sqlx::query_as::<_, (String, i32)>(
                "SELECT name, width FROM media_image_size ORDER BY width, name"
            )
            .fetch_all(&s.db)
        ),
        crate::timing::db(
            sqlx::query_as::<_, (String, String, i32, i32)>(
                "SELECT name, label, width, height FROM media_crop_style ORDER BY position, name"
            )
            .fetch_all(&s.db)
        ),
        crate::timing::db(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM media WHERE kind = 'image'")
                .fetch_one(&s.db)
        ),
    );
    let (sizes, crops, images) = match got {
        Ok(v) => v,
        Err(e) => return gate::internal(e),
    };
    let mut rows: Vec<SizeRow> = sizes
        .into_iter()
        .map(|(name, w)| SizeRow {
            editing: editing == format!("size:{name}"),
            label: human_label(&name),
            size: format!("{} wide", fmt::num(w as i64)),
            used_by: used_by(&name),
            crop: false,
            width: w,
            height: 0,
            removable: name != "thumb",
            actions: Vec::new(),
            name: format!("size:{name}"),
        })
        .collect();
    rows.extend(crops.into_iter().map(|(name, label, w, h)| SizeRow {
        editing: editing == format!("crop:{name}"),
        size: format!("{} × {}, cropped", fmt::num(w as i64), fmt::num(h as i64)),
        used_by: used_by(&name),
        crop: true,
        width: w,
        height: h,
        removable: true,
        actions: Vec::new(),
        label,
        name: format!("crop:{name}"),
    }));
    for r in rows.iter_mut() {
        r.actions.push(baseline_ui::ActionItem::link(
            "Edit",
            "pencil",
            &format!("/admin/settings/image-sizes?edit={}#edit", r.name),
        ));
        if r.removable {
            r.actions.push(
                baseline_ui::ActionItem::post(
                    "Remove",
                    "trash-2",
                    &format!("/admin/settings/image-sizes/{}/delete", r.name),
                )
                .danger(),
            );
        }
    }
    let form = form.unwrap_or_else(|| {
        rows.iter()
            .find(|r| r.editing)
            .map(|r| SizeForm {
                original: r.name.clone(),
                label: r.label.clone(),
                width: r.width.to_string(),
                height: if r.crop {
                    r.height.to_string()
                } else {
                    String::new()
                },
                shape: if r.crop {
                    "crop".into()
                } else {
                    "scale".into()
                },
            })
            .unwrap_or_default()
    });
    let adding = editing == "new";
    gate::render_status(
        status,
        &SizesPage {
            shell: f.shell.clone(),
            f,
            rows,
            adding,
            form,
            errors,
            images,
        },
    )
}

pub async fn sizes(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    RawQuery(q): RawQuery,
) -> Response {
    let f = match frame(&s, &me, "Image sizes", &done_of(&q)).await {
        Ok(f) => f,
        Err(r) => return r,
    };
    let editing = param(&q, "edit");
    sizes_page(&s, f, &editing, None, Errors::new(), StatusCode::OK).await
}

/// `"Hero banner"` → `hero_banner`.
fn machine(label: &str) -> String {
    let mut out = String::new();
    for c in label.trim().to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('_') {
            out.push('_');
        }
    }
    let out = out.trim_end_matches('_').to_string();
    if out.starts_with(|c: char| c.is_ascii_digit()) {
        format!("s_{out}")
    } else {
        out.chars().take(32).collect()
    }
}

fn ratio(w: i32, h: i32) -> String {
    fn gcd(a: i32, b: i32) -> i32 {
        if b == 0 { a } else { gcd(b, a % b) }
    }
    let g = gcd(w, h).max(1);
    let (a, b) = (w / g, h / g);
    if a <= 21 && b <= 21 {
        format!("{a}:{b}")
    } else {
        format!("{:.1}:1", w as f64 / h as f64)
    }
}

pub async fn save_size(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    headers: HeaderMap,
    Form(form): Form<SizeForm>,
) -> Response {
    if let Err(r) = check_origin(&headers, &s) {
        return r;
    }
    let mut f = match frame(&s, &me, "Image sizes", "").await {
        Ok(f) => f,
        Err(r) => return r,
    };
    if let Err(r) = gate::require_shared(&s, &me, "Image sizes").await {
        return r;
    }
    let mut errors = Errors::new();
    let crop = form.shape != "scale";
    let name = machine(&form.label);
    if name.is_empty() || form.label.trim().chars().count() > 40 {
        errors.insert("label", "Give the size a name, up to 40 characters.".into());
    }
    let w: i32 = form.width.trim().parse().unwrap_or(0);
    let h: i32 = form.height.trim().parse().unwrap_or(0);
    if !(16..=8000).contains(&w) {
        errors.insert("width", "Enter a width from 16 to 8,000 pixels.".into());
    }
    if crop && !(16..=8000).contains(&h) {
        errors.insert("height", "Enter a height from 16 to 8,000 pixels.".into());
    }
    let original = form.original.clone();
    let editing = if original.is_empty() {
        "new".to_string()
    } else {
        original.clone()
    };
    if !errors.is_empty() {
        f.error = "Check the fields marked below.".into();
        f.problems = problems(
            &errors,
            &[
                ("label", "sz-label"),
                ("width", "sz-width"),
                ("height", "sz-height"),
            ],
        );
        return sizes_page(
            &s,
            f,
            &editing,
            Some(form),
            errors,
            StatusCode::UNPROCESSABLE_ENTITY,
        )
        .await;
    }
    let mut tx = match s.db.begin().await {
        Ok(t) => t,
        Err(e) => return gate::internal(e),
    };
    // A rename or a change of shape removes the old one.
    if let Some((kind, old)) = original.split_once(':')
        && (old != name || (kind == "crop") != crop)
    {
        let sql = if kind == "crop" {
            "DELETE FROM media_crop_style WHERE name = $1"
        } else {
            "DELETE FROM media_image_size WHERE name = $1 AND name <> 'thumb'"
        };
        if let Err(e) = sqlx::query(sql).bind(old).execute(&mut *tx).await {
            return gate::internal(e);
        }
    }
    let taken: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM media_image_size WHERE name = $1 AND $2)
             OR EXISTS (SELECT 1 FROM media_crop_style WHERE name = $1 AND NOT $2)",
    )
    .bind(&name)
    .bind(crop)
    .fetch_one(&mut *tx)
    .await
    .unwrap_or(false);
    if taken {
        drop(tx);
        errors.insert(
            "label",
            "Another size has that name. Choose a different one.".into(),
        );
        f.error = "Check the fields marked below.".into();
        f.problems = problems(&errors, &[("label", "sz-label")]);
        return sizes_page(
            &s,
            f,
            &editing,
            Some(form),
            errors,
            StatusCode::UNPROCESSABLE_ENTITY,
        )
        .await;
    }
    let r = if crop {
        sqlx::query(
            "INSERT INTO media_crop_style (name, label, width, height, ratio_label, position)
             VALUES ($1, $2, $3, $4, $5, (SELECT coalesce(max(position), 0) + 1 FROM media_crop_style))
             ON CONFLICT (name) DO UPDATE SET label = excluded.label, width = excluded.width,
                height = excluded.height, ratio_label = excluded.ratio_label",
        )
        .bind(&name)
        .bind(form.label.trim())
        .bind(w)
        .bind(h)
        .bind(ratio(w, h))
        .execute(&mut *tx)
        .await
    } else {
        sqlx::query(
            "INSERT INTO media_image_size (name, width) VALUES ($1, $2)
             ON CONFLICT (name) DO UPDATE SET width = excluded.width",
        )
        .bind(&name)
        .bind(w)
        .execute(&mut *tx)
        .await
    };
    if let Err(e) = r {
        return gate::internal(e);
    }
    if let Err(e) = tx.commit().await {
        return gate::internal(e);
    }
    activity::log(
        &s.db,
        Level::Info,
        "Settings",
        &format!("{} saved the image size {}.", me.name, form.label.trim()),
    )
    .await;
    saved("/admin/settings/image-sizes", "size")
}

pub async fn delete_size(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = check_origin(&headers, &s) {
        return r;
    }
    if let Err(r) = gate::require(&s, &me, permissions::SETTINGS_CHANGE, "Settings").await {
        return r;
    }
    if let Err(r) = gate::require_shared(&s, &me, "Image sizes").await {
        return r;
    }
    let (kind, n) = name.split_once(':').unwrap_or(("", name.as_str()));
    let sql = match kind {
        "crop" => "DELETE FROM media_crop_style WHERE name = $1",
        _ => "DELETE FROM media_image_size WHERE name = $1 AND name <> 'thumb'",
    };
    match crate::timing::db(sqlx::query(sql).bind(n).execute(&s.db)).await {
        Ok(r) if r.rows_affected() > 0 => saved("/admin/settings/image-sizes", "size-removed"),
        Ok(_) => gate::not_found(),
        Err(e) => gate::internal(e),
    }
}

pub async fn remake_copies(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = check_origin(&headers, &s) {
        return r;
    }
    if let Err(r) = gate::require(&s, &me, permissions::SETTINGS_CHANGE, "Settings").await {
        return r;
    }
    if let Err(r) = gate::require_shared(&s, &me, "Image sizes").await {
        return r;
    }
    // Every site's images, each job run for its own site (as `jobs::enqueue` keys them).
    let r = crate::timing::db(
        sqlx::query(
            "INSERT INTO job (kind, payload, dedupe_key, site_id)
             SELECT $1, jsonb_build_object('id', id::text), $1 || ':' || id::text || '@' || site_id::text, site_id
               FROM media WHERE kind = 'image'
             ON CONFLICT (dedupe_key) WHERE dedupe_key IS NOT NULL AND locked_at IS NULL AND failed_at IS NULL
             DO NOTHING",
        )
        .bind(crate::media::derive::JOB)
        .execute(&s.db),
    )
    .await;
    match r {
        Ok(_) => saved("/admin/settings/image-sizes", "remake"),
        Err(e) => gate::internal(e),
    }
}

// ---- T05 Search ------------------------------------------------------------------------------

pub struct TypeBox {
    pub name: String,
    pub label: String,
    pub on: bool,
}

#[derive(Template)]
#[template(path = "admin/settings/search.html")]
struct SearchPage {
    shell: Shell,
    f: Frame,
    types: Vec<TypeBox>,
    synonyms: Vec<(Uuid, String, String)>,
    pins: Vec<(Uuid, String, String)>,
    term: String,
    also: String,
    pin_term: String,
    pin_page: String,
    errors: Errors,
    index_line: String,
}

#[derive(Default)]
struct SearchForms {
    term: String,
    also: String,
    pin_term: String,
    pin_page: String,
}

async fn search_page(
    s: &AppState,
    f: Frame,
    forms: SearchForms,
    errors: Errors,
    status: StatusCode,
) -> Response {
    let settings: SearchSettings = store::get(&s.db).await;
    let got = tokio::try_join!(
        crate::timing::db(
            sqlx::query_as::<_, (String, String)>(
                "SELECT machine_name, label FROM content_type WHERE site_id IS NOT DISTINCT FROM COALESCE($1::uuid, site_only()) ORDER BY label"
            )
            .bind(crate::sites::current())
            .fetch_all(&s.db)
        ),
        crate::timing::db(
            sqlx::query_as::<_, (Uuid, String, String)>(
                "SELECT id, term, also FROM search_synonym
                  WHERE site_id IS NOT DISTINCT FROM COALESCE($1::uuid, site_only())
                  ORDER BY term, also"
            )
            .bind(crate::sites::current())
            .fetch_all(&s.db)
        ),
        crate::timing::db(
            sqlx::query_as::<_, (Uuid, String, String)>(
                "SELECT p.id, p.term, i.title FROM search_pin p JOIN content_item i ON i.id = p.item_id
                  WHERE i.site_id = COALESCE($1::uuid, site_only())
                  ORDER BY p.term, i.title"
            )
            .bind(crate::sites::current())
            .fetch_all(&s.db)
        ),
        crate::timing::db(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM search_doc WHERE site_id = COALESCE($1::uuid, site_only())"
            )
            .bind(crate::sites::current())
            .fetch_one(&s.db)
        ),
    );
    let (types, synonyms, pins, indexed) = match got {
        Ok(v) => v,
        Err(e) => return gate::internal(e),
    };
    let now = Utc::now();
    gate::render_status(
        status,
        &SearchPage {
            shell: f.shell.clone(),
            f,
            types: types
                .into_iter()
                .map(|(name, label)| TypeBox {
                    label: if label.ends_with('s') {
                        label.clone()
                    } else {
                        format!("{label}s")
                    },
                    on: settings.types.as_ref().is_none_or(|t| t.contains(&name)),
                    name,
                })
                .collect(),
            synonyms,
            pins,
            term: forms.term,
            also: forms.also,
            pin_term: forms.pin_term,
            pin_page: forms.pin_page,
            errors,
            index_line: match settings.last_rebuild_at {
                Some(at) => format!(
                    "Last rebuilt {} {}. {} in the index.",
                    fmt::when(at, now).to_lowercase(),
                    fmt::zone_short(&fmt::site_zone_name()),
                    fmt::count(indexed, "page", "pages")
                ),
                None => format!(
                    "{} in the index. New and changed pages are added within a minute.",
                    fmt::count(indexed, "page", "pages")
                ),
            },
        },
    )
}

pub async fn search(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    RawQuery(q): RawQuery,
) -> Response {
    let f = match frame(&s, &me, "Search", &done_of(&q)).await {
        Ok(f) => f,
        Err(r) => return r,
    };
    // R06 Search terms links here with the term filled in, for a synonym or a pin.
    let term = search::clean(&param(&q, "term")).to_lowercase();
    let forms = SearchForms {
        term: term.clone(),
        pin_term: term,
        ..SearchForms::default()
    };
    search_page(&s, f, forms, Errors::new(), StatusCode::OK).await
}

pub async fn save_search(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    headers: HeaderMap,
    body: String,
) -> Response {
    if let Err(r) = check_origin(&headers, &s) {
        return r;
    }
    let mut f = match frame(&s, &me, "Search", "").await {
        Ok(f) => f,
        Err(r) => return r,
    };
    let wanted: Vec<String> = url::form_urlencoded::parse(body.as_bytes())
        .filter(|(k, _)| k == "types")
        .map(|(_, v)| v.into_owned())
        .collect();
    let known: Vec<String> = match crate::timing::db(
        sqlx::query_scalar("SELECT machine_name FROM content_type WHERE site_id IS NOT DISTINCT FROM COALESCE($1::uuid, site_only())")
            .bind(crate::sites::current())
            .fetch_all(&s.db),
    )
    .await
    {
        Ok(v) => v,
        Err(e) => return gate::internal(e),
    };
    if let Some(bad) = wanted.iter().find(|w| !known.contains(w)) {
        f.error = format!("{bad} is not a content type.");
        return search_page(
            &s,
            f,
            SearchForms::default(),
            Errors::new(),
            StatusCode::UNPROCESSABLE_ENTITY,
        )
        .await;
    }
    let mut v: SearchSettings = store::get(&s.db).await;
    v.types = if wanted.len() == known.len() {
        None
    } else {
        Some(wanted)
    };
    if let Err(e) = store::put(&s.db, &v, me.id).await {
        return gate::internal(e);
    }
    let _ = jobs::enqueue(
        &s.db,
        Job::new(crate::search::SYNC_JOB, serde_json::json!({})).dedupe(crate::search::SYNC_JOB),
    )
    .await;
    saved("/admin/settings/search", "saved")
}

#[derive(Deserialize, Default)]
pub struct SynonymForm {
    #[serde(default)]
    term: String,
    #[serde(default)]
    also: String,
}

pub async fn add_synonym(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    headers: HeaderMap,
    Form(form): Form<SynonymForm>,
) -> Response {
    if let Err(r) = check_origin(&headers, &s) {
        return r;
    }
    let mut f = match frame(&s, &me, "Search", "").await {
        Ok(f) => f,
        Err(r) => return r,
    };
    let term = form.term.trim().to_lowercase();
    let also = form.also.trim().to_string();
    let mut errors = Errors::new();
    if term.is_empty() || term.chars().count() > 100 {
        errors.insert("term", "Enter the word people type.".into());
    }
    if also.is_empty() || also.chars().count() > 200 {
        errors.insert("also", "Enter what it should also find.".into());
    }
    if errors.is_empty() {
        let r = crate::timing::db(
            sqlx::query(
                "INSERT INTO search_synonym (id, term, also, site_id)
                 VALUES ($1, $2, $3, COALESCE($4, site_only()))
                 ON CONFLICT (site_id, term, also) DO NOTHING",
            )
            .bind(Uuid::now_v7())
            .bind(&term)
            .bind(&also)
            .bind(crate::sites::current())
            .execute(&s.db),
        )
        .await;
        return match r {
            Ok(_) => saved("/admin/settings/search", "synonym"),
            Err(e) => gate::internal(e),
        };
    }
    f.error = "Check the synonym below.".into();
    f.problems = problems(&errors, &[("term", "term"), ("also", "also")]);
    search_page(
        &s,
        f,
        SearchForms {
            term: form.term,
            also: form.also,
            ..SearchForms::default()
        },
        errors,
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await
}

async fn remove(s: &AppState, me: &CurrentPrincipal, sql: &str, id: Uuid, done: &str) -> Response {
    if let Err(r) = gate::require(s, me, permissions::SETTINGS_CHANGE, "Settings").await {
        return r;
    }
    match crate::timing::db(
        sqlx::query(sql)
            .bind(id)
            .bind(crate::sites::current())
            .execute(&s.db),
    )
    .await
    {
        Ok(r) if r.rows_affected() > 0 => saved("/admin/settings/search", done),
        Ok(_) => gate::not_found(),
        Err(e) => gate::internal(e),
    }
}

pub async fn remove_synonym(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = check_origin(&headers, &s) {
        return r;
    }
    remove(
        &s,
        &me,
        "DELETE FROM search_synonym
          WHERE id = $1 AND site_id IS NOT DISTINCT FROM COALESCE($2::uuid, site_only())",
        id,
        "synonym-removed",
    )
    .await
}

#[derive(Deserialize, Default)]
pub struct PinForm {
    #[serde(default)]
    term: String,
    /// The page's address (`/services/bulk-pickup`) or its exact title.
    #[serde(default)]
    page: String,
}

pub async fn add_pin(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    headers: HeaderMap,
    Form(form): Form<PinForm>,
) -> Response {
    if let Err(r) = check_origin(&headers, &s) {
        return r;
    }
    let mut f = match frame(&s, &me, "Search", "").await {
        Ok(f) => f,
        Err(r) => return r,
    };
    let term = form.term.trim().to_lowercase();
    let page = form.page.trim();
    let mut errors = Errors::new();
    if term.is_empty() || term.chars().count() > 100 {
        errors.insert("pin_term", "Enter the words people search for.".into());
    }
    let item: Option<Uuid> = if page.is_empty() {
        None
    } else {
        crate::timing::db(
            sqlx::query_scalar(
                "SELECT id FROM content_item WHERE trashed_at IS NULL AND (path = $1 OR lower(title) = lower($1))
                    AND site_id = COALESCE($2::uuid, site_only())
                  ORDER BY (path = $1) DESC, updated_at DESC LIMIT 1",
            )
            .bind(page)
            .bind(crate::sites::current())
            .fetch_optional(&s.db),
        )
        .await
        .unwrap_or(None)
    };
    if item.is_none() {
        errors.insert(
            "pin_page",
            "No page has that address or title. Enter an address like /services/bulk-pickup."
                .into(),
        );
    }
    if let (true, Some(item)) = (errors.is_empty(), item) {
        let r = crate::timing::db(
            sqlx::query(
                "INSERT INTO search_pin (id, term, item_id) VALUES ($1, $2, $3)
                 ON CONFLICT (term, item_id) DO NOTHING",
            )
            .bind(Uuid::now_v7())
            .bind(&term)
            .bind(item)
            .execute(&s.db),
        )
        .await;
        return match r {
            Ok(_) => saved("/admin/settings/search", "pin"),
            Err(e) => gate::internal(e),
        };
    }
    f.error = "Check the pinned result below.".into();
    f.problems = problems(
        &errors,
        &[("pin_term", "pin_term"), ("pin_page", "pin_page")],
    );
    search_page(
        &s,
        f,
        SearchForms {
            pin_term: form.term,
            pin_page: form.page,
            ..SearchForms::default()
        },
        errors,
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await
}

pub async fn remove_pin(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = check_origin(&headers, &s) {
        return r;
    }
    remove(
        &s,
        &me,
        "DELETE FROM search_pin p USING content_item i
          WHERE p.id = $1 AND i.id = p.item_id AND i.site_id = COALESCE($2::uuid, site_only())",
        id,
        "pin-removed",
    )
    .await
}

pub async fn rebuild_index(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = check_origin(&headers, &s) {
        return r;
    }
    if let Err(r) = gate::require(&s, &me, permissions::SETTINGS_CHANGE, "Settings").await {
        return r;
    }
    let job = crate::search::index::REBUILD_JOB;
    match jobs::enqueue(&s.db, Job::new(job, serde_json::json!({})).dedupe(job)).await {
        Ok(_) => saved("/admin/settings/search", "rebuild"),
        Err(e) => gate::internal(e),
    }
}

// ---- T06 Speed and cache ---------------------------------------------------------------------

pub const TTLS: &[(&str, &str)] = &[
    ("300", "5 minutes"),
    ("900", "15 minutes"),
    ("3600", "1 hour"),
    ("21600", "6 hours"),
    ("86400", "1 day"),
];

#[derive(Template)]
#[template(path = "admin/settings/cache.html")]
struct CachePage {
    shell: Shell,
    f: Frame,
    enabled: bool,
    ttls: Vec<Choice>,
    saved_pages: String,
    median: String,
    p95: String,
    clears: usize,
}

pub async fn cache(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    RawQuery(q): RawQuery,
) -> Response {
    let f = match frame(&s, &me, "Speed and cache", &done_of(&q)).await {
        Ok(f) => f,
        Err(r) => return r,
    };
    cache_page(&s, f, None, StatusCode::OK).await
}

async fn cache_page(s: &AppState, f: Frame, ttl: Option<&str>, status: StatusCode) -> Response {
    let c: Cache = store::get(&s.db).await;
    let got = tokio::try_join!(
        crate::timing::db(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM rendered_page WHERE site_id = COALESCE($1::uuid, site_only())"
            )
            .bind(crate::sites::current())
            .fetch_one(&s.db)
        ),
        crate::checks::traffic::overall(&s.db, "ttfb"),
    );
    let (pages, ttfb) = match got {
        Ok(v) => v,
        Err(e) => return gate::internal(e),
    };
    let day_ago = Utc::now() - chrono::Duration::hours(24);
    let ttl_now = c.ttl_secs.to_string();
    gate::render_status(
        status,
        &CachePage {
            shell: f.shell.clone(),
            f,
            enabled: c.enabled,
            ttls: choices(TTLS, ttl.unwrap_or(&ttl_now)),
            saved_pages: fmt::num(pages),
            median: ttfb.as_ref().map_or("Not measured yet".into(), |t| {
                crate::admin::reports::status_ms(&t.p50)
            }),
            p95: ttfb.as_ref().map_or("Not measured yet".into(), |t| {
                crate::admin::reports::status_ms(&t.p95)
            }),
            clears: c.purges_24h.iter().filter(|t| **t > day_ago).count(),
        },
    )
}

#[derive(Deserialize, Default)]
pub struct CacheForm {
    #[serde(default)]
    enabled: Option<String>,
    #[serde(default)]
    ttl: String,
}

pub async fn save_cache(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    headers: HeaderMap,
    Form(form): Form<CacheForm>,
) -> Response {
    if let Err(r) = check_origin(&headers, &s) {
        return r;
    }
    let mut f = match frame(&s, &me, "Speed and cache", "").await {
        Ok(f) => f,
        Err(r) => return r,
    };
    if !TTLS.iter().any(|(v, _)| *v == form.ttl) {
        f.error = "Choose how long to keep saved pages from the list.".into();
        f.problems = vec![(
            "ttl".into(),
            "Keep saved pages for: choose a time from the list.".into(),
        )];
        return cache_page(&s, f, None, StatusCode::UNPROCESSABLE_ENTITY).await;
    }
    let mut c: Cache = store::get(&s.db).await;
    c.enabled = form.enabled.is_some();
    c.ttl_secs = form.ttl.parse().unwrap_or(900);
    if let Err(e) = store::put(&s.db, &c, me.id).await {
        return gate::internal(e);
    }
    runtime::apply_cache(&c, true);
    activity::log(
        &s.db,
        Level::Info,
        "Cache",
        &format!("{} changed the cache rules.", me.name),
    )
    .await;
    saved("/admin/settings/speed-and-cache", "saved")
}

/// Empties this site's stored pages and tells the edge to drop them. Returns how many.
pub async fn purge_all(s: &AppState, by: &CurrentPrincipal) -> anyhow::Result<usize> {
    let rows: Vec<(Uuid, String)> = crate::timing::db(
        sqlx::query_as(
            "DELETE FROM rendered_page WHERE site_id = COALESCE($1::uuid, site_only())
             RETURNING site_id, path",
        )
        .bind(crate::sites::current())
        .fetch_all(&s.db),
    )
    .await?;
    // And the not-found page, drawn in the same frame (`content::render`).
    crate::timing::db(
        sqlx::query("DELETE FROM not_found_page WHERE site_id = COALESCE($1::uuid, site_only())")
            .bind(crate::sites::current())
            .execute(&s.db),
    )
    .await?;
    let n = rows.len();
    crate::content::render::Purge(
        rows.into_iter()
            .map(|(site_id, path)| crate::content::render::PurgeTarget { site_id, path })
            .collect(),
    )
    .send();
    let mut c: Cache = store::get(&s.db).await;
    let now = Utc::now();
    c.purges_24h
        .retain(|t| *t > now - chrono::Duration::hours(24));
    c.purges_24h.push(now);
    c.last_purge_at = Some(now);
    store::put(&s.db, &c, by.id).await?;
    activity::log(
        &s.db,
        Level::Info,
        "Cache",
        &format!(
            "{} cleared the cache: {}.",
            by.name,
            fmt::count(n as i64, "page", "pages")
        ),
    )
    .await;
    Ok(n)
}

pub async fn clear_cache(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = check_origin(&headers, &s) {
        return r;
    }
    if let Err(r) = gate::require(&s, &me, permissions::SETTINGS_CHANGE, "Settings").await {
        return r;
    }
    match purge_all(&s, &me).await {
        Ok(_) => saved("/admin/settings/speed-and-cache", "cleared"),
        Err(e) => gate::internal(e),
    }
}

// ---- T07 Email -------------------------------------------------------------------------------

pub struct Template1 {
    pub id: &'static str,
    pub name: &'static str,
    pub when: &'static str,
    pub sent: bool,
}

#[derive(Template)]
#[template(path = "admin/settings/email.html")]
struct EmailPage {
    shell: Shell,
    f: Frame,
    sender: String,
    transport: String,
    templates: Vec<Template1>,
    to: String,
    to_error: String,
    result: Option<(bool, String)>,
}

/// T07's rows: the three emails Baseline sends (edited or not), and the review request,
/// which is not sent by email yet.
async fn email_rows(s: &AppState) -> Vec<Template1> {
    let mut c = match s.db.acquire().await {
        Ok(c) => c,
        Err(_) => return Vec::new(),
    };
    let list = crate::auth::templates::list(&mut c, &crate::content::Actor::system(Uuid::nil()))
        .await
        .unwrap_or_default();
    let mut out: Vec<Template1> = list
        .into_iter()
        .map(|t| Template1 {
            id: t.name,
            name: t.label,
            when: if t.edited {
                match t.name {
                    "invitation" => "Sent when someone is invited to join. You have changed this template.",
                    "reset" => "Sent when someone loses a password or passkey. You have changed this template.",
                    _ => "Sent to the form's addresses for each answer. You have changed this template.",
                }
            } else {
                t.when
            },
            sent: true,
        })
        .collect();
    out.insert(
        2,
        Template1 {
            id: "review",
            name: "Review request",
            when: "Not sent by email yet: reviews arrive in Notifications.",
            sent: false,
        },
    );
    out
}

// ---- T07 Email › a template -------------------------------------------------------------------

#[derive(Template)]
#[template(path = "admin/settings/email_template.html")]
struct TemplatePage {
    shell: Shell,
    f: Frame,
    name: &'static str,
    label: &'static str,
    when: &'static str,
    edited: bool,
    subject: String,
    body: String,
    subject_error: String,
    body_error: String,
    placeholders: &'static [crate::auth::templates::Placeholder],
    preview: Option<(String, String)>,
    /// Reset to default asked: the confirm over the page.
    confirm_reset: bool,
}

/// T07's own heading and crumbs: Settings / Email / Invitation.
fn template_frame(f: &mut Frame, label: &'static str) {
    f.heading = label.to_owned();
    f.shell = f.shell.clone().crumbs(vec![
        baseline_ui::Crumb::link("Settings", "/admin/settings"),
        baseline_ui::Crumb::link("Email", "/admin/settings/email"),
        baseline_ui::Crumb::here(label),
    ]);
}

#[derive(Deserialize, Default)]
pub struct TemplateForm {
    #[serde(default)]
    subject: String,
    #[serde(default)]
    body: String,
    /// save, preview or reset
    #[serde(default, rename = "do")]
    action: String,
}

fn template_done(done: &str) -> String {
    match done {
        "saved" => "Template saved. The next email uses it.".into(),
        "reset" => "Back to Baseline's own words.".into(),
        _ => String::new(),
    }
}

pub async fn email_template(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    Path(name): Path<String>,
    RawQuery(q): RawQuery,
) -> Response {
    let mut f = match frame(&s, &me, "Email", "").await {
        Ok(f) => f,
        Err(r) => return r,
    };
    f.notice = template_done(&done_of(&q));
    let mut c = match s.db.acquire().await {
        Ok(c) => c,
        Err(e) => return gate::internal(e),
    };
    let t = match crate::auth::templates::get(
        &mut c,
        &crate::content::Actor::from_principal(&me),
        &name,
    )
    .await
    {
        Ok(t) => t,
        Err(p) if p.status == StatusCode::NOT_FOUND => return gate::not_found(),
        Err(p) => return gate::internal(p.title),
    };
    template_frame(&mut f, t.label);
    gate::render(&TemplatePage {
        shell: f.shell.clone(),
        f,
        name: t.name,
        label: t.label,
        when: t.when,
        edited: t.edited,
        subject: t.subject,
        body: t.body,
        subject_error: String::new(),
        body_error: String::new(),
        placeholders: t.placeholders,
        preview: None,
        confirm_reset: false,
    })
}

pub async fn save_email_template(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    Path(name): Path<String>,
    headers: HeaderMap,
    Form(form): Form<TemplateForm>,
) -> Response {
    use crate::auth::templates;
    if let Err(r) = check_origin(&headers, &s) {
        return r;
    }
    let mut f = match frame(&s, &me, "Email", "").await {
        Ok(f) => f,
        Err(r) => return r,
    };
    let Some(k) = templates::kind(&name) else {
        return gate::not_found();
    };
    if let Err(r) = gate::require_shared(&s, &me, "Email").await {
        return r;
    }
    let actor = crate::content::Actor::from_principal(&me);
    let mut c = match s.db.acquire().await {
        Ok(c) => c,
        Err(e) => return gate::internal(e),
    };
    let here = format!("/admin/settings/email/templates/{}", k.name);
    let edited = templates::get(&mut c, &actor, k.name)
        .await
        .map(|t| t.edited)
        .unwrap_or(false);
    template_frame(&mut f, k.label);
    let result = match form.action.as_str() {
        // Reset to default, asked: the confirm over the page, the words as typed behind it.
        "reset_ask" => {
            return gate::render(&TemplatePage {
                shell: f.shell.clone(),
                f,
                name: k.name,
                label: k.label,
                when: k.when,
                edited,
                subject: form.subject,
                body: form.body,
                subject_error: String::new(),
                body_error: String::new(),
                placeholders: k.placeholders,
                preview: None,
                confirm_reset: true,
            });
        }
        "reset" => {
            return match templates::reset(&mut c, &actor, k.name).await {
                Ok(_) => {
                    activity::log(
                        &s.db,
                        Level::Info,
                        "Email",
                        &format!(
                            "{} put the {} email back to Baseline's words.",
                            me.name,
                            k.label.to_lowercase()
                        ),
                    )
                    .await;
                    saved(&here, "reset")
                }
                Err(p) => gate::internal(p.title),
            };
        }
        "preview" => templates::preview(k, &form.subject, &form.body).map(Some),
        _ => templates::save(&mut c, &actor, k.name, &form.subject, &form.body)
            .await
            .map(|_| None),
    };
    match result {
        Ok(None) => {
            activity::log(
                &s.db,
                Level::Info,
                "Email",
                &format!("{} changed the {} email.", me.name, k.label.to_lowercase()),
            )
            .await;
            saved(&here, "saved")
        }
        Ok(Some(preview)) => gate::render(&TemplatePage {
            shell: f.shell.clone(),
            f,
            name: k.name,
            label: k.label,
            when: k.when,
            edited,
            subject: form.subject,
            body: form.body,
            subject_error: String::new(),
            body_error: String::new(),
            placeholders: k.placeholders,
            preview: Some(preview),
            confirm_reset: false,
        }),
        Err(p) if p.status == StatusCode::UNPROCESSABLE_ENTITY => {
            // Every problem with a field, in one line beside it.
            let msg = |path: &str| {
                p.errors
                    .iter()
                    .filter(|e| e.path == path)
                    .map(|e| e.message.clone())
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            let (subject_error, body_error) = (msg("subject"), msg("body"));
            f.error = if form.action == "preview" {
                "Nothing to preview yet. Fix these:".into()
            } else {
                "The template was not saved. Fix these:".into()
            };
            for e in &p.errors {
                let (id, label) = if e.path == "subject" {
                    ("subject", "Subject")
                } else {
                    ("body", "Email")
                };
                f.problems
                    .push((id.into(), format!("{label}: {}", e.message)));
            }
            gate::render_status(
                StatusCode::UNPROCESSABLE_ENTITY,
                &TemplatePage {
                    shell: f.shell.clone(),
                    f,
                    name: k.name,
                    label: k.label,
                    when: k.when,
                    edited,
                    subject: form.subject,
                    body: form.body,
                    subject_error,
                    body_error,
                    placeholders: k.placeholders,
                    preview: None,
                    confirm_reset: false,
                },
            )
        }
        Err(p) if p.status == StatusCode::FORBIDDEN => gate::internal(p.title),
        Err(p) => gate::internal(p.title),
    }
}

async fn email_page(
    s: &AppState,
    me: &CurrentPrincipal,
    f: Frame,
    to: String,
    to_error: String,
    status: StatusCode,
) -> Response {
    let e: store::EmailSettings = store::get(&s.db).await;
    let cfg = &s.auth.config;
    let transport = match &cfg.smtp_url {
        Some(u) => match url::Url::parse(u) {
            Ok(u) => format!("Mail server {}", u.host_str().unwrap_or("(no host)")),
            Err(_) => "Mail server (address cannot be read)".into(),
        },
        None => "No mail server: messages are written to the server log".into(),
    };
    let to = if to.is_empty() {
        if e.last_test_to.is_empty() {
            crate::timing::db(
                sqlx::query_scalar::<_, String>("SELECT email FROM person WHERE id = $1")
                    .bind(me.id)
                    .fetch_optional(&s.db),
            )
            .await
            .ok()
            .flatten()
            .filter(|m| !m.ends_with(".invalid"))
            .unwrap_or_default()
        } else {
            e.last_test_to.clone()
        }
    } else {
        to
    };
    let now = Utc::now();
    gate::render_status(
        status,
        &EmailPage {
            shell: f.shell.clone(),
            f,
            sender: cfg.mail_from.clone(),
            transport,
            templates: email_rows(s).await,
            result: e.last_test_at.filter(|_| to_error.is_empty()).map(|at| {
                (
                    e.last_test_ok,
                    if e.last_test_ok {
                        format!(
                            "Test email sent to {} at {} {}.",
                            e.last_test_to,
                            fmt::when(at, now).to_lowercase(),
                            fmt::zone_short(&fmt::site_zone_name())
                        )
                    } else {
                        format!(
                            "The test email to {} could not be sent: {}",
                            e.last_test_to, e.last_test_message
                        )
                    },
                )
            }),
            to,
            to_error,
        },
    )
}

pub async fn email(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    RawQuery(q): RawQuery,
) -> Response {
    let f = match frame(&s, &me, "Email", &done_of(&q)).await {
        Ok(f) => f,
        Err(r) => return r,
    };
    email_page(&s, &me, f, String::new(), String::new(), StatusCode::OK).await
}

#[derive(Deserialize, Default)]
pub struct TestForm {
    #[serde(default)]
    to: String,
}

fn looks_like_email(s: &str) -> bool {
    let Some((a, d)) = s.split_once('@') else {
        return false;
    };
    !a.is_empty()
        && d.contains('.')
        && !d.starts_with('.')
        && !d.ends_with('.')
        && !s.contains(char::is_whitespace)
        && s.len() <= 254
}

pub async fn test_email(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    headers: HeaderMap,
    Form(form): Form<TestForm>,
) -> Response {
    if let Err(r) = check_origin(&headers, &s) {
        return r;
    }
    let mut f = match frame(&s, &me, "Email", "").await {
        Ok(f) => f,
        Err(r) => return r,
    };
    if let Err(r) = gate::require_shared(&s, &me, "Email").await {
        return r;
    }
    let to = form.to.trim().to_string();
    if !looks_like_email(&to) {
        f.error = "Check the address below.".into();
        f.problems = vec![(
            "to".into(),
            "Send to: enter an email address, like name@example.com.".into(),
        )];
        return email_page(
            &s,
            &me,
            f,
            form.to,
            "Enter an email address, like name@example.com.".into(),
            StatusCode::UNPROCESSABLE_ENTITY,
        )
        .await;
    }
    let site = gate::site(&s).await;
    let sent = s
        .auth
        .mailer
        .send(crate::auth::Email {
            to: to.clone(),
            subject: format!("Test email from {}", site.name),
            text: format!(
                "{} sent this test from Settings › Email on {}.\n\nIf you can read it, email from Baseline works.\n",
                me.name, site.origin
            ),
        })
        .await;
    let mut e: store::EmailSettings = store::get(&s.db).await;
    e.last_test_to = to.clone();
    e.last_test_at = Some(Utc::now());
    e.last_test_ok = sent.is_ok();
    e.last_test_message = sent
        .as_ref()
        .err()
        .map(|x| x.to_string())
        .unwrap_or_default();
    if let Err(err) = store::put(&s.db, &e, me.id).await {
        return gate::internal(err);
    }
    match &sent {
        Ok(()) => {
            activity::log(
                &s.db,
                Level::Info,
                "Email",
                &format!("Test email sent to {to}."),
            )
            .await
        }
        Err(err) => {
            activity::log(
                &s.db,
                Level::Failed,
                "Email",
                &format!("Test email to {to} could not be sent: {err}"),
            )
            .await
        }
    }
    saved(
        "/admin/settings/email",
        if sent.is_ok() { "sent" } else { "failed" },
    )
}

// ---- T08 MCP and API -------------------------------------------------------------------------

pub struct ToolRow {
    pub name: &'static str,
    pub title: &'static str,
    pub role: &'static str,
}

type TokenDbRow = (Uuid, String, String, Option<String>, chrono::DateTime<Utc>);
type PersonRow = (
    Uuid,
    String,
    String,
    String,
    chrono::DateTime<Utc>,
    Option<chrono::DateTime<Utc>>,
);

pub struct TokenRow {
    pub id: Uuid,
    pub agent: String,
    pub hint: String,
    pub role: String,
    pub expires: String,
}

#[derive(Template)]
#[template(path = "admin/settings/mcp.html")]
struct McpPage {
    shell: Shell,
    f: Frame,
    address: String,
    enabled: bool,
    policies: Vec<Choice>,
    rates: Vec<Choice>,
    tools_q: String,
    tools: Vec<ToolRow>,
    tools_total: usize,
    tools_matching: usize,
    all_tools: bool,
    tokens: Vec<TokenRow>,
    errors: Errors,
}

pub const POLICIES: &[(&str, &str, &str)] = &[
    (
        "read_only",
        "Read only",
        "Agents can read. They cannot change anything.",
    ),
    (
        "suggest",
        "Suggest only",
        "Changes wait for a person to accept.",
    ),
    (
        "draft",
        "Draft, people publish",
        "Agents write drafts. A person publishes.",
    ),
    (
        "act_alone",
        "Act alone",
        "Agents can publish. Every action is logged.",
    ),
];

pub const RATES: &[(&str, &str)] = &[
    ("30", "30 requests a minute for each agent"),
    ("60", "60 requests a minute for each agent"),
    ("120", "120 requests a minute for each agent"),
    ("600", "600 requests a minute for each agent"),
    ("0", "No limit"),
];

/// The starting role that first has `permission`.
fn role_for(permission: Option<&str>) -> &'static str {
    match permission {
        None => "Anyone signed in",
        Some(p) if p.starts_with("content.publish") => "Publisher",
        Some(
            "content.view" | "content.edit" | "content.review" | "people.view" | "reports.view",
        ) => "Editor",
        Some(_) => "Site administrator",
    }
}

async fn mcp_page(
    s: &AppState,
    f: Frame,
    q: &str,
    all: bool,
    errors: Errors,
    status: StatusCode,
) -> Response {
    let m: Mcp = store::get(&s.db).await;
    let tokens: Vec<TokenDbRow> = match crate::timing::db(
        sqlx::query_as(
            "SELECT t.id, a.name, t.hint,
                    (SELECT r.name FROM principal_role pr JOIN role r ON r.id = pr.role_id
                      WHERE pr.principal_id = a.id
                        AND pr.site_id IS NOT DISTINCT FROM COALESCE($1::uuid, site_only())
                      ORDER BY r.name LIMIT 1),
                    t.expires_at
               FROM agent_token t JOIN agent a ON a.id = t.agent_id
              WHERE t.revoked_at IS NULL AND t.expires_at > now() AND t.kind = 'api'
                AND a.site_id IS NOT DISTINCT FROM COALESCE($1::uuid, site_only())
              ORDER BY a.name, t.created_at DESC LIMIT 100",
        )
        .bind(crate::sites::current())
        .fetch_all(&s.db),
    )
    .await
    {
        Ok(v) => v,
        Err(e) => return gate::internal(e),
    };
    let reg = crate::mcp::registry::registry();
    let ql = q.trim().to_lowercase();
    let matching: Vec<&crate::mcp::registry::Op> = reg
        .ops()
        .iter()
        .copied()
        .filter(|o| ql.is_empty() || o.name.contains(&ql) || o.title.to_lowercase().contains(&ql))
        .collect();
    let now = Utc::now();
    gate::render_status(
        status,
        &McpPage {
            shell: f.shell.clone(),
            f,
            address: format!("{}/mcp", gate::site(s).await.origin),
            enabled: m.enabled,
            policies: POLICIES
                .iter()
                .map(|(v, l, help)| Choice::new(v, l, help, m.default_policy == *v))
                .collect(),
            rates: choices(RATES, &m.rate_limit.to_string()),
            tools_q: q.to_string(),
            tools_total: reg.len(),
            tools_matching: matching.len(),
            tools: matching
                .iter()
                .take(if all { usize::MAX } else { 8 })
                .map(|o| ToolRow {
                    name: o.name,
                    title: o.title,
                    role: role_for(o.permission),
                })
                .collect(),
            all_tools: all,
            tokens: tokens
                .into_iter()
                .map(|(id, agent, hint, role, expires)| TokenRow {
                    id,
                    agent,
                    hint,
                    role: role.unwrap_or_else(|| "No role".into()),
                    expires: if (expires - now).num_days() > 3650 {
                        "No expiry".into()
                    } else {
                        fmt::day(expires, now)
                    },
                })
                .collect(),
            errors,
        },
    )
}

pub async fn mcp(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    RawQuery(q): RawQuery,
) -> Response {
    let f = match frame(&s, &me, "MCP and API", &done_of(&q)).await {
        Ok(f) => f,
        Err(r) => return r,
    };
    let tools = param(&q, "tools");
    let all = param(&q, "all") == "1";
    mcp_page(&s, f, &tools, all, Errors::new(), StatusCode::OK).await
}

#[derive(Deserialize, Default)]
pub struct McpForm {
    #[serde(default)]
    enabled: Option<String>,
    #[serde(default)]
    policy: String,
    #[serde(default)]
    rate: String,
}

pub async fn save_mcp(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    headers: HeaderMap,
    Form(form): Form<McpForm>,
) -> Response {
    if let Err(r) = check_origin(&headers, &s) {
        return r;
    }
    let mut f = match frame(&s, &me, "MCP and API", "").await {
        Ok(f) => f,
        Err(r) => return r,
    };
    let mut errors = Errors::new();
    if !POLICIES.iter().any(|(v, ..)| *v == form.policy) {
        errors.insert("policy", "Choose what new agents may do.".into());
    }
    if !RATES.iter().any(|(v, _)| *v == form.rate) {
        errors.insert("rate", "Choose a rate limit from the list.".into());
    }
    if !errors.is_empty() {
        f.error = "Check the fields marked below.".into();
        f.problems = problems(&errors, &[("policy", "policy-suggest"), ("rate", "rate")]);
        return mcp_page(&s, f, "", false, errors, StatusCode::UNPROCESSABLE_ENTITY).await;
    }
    let m = Mcp {
        enabled: form.enabled.is_some(),
        default_policy: form.policy,
        rate_limit: form.rate.parse().unwrap_or(60),
    };
    if let Err(e) = store::put(&s.db, &m, me.id).await {
        return gate::internal(e);
    }
    runtime::apply_mcp(&m);
    activity::log(
        &s.db,
        if m.enabled {
            Level::Info
        } else {
            Level::Warning
        },
        "Agents",
        &format!(
            "{} changed MCP and API settings. Agents are {}.",
            me.name,
            if m.enabled { "on" } else { "turned off" }
        ),
    )
    .await;
    saved("/admin/settings/mcp-and-api", "saved")
}

pub async fn revoke_token(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = check_origin(&headers, &s) {
        return r;
    }
    if let Err(r) = gate::require(&s, &me, permissions::SETTINGS_CHANGE, "Settings").await {
        return r;
    }
    let r = crate::timing::db(
        sqlx::query(
            "UPDATE agent_token t SET revoked_at = now(), revoked_by = $2
               FROM agent a
              WHERE t.id = $1 AND t.revoked_at IS NULL AND a.id = t.agent_id
                AND a.site_id IS NOT DISTINCT FROM COALESCE($3::uuid, site_only())
             RETURNING t.agent_id",
        )
        .bind(id)
        .bind(me.id)
        .bind(crate::sites::current())
        .fetch_optional(&s.db),
    )
    .await;
    match r {
        Ok(Some(_)) => {
            activity::log(
                &s.db,
                Level::Info,
                "Agents",
                &format!("{} revoked an agent token.", me.name),
            )
            .await;
            saved("/admin/settings/mcp-and-api", "revoked")
        }
        Ok(None) => gate::not_found(),
        Err(e) => gate::internal(e),
    }
}

// ---- T11 Privacy and retention ---------------------------------------------------------------

pub const ACTIVITY_DAYS: &[(&str, &str)] = &[
    ("30", "30 days"),
    ("90", "90 days"),
    ("180", "180 days"),
    ("365", "1 year"),
];
pub const AUDIT_DAYS: &[(&str, &str)] = &[
    ("365", "1 year"),
    ("730", "2 years"),
    ("1825", "5 years"),
    ("3650", "10 years"),
];
pub const SUBMISSION_DAYS: &[(&str, &str)] =
    &[("90", "90 days"), ("365", "1 year"), ("730", "2 years")];
pub const REVISIONS: &[(&str, &str)] = &[
    ("10", "Keep the last 10 for each page"),
    ("25", "Keep the last 25 for each page"),
    ("50", "Keep the last 50 for each page"),
    ("100", "Keep the last 100 for each page"),
    ("0", "Keep every revision"),
];
pub const TRASH_DAYS: &[(&str, &str)] = &[("7", "7 days"), ("14", "14 days"), ("30", "30 days")];

#[derive(Template)]
#[template(path = "admin/settings/privacy.html")]
struct PrivacyPage {
    shell: Shell,
    f: Frame,
    activity: Vec<Choice>,
    audit: Vec<Choice>,
    submissions: Vec<Choice>,
    revisions: Vec<Choice>,
    trash: Vec<Choice>,
    email: String,
    email_error: String,
    confirm_delete: Option<String>,
    /// "4:00 am Los Angeles time": when retention runs, on the site's clock.
    enforced: String,
}

#[derive(Deserialize, Default, Clone)]
pub struct PrivacyForm {
    #[serde(default)]
    activity_days: String,
    #[serde(default)]
    audit_days: String,
    #[serde(default)]
    submissions_days: String,
    #[serde(default)]
    revisions_keep: String,
    #[serde(default)]
    trash_days: String,
}

impl From<&Privacy> for PrivacyForm {
    fn from(p: &Privacy) -> Self {
        PrivacyForm {
            activity_days: p.activity_days.to_string(),
            audit_days: p.audit_days.to_string(),
            submissions_days: p.submissions_days.to_string(),
            revisions_keep: p.revisions_keep.to_string(),
            trash_days: p.trash_days.to_string(),
        }
    }
}

fn privacy_page(
    f: Frame,
    v: &PrivacyForm,
    email: String,
    email_error: String,
    confirm: Option<String>,
    status: StatusCode,
) -> Response {
    gate::render_status(
        status,
        &PrivacyPage {
            shell: f.shell.clone(),
            f,
            activity: choices(ACTIVITY_DAYS, &v.activity_days),
            audit: choices(AUDIT_DAYS, &v.audit_days),
            submissions: choices(SUBMISSION_DAYS, &v.submissions_days),
            revisions: choices(REVISIONS, &v.revisions_keep),
            trash: choices(TRASH_DAYS, &v.trash_days),
            email,
            email_error,
            confirm_delete: confirm,
            // Retention runs nightly at 4:00 on the site's clock (checks::TASKS).
            enforced: format!("4:00 am {}", fmt::zone_short(&fmt::site_zone_name())),
        },
    )
}

pub async fn privacy(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    RawQuery(q): RawQuery,
) -> Response {
    let f = match frame(&s, &me, "Privacy and retention", &done_of(&q)).await {
        Ok(f) => f,
        Err(r) => return r,
    };
    let p: Privacy = store::get(&s.db).await;
    privacy_page(
        f,
        &PrivacyForm::from(&p),
        String::new(),
        String::new(),
        None,
        StatusCode::OK,
    )
}

pub async fn save_privacy(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    headers: HeaderMap,
    Form(form): Form<PrivacyForm>,
) -> Response {
    if let Err(r) = check_origin(&headers, &s) {
        return r;
    }
    let mut f = match frame(&s, &me, "Privacy and retention", "").await {
        Ok(f) => f,
        Err(r) => return r,
    };
    if let Err(r) = gate::require_shared(&s, &me, "Privacy and retention").await {
        return r;
    }
    let ok = |list: &[(&str, &str)], v: &str| list.iter().any(|(x, _)| *x == v);
    if !(ok(ACTIVITY_DAYS, &form.activity_days)
        && ok(AUDIT_DAYS, &form.audit_days)
        && ok(SUBMISSION_DAYS, &form.submissions_days)
        && ok(REVISIONS, &form.revisions_keep)
        && ok(TRASH_DAYS, &form.trash_days))
    {
        f.error = if !ok(AUDIT_DAYS, &form.audit_days) {
            "The audit log cannot be kept for less than a year.".into()
        } else {
            "Choose each value from its list.".into()
        };
        let p: Privacy = store::get(&s.db).await;
        return privacy_page(
            f,
            &PrivacyForm::from(&p),
            String::new(),
            String::new(),
            None,
            StatusCode::UNPROCESSABLE_ENTITY,
        );
    }
    let mut p: Privacy = store::get(&s.db).await;
    p.activity_days = form.activity_days.parse().unwrap_or(90);
    p.audit_days = form.audit_days.parse().unwrap_or(730);
    p.submissions_days = form.submissions_days.parse().unwrap_or(365);
    p.revisions_keep = form.revisions_keep.parse().unwrap_or(50);
    p.trash_days = form.trash_days.parse().unwrap_or(30);
    if let Err(e) = store::put(&s.db, &p, me.id).await {
        return gate::internal(e);
    }
    activity::log(
        &s.db,
        Level::Info,
        "Retention",
        &format!("{} changed Privacy and retention.", me.name),
    )
    .await;
    saved("/admin/settings/privacy-and-retention", "saved")
}

#[derive(Deserialize, Default)]
pub struct PersonForm {
    #[serde(default)]
    email: String,
    /// `export`, `delete` (asks first) or `delete-confirmed`.
    #[serde(default, rename = "do")]
    action: String,
}

/// Export or delete everything tied to an email address.
pub async fn person_data(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    headers: HeaderMap,
    Form(form): Form<PersonForm>,
) -> Response {
    if let Err(r) = check_origin(&headers, &s) {
        return r;
    }
    let mut f = match frame(&s, &me, "Privacy and retention", "").await {
        Ok(f) => f,
        Err(r) => return r,
    };
    // A person's data is theirs across every site: the install's to export or delete.
    if let Err(r) = gate::require_shared(&s, &me, "A person's data").await {
        return r;
    }
    let p: Privacy = store::get(&s.db).await;
    let email = form.email.trim().to_string();
    let person: Option<PersonRow> = if looks_like_email(&email) {
        crate::timing::db(
            sqlx::query_as(
                "SELECT id, name, email, status, created_at, last_sign_in_at FROM person
                      WHERE lower(email) = lower($1)",
            )
            .bind(&email)
            .fetch_optional(&s.db),
        )
        .await
        .unwrap_or(None)
    } else {
        None
    };
    let Some((id, name, mail, status, created, last)) = person else {
        f.error = "Check the address below.".into();
        f.problems = vec![(
            "person-email".into(),
            "Their email address: no one with that address is on this site.".into(),
        )];
        let msg = if looks_like_email(&email) {
            "Nobody with that email address has an account or anything else on this site."
        } else {
            "Enter an email address, like name@example.com."
        };
        return privacy_page(
            f,
            &PrivacyForm::from(&p),
            form.email,
            msg.into(),
            None,
            StatusCode::UNPROCESSABLE_ENTITY,
        );
    };
    match form.action.as_str() {
        "export" => {
            let roles: Vec<String> = sqlx::query_scalar(
                "SELECT r.name FROM principal_role pr JOIN role r ON r.id = pr.role_id WHERE pr.principal_id = $1",
            )
            .bind(id)
            .fetch_all(&s.db)
            .await
            .unwrap_or_default();
            let audit: Vec<(chrono::DateTime<Utc>, String, String)> = sqlx::query_as(
                "SELECT at, action, target_id FROM audit_event WHERE actor_id = $1 ORDER BY at DESC LIMIT 5000",
            )
            .bind(id)
            .fetch_all(&s.db)
            .await
            .unwrap_or_default();
            let authored: Vec<(Uuid, String)> = sqlx::query_as(
                "SELECT id, title FROM content_item WHERE created_by = $1 ORDER BY created_at LIMIT 5000",
            )
            .bind(id)
            .fetch_all(&s.db)
            .await
            .unwrap_or_default();
            let body = serde_json::json!({
                "exported_at": Utc::now(),
                "exported_by": me.name,
                "person": {"id": id, "name": name, "email": mail, "status": status,
                           "created_at": created, "last_sign_in_at": last, "roles": roles},
                "actions": audit.iter().map(|(at, a, t)| serde_json::json!({"at": at, "action": a, "target": t})).collect::<Vec<_>>(),
                "content_created": authored.iter().map(|(i, t)| serde_json::json!({"id": i, "title": t})).collect::<Vec<_>>(),
                "form_submissions": [],
            });
            activity::log(
                &s.db,
                Level::Info,
                "Retention",
                &format!("{} exported the data of {mail}.", me.name),
            )
            .await;
            let mut r = serde_json::to_string_pretty(&body)
                .unwrap_or_default()
                .into_response();
            r.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            );
            if let Ok(v) = HeaderValue::from_str("attachment; filename=\"person-data.json\"") {
                r.headers_mut().insert(header::CONTENT_DISPOSITION, v);
            }
            r
        }
        "delete-confirmed" => {
            if id == me.id {
                f.error = "You cannot delete your own data here. Ask another administrator.".into();
                return privacy_page(
                    f,
                    &PrivacyForm::from(&p),
                    mail,
                    String::new(),
                    None,
                    StatusCode::UNPROCESSABLE_ENTITY,
                );
            }
            if let Err(r) = gate::require(&s, &me, permissions::PEOPLE_MANAGE, "People").await {
                return r;
            }
            let r = async {
                let mut tx = s.db.begin().await?;
                for sql in [
                    "DELETE FROM notification WHERE principal_id = $1",
                    "DELETE FROM auth_session WHERE principal_id = $1",
                    "DELETE FROM passkey WHERE person_id = $1",
                    "DELETE FROM totp WHERE person_id = $1",
                    "DELETE FROM recovery_code WHERE person_id = $1",
                    "DELETE FROM principal_role WHERE principal_id = $1",
                    "UPDATE person SET name = '', email = 'deleted-' || id::text || '@deleted.invalid',
                        status = 'suspended', password_hash = NULL, sso_subject = NULL, sso_groups = '{}'
                      WHERE id = $1",
                ] {
                    sqlx::query(sql).bind(id).execute(&mut *tx).await?;
                }
                tx.commit().await
            }
            .await;
            if let Err(e) = r {
                return gate::internal(e);
            }
            activity::log(
                &s.db,
                Level::Info,
                "Retention",
                &format!("{} deleted the data of a person. The audit log keeps their actions under their id.", me.name),
            )
            .await;
            saved("/admin/settings/privacy-and-retention", "deleted")
        }
        _ => privacy_page(
            f,
            &PrivacyForm::from(&p),
            mail.clone(),
            String::new(),
            Some(mail),
            StatusCode::OK,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn machine_names_and_ratios() {
        assert_eq!(machine("Hero banner!"), "hero_banner");
        assert_eq!(machine("4K"), "s_4k");
        assert_eq!(ratio(800, 600), "4:3");
        assert_eq!(ratio(1200, 630), "1.9:1");
        assert_eq!(ratio(1500, 500), "3:1");
        assert_eq!(ratio(1201, 631), "1.9:1");
    }

    #[test]
    fn email_addresses() {
        assert!(looks_like_email("dana.okafor@portalder.gov"));
        assert!(!looks_like_email("not-an-address"));
        assert!(!looks_like_email("a@b"));
        assert!(!looks_like_email("a b@c.d"));
    }
}
