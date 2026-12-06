//! Configuration sync (T09): the site's configuration as a folder of TOML files, compared,
//! exported and imported.
//!
//! # What is configuration
//!
//! One file per thing, `<kind>/<key>.toml`, in [`KINDS`] order:
//!
//! | Folder | One file per | Key |
//! |---|---|---|
//! | `settings/` | settings page (secrets and run state left out), plus `site` (name, time zone) | page |
//! | `text_formats/` | text format (`basic_html`) | name |
//! | `languages/` | site language | code |
//! | `image_sizes/`, `image_crops/` | image size, named crop | name |
//! | `roles/` | role and its permissions | slug |
//! | `workflows/` | workflow with its states and moves (roles by slug) | name, as `a_b` |
//! | `section_types/`, `content_types/` | type and its fields (content types name their workflow and allowed sections) | machine name |
//! | `taxonomies/` | vocabulary (not its terms) | machine name |
//! | `menus/` | menu and its links (pages by address) | machine name |
//! | `listings/`, `forms/` | listing, form definition (not answers) | machine name |
//!
//! Things refer to each other by name, never by id, so files move between sites. Values are
//! written with sorted keys and no nulls, so the same configuration always makes the same
//! bytes (and the same `.tar.gz`).
//!
//! # Secrets
//!
//! Never exported: any settings field whose name says secret, password, token or key, and the
//! things that hold secrets live in their own tables (single sign-on providers, agent tokens,
//! form secrets, environment tokens) and are not configuration here. Importing keeps the
//! site's own values for those fields.
//!
//! # Compare, export, import
//!
//! - [`snapshot`]: the configuration here. [`read_dir`] / [`read_files`]: the files.
//! - [`diff`] compares them, using the configuration as of the last export or import
//!   (`config_sync_base`) to say which side changed.
//! - [`export_dir`] writes every file (and removes files for things that are gone);
//!   [`archive`] makes the `.tar.gz`.
//! - [`apply`] makes the site match the files, in one transaction: everything, or only what
//!   changed in the files. A removal that would lose content (a content type still in use, a
//!   role people hold) refuses the whole import.
pub mod api;
pub mod content;
pub mod tar;

use serde_json::{Map, Value, json};
use sqlx::{PgConnection, PgPool};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// `kind/key` → value.
pub type Snapshot = BTreeMap<String, Value>;

/// Every kind of configuration, in the order an import applies them: (folder, what one is).
pub const KINDS: &[(&str, &str)] = &[
    ("settings", "Settings"),
    ("text_formats", "Text format"),
    ("languages", "Language"),
    ("image_sizes", "Image size"),
    ("image_crops", "Image crop"),
    ("roles", "Role"),
    ("workflows", "Workflow"),
    ("section_types", "Section type"),
    ("content_types", "Content type"),
    ("taxonomies", "Taxonomy"),
    ("menus", "Menu"),
    ("listings", "Listing"),
    ("forms", "Form"),
];

/// Settings keys that are not settings pages people change (their own kind, or run state).
const NOT_SETTINGS: &[&str] = &["text_formats"];

/// The folder files live in: `BASELINE_CONFIG_DIR`, default `./config`.
pub fn config_dir() -> PathBuf {
    std::env::var("BASELINE_CONFIG_DIR")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("config"))
}

/// A field that holds a secret, by its name.
pub fn is_secret(field: &str) -> bool {
    let f = field.to_ascii_lowercase();
    [
        "secret",
        "password",
        "token",
        "api_key",
        "access_key",
        "private_key",
        "credential",
    ]
    .iter()
    .any(|w| f.contains(w))
}

/// A field that records what happened (last test, last purge), not what was chosen.
fn is_run_state(field: &str) -> bool {
    field.starts_with("last_") || field.ends_with("_24h")
}

/// A settings value without its secrets and run state.
pub fn scrub(v: &Value) -> Value {
    match v {
        Value::Object(o) => Value::Object(
            o.iter()
                .filter(|(k, _)| !is_secret(k) && !is_run_state(k))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Without nulls (TOML has none; a missing value reads as the default).
pub fn normalise(v: Value) -> Value {
    match v {
        Value::Object(o) => Value::Object(
            o.into_iter()
                .filter(|(_, v)| !v.is_null())
                .map(|(k, v)| (k, normalise(v)))
                .collect(),
        ),
        Value::Array(a) => Value::Array(
            a.into_iter()
                .filter(|v| !v.is_null())
                .map(normalise)
                .collect(),
        ),
        other => other,
    }
}

const SNAPSHOT_SQL: &str = r#"
WITH s AS (SELECT id, name, time_zone FROM site ORDER BY created_at, id LIMIT 1)
SELECT 'settings/' || key, value FROM site_setting WHERE key <> ALL($1)
UNION ALL
SELECT 'settings/site', jsonb_build_object('name', name, 'time_zone', time_zone) FROM s
UNION ALL
SELECT 'languages/' || l.code, jsonb_build_object('name', l.name, 'native_name', l.native_name,
       'is_default', l.is_default, 'live', l.live, 'fallback', to_jsonb(l.fallback), 'position', l.position)
  FROM site_language l JOIN s ON s.id = l.site_id
UNION ALL
SELECT 'image_sizes/' || name, jsonb_build_object('width', width) FROM media_image_size
UNION ALL
SELECT 'image_crops/' || name, jsonb_build_object('label', label, 'width', width, 'height', height,
       'ratio_label', ratio_label, 'position', position) FROM media_crop_style
UNION ALL
SELECT 'roles/' || slug, jsonb_build_object('name', name, 'description', description,
       'permissions', (SELECT coalesce(jsonb_agg(p ORDER BY p), '[]') FROM unnest(permissions) p))
  FROM role
UNION ALL
SELECT 'workflows/' || coalesce(nullif(trim(both '_' from lower(regexp_replace(w.name, '[^A-Za-z0-9]+', '_', 'g'))), ''), 'workflow'),
       jsonb_build_object('name', w.name, 'built_in', w.built_in,
       'states', (SELECT coalesce(jsonb_agg(jsonb_build_object('name', st.name, 'shape', st.shape,
                         'position', st.position) ORDER BY st.position, st.name), '[]')
                    FROM workflow_state st WHERE st.workflow_id = w.id),
       'transitions', (SELECT coalesce(jsonb_agg(jsonb_build_object('name', t.name, 'from', fs.name,
                         'to', ts.name, 'agents', t.agents, 'position', t.position,
                         'roles', CASE WHEN t.roles IS NULL THEN NULL ELSE
                             (SELECT coalesce(jsonb_agg(r.slug ORDER BY r.slug), '[]') FROM role r WHERE r.id = ANY (t.roles)) END)
                         ORDER BY t.position, fs.name, ts.name), '[]')
                    FROM workflow_transition t
                    JOIN workflow_state fs ON fs.id = t.from_state
                    JOIN workflow_state ts ON ts.id = t.to_state
                   WHERE t.workflow_id = w.id))
  FROM workflow w
UNION ALL
SELECT 'section_types/' || machine_name, jsonb_build_object('label', label, 'description', description,
       'icon', icon, 'fields', fields, 'allowed_everywhere', allowed_everywhere, 'built_in', built_in)
  FROM section_type
UNION ALL
SELECT 'content_types/' || ct.machine_name, jsonb_build_object('label', ct.label, 'description', ct.description,
       'icon', ct.icon, 'fields', ct.fields, 'default_sections', ct.default_sections, 'url_pattern', ct.url_pattern,
       'workflow', (SELECT w.name FROM workflow w WHERE w.id = ct.workflow_id),
       'sections', (SELECT coalesce(jsonb_agg(x.section_type ORDER BY x.section_type), '[]')
                      FROM content_type_section_type x WHERE x.content_type = ct.machine_name))
  FROM content_type ct
UNION ALL
SELECT 'taxonomies/' || v.machine_name, jsonb_build_object('label', v.label, 'description', v.description)
  FROM vocabulary v JOIN s ON s.id = v.site_id
UNION ALL
SELECT 'menus/' || m.machine_name, jsonb_build_object('label', m.label, 'description', m.description,
       'links', (SELECT coalesce(jsonb_agg(jsonb_build_object('label', l.label, 'url', l.url, 'weight', l.weight,
                         'page', (SELECT c.path FROM content_item c WHERE c.id = l.item_id),
                         'children', (SELECT coalesce(jsonb_agg(jsonb_build_object('label', k.label, 'url', k.url,
                                        'weight', k.weight, 'page', (SELECT c.path FROM content_item c WHERE c.id = k.item_id))
                                        ORDER BY k.weight, k.label), '[]')
                                        FROM menu_link k WHERE k.parent_id = l.id))
                         ORDER BY l.weight, l.label), '[]')
                  FROM menu_link l WHERE l.menu_id = m.id AND l.parent_id IS NULL))
  FROM menu m JOIN s ON s.id = m.site_id
UNION ALL
SELECT 'listings/' || li.machine_name, jsonb_build_object('label', li.label, 'content_type', li.content_type,
       'filters', li.filters, 'sort', li.sort, 'per_page', li.per_page, 'fields', li.fields)
  FROM listing li JOIN s ON s.id = li.site_id
UNION ALL
SELECT 'forms/' || f.machine_name, jsonb_build_object('label', f.label, 'status', f.status,
       'questions', f.questions, 'confirmation', f.confirmation, 'submit_label', f.submit_label,
       'email_to', to_jsonb(f.email_to), 'store', f.store, 'keep_days', f.keep_days, 'spam_check', f.spam_check)
  FROM form f JOIN s ON s.id = f.site_id
"#;

/// The configuration here, now.
pub async fn snapshot(conn: &mut PgConnection) -> sqlx::Result<Snapshot> {
    let not: Vec<String> = NOT_SETTINGS.iter().map(|s| s.to_string()).collect();
    let rows: Vec<(String, Value)> = crate::timing::db(
        sqlx::query_as(SNAPSHOT_SQL)
            .bind(&not)
            .fetch_all(&mut *conn),
    )
    .await?;
    let mut out = Snapshot::new();
    for (path, v) in rows {
        let v = if path.starts_with("settings/") {
            scrub(&v)
        } else {
            v
        };
        out.insert(path, normalise(v));
    }
    let formats: crate::admin::settings::store::Formats =
        crate::admin::settings::store::get(&mut *conn).await;
    out.insert(
        "text_formats/basic_html".into(),
        normalise(serde_json::to_value(formats).unwrap_or(Value::Null)),
    );
    Ok(out)
}

/// A kind/key path is safe to use as a file name.
fn valid_path(path: &str) -> bool {
    let Some((kind, key)) = path.split_once('/') else {
        return false;
    };
    KINDS.iter().any(|(k, _)| *k == kind)
        && !key.is_empty()
        && key.len() <= 64
        && key
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_' || c == b'-')
}

/// The TOML text of one value.
pub fn to_toml(v: &Value) -> anyhow::Result<String> {
    Ok(toml::to_string(v)?)
}

/// Every file of a snapshot: `kind/key.toml` → its text.
pub fn files_of(snap: &Snapshot) -> anyhow::Result<BTreeMap<String, String>> {
    snap.iter()
        .map(|(p, v)| Ok((format!("{p}.toml"), to_toml(v)?)))
        .collect()
}

/// Reads files (`kind/key.toml` → text) into a snapshot. Unknown folders and names are refused.
pub fn read_files(files: &BTreeMap<String, String>) -> anyhow::Result<Snapshot> {
    let mut out = Snapshot::new();
    for (name, text) in files {
        let path = name
            .strip_suffix(".toml")
            .filter(|p| valid_path(p))
            .ok_or_else(|| anyhow::anyhow!("{name} is not a configuration file"))?;
        let v: Value =
            toml::from_str(text).map_err(|e| anyhow::anyhow!("{name} is not valid TOML: {e}"))?;
        out.insert(path.to_owned(), normalise(v));
    }
    Ok(out)
}

/// Reads the folder. `None` when there is no folder yet.
pub fn read_dir(dir: &Path) -> anyhow::Result<Option<Snapshot>> {
    if !dir.is_dir() {
        return Ok(None);
    }
    let mut files = BTreeMap::new();
    for (kind, _) in KINDS {
        let d = dir.join(kind);
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in entries {
            let e = e?;
            let name = e.file_name().to_string_lossy().into_owned();
            if !name.ends_with(".toml") || name.starts_with('.') {
                continue;
            }
            files.insert(format!("{kind}/{name}"), std::fs::read_to_string(e.path())?);
        }
    }
    Ok(Some(read_files(&files)?))
}

/// Writes every file of `snap` under `dir`, and removes `.toml` files for things that are gone.
pub fn export_dir(snap: &Snapshot, dir: &Path) -> anyhow::Result<usize> {
    let files = files_of(snap)?;
    for (kind, _) in KINDS {
        let d = dir.join(kind);
        std::fs::create_dir_all(&d)?;
        for e in std::fs::read_dir(&d)? {
            let e = e?;
            let name = e.file_name().to_string_lossy().into_owned();
            if name.ends_with(".toml") && !files.contains_key(&format!("{kind}/{name}")) {
                std::fs::remove_file(e.path())?;
            }
        }
    }
    for (name, text) in &files {
        let path = dir.join(name);
        if std::fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
            std::fs::write(&path, text)?;
        }
    }
    Ok(files.len())
}

/// The snapshot as a `.tar.gz` of `config/<kind>/<key>.toml`.
pub fn archive(snap: &Snapshot) -> anyhow::Result<Vec<u8>> {
    let mut w = tar::Writer::new(Vec::new());
    for (name, text) in files_of(snap)? {
        w.add(&format!("config/{name}"), text.as_bytes())?;
    }
    Ok(w.finish()?)
}

/// Reads a `.tar.gz` made by [`archive`] (or any archive of `<kind>/<key>.toml` files, in a
/// top folder or not).
pub fn unarchive(bytes: &[u8]) -> anyhow::Result<Snapshot> {
    let mut r = tar::Reader::new(bytes);
    let mut files = BTreeMap::new();
    while let Some((name, size)) = r.next_entry()? {
        anyhow::ensure!(size < 4 << 20, "{name} is too big for a configuration file");
        let name = name.trim_start_matches("./");
        let name = name.strip_prefix("config/").unwrap_or(name);
        if name.ends_with(".toml") {
            files.insert(name.to_owned(), String::from_utf8(r.read_all()?)?);
        }
    }
    read_files(&files)
}

// ---- Compare ---------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Change {
    Added,
    Changed,
    Removed,
}

/// Where the change was made since the last export or import.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    /// On this site; export would write it.
    Here,
    /// In the files; import would bring it.
    Files,
    /// Both changed differently.
    Both,
}

/// One value that differs.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Field {
    /// `cache.ttl_secs`
    pub path: String,
    pub files: String,
    pub here: String,
}

/// One thing that differs between the site and the files.
#[derive(Clone, Debug, serde::Serialize)]
pub struct Diff {
    /// `settings/cache`
    pub path: String,
    /// "Speed and cache: page cache time"
    pub label: String,
    pub change: Change,
    pub side: Side,
    pub fields: Vec<Field>,
}

impl Diff {
    pub fn side_words(&self) -> &'static str {
        match self.side {
            Side::Here => "Here, not in files",
            Side::Files => "In files, not here",
            Side::Both => "Changed here and in files",
        }
    }
}

fn humanise(s: &str) -> String {
    let w = s.replace(['_', '-'], " ");
    let mut c = w.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => w,
    }
}

fn settings_page(key: &str) -> String {
    match key {
        "basics" => "Site basics".into(),
        "site" => "Site basics".into(),
        "search" => "Search".into(),
        "cache" => "Speed and cache".into(),
        "email" => "Email".into(),
        "mcp" => "MCP and API".into(),
        "privacy" => "Privacy and retention".into(),
        "sign_in" => "Single sign-on".into(),
        "translation" => "Languages".into(),
        "backups" => "Backups and environments".into(),
        other => humanise(other),
    }
}

fn field_words(f: &str) -> String {
    match f {
        "ttl_secs" => "page cache time".into(),
        "name" => "site name".into(),
        other => humanise(other).to_lowercase(),
    }
}

/// "Image size: Share image", "Speed and cache: page cache time".
fn label_of(path: &str, v: Option<&Value>, fields: &[Field]) -> String {
    let (kind, key) = path.split_once('/').unwrap_or((path, ""));
    if kind == "settings" {
        let page = settings_page(key);
        let changed: BTreeSet<&str> = fields
            .iter()
            .filter_map(|f| f.path.split('.').nth(1))
            .collect();
        return match changed.iter().next() {
            Some(f) if changed.len() == 1 => format!("{page}: {}", field_words(f)),
            _ => page,
        };
    }
    if kind == "text_formats" && key == "basic_html" {
        return "Text format: Basic HTML".into();
    }
    let what = KINDS
        .iter()
        .find(|(k, _)| *k == kind)
        .map_or("Configuration", |(_, l)| *l);
    let name = v
        .and_then(|v| v.get("label").or_else(|| v.get("name")))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| humanise(key));
    format!("{what}: {name}")
}

fn shown(v: Option<&Value>) -> String {
    match v {
        None => "(none)".into(),
        Some(Value::String(s)) => s.clone(),
        Some(v) => {
            let s = v.to_string();
            if s.chars().count() > 120 {
                format!("{}…", s.chars().take(120).collect::<String>())
            } else {
                s
            }
        }
    }
}

fn leaves(prefix: &str, v: Option<&Value>, out: &mut BTreeMap<String, Option<Value>>) {
    match v {
        Some(Value::Object(o)) if !o.is_empty() => {
            for (k, x) in o {
                leaves(&format!("{prefix}.{k}"), Some(x), out);
            }
        }
        other => {
            out.insert(prefix.to_owned(), other.cloned());
        }
    }
}

/// The values that differ, by dotted path under the item's key.
pub fn fields(path: &str, files: Option<&Value>, here: Option<&Value>) -> Vec<Field> {
    let key = path.split_once('/').map_or(path, |(_, k)| k);
    let (mut a, mut b) = (BTreeMap::new(), BTreeMap::new());
    leaves(key, files, &mut a);
    leaves(key, here, &mut b);
    let names: BTreeSet<&String> = a.keys().chain(b.keys()).collect();
    names
        .into_iter()
        .filter_map(|n| {
            let f = a.get(n).cloned().flatten();
            let h = b.get(n).cloned().flatten();
            (f != h).then(|| Field {
                path: n.clone(),
                files: shown(f.as_ref()),
                here: shown(h.as_ref()),
            })
        })
        .collect()
}

/// What differs between the site (`here`) and the files, given the configuration as of the last
/// export or import (`base`; empty when there was none). In [`KINDS`] order.
pub fn diff(here: &Snapshot, files: &Snapshot, base: &Snapshot) -> Vec<Diff> {
    let paths: BTreeSet<&String> = here.keys().chain(files.keys()).collect();
    let mut out: Vec<Diff> = paths
        .into_iter()
        .filter_map(|p| {
            let (h, f, b) = (here.get(p), files.get(p), base.get(p));
            if h == f {
                return None;
            }
            let side = match (h != b, f != b) {
                (true, false) => Side::Here,
                (false, true) => Side::Files,
                _ => Side::Both,
            };
            let (from, to) = match side {
                Side::Here => (b, h),
                Side::Files => (b, f),
                Side::Both => (f, h),
            };
            let change = match (from, to) {
                (None, Some(_)) => Change::Added,
                (Some(_), None) => Change::Removed,
                _ if side == Side::Both && (h.is_none() || f.is_none()) => Change::Added,
                _ => Change::Changed,
            };
            let fs = fields(p, f, h);
            Some(Diff {
                path: p.clone(),
                label: label_of(p, h.or(f), &fs),
                change,
                side,
                fields: fs,
            })
        })
        .collect();
    let rank = |p: &str| {
        let kind = p.split('/').next().unwrap_or("");
        KINDS.iter().position(|(k, _)| *k == kind).unwrap_or(99)
    };
    out.sort_by(|a, b| rank(&a.path).cmp(&rank(&b.path)).then(a.path.cmp(&b.path)));
    out
}

/// The configuration as of the last export or import.
pub async fn base(db: &PgPool) -> sqlx::Result<Snapshot> {
    let rows: Vec<(String, Value)> =
        crate::timing::db(sqlx::query_as("SELECT path, value FROM config_sync_base").fetch_all(db))
            .await?;
    Ok(rows.into_iter().collect())
}

/// Remembers `snap` as the last export or import.
pub async fn set_base(conn: &mut PgConnection, snap: &Snapshot) -> sqlx::Result<()> {
    sqlx::query("DELETE FROM config_sync_base")
        .execute(&mut *conn)
        .await?;
    let paths: Vec<&String> = snap.keys().collect();
    let values: Vec<&Value> = snap.values().collect();
    sqlx::query(
        "INSERT INTO config_sync_base (path, value) SELECT * FROM unnest($1::text[], $2::jsonb[])",
    )
    .bind(paths)
    .bind(values)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

// ---- Apply -----------------------------------------------------------------------------------

/// What an import did.
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct Applied {
    pub added: Vec<String>,
    pub changed: Vec<String>,
    pub removed: Vec<String>,
    /// Things kept as they were, and why (a menu link to a page this site does not have).
    pub notes: Vec<String>,
}

impl Applied {
    pub fn count(&self) -> usize {
        self.added.len() + self.changed.len() + self.removed.len()
    }
}

/// Which differences an import brings in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// Make the site match the files.
    All,
    /// Only what changed in the files since the last export or import (T09's Import button),
    /// keeping changes made here.
    FileChanges,
}

/// A reason the import was refused. Nothing was changed.
#[derive(Debug)]
pub struct Refused(pub String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

fn refused(msg: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(Refused(msg.into()))
}

/// Makes the site's configuration match `files` (all of it, or only [`Scope::FileChanges`]), in
/// one transaction, then refreshes what is kept in memory and empties the page store.
/// Remembers `files` as the last import. `by` is recorded as who changed things.
pub async fn apply(
    db: &PgPool,
    files: &Snapshot,
    scope: Scope,
    by: Uuid,
) -> anyhow::Result<Applied> {
    let mut tx = db.begin().await?;
    let here = snapshot(&mut tx).await?;
    let base_snap = if scope == Scope::FileChanges {
        base(db).await?
    } else {
        Snapshot::new()
    };
    let changes: Vec<Diff> = diff(&here, files, &base_snap)
        .into_iter()
        .filter(|d| scope == Scope::All || d.side != Side::Here)
        .collect();
    let site: Uuid = sqlx::query_scalar("SELECT id FROM site ORDER BY created_at, id LIMIT 1")
        .fetch_one(&mut *tx)
        .await?;
    let mut out = Applied::default();
    // Additions and changes in dependency order, then removals in reverse.
    for d in &changes {
        if let Some(v) = files.get(&d.path) {
            let existed = here.contains_key(&d.path);
            put(&mut tx, site, &d.path, v, by, &mut out.notes).await?;
            if existed {
                out.changed.push(d.path.clone());
            } else {
                out.added.push(d.path.clone());
            }
        }
    }
    for d in changes.iter().rev() {
        if !files.contains_key(&d.path) {
            remove(&mut tx, site, &d.path).await?;
            out.removed.push(d.path.clone());
        }
    }
    // The files are now the last import. A change kept here (FileChanges) had the files equal to
    // the last export or import, so it still shows as a change here.
    let new_base = files.clone();
    set_base(&mut tx, &new_base).await?;
    tx.commit().await?;
    after_change(db).await;
    Ok(out)
}

/// After an import: settings kept in memory, every stored page, the search index.
pub async fn after_change(db: &PgPool) {
    crate::admin::settings::runtime::refresh(db).await;
    if let Ok(rows) =
        sqlx::query_as::<_, (Uuid, String)>("DELETE FROM rendered_page RETURNING site_id, path")
            .fetch_all(db)
            .await
    {
        crate::content::render::Purge(
            rows.into_iter()
                .map(|(site_id, path)| crate::content::render::PurgeTarget { site_id, path })
                .collect(),
        )
        .send();
    }
    let _ = crate::jobs::enqueue(
        db,
        crate::jobs::Job::new(crate::search::SYNC_JOB, json!({})).dedupe(crate::search::SYNC_JOB),
    )
    .await;
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}
fn i(v: &Value, k: &str, d: i64) -> i64 {
    v.get(k).and_then(Value::as_i64).unwrap_or(d)
}
fn b(v: &Value, k: &str, d: bool) -> bool {
    v.get(k).and_then(Value::as_bool).unwrap_or(d)
}
fn arr(v: &Value, k: &str) -> Value {
    v.get(k)
        .cloned()
        .filter(Value::is_array)
        .unwrap_or(json!([]))
}
fn strings(v: &Value, k: &str) -> Vec<String> {
    v.get(k)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}
fn opt_s(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).map(str::to_owned)
}

async fn put(
    tx: &mut PgConnection,
    site: Uuid,
    path: &str,
    v: &Value,
    by: Uuid,
    notes: &mut Vec<String>,
) -> anyhow::Result<()> {
    let (kind, key) = path
        .split_once('/')
        .ok_or_else(|| refused(format!("{path} is not a configuration path")))?;
    match kind {
        "settings" if key == "site" => {
            sqlx::query("UPDATE site SET name = coalesce(nullif($2, ''), name), time_zone = coalesce(nullif($3, ''), time_zone) WHERE id = $1")
                .bind(site)
                .bind(s(v, "name"))
                .bind(s(v, "time_zone"))
                .execute(&mut *tx)
                .await?;
        }
        "settings" => {
            let current: Option<Value> =
                sqlx::query_scalar("SELECT value FROM site_setting WHERE key = $1")
                    .bind(key)
                    .fetch_optional(&mut *tx)
                    .await?;
            let mut value: Map<String, Value> = v.as_object().cloned().unwrap_or_default();
            // Secrets and run state are never in files: keep the site's own.
            if let Some(Value::Object(cur)) = current {
                for (k, x) in cur {
                    if is_secret(&k) || is_run_state(&k) {
                        value.insert(k, x);
                    }
                }
            }
            sqlx::query(
                "INSERT INTO site_setting (key, value, updated_by) VALUES ($1, $2, $3)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value,
                    updated_by = excluded.updated_by, updated_at = now()",
            )
            .bind(key)
            .bind(Value::Object(value))
            .bind(by)
            .execute(&mut *tx)
            .await?;
        }
        "text_formats" => {
            let f: crate::admin::settings::store::Formats =
                serde_json::from_value(v.clone()).map_err(|e| refused(format!("{path}: {e}")))?;
            crate::admin::settings::store::put(&mut *tx, &f, by).await?;
        }
        "languages" => {
            if b(v, "is_default", false) {
                sqlx::query("UPDATE site_language SET is_default = false WHERE site_id = $1 AND code <> $2 AND is_default")
                    .bind(site)
                    .bind(key)
                    .execute(&mut *tx)
                    .await?;
            }
            sqlx::query(
                "INSERT INTO site_language (site_id, code, name, native_name, is_default, live, fallback, position)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
                 ON CONFLICT (site_id, code) DO UPDATE SET name = excluded.name,
                    native_name = excluded.native_name, is_default = excluded.is_default,
                    live = excluded.live, fallback = excluded.fallback,
                    position = excluded.position, updated_at = now()",
            )
            .bind(site)
            .bind(key)
            .bind(s(v, "name"))
            .bind(s(v, "native_name"))
            .bind(b(v, "is_default", false))
            .bind(b(v, "live", false) || b(v, "is_default", false))
            .bind(strings(v, "fallback"))
            .bind(i(v, "position", 0) as i32)
            .execute(&mut *tx)
            .await?;
        }
        "image_sizes" => {
            sqlx::query(
                "INSERT INTO media_image_size (name, width) VALUES ($1, $2)
                 ON CONFLICT (name) DO UPDATE SET width = excluded.width",
            )
            .bind(key)
            .bind(i(v, "width", 0) as i32)
            .execute(&mut *tx)
            .await?;
        }
        "image_crops" => {
            sqlx::query(
                "INSERT INTO media_crop_style (name, label, width, height, ratio_label, position)
                 VALUES ($1, $2, $3, $4, $5, $6)
                 ON CONFLICT (name) DO UPDATE SET label = excluded.label, width = excluded.width,
                    height = excluded.height, ratio_label = excluded.ratio_label,
                    position = excluded.position",
            )
            .bind(key)
            .bind(s(v, "label"))
            .bind(i(v, "width", 0) as i32)
            .bind(i(v, "height", 0) as i32)
            .bind(s(v, "ratio_label"))
            .bind(i(v, "position", 0) as i32)
            .execute(&mut *tx)
            .await?;
        }
        "roles" => {
            let mut perms = strings(v, "permissions");
            perms.sort();
            perms.dedup();
            sqlx::query(
                "INSERT INTO role (id, slug, name, description, permissions) VALUES ($1, $2, $3, $4, $5)
                 ON CONFLICT (slug) DO UPDATE SET name = excluded.name,
                    description = excluded.description, permissions = excluded.permissions,
                    updated_at = now()",
            )
            .bind(Uuid::now_v7())
            .bind(key)
            .bind(s(v, "name"))
            .bind(s(v, "description"))
            .bind(perms)
            .execute(&mut *tx)
            .await?;
        }
        "workflows" => put_workflow(tx, v).await?,
        "section_types" => {
            sqlx::query(
                "INSERT INTO section_type (machine_name, label, description, icon, fields, allowed_everywhere, built_in)
                 VALUES ($1, $2, $3, coalesce(nullif($4, ''), 'square'), $5, $6, $7)
                 ON CONFLICT (machine_name) DO UPDATE SET label = excluded.label,
                    description = excluded.description, icon = excluded.icon, fields = excluded.fields,
                    allowed_everywhere = excluded.allowed_everywhere, built_in = excluded.built_in,
                    updated_at = now()",
            )
            .bind(key)
            .bind(s(v, "label"))
            .bind(s(v, "description"))
            .bind(s(v, "icon"))
            .bind(arr(v, "fields"))
            .bind(b(v, "allowed_everywhere", false))
            .bind(b(v, "built_in", false))
            .execute(&mut *tx)
            .await?;
        }
        "content_types" => {
            let wf: Option<Uuid> = match opt_s(v, "workflow") {
                Some(name) => Some(
                    sqlx::query_scalar("SELECT id FROM workflow WHERE name = $1")
                        .bind(&name)
                        .fetch_optional(&mut *tx)
                        .await?
                        .ok_or_else(|| {
                            refused(format!(
                                "{path} uses the workflow “{name}”, which is not here or in the files."
                            ))
                        })?,
                ),
                None => None,
            };
            sqlx::query(
                "INSERT INTO content_type (machine_name, label, description, icon, fields, default_sections, url_pattern, workflow_id)
                 VALUES ($1, $2, $3, coalesce(nullif($4, ''), 'file-text'), $5, $6, $7,
                         coalesce($8, (SELECT id FROM workflow WHERE built_in)))
                 ON CONFLICT (machine_name) DO UPDATE SET label = excluded.label,
                    description = excluded.description, icon = excluded.icon, fields = excluded.fields,
                    default_sections = excluded.default_sections, url_pattern = excluded.url_pattern,
                    workflow_id = excluded.workflow_id, updated_at = now()",
            )
            .bind(key)
            .bind(s(v, "label"))
            .bind(s(v, "description"))
            .bind(s(v, "icon"))
            .bind(arr(v, "fields"))
            .bind(arr(v, "default_sections"))
            .bind(opt_s(v, "url_pattern"))
            .bind(wf)
            .execute(&mut *tx)
            .await?;
            sqlx::query("DELETE FROM content_type_section_type WHERE content_type = $1")
                .bind(key)
                .execute(&mut *tx)
                .await?;
            for st in strings(v, "sections") {
                let ok = sqlx::query(
                    "INSERT INTO content_type_section_type (content_type, section_type)
                     SELECT $1, machine_name FROM section_type WHERE machine_name = $2",
                )
                .bind(key)
                .bind(&st)
                .execute(&mut *tx)
                .await?
                .rows_affected();
                if ok == 0 {
                    return Err(refused(format!(
                        "{path} allows the section type “{st}”, which is not here or in the files."
                    )));
                }
            }
        }
        "taxonomies" => {
            sqlx::query(
                "INSERT INTO vocabulary (id, site_id, machine_name, label, description) VALUES ($1, $2, $3, $4, $5)
                 ON CONFLICT (site_id, machine_name) DO UPDATE SET label = excluded.label,
                    description = excluded.description, updated_at = now()",
            )
            .bind(Uuid::now_v7())
            .bind(site)
            .bind(key)
            .bind(s(v, "label"))
            .bind(s(v, "description"))
            .execute(&mut *tx)
            .await?;
        }
        "menus" => put_menu(tx, site, key, v, by, notes).await?,
        "listings" => {
            sqlx::query(
                "INSERT INTO listing (id, site_id, machine_name, label, content_type, filters, sort, per_page, fields, updated_by)
                 VALUES ($1, $2, $3, $4, $5, $6, coalesce(nullif($7, ''), 'newest'), $8, $9, $10)
                 ON CONFLICT (site_id, machine_name) DO UPDATE SET label = excluded.label,
                    content_type = excluded.content_type, filters = excluded.filters, sort = excluded.sort,
                    per_page = excluded.per_page, fields = excluded.fields,
                    updated_by = excluded.updated_by, updated_at = now()",
            )
            .bind(Uuid::now_v7())
            .bind(site)
            .bind(key)
            .bind(s(v, "label"))
            .bind(opt_s(v, "content_type"))
            .bind(v.get("filters").cloned().filter(Value::is_object).unwrap_or(json!({})))
            .bind(s(v, "sort"))
            .bind(i(v, "per_page", 10) as i32)
            .bind(v.get("fields").cloned().filter(Value::is_array).unwrap_or(json!(["title"])))
            .bind(by)
            .execute(&mut *tx)
            .await?;
        }
        "forms" => {
            sqlx::query(
                "INSERT INTO form (id, site_id, machine_name, label, status, questions, confirmation,
                                   submit_label, email_to, store, keep_days, spam_check, updated_by)
                 VALUES ($1, $2, $3, $4, coalesce(nullif($5, ''), 'draft'), $6, $7, coalesce(nullif($8, ''), 'Send'), $9, $10, $11, $12, $13)
                 ON CONFLICT (site_id, machine_name) DO UPDATE SET label = excluded.label,
                    status = excluded.status, questions = excluded.questions,
                    confirmation = excluded.confirmation, submit_label = excluded.submit_label,
                    email_to = excluded.email_to, store = excluded.store, keep_days = excluded.keep_days,
                    spam_check = excluded.spam_check, updated_by = excluded.updated_by, updated_at = now()",
            )
            .bind(Uuid::now_v7())
            .bind(site)
            .bind(key)
            .bind(s(v, "label"))
            .bind(s(v, "status"))
            .bind(arr(v, "questions"))
            .bind(s(v, "confirmation"))
            .bind(s(v, "submit_label"))
            .bind(strings(v, "email_to"))
            .bind(b(v, "store", true))
            .bind(v.get("keep_days").and_then(Value::as_i64).map(|d| d as i32))
            .bind(b(v, "spam_check", true))
            .bind(by)
            .execute(&mut *tx)
            .await?;
        }
        _ => return Err(refused(format!("{path} is not a kind of configuration"))),
    }
    Ok(())
}

async fn put_workflow(tx: &mut PgConnection, v: &Value) -> anyhow::Result<()> {
    let name = s(v, "name");
    let built_in = b(v, "built_in", false);
    let id: Uuid = match sqlx::query_scalar::<_, Uuid>(
        "SELECT id FROM workflow WHERE name = $1 OR ($2 AND built_in) ORDER BY (name = $1) DESC LIMIT 1",
    )
    .bind(name)
    .bind(built_in)
    .fetch_optional(&mut *tx)
    .await?
    {
        Some(id) => {
            sqlx::query("UPDATE workflow SET name = $2, updated_at = now() WHERE id = $1")
                .bind(id)
                .bind(name)
                .execute(&mut *tx)
                .await?;
            id
        }
        None => {
            let id = Uuid::now_v7();
            sqlx::query("INSERT INTO workflow (id, name) VALUES ($1, $2)")
                .bind(id)
                .bind(name)
                .execute(&mut *tx)
                .await?;
            id
        }
    };
    let states: Vec<Value> = arr(v, "states").as_array().cloned().unwrap_or_default();
    let names: Vec<String> = states.iter().map(|x| s(x, "name").to_owned()).collect();
    // Items in a state that goes fall back to the first state of their shape.
    sqlx::query("DELETE FROM workflow_state WHERE workflow_id = $1 AND name <> ALL ($2)")
        .bind(id)
        .bind(&names)
        .execute(&mut *tx)
        .await?;
    for st in &states {
        sqlx::query(
            "INSERT INTO workflow_state (id, workflow_id, name, shape, position) VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (workflow_id, name) DO UPDATE SET shape = excluded.shape, position = excluded.position",
        )
        .bind(Uuid::now_v7())
        .bind(id)
        .bind(s(st, "name"))
        .bind(s(st, "shape"))
        .bind(i(st, "position", 0) as i32)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query("DELETE FROM workflow_transition WHERE workflow_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    for t in arr(v, "transitions")
        .as_array()
        .cloned()
        .unwrap_or_default()
    {
        let roles: Option<Vec<String>> = t.get("roles").map(|_| strings(&t, "roles"));
        sqlx::query(
            "INSERT INTO workflow_transition (id, workflow_id, name, from_state, to_state, roles, agents, position)
             SELECT $1, $2, $3, f.id, t.id,
                    CASE WHEN $4::text[] IS NULL THEN NULL
                         ELSE coalesce((SELECT array_agg(r.id ORDER BY r.slug) FROM role r WHERE r.slug = ANY ($4)), '{}') END,
                    $5, $6
               FROM workflow_state f, workflow_state t
              WHERE f.workflow_id = $2 AND f.name = $7 AND t.workflow_id = $2 AND t.name = $8",
        )
        .bind(Uuid::now_v7())
        .bind(id)
        .bind(s(&t, "name"))
        .bind(roles)
        .bind(b(&t, "agents", true))
        .bind(i(&t, "position", 0) as i32)
        .bind(s(&t, "from"))
        .bind(s(&t, "to"))
        .execute(&mut *tx)
        .await?;
    }
    Ok(())
}

async fn put_menu(
    tx: &mut PgConnection,
    site: Uuid,
    key: &str,
    v: &Value,
    by: Uuid,
    notes: &mut Vec<String>,
) -> anyhow::Result<()> {
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO menu (id, site_id, machine_name, label, description, updated_by) VALUES ($1, $2, $3, $4, $5, $6)
         ON CONFLICT (site_id, machine_name) DO UPDATE SET label = excluded.label,
            description = excluded.description, updated_by = excluded.updated_by, updated_at = now()
         RETURNING id",
    )
    .bind(Uuid::now_v7())
    .bind(site)
    .bind(key)
    .bind(s(v, "label"))
    .bind(s(v, "description"))
    .bind(by)
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM menu_link WHERE menu_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    for top in arr(v, "links").as_array().cloned().unwrap_or_default() {
        let Some(parent) = put_link(tx, site, id, None, &top, key, notes).await? else {
            continue;
        };
        for child in arr(&top, "children")
            .as_array()
            .cloned()
            .unwrap_or_default()
        {
            put_link(tx, site, id, Some(parent), &child, key, notes).await?;
        }
    }
    Ok(())
}

async fn put_link(
    tx: &mut PgConnection,
    site: Uuid,
    menu: Uuid,
    parent: Option<Uuid>,
    l: &Value,
    key: &str,
    notes: &mut Vec<String>,
) -> anyhow::Result<Option<Uuid>> {
    let item: Option<Uuid> = match opt_s(l, "page") {
        Some(path) => {
            let found: Option<Uuid> = sqlx::query_scalar(
                "SELECT id FROM content_item WHERE site_id = $1 AND path = $2 AND trashed_at IS NULL",
            )
            .bind(site)
            .bind(&path)
            .fetch_optional(&mut *tx)
            .await?;
            if found.is_none() {
                notes.push(format!(
                    "Menu {key}: left out “{}”, which links to {path}, a page this site does not have.",
                    s(l, "label")
                ));
                return Ok(None);
            }
            found
        }
        None => None,
    };
    let url = if item.is_none() {
        Some(opt_s(l, "url").unwrap_or_else(|| "/".into()))
    } else {
        None
    };
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO menu_link (id, menu_id, parent_id, label, item_id, url, weight) VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(id)
    .bind(menu)
    .bind(parent)
    .bind(s(l, "label"))
    .bind(item)
    .bind(url)
    .bind(i(l, "weight", 0) as i32)
    .execute(&mut *tx)
    .await?;
    Ok(Some(id))
}

async fn remove(tx: &mut PgConnection, site: Uuid, path: &str) -> anyhow::Result<()> {
    let (kind, key) = path.split_once('/').unwrap_or((path, ""));
    let in_use = |what: &str| {
        refused(format!(
            "The files remove {path}, but {what}. Nothing was imported."
        ))
    };
    let count = |sql: &'static str| sqlx::query_scalar::<_, i64>(sql).bind(key).bind(site);
    match kind {
        "settings" if key == "site" => {}
        "settings" => {
            sqlx::query("DELETE FROM site_setting WHERE key = $1")
                .bind(key)
                .execute(&mut *tx)
                .await?;
        }
        "text_formats" => {
            sqlx::query("DELETE FROM site_setting WHERE key = 'text_formats'")
                .execute(&mut *tx)
                .await?;
        }
        "languages" => {
            let n: i64 = count(
                "SELECT (SELECT count(*) FROM content_translation WHERE lang = $1 AND site_id = $2)
                      + (SELECT count(*) FROM site_language WHERE code = $1 AND site_id = $2 AND is_default)",
            )
            .fetch_one(&mut *tx)
            .await?;
            if n > 0 {
                return Err(in_use("it is the default language or has translations"));
            }
            sqlx::query("DELETE FROM site_language WHERE site_id = $1 AND code = $2")
                .bind(site)
                .bind(key)
                .execute(&mut *tx)
                .await?;
        }
        "image_sizes" => {
            sqlx::query("DELETE FROM media_image_size WHERE name = $1")
                .bind(key)
                .execute(&mut *tx)
                .await?;
        }
        "image_crops" => {
            sqlx::query("DELETE FROM media_crop_style WHERE name = $1")
                .bind(key)
                .execute(&mut *tx)
                .await?;
        }
        "roles" => {
            let n: i64 = count(
                "SELECT count(*) FROM principal_role pr JOIN role r ON r.id = pr.role_id
                  WHERE r.slug = $1 AND $2::uuid IS NOT NULL",
            )
            .fetch_one(&mut *tx)
            .await?;
            if n > 0 || key == "administrator" {
                return Err(in_use("people or agents still have that role"));
            }
            sqlx::query("DELETE FROM role WHERE slug = $1")
                .bind(key)
                .execute(&mut *tx)
                .await?;
        }
        "workflows" => {
            let n: i64 = count(
                "SELECT count(*) FROM content_type ct JOIN workflow w ON w.id = ct.workflow_id
                  WHERE (w.built_in OR coalesce(nullif(trim(both '_' from lower(regexp_replace(w.name, '[^A-Za-z0-9]+', '_', 'g'))), ''), 'workflow') = $1)
                    AND $2::uuid IS NOT NULL",
            )
            .fetch_one(&mut *tx)
            .await?;
            if n > 0 {
                return Err(in_use("content types still use that workflow"));
            }
            sqlx::query(
                "DELETE FROM workflow WHERE NOT built_in
                   AND coalesce(nullif(trim(both '_' from lower(regexp_replace(name, '[^A-Za-z0-9]+', '_', 'g'))), ''), 'workflow') = $1",
            )
            .bind(key)
            .execute(&mut *tx)
            .await?;
        }
        "section_types" => {
            sqlx::query("DELETE FROM section_type WHERE machine_name = $1 AND NOT built_in")
                .bind(key)
                .execute(&mut *tx)
                .await?;
        }
        "content_types" => {
            let n: i64 =
                count("SELECT count(*) FROM content_item WHERE type = $1 AND site_id = $2")
                    .fetch_one(&mut *tx)
                    .await?;
            if n > 0 {
                return Err(in_use("the site has content of that type"));
            }
            sqlx::query("DELETE FROM content_type WHERE machine_name = $1")
                .bind(key)
                .execute(&mut *tx)
                .await?;
        }
        "taxonomies" => {
            let n: i64 = count(
                "SELECT count(*) FROM term t JOIN vocabulary v ON v.id = t.vocabulary_id
                  WHERE v.machine_name = $1 AND v.site_id = $2",
            )
            .fetch_one(&mut *tx)
            .await?;
            if n > 0 {
                return Err(in_use("that taxonomy still has terms"));
            }
            sqlx::query("DELETE FROM vocabulary WHERE machine_name = $1 AND site_id = $2")
                .bind(key)
                .bind(site)
                .execute(&mut *tx)
                .await?;
        }
        "menus" | "listings" => {
            let table = if kind == "menus" { "menu" } else { "listing" };
            sqlx::query(&format!(
                "DELETE FROM {table} WHERE machine_name = $1 AND site_id = $2"
            ))
            .bind(key)
            .bind(site)
            .execute(&mut *tx)
            .await?;
        }
        "forms" => {
            let n: i64 = count(
                "SELECT count(*) FROM form_submission s JOIN form f ON f.id = s.form_id
                  WHERE f.machine_name = $1 AND f.site_id = $2",
            )
            .fetch_one(&mut *tx)
            .await?;
            if n > 0 {
                return Err(in_use("that form has answers"));
            }
            sqlx::query("DELETE FROM form WHERE machine_name = $1 AND site_id = $2")
                .bind(key)
                .bind(site)
                .execute(&mut *tx)
                .await?;
        }
        _ => return Err(refused(format!("{path} is not a kind of configuration"))),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(pairs: &[(&str, Value)]) -> Snapshot {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect()
    }

    #[test]
    fn secrets_and_run_state_are_scrubbed() {
        let v = json!({"sender_address": "a@b.org", "smtp_password": "x", "api_token": "y",
                       "last_test_at": "2026-01-01", "purges_24h": [], "ttl_secs": 900});
        assert_eq!(
            scrub(&v),
            json!({"sender_address": "a@b.org", "ttl_secs": 900})
        );
    }

    #[test]
    fn toml_round_trips_without_nulls() {
        let v = normalise(json!({"b": 1, "a": "x", "n": null,
            "list": [{"name": "Draft", "roles": null}], "o": {"z": true, "y": [1, 2]}}));
        let t = to_toml(&v).unwrap();
        assert!(!t.contains("null"));
        let mut files = BTreeMap::new();
        files.insert("settings/x.toml".to_owned(), t.clone());
        assert_eq!(read_files(&files).unwrap()["settings/x"], v);
        assert_eq!(to_toml(&v).unwrap(), t, "same value, same text");
    }

    #[test]
    fn bad_file_names_are_refused() {
        let mut files = BTreeMap::new();
        files.insert("../etc/passwd.toml".to_owned(), String::new());
        assert!(read_files(&files).is_err());
        let mut files = BTreeMap::new();
        files.insert("nonsense/x.toml".to_owned(), String::new());
        assert!(read_files(&files).is_err());
    }

    #[test]
    fn diff_says_which_side_changed() {
        let base = snap(&[
            ("settings/cache", json!({"ttl_secs": 3600})),
            ("text_formats/basic_html", json!({"bold": true})),
            ("settings/email", json!({"sender_address": "a@x.org"})),
        ]);
        let here = snap(&[
            ("settings/cache", json!({"ttl_secs": 900})),
            ("image_sizes/share", json!({"width": 1200})),
            ("settings/email", json!({"sender_address": "a@x.org"})),
        ]);
        let files = snap(&[
            ("settings/cache", json!({"ttl_secs": 3600})),
            ("text_formats/basic_html", json!({"bold": true})),
            ("settings/email", json!({"sender_address": "b@x.org"})),
        ]);
        let d = diff(&here, &files, &base);
        let by = |p: &str| d.iter().find(|x| x.path == p).unwrap();
        let cache = by("settings/cache");
        assert_eq!((cache.change, cache.side), (Change::Changed, Side::Here));
        assert_eq!(cache.label, "Speed and cache: page cache time");
        assert_eq!(
            cache.fields,
            vec![Field {
                path: "cache.ttl_secs".into(),
                files: "3600".into(),
                here: "900".into()
            }]
        );
        let size = by("image_sizes/share");
        assert_eq!((size.change, size.side), (Change::Added, Side::Here));
        assert_eq!(size.label, "Image size: Share");
        let fmt = by("text_formats/basic_html");
        assert_eq!((fmt.change, fmt.side), (Change::Removed, Side::Here));
        assert_eq!(fmt.label, "Text format: Basic HTML");
        let email = by("settings/email");
        assert_eq!((email.change, email.side), (Change::Changed, Side::Files));
        assert_eq!(email.side_words(), "In files, not here");
        // Settings first, in KINDS order.
        assert!(d[0].path.starts_with("settings/"));
    }

    #[test]
    fn archive_is_deterministic_and_reads_back() {
        let s = snap(&[
            (
                "roles/editor",
                json!({"name": "Editor", "permissions": ["a", "b"]}),
            ),
            ("image_sizes/thumb", json!({"width": 320})),
        ]);
        let a = archive(&s).unwrap();
        assert_eq!(a, archive(&s).unwrap());
        assert_eq!(unarchive(&a).unwrap(), s);
    }

    #[test]
    fn export_writes_and_prunes_the_folder() {
        let dir = std::env::temp_dir().join(format!("bl-config-{}", Uuid::now_v7().simple()));
        let s = snap(&[
            ("roles/editor", json!({"name": "Editor"})),
            ("image_sizes/thumb", json!({"width": 320})),
        ]);
        assert_eq!(export_dir(&s, &dir).unwrap(), 2);
        assert_eq!(read_dir(&dir).unwrap().unwrap(), s);
        let fewer = snap(&[("roles/editor", json!({"name": "Editor"}))]);
        export_dir(&fewer, &dir).unwrap();
        assert!(!dir.join("image_sizes/thumb.toml").exists());
        assert_eq!(read_dir(&dir).unwrap().unwrap(), fewer);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(read_dir(&dir).unwrap().is_none());
    }
}
