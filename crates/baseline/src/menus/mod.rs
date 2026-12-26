//! Menus (S09, S10): ordered trees of links to pages (content items) or addresses, one level
//! of nesting. The page frame (`theme::frame`) places them in regions.
//!
//! - A link to a page follows the page: its address is read when menus render, and only shown
//!   while the page is live.
//! - Every page that shows a menu depends on `menu:<machine name>`. Changing a menu invalidates
//!   exactly those pages. When a linked page's address or visibility changes,
//!   [`item_changed`] invalidates the menus that link to it; a publish that changes neither
//!   leaves every page alone (`menu_link.seen_path`, `seen_live`).

#[cfg(feature = "manage")]
pub mod api;
#[cfg(feature = "manage")]
pub mod ops;

use crate::content::error::{FieldError, Problem, Result};
use crate::content::render::{self, Purge};
use crate::content::{Actor, audit};
use crate::taxonomy::{self, Placement, check_names, machine, order_tree};
use crate::timing;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use uuid::Uuid;

pub use crate::permissions::STRUCTURE_CHANGE as PERMISSION;

#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct Menu {
    #[serde(skip)]
    pub id: Uuid,
    pub machine_name: String,
    pub label: String,
    pub description: String,
    pub updated_at: DateTime<Utc>,
    #[serde(skip)]
    pub updated_by: Option<Uuid>,
}

/// A row of S09.
#[derive(Clone, Debug, Serialize)]
pub struct MenuSummary {
    #[serde(flatten)]
    pub menu: Menu,
    pub links: i64,
    pub updated_by_name: String,
    /// "In the header, on every page".
    pub appears: String,
}

#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct Link {
    pub id: Uuid,
    pub parent_id: Option<Uuid>,
    pub label: String,
    pub item_id: Option<Uuid>,
    pub url: Option<String>,
    pub weight: i32,
    /// The page's title (for a page link).
    pub title: Option<String>,
    /// Where it goes now: the page's address, or the url.
    pub href: String,
    /// A page link whose page is not live is not shown to visitors.
    pub live: bool,
    /// Its title in other languages, by language code (T02): `{"es": "Servicios"}`.
    pub translations: serde_json::Value,
}

/// A link in tree order.
#[derive(Clone, Debug, Serialize)]
pub struct TreeLink {
    #[serde(flatten)]
    pub link: Link,
    pub depth: usize,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct MenuInput {
    #[serde(default)]
    pub machine_name: String,
    pub label: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct LinkInput {
    pub label: String,
    /// A page (content item) …
    #[serde(default)]
    pub item_id: Option<Uuid>,
    /// … or an address: `https://…`, `http://…`, `mailto:…`, `tel:…` or `/path`.
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub parent_id: Option<Uuid>,
    /// Its title in other languages, by code: `{"es": "Servicios"}`. Empty takes one out;
    /// languages left out keep theirs. Leave out to change none.
    #[serde(default)]
    pub translations: Option<std::collections::BTreeMap<String, String>>,
}

const MENU_COLUMNS: &str = "id, machine_name, label, description, updated_at, updated_by";

pub async fn get(conn: &mut PgConnection, site: Uuid, name: &str) -> Result<Menu> {
    timing::db(
        sqlx::query_as(&format!(
            "SELECT {MENU_COLUMNS} FROM menu WHERE site_id = $1 AND machine_name = $2"
        ))
        .bind(site)
        .bind(name)
        .fetch_optional(conn),
    )
    .await?
    .ok_or_else(|| Problem::not_found("Menu"))
}

/// Where each menu sits in the page frames, in words.
async fn placements(
    conn: &mut PgConnection,
    site: Uuid,
) -> Result<Vec<(Uuid, String, String, bool)>> {
    Ok(timing::db(
        sqlx::query_as(
            "SELECT b.menu_id, b.region, f.label, f.is_default FROM frame_block b
               JOIN page_frame f ON f.id = b.frame_id
              WHERE f.site_id = $1 AND b.menu_id IS NOT NULL
              ORDER BY f.is_default DESC, f.label, b.region",
        )
        .bind(site)
        .fetch_all(conn),
    )
    .await?)
}

fn region_words(region: &str) -> &'static str {
    match region {
        "header" => "In the header",
        "side" => "At the side",
        _ => "At the bottom",
    }
}

/// id, machine name, label, description, changed at, by, links, by whom.
type MenuRow = (
    Uuid,
    String,
    String,
    String,
    DateTime<Utc>,
    Option<Uuid>,
    i64,
    String,
);

pub async fn list(conn: &mut PgConnection, site: Uuid) -> Result<Vec<MenuSummary>> {
    let rows: Vec<MenuRow> = timing::db(
        sqlx::query_as(
            "SELECT m.id, m.machine_name, m.label, m.description, m.updated_at, m.updated_by,
                        (SELECT count(*) FROM menu_link l WHERE l.menu_id = m.id),
                        coalesce((SELECT nullif(name, '') FROM person WHERE id = m.updated_by),
                                 (SELECT name FROM agent WHERE id = m.updated_by), '')
                   FROM menu m WHERE m.site_id = $1 ORDER BY m.label",
        )
        .bind(site)
        .fetch_all(&mut *conn),
    )
    .await?;
    let places = placements(conn, site).await?;
    Ok(rows
        .into_iter()
        .map(
            |(id, machine_name, label, description, updated_at, updated_by, links, by)| {
                let here: Vec<String> = places
                    .iter()
                    .filter(|p| p.0 == id)
                    .map(|(_, region, frame, default)| {
                        if *default {
                            format!("{}, on every page", region_words(region))
                        } else {
                            format!("{}, on {frame} pages", region_words(region))
                        }
                    })
                    .collect();
                MenuSummary {
                    menu: Menu {
                        id,
                        machine_name,
                        label,
                        description: description.clone(),
                        updated_at,
                        updated_by,
                    },
                    links,
                    updated_by_name: by,
                    appears: if here.is_empty() {
                        if description.is_empty() {
                            "Not placed yet: add it to the page frame".into()
                        } else {
                            description
                        }
                    } else {
                        here.join("; ")
                    },
                }
            },
        )
        .collect())
}

pub async fn create(
    conn: &mut PgConnection,
    site: Uuid,
    actor: &Actor,
    mut input: MenuInput,
) -> Result<Menu> {
    actor.require(PERMISSION)?;
    if input.machine_name.trim().is_empty() {
        input.machine_name = machine(&input.label);
    }
    let mut errors = Vec::new();
    check_names(&input.label, &input.machine_name, &mut errors);
    Problem::from_errors(errors)?;
    let done = timing::db(
        sqlx::query(
            "INSERT INTO menu (id, site_id, machine_name, label, description, updated_by)
             VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT (site_id, machine_name) DO NOTHING",
        )
        .bind(Uuid::now_v7())
        .bind(site)
        .bind(&input.machine_name)
        .bind(input.label.trim())
        .bind(input.description.trim())
        .bind(actor.id)
        .execute(&mut *conn),
    )
    .await?;
    if done.rows_affected() == 0 {
        return Err(Problem::validation(vec![FieldError::new(
            "machine_name",
            "exists",
            format!("There is already a menu called {}.", input.machine_name),
        )]));
    }
    audit::record(
        conn,
        actor.id,
        "menu.create",
        "menu",
        &input.machine_name,
        None,
        Some(serde_json::json!({"label": input.label.trim()})),
    )
    .await?;
    get(conn, site, &input.machine_name).await
}

/// The dependency key of pages that show the menu.
pub(crate) fn key(name: &str) -> String {
    format!("menu:{name}")
}

async fn touch(conn: &mut PgConnection, menu: &Menu, actor: &Actor) -> Result<Purge> {
    touch_if(conn, menu, actor, true).await
}

/// Stamps the menu as changed; rebuilds the pages showing it only when visitors can see the
/// change (`visible`). A link to a draft page is not shown, so adding, changing or removing
/// one leaves every page alone; publishing the page later rebuilds them ([`item_changed`]).
async fn touch_if(
    conn: &mut PgConnection,
    menu: &Menu,
    actor: &Actor,
    visible: bool,
) -> Result<Purge> {
    timing::db(
        sqlx::query("UPDATE menu SET updated_at = now(), updated_by = $2 WHERE id = $1")
            .bind(menu.id)
            .bind(actor.id)
            .execute(&mut *conn),
    )
    .await?;
    if !visible {
        return Ok(Purge::default());
    }
    let site = site_of(conn, menu.id).await?;
    render::invalidate(conn, Some(site), &[key(&menu.machine_name)]).await
}

/// Sets a link's titles in other languages: each must be one of the site's languages other
/// than the default; an empty title takes that language's out.
async fn set_translations(
    conn: &mut PgConnection,
    site: Uuid,
    link: Uuid,
    t: Option<&std::collections::BTreeMap<String, String>>,
) -> Result<()> {
    let Some(t) = t else { return Ok(()) };
    if t.is_empty() {
        return Ok(());
    }
    let langs = crate::content::languages::load(conn, site).await?;
    let mut errors = Vec::new();
    for (code, label) in t {
        let path = format!("translations.{code}");
        match langs.get(code) {
            None => errors.push(FieldError::new(
                &path,
                "unknown_language",
                format!("{code} is not one of the site's languages."),
            )),
            Some(l) if l.is_default => errors.push(FieldError::new(
                &path,
                "default_language",
                format!(
                    "{} is the default language: that is the link's own label.",
                    l.name
                ),
            )),
            Some(l) if label.trim().chars().count() > 80 => errors.push(FieldError::new(
                &path,
                "max_length",
                format!("Keep the {} label to 80 characters or fewer.", l.name),
            )),
            Some(_) => {}
        }
    }
    Problem::from_errors(errors)?;
    for (code, label) in t {
        let label = label.trim();
        if label.is_empty() {
            timing::db(
                sqlx::query("DELETE FROM menu_link_translation WHERE link_id = $1 AND lang = $2")
                    .bind(link)
                    .bind(code)
                    .execute(&mut *conn),
            )
            .await?;
        } else {
            timing::db(
                sqlx::query(
                    "INSERT INTO menu_link_translation (link_id, site_id, lang, label)
                     VALUES ($1, $2, $3, $4)
                     ON CONFLICT (link_id, lang) DO UPDATE SET label = excluded.label",
                )
                .bind(link)
                .bind(site)
                .bind(code)
                .bind(label)
                .execute(&mut *conn),
            )
            .await?;
        }
    }
    Ok(())
}

/// Visitors can see the link: an address, or a page that is live. (A link under a hidden
/// parent is hidden too, but counting it as seen only rebuilds pages that did not need it.)
async fn link_live(conn: &mut PgConnection, id: Uuid) -> Result<bool> {
    Ok(timing::db(
        sqlx::query_scalar(
            "SELECT l.url IS NOT NULL
                    OR coalesce(i.published_revision_id IS NOT NULL AND i.trashed_at IS NULL, false)
               FROM menu_link l LEFT JOIN content_item i ON i.id = l.item_id WHERE l.id = $1",
        )
        .bind(id)
        .fetch_optional(conn),
    )
    .await?
    .unwrap_or(false))
}

async fn site_of(conn: &mut PgConnection, menu: Uuid) -> Result<Uuid> {
    Ok(timing::db(
        sqlx::query_scalar("SELECT site_id FROM menu WHERE id = $1")
            .bind(menu)
            .fetch_one(conn),
    )
    .await?)
}

/// Renames a menu or changes its description. The label is shown to screen readers as the
/// navigation's name, so pages showing it are rebuilt.
pub async fn update(
    conn: &mut PgConnection,
    site: Uuid,
    actor: &Actor,
    name: &str,
    input: MenuInput,
) -> Result<(Menu, Purge)> {
    actor.require(PERMISSION)?;
    let old = get(conn, site, name).await?;
    let mut errors = Vec::new();
    check_names(&input.label, name, &mut errors);
    Problem::from_errors(errors)?;
    timing::db(
        sqlx::query("UPDATE menu SET label = $2, description = $3 WHERE id = $1")
            .bind(old.id)
            .bind(input.label.trim())
            .bind(input.description.trim())
            .execute(&mut *conn),
    )
    .await?;
    audit::record(
        conn,
        actor.id,
        "menu.update",
        "menu",
        name,
        Some(serde_json::json!({"label": old.label})),
        Some(serde_json::json!({"label": input.label.trim()})),
    )
    .await?;
    let purge = touch(conn, &old, actor).await?;
    Ok((get(conn, site, name).await?, purge))
}

pub async fn delete(
    conn: &mut PgConnection,
    site: Uuid,
    actor: &Actor,
    name: &str,
) -> Result<Purge> {
    actor.require(PERMISSION)?;
    let m = get(conn, site, name).await?;
    // Its frame blocks go with it (foreign key); those frames' pages change too.
    let frames: Vec<String> = timing::db(
        sqlx::query_scalar(
            "SELECT DISTINCT f.machine_name FROM frame_block b JOIN page_frame f ON f.id = b.frame_id
              WHERE b.menu_id = $1",
        )
        .bind(m.id)
        .fetch_all(&mut *conn),
    )
    .await?;
    timing::db(
        sqlx::query("DELETE FROM menu WHERE id = $1")
            .bind(m.id)
            .execute(&mut *conn),
    )
    .await?;
    audit::record(
        conn,
        actor.id,
        "menu.delete",
        "menu",
        name,
        Some(serde_json::json!({"label": m.label})),
        None,
    )
    .await?;
    let mut keys = vec![key(name)];
    keys.extend(frames.iter().map(|f| format!("frame:{f}")));
    render::invalidate(conn, Some(site), &keys).await
}

/// The menu's links in tree order, with where each goes now.
pub async fn links(conn: &mut PgConnection, menu: Uuid) -> Result<Vec<TreeLink>> {
    let rows: Vec<Link> = timing::db(
        sqlx::query_as(
            "SELECT l.id, l.parent_id, l.label, l.item_id, l.url, l.weight,
                    coalesce(r.title, i.title) AS title,
                    coalesce(i.path, l.url, '') AS href,
                    (l.url IS NOT NULL OR (i.published_revision_id IS NOT NULL AND i.trashed_at IS NULL)) AS live,
                    coalesce((SELECT jsonb_object_agg(t.lang, t.label) FROM menu_link_translation t
                               WHERE t.link_id = l.id), '{}'::jsonb) AS translations
               FROM menu_link l
               LEFT JOIN content_item i ON i.id = l.item_id
               LEFT JOIN content_revision r ON r.id = i.published_revision_id
              WHERE l.menu_id = $1
              ORDER BY l.weight, l.label",
        )
        .bind(menu)
        .fetch_all(conn),
    )
    .await?;
    Ok(order_tree(rows, |l| l.id, |l| l.parent_id)
        .into_iter()
        .map(|(link, depth)| TreeLink { link, depth })
        .collect())
}

fn check_link(input: &LinkInput) -> Result<()> {
    let mut errors = Vec::new();
    let label = input.label.trim();
    if label.is_empty() {
        errors.push(FieldError::new(
            "label",
            "required",
            "Give the link the words visitors read.",
        ));
    } else if label.chars().count() > 80 {
        errors.push(FieldError::new(
            "label",
            "max_length",
            "Keep the label to 80 characters or fewer.",
        ));
    }
    match (&input.item_id, input.url.as_deref().map(str::trim)) {
        (None, None | Some("")) => errors.push(FieldError::new(
            "url",
            "required",
            "Choose a page or paste an address.",
        )),
        (Some(_), Some(u)) if !u.is_empty() => errors.push(FieldError::new(
            "url",
            "both",
            "Choose a page or paste an address, not both.",
        )),
        (None, Some(u)) if !crate::content::html::safe_href(u) || u.starts_with('#') => errors
            .push(FieldError::new(
                "url",
                "url",
                "Start the address with https://, http://, mailto:, tel: or /.",
            )),
        _ => {}
    }
    Problem::from_errors(errors)
}

async fn check_item(conn: &mut PgConnection, site: Uuid, item: Option<Uuid>) -> Result<()> {
    if let Some(id) = item {
        let ok: bool = timing::db(
            sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM content_item WHERE id = $1 AND site_id = $2 AND trashed_at IS NULL)",
            )
            .bind(id)
            .bind(site)
            .fetch_one(conn),
        )
        .await?;
        if !ok {
            return Err(Problem::validation(vec![FieldError::new(
                "item_id",
                "unknown",
                "That page is not there any more.",
            )]));
        }
    }
    Ok(())
}

async fn check_link_parent(
    conn: &mut PgConnection,
    menu: Uuid,
    parent: Option<Uuid>,
    me: Option<Uuid>,
) -> Result<()> {
    let Some(p) = parent else { return Ok(()) };
    let row: Option<Option<Uuid>> = timing::db(
        sqlx::query_scalar("SELECT parent_id FROM menu_link WHERE id = $1 AND menu_id = $2")
            .bind(p)
            .bind(menu)
            .fetch_optional(&mut *conn),
    )
    .await?;
    let bad = |m: &str| {
        Err(Problem::validation(vec![FieldError::new(
            "parent_id",
            "parent",
            m.to_owned(),
        )]))
    };
    match row {
        None => bad("The parent must be a link in the same menu."),
        Some(Some(_)) => bad("Menus go one level deep: put it under a top-level link."),
        Some(None) if Some(p) == me => bad("A link can't go under itself."),
        Some(None) => {
            if let Some(me) = me {
                let has_children: bool = timing::db(
                    sqlx::query_scalar(
                        "SELECT EXISTS (SELECT 1 FROM menu_link WHERE parent_id = $1)",
                    )
                    .bind(me)
                    .fetch_one(conn),
                )
                .await?;
                if has_children {
                    return bad("This link has links under it, so it stays at the top level.");
                }
            }
            Ok(())
        }
    }
}

/// Adds a link at the end of its siblings.
pub async fn add_link(
    conn: &mut PgConnection,
    site: Uuid,
    actor: &Actor,
    menu: &str,
    input: LinkInput,
) -> Result<(Link, Purge)> {
    actor.require(PERMISSION)?;
    let m = get(conn, site, menu).await?;
    check_link(&input)?;
    check_item(conn, site, input.item_id).await?;
    check_link_parent(conn, m.id, input.parent_id, None).await?;
    let id = Uuid::now_v7();
    let url = input
        .url
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty());
    timing::db(
        sqlx::query(
            "INSERT INTO menu_link (id, menu_id, parent_id, label, item_id, url, weight, seen_path, seen_live)
             SELECT $1, $2, $3, $4, $5, $6,
                    coalesce((SELECT max(weight) + 1 FROM menu_link
                               WHERE menu_id = $2 AND parent_id IS NOT DISTINCT FROM $3), 0),
                    i.path, coalesce(i.published_revision_id IS NOT NULL AND i.trashed_at IS NULL, false)
               FROM (SELECT 1) one LEFT JOIN content_item i ON i.id = $5",
        )
        .bind(id)
        .bind(m.id)
        .bind(input.parent_id)
        .bind(input.label.trim())
        .bind(input.item_id)
        .bind(url)
        .execute(&mut *conn),
    )
    .await?;
    audit::record(
        conn,
        actor.id,
        "menu.link.create",
        "menu",
        menu,
        None,
        Some(
            serde_json::json!({"label": input.label.trim(), "item_id": input.item_id, "url": url}),
        ),
    )
    .await?;
    set_translations(conn, site, id, input.translations.as_ref()).await?;
    let visible = link_live(conn, id).await?;
    let purge = touch_if(conn, &m, actor, visible).await?;
    let link = links(conn, m.id)
        .await?
        .into_iter()
        .find(|l| l.link.id == id)
        .map(|l| l.link)
        .ok_or_else(|| Problem::not_found("Link"))?;
    Ok((link, purge))
}

async fn link_menu(conn: &mut PgConnection, site: Uuid, id: Uuid) -> Result<Menu> {
    timing::db(
        sqlx::query_as(&format!(
            "SELECT {} FROM menu m WHERE m.site_id = $2 AND m.id = (SELECT menu_id FROM menu_link WHERE id = $1)",
            MENU_COLUMNS.split(", ").map(|c| format!("m.{c}")).collect::<Vec<_>>().join(", ")
        ))
        .bind(id)
        .bind(site)
        .fetch_optional(conn),
    )
    .await?
    .ok_or_else(|| Problem::not_found("Link"))
}

/// Changes a link's label, target or parent.
pub async fn update_link(
    conn: &mut PgConnection,
    site: Uuid,
    actor: &Actor,
    id: Uuid,
    input: LinkInput,
) -> Result<Purge> {
    actor.require(PERMISSION)?;
    let m = link_menu(conn, site, id).await?;
    check_link(&input)?;
    check_item(conn, site, input.item_id).await?;
    check_link_parent(conn, m.id, input.parent_id, Some(id)).await?;
    let was_visible = link_live(conn, id).await?;
    let url = input
        .url
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty());
    timing::db(
        sqlx::query(
            "UPDATE menu_link l SET label = $2, item_id = $3, url = $4,
                    weight = CASE WHEN l.parent_id IS NOT DISTINCT FROM $5 THEN l.weight
                             ELSE coalesce((SELECT max(weight) + 1 FROM menu_link
                                             WHERE menu_id = l.menu_id AND parent_id IS NOT DISTINCT FROM $5), 0) END,
                    parent_id = $5,
                    seen_path = (SELECT path FROM content_item WHERE id = $3),
                    seen_live = coalesce((SELECT published_revision_id IS NOT NULL AND trashed_at IS NULL
                                            FROM content_item WHERE id = $3), false)
              WHERE l.id = $1",
        )
        .bind(id)
        .bind(input.label.trim())
        .bind(input.item_id)
        .bind(url)
        .bind(input.parent_id)
        .execute(&mut *conn),
    )
    .await?;
    audit::record(
        conn,
        actor.id,
        "menu.link.update",
        "menu",
        &m.machine_name,
        None,
        Some(serde_json::json!({"link": id, "label": input.label.trim(), "translations": input.translations})),
    )
    .await?;
    set_translations(conn, site, id, input.translations.as_ref()).await?;
    let visible = was_visible || link_live(conn, id).await?;
    touch_if(conn, &m, actor, visible).await
}

/// Removes a link and the links under it.
pub async fn delete_link(
    conn: &mut PgConnection,
    site: Uuid,
    actor: &Actor,
    id: Uuid,
) -> Result<Purge> {
    actor.require(PERMISSION)?;
    let m = link_menu(conn, site, id).await?;
    let visible = link_live(conn, id).await?;
    let label: String = timing::db(
        sqlx::query_scalar("DELETE FROM menu_link WHERE id = $1 RETURNING label")
            .bind(id)
            .fetch_one(&mut *conn),
    )
    .await?;
    audit::record(
        conn,
        actor.id,
        "menu.link.delete",
        "menu",
        &m.machine_name,
        Some(serde_json::json!({"link": id, "label": label})),
        None,
    )
    .await?;
    touch_if(conn, &m, actor, visible).await
}

/// Sets every link's parent and order at once (S10's Save, or the API), and relabels any in
/// `labels`.
pub async fn arrange_links(
    conn: &mut PgConnection,
    site: Uuid,
    actor: &Actor,
    menu: &str,
    chosen: &[Placement],
    labels: &[(Uuid, String)],
) -> Result<Purge> {
    actor.require(PERMISSION)?;
    let m = get(conn, site, menu).await?;
    let current: Vec<(Uuid, Option<Uuid>)> = links(conn, m.id)
        .await?
        .into_iter()
        .map(|l| (l.link.id, l.link.parent_id))
        .collect();
    let placed = taxonomy::arrange(&current, chosen, Some(1)).map_err(|msg| {
        Problem::validation(vec![FieldError::new("placements", "placement", msg)])
    })?;
    for (id, label) in labels {
        let l = label.trim();
        if l.is_empty() || l.chars().count() > 80 {
            return Err(Problem::validation(vec![FieldError::new(
                format!("label.{id}"),
                "label",
                "Each link needs a label of 80 characters or fewer.",
            )]));
        }
    }
    let ids: Vec<Uuid> = placed.iter().map(|p| p.0).collect();
    let parents: Vec<Option<Uuid>> = placed.iter().map(|p| p.1).collect();
    let weights: Vec<i32> = placed.iter().map(|p| p.2).collect();
    let moved = timing::db(
        sqlx::query(
            "UPDATE menu_link l SET parent_id = x.parent_id, weight = x.weight
               FROM unnest($1::uuid[], $2::uuid[], $3::int[]) AS x(id, parent_id, weight)
              WHERE l.id = x.id AND l.menu_id = $4
                AND (l.parent_id IS DISTINCT FROM x.parent_id OR l.weight <> x.weight)",
        )
        .bind(&ids)
        .bind(&parents)
        .bind(&weights)
        .bind(m.id)
        .execute(&mut *conn),
    )
    .await?
    .rows_affected();
    let mut relabelled = 0;
    for (id, label) in labels {
        relabelled += timing::db(
            sqlx::query(
                "UPDATE menu_link SET label = $3 WHERE id = $1 AND menu_id = $2 AND label <> $3",
            )
            .bind(id)
            .bind(m.id)
            .bind(label.trim())
            .execute(&mut *conn),
        )
        .await?
        .rows_affected();
    }
    if moved + relabelled == 0 {
        return Ok(Purge::default());
    }
    audit::record(conn, actor.id, "menu.arrange", "menu", menu, None, None).await?;
    touch(conn, &m, actor).await
}

/// After a page changes in a way visitors can see: if its address or visibility changed, the
/// menus linking to it are invalidated (and their cached view of it updated).
pub async fn item_changed(conn: &mut PgConnection, site: Uuid, item: Uuid) -> Result<Purge> {
    let menus: Vec<String> = timing::db(
        sqlx::query_scalar(
            "WITH now_ AS (
                 SELECT i.path, (i.published_revision_id IS NOT NULL AND i.trashed_at IS NULL) AS live
                   FROM content_item i WHERE i.id = $1),
             changed AS (
                 UPDATE menu_link l SET seen_path = (SELECT path FROM now_),
                                        seen_live = coalesce((SELECT live FROM now_), false)
                  WHERE l.item_id = $1
                    AND (l.seen_path IS DISTINCT FROM (SELECT path FROM now_)
                         OR l.seen_live IS DISTINCT FROM coalesce((SELECT live FROM now_), false))
                 RETURNING l.menu_id)
             SELECT DISTINCT m.machine_name FROM menu m JOIN changed c ON c.menu_id = m.id",
        )
        .bind(item)
        .fetch_all(&mut *conn),
    )
    .await?;
    if menus.is_empty() {
        return Ok(Purge::default());
    }
    let keys: Vec<String> = menus.iter().map(|m| key(m)).collect();
    render::invalidate(conn, Some(site), &keys).await
}

/// link id, menu machine name and label, parent id and label, link label.
type PlaceRow = (Uuid, String, String, Option<Uuid>, Option<String>, String);
/// menu machine name and label, then a top link's id, label and page (none for a bare menu).
type TopRow = (String, String, Option<Uuid>, Option<String>, Option<Uuid>);
/// A top-level link for C10's parent picker: (id, label, the page it links to).
pub type TopLink = (Uuid, String, Option<Uuid>);
/// A menu for C10: (machine name, label, its top links).
pub type MenuTops = (String, String, Vec<TopLink>);

/// Where a page sits in a menu (C10 "Show in menu").
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PagePlace {
    pub link_id: Uuid,
    /// The menu's machine name.
    pub menu: String,
    pub menu_label: String,
    /// The top-level link it sits under; `None` at the top of the menu.
    pub parent_id: Option<Uuid>,
    pub parent_label: Option<String>,
    /// The words visitors read.
    pub label: String,
}

/// Puts a page in a menu, or moves it, or renames its link.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct PlaceInput {
    /// The menu's machine name.
    pub menu: String,
    /// A top-level link in that menu to put it under; left out for the top of the menu.
    #[serde(default)]
    pub parent_id: Option<Uuid>,
    /// The words visitors read; empty for the page's title.
    #[serde(default)]
    pub label: String,
}

/// Every menu link to the page, by menu then order. C10 manages the first.
pub async fn page_places(
    conn: &mut PgConnection,
    site: Uuid,
    item: Uuid,
) -> Result<Vec<PagePlace>> {
    let rows: Vec<PlaceRow> = timing::db(
        sqlx::query_as(
            "SELECT l.id, m.machine_name, m.label, l.parent_id, p.label, l.label
               FROM menu_link l JOIN menu m ON m.id = l.menu_id
               LEFT JOIN menu_link p ON p.id = l.parent_id
              WHERE l.item_id = $1 AND m.site_id = $2
              ORDER BY m.label, l.weight, l.id",
        )
        .bind(item)
        .bind(site)
        .fetch_all(conn),
    )
    .await?;
    Ok(rows
        .into_iter()
        .map(
            |(link_id, menu, menu_label, parent_id, parent_label, label)| PagePlace {
                link_id,
                menu,
                menu_label,
                parent_id,
                parent_label,
                label,
            },
        )
        .collect())
}

/// C10 "Show in menu": puts the page's link where `place` says (adding it, or moving and
/// relabelling the one it has), or with `None` removes it. Only the page's first link is
/// managed; links in other menus stay. Pages showing the menu are rebuilt only when visitors
/// can see the change: a draft page's link waits for the page to go live.
pub async fn place_page(
    conn: &mut PgConnection,
    site: Uuid,
    actor: &Actor,
    item: Uuid,
    place: Option<PlaceInput>,
) -> Result<(Option<PagePlace>, Purge)> {
    actor.require(PERMISSION)?;
    let title: Option<String> = timing::db(
        sqlx::query_scalar(
            "SELECT title FROM content_item WHERE id = $1 AND site_id = $2 AND trashed_at IS NULL",
        )
        .bind(item)
        .bind(site)
        .fetch_optional(&mut *conn),
    )
    .await?;
    let Some(title) = title else {
        return Err(Problem::not_found("Content item"));
    };
    let current = page_places(conn, site, item).await?.into_iter().next();
    // Taking the link out of its menu would take the links under it too.
    if let Some(c) = &current
        && place.as_ref().is_none_or(|p| p.menu != c.menu)
    {
        let under: i64 = timing::db(
            sqlx::query_scalar("SELECT count(*) FROM menu_link WHERE parent_id = $1")
                .bind(c.link_id)
                .fetch_one(&mut *conn),
        )
        .await?;
        if under > 0 {
            return Err(Problem::validation(vec![FieldError::new(
                "menu",
                "has_children",
                format!(
                    "{} under this one. Move {} first on Structure \u{203a} Menus.",
                    if under == 1 {
                        "A link sits".to_string()
                    } else {
                        format!("{under} links sit")
                    },
                    if under == 1 { "it" } else { "them" },
                ),
            )]));
        }
    }
    let mut purge = Purge::default();
    let Some(place) = place else {
        if let Some(c) = current {
            purge = delete_link(conn, site, actor, c.link_id).await?;
        }
        return Ok((None, purge));
    };
    let label = match place.label.trim() {
        "" => title.trim().chars().take(80).collect::<String>(),
        l => l.to_string(),
    };
    let input = LinkInput {
        label: if label.is_empty() {
            "Untitled".into()
        } else {
            label
        },
        item_id: Some(item),
        url: None,
        parent_id: place.parent_id,
        translations: None,
    };
    match current {
        Some(c) if c.menu == place.menu => {
            if c.label != input.label || c.parent_id != input.parent_id {
                purge = update_link(conn, site, actor, c.link_id, input).await?;
            }
        }
        other => {
            // A new menu: check it before taking the link out of the old one.
            get(conn, site, &place.menu).await.map_err(|_| {
                Problem::validation(vec![FieldError::new(
                    "menu",
                    "unknown",
                    "That menu is not there any more. Choose another.",
                )])
            })?;
            if let Some(c) = other {
                purge.extend(delete_link(conn, site, actor, c.link_id).await?);
            }
            let (_, p) = add_link(conn, site, actor, &place.menu, input).await?;
            purge.extend(p);
        }
    }
    let now = page_places(conn, site, item)
        .await?
        .into_iter()
        .find(|p| p.menu == place.menu);
    Ok((now, purge))
}

/// Every menu with its top-level links, for C10's menu and parent pickers: (machine name,
/// label, top links as (id, label, item)), by menu label then order. One query.
pub async fn tops(conn: &mut PgConnection, site: Uuid) -> Result<Vec<MenuTops>> {
    let rows: Vec<TopRow> = timing::db(
        sqlx::query_as(
            "SELECT m.machine_name, m.label, l.id, l.label, l.item_id
               FROM menu m LEFT JOIN menu_link l ON l.menu_id = m.id AND l.parent_id IS NULL
              WHERE m.site_id = $1
              ORDER BY m.label, m.id, l.weight, l.label",
        )
        .bind(site)
        .fetch_all(conn),
    )
    .await?;
    let mut out: Vec<MenuTops> = Vec::new();
    for (name, label, id, link, item) in rows {
        if out.last().is_none_or(|m| m.0 != name) {
            out.push((name, label, Vec::new()));
        }
        if let (Some(id), Some(link), Some(m)) = (id, link, out.last_mut()) {
            m.2.push((id, link, item));
        }
    }
    Ok(out)
}

/// Pages to link to (S10's page search): live or not, by title, at most 20.
pub async fn search_pages(
    conn: &mut PgConnection,
    site: Uuid,
    q: &str,
) -> Result<Vec<(Uuid, String, String)>> {
    let q = q.trim();
    if q.is_empty() {
        return Ok(Vec::new());
    }
    let like = format!(
        "%{}%",
        q.replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_")
    );
    Ok(timing::db(
        sqlx::query_as(
            "SELECT id, title, path FROM content_item
              WHERE site_id = $1 AND trashed_at IS NULL AND published_revision_id IS NOT NULL
                AND (title ILIKE $2 OR path ILIKE $2)
              ORDER BY (path = $3) DESC, length(title), title LIMIT 20",
        )
        .bind(site)
        .bind(like)
        .bind(q)
        .fetch_all(conn),
    )
    .await?)
}

/// A link as visitors see it, with its children.
#[derive(Clone, Debug)]
pub struct NavLink {
    pub label: String,
    /// The label's language when it is not the page's (no title in the page's language, so the
    /// link's own label): for `lang` (WCAG 3.1.2). Empty otherwise.
    pub lang: String,
    pub href: String,
    pub current: bool,
    /// The current page is this link or one under it.
    pub active: bool,
    /// The current page is not in this menu, and this link is the nearest one above it by
    /// address (`/meetings` for `/meetings/select-board`), or holds the one that is.
    pub above: bool,
    pub children: Vec<NavLink>,
}

/// Whether a link's address is above a page's: `/meetings` is above `/meetings/2027/january`,
/// and not above `/meetings-archive` or itself. The home page is above nothing: it heads every
/// trail already. A link to another site, or to a part or a query of a page, is not a place
/// in this one.
fn is_above(link: &str, page: &str) -> bool {
    let link = link.trim_end_matches('/');
    link.starts_with('/')
        && !link.starts_with("//")
        && !link.contains(['?', '#'])
        && page.strip_prefix(link).is_some_and(|r| r.starts_with('/'))
}

/// A menu as visitors see it.
#[derive(Clone, Debug)]
pub struct Nav {
    pub machine_name: String,
    pub label: String,
    pub links: Vec<NavLink>,
}

/// Loads a menu for a public page, recording `menu:<name>`.
pub async fn nav(
    conn: &mut PgConnection,
    site: Uuid,
    menu: Uuid,
    current_path: &str,
    deps: &mut std::collections::BTreeSet<String>,
) -> Result<Option<Nav>> {
    let m: Option<(String, String)> = timing::db(
        sqlx::query_as("SELECT machine_name, label FROM menu WHERE id = $1 AND site_id = $2")
            .bind(menu)
            .bind(site)
            .fetch_optional(&mut *conn),
    )
    .await?;
    let Some((machine_name, label)) = m else {
        return Ok(None);
    };
    deps.insert(key(&machine_name));
    let all = links(conn, menu).await?;
    let mut top: Vec<NavLink> = Vec::new();
    let mut top_ids: Vec<Uuid> = Vec::new();
    // The nearest link above the page by address, for a page that is not in the menu: how long
    // its address is, and where it is (a top link, and a link under it).
    let mut nearest: Option<(usize, usize, Option<usize>)> = None;
    let mut in_menu = false;
    // The page's language (`theme::PAGE_LANG`): titles along its chain, addresses in it.
    let lang = crate::theme::page_lang();
    for l in all.into_iter().filter(|l| l.link.live) {
        let current = l.link.href == current_path;
        let above =
            is_above(&l.link.href, current_path).then(|| l.link.href.trim_end_matches('/').len());
        let (label, label_lang) = match &lang {
            Some(pl) if pl.lang != pl.default => pl
                .chain
                .iter()
                .find_map(|c| l.link.translations.get(c).and_then(|v| v.as_str()))
                .map(|t| (t.to_owned(), String::new()))
                .unwrap_or_else(|| (l.link.label.clone(), pl.default.clone())),
            _ => (l.link.label.clone(), String::new()),
        };
        let href = match &lang {
            Some(pl) if l.link.item_id.is_some() || l.link.href.starts_with('/') => {
                pl.localize(&l.link.href)
            }
            _ => l.link.href.clone(),
        };
        // Checked on save; a link that got in another way (an import) goes nowhere.
        let href = if crate::content::html::safe_href(&href) {
            href
        } else {
            "#".to_owned()
        };
        let nl = NavLink {
            label,
            lang: label_lang,
            href,
            current,
            active: current,
            above: false,
            children: Vec::new(),
        };
        let mut shown = |at: usize, under: Option<usize>| {
            in_menu |= current;
            if let Some(n) = above
                && nearest.is_none_or(|(longest, ..)| n > longest)
            {
                nearest = Some((n, at, under));
            }
        };
        match l
            .link
            .parent_id
            .and_then(|p| top_ids.iter().position(|t| *t == p))
        {
            Some(i) if l.depth > 0 => {
                if current {
                    top[i].active = true;
                }
                shown(i, Some(top[i].children.len()));
                top[i].children.push(nl);
            }
            _ if l.depth == 0 => {
                shown(top.len(), None);
                top_ids.push(l.link.id);
                top.push(nl);
            }
            _ => {} // under a hidden parent: hidden too
        }
    }
    if let (false, Some((_, i, under))) = (in_menu, nearest) {
        top[i].above = true;
        if let Some(c) = under.and_then(|c| top[i].children.get_mut(c)) {
            c.above = true;
        }
    }
    Ok(Some(Nav {
        machine_name,
        label,
        links: top,
    }))
}
