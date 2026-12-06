//! M05 collections: files grouped by topic or department ("Harbor", "Town Hall"). A file can be
//! in any number of collections; deleting a collection keeps its files.
//!
//! Who may add files to a collection (and take them out): site administrators always, plus the
//! roles and people or agents in its access list. An empty list reads "Admins only". A new
//! collection lets its maker add, unless the maker is an administrator. Changing the list needs
//! `settings.change`.
//!
//! | Operation | Permission |
//! |---|---|
//! | list, get | `media.view` |
//! | create, rename | `media.edit` (rename: and may add to it) |
//! | change who can add | `settings.change` |
//! | delete | `media.delete`, and may add to it |
//! | add or remove files | `media.edit`, and may add to it |

use super::service::Result;
use crate::auth::permissions as perm;
use crate::content::error::FieldError;
use crate::content::{Actor, Problem, audit};
use crate::timing;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

/// The longest name, in characters.
pub const NAME_MAX: usize = 80;

/// One collection, as M05 lists it.
#[derive(Clone, Debug, Serialize)]
pub struct Collection {
    pub id: Uuid,
    pub name: String,
    pub item_count: i64,
    /// Roles and people or agents who can add, besides administrators.
    pub can_add: Vec<Grant>,
    /// "Editors, Permit Desk agent", or "Admins only".
    pub can_add_words: String,
    /// The signed-in actor may add files to it.
    pub you_can_add: bool,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    pub updated_by: Option<Uuid>,
    /// Who changed it last, or "".
    pub updated_by_name: String,
}

/// One entry in a collection's access list.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Grant {
    Role {
        id: Uuid,
        #[serde(default, skip_deserializing)]
        name: String,
    },
    Principal {
        id: Uuid,
        #[serde(default, skip_deserializing)]
        name: String,
    },
}

/// A role in words that can't be read as a person: "Editor" → "Editors".
pub fn role_plural(name: &str) -> String {
    let n = name.trim();
    let last = n.rsplit(' ').next().unwrap_or(n).to_lowercase();
    let uncounted = ["staff", "team", "people", "personnel", "council", "board"];
    if n.is_empty() || n.ends_with('s') || uncounted.contains(&last.as_str()) {
        return n.to_string();
    }
    let mut chars = n.chars().rev();
    match (chars.next(), chars.next()) {
        (Some('y'), Some(c)) if !"aeiou".contains(c) => format!("{}ies", &n[..n.len() - 1]),
        (Some('h'), Some('c' | 's')) | (Some('x'), _) => format!("{n}es"),
        _ => format!("{n}s"),
    }
}

#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    name: String,
    item_count: i64,
    updated_at: chrono::DateTime<chrono::Utc>,
    updated_by: Option<Uuid>,
    updated_by_name: String,
}

#[derive(sqlx::FromRow)]
struct AccessRow {
    collection_id: Uuid,
    role_id: Option<Uuid>,
    principal_id: Option<Uuid>,
    name: String,
}

async fn site(conn: &mut PgConnection) -> Result<Uuid> {
    crate::content::items::current_site(conn).await
}

/// A site administrator: every permission.
fn is_admin(actor: &Actor) -> bool {
    actor.can(perm::ALL)
}

const SELECT: &str = "SELECT c.id, c.name,
        (SELECT count(*) FROM media_collection_item i WHERE i.collection_id = c.id) AS item_count,
        c.updated_at, c.updated_by,
        coalesce((SELECT nullif(name, '') FROM person WHERE id = c.updated_by),
                 (SELECT name FROM agent WHERE id = c.updated_by), '') AS updated_by_name
   FROM media_collection c";

/// The roles the actor holds on this site (for "may add"): a role held on another site gives
/// nothing here.
async fn roles_of(conn: &mut PgConnection, actor: &Actor) -> Result<Vec<Uuid>> {
    Ok(timing::db(
        sqlx::query_scalar(
            "SELECT role_id FROM principal_role
              WHERE principal_id = $1 AND site_id IS NOT DISTINCT FROM COALESCE($2::uuid, site_only())",
        )
        .bind(actor.id)
        .bind(crate::sites::current())
        .fetch_all(&mut *conn),
    )
    .await?)
}

async fn access(conn: &mut PgConnection, ids: &[Uuid]) -> Result<Vec<AccessRow>> {
    Ok(timing::db(
        sqlx::query_as(
            "SELECT a.collection_id, a.role_id, a.principal_id,
                    coalesce(r.name, nullif(p.name, ''), g.name, '') AS name
               FROM media_collection_access a
               LEFT JOIN role r ON r.id = a.role_id
               LEFT JOIN person p ON p.id = a.principal_id
               LEFT JOIN agent g ON g.id = a.principal_id
              WHERE a.collection_id = ANY ($1)
              ORDER BY a.role_id IS NULL, 4",
        )
        .bind(ids)
        .fetch_all(&mut *conn),
    )
    .await?)
}

async fn assemble(
    conn: &mut PgConnection,
    actor: &Actor,
    rows: Vec<Row>,
) -> Result<Vec<Collection>> {
    let ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
    let acc = access(conn, &ids).await?;
    let roles = if is_admin(actor) {
        Vec::new()
    } else {
        roles_of(conn, actor).await?
    };
    Ok(rows
        .into_iter()
        .map(|r| {
            let mine: Vec<&AccessRow> = acc.iter().filter(|a| a.collection_id == r.id).collect();
            let can_add: Vec<Grant> = mine
                .iter()
                .map(|a| match (a.role_id, a.principal_id) {
                    (Some(id), _) => Grant::Role {
                        id,
                        name: a.name.clone(),
                    },
                    (None, id) => Grant::Principal {
                        id: id.unwrap_or_default(),
                        name: a.name.clone(),
                    },
                })
                .collect();
            let you_can_add = is_admin(actor)
                || mine.iter().any(|a| {
                    a.principal_id == Some(actor.id)
                        || a.role_id.is_some_and(|id| roles.contains(&id))
                });
            let can_add_words = if can_add.is_empty() {
                "Admins only".to_string()
            } else {
                can_add
                    .iter()
                    .map(|g| match g {
                        Grant::Role { name, .. } => role_plural(name),
                        Grant::Principal { name, .. } => name.clone(),
                    })
                    .filter(|n| !n.is_empty())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            Collection {
                id: r.id,
                name: r.name,
                item_count: r.item_count,
                can_add,
                can_add_words,
                you_can_add,
                updated_at: r.updated_at,
                updated_by: r.updated_by,
                updated_by_name: r.updated_by_name,
            }
        })
        .collect())
}

/// `media.collections.list`: every collection, by name.
pub async fn list(db: &PgPool, actor: &Actor) -> Result<Vec<Collection>> {
    actor.require(perm::MEDIA_VIEW)?;
    let mut conn = db.acquire().await?;
    let site = site(&mut conn).await?;
    let rows: Vec<Row> = timing::db(
        sqlx::query_as(&format!(
            "{SELECT} WHERE c.site_id = $1 ORDER BY lower(c.name), c.id"
        ))
        .bind(site)
        .fetch_all(&mut *conn),
    )
    .await?;
    assemble(&mut conn, actor, rows).await
}

/// Names only, by name: the library's and the picker's filter.
pub async fn names(db: &PgPool, actor: &Actor) -> Result<Vec<(Uuid, String)>> {
    actor.require(perm::MEDIA_VIEW)?;
    let mut conn = db.acquire().await?;
    let site = site(&mut conn).await?;
    Ok(timing::db(
        sqlx::query_as(
            "SELECT id, name FROM media_collection WHERE site_id = $1 ORDER BY lower(name), id",
        )
        .bind(site)
        .fetch_all(&mut *conn),
    )
    .await?)
}

/// One collection of this site; another site's is a missing one. Every change loads it here
/// first, in its transaction, so the writes after it by id stay on this site.
async fn load(conn: &mut PgConnection, actor: &Actor, id: Uuid) -> Result<Collection> {
    let row: Row = timing::db(
        sqlx::query_as(&format!(
            "{SELECT} WHERE c.id = $1 AND c.site_id = COALESCE($2::uuid, site_only())"
        ))
        .bind(id)
        .bind(crate::sites::current())
        .fetch_optional(&mut *conn),
    )
    .await?
    .ok_or_else(|| Problem::not_found("Collection"))?;
    Ok(assemble(conn, actor, vec![row]).await?.remove(0))
}

/// `media.collections.get`: one collection.
pub async fn get(db: &PgPool, actor: &Actor, id: Uuid) -> Result<Collection> {
    actor.require(perm::MEDIA_VIEW)?;
    load(&mut *db.acquire().await?, actor, id).await
}

/// The collections a file is in, by name (M03).
pub async fn of_media(db: &PgPool, actor: &Actor, media_id: Uuid) -> Result<Vec<Collection>> {
    actor.require(perm::MEDIA_VIEW)?;
    let mut conn = db.acquire().await?;
    let rows: Vec<Row> = timing::db(
        sqlx::query_as(&format!(
            "{SELECT} WHERE c.id IN (SELECT collection_id FROM media_collection_item WHERE media_id = $1)
                AND c.site_id = COALESCE($2::uuid, site_only())
              ORDER BY lower(c.name), c.id"
        ))
        .bind(media_id)
        .bind(crate::sites::current())
        .fetch_all(&mut *conn),
    )
    .await?;
    assemble(&mut conn, actor, rows).await
}

fn may_add(c: &Collection) -> Result<()> {
    if c.you_can_add {
        Ok(())
    } else {
        Err(Problem::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "You cannot change this collection",
        )
        .detail(format!(
            "Only {} can add files to {} or change it. Ask a site administrator.",
            if c.can_add.is_empty() {
                "administrators".to_string()
            } else {
                c.can_add_words.clone()
            },
            c.name
        )))
    }
}

/// Trimmed, one line, 1 to 80 characters, not taken by another collection.
async fn check_name(
    conn: &mut PgConnection,
    site: Uuid,
    name: &str,
    except: Option<Uuid>,
) -> Result<String> {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() {
        return Err(Problem::validation(vec![FieldError::new(
            "name",
            "required",
            "Give the collection a name.",
        )]));
    }
    if name.chars().count() > NAME_MAX {
        return Err(Problem::validation(vec![FieldError::new(
            "name",
            "too_long",
            format!("Use at most {NAME_MAX} characters."),
        )]));
    }
    let taken: bool = timing::db(
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM media_collection
                             WHERE site_id = $1 AND lower(name) = lower($2) AND id IS DISTINCT FROM $3)",
        )
        .bind(site)
        .bind(&name)
        .bind(except)
        .fetch_one(&mut *conn),
    )
    .await?;
    if taken {
        return Err(Problem::validation(vec![FieldError::new(
            "name",
            "taken",
            format!("There is already a collection called {name}."),
        )]));
    }
    Ok(name)
}

/// Replace the access list, checking each role and principal exists.
async fn set_access(conn: &mut PgConnection, id: Uuid, grants: &[Grant]) -> Result<()> {
    timing::db(
        sqlx::query("DELETE FROM media_collection_access WHERE collection_id = $1")
            .bind(id)
            .execute(&mut *conn),
    )
    .await?;
    for g in grants {
        let (role, principal, exists_sql) = match g {
            Grant::Role { id, .. } => (
                Some(*id),
                None,
                "SELECT EXISTS (SELECT 1 FROM role WHERE id = $1)",
            ),
            Grant::Principal { id, .. } => (
                None,
                Some(*id),
                "SELECT EXISTS (SELECT 1 FROM principal WHERE id = $1)",
            ),
        };
        let gid = role.or(principal).unwrap_or_default();
        let ok: bool = timing::db(
            sqlx::query_scalar(exists_sql)
                .bind(gid)
                .fetch_one(&mut *conn),
        )
        .await?;
        if !ok {
            return Err(Problem::validation(vec![FieldError::new(
                "can_add",
                "unknown",
                format!("There is no role, person or agent with id {gid}."),
            )]));
        }
        timing::db(
            sqlx::query(
                "INSERT INTO media_collection_access (collection_id, role_id, principal_id)
                 VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
            )
            .bind(id)
            .bind(role)
            .bind(principal)
            .execute(&mut *conn),
        )
        .await?;
    }
    Ok(())
}

/// `media.collections.create` input.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CreateInput {
    pub name: String,
    /// Who can add besides administrators. Leave out: the maker (or "Admins only" when an
    /// administrator makes it). Setting it needs `settings.change`.
    pub can_add: Option<Vec<Grant>>,
}

/// `media.collections.create`.
pub async fn create(db: &PgPool, actor: &Actor, input: CreateInput) -> Result<Collection> {
    actor.require(perm::MEDIA_EDIT)?;
    if input.can_add.is_some() {
        actor.require(perm::SETTINGS_CHANGE)?;
    }
    let mut tx = db.begin().await?;
    let site = site(&mut tx).await?;
    let name = check_name(&mut tx, site, &input.name, None).await?;
    let id = Uuid::now_v7();
    timing::db(
        sqlx::query(
            "INSERT INTO media_collection (id, site_id, name, created_by, updated_by)
             VALUES ($1, $2, $3, $4, $4)",
        )
        .bind(id)
        .bind(site)
        .bind(&name)
        .bind(actor.id)
        .execute(&mut *tx),
    )
    .await?;
    let grants = match input.can_add {
        Some(g) => g,
        None if is_admin(actor) => Vec::new(),
        None => {
            let known: bool = timing::db(
                sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM principal WHERE id = $1)")
                    .bind(actor.id)
                    .fetch_one(&mut *tx),
            )
            .await?;
            if known {
                vec![Grant::Principal {
                    id: actor.id,
                    name: String::new(),
                }]
            } else {
                Vec::new()
            }
        }
    };
    set_access(&mut tx, id, &grants).await?;
    audit::record(
        &mut tx,
        actor.id,
        "media_collection.create",
        "media_collection",
        id,
        None,
        Some(json!({"name": name})),
    )
    .await?;
    let c = load(&mut tx, actor, id).await?;
    tx.commit().await?;
    Ok(c)
}

/// `media.collections.update` input. Only what you send changes.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UpdateInput {
    pub name: Option<String>,
    /// Replaces the list. Needs `settings.change`.
    pub can_add: Option<Vec<Grant>>,
}

/// `media.collections.update`: rename, or change who can add.
pub async fn update(
    db: &PgPool,
    actor: &Actor,
    id: Uuid,
    input: UpdateInput,
) -> Result<Collection> {
    actor.require(perm::MEDIA_EDIT)?;
    if input.can_add.is_some() {
        actor.require(perm::SETTINGS_CHANGE)?;
    }
    let mut tx = db.begin().await?;
    let before = load(&mut tx, actor, id).await?;
    if input.can_add.is_none() {
        may_add(&before)?;
    }
    let site = site(&mut tx).await?;
    if let Some(n) = &input.name {
        let name = check_name(&mut tx, site, n, Some(id)).await?;
        timing::db(
            sqlx::query(
                "UPDATE media_collection SET name = $2, updated_by = $3, updated_at = now() WHERE id = $1",
            )
            .bind(id)
            .bind(&name)
            .bind(actor.id)
            .execute(&mut *tx),
        )
        .await?;
    }
    if let Some(g) = &input.can_add {
        set_access(&mut tx, id, g).await?;
        timing::db(
            sqlx::query(
                "UPDATE media_collection SET updated_by = $2, updated_at = now() WHERE id = $1",
            )
            .bind(id)
            .bind(actor.id)
            .execute(&mut *tx),
        )
        .await?;
    }
    let after = load(&mut tx, actor, id).await?;
    audit::record(
        &mut tx,
        actor.id,
        "media_collection.update",
        "media_collection",
        id,
        Some(json!({"name": before.name, "can_add": before.can_add_words})),
        Some(json!({"name": after.name, "can_add": after.can_add_words})),
    )
    .await?;
    tx.commit().await?;
    Ok(after)
}

/// `media.collections.delete`: the collection goes; its files stay in the library.
pub async fn delete(db: &PgPool, actor: &Actor, id: Uuid) -> Result<Collection> {
    actor.require(perm::MEDIA_DELETE)?;
    let mut tx = db.begin().await?;
    let c = load(&mut tx, actor, id).await?;
    may_add(&c)?;
    timing::db(
        sqlx::query("DELETE FROM media_collection WHERE id = $1")
            .bind(id)
            .execute(&mut *tx),
    )
    .await?;
    audit::record(
        &mut tx,
        actor.id,
        "media_collection.delete",
        "media_collection",
        id,
        Some(json!({"name": c.name, "items": c.item_count})),
        None,
    )
    .await?;
    tx.commit().await?;
    Ok(c)
}

/// `media.collections.add_items` / `remove_items` input.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ItemsInput {
    pub media_ids: Vec<Uuid>,
}

/// How many files a change touched.
#[derive(Clone, Debug, Serialize)]
pub struct Changed {
    pub changed: u64,
    pub collection: Collection,
}

const MAX_ITEMS: usize = 500;

fn check_items(ids: &[Uuid]) -> Result<()> {
    if ids.is_empty() {
        return Err(Problem::validation(vec![FieldError::new(
            "media_ids",
            "required",
            "Choose at least one file.",
        )]));
    }
    if ids.len() > MAX_ITEMS {
        return Err(Problem::validation(vec![FieldError::new(
            "media_ids",
            "too_many",
            format!("Send at most {MAX_ITEMS} files at a time."),
        )]));
    }
    Ok(())
}

/// `media.collections.add_items`: files already in it are skipped.
pub async fn add_items(db: &PgPool, actor: &Actor, id: Uuid, input: ItemsInput) -> Result<Changed> {
    change_items(db, actor, id, input, true).await
}

/// `media.collections.remove_items`: the files stay in the library.
pub async fn remove_items(
    db: &PgPool,
    actor: &Actor,
    id: Uuid,
    input: ItemsInput,
) -> Result<Changed> {
    change_items(db, actor, id, input, false).await
}

async fn change_items(
    db: &PgPool,
    actor: &Actor,
    id: Uuid,
    input: ItemsInput,
    add: bool,
) -> Result<Changed> {
    actor.require(perm::MEDIA_EDIT)?;
    check_items(&input.media_ids)?;
    let mut tx = db.begin().await?;
    let c = load(&mut tx, actor, id).await?;
    may_add(&c)?;
    let site = site(&mut tx).await?;
    let n = if add {
        let found: i64 = timing::db(
            sqlx::query_scalar("SELECT count(*) FROM media WHERE id = ANY ($1) AND site_id = $2")
                .bind(&input.media_ids)
                .bind(site)
                .fetch_one(&mut *tx),
        )
        .await?;
        let mut unique = input.media_ids.clone();
        unique.sort();
        unique.dedup();
        if found != unique.len() as i64 {
            return Err(Problem::not_found("Media"));
        }
        timing::db(
            sqlx::query(
                "INSERT INTO media_collection_item (collection_id, media_id, added_by)
                 SELECT $1, m, $3 FROM unnest($2::uuid[]) AS m
                 ON CONFLICT DO NOTHING",
            )
            .bind(id)
            .bind(&unique)
            .bind(actor.id)
            .execute(&mut *tx),
        )
        .await?
        .rows_affected()
    } else {
        timing::db(
            sqlx::query(
                "DELETE FROM media_collection_item WHERE collection_id = $1 AND media_id = ANY ($2)",
            )
            .bind(id)
            .bind(&input.media_ids)
            .execute(&mut *tx),
        )
        .await?
        .rows_affected()
    };
    if n > 0 {
        timing::db(
            sqlx::query(
                "UPDATE media_collection SET updated_by = $2, updated_at = now() WHERE id = $1",
            )
            .bind(id)
            .bind(actor.id)
            .execute(&mut *tx),
        )
        .await?;
        audit::record(
            &mut tx,
            actor.id,
            if add {
                "media_collection.add_items"
            } else {
                "media_collection.remove_items"
            },
            "media_collection",
            id,
            None,
            Some(json!({"name": c.name, "media_ids": input.media_ids, "changed": n})),
        )
        .await?;
    }
    let collection = load(&mut tx, actor, id).await?;
    tx.commit().await?;
    Ok(Changed {
        changed: n,
        collection,
    })
}

#[cfg(test)]
mod plural_tests {
    #[test]
    fn roles_read_as_groups() {
        use super::role_plural;
        assert_eq!(role_plural("Editor"), "Editors");
        assert_eq!(role_plural("Site administrator"), "Site administrators");
        assert_eq!(role_plural("Parks staff"), "Parks staff");
        assert_eq!(role_plural("Publishers"), "Publishers");
        assert_eq!(role_plural("Deputy"), "Deputies");
    }
}
