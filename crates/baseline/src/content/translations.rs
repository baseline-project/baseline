//! Translations of content items (C13).
//!
//! An item's original is in the site's default language. A translation into another language
//! is a `content_translation` row with its own immutable revisions, each holding only the
//! translated words: the item fields and section fields that Settings › Languages says are
//! translated (`languages::Settings::field_translated`). Everything else (images, dates,
//! references, the order of sections) always comes from the original.
//!
//! - **Parts.** C13 shows a translation part by part: each translated item field (Title,
//!   Summary), then each section with translated fields, in page order. A part is translated,
//!   started ("3 of 4 steps"), not started, or **changed in the original** since it was
//!   translated: each revision stores a fingerprint of the original's words per part
//!   (`source`), and a different fingerprint now means the original changed.
//! - **Workflow.** A translation moves through its item's content type workflow, through
//!   `items::transition` with a `lang` (the one gate for status changes). Saving makes a new
//!   revision, as saving the original does; publishing makes it what visitors see at
//!   `/<lang>/<address>`. Scheduling is the original's: translations publish when published.
//! - **Agents** translate through the same API: saving needs `content.edit` and their policy
//!   (an agent that may only suggest gets a suggestion per changed part, `suggest_instead`), or
//!   they suggest a part directly. A person asks for a translation with "Suggest a
//!   translation", which agents list (`requests`).
//! - **Visitors** see a translation only while the original is published. A part with no
//!   translation shows the original's words.

use super::actor::Actor;
use super::audit;
use super::error::{FieldError, Problem, Result};
use super::items::{self, ItemRow, TransitionInput};
use super::languages::{self, Language, Languages, Settings};
use super::render::{self, Purge};
use super::schema::{ContentType, FieldDef, FieldKind, SectionType};
use super::types;
use super::validate::{self, Section};
use super::workflow::{Action, Status};
use super::workflows::{self, Move, StateRef};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sqlx::{PgConnection, PgPool};
use std::collections::HashMap;
use uuid::Uuid;

// ---------------------------------------------------------------------------------------------
// Rows

#[derive(Debug, Clone, sqlx::FromRow)]
struct TRow {
    status: String,
    state_id: Option<Uuid>,
    latest_revision_id: Uuid,
    published_revision_id: Option<Uuid>,
    published_at: Option<DateTime<Utc>>,
    revision_count: i32,
}

impl TRow {
    fn status(&self) -> Status {
        Status::parse(&self.status).unwrap_or(Status::Draft)
    }
}

/// One saved translation revision.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct TRevision {
    pub id: Uuid,
    pub number: i32,
    pub title: String,
    /// Translated item fields, by name.
    pub values: Value,
    /// Translated section fields, by section id.
    pub sections: Value,
    /// The original's revision it was last saved against.
    pub source_revision_id: Uuid,
    #[serde(skip)]
    pub source: Value,
    pub author_id: Uuid,
    pub credited_ids: Vec<Uuid>,
    pub message: String,
    pub created_at: DateTime<Utc>,
}

const REV_COLUMNS: &str = r#"id, number, title, field_values AS "values", sections, source_revision_id,
    source, author_id, credited_ids, message, created_at"#;

async fn lock_row(conn: &mut PgConnection, item: Uuid, lang: &str) -> Result<Option<TRow>> {
    Ok(crate::timing::db(
        sqlx::query_as::<_, TRow>(
            "SELECT status, state_id, latest_revision_id, published_revision_id,
                    published_at, revision_count
               FROM content_translation
              WHERE item_id = $1 AND lang = $2 AND site_id = COALESCE($3::uuid, site_only())
                FOR UPDATE",
        )
        .bind(item)
        .bind(lang)
        .bind(crate::sites::current())
        .fetch_optional(conn),
    )
    .await?)
}

async fn row(conn: &mut PgConnection, item: Uuid, lang: &str) -> Result<Option<TRow>> {
    Ok(crate::timing::db(
        sqlx::query_as::<_, TRow>(
            "SELECT status, state_id, latest_revision_id, published_revision_id,
                    published_at, revision_count
               FROM content_translation
              WHERE item_id = $1 AND lang = $2 AND site_id = COALESCE($3::uuid, site_only())",
        )
        .bind(item)
        .bind(lang)
        .bind(crate::sites::current())
        .fetch_optional(conn),
    )
    .await?)
}

async fn revision_by_id(conn: &mut PgConnection, id: Uuid) -> Result<TRevision> {
    Ok(crate::timing::db(
        sqlx::query_as::<_, TRevision>(&format!(
            "SELECT {REV_COLUMNS} FROM content_translation_revision WHERE id = $1"
        ))
        .bind(id)
        .fetch_one(conn),
    )
    .await?)
}

// ---------------------------------------------------------------------------------------------
// Parts

/// How far one part is translated.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum PartState {
    NotStarted,
    /// Some of it: `done` of `total` lines ("3 of 4 steps").
    Started {
        done: usize,
        total: usize,
        noun: String,
    },
    Translated,
    /// Translated (or started) before the original's words changed.
    Changed,
}

impl PartState {
    /// For people: "Started, 3 of 4 steps".
    pub fn label(&self) -> String {
        match self {
            PartState::NotStarted => "Not started".into(),
            PartState::Started { done, total, noun } if *total > 1 => {
                format!("Started, {done} of {total} {noun}")
            }
            PartState::Started { .. } => "Started".into(),
            PartState::Translated => "Translated".into(),
            PartState::Changed => "Original changed".into(),
        }
    }
    /// The kit's status kind (shape and colour).
    pub fn kind(&self) -> &'static str {
        match self {
            PartState::NotStarted => "draft",
            PartState::Started { .. } => "in-review",
            PartState::Translated => "passed",
            PartState::Changed => "warning",
        }
    }
}

/// One field of a part: the original's words and the translation's.
#[derive(Clone, Debug, Serialize)]
pub struct PartField {
    pub name: String,
    pub label: String,
    /// `text` or `formatted_text`.
    pub kind: &'static str,
    /// Many values (one per line: steps).
    pub list: bool,
    /// One line (a title), as opposed to a box that grows.
    pub short: bool,
    pub original: Value,
    /// `null` when not translated.
    pub translated: Value,
    #[serde(skip)]
    pub def: FieldDef,
}

/// One thing to translate: an item field, or a section.
#[derive(Clone, Debug, Serialize)]
pub struct Part {
    /// `field:title` or `section:<uuid>`.
    pub key: String,
    pub label: String,
    pub section_id: Option<Uuid>,
    pub section_type: Option<String>,
    pub fields: Vec<PartField>,
    pub state: PartState,
    #[serde(skip)]
    pub fingerprint: String,
}

fn is_blank(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::String(s) => s.trim().is_empty(),
        Value::Array(a) => a.iter().all(is_blank),
        _ => false,
    }
}

fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// A part's original words, as a short fingerprint.
fn fingerprint(fields: &[(&str, &Value)]) -> String {
    let s = serde_json::to_string(fields).unwrap_or_default();
    format!("{:016x}", fnv1a(s.as_bytes()))
}

fn field_kind(f: &FieldDef) -> Option<&'static str> {
    match f.kind {
        FieldKind::Text { .. } => Some("text"),
        FieldKind::FormattedText { .. } => Some("formatted_text"),
        _ => None,
    }
}

/// (lines in the original, lines translated) for one field.
fn lines(original: &Value, translated: &Value) -> (usize, usize) {
    match original {
        Value::Array(items) => {
            let t = translated.as_array();
            items
                .iter()
                .enumerate()
                .filter(|(_, v)| !is_blank(v))
                .fold((0, 0), |(n, d), (i, _)| {
                    let done = t.and_then(|t| t.get(i)).is_some_and(|v| !is_blank(v));
                    (n + 1, d + usize::from(done))
                })
        }
        o if is_blank(o) => (0, 0),
        _ => (1, usize::from(!is_blank(translated))),
    }
}

/// The original's translated parts, in page order, each with how far `trans` has got.
pub fn parts(
    ct: &ContentType,
    sts: &HashMap<String, SectionType>,
    settings: &Settings,
    values: &Map<String, Value>,
    sections: &[Section],
    trans: Option<&TRevision>,
) -> Vec<Part> {
    let empty = Map::new();
    let t_values = trans.and_then(|t| t.values.as_object()).unwrap_or(&empty);
    let t_sections = trans.and_then(|t| t.sections.as_object());
    let source = trans.and_then(|t| t.source.as_object());
    let mut out = Vec::new();
    let mut make = |key: String,
                    label: String,
                    section: Option<(&Section, &str)>,
                    defs: Vec<&FieldDef>,
                    orig: &Map<String, Value>,
                    tr: &Map<String, Value>| {
        let mut fields = Vec::new();
        for f in defs {
            let Some(kind) = field_kind(f) else { continue };
            let original = orig.get(&f.name).cloned().unwrap_or(Value::Null);
            if is_blank(&original) {
                continue;
            }
            fields.push(PartField {
                name: f.name.clone(),
                label: f.label.clone(),
                kind,
                list: f.cardinality != 1,
                short: matches!(f.kind, FieldKind::Text { max_length: Some(m), .. } if m <= 200)
                    && f.cardinality == 1,
                original,
                translated: tr.get(&f.name).cloned().unwrap_or(Value::Null),
                def: f.clone(),
            });
        }
        if fields.is_empty() {
            return;
        }
        let fp = fingerprint(
            &fields
                .iter()
                .map(|f| (f.name.as_str(), &f.original))
                .collect::<Vec<_>>(),
        );
        let (total, done) = fields.iter().fold((0, 0), |(n, d), f| {
            let (a, b) = lines(&f.original, &f.translated);
            (n + a, d + b)
        });
        let changed = done > 0
            && source
                .and_then(|s| s.get(&key))
                .and_then(Value::as_str)
                .is_some_and(|s| s != fp);
        let state = if changed {
            PartState::Changed
        } else if done == 0 {
            PartState::NotStarted
        } else if done >= total {
            PartState::Translated
        } else {
            let noun = match fields.as_slice() {
                [one] if one.list => one.label.to_lowercase(),
                _ => "lines".into(),
            };
            PartState::Started { done, total, noun }
        };
        out.push(Part {
            key,
            label,
            section_id: section.map(|s| s.0.id),
            section_type: section.map(|s| s.1.to_owned()),
            fields,
            state,
            fingerprint: fp,
        });
    };
    let item_fields: Vec<&FieldDef> = ct
        .fields
        .iter()
        .filter(|f| settings.field_translated(&ct.machine_name, None, f))
        .collect();
    for f in item_fields {
        make(
            format!("field:{}", f.name),
            f.label.clone(),
            None,
            vec![f],
            values,
            t_values,
        );
    }
    let mut seen: HashMap<String, usize> = HashMap::new();
    for s in sections {
        let Some(st) = sts.get(&s.section_type) else {
            continue;
        };
        let defs: Vec<&FieldDef> = st
            .fields
            .iter()
            .filter(|f| settings.field_translated(&ct.machine_name, Some(&st.machine_name), f))
            .collect();
        if defs.is_empty() {
            continue;
        }
        let n = seen.entry(st.label.clone()).or_insert(0);
        *n += 1;
        let label = if *n == 1 {
            st.label.clone()
        } else {
            format!("{} {}", st.label, n)
        };
        let tr = t_sections
            .and_then(|m| m.get(&s.id.to_string()))
            .and_then(Value::as_object)
            .unwrap_or(&empty);
        make(
            format!("section:{}", s.id),
            label,
            Some((s, &st.machine_name)),
            defs,
            &s.values,
            tr,
        );
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Reading

/// A pending suggested translation of one part.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct TSuggestion {
    pub id: Uuid,
    pub item_id: Uuid,
    pub lang: String,
    pub unit: String,
    pub proposed_values: Value,
    pub source_revision_id: Uuid,
    pub note: String,
    pub suggested_by: Uuid,
    pub created_at: DateTime<Utc>,
    pub status: String,
}

const SUGGESTION_COLUMNS: &str = "id, item_id, lang, unit, proposed_values, source_revision_id, note, suggested_by, created_at, status";

/// A translation as the API and C13 see it: the original beside the translation, part by part.
#[derive(Debug, Serialize)]
pub struct TranslationView {
    pub item_id: Uuid,
    pub lang: String,
    pub language: String,
    /// The original's language.
    pub from_lang: String,
    pub from_language: String,
    #[serde(rename = "type")]
    pub type_name: String,
    pub type_label: String,
    /// The original's title (latest revision).
    pub original_title: String,
    pub original_revision_id: Uuid,
    /// The original is live: a published translation is what visitors see in this language.
    pub original_published: bool,
    /// Whether this item has been translated into `lang` at all.
    pub exists: bool,
    pub status: String,
    pub state: Option<StateRef>,
    pub moves: Vec<Move>,
    pub allowed_actions: Vec<Action>,
    pub latest_revision: Option<TRevision>,
    /// The revision visitors see, if any.
    pub published_revision: Option<i32>,
    pub published_at: Option<DateTime<Utc>>,
    pub parts: Vec<Part>,
    /// Parts fully translated and up to date.
    pub translated: usize,
    pub total: usize,
    pub pending_suggestions: Vec<TSuggestion>,
    /// Someone asked for a suggested translation and none has come yet.
    pub requested: bool,
    /// The address visitors see it at.
    pub public_path: String,
    #[serde(skip)]
    pub trashed: bool,
}

struct Original {
    item: ItemRow,
    ct: ContentType,
    sts: HashMap<String, SectionType>,
    settings: Settings,
    langs: Languages,
    values: Map<String, Value>,
    sections: Vec<Section>,
    revision_id: Uuid,
}

async fn original(conn: &mut PgConnection, item: ItemRow) -> Result<Original> {
    let rev: (Uuid, Value, Value) = crate::timing::db(
        sqlx::query_as("SELECT id, field_values, sections FROM content_revision WHERE id = $1")
            .bind(item.latest_revision_id)
            .fetch_one(&mut *conn),
    )
    .await?;
    let ct = types::content_type(conn, &item.type_name)
        .await?
        .ok_or_else(|| Problem::not_found("Content type"))?;
    let sts = types::section_types(conn).await?;
    let settings = languages::settings(conn).await;
    let langs = languages::load(conn, item.site_id).await?;
    Ok(Original {
        values: serde_json::from_value(rev.1)?,
        sections: serde_json::from_value(rev.2)?,
        revision_id: rev.0,
        item,
        ct,
        sts,
        settings,
        langs,
    })
}

/// The language `code` as a translation target: one of the site's, not the default.
fn target<'a>(langs: &'a Languages, code: &str) -> Result<&'a Language> {
    match langs.get(code) {
        Some(l) if l.is_default => Err(Problem::conflict(
            "default_language",
            format!(
                "{} is the default language: pages are written in it. Choose another language to translate into.",
                l.name
            ),
        )),
        Some(l) => Ok(l),
        None => Err(Problem::not_found("Language")),
    }
}

fn not_translated(o: &Original) -> Problem {
    Problem::conflict(
        "not_translated",
        format!(
            "{} pages are not translated. Turn them on in Settings › Languages.",
            o.ct.label
        ),
    )
}

async fn item_row(conn: &mut PgConnection, id: Uuid) -> Result<ItemRow> {
    crate::timing::db(
        sqlx::query_as::<_, ItemRow>(
            r#"SELECT id, site_id, type AS type_name, status, title, path, latest_revision_id,
                  published_revision_id, scheduled_revision_id, publish_at, scheduled_by, published_at,
                  revision_count, created_by, updated_by, created_at, updated_at, trashed_at, trashed_by,
                  unpublish_at, unpublish_by, search_title, share_image, state_id
             FROM content_item WHERE id = $1 AND site_id = COALESCE($2::uuid, site_only())"#,
        )
        .bind(id)
        .bind(crate::sites::current())
        .fetch_optional(conn),
    )
    .await?
    .ok_or_else(|| Problem::not_found("Content item"))
}

/// One translation, for a caller: needs `content.view`.
pub async fn get(
    conn: &mut PgConnection,
    actor: &Actor,
    item_id: Uuid,
    lang: &str,
) -> Result<TranslationView> {
    actor.require(crate::auth::permissions::CONTENT_VIEW)?;
    view(conn, item_id, lang).await
}

/// The translation, unchecked.
pub async fn view(conn: &mut PgConnection, item_id: Uuid, lang: &str) -> Result<TranslationView> {
    Ok(view_full(conn, item_id, lang).await?.0)
}

/// What C13 needs besides the view, already loaded for it.
pub struct Loaded {
    pub ct: ContentType,
    pub sts: HashMap<String, SectionType>,
    pub settings: Settings,
    pub langs: Languages,
    /// The original's latest sections.
    pub sections: Vec<Section>,
    pub site_id: Uuid,
}

/// One translation for a caller (`content.view`), with what it was built from.
pub async fn get_full(
    conn: &mut PgConnection,
    actor: &Actor,
    item_id: Uuid,
    lang: &str,
) -> Result<(TranslationView, Loaded)> {
    actor.require(crate::auth::permissions::CONTENT_VIEW)?;
    view_full(conn, item_id, lang).await
}

async fn view_full(
    conn: &mut PgConnection,
    item_id: Uuid,
    lang: &str,
) -> Result<(TranslationView, Loaded)> {
    let item = item_row(conn, item_id).await?;
    let o = original(conn, item).await?;
    let l = target(&o.langs, lang)?.clone();
    if !o.settings.type_translated(&o.ct.machine_name) {
        return Err(not_translated(&o));
    }
    let t = row(conn, item_id, lang).await?;
    let latest = match &t {
        Some(t) => Some(revision_by_id(conn, t.latest_revision_id).await?),
        None => None,
    };
    let published = match t.as_ref().and_then(|t| t.published_revision_id) {
        Some(p) if latest.as_ref().is_some_and(|l| l.id == p) => latest.as_ref().map(|l| l.number),
        Some(p) => {
            crate::timing::db(
                sqlx::query_scalar("SELECT number FROM content_translation_revision WHERE id = $1")
                    .bind(p)
                    .fetch_optional(&mut *conn),
            )
            .await?
        }
        None => None,
    };
    let parts = parts(
        &o.ct,
        &o.sts,
        &o.settings,
        &o.values,
        &o.sections,
        latest.as_ref(),
    );
    let status = t.as_ref().map_or(Status::Draft, TRow::status);
    let (state, moves, actions) = match &t {
        Some(t) if o.item.trashed_at.is_none() => {
            let mut pos = workflows::position(conn, &o.item.type_name, status, t.state_id).await?;
            pos.moves.retain(|m| m.status != Status::Scheduled);
            (pos.state.clone(), pos.moves.clone(), pos.actions())
        }
        _ => (None, Vec::new(), Vec::new()),
    };
    let pending = crate::timing::db(
        sqlx::query_as::<_, TSuggestion>(&format!(
            "SELECT {SUGGESTION_COLUMNS} FROM translation_suggestion
              WHERE item_id = $1 AND lang = $2 AND status = 'pending' ORDER BY created_at"
        ))
        .bind(item_id)
        .bind(lang)
        .fetch_all(&mut *conn),
    )
    .await?;
    let requested: bool = crate::timing::db(
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM translation_request WHERE item_id = $1 AND lang = $2)",
        )
        .bind(item_id)
        .bind(lang)
        .fetch_one(&mut *conn),
    )
    .await?;
    let default = o.langs.default_language().clone();
    let v = TranslationView {
        item_id,
        lang: l.code.clone(),
        language: l.name.clone(),
        from_lang: default.code.clone(),
        from_language: default.name.clone(),
        type_name: o.ct.machine_name.clone(),
        type_label: o.ct.label.clone(),
        original_title: o.item.title.clone(),
        original_revision_id: o.revision_id,
        original_published: o.item.published_revision_id.is_some() && o.item.trashed_at.is_none(),
        exists: t.is_some(),
        status: status.as_str().to_owned(),
        state,
        moves,
        allowed_actions: actions,
        published_revision: published,
        published_at: t.as_ref().and_then(|t| t.published_at),
        translated: parts
            .iter()
            .filter(|p| p.state == PartState::Translated)
            .count(),
        total: parts.len(),
        parts,
        latest_revision: latest,
        pending_suggestions: pending,
        requested,
        public_path: languages::localized_path(&l, &o.item.path),
        trashed: o.item.trashed_at.is_some(),
    };
    Ok((
        v,
        Loaded {
            site_id: o.item.site_id,
            ct: o.ct,
            sts: o.sts,
            settings: o.settings,
            langs: o.langs,
            sections: o.sections,
        },
    ))
}

/// One line per language an item can be translated into.
#[derive(Debug, Serialize)]
pub struct Summary {
    pub lang: String,
    pub language: String,
    pub live_language: bool,
    pub exists: bool,
    pub status: Option<String>,
    pub published: bool,
    pub revision_count: i32,
}

/// The item's translations, one per language (`content.view`).
pub async fn list(conn: &mut PgConnection, actor: &Actor, item_id: Uuid) -> Result<Vec<Summary>> {
    actor.require(crate::auth::permissions::CONTENT_VIEW)?;
    let item = item_row(conn, item_id).await?;
    let langs = languages::load(conn, item.site_id).await?;
    let rows: Vec<(String, String, bool, i32)> = crate::timing::db(
        sqlx::query_as(
            "SELECT lang, status, published_revision_id IS NOT NULL, revision_count
               FROM content_translation WHERE item_id = $1",
        )
        .bind(item_id)
        .fetch_all(&mut *conn),
    )
    .await?;
    Ok(langs
        .list
        .iter()
        .filter(|l| !l.is_default)
        .map(|l| {
            let r = rows.iter().find(|r| r.0 == l.code);
            Summary {
                lang: l.code.clone(),
                language: l.name.clone(),
                live_language: l.live,
                exists: r.is_some(),
                status: r.map(|r| r.1.clone()),
                published: r.is_some_and(|r| r.2),
                revision_count: r.map_or(0, |r| r.3),
            }
        })
        .collect())
}

// ---------------------------------------------------------------------------------------------
// Saving

#[derive(Debug, Default, Deserialize)]
pub struct SaveInput {
    /// Translated item fields, by name: a string, or a list of strings for a field with many
    /// values. Empty takes the translation out. Fields not sent keep their translation.
    #[serde(default)]
    pub values: Map<String, Value>,
    /// Translated section fields, by section id: `{"<uuid>": {"body": "<p>…</p>"}}`.
    #[serde(default)]
    pub sections: Map<String, Value>,
    #[serde(default)]
    pub message: String,
    /// The translation revision you started from; the save is refused if someone saved since.
    #[serde(default)]
    pub base_revision_id: Option<Uuid>,
    /// You started from no translation; refused if one was saved since.
    #[serde(default)]
    pub new: bool,
}

/// What a save may also do (accepting a suggestion).
#[derive(Default)]
struct SaveExtra {
    credited: Vec<Uuid>,
    /// Parts whose source fingerprint is given rather than the original's words now.
    sources: Vec<(String, String)>,
}

/// One translated value, checked and tidied: `None` to take it out.
fn tidy(path: &str, f: &PartField, v: &Value, errors: &mut Vec<FieldError>) -> Option<Value> {
    let mut one = f.def.clone();
    one.required = false;
    one.cardinality = 1;
    let mut check = |p: &str, s: &str| -> Option<Value> {
        let s = s.trim();
        if s.is_empty() {
            return None;
        }
        let v = Value::String(s.to_owned());
        let before = errors.len();
        validate::check_field(p, &one, Some(&v), errors);
        (errors.len() == before).then_some(v)
    };
    match (v, f.list) {
        (Value::Null, _) => None,
        (Value::String(s), false) => check(path, s),
        (Value::Array(items), true) => {
            let mut out: Vec<Value> = items
                .iter()
                .enumerate()
                .map(|(i, x)| {
                    x.as_str()
                        .and_then(|s| check(&format!("{path}[{i}]"), s))
                        .unwrap_or(Value::String(String::new()))
                })
                .collect();
            while out.last().is_some_and(is_blank) {
                out.pop();
            }
            (!out.is_empty()).then_some(Value::Array(out))
        }
        (Value::String(s), true) => {
            // One per line, as typed in a single box.
            let lines: Vec<Value> = s.lines().map(|l| Value::String(l.trim().into())).collect();
            tidy(path, f, &Value::Array(lines), errors)
        }
        _ => {
            errors.push(FieldError::new(
                path,
                "type",
                if f.list {
                    format!("{} takes a list of text.", f.label)
                } else {
                    format!("{} takes text.", f.label)
                },
            ));
            None
        }
    }
}

/// Saves a translation revision: the posted words over the latest translation.
pub async fn save(
    db: &PgPool,
    actor: &Actor,
    item_id: Uuid,
    lang: &str,
    input: SaveInput,
) -> Result<TranslationView> {
    save_with(db, actor, item_id, lang, input, SaveExtra::default()).await
}

async fn save_with(
    db: &PgPool,
    actor: &Actor,
    item_id: Uuid,
    lang: &str,
    input: SaveInput,
    extra: SaveExtra,
) -> Result<TranslationView> {
    actor.require(crate::auth::permissions::CONTENT_EDIT)?;
    let mut tx = db.begin().await?;
    let item = items::lock(&mut tx, item_id).await?;
    if item.trashed_at.is_some() {
        return Err(Problem::conflict(
            "trashed",
            "This item is in the trash. Restore it before translating it.",
        ));
    }
    let o = original(&mut tx, item).await?;
    let l = target(&o.langs, lang)?.clone();
    if !o.settings.type_translated(&o.ct.machine_name) {
        return Err(not_translated(&o));
    }
    let t = lock_row(&mut tx, item_id, lang).await?;
    match (&t, input.base_revision_id) {
        (Some(t), Some(base)) if base != t.latest_revision_id => {
            return Err(stale());
        }
        (Some(_), None) if input.new => return Err(stale()),
        (None, Some(_)) => return Err(stale()),
        _ => {}
    }
    let next = match &t {
        Some(t) => t.status().after_save().ok_or_else(|| {
            Problem::conflict(
                "archived",
                "This translation is archived. Unarchive it before editing.",
            )
        })?,
        None => Status::Draft,
    };
    let prev = match &t {
        Some(t) => Some(revision_by_id(&mut tx, t.latest_revision_id).await?),
        None => None,
    };
    let parts = parts(
        &o.ct,
        &o.sts,
        &o.settings,
        &o.values,
        &o.sections,
        prev.as_ref(),
    );

    // Start from what is translated now (only parts and fields still translated), then lay the
    // posted words over it.
    let mut values = Map::new();
    let mut sections = Map::new();
    for p in &parts {
        for f in &p.fields {
            if is_blank(&f.translated) {
                continue;
            }
            match p.section_id {
                None => {
                    values.insert(f.name.clone(), f.translated.clone());
                }
                Some(id) => {
                    sections
                        .entry(id.to_string())
                        .or_insert_with(|| Value::Object(Map::new()))
                        .as_object_mut()
                        .map(|m| m.insert(f.name.clone(), f.translated.clone()));
                }
            }
        }
    }
    let mut errors = Vec::new();
    let part_of = |key: &str| parts.iter().find(|p| p.key == key);
    for (name, v) in &input.values {
        let path = format!("values.{name}");
        let Some(f) = part_of(&format!("field:{name}")).and_then(|p| p.fields.first()) else {
            errors.push(FieldError::new(
                &path,
                "not_translated",
                format!("{name} is not a translated field of this page (or it is empty in the original)."),
            ));
            continue;
        };
        match tidy(&path, f, v, &mut errors) {
            Some(v) => values.insert(name.clone(), v),
            None => values.remove(name),
        };
    }
    for (sid, fields) in &input.sections {
        let Some(p) = part_of(&format!("section:{sid}")) else {
            errors.push(FieldError::new(
                format!("sections.{sid}"),
                "unknown_section",
                "This section is not on the page, or has nothing to translate.",
            ));
            continue;
        };
        let Some(fields) = fields.as_object() else {
            errors.push(FieldError::new(
                format!("sections.{sid}"),
                "type",
                "Send the section's translated fields as an object.",
            ));
            continue;
        };
        for (name, v) in fields {
            let path = format!("sections.{sid}.{name}");
            let Some(f) = p.fields.iter().find(|f| &f.name == name) else {
                errors.push(FieldError::new(
                    &path,
                    "not_translated",
                    format!("{name} is not a translated field of this section."),
                ));
                continue;
            };
            let entry = sections
                .entry(sid.clone())
                .or_insert_with(|| Value::Object(Map::new()));
            if let Some(m) = entry.as_object_mut() {
                match tidy(&path, f, v, &mut errors) {
                    Some(v) => m.insert(name.clone(), v),
                    None => m.remove(name),
                };
            }
        }
    }
    Problem::from_errors(errors)?;
    sections.retain(|_, v| v.as_object().is_some_and(|m| !m.is_empty()));

    // Sources: a part whose words changed in this save was translated from the original as it
    // is now; the others keep theirs.
    let prev_source = prev
        .as_ref()
        .and_then(|p| p.source.as_object().cloned())
        .unwrap_or_default();
    let mut source = Map::new();
    let mut changed_any = prev.is_none();
    for p in &parts {
        let now: Vec<Value> = p
            .fields
            .iter()
            .map(|f| match p.section_id {
                None => values.get(&f.name).cloned().unwrap_or(Value::Null),
                Some(id) => sections
                    .get(&id.to_string())
                    .and_then(|s| s.get(&f.name))
                    .cloned()
                    .unwrap_or(Value::Null),
            })
            .collect();
        let before: Vec<Value> = p
            .fields
            .iter()
            .map(|f| {
                if is_blank(&f.translated) {
                    Value::Null
                } else {
                    f.translated.clone()
                }
            })
            .collect();
        if now.iter().all(is_blank) {
            if !before.iter().all(is_blank) {
                changed_any = true;
            }
            continue;
        }
        let forced = extra.sources.iter().find(|(k, _)| *k == p.key);
        let fp = if let Some((_, fp)) = forced {
            changed_any = true;
            fp.clone()
        } else if now != before {
            changed_any = true;
            p.fingerprint.clone()
        } else {
            prev_source
                .get(&p.key)
                .and_then(Value::as_str)
                .unwrap_or(&p.fingerprint)
                .to_owned()
        };
        source.insert(p.key.clone(), Value::String(fp));
    }
    if !changed_any && input.message.trim().is_empty() {
        // Nothing to save: keep the revision count honest.
        let v = view(&mut tx, item_id, lang).await?;
        tx.commit().await?;
        return Ok(v);
    }
    let title = values
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let number = t.as_ref().map_or(0, |t| t.revision_count) + 1;
    let rev_id = Uuid::now_v7();
    crate::timing::db(
        sqlx::query(
            "INSERT INTO content_translation_revision (id, item_id, lang, number, title, field_values,
                    sections, source_revision_id, source, author_id, credited_ids, message)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
        )
        .bind(rev_id)
        .bind(item_id)
        .bind(lang)
        .bind(number)
        .bind(&title)
        .bind(Value::Object(values))
        .bind(Value::Object(sections))
        .bind(o.revision_id)
        .bind(Value::Object(source))
        .bind(actor.id)
        .bind(&extra.credited)
        .bind(input.message.trim())
        .execute(&mut *tx),
    )
    .await?;
    crate::timing::db(
        sqlx::query(
            "INSERT INTO content_translation (item_id, lang, site_id, status, title, latest_revision_id,
                    revision_count, created_by, updated_by)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $8)
             ON CONFLICT (item_id, lang) DO UPDATE SET status = excluded.status,
                title = excluded.title, latest_revision_id = excluded.latest_revision_id,
                revision_count = excluded.revision_count, updated_by = excluded.updated_by,
                updated_at = now()",
        )
        .bind(item_id)
        .bind(lang)
        .bind(o.item.site_id)
        .bind(next.as_str())
        .bind(&title)
        .bind(rev_id)
        .bind(number)
        .bind(actor.id)
        .execute(&mut *tx),
    )
    .await?;
    crate::timing::db(
        sqlx::query("DELETE FROM translation_request WHERE item_id = $1 AND lang = $2")
            .bind(item_id)
            .bind(lang)
            .execute(&mut *tx),
    )
    .await?;
    audit::record(
        &mut tx,
        actor.id,
        "translation.save",
        "content_item",
        item_id,
        t.as_ref()
            .map(|t| json!({"lang": lang, "status": t.status, "revision": t.revision_count})),
        Some(json!({"lang": lang, "language": l.name, "status": next.as_str(), "revision": number, "credited": extra.credited})),
    )
    .await?;
    let v = view(&mut tx, item_id, lang).await?;
    tx.commit().await?;
    Ok(v)
}

fn stale() -> Problem {
    Problem::conflict(
        "stale",
        "Someone saved a newer translation since you started. Reload to see it.",
    )
}

// ---------------------------------------------------------------------------------------------
// Workflow

/// Moves a translation through its item's workflow. Called by `items::transition` (the one
/// gate) when the transition names a language, with the item locked and the move's
/// permission not yet checked.
pub(crate) async fn apply_transition(
    conn: &mut PgConnection,
    actor: &Actor,
    item: &ItemRow,
    lang: &str,
    input: &TransitionInput,
) -> Result<Purge> {
    let Some(t) = lock_row(conn, item.id, lang).await? else {
        return Err(Problem::not_found("Translation"));
    };
    let mut pos = workflows::position(conn, &item.type_name, t.status(), t.state_id).await?;
    if matches!(input.action, Some(Action::Schedule)) {
        return Err(Problem::conflict(
            "transition_not_allowed",
            "Translations are published when you publish them. To publish on a date, schedule the original page.",
        ));
    }
    pos.moves.retain(|m| m.status != Status::Scheduled);
    let m = pos.pick(input.action, input.to)?;
    workflows::check_move(conn, actor, &m).await?;
    let mut published = t.published_revision_id;
    let mut published_at = t.published_at;
    let mut visible = false;
    match m.action {
        Some(Action::Publish) => {
            published = Some(t.latest_revision_id);
            published_at = Some(Utc::now());
            visible = true;
        }
        Some(Action::Unpublish | Action::Archive) => {
            visible = published.is_some();
            published = None;
        }
        _ => {}
    }
    crate::timing::db(
        sqlx::query(
            "UPDATE content_translation SET status = $3, state_id = $4, published_revision_id = $5,
                    published_at = $6, updated_by = $7, updated_at = now()
              WHERE item_id = $1 AND lang = $2",
        )
        .bind(item.id)
        .bind(lang)
        .bind(m.status.as_str())
        .bind(m.to)
        .bind(published)
        .bind(published_at)
        .bind(actor.id)
        .execute(&mut *conn),
    )
    .await?;
    let mut after = json!({"lang": lang, "status": m.status.as_str(), "state": m.to_name});
    if !input.message.is_empty() {
        after["message"] = json!(input.message);
    }
    audit::record(
        conn,
        actor.id,
        &format!("translation.{}", m.action.map_or("move", |a| a.as_str())),
        "content_item",
        item.id,
        Some(json!({"lang": lang, "status": t.status})),
        Some(after),
    )
    .await?;
    if visible && item.published_revision_id.is_some() {
        // Every language's page of this item lists the others (hreflang, the switcher).
        render::item_changed(conn, item.site_id, item.id, &item.type_name).await
    } else {
        Ok(Purge::default())
    }
}

/// A translation's move, through `items::transition`; answers with the translation.
pub async fn transition(
    db: &PgPool,
    actor: &Actor,
    item_id: Uuid,
    lang: &str,
    mut input: TransitionInput,
) -> Result<(TranslationView, Purge)> {
    input.lang = Some(lang.to_owned());
    let (_, purge) = items::transition(db, actor, item_id, input).await?;
    let mut c = db.acquire().await?;
    Ok((view(&mut c, item_id, lang).await?, purge))
}

// ---------------------------------------------------------------------------------------------
// Suggestions and requests

#[derive(Debug, Deserialize)]
pub struct SuggestInput {
    /// `field:<name>` or `section:<uuid>`, from the translation's `parts`.
    pub part: String,
    /// The part's translated fields: `{"title": "…"}` or `{"steps": ["…", "…"]}`.
    pub values: Map<String, Value>,
    #[serde(default)]
    pub note: String,
}

/// Suggests a translation of one part. A person accepts or dismisses it in C13.
pub async fn suggest(
    db: &PgPool,
    actor: &Actor,
    item_id: Uuid,
    lang: &str,
    input: SuggestInput,
) -> Result<TSuggestion> {
    actor.require(crate::auth::permissions::CONTENT_EDIT)?;
    let mut tx = db.begin().await?;
    let item = item_row(&mut tx, item_id).await?;
    if item.trashed_at.is_some() {
        return Err(Problem::conflict("trashed", "This item is in the trash."));
    }
    let o = original(&mut tx, item).await?;
    target(&o.langs, lang)?;
    if !o.settings.type_translated(&o.ct.machine_name) {
        return Err(not_translated(&o));
    }
    let parts = parts(&o.ct, &o.sts, &o.settings, &o.values, &o.sections, None);
    let Some(p) = parts.iter().find(|p| p.key == input.part) else {
        return Err(Problem::validation(vec![FieldError::new(
            "part",
            "unknown_part",
            "There is no such part to translate. The translation's parts list them.",
        )]));
    };
    let mut errors = Vec::new();
    let mut proposed = Map::new();
    for (name, v) in &input.values {
        let Some(f) = p.fields.iter().find(|f| &f.name == name) else {
            errors.push(FieldError::new(
                format!("values.{name}"),
                "not_translated",
                format!("{name} is not a translated field of this part."),
            ));
            continue;
        };
        if let Some(v) = tidy(&format!("values.{name}"), f, v, &mut errors) {
            proposed.insert(name.clone(), v);
        }
    }
    if proposed.is_empty() && errors.is_empty() {
        errors.push(FieldError::new(
            "values",
            "required",
            "Send the translated words.",
        ));
    }
    Problem::from_errors(errors)?;
    let id = Uuid::now_v7();
    let s = crate::timing::db(
        sqlx::query_as::<_, TSuggestion>(&format!(
            "INSERT INTO translation_suggestion (id, item_id, lang, site_id, unit, proposed_values,
                    source_revision_id, note, suggested_by)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) RETURNING {SUGGESTION_COLUMNS}"
        ))
        .bind(id)
        .bind(item_id)
        .bind(lang)
        .bind(o.item.site_id)
        .bind(&p.key)
        .bind(Value::Object(proposed))
        .bind(o.revision_id)
        .bind(input.note.trim())
        .bind(actor.id)
        .fetch_one(&mut *tx),
    )
    .await?;
    crate::timing::db(
        sqlx::query("DELETE FROM translation_request WHERE item_id = $1 AND lang = $2")
            .bind(item_id)
            .bind(lang)
            .execute(&mut *tx),
    )
    .await?;
    audit::record(
        &mut tx,
        actor.id,
        "translation.suggest",
        "content_item",
        item_id,
        None,
        Some(json!({"lang": lang, "part": p.key, "suggestion": id})),
    )
    .await?;
    tx.commit().await?;
    Ok(s)
}

async fn suggestion(conn: &mut PgConnection, id: Uuid) -> Result<TSuggestion> {
    crate::timing::db(
        sqlx::query_as::<_, TSuggestion>(&format!(
            "SELECT {SUGGESTION_COLUMNS} FROM translation_suggestion
              WHERE id = $1 AND site_id = COALESCE($2::uuid, site_only())"
        ))
        .bind(id)
        .bind(crate::sites::current())
        .fetch_optional(conn),
    )
    .await?
    .ok_or_else(|| Problem::not_found("Suggestion"))
}

/// Accepts a suggestion: a new translation revision with it, crediting the suggester.
pub async fn accept(db: &PgPool, actor: &Actor, id: Uuid) -> Result<TranslationView> {
    actor.require(crate::auth::permissions::CONTENT_EDIT)?;
    let s = {
        let mut c = db.acquire().await?;
        suggestion(&mut c, id).await?
    };
    if s.status != "pending" {
        return Err(Problem::conflict(
            "decided",
            "Someone already decided on this suggestion.",
        ));
    }
    // The part as it was in the original the suggestion was made from.
    let fp = {
        let mut c = db.acquire().await?;
        let item = item_row(&mut c, s.item_id).await?;
        let rev: (Value, Value) = crate::timing::db(
            sqlx::query_as("SELECT field_values, sections FROM content_revision WHERE id = $1")
                .bind(s.source_revision_id)
                .fetch_one(&mut *c),
        )
        .await?;
        let mut o = original(&mut c, item).await?;
        o.values = serde_json::from_value(rev.0)?;
        o.sections = serde_json::from_value(rev.1)?;
        let then = parts(&o.ct, &o.sts, &o.settings, &o.values, &o.sections, None);
        then.into_iter()
            .find(|p| p.key == s.unit)
            .map(|p| p.fingerprint)
            .unwrap_or_default()
    };
    let mut input = SaveInput {
        message: "Accepted a suggested translation".into(),
        ..Default::default()
    };
    match s.unit.split_once(':') {
        Some(("field", _)) => {
            if let Some(m) = s.proposed_values.as_object() {
                input.values = m.clone();
            }
        }
        Some(("section", sid)) => {
            input
                .sections
                .insert(sid.to_owned(), s.proposed_values.clone());
        }
        _ => return Err(Problem::bad_request("Unknown part")),
    }
    let v = save_with(
        db,
        actor,
        s.item_id,
        &s.lang,
        input,
        SaveExtra {
            credited: vec![s.suggested_by],
            sources: vec![(s.unit.clone(), fp)],
        },
    )
    .await?;
    let mut c = db.acquire().await?;
    crate::timing::db(
        sqlx::query(
            "UPDATE translation_suggestion SET status = 'accepted', decided_by = $2, decided_at = now()
              WHERE id = $1 AND status = 'pending'",
        )
        .bind(id)
        .bind(actor.id)
        .execute(&mut *c),
    )
    .await?;
    audit::record(
        &mut c,
        actor.id,
        "translation.suggestion.accept",
        "content_item",
        s.item_id,
        None,
        Some(json!({"lang": s.lang, "part": s.unit, "suggestion": id})),
    )
    .await?;
    drop(v);
    view(&mut c, s.item_id, &s.lang).await
}

/// Turns a suggestion down.
pub async fn dismiss(db: &PgPool, actor: &Actor, id: Uuid, reason: &str) -> Result<TSuggestion> {
    actor.require(crate::auth::permissions::CONTENT_EDIT)?;
    let mut c = db.acquire().await?;
    let s = suggestion(&mut c, id).await?;
    if s.status != "pending" {
        return Err(Problem::conflict(
            "decided",
            "Someone already decided on this suggestion.",
        ));
    }
    let reason = if reason.trim().is_empty() {
        "Not used"
    } else {
        reason.trim()
    };
    crate::timing::db(
        sqlx::query(
            "UPDATE translation_suggestion SET status = 'dismissed', decided_by = $2,
                    decided_at = now(), dismiss_reason = $3 WHERE id = $1",
        )
        .bind(id)
        .bind(actor.id)
        .bind(reason)
        .execute(&mut *c),
    )
    .await?;
    audit::record(
        &mut c,
        actor.id,
        "translation.suggestion.dismiss",
        "content_item",
        s.item_id,
        None,
        Some(json!({"lang": s.lang, "part": s.unit, "suggestion": id, "reason": reason})),
    )
    .await?;
    suggestion(&mut c, id).await
}

/// "Suggest a translation": asks agents for one. They find it with [`requests`].
pub async fn request(db: &PgPool, actor: &Actor, item_id: Uuid, lang: &str) -> Result<()> {
    actor.require(crate::auth::permissions::CONTENT_EDIT)?;
    let mut c = db.acquire().await?;
    let item = item_row(&mut c, item_id).await?;
    let o = original(&mut c, item).await?;
    target(&o.langs, lang)?;
    if !o.settings.type_translated(&o.ct.machine_name) {
        return Err(not_translated(&o));
    }
    crate::timing::db(
        sqlx::query(
            "INSERT INTO translation_request (item_id, lang, site_id, requested_by) VALUES ($1, $2, $3, $4)
             ON CONFLICT (item_id, lang) DO UPDATE SET requested_by = excluded.requested_by,
                requested_at = now()",
        )
        .bind(item_id)
        .bind(lang)
        .bind(o.item.site_id)
        .bind(actor.id)
        .execute(&mut *c),
    )
    .await?;
    audit::record(
        &mut c,
        actor.id,
        "translation.request",
        "content_item",
        item_id,
        None,
        Some(json!({"lang": lang})),
    )
    .await?;
    Ok(())
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct RequestRow {
    pub item_id: Uuid,
    pub lang: String,
    pub title: String,
    pub path: String,
    pub requested_by: Uuid,
    pub requested_at: DateTime<Utc>,
}

/// Open requests for a translation, oldest first (`content.view`).
pub async fn requests(conn: &mut PgConnection, actor: &Actor) -> Result<Vec<RequestRow>> {
    actor.require(crate::auth::permissions::CONTENT_VIEW)?;
    let site = items::current_site(conn).await?;
    Ok(crate::timing::db(
        sqlx::query_as::<_, RequestRow>(
            "SELECT r.item_id, r.lang, i.title, i.path, r.requested_by, r.requested_at
               FROM translation_request r JOIN content_item i ON i.id = r.item_id
              WHERE r.site_id = $1 AND i.trashed_at IS NULL
              ORDER BY r.requested_at LIMIT 200",
        )
        .bind(site)
        .fetch_all(conn),
    )
    .await?)
}

/// For an agent that may only suggest: a translation save becomes one suggestion per part it
/// changes. `None` when the call is not a plain translation save.
pub async fn suggest_instead(
    db: &PgPool,
    actor: &Actor,
    item_id: Uuid,
    lang: &str,
    args: &Map<String, Value>,
) -> Result<Option<Vec<TSuggestion>>> {
    let mut by_part: Vec<(String, Map<String, Value>)> = Vec::new();
    if let Some(Value::Object(vals)) = args.get("values") {
        for (k, v) in vals {
            let mut m = Map::new();
            m.insert(k.clone(), v.clone());
            by_part.push((format!("field:{k}"), m));
        }
    }
    if let Some(Value::Object(secs)) = args.get("sections") {
        for (sid, v) in secs {
            let Some(m) = v.as_object() else {
                return Ok(None);
            };
            by_part.push((format!("section:{sid}"), m.clone()));
        }
    }
    if by_part.is_empty() {
        return Ok(None);
    }
    let note = args
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let mut out = Vec::new();
    for (part, values) in by_part {
        out.push(
            suggest(
                db,
                actor,
                item_id,
                lang,
                SuggestInput {
                    part,
                    values,
                    note: note.clone(),
                },
            )
            .await?,
        );
    }
    Ok(Some(out))
}

// ---------------------------------------------------------------------------------------------
// For visitors

/// The languages (other than the default) this item has a published translation in.
pub async fn live_languages(conn: &mut PgConnection, item_id: Uuid) -> Result<Vec<String>> {
    Ok(crate::timing::db(
        sqlx::query_scalar(
            "SELECT lang FROM content_translation
              WHERE item_id = $1 AND published_revision_id IS NOT NULL ORDER BY lang",
        )
        .bind(item_id)
        .fetch_all(conn),
    )
    .await?)
}

/// The published translation's words: (item fields, section fields by id).
pub async fn live_words(
    conn: &mut PgConnection,
    item_id: Uuid,
    lang: &str,
) -> Result<Option<(Uuid, Map<String, Value>, Map<String, Value>)>> {
    let row: Option<(Uuid, Value, Value)> = crate::timing::db(
        sqlx::query_as(
            "SELECT r.id, r.field_values, r.sections FROM content_translation t
               JOIN content_translation_revision r ON r.id = t.published_revision_id
              WHERE t.item_id = $1 AND t.lang = $2",
        )
        .bind(item_id)
        .bind(lang)
        .fetch_optional(conn),
    )
    .await?;
    Ok(row.map(|(id, v, s)| {
        (
            id,
            v.as_object().cloned().unwrap_or_default(),
            s.as_object().cloned().unwrap_or_default(),
        )
    }))
}

fn lay_over(orig: &mut Value, tr: &Value) {
    match (orig, tr) {
        (Value::Array(o), Value::Array(t)) => {
            for (i, v) in t.iter().enumerate() {
                if let Some(slot) = o.get_mut(i)
                    && !is_blank(v)
                {
                    *slot = v.clone();
                }
            }
        }
        (o, t) if !is_blank(t) && !o.is_array() => *o = t.clone(),
        _ => {}
    }
}

/// Lays translated words over the original's: only fields still translated, and only words
/// that are there (the rest stay the original's).
pub fn merge(
    ct: &ContentType,
    sts: &HashMap<String, SectionType>,
    settings: &Settings,
    values: &mut Map<String, Value>,
    sections: &mut [Section],
    t_values: &Map<String, Value>,
    t_sections: &Map<String, Value>,
) {
    for f in &ct.fields {
        if !settings.field_translated(&ct.machine_name, None, f) {
            continue;
        }
        if let (Some(o), Some(t)) = (values.get_mut(&f.name), t_values.get(&f.name)) {
            lay_over(o, t);
        }
    }
    for s in sections.iter_mut() {
        let Some(st) = sts.get(&s.section_type) else {
            continue;
        };
        let Some(tr) = t_sections.get(&s.id.to_string()).and_then(Value::as_object) else {
            continue;
        };
        for f in &st.fields {
            if !settings.field_translated(&ct.machine_name, Some(&st.machine_name), f) {
                continue;
            }
            if let (Some(o), Some(t)) = (s.values.get_mut(&f.name), tr.get(&f.name)) {
                lay_over(o, t);
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// T02

/// Per language, how many pages have a translation: (code, count).
pub async fn counts(conn: &mut PgConnection, site_id: Uuid) -> Result<HashMap<String, i64>> {
    // All translations, less those of items in the trash (few, by the trash index).
    let rows: Vec<(String, i64)> = crate::timing::db(
        sqlx::query_as(
            "SELECT lang, sum(n)::bigint FROM (
                 SELECT lang, count(*) AS n FROM content_translation WHERE site_id = $1 GROUP BY lang
                 UNION ALL
                 SELECT t.lang, -count(*) FROM content_item i
                   JOIN content_translation t ON t.item_id = i.id
                  WHERE i.site_id = $1 AND i.trashed_at IS NOT NULL GROUP BY t.lang
             ) x GROUP BY lang",
        )
        .bind(site_id)
        .fetch_all(conn),
    )
    .await?;
    Ok(rows.into_iter().collect())
}

/// Pages that can be translated: not in the trash, of a translated type.
pub async fn translatable_pages(
    conn: &mut PgConnection,
    site_id: Uuid,
    off_types: &[String],
) -> Result<i64> {
    // The list's own counter (kept by triggers), less the types not translated.
    let all: i64 = crate::timing::db(
        sqlx::query_scalar(
            "SELECT coalesce((SELECT n FROM content_status_count WHERE site_id = $1 AND bucket = 'all'), 0)",
        )
        .bind(site_id)
        .fetch_one(&mut *conn),
    )
    .await?;
    if off_types.is_empty() {
        return Ok(all);
    }
    let off: i64 = crate::timing::db(
        sqlx::query_scalar(
            "SELECT count(*) FROM content_item
              WHERE site_id = $1 AND trashed_at IS NULL AND type = ANY($2)",
        )
        .bind(site_id)
        .bind(off_types)
        .fetch_one(conn),
    )
    .await?;
    Ok(all - off)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layered_words_keep_the_original_where_there_is_no_translation() {
        let mut o = json!(["a", "b", "c"]);
        lay_over(&mut o, &json!(["A", "", "C"]));
        assert_eq!(o, json!(["A", "b", "C"]));
        let mut o = json!("Hello");
        lay_over(&mut o, &json!(""));
        assert_eq!(o, json!("Hello"));
        lay_over(&mut o, &json!("Hola"));
        assert_eq!(o, json!("Hola"));
    }

    #[test]
    fn lines_count_list_items() {
        assert_eq!(
            lines(&json!(["a", "b", "c", "d"]), &json!(["x", "y", "z"])),
            (4, 3)
        );
        assert_eq!(lines(&json!("a"), &Value::Null), (1, 0));
        assert_eq!(lines(&json!(""), &json!("x")), (0, 0));
    }

    #[test]
    fn state_words() {
        let s = PartState::Started {
            done: 3,
            total: 4,
            noun: "steps".into(),
        };
        assert_eq!(s.label(), "Started, 3 of 4 steps");
        assert_eq!(s.kind(), "in-review");
        assert_eq!(PartState::NotStarted.kind(), "draft");
    }
}
