//! What a visitor's request needs from extensions, in both editions: the request-path flag,
//! stored fragments, field groups and the SQL that adds extension section types. Nothing here
//! runs extension code. Re-exported from `extensions` (and, in the public edition, its read-only
//! stand-in `extensions/public.rs`).
use crate::content::error::Result as CResult;
use crate::timing;
use serde_json::{Map, Value};
use sqlx::PgConnection;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use uuid::Uuid;

/// For a content type `c`: not one of a removed extension's, held for 30 days (hidden from
/// Structure, listings and the New content picker).
pub const NOT_HELD_TYPE: &str = "NOT EXISTS (SELECT 1 FROM extension x WHERE x.site_id = c.site_id
    AND x.name = c.extension AND x.removed_at IS NOT NULL)";

/// The extension section types on this site, while on, in the shape of `section_type` rows
/// (`machine_name, label, description, icon, fields, allowed_everywhere, allowed_on`). `$1` is
/// `sites::current()`.
pub const SECTION_TYPES_SQL: &str = "
    SELECT es.machine_name, es.label, es.description, es.icon, es.fields,
           true AS allowed_everywhere, ARRAY[]::text[] AS allowed_on
      FROM extension_section es
      JOIN extension e ON e.site_id = es.site_id AND e.name = es.extension
     WHERE e.enabled AND es.site_id = COALESCE($1::uuid, site_only())";

/// For a content type's allowed sections: its site's extension section types, while on
/// (correlated on `c.site_id`).
pub const ALLOWED_SQL: &str = "ARRAY(SELECT es.machine_name FROM extension_section es
            JOIN extension e ON e.site_id = es.site_id AND e.name = es.extension
           WHERE e.enabled AND es.site_id = c.site_id ORDER BY es.machine_name)";

// ---- The request path ----------------------------------------------------------------------

tokio::task_local! {
    /// Set while a visitor's request is being answered: extension code must not run. True once
    /// a section had no stored fragment.
    static REQUEST_PATH: Arc<AtomicBool>;
}

/// Runs `f` as a visitor's request: extension sections come only from stored fragments.
pub async fn on_request_path<F: std::future::Future>(f: F) -> F::Output {
    REQUEST_PATH
        .scope(Arc::new(AtomicBool::new(false)), f)
        .await
}

/// Whether this is a visitor's request.
pub fn request_path() -> bool {
    REQUEST_PATH.try_with(|_| ()).is_ok()
}

/// Whether a section on the page being drawn for a visitor had no stored fragment, so the page
/// must not be stored.
pub fn missed() -> bool {
    REQUEST_PATH
        .try_with(|m| m.load(Ordering::Relaxed))
        .unwrap_or(false)
}

pub(crate) fn mark_missed() {
    let _ = REQUEST_PATH.try_with(|m| m.store(true, Ordering::Relaxed));
}

/// `s-1a2b3c4d5e6f`: the id prefix the core sections use, for this section.
pub fn id_prefix(id: Uuid) -> String {
    format!("s-{}", &id.simple().to_string()[20..])
}

/// A fragment drawn before for `key` (a section, or an item's field) at this version and hash.
pub(crate) async fn fragment(
    conn: &mut PgConnection,
    site: Uuid,
    key: Uuid,
    extension: &str,
    version: &str,
    hash: &str,
    deps: &mut BTreeSet<String>,
) -> CResult<Option<String>> {
    let hit: Option<(String, Vec<String>)> = timing::db(
        sqlx::query_as(
            "SELECT html, dependencies FROM extension_fragment
              WHERE site_id = $1 AND section_id = $2 AND extension = $3 AND version = $4
                AND values_hash = $5",
        )
        .bind(site)
        .bind(key)
        .bind(extension)
        .bind(version)
        .bind(hash)
        .fetch_optional(&mut *conn),
    )
    .await?;
    Ok(hit.map(|(html, fdeps)| {
        deps.extend(fdeps);
        html
    }))
}

/// The parts of each field type in `fields`, grouped: (group, its value as an object).
pub fn groups(
    fields: &[crate::content::schema::FieldDef],
    values: &Map<String, Value>,
) -> Vec<(
    crate::content::schema::FieldGroup,
    Map<String, Value>,
    String,
)> {
    let mut out: Vec<(
        crate::content::schema::FieldGroup,
        Map<String, Value>,
        String,
    )> = Vec::new();
    for f in fields {
        let Some(g) = &f.group else { continue };
        let part = f
            .name
            .strip_prefix(&format!("{}__", g.field))
            .unwrap_or(&f.name)
            .to_owned();
        let v = values.get(&f.name).cloned().unwrap_or(Value::Null);
        match out.iter_mut().find(|(og, _, _)| og.field == g.field) {
            Some((_, m, _)) => {
                m.insert(part, v);
            }
            None => {
                let mut m = Map::new();
                m.insert(part, v);
                out.push((g.clone(), m, f.name.clone()));
            }
        }
    }
    out
}
