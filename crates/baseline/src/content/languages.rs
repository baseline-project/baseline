//! The site's languages and what gets translated (T02).
//!
//! - **Languages** (`site_language`): one default, whose pages have no prefix (`/about`); the
//!   others live under their code (`/es/about`) once they are live. Each has a fallback chain:
//!   the languages to show, in order, when a page has no translation in it. The default
//!   language always ends the chain.
//! - **What gets translated** (`site_setting` key `translation`): which content types are
//!   translated, and per type which fields: "translate" or "same in every language". Plain and
//!   formatted text is translated unless a site builder says otherwise; everything else (dates,
//!   numbers, images, references) is the same in every language.
//! - **When a page has no translation** in the chain: the default page with a notice, a page
//!   not found message, or the home page of that language.
//!
//! Every stored public page records [`KEY`], so a change here drops them all; they are rebuilt
//! on their next request.

use super::actor::Actor;
use super::audit;
use super::error::{FieldError, Problem, Result};
use super::render::Purge;
use super::schema::{FieldDef, FieldKind};
use crate::settings::store::{self, Setting};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgConnection;
use std::collections::BTreeMap;
use uuid::Uuid;

/// The dependency key every stored public page carries: languages and translation settings.
pub const KEY: &str = "languages";

/// Languages offered when adding one: (code, name in English, its own name).
pub const KNOWN: &[(&str, &str, &str)] = &[
    ("en", "English", "English"),
    ("es", "Spanish", "Español"),
    ("pt", "Portuguese", "Português"),
    ("fr", "French", "Français"),
    ("de", "German", "Deutsch"),
    ("it", "Italian", "Italiano"),
    ("zh", "Chinese", "中文"),
    ("vi", "Vietnamese", "Tiếng Việt"),
    ("ko", "Korean", "한국어"),
    ("ja", "Japanese", "日本語"),
    ("tl", "Tagalog", "Tagalog"),
    ("ar", "Arabic", "العربية"),
    ("ru", "Russian", "Русский"),
    ("uk", "Ukrainian", "Українська"),
    ("pl", "Polish", "Polski"),
    ("ht", "Haitian Creole", "Kreyòl ayisyen"),
    ("so", "Somali", "Soomaali"),
    ("hi", "Hindi", "हिन्दी"),
];

/// The known language with this code: (name, own name).
pub fn known(code: &str) -> Option<(&'static str, &'static str)> {
    KNOWN
        .iter()
        .find(|(c, _, _)| *c == code)
        .map(|(_, n, o)| (*n, *o))
}

/// A language tag Baseline accepts: `es`, `pt-BR`, `zh-Hant`.
pub fn valid_code(code: &str) -> bool {
    let (primary, rest) = match code.split_once('-') {
        Some((p, r)) => (p, Some(r)),
        None => (code, None),
    };
    (2..=3).contains(&primary.len())
        && primary.bytes().all(|b| b.is_ascii_lowercase())
        && rest.is_none_or(|r| {
            (2..=8).contains(&r.len()) && r.bytes().all(|b| b.is_ascii_alphanumeric())
        })
}

#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct Language {
    pub code: String,
    /// In English, for the admin: "Spanish".
    pub name: String,
    /// In itself, for visitors: "Español".
    pub native_name: String,
    pub is_default: bool,
    pub live: bool,
    /// Languages tried in order before the default, when a page has no translation in this one.
    pub fallback: Vec<String>,
    pub position: i32,
}

/// The site's languages, the default first.
#[derive(Clone, Debug, Serialize)]
pub struct Languages {
    pub list: Vec<Language>,
}

impl Languages {
    pub fn default_language(&self) -> &Language {
        self.list
            .iter()
            .find(|l| l.is_default)
            .unwrap_or(&self.list[0])
    }

    pub fn get(&self, code: &str) -> Option<&Language> {
        self.list.iter().find(|l| l.code == code)
    }

    /// More than the default language is live: pages need alternates and a switcher.
    pub fn multilingual(&self) -> bool {
        self.list.iter().filter(|l| l.live).count() > 1
    }

    /// The live languages other than the default.
    pub fn others_live(&self) -> impl Iterator<Item = &Language> {
        self.list.iter().filter(|l| l.live && !l.is_default)
    }

    /// The languages to try for a page in `code`, in order, ending with the default. Only live
    /// languages, each once.
    pub fn chain(&self, code: &str) -> Vec<&Language> {
        let default = self.default_language();
        let mut out: Vec<&Language> = Vec::new();
        if let Some(first) = self.get(code) {
            out.push(first);
            for c in &first.fallback {
                if let Some(f) = self.get(c)
                    && f.live
                    && !f.is_default
                    && !out.iter().any(|o| o.code == f.code)
                {
                    out.push(f);
                }
            }
        }
        if !out.iter().any(|o| o.code == default.code) {
            out.push(default);
        }
        out
    }

    /// A public address under a live, non-default language: the language and the address
    /// without its prefix (`/es/about` → Spanish, `/about`; `/es` → Spanish, `/`).
    pub fn split_path<'p>(&self, path: &'p str) -> Option<(&Language, &'p str)> {
        let rest = path.strip_prefix('/')?;
        let (first, tail) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, ""),
        };
        let l = self.others_live().find(|l| l.code == first)?;
        Some((l, if tail.is_empty() { "/" } else { tail }))
    }
}

/// The address of `path` (a default-language address) in `lang`: `/es/about`, `/es` for home.
pub fn localized_path(lang: &Language, path: &str) -> String {
    if lang.is_default {
        path.to_owned()
    } else if path == "/" {
        format!("/{}", lang.code)
    } else {
        format!("/{}{path}", lang.code)
    }
}

fn english() -> Language {
    Language {
        code: "en".into(),
        name: "English".into(),
        native_name: "English".into(),
        is_default: true,
        live: true,
        fallback: Vec::new(),
        position: 0,
    }
}

static DEFAULT: std::sync::RwLock<String> = std::sync::RwLock::new(String::new());

/// A site's default language, beside whatever else is asked of its row (`s`): SQL for the
/// column `lang`. No query of its own.
pub const SITE_LANG: &str = "coalesce((SELECT l.code FROM site_language l
                                        WHERE l.site_id = s.id AND l.is_default), 'en') AS lang";

/// The default language's code as last read on this server, for any of its sites ("en" before
/// any read): for the editor's accessibility check, which has no connection to ask with. Not
/// for what visitors get: that is drawn in `theme::PAGE_LANG`, with its site's own.
pub fn default_cached() -> String {
    DEFAULT
        .read()
        .ok()
        .map(|d| d.clone())
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| "en".into())
}

/// The site's languages, the default first, then in the order they were added.
pub async fn load(conn: &mut PgConnection, site_id: Uuid) -> Result<Languages> {
    let mut list: Vec<Language> = crate::timing::db(
        sqlx::query_as(
            "SELECT code, name, native_name, is_default, live, fallback, position
               FROM site_language WHERE site_id = $1
              ORDER BY is_default DESC, position, created_at, code",
        )
        .bind(site_id)
        .fetch_all(&mut *conn),
    )
    .await?;
    if !list.iter().any(|l| l.is_default) {
        list.insert(0, english());
    }
    let langs = Languages { list };
    let code = &langs.default_language().code;
    if DEFAULT.read().is_ok_and(|d| *d != *code)
        && let Ok(mut d) = DEFAULT.write()
    {
        *d = code.clone();
    }
    Ok(langs)
}

/// The default language's code, for the accessibility checker and `<html lang>`.
pub async fn default_code(conn: &mut PgConnection, site_id: Uuid) -> Result<String> {
    Ok(crate::timing::db(
        sqlx::query_scalar("SELECT code FROM site_language WHERE site_id = $1 AND is_default")
            .bind(site_id)
            .fetch_optional(&mut *conn),
    )
    .await?
    .unwrap_or_else(|| "en".into()))
}

// ---------------------------------------------------------------------------------------------
// What gets translated

/// When a page has no translation in its language's chain.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Missing {
    /// The default language's page, with a notice at the top.
    #[default]
    Notice,
    /// A page not found message.
    NotFound,
    /// The home page of that language.
    Home,
}

impl Missing {
    pub fn parse(s: &str) -> Option<Missing> {
        match s {
            "notice" => Some(Missing::Notice),
            "not_found" => Some(Missing::NotFound),
            "home" => Some(Missing::Home),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Missing::Notice => "notice",
            Missing::NotFound => "not_found",
            Missing::Home => "home",
        }
    }
}

/// T02's "What gets translated" and "When a page has no translation".
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Settings {
    pub missing: Missing,
    /// Content types that are not translated (they stay in the default language).
    pub off_types: Vec<String>,
    /// Per content type, fields whose choice differs from the default: key is the item field's
    /// name, or `<section type>.<field>`; `true` translate, `false` same in every language.
    pub fields: BTreeMap<String, BTreeMap<String, bool>>,
}

impl Setting for Settings {
    const KEY: &'static str = "translation";
}

/// Text fields that hold machine names, not words: never translated by default.
const MACHINE_FIELDS: &[(&str, &str)] = &[
    ("listing", "content_type"),
    ("listing", "listing"),
    ("listing", "filter"),
    ("form", "form"),
];

/// Whether a field is translated when no one has chosen: plain and formatted text are.
pub fn translated_by_default(section_type: Option<&str>, f: &FieldDef) -> bool {
    matches!(
        f.kind,
        FieldKind::Text { .. } | FieldKind::FormattedText { .. }
    ) && !section_type.is_some_and(|st| MACHINE_FIELDS.contains(&(st, f.name.as_str())))
}

/// The key a field's choice is stored under.
pub fn field_key(section_type: Option<&str>, field: &str) -> String {
    match section_type {
        Some(st) => format!("{st}.{field}"),
        None => field.to_owned(),
    }
}

impl Settings {
    pub fn type_translated(&self, type_name: &str) -> bool {
        !self.off_types.iter().any(|t| t == type_name)
    }

    /// Whether this field of this content type is translated.
    pub fn field_translated(
        &self,
        type_name: &str,
        section_type: Option<&str>,
        f: &FieldDef,
    ) -> bool {
        if !translatable_kind(f) {
            return false;
        }
        self.fields
            .get(type_name)
            .and_then(|m| m.get(&field_key(section_type, &f.name)))
            .copied()
            .unwrap_or_else(|| translated_by_default(section_type, f))
    }
}

/// Fields that can be translated at all (the rest are always the same in every language).
pub fn translatable_kind(f: &FieldDef) -> bool {
    matches!(
        f.kind,
        FieldKind::Text { .. } | FieldKind::FormattedText { .. }
    )
}

pub async fn settings(conn: &mut PgConnection) -> Settings {
    store::get(conn).await
}

// ---------------------------------------------------------------------------------------------
// Changes

/// After any change here: drop every stored public page (each records [`KEY`]).
async fn changed(conn: &mut PgConnection, site_id: Uuid) -> Result<Purge> {
    super::render::invalidate(conn, Some(site_id), &[KEY.to_owned()]).await
}

#[derive(Debug, Default, Deserialize)]
pub struct AddInput {
    pub code: String,
    /// Leave out for a known language.
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub native_name: Option<String>,
    #[serde(default)]
    pub live: bool,
    #[serde(default)]
    pub fallback: Vec<String>,
}

fn code_error(m: impl Into<String>) -> Problem {
    Problem::validation(vec![FieldError::new("code", "code", m)])
}

pub async fn add(
    conn: &mut PgConnection,
    actor: &Actor,
    input: AddInput,
) -> Result<(Language, Purge)> {
    actor.require(crate::permissions::SETTINGS_CHANGE)?;
    let site_id = super::items::current_site(conn).await?;
    let code = input.code.trim().to_owned();
    if code.is_empty() {
        return Err(code_error("Choose a language."));
    }
    if !valid_code(&code) {
        return Err(code_error(
            "Use a language code like es, pt or pt-BR: two or three lower-case letters, then optionally a hyphen and a region.",
        ));
    }
    let langs = load(conn, site_id).await?;
    if let Some(l) = langs.get(&code) {
        return Err(code_error(format!(
            "{} is already one of your languages.",
            l.name
        )));
    }
    let k = known(&code).or_else(|| known(code.split('-').next().unwrap_or("")));
    let name = input
        .name
        .map(|n| n.trim().to_owned())
        .filter(|n| !n.is_empty())
        .or_else(|| k.map(|k| k.0.to_owned()));
    let native = input
        .native_name
        .map(|n| n.trim().to_owned())
        .filter(|n| !n.is_empty())
        .or_else(|| k.map(|k| k.1.to_owned()))
        .or_else(|| name.clone());
    let (Some(name), Some(native)) = (name, native) else {
        return Err(Problem::validation(vec![FieldError::new(
            "name",
            "required",
            "Enter the language's name.",
        )]));
    };
    let fallback = check_fallback(&langs, &code, input.fallback)?;
    let position: i32 = langs.list.iter().map(|l| l.position).max().unwrap_or(0) + 1;
    crate::timing::db(
        sqlx::query(
            "INSERT INTO site_language (site_id, code, name, native_name, live, fallback, position)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(site_id)
        .bind(&code)
        .bind(&name)
        .bind(&native)
        .bind(input.live)
        .bind(&fallback)
        .bind(position)
        .execute(&mut *conn),
    )
    .await?;
    audit::record(
        conn,
        actor.id,
        "language.add",
        "site_language",
        Uuid::nil(),
        None,
        Some(json!({"code": code, "name": name, "live": input.live})),
    )
    .await?;
    let purge = changed(conn, site_id).await?;
    let l = load(conn, site_id)
        .await?
        .get(&code)
        .cloned()
        .ok_or_else(|| Problem::not_found("Language"))?;
    Ok((l, purge))
}

/// The fallback chain as stored: other languages of this site, each once, never the language
/// itself or the default (which always ends the chain).
fn check_fallback(langs: &Languages, code: &str, chain: Vec<String>) -> Result<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for c in chain {
        let c = c.trim().to_owned();
        if c.is_empty() || c == code || out.contains(&c) {
            continue;
        }
        match langs.get(&c) {
            Some(l) if l.is_default => continue,
            Some(_) => out.push(c),
            None => {
                return Err(Problem::validation(vec![FieldError::new(
                    "fallback",
                    "unknown_language",
                    format!("{c} is not one of your languages. Add it first."),
                )]));
            }
        }
    }
    Ok(out)
}

#[derive(Debug, Default, Deserialize)]
pub struct UpdateInput {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub native_name: Option<String>,
    #[serde(default)]
    pub live: Option<bool>,
    #[serde(default)]
    pub fallback: Option<Vec<String>>,
    /// Make this the default language (only one with no translations yet).
    #[serde(default)]
    pub make_default: bool,
}

pub async fn update(
    conn: &mut PgConnection,
    actor: &Actor,
    code: &str,
    input: UpdateInput,
) -> Result<(Language, Purge)> {
    actor.require(crate::permissions::SETTINGS_CHANGE)?;
    let site_id = super::items::current_site(conn).await?;
    let langs = load(conn, site_id).await?;
    let Some(l) = langs.get(code).cloned() else {
        return Err(Problem::not_found("Language"));
    };
    let mut errors = Vec::new();
    let name = input
        .name
        .map(|n| n.trim().to_owned())
        .unwrap_or(l.name.clone());
    if name.is_empty() || name.chars().count() > 60 {
        errors.push(FieldError::new(
            "name",
            "required",
            "Enter the language's name, up to 60 characters.",
        ));
    }
    let native = input
        .native_name
        .map(|n| n.trim().to_owned())
        .unwrap_or(l.native_name.clone());
    if native.is_empty() || native.chars().count() > 60 {
        errors.push(FieldError::new(
            "native_name",
            "required",
            "Enter the language's own name, up to 60 characters.",
        ));
    }
    Problem::from_errors(errors)?;
    let make_default = input.make_default && !l.is_default;
    let live = l.is_default || make_default || input.live.unwrap_or(l.live);
    let fallback = match input.fallback {
        Some(f) => check_fallback(&langs, code, f)?,
        None => l.fallback.clone(),
    };
    if make_default {
        let n: i64 = crate::timing::db(
            sqlx::query_scalar(
                "SELECT count(*) FROM content_translation WHERE site_id = $1 AND lang = $2",
            )
            .bind(site_id)
            .bind(code)
            .fetch_one(&mut *conn),
        )
        .await?;
        if n > 0 {
            return Err(Problem::conflict(
                "has_translations",
                format!(
                    "{} has {} translated pages, so it cannot be the default: the default language is the one pages are written in. Remove those translations first.",
                    l.name,
                    crate::fmt::num(n)
                ),
            ));
        }
        crate::timing::db(
            sqlx::query("UPDATE site_language SET is_default = false WHERE site_id = $1")
                .bind(site_id)
                .execute(&mut *conn),
        )
        .await?;
        let mut b: store::Basics = store::get(&mut *conn).await;
        b.language = code.to_owned();
        store::put(&mut *conn, &b, actor.id).await?;
    }
    crate::timing::db(
        sqlx::query(
            "UPDATE site_language SET name = $3, native_name = $4, live = $5, fallback = $6,
                    is_default = is_default OR $7, updated_at = now()
              WHERE site_id = $1 AND code = $2",
        )
        .bind(site_id)
        .bind(code)
        .bind(&name)
        .bind(&native)
        .bind(live)
        .bind(&fallback)
        .bind(make_default)
        .execute(&mut *conn),
    )
    .await?;
    audit::record(
        conn,
        actor.id,
        "language.change",
        "site_language",
        Uuid::nil(),
        Some(json!({"code": code, "live": l.live, "fallback": l.fallback, "default": l.is_default})),
        Some(json!({"code": code, "live": live, "fallback": fallback, "default": l.is_default || make_default})),
    )
    .await?;
    let purge = changed(conn, site_id).await?;
    let l = load(conn, site_id)
        .await?
        .get(code)
        .cloned()
        .ok_or_else(|| Problem::not_found("Language"))?;
    Ok((l, purge))
}

/// Removes a language and every translation into it. Not the default.
pub async fn remove(conn: &mut PgConnection, actor: &Actor, code: &str) -> Result<Purge> {
    actor.require(crate::permissions::SETTINGS_CHANGE)?;
    let site_id = super::items::current_site(conn).await?;
    let langs = load(conn, site_id).await?;
    let Some(l) = langs.get(code) else {
        return Err(Problem::not_found("Language"));
    };
    if l.is_default {
        return Err(Problem::conflict(
            "default_language",
            "The default language cannot be removed. Make another language the default first.",
        ));
    }
    crate::timing::db(
        sqlx::query(
            "UPDATE site_language SET fallback = array_remove(fallback, $2) WHERE site_id = $1",
        )
        .bind(site_id)
        .bind(code)
        .execute(&mut *conn),
    )
    .await?;
    crate::timing::db(
        sqlx::query("DELETE FROM site_language WHERE site_id = $1 AND code = $2")
            .bind(site_id)
            .bind(code)
            .execute(&mut *conn),
    )
    .await?;
    audit::record(
        conn,
        actor.id,
        "language.remove",
        "site_language",
        Uuid::nil(),
        Some(json!({"code": code, "name": l.name})),
        None,
    )
    .await?;
    changed(conn, site_id).await
}

/// The default language chosen on Settings › Site basics: added if new, then made the default.
pub async fn set_default(conn: &mut PgConnection, actor: &Actor, code: &str) -> Result<Purge> {
    let site_id = super::items::current_site(conn).await?;
    let langs = load(conn, site_id).await?;
    if langs.default_language().code == code {
        return Ok(Purge::default());
    }
    let mut purge = Purge::default();
    if langs.get(code).is_none() {
        let (_, p) = add(
            conn,
            actor,
            AddInput {
                code: code.to_owned(),
                live: true,
                ..Default::default()
            },
        )
        .await?;
        purge.extend(p);
    }
    let (_, p) = update(
        conn,
        actor,
        code,
        UpdateInput {
            make_default: true,
            ..Default::default()
        },
    )
    .await?;
    purge.extend(p);
    Ok(purge)
}

#[derive(Debug, Default, Deserialize)]
pub struct SettingsInput {
    #[serde(default)]
    pub missing: Option<Missing>,
    /// The content types that are translated (the rest stay in the default language).
    #[serde(default)]
    pub types: Option<Vec<String>>,
    /// Per content type, field choices to set: `{"news": {"summary": true, "text.body": false}}`.
    #[serde(default)]
    pub fields: Option<BTreeMap<String, BTreeMap<String, bool>>>,
}

pub async fn save_settings(
    conn: &mut PgConnection,
    actor: &Actor,
    input: SettingsInput,
) -> Result<(Settings, Purge)> {
    actor.require(crate::permissions::SETTINGS_CHANGE)?;
    let site_id = super::items::current_site(conn).await?;
    let mut s = settings(conn).await;
    let all: Vec<String> = super::types::content_types(conn)
        .await?
        .into_iter()
        .map(|t| t.ty.machine_name)
        .collect();
    if let Some(m) = input.missing {
        s.missing = m;
    }
    if let Some(on) = input.types {
        if let Some(bad) = on.iter().find(|t| !all.contains(t)) {
            return Err(Problem::validation(vec![FieldError::new(
                "types",
                "unknown_content_type",
                format!("There is no content type called {bad}."),
            )]));
        }
        s.off_types = all.iter().filter(|t| !on.contains(t)).cloned().collect();
    }
    if let Some(fields) = input.fields {
        for (t, choices) in fields {
            if !all.contains(&t) {
                return Err(Problem::validation(vec![FieldError::new(
                    "fields",
                    "unknown_content_type",
                    format!("There is no content type called {t}."),
                )]));
            }
            let entry = s.fields.entry(t).or_default();
            for (k, v) in choices {
                entry.insert(k, v);
            }
        }
    }
    store::put(&mut *conn, &s, actor.id).await?;
    audit::record(
        conn,
        actor.id,
        "translation.settings",
        "site_setting",
        Uuid::nil(),
        None,
        Some(json!({"missing": s.missing, "off_types": s.off_types})),
    )
    .await?;
    let purge = changed(conn, site_id).await?;
    Ok((s, purge))
}

// ---------------------------------------------------------------------------------------------
// Words visitors and translators see in a language

/// "This page is not available in Spanish yet", in that language when Baseline knows it
/// (else in English). Returns (words, the words' language).
pub fn missing_notice(lang: &Language, shown: &Language) -> (String, &'static str) {
    let primary = lang.code.split('-').next().unwrap_or("");
    let s: Option<(&str, &'static str)> = match primary {
        "es" => Some(("Esta página aún no está disponible en español.", "es")),
        "pt" => Some(("Esta página ainda não está disponível em português.", "pt")),
        "fr" => Some(("Cette page n’est pas encore disponible en français.", "fr")),
        "de" => Some(("Diese Seite ist noch nicht auf Deutsch verfügbar.", "de")),
        "it" => Some(("Questa pagina non è ancora disponibile in italiano.", "it")),
        _ => None,
    };
    match s {
        Some((w, l)) => (format!("{w} ({})", shown.native_name), l),
        None => (
            format!(
                "This page is not available in {} yet. It is shown in {}.",
                lang.name, shown.name
            ),
            "en",
        ),
    }
}

/// The placeholder in an empty translation box, in the target language when known.
pub fn placeholder(lang: &str, step: Option<usize>) -> (String, &'static str) {
    let primary = lang.split('-').next().unwrap_or("");
    match (primary, step) {
        ("es", None) => ("Escriba la traducción aquí.".into(), "es"),
        ("es", Some(n)) => (format!("Escriba el paso {n} aquí."), "es"),
        ("pt", None) => ("Escreva a tradução aqui.".into(), "pt"),
        ("pt", Some(n)) => (format!("Escreva o passo {n} aqui."), "pt"),
        ("fr", None) => ("Écrivez la traduction ici.".into(), "fr"),
        ("fr", Some(n)) => (format!("Écrivez l’étape {n} ici."), "fr"),
        ("de", None) => ("Schreiben Sie die Übersetzung hier.".into(), "de"),
        ("de", Some(n)) => (format!("Schreiben Sie Schritt {n} hier."), "de"),
        (_, None) => ("Write the translation here.".into(), "en"),
        (_, Some(n)) => (format!("Write step {n} here."), "en"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lang(code: &str, default: bool, live: bool, fallback: &[&str]) -> Language {
        Language {
            code: code.into(),
            name: code.into(),
            native_name: code.into(),
            is_default: default,
            live,
            fallback: fallback.iter().map(|s| (*s).to_owned()).collect(),
            position: 0,
        }
    }

    #[test]
    fn codes() {
        assert!(valid_code("es"));
        assert!(valid_code("pt-BR"));
        assert!(valid_code("zh-Hant"));
        assert!(!valid_code("ES"));
        assert!(!valid_code("e"));
        assert!(!valid_code("es-"));
        assert!(!valid_code("es/x"));
    }

    /// What the built-in sections keep that a program reads is the same in every language; what
    /// visitors read is translated.
    #[cfg(feature = "manage")]
    #[tokio::test]
    async fn only_words_are_translated_by_default() {
        let db = crate::db::test_database().await;
        let types: Vec<(String, serde_json::Value)> = sqlx::query_as(
            "SELECT machine_name, fields FROM section_type WHERE machine_name IN
                ('listing', 'table', 'search_box', 'disclosure', 'details', 'contact', 'steps', 'form')
              ORDER BY machine_name",
        )
        .fetch_all(&db)
        .await
        .unwrap();
        let mut same = Vec::new();
        for (name, fields) in &types {
            let fields: Vec<FieldDef> = serde_json::from_value(fields.clone()).unwrap();
            for f in fields {
                if translatable_kind(&f) && !translated_by_default(Some(name), &f) {
                    same.push(format!("{name}.{}", f.name));
                }
            }
        }
        same.sort();
        assert_eq!(
            same,
            [
                "form.form",
                "listing.content_type",
                "listing.filter",
                "listing.listing"
            ]
        );
    }

    #[test]
    fn chains_end_with_the_default_and_skip_what_is_not_live() {
        let l = Languages {
            list: vec![
                lang("en", true, true, &[]),
                lang("es", false, true, &[]),
                lang("pt", false, true, &["es", "fr", "en"]),
                lang("fr", false, false, &[]),
            ],
        };
        let codes = |c: &str| {
            l.chain(c)
                .iter()
                .map(|l| l.code.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(codes("pt"), ["pt", "es", "en"]);
        assert_eq!(codes("es"), ["es", "en"]);
        assert_eq!(codes("en"), ["en"]);
    }

    #[test]
    fn prefixes() {
        let l = Languages {
            list: vec![
                lang("en", true, true, &[]),
                lang("es", false, true, &[]),
                lang("fr", false, false, &[]),
            ],
        };
        assert_eq!(
            l.split_path("/es/about").map(|(l, p)| (l.code.as_str(), p)),
            Some(("es", "/about"))
        );
        assert_eq!(l.split_path("/es").map(|(_, p)| p), Some("/"));
        assert_eq!(l.split_path("/es/").map(|(_, p)| p), Some("/"));
        assert!(l.split_path("/fr/about").is_none(), "not live");
        assert!(
            l.split_path("/en/about").is_none(),
            "the default has no prefix"
        );
        assert!(l.split_path("/estate").is_none());
        assert_eq!(localized_path(&l.list[1], "/"), "/es");
        assert_eq!(localized_path(&l.list[1], "/a/b"), "/es/a/b");
        assert_eq!(localized_path(&l.list[0], "/a"), "/a");
    }
}
