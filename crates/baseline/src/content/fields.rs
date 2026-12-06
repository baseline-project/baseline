//! Editing one field of a content type or section type (S02 to S04), and what a destructive
//! change would cost (X04).
//!
//! A whole type can still be replaced with `types::save_*`; these work on one field so a screen
//! or an agent never has to send the rest. Two changes lose data and need `confirm`:
//!
//! - **Deleting a field** that items have a value in. The values stay in earlier revisions
//!   (they are immutable) but editors and visitors stop seeing them, and they are dropped
//!   from each item the next time it is saved.
//! - **Changing a field's kind.** With no values anywhere it changes in place. With values,
//!   the old values cannot be read as the new kind, so the field is replaced: a new, empty
//!   field with the same label takes its place under a new machine name (`fee_text`), and the
//!   old values go the way of a deleted field's.
//!
//! Without `confirm`, both answer 409 `confirm_needed` saying exactly what would be lost.

use super::error::{FieldError, Problem, Result};
use super::render::Purge;
use super::schema::{ContentType, FieldDef, SectionType, valid_machine_name};
use super::types;
use crate::timing;
use axum::http::StatusCode;
use serde::Serialize;
use sqlx::PgConnection;
use uuid::Uuid;

/// Whose fields: a content type's or a section type's, by machine name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Owner {
    ContentType(String),
    SectionType(String),
}

impl Owner {
    pub fn name(&self) -> &str {
        match self {
            Owner::ContentType(n) | Owner::SectionType(n) => n,
        }
    }

    /// The `structure_usage` key for one of this owner's fields.
    pub fn usage_key(&self, field: &str) -> String {
        match self {
            Owner::ContentType(t) => format!("field:{t}.{field}"),
            Owner::SectionType(s) => format!("section_field:{s}.{field}"),
        }
    }
}

/// A content type or section type, loaded for a field change.
pub enum Def {
    ContentType(ContentType),
    SectionType(SectionType),
}

impl Def {
    pub fn label(&self) -> &str {
        match self {
            Def::ContentType(t) => &t.label,
            Def::SectionType(s) => &s.label,
        }
    }
    pub fn fields(&self) -> &[FieldDef] {
        match self {
            Def::ContentType(t) => &t.fields,
            Def::SectionType(s) => &s.fields,
        }
    }
    fn fields_mut(&mut self) -> &mut Vec<FieldDef> {
        match self {
            Def::ContentType(t) => &mut t.fields,
            Def::SectionType(s) => &mut s.fields,
        }
    }
    pub fn field(&self, name: &str) -> Option<&FieldDef> {
        self.fields().iter().find(|f| f.name == name)
    }
}

pub async fn load(conn: &mut PgConnection, owner: &Owner) -> Result<Def> {
    match owner {
        Owner::ContentType(n) => types::content_type(conn, n)
            .await?
            .map(Def::ContentType)
            .ok_or_else(|| Problem::not_found("Content type")),
        Owner::SectionType(n) => types::section_types(conn)
            .await?
            .remove(n)
            .map(Def::SectionType)
            .ok_or_else(|| Problem::not_found("Section type")),
    }
}

async fn store(
    conn: &mut PgConnection,
    actor: Uuid,
    def: Def,
    kinds_fixed: bool,
) -> Result<(Def, Purge)> {
    Ok(match def {
        Def::ContentType(t) => {
            let (t, p) = types::store_content_type(conn, actor, t, true, kinds_fixed).await?;
            (Def::ContentType(t), p)
        }
        Def::SectionType(s) => {
            let (s, p) = types::store_section_type(conn, actor, s, true, kinds_fixed).await?;
            (Def::SectionType(s), p)
        }
    })
}

/// What deleting a field, or changing its kind, would cost.
#[derive(Debug, Serialize)]
pub struct Impact {
    pub field: String,
    pub label: String,
    /// The content type or section type's label.
    pub owner: String,
    /// Items (not in the trash) whose latest revision has a value in the field.
    pub items: i64,
    /// Up to five of their titles.
    pub examples: Vec<String>,
}

impl Impact {
    /// One sentence for a confirm: what goes, and what stays.
    pub fn summary(&self) -> String {
        if self.items == 0 {
            return format!("No {} has a value in {}.", self.owner, self.label);
        }
        format!(
            "{} {} a value in {}. Editors and visitors stop seeing {} now. Earlier revisions keep {}, but {} cannot come back into the field.",
            self.items,
            if self.items == 1 {
                "item has"
            } else {
                "items have"
            },
            self.label,
            if self.items == 1 { "it" } else { "them" },
            if self.items == 1 { "it" } else { "them" },
            if self.items == 1 { "it" } else { "they" },
        )
    }
}

/// Items with a value in `owner`'s `field`, from the maintained counters.
pub async fn impact(conn: &mut PgConnection, owner: &Owner, field: &str) -> Result<Impact> {
    let def = load(conn, owner).await?;
    let f = def
        .field(field)
        .ok_or_else(|| Problem::not_found("Field"))?;
    let key = owner.usage_key(field);
    let (items, examples): (i64, Vec<String>) = timing::db(
        sqlx::query_as(
            "SELECT coalesce((SELECT sum(n) FROM structure_usage
                               WHERE key = $1 AND ($2 OR site_id = COALESCE($3::uuid, site_only()))),
                             0)::bigint,
                    ARRAY(SELECT i.title FROM content_item_usage u
                            JOIN content_item i ON i.id = u.item_id
                           WHERE u.keys @> ARRAY[$1]
                             AND u.site_id = COALESCE($3::uuid, site_only()) LIMIT 5)",
        )
        .bind(&key)
        // A content type is this site's: its items here. A section type is every site's, so a
        // change to it reaches every site's items (the examples stay this site's).
        .bind(matches!(owner, Owner::SectionType(_)))
        .bind(crate::sites::current())
        .fetch_one(&mut *conn),
    )
    .await?;
    Ok(Impact {
        field: f.name.clone(),
        label: f.label.clone(),
        owner: def.label().to_owned(),
        items,
        examples,
    })
}

fn confirm_needed(what: &str, i: &Impact) -> Problem {
    Problem::new(StatusCode::CONFLICT, "confirm_needed", what.to_string())
        .detail(format!("{} Send confirm=true to go ahead.", i.summary()))
}

fn not_title(owner: &Owner, name: &str) -> Result<()> {
    if matches!(owner, Owner::ContentType(_)) && name == "title" {
        return Err(Problem::conflict(
            "title",
            "Every content type keeps its title field: lists, search and page headings use it.",
        ));
    }
    Ok(())
}

/// Adds a field at the end.
pub async fn add(
    conn: &mut PgConnection,
    actor: Uuid,
    owner: &Owner,
    field: FieldDef,
) -> Result<(FieldDef, Purge)> {
    let mut def = load(conn, owner).await?;
    if def.field(&field.name).is_some() {
        return Err(Problem::validation(vec![FieldError::new(
            "name",
            "duplicate",
            format!("There is already a field called {}.", field.name),
        )]));
    }
    let name = field.name.clone();
    def.fields_mut().push(field);
    let (def, purge) = store(conn, actor, def, true).await?;
    Ok((def.field(&name).cloned().expect("just added"), purge))
}

/// A machine name for a new field made from a label: `Lead image` → `lead_image`, unique in
/// `taken`.
pub fn machine_name_for(label: &str, taken: &[FieldDef]) -> String {
    let mut base = String::new();
    for c in label.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            base.push(c);
        } else if !base.is_empty() && !base.ends_with('_') {
            base.push('_');
        }
    }
    let mut base = base.trim_end_matches('_').to_owned();
    if base.is_empty() || !base.as_bytes()[0].is_ascii_lowercase() {
        base.insert_str(0, "field_");
    }
    base.truncate(56);
    unique_name(&base, taken)
}

fn unique_name(base: &str, taken: &[FieldDef]) -> String {
    let free = |n: &str| !taken.iter().any(|f| f.name == n);
    if free(base) && valid_machine_name(base) {
        return base.to_owned();
    }
    (2..)
        .map(|i| format!("{base}_{i}"))
        .find(|n| free(n))
        .expect("some suffix is free")
}

/// Replaces a field's settings. The machine name and kind stay; see [`change_kind`].
pub async fn update(
    conn: &mut PgConnection,
    actor: Uuid,
    owner: &Owner,
    name: &str,
    mut field: FieldDef,
) -> Result<(FieldDef, Purge)> {
    let mut def = load(conn, owner).await?;
    let pos = def
        .fields()
        .iter()
        .position(|f| f.name == name)
        .ok_or_else(|| Problem::not_found("Field"))?;
    field.name = name.to_owned();
    if def.fields()[pos].kind.name() != field.kind.name() {
        return Err(Problem::validation(vec![FieldError::new(
            "kind",
            "kind_fixed",
            "Change a field's kind with change_kind, which says what would be lost.",
        )]));
    }
    def.fields_mut()[pos] = field;
    let (def, purge) = store(conn, actor, def, true).await?;
    Ok((def.field(name).cloned().expect("just saved"), purge))
}

/// Deletes a field. Needs `confirm` when items have a value in it.
pub async fn delete(
    conn: &mut PgConnection,
    actor: Uuid,
    owner: &Owner,
    name: &str,
    confirm: bool,
) -> Result<(Impact, Purge)> {
    not_title(owner, name)?;
    let i = impact(conn, owner, name).await?;
    if i.items > 0 && !confirm {
        return Err(confirm_needed(&format!("Delete {}?", i.label), &i));
    }
    let mut def = load(conn, owner).await?;
    def.fields_mut().retain(|f| f.name != name);
    let (_, purge) = store(conn, actor, def, true).await?;
    Ok((i, purge))
}

/// Changes a field's kind. `field` is the new definition (its `name` is ignored). With values
/// in the field, needs `confirm` and replaces the field (see the module docs); the result is
/// the field as saved, so its name may differ.
pub async fn change_kind(
    conn: &mut PgConnection,
    actor: Uuid,
    owner: &Owner,
    name: &str,
    mut field: FieldDef,
    confirm: bool,
) -> Result<(FieldDef, Impact, Purge)> {
    not_title(owner, name)?;
    let i = impact(conn, owner, name).await?;
    let mut def = load(conn, owner).await?;
    let pos = def
        .fields()
        .iter()
        .position(|f| f.name == name)
        .ok_or_else(|| Problem::not_found("Field"))?;
    if def.fields()[pos].kind.name() == field.kind.name() {
        field.name = name.to_owned();
        def.fields_mut()[pos] = field;
        let (def, purge) = store(conn, actor, def, true).await?;
        return Ok((def.field(name).cloned().expect("saved"), i, purge));
    }
    if i.items > 0 && !confirm {
        return Err(confirm_needed(
            &format!("Change {} to {}?", i.label, kind_label(field.kind.name())),
            &i,
        ));
    }
    let new_name = if i.items == 0 {
        name.to_owned()
    } else {
        let mut base = format!("{name}_{}", field.kind.name());
        base.truncate(56);
        unique_name(&base, def.fields())
    };
    field.name = new_name.clone();
    def.fields_mut()[pos] = field;
    // In place only when nothing is stored; a new name is a new field to the kind check.
    let (def, purge) = store(conn, actor, def, i.items > 0).await?;
    Ok((def.field(&new_name).cloned().expect("saved"), i, purge))
}

/// Puts the fields in the given order. `names` must name every field once.
pub async fn reorder(
    conn: &mut PgConnection,
    actor: Uuid,
    owner: &Owner,
    names: &[String],
) -> Result<Purge> {
    let mut def = load(conn, owner).await?;
    let mut sorted: Vec<&str> = names.iter().map(String::as_str).collect();
    sorted.sort_unstable();
    let mut have: Vec<&str> = def.fields().iter().map(|f| f.name.as_str()).collect();
    have.sort_unstable();
    if sorted != have {
        return Err(Problem::validation(vec![FieldError::new(
            "names",
            "order",
            "List every field exactly once.",
        )]));
    }
    let fields = def.fields_mut();
    fields.sort_by_key(|f| names.iter().position(|n| *n == f.name));
    Ok(store(conn, actor, def, true).await?.1)
}

/// The words the admin uses for a field kind (S03).
pub fn kind_label(kind: &str) -> &'static str {
    match kind {
        "text" => "Short text",
        "formatted_text" => "Formatted text",
        "number" => "Number",
        "boolean" => "Yes or no",
        "date" => "Date and time",
        "link" => "Link",
        "email" => "Email",
        "reference" => "Reference",
        "media" => "Image or file",
        "list" => "Choice",
        _ => "Field",
    }
}
