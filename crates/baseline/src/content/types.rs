//! Storage for content types and section types.
//!
//! Content types (and which sections each allows) belong to a site (`crate::sites`); every
//! query here is for the request's site. Section types are the install's, shared by every site,
//! plus the site's extensions' own (`<extension>.<section>`, `crate::extensions`) while on.

use super::audit;
use super::error::{FieldError, Problem, Result};
use super::render;
use super::schema::{ContentType, DefaultSection, FieldDef, SectionType, check_kinds_unchanged};
use crate::timing;
use serde::Serialize;
use sqlx::PgConnection;
use std::collections::HashMap;
use uuid::Uuid;

/// A content type with how many items use it (S01).
#[derive(Serialize)]
pub struct ContentTypeSummary {
    #[serde(flatten)]
    pub ty: ContentType,
    pub items: i64,
}

/// `allowed` adds the site's extension section types while they are on (as
/// `crate::extensions::ALLOWED_SQL` does for the editor).
const TYPE_COLUMNS: &str =
    "machine_name, label, description, icon, fields, default_sections, url_pattern,
    ARRAY(SELECT s.machine_name FROM section_type s
           WHERE s.allowed_everywhere
              OR s.machine_name IN (SELECT section_type FROM content_type_section_type
                                     WHERE site_id = c.site_id AND content_type = c.machine_name)
           ORDER BY s.machine_name)
    || ARRAY(SELECT es.machine_name FROM extension_section es
                JOIN extension e ON e.site_id = es.site_id AND e.name = es.extension
               WHERE e.enabled AND es.site_id = c.site_id ORDER BY es.machine_name) AS allowed,
    (SELECT count(*) FROM content_item i
      WHERE i.site_id = c.site_id AND i.type = c.machine_name AND i.trashed_at IS NULL) AS items";

/// This site's types: `c.site_id` is the request's site (bound as `$1`).
const HERE_1: &str = "c.site_id IS NOT DISTINCT FROM COALESCE($1::uuid, site_only())";

#[derive(sqlx::FromRow)]
struct TypeRow {
    machine_name: String,
    label: String,
    description: String,
    icon: String,
    fields: serde_json::Value,
    default_sections: serde_json::Value,
    url_pattern: Option<String>,
    allowed: Vec<String>,
    items: i64,
}

impl TypeRow {
    fn into_summary(self) -> Result<ContentTypeSummary> {
        Ok(ContentTypeSummary {
            ty: ContentType {
                machine_name: self.machine_name,
                label: self.label,
                description: self.description,
                icon: self.icon,
                fields: serde_json::from_value(self.fields)?,
                default_sections: serde_json::from_value(self.default_sections)?,
                allowed_section_types: self.allowed,
                url_pattern: self.url_pattern,
            },
            items: self.items,
        })
    }
}

pub async fn content_type(conn: &mut PgConnection, name: &str) -> Result<Option<ContentType>> {
    let row: Option<TypeRow> = timing::db(
        sqlx::query_as(&format!(
            "SELECT {TYPE_COLUMNS} FROM content_type c WHERE {HERE_1} AND machine_name = $2"
        ))
        .bind(crate::sites::current())
        .bind(name)
        .fetch_optional(&mut *conn),
    )
    .await?;
    row.map(|r| r.into_summary().map(|s| s.ty)).transpose()
}

pub async fn content_types(conn: &mut PgConnection) -> Result<Vec<ContentTypeSummary>> {
    let rows: Vec<TypeRow> = timing::db(
        sqlx::query_as(&format!(
            "SELECT {TYPE_COLUMNS} FROM content_type c WHERE {HERE_1} AND {} ORDER BY label",
            crate::extensions::NOT_HELD_TYPE
        ))
        .bind(crate::sites::current())
        .fetch_all(&mut *conn),
    )
    .await?;
    rows.into_iter().map(TypeRow::into_summary).collect()
}

#[derive(sqlx::FromRow)]
struct SectionRow {
    machine_name: String,
    label: String,
    description: String,
    icon: String,
    fields: serde_json::Value,
    allowed_everywhere: bool,
    allowed_on: Vec<String>,
}

pub async fn section_types(conn: &mut PgConnection) -> Result<HashMap<String, SectionType>> {
    let rows: Vec<SectionRow> = timing::db(
        sqlx::query_as(&format!(
            "SELECT machine_name, label, description, icon, fields, allowed_everywhere,
                    ARRAY(SELECT content_type FROM content_type_section_type j
                           WHERE j.section_type = s.machine_name
                             AND j.site_id IS NOT DISTINCT FROM COALESCE($1::uuid, site_only())
                           ORDER BY content_type) AS allowed_on
               FROM section_type s
             UNION ALL {}",
            crate::extensions::SECTION_TYPES_SQL
        ))
        .bind(crate::sites::current())
        .fetch_all(&mut *conn),
    )
    .await?;
    rows.into_iter()
        .map(|r| {
            Ok((
                r.machine_name.clone(),
                SectionType {
                    machine_name: r.machine_name,
                    label: r.label,
                    description: r.description,
                    icon: r.icon,
                    fields: serde_json::from_value(r.fields)?,
                    allowed_everywhere: r.allowed_everywhere,
                    allowed_on: r.allowed_on,
                },
            ))
        })
        .collect()
}

/// Refuses a change through Structure to a content type or listing an extension declared:
/// they change with the extension (`crate::extensions`).
pub(crate) async fn owned_by_extension(
    conn: &mut PgConnection,
    table: &str,
    name: &str,
) -> Result<()> {
    if !name.contains('.') {
        return Ok(());
    }
    let ext: Option<Option<String>> = timing::db(
        sqlx::query_scalar(&format!(
            "SELECT extension FROM {table}
              WHERE site_id IS NOT DISTINCT FROM COALESCE($1::uuid, site_only()) AND machine_name = $2"
        ))
        .bind(crate::sites::current())
        .bind(name)
        .fetch_optional(&mut *conn),
    )
    .await?;
    match ext.flatten() {
        Some(e) => Err(Problem::conflict(
            "from_extension",
            format!(
                "This comes from the {e} extension, so it changes only when the extension does."
            ),
        )),
        None => Ok(()),
    }
}

/// Creates or replaces a content type. `existing` says which the caller expects.
pub async fn save_content_type(
    conn: &mut PgConnection,
    actor: Uuid,
    ty: ContentType,
    existing: bool,
) -> Result<(ContentType, render::Purge)> {
    store_content_type(conn, actor, ty, existing, true).await
}

/// [`save_content_type`], optionally letting a field's kind change in place. Only
/// `fields::change_kind` turns the check off, after confirming nothing will be lost.
pub(crate) async fn store_content_type(
    conn: &mut PgConnection,
    actor: Uuid,
    ty: ContentType,
    existing: bool,
    kinds_fixed: bool,
) -> Result<(ContentType, render::Purge)> {
    owned_by_extension(conn, "content_type", &ty.machine_name).await?;
    ty.check()?;
    let sections = section_types(conn).await?;
    let mut errors = Vec::new();
    for (i, s) in ty.allowed_section_types.iter().enumerate() {
        if !sections.contains_key(s) {
            errors.push(FieldError::new(
                format!("allowed_section_types[{i}]"),
                "unknown_section_type",
                format!("There is no section type called {s}."),
            ));
        }
    }
    let allowed = |s: &str| {
        ty.allowed_section_types.iter().any(|a| a == s)
            || sections.get(s).is_some_and(|t| t.allowed_everywhere)
    };
    for (i, DefaultSection { section_type, .. }) in ty.default_sections.iter().enumerate() {
        if !allowed(section_type) {
            errors.push(FieldError::new(
                format!("default_sections[{i}]"),
                "section_not_allowed",
                format!("{section_type} is not one of this type's allowed sections."),
            ));
        }
    }
    Problem::from_errors(errors)?;

    let old = content_type(conn, &ty.machine_name).await?;
    match (&old, existing) {
        (None, true) => return Err(Problem::not_found("Content type")),
        (Some(_), false) => {
            return Err(Problem::conflict(
                "exists",
                format!(
                    "There is already a content type called {}.",
                    ty.machine_name
                ),
            ));
        }
        (Some(o), true) if kinds_fixed => check_kinds_unchanged(&o.fields, &ty.fields)?,
        (Some(_), true) => {}
        (None, false) => {}
    }
    let fields = serde_json::to_value(&ty.fields).map_err(Problem::from)?;
    let defaults = serde_json::to_value(&ty.default_sections).map_err(Problem::from)?;
    timing::db(
        sqlx::query(
            "INSERT INTO content_type (machine_name, label, description, icon, fields, default_sections, url_pattern, site_id)
             VALUES ($1, $2, $3, $4, $5, $6, $7, COALESCE($8::uuid, site_only()))
             ON CONFLICT (site_id, machine_name) DO UPDATE SET
                label = excluded.label, description = excluded.description, icon = excluded.icon,
                fields = excluded.fields, default_sections = excluded.default_sections,
                url_pattern = excluded.url_pattern, updated_at = now()",
        )
        .bind(&ty.machine_name)
        .bind(&ty.label)
        .bind(&ty.description)
        .bind(&ty.icon)
        .bind(fields)
        .bind(defaults)
        .bind(&ty.url_pattern)
        .bind(crate::sites::current())
        .execute(&mut *conn),
    )
    .await?;
    timing::db(
        sqlx::query(
            "DELETE FROM content_type_section_type
              WHERE content_type = $1 AND site_id IS NOT DISTINCT FROM COALESCE($2::uuid, site_only())",
        )
        .bind(&ty.machine_name)
        .bind(crate::sites::current())
        .execute(&mut *conn),
    )
    .await?;
    timing::db(
        sqlx::query(
            "INSERT INTO content_type_section_type (content_type, section_type, site_id)
             SELECT $1, unnest($2::text[]), COALESCE($3::uuid, site_only())",
        )
        .bind(&ty.machine_name)
        .bind(&ty.allowed_section_types)
        .bind(crate::sites::current())
        .execute(&mut *conn),
    )
    .await?;
    audit::record(
        conn,
        actor,
        if existing {
            "content_type.update"
        } else {
            "content_type.create"
        },
        "content_type",
        &ty.machine_name,
        old.as_ref().map(|o| summary(&o.label, &o.fields)),
        Some(summary(&ty.label, &ty.fields)),
    )
    .await?;
    let purge = render::invalidate(conn, None, &[format!("type:{}", ty.machine_name)]).await?;
    let saved = content_type(conn, &ty.machine_name)
        .await?
        .ok_or_else(|| Problem::not_found("Content type"))?;
    Ok((saved, purge))
}

fn summary(label: &str, fields: &[FieldDef]) -> serde_json::Value {
    serde_json::json!({
        "label": label,
        "fields": fields.iter().map(|f| &f.name).collect::<Vec<_>>(),
    })
}

pub async fn save_section_type(
    conn: &mut PgConnection,
    actor: Uuid,
    st: SectionType,
    existing: bool,
) -> Result<(SectionType, render::Purge)> {
    store_section_type(conn, actor, st, existing, true).await
}

/// [`save_section_type`], optionally letting a field's kind change in place (see
/// [`store_content_type`]).
pub(crate) async fn store_section_type(
    conn: &mut PgConnection,
    actor: Uuid,
    st: SectionType,
    existing: bool,
    kinds_fixed: bool,
) -> Result<(SectionType, render::Purge)> {
    st.check()?;
    let old = section_types(conn).await?.remove(&st.machine_name);
    match (&old, existing) {
        (None, true) => return Err(Problem::not_found("Section type")),
        (Some(_), false) => {
            return Err(Problem::conflict(
                "exists",
                format!(
                    "There is already a section type called {}.",
                    st.machine_name
                ),
            ));
        }
        (Some(o), true) if kinds_fixed => check_kinds_unchanged(&o.fields, &st.fields)?,
        (Some(_), true) => {}
        (None, false) => {}
    }
    let known: Vec<String> = timing::db(
        sqlx::query_scalar(
            "SELECT machine_name FROM content_type
              WHERE machine_name = ANY($1) AND site_id IS NOT DISTINCT FROM COALESCE($2::uuid, site_only())",
        )
        .bind(&st.allowed_on)
        .bind(crate::sites::current())
        .fetch_all(&mut *conn),
    )
    .await?;
    let errors: Vec<FieldError> = st
        .allowed_on
        .iter()
        .enumerate()
        .filter(|(_, t)| !known.contains(t))
        .map(|(i, t)| {
            FieldError::new(
                format!("allowed_on[{i}]"),
                "unknown_content_type",
                format!("There is no content type called {t}."),
            )
        })
        .collect();
    Problem::from_errors(errors)?;
    let fields = serde_json::to_value(&st.fields).map_err(Problem::from)?;
    timing::db(
        sqlx::query(
            "INSERT INTO section_type (machine_name, label, description, icon, fields, allowed_everywhere)
             VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT (machine_name) DO UPDATE SET
                label = excluded.label, description = excluded.description, icon = excluded.icon,
                fields = excluded.fields, allowed_everywhere = excluded.allowed_everywhere,
                updated_at = now()",
        )
        .bind(&st.machine_name)
        .bind(&st.label)
        .bind(&st.description)
        .bind(&st.icon)
        .bind(fields)
        .bind(st.allowed_everywhere)
        .execute(&mut *conn),
    )
    .await?;
    timing::db(
        // Where it may be added is this site's to say; other sites keep theirs.
        sqlx::query(
            "DELETE FROM content_type_section_type
              WHERE section_type = $1 AND site_id IS NOT DISTINCT FROM COALESCE($2::uuid, site_only())",
        )
        .bind(&st.machine_name)
        .bind(crate::sites::current())
        .execute(&mut *conn),
    )
    .await?;
    timing::db(
        sqlx::query(
            "INSERT INTO content_type_section_type (content_type, section_type, site_id)
             SELECT unnest($2::text[]), $1, COALESCE($3::uuid, site_only())",
        )
        .bind(&st.machine_name)
        .bind(&st.allowed_on)
        .bind(crate::sites::current())
        .execute(&mut *conn),
    )
    .await?;
    audit::record(
        conn,
        actor,
        if existing {
            "section_type.update"
        } else {
            "section_type.create"
        },
        "section_type",
        &st.machine_name,
        old.as_ref().map(|o| summary(&o.label, &o.fields)),
        Some(summary(&st.label, &st.fields)),
    )
    .await?;
    let purge =
        render::invalidate(conn, None, &[format!("section_type:{}", st.machine_name)]).await?;
    let saved = section_types(conn)
        .await?
        .remove(&st.machine_name)
        .ok_or_else(|| Problem::not_found("Section type"))?;
    Ok((saved, purge))
}

/// How many items (trashed ones included) are of a content type.
pub async fn items_of_type(conn: &mut PgConnection, name: &str) -> Result<i64> {
    Ok(timing::db(
        sqlx::query_scalar(
            "SELECT count(*) FROM content_item
              WHERE type = $1 AND site_id = COALESCE($2::uuid, site_only())",
        )
        .bind(name)
        .bind(crate::sites::current())
        .fetch_one(&mut *conn),
    )
    .await?)
}

/// Deletes a content type that no item uses (items in the trash count: they can come back).
pub async fn delete_content_type(
    conn: &mut PgConnection,
    actor: Uuid,
    name: &str,
) -> Result<render::Purge> {
    owned_by_extension(conn, "content_type", name).await?;
    let old = content_type(conn, name)
        .await?
        .ok_or_else(|| Problem::not_found("Content type"))?;
    let n = items_of_type(conn, name).await?;
    if n > 0 {
        return Err(Problem::conflict(
            "in_use",
            format!(
                "{} {} {} of this type. Delete or empty them first, including the trash.",
                n,
                if n == 1 { "item is" } else { "items are" },
                old.label
            ),
        ));
    }
    timing::db(
        sqlx::query(
            "DELETE FROM content_type
              WHERE machine_name = $1 AND site_id IS NOT DISTINCT FROM COALESCE($2::uuid, site_only())",
        )
        .bind(name)
        .bind(crate::sites::current())
        .execute(&mut *conn),
    )
    .await?;
    audit::record(
        conn,
        actor,
        "content_type.delete",
        "content_type",
        name,
        Some(summary(&old.label, &old.fields)),
        None,
    )
    .await?;
    render::invalidate(conn, None, &[format!("type:{name}")]).await
}

/// Where a section type is used: items whose latest revision has one (from the maintained
/// counter), and content types that start new items with one.
pub struct SectionUse {
    pub items: i64,
    pub default_in: Vec<String>,
}

pub async fn section_type_use(conn: &mut PgConnection, name: &str) -> Result<SectionUse> {
    let (items, default_in): (i64, Vec<String>) = timing::db(
        sqlx::query_as(
            "SELECT coalesce((SELECT sum(n) FROM structure_usage WHERE key = 'section:' || $1), 0)::bigint,
                    ARRAY(SELECT label FROM content_type
                           WHERE default_sections @> jsonb_build_array(jsonb_build_object('type', $1::text))
                           ORDER BY label)",
        )
        .bind(name)
        .fetch_one(&mut *conn),
    )
    .await?;
    Ok(SectionUse { items, default_in })
}

/// Deletes a section type that no item uses and no content type starts with.
pub async fn delete_section_type(
    conn: &mut PgConnection,
    actor: Uuid,
    name: &str,
) -> Result<render::Purge> {
    let old = section_types(conn)
        .await?
        .remove(name)
        .ok_or_else(|| Problem::not_found("Section type"))?;
    let used = section_type_use(conn, name).await?;
    if used.items > 0 {
        return Err(Problem::conflict(
            "in_use",
            format!(
                "{} is used on {} {}. Remove it from them first.",
                old.label,
                used.items,
                if used.items == 1 { "page" } else { "pages" }
            ),
        ));
    }
    if !used.default_in.is_empty() {
        return Err(Problem::conflict(
            "in_use",
            format!(
                "New {} start with {}. Take it out of what they start with first.",
                used.default_in.join(", "),
                old.label
            ),
        ));
    }
    timing::db(
        sqlx::query("DELETE FROM section_type WHERE machine_name = $1")
            .bind(name)
            .execute(&mut *conn),
    )
    .await?;
    audit::record(
        conn,
        actor,
        "section_type.delete",
        "section_type",
        name,
        Some(summary(&old.label, &old.fields)),
        None,
    )
    .await?;
    render::invalidate(conn, None, &[format!("section_type:{name}")]).await
}
