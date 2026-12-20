//! Taxonomies (Drupal vocabularies) and their terms: a tree with nesting and order (S07, S08).
//!
//! - Terms are ordered by `weight` among their siblings. Moving and reordering goes through
//!   [`arrange`], which the no-script screens (a position and a parent select per row) and the
//!   JSON API share.
//! - Content points at terms with a `reference` field whose `target` is `term` (optionally
//!   limited to some taxonomies). Which live items carry which terms is kept in
//!   `content_item_term` by triggers (migration 0500), so listings filter by term with one index.
//! - Pages that show a term's name, or a listing filtered by it, depend on `term:<uuid>`. A
//!   rename, a move or a delete invalidates exactly those (and, for a move, the term's old and
//!   new ancestors, whose "and everything under it" listings change).

#[cfg(feature = "manage")]
pub mod api;
#[cfg(feature = "manage")]
pub mod ops;

use crate::content::error::{FieldError, Problem, Result};
use crate::content::render::{self, Purge};
use crate::content::schema::{FieldKind, RefTarget, valid_machine_name};
use crate::content::{Actor, audit};
use crate::timing;
use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

pub use crate::permissions::STRUCTURE_CHANGE as PERMISSION;

#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct Vocabulary {
    #[serde(skip)]
    pub id: Uuid,
    pub machine_name: String,
    pub label: String,
    pub description: String,
}

/// A row of S07.
#[derive(Clone, Debug, Serialize)]
pub struct VocabularySummary {
    #[serde(flatten)]
    pub vocabulary: Vocabulary,
    pub terms: i64,
    /// Labels of the content types with a term field that can use this taxonomy.
    pub used_by: Vec<String>,
}

#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct Term {
    pub id: Uuid,
    pub parent_id: Option<Uuid>,
    pub name: String,
    pub weight: i32,
    /// Live items that carry it.
    pub items: i64,
}

/// A term in tree order, with its depth (0 = top level).
#[derive(Clone, Debug, Serialize)]
pub struct TreeTerm {
    #[serde(flatten)]
    pub term: Term,
    pub depth: usize,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct VocabularyInput {
    #[serde(default)]
    pub machine_name: String,
    pub label: String,
    #[serde(default)]
    pub description: String,
}

/// `Good news` → `good_news`.
pub fn machine(label: &str) -> String {
    let mut out = String::new();
    for c in label.trim().chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('_') {
            out.push('_');
        }
    }
    let out = out.trim_end_matches('_');
    let out = out.trim_start_matches(|c: char| c.is_ascii_digit() || c == '_');
    out.chars().take(64).collect()
}

/// Checks a label and machine name for a new vocabulary, menu or listing.
pub fn check_names(label: &str, machine_name: &str, errors: &mut Vec<FieldError>) {
    let l = label.trim();
    if l.is_empty() {
        errors.push(FieldError::new("label", "required", "Give it a name."));
    } else if l.chars().count() > 80 {
        errors.push(FieldError::new(
            "label",
            "max_length",
            "Keep the name to 80 characters or fewer.",
        ));
    }
    if !valid_machine_name(machine_name) {
        errors.push(FieldError::new(
            "machine_name",
            "machine_name",
            "Use lower case letters, digits and underscores, starting with a letter.",
        ));
    }
}

pub async fn get(conn: &mut PgConnection, site: Uuid, name: &str) -> Result<Vocabulary> {
    timing::db(
        sqlx::query_as(
            "SELECT id, machine_name, label, description FROM vocabulary
              WHERE site_id = $1 AND machine_name = $2",
        )
        .bind(site)
        .bind(name)
        .fetch_optional(conn),
    )
    .await?
    .ok_or_else(|| Problem::not_found("Taxonomy"))
}

/// Every taxonomy, by name, with its term count and the content types that use it.
pub async fn list(conn: &mut PgConnection, site: Uuid) -> Result<Vec<VocabularySummary>> {
    let rows: Vec<(Uuid, String, String, String, i64)> = timing::db(
        sqlx::query_as(
            "SELECT v.id, v.machine_name, v.label, v.description,
                    (SELECT count(*) FROM term t WHERE t.vocabulary_id = v.id)
               FROM vocabulary v WHERE v.site_id = $1 ORDER BY v.label",
        )
        .bind(site)
        .fetch_all(&mut *conn),
    )
    .await?;
    let users = term_fields(conn).await?;
    Ok(rows
        .into_iter()
        .map(|(id, machine_name, label, description, terms)| {
            let used_by = users
                .iter()
                .filter(|(_, vocabs)| vocabs.is_empty() || vocabs.contains(&machine_name))
                .map(|(t, _)| t.clone())
                .collect();
            VocabularySummary {
                vocabulary: Vocabulary {
                    id,
                    machine_name,
                    label,
                    description,
                },
                terms,
                used_by,
            }
        })
        .collect())
}

/// `(machine name, label)` of every taxonomy, by label (for selects).
pub async fn choices(conn: &mut PgConnection) -> Result<Vec<(String, String)>> {
    Ok(timing::db(
        sqlx::query_as(
            "SELECT machine_name, label FROM vocabulary
              WHERE site_id = COALESCE($1::uuid, site_only())
              ORDER BY label",
        )
        .bind(crate::sites::current())
        .fetch_all(conn),
    )
    .await?)
}

/// Content types (by label) with a term reference field, and the taxonomies each field
/// allows (empty: any). A type with several term fields appears once, with them all merged.
async fn term_fields(conn: &mut PgConnection) -> Result<Vec<(String, Vec<String>)>> {
    let rows: Vec<(String, serde_json::Value)> = timing::db(
        sqlx::query_as("SELECT label, fields FROM content_type WHERE site_id IS NOT DISTINCT FROM COALESCE($1::uuid, site_only()) ORDER BY label")
            .bind(crate::sites::current())
            .fetch_all(conn),
    )
    .await?;
    let mut out = Vec::new();
    for (label, fields) in rows {
        let defs: Vec<crate::content::schema::FieldDef> =
            serde_json::from_value(fields).unwrap_or_default();
        let mut any = false;
        let mut vocabs = Vec::new();
        let mut found = false;
        for f in defs {
            if let FieldKind::Reference {
                target: RefTarget::Term,
                vocabularies,
                ..
            } = f.kind
            {
                found = true;
                if vocabularies.is_empty() {
                    any = true;
                }
                vocabs.extend(vocabularies);
            }
        }
        if found {
            out.push((label, if any { Vec::new() } else { vocabs }));
        }
    }
    Ok(out)
}

pub async fn create(
    conn: &mut PgConnection,
    site: Uuid,
    actor: &Actor,
    mut input: VocabularyInput,
) -> Result<Vocabulary> {
    actor.require(PERMISSION)?;
    if input.machine_name.trim().is_empty() {
        input.machine_name = machine(&input.label);
    }
    let mut errors = Vec::new();
    check_names(&input.label, &input.machine_name, &mut errors);
    Problem::from_errors(errors)?;
    let id = Uuid::now_v7();
    let done = timing::db(
        sqlx::query(
            "INSERT INTO vocabulary (id, site_id, machine_name, label, description)
             VALUES ($1, $2, $3, $4, $5) ON CONFLICT (site_id, machine_name) DO NOTHING",
        )
        .bind(id)
        .bind(site)
        .bind(&input.machine_name)
        .bind(input.label.trim())
        .bind(input.description.trim())
        .execute(&mut *conn),
    )
    .await?;
    if done.rows_affected() == 0 {
        return Err(Problem::validation(vec![FieldError::new(
            "machine_name",
            "exists",
            format!("There is already a taxonomy called {}.", input.machine_name),
        )]));
    }
    audit::record(
        conn,
        actor.id,
        "vocabulary.create",
        "vocabulary",
        &input.machine_name,
        None,
        Some(serde_json::json!({"label": input.label.trim()})),
    )
    .await?;
    get(conn, site, &input.machine_name).await
}

/// Renames a taxonomy or changes its description. Visitors never see either.
pub async fn update(
    conn: &mut PgConnection,
    site: Uuid,
    actor: &Actor,
    name: &str,
    input: VocabularyInput,
) -> Result<Vocabulary> {
    actor.require(PERMISSION)?;
    let old = get(conn, site, name).await?;
    let mut errors = Vec::new();
    check_names(&input.label, name, &mut errors);
    Problem::from_errors(errors)?;
    timing::db(
        sqlx::query(
            "UPDATE vocabulary SET label = $2, description = $3, updated_at = now() WHERE id = $1",
        )
        .bind(old.id)
        .bind(input.label.trim())
        .bind(input.description.trim())
        .execute(&mut *conn),
    )
    .await?;
    audit::record(
        conn,
        actor.id,
        "vocabulary.update",
        "vocabulary",
        name,
        Some(serde_json::json!({"label": old.label})),
        Some(serde_json::json!({"label": input.label.trim()})),
    )
    .await?;
    get(conn, site, name).await
}

/// Deletes a taxonomy and its terms. Pages that showed any of them are rebuilt.
pub async fn delete(
    conn: &mut PgConnection,
    site: Uuid,
    actor: &Actor,
    name: &str,
) -> Result<Purge> {
    actor.require(PERMISSION)?;
    let v = get(conn, site, name).await?;
    let ids: Vec<Uuid> = timing::db(
        sqlx::query_scalar("SELECT id FROM term WHERE vocabulary_id = $1")
            .bind(v.id)
            .fetch_all(&mut *conn),
    )
    .await?;
    timing::db(
        sqlx::query("DELETE FROM vocabulary WHERE id = $1")
            .bind(v.id)
            .execute(&mut *conn),
    )
    .await?;
    audit::record(
        conn,
        actor.id,
        "vocabulary.delete",
        "vocabulary",
        name,
        Some(serde_json::json!({"label": v.label, "terms": ids.len()})),
        None,
    )
    .await?;
    invalidate_terms(conn, &ids).await
}

async fn invalidate_terms(conn: &mut PgConnection, ids: &[Uuid]) -> Result<Purge> {
    if ids.is_empty() {
        return Ok(Purge::default());
    }
    let keys: Vec<String> = ids.iter().map(|id| format!("term:{id}")).collect();
    render::invalidate(conn, None, &keys).await
}

/// The taxonomy's terms in tree order: parents first, siblings by weight, then name.
pub async fn tree(conn: &mut PgConnection, vocabulary: Uuid) -> Result<Vec<TreeTerm>> {
    let rows: Vec<Term> = timing::db(
        sqlx::query_as(
            "SELECT t.id, t.parent_id, t.name, t.weight,
                    coalesce(c.n, 0) AS items
               FROM term t
               LEFT JOIN (SELECT term_id, count(*) AS n FROM content_item_term
                           WHERE term_id IN (SELECT id FROM term WHERE vocabulary_id = $1)
                           GROUP BY term_id) c ON c.term_id = t.id
              WHERE t.vocabulary_id = $1
              ORDER BY t.weight, t.name",
        )
        .bind(vocabulary)
        .fetch_all(conn),
    )
    .await?;
    Ok(order_tree(rows, |t| t.id, |t| t.parent_id)
        .into_iter()
        .map(|(term, depth)| TreeTerm { term, depth })
        .collect())
}

/// Puts rows already sorted by sibling order into depth-first tree order. Rows whose parent is
/// missing are treated as top level.
pub fn order_tree<T>(
    rows: Vec<T>,
    id: impl Fn(&T) -> Uuid,
    parent: impl Fn(&T) -> Option<Uuid>,
) -> Vec<(T, usize)> {
    let ids: HashSet<Uuid> = rows.iter().map(&id).collect();
    let mut children: HashMap<Option<Uuid>, Vec<usize>> = HashMap::new();
    for (i, r) in rows.iter().enumerate() {
        let p = parent(r).filter(|p| ids.contains(p));
        children.entry(p).or_default().push(i);
    }
    let mut order = Vec::with_capacity(rows.len());
    let mut seen = HashSet::new();
    let mut stack: Vec<(usize, usize)> = children
        .get(&None)
        .map(|c| c.iter().rev().map(|&i| (i, 0)).collect())
        .unwrap_or_default();
    while let Some((i, depth)) = stack.pop() {
        if !seen.insert(i) {
            continue;
        }
        order.push((i, depth));
        if let Some(c) = children.get(&Some(id(&rows[i]))) {
            stack.extend(c.iter().rev().map(|&j| (j, depth + 1)));
        }
    }
    // Anything in a cycle (shouldn't happen): at the end, top level.
    for i in 0..rows.len() {
        if !seen.contains(&i) {
            order.push((i, 0));
        }
    }
    let mut slots: Vec<Option<T>> = rows.into_iter().map(Some).collect();
    order
        .into_iter()
        .filter_map(|(i, d)| slots[i].take().map(|t| (t, d)))
        .collect()
}

/// One row of a reorder: where the person wants it.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Placement {
    pub id: Uuid,
    #[serde(default)]
    pub parent_id: Option<Uuid>,
    /// 1-based position among its new siblings.
    pub position: usize,
}

/// Works out every row's parent and weight from the chosen placements, given the rows in their
/// current tree order. Rows keep their current order unless a new position is chosen; ties go
/// to the row that was first. `max_depth` limits nesting (0: no nesting, 1: one level).
pub fn arrange(
    current: &[(Uuid, Option<Uuid>)],
    chosen: &[Placement],
    max_depth: Option<usize>,
) -> std::result::Result<Vec<(Uuid, Option<Uuid>, i32)>, String> {
    let index: HashMap<Uuid, usize> = current
        .iter()
        .enumerate()
        .map(|(i, (id, _))| (*id, i))
        .collect();
    let mut parent: HashMap<Uuid, Option<Uuid>> = current.iter().cloned().collect();
    let mut pos: HashMap<Uuid, usize> = HashMap::new();
    for p in chosen {
        if !index.contains_key(&p.id) {
            return Err(
                "One of the rows is no longer there. Reload the page and try again.".into(),
            );
        }
        if let Some(par) = p.parent_id
            && !index.contains_key(&par)
        {
            return Err(
                "A chosen parent is no longer there. Reload the page and try again.".into(),
            );
        }
        parent.insert(p.id, p.parent_id);
        pos.insert(p.id, p.position.max(1));
    }
    // No row may sit under itself.
    for (id, _) in current {
        let mut at = parent[id];
        let mut depth = 0;
        while let Some(p) = at {
            if p == *id {
                return Err("A row can't go under itself or under one of its own rows.".into());
            }
            depth += 1;
            if depth > current.len() {
                return Err("The rows would go round in a circle.".into());
            }
            at = parent[&p];
        }
        if let Some(max) = max_depth
            && depth > max
        {
            return Err(if max == 1 {
                "Links can go one level deep: put this one under a top-level link.".into()
            } else {
                format!("Rows can go {max} levels deep.")
            });
        }
    }
    let mut groups: HashMap<Option<Uuid>, Vec<Uuid>> = HashMap::new();
    for (id, _) in current {
        groups.entry(parent[id]).or_default().push(*id);
    }
    let mut out = Vec::with_capacity(current.len());
    for (par, ids) in groups {
        // Same rule as the field order on S02: rows that stay keep their order; moved rows are
        // put at their chosen position.
        let mut stayed = Vec::new();
        let mut moved = Vec::new();
        for (k, id) in ids.iter().enumerate() {
            match pos.get(id) {
                Some(&p) if p != k + 1 => moved.push((p, index[id], *id)),
                _ => stayed.push(*id),
            }
        }
        moved.sort();
        for (p, _, id) in moved {
            let at = (p - 1).min(stayed.len());
            stayed.insert(at, id);
        }
        for (w, id) in stayed.into_iter().enumerate() {
            out.push((id, par, w as i32));
        }
    }
    Ok(out)
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct TermInput {
    pub name: String,
    #[serde(default)]
    pub parent_id: Option<Uuid>,
}

fn check_term_name(name: &str) -> Result<()> {
    let n = name.trim();
    if n.is_empty() {
        return Err(Problem::validation(vec![FieldError::new(
            "name",
            "required",
            "Give the term a name.",
        )]));
    }
    if n.chars().count() > 120 {
        return Err(Problem::validation(vec![FieldError::new(
            "name",
            "max_length",
            "Keep the name to 120 characters or fewer.",
        )]));
    }
    Ok(())
}

#[derive(sqlx::FromRow)]
struct TermRow {
    vocabulary_id: Uuid,
    parent_id: Option<Uuid>,
    name: String,
}

async fn term_row(conn: &mut PgConnection, site: Uuid, id: Uuid) -> Result<TermRow> {
    timing::db(
        sqlx::query_as(
            "SELECT t.vocabulary_id, t.parent_id, t.name FROM term t
               JOIN vocabulary v ON v.id = t.vocabulary_id
              WHERE t.id = $1 AND v.site_id = $2",
        )
        .bind(id)
        .bind(site)
        .fetch_optional(conn),
    )
    .await?
    .ok_or_else(|| Problem::not_found("Term"))
}

async fn check_parent(
    conn: &mut PgConnection,
    vocabulary: Uuid,
    parent: Option<Uuid>,
) -> Result<()> {
    if let Some(p) = parent {
        let ok: bool = timing::db(
            sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM term WHERE id = $1 AND vocabulary_id = $2)",
            )
            .bind(p)
            .bind(vocabulary)
            .fetch_one(conn),
        )
        .await?;
        if !ok {
            return Err(Problem::validation(vec![FieldError::new(
                "parent_id",
                "unknown",
                "The parent must be a term in the same taxonomy.",
            )]));
        }
    }
    Ok(())
}

/// Adds a term at the end of its siblings.
pub async fn add_term(
    conn: &mut PgConnection,
    site: Uuid,
    actor: &Actor,
    vocabulary: &str,
    input: TermInput,
) -> Result<(Term, Purge)> {
    actor.require(PERMISSION)?;
    let v = get(conn, site, vocabulary).await?;
    check_term_name(&input.name)?;
    check_parent(conn, v.id, input.parent_id).await?;
    let id = Uuid::now_v7();
    timing::db(
        sqlx::query(
            "INSERT INTO term (id, vocabulary_id, parent_id, name, weight)
             VALUES ($1, $2, $3, $4,
                     coalesce((SELECT max(weight) + 1 FROM term
                                WHERE vocabulary_id = $2 AND parent_id IS NOT DISTINCT FROM $3), 0))",
        )
        .bind(id)
        .bind(v.id)
        .bind(input.parent_id)
        .bind(input.name.trim())
        .execute(&mut *conn),
    )
    .await?;
    audit::record(
        conn,
        actor.id,
        "term.create",
        "term",
        id,
        None,
        Some(serde_json::json!({"name": input.name.trim(), "vocabulary": vocabulary})),
    )
    .await?;
    // A new term carries no items yet, so no page changes until content uses it (and that
    // publish invalidates its listings).
    let purge = Purge::default();
    Ok((
        Term {
            id,
            parent_id: input.parent_id,
            name: input.name.trim().to_owned(),
            weight: 0,
            items: 0,
        },
        purge,
    ))
}

/// The term and every term above it.
async fn ancestors(conn: &mut PgConnection, id: Uuid) -> Result<Vec<Uuid>> {
    Ok(timing::db(
        sqlx::query_scalar(
            "WITH RECURSIVE up(id, parent_id, n) AS (
                 SELECT id, parent_id, 0 FROM term WHERE id = $1
                 UNION ALL
                 SELECT t.id, t.parent_id, up.n + 1 FROM term t JOIN up ON t.id = up.parent_id
                  WHERE up.n < 64)
             SELECT id FROM up",
        )
        .bind(id)
        .fetch_all(conn),
    )
    .await?)
}

/// The terms and every term under them (for "Topic is Permits", which includes Building).
pub async fn with_descendants(conn: &mut PgConnection, ids: &[Uuid]) -> Result<Vec<Uuid>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    Ok(timing::db(
        sqlx::query_scalar(
            "WITH RECURSIVE down(id, n) AS (
                 SELECT id, 0 FROM term WHERE id = ANY ($1)
                 UNION ALL
                 SELECT t.id, down.n + 1 FROM term t JOIN down ON t.parent_id = down.id
                  WHERE down.n < 64)
             SELECT DISTINCT id FROM down",
        )
        .bind(ids)
        .fetch_all(conn),
    )
    .await?)
}

/// Renames a term and, when `parent_id` is given in `move_to`, moves it to the end of its new
/// siblings.
pub async fn update_term(
    conn: &mut PgConnection,
    site: Uuid,
    actor: &Actor,
    id: Uuid,
    name: Option<&str>,
    move_to: Option<Option<Uuid>>,
) -> Result<Purge> {
    actor.require(PERMISSION)?;
    let t = term_row(conn, site, id).await?;
    let mut purge = Purge::default();
    if let Some(n) = name
        && n.trim() != t.name
    {
        check_term_name(n)?;
        timing::db(
            sqlx::query("UPDATE term SET name = $2, updated_at = now() WHERE id = $1")
                .bind(id)
                .bind(n.trim())
                .execute(&mut *conn),
        )
        .await?;
        audit::record(
            conn,
            actor.id,
            "term.update",
            "term",
            id,
            Some(serde_json::json!({"name": t.name})),
            Some(serde_json::json!({"name": n.trim()})),
        )
        .await?;
        purge.extend(invalidate_terms(conn, &[id]).await?);
    }
    if let Some(parent) = move_to
        && parent != t.parent_id
    {
        check_parent(conn, t.vocabulary_id, parent).await?;
        if let Some(p) = parent
            && ancestors(conn, p).await?.contains(&id)
        {
            return Err(Problem::validation(vec![FieldError::new(
                "parent_id",
                "cycle",
                "A term can't go under itself or under one of its own terms.",
            )]));
        }
        let mut keys = ancestors(conn, id).await?;
        timing::db(
            sqlx::query(
                "UPDATE term SET parent_id = $2, updated_at = now(),
                        weight = coalesce((SELECT max(weight) + 1 FROM term
                                            WHERE vocabulary_id = $3 AND parent_id IS NOT DISTINCT FROM $2), 0)
                  WHERE id = $1",
            )
            .bind(id)
            .bind(parent)
            .bind(t.vocabulary_id)
            .execute(&mut *conn),
        )
        .await?;
        if let Some(p) = parent {
            keys.extend(ancestors(conn, p).await?);
        }
        purge.extend(invalidate_terms(conn, &keys).await?);
    }
    Ok(purge)
}

/// Sets every term's parent and order at once (S08's Save, or the API's `term-order`), and
/// renames any in `names`.
pub async fn arrange_terms(
    conn: &mut PgConnection,
    site: Uuid,
    actor: &Actor,
    vocabulary: &str,
    chosen: &[Placement],
    names: &[(Uuid, String)],
) -> Result<Purge> {
    actor.require(PERMISSION)?;
    let v = get(conn, site, vocabulary).await?;
    let current: Vec<(Uuid, Option<Uuid>)> = tree(conn, v.id)
        .await?
        .into_iter()
        .map(|t| (t.term.id, t.term.parent_id))
        .collect();
    let placed = arrange(&current, chosen, None)
        .map_err(|m| Problem::validation(vec![FieldError::new("placements", "placement", m)]))?;
    let before: HashMap<Uuid, Option<Uuid>> = current.iter().cloned().collect();
    let mut touched = Vec::new();
    for (id, parent, _) in &placed {
        if before.get(id) != Some(parent) {
            touched.push(*id);
            if let Some(p) = before.get(id).copied().flatten() {
                touched.push(p);
            }
            if let Some(p) = parent {
                touched.push(*p);
            }
        }
    }
    let ids: Vec<Uuid> = placed.iter().map(|p| p.0).collect();
    let parents: Vec<Option<Uuid>> = placed.iter().map(|p| p.1).collect();
    let weights: Vec<i32> = placed.iter().map(|p| p.2).collect();
    timing::db(
        sqlx::query(
            "UPDATE term t SET parent_id = x.parent_id, weight = x.weight, updated_at = now()
               FROM unnest($1::uuid[], $2::uuid[], $3::int[]) AS x(id, parent_id, weight)
              WHERE t.id = x.id AND t.vocabulary_id = $4
                AND (t.parent_id IS DISTINCT FROM x.parent_id OR t.weight <> x.weight)",
        )
        .bind(&ids)
        .bind(&parents)
        .bind(&weights)
        .bind(v.id)
        .execute(&mut *conn),
    )
    .await?;
    let mut purge = Purge::default();
    for (id, name) in names {
        if !before.contains_key(id) {
            continue;
        }
        purge.extend(update_term(conn, site, actor, *id, Some(name), None).await?);
    }
    if !touched.is_empty() {
        let mut keys = Vec::new();
        for id in touched {
            keys.extend(ancestors(conn, id).await?);
        }
        keys.sort();
        keys.dedup();
        purge.extend(invalidate_terms(conn, &keys).await?);
        audit::record(
            conn,
            actor.id,
            "vocabulary.arrange",
            "vocabulary",
            vocabulary,
            None,
            None,
        )
        .await?;
    }
    Ok(purge)
}

/// Deletes a term. Its children move up to its parent.
pub async fn delete_term(
    conn: &mut PgConnection,
    site: Uuid,
    actor: &Actor,
    id: Uuid,
) -> Result<Purge> {
    actor.require(PERMISSION)?;
    let t = term_row(conn, site, id).await?;
    let keys = ancestors(conn, id).await?;
    timing::db(
        sqlx::query("UPDATE term SET parent_id = $2 WHERE parent_id = $1")
            .bind(id)
            .bind(t.parent_id)
            .execute(&mut *conn),
    )
    .await?;
    timing::db(
        sqlx::query("DELETE FROM term WHERE id = $1")
            .bind(id)
            .execute(&mut *conn),
    )
    .await?;
    audit::record(
        conn,
        actor.id,
        "term.delete",
        "term",
        id,
        Some(serde_json::json!({"name": t.name})),
        None,
    )
    .await?;
    invalidate_terms(conn, &keys).await
}

/// Term names by id (for rendering), with their taxonomy's machine name.
pub async fn names(conn: &mut PgConnection, ids: &[Uuid]) -> Result<HashMap<Uuid, String>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<(Uuid, String)> = timing::db(
        sqlx::query_as(
            "SELECT t.id, t.name FROM term t JOIN vocabulary v ON v.id = t.vocabulary_id
              WHERE t.id = ANY ($1) AND v.site_id = COALESCE($2::uuid, site_only())",
        )
        .bind(ids)
        .bind(crate::sites::current())
        .fetch_all(conn),
    )
    .await?;
    Ok(rows.into_iter().collect())
}

/// Every term of the site, in tree order with its taxonomy's label, for pickers.
pub async fn all_terms(conn: &mut PgConnection, site: Uuid) -> Result<Vec<(String, TreeTerm)>> {
    let vocabs: Vec<(Uuid, String)> = timing::db(
        sqlx::query_as("SELECT id, label FROM vocabulary WHERE site_id = $1 ORDER BY label")
            .bind(site)
            .fetch_all(&mut *conn),
    )
    .await?;
    let mut out = Vec::new();
    for (id, label) in vocabs {
        for t in tree(conn, id).await? {
            out.push((label.clone(), t));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    #[test]
    fn machine_names() {
        assert_eq!(machine("Good news"), "good_news");
        assert_eq!(machine("  2024 Budget! "), "budget");
        assert_eq!(machine("Départements"), "d_partements");
    }

    #[test]
    fn tree_order_is_depth_first() {
        let rows = vec![
            (u(1), None),
            (u(2), Some(u(1))),
            (u(3), None),
            (u(4), Some(u(2))),
        ];
        let order: Vec<(u128, usize)> = order_tree(rows, |r| r.0, |r| r.1)
            .into_iter()
            .map(|(r, d)| (r.0.as_u128(), d))
            .collect();
        assert_eq!(order, vec![(1, 0), (2, 1), (4, 2), (3, 0)]);
    }

    #[test]
    fn arrange_moves_and_nests() {
        let cur = vec![(u(1), None), (u(2), Some(u(1))), (u(3), None), (u(4), None)];
        // Move 4 to the top, and 3 under 1 at the first position.
        let out = arrange(
            &cur,
            &[
                Placement {
                    id: u(4),
                    parent_id: None,
                    position: 1,
                },
                Placement {
                    id: u(3),
                    parent_id: Some(u(1)),
                    position: 1,
                },
            ],
            None,
        )
        .unwrap();
        let mut out: Vec<(u128, Option<u128>, i32)> = out
            .into_iter()
            .map(|(a, b, c)| (a.as_u128(), b.map(|x| x.as_u128()), c))
            .collect();
        out.sort();
        assert_eq!(
            out,
            vec![(1, None, 1), (2, Some(1), 1), (3, Some(1), 0), (4, None, 0)]
        );
    }

    #[test]
    fn arrange_refuses_cycles_and_depth() {
        let cur = vec![(u(1), None), (u(2), Some(u(1)))];
        assert!(
            arrange(
                &cur,
                &[Placement {
                    id: u(1),
                    parent_id: Some(u(2)),
                    position: 1
                }],
                None
            )
            .is_err()
        );
        let cur = vec![(u(1), None), (u(2), Some(u(1))), (u(3), None)];
        assert!(
            arrange(
                &cur,
                &[Placement {
                    id: u(3),
                    parent_id: Some(u(2)),
                    position: 1
                }],
                Some(1)
            )
            .is_err()
        );
    }
}
