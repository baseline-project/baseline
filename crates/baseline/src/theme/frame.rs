//! The page frame (S13): what sits around every page of a template. A frame has three regions
//! (header, side, footer); each holds an ordered list of blocks, and a block is a menu, some
//! text, a listing or, in the header, a search box. The default frame is used by every content type that no other frame
//! claims.
//!
//! Every page depends on `frame:<machine name>`; changing a frame's blocks invalidates exactly
//! the pages drawn with it.

use super::stylesheet::Link;
use crate::content::error::{FieldError, Problem, Result};
use crate::content::render::{self, Purge};
use crate::content::{Actor, audit};
use crate::menus::{self, Nav};
use crate::timing;
use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use std::collections::BTreeSet;
use uuid::Uuid;

pub use crate::permissions::STRUCTURE_CHANGE as PERMISSION;

/// The regions a person can fill, in page order.
pub const REGIONS: &[(&str, &str, &str)] = &[
    ("header", "Header", "Site name, menu"),
    (
        "side",
        "Side",
        "Beside the page on wide screens, after it on phones",
    ),
    ("footer", "Footer", "At the bottom of every page"),
];

pub fn region_label(r: &str) -> &'static str {
    REGIONS.iter().find(|x| x.0 == r).map_or("Region", |x| x.1)
}

#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct Frame {
    #[serde(skip)]
    pub id: Uuid,
    pub machine_name: String,
    pub label: String,
    pub content_types: Vec<String>,
    pub is_default: bool,
}

#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct Block {
    pub id: Uuid,
    pub region: String,
    pub weight: i32,
    pub kind: String,
    pub heading: String,
    pub body: String,
    /// Machine name and label of the menu or listing it shows.
    pub menu: Option<String>,
    pub menu_label: Option<String>,
    pub listing: Option<String>,
    pub listing_label: Option<String>,
}

impl Block {
    /// The row's title on S13.
    pub fn title(&self) -> String {
        match self.kind.as_str() {
            "menu" => {
                let l = self.menu_label.clone().unwrap_or_default();
                if l.to_lowercase().ends_with("menu") {
                    l
                } else {
                    format!("{l} menu")
                }
            }
            "listing" if !self.heading.is_empty() => self.heading.clone(),
            "listing" => self.listing_label.clone().unwrap_or_default(),
            "search" => "Search box".into(),
            _ if !self.heading.is_empty() => self.heading.clone(),
            _ => "Text".into(),
        }
    }

    /// The line under the title on S13.
    pub fn sub(&self) -> String {
        match self.kind.as_str() {
            "menu" => format!(
                "Uses the {} menu",
                self.menu_label.clone().unwrap_or_default()
            ),
            "listing" => format!(
                "Shows the {} listing",
                self.listing_label.clone().unwrap_or_default()
            ),
            "search" => {
                let label = if self.heading.is_empty() {
                    "Search this site"
                } else {
                    &self.heading
                };
                if self.body.is_empty() {
                    label.to_owned()
                } else {
                    format!("{label} · {}", self.body)
                }
            }
            _ => {
                // One block per line, joined with a dot so lines don't run together.
                let text = crate::content::html::check(&self.body)
                    .map(|c| {
                        c.text
                            .lines()
                            .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
                            .filter(|l| !l.is_empty())
                            .collect::<Vec<_>>()
                            .join(" · ")
                    })
                    .unwrap_or_default();
                let short: String = text.chars().take(60).collect();
                if text.chars().count() > 60 {
                    format!("{}…", short.trim_end())
                } else if short.is_empty() {
                    "Text".into()
                } else {
                    short
                }
            }
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct BlockInput {
    pub kind: String,
    /// Shown above the block; for a `search` block, the search box's label.
    #[serde(default)]
    pub heading: String,
    /// Formatted text, for `text` blocks; plain text, the hint, for a `search` block.
    #[serde(default)]
    pub body: String,
    /// A menu's machine name, for `menu` blocks.
    #[serde(default)]
    pub menu: Option<String>,
    /// A listing's machine name, for `listing` blocks.
    #[serde(default)]
    pub listing: Option<String>,
}

impl BlockInput {
    /// The words to keep in `body`: only a text or a search block has any.
    fn stored_body(&self) -> &str {
        match self.kind.as_str() {
            "text" | "search" => self.body.trim(),
            _ => "",
        }
    }
}

const FRAME_COLUMNS: &str = "id, machine_name, label, content_types, is_default";

pub async fn frames(conn: &mut PgConnection, site: Uuid) -> Result<Vec<Frame>> {
    Ok(timing::db(
        sqlx::query_as(&format!(
            "SELECT {FRAME_COLUMNS} FROM page_frame WHERE site_id = $1 ORDER BY is_default DESC, label"
        ))
        .bind(site)
        .fetch_all(conn),
    )
    .await?)
}

pub async fn get(conn: &mut PgConnection, site: Uuid, name: &str) -> Result<Frame> {
    timing::db(
        sqlx::query_as(&format!(
            "SELECT {FRAME_COLUMNS} FROM page_frame WHERE site_id = $1 AND machine_name = $2"
        ))
        .bind(site)
        .bind(name)
        .fetch_optional(conn),
    )
    .await?
    .ok_or_else(|| Problem::not_found("Page frame"))
}

/// The frame a content type's pages use (the one that names the type, else the default), and
/// what the site's own stylesheet is linked as, if it has one (`super::stylesheet`), with
/// whether it styles a menu button. All in one query: a page with a stylesheet costs no more to
/// draw than one without.
pub async fn frame_for(
    conn: &mut PgConnection,
    site: Uuid,
    type_name: &str,
) -> Result<(Option<Frame>, Option<Link>, bool)> {
    type Row = (
        Option<Uuid>,
        Option<String>,
        Option<String>,
        Option<Vec<String>>,
        Option<bool>,
        Option<String>,
        Option<Vec<String>>,
        bool,
    );
    let (id, machine_name, label, content_types, is_default, hash, preload, phone_menu): Row = timing::db(
        sqlx::query_as(
            "SELECT f.id, f.machine_name, f.label, f.content_types, f.is_default, s.hash, s.preload,
                    coalesce(s.phone_menu, false)
               FROM (SELECT $1::uuid AS site_id) here
               LEFT JOIN LATERAL (
                    SELECT id, machine_name, label, content_types, is_default FROM page_frame
                     WHERE site_id = here.site_id AND ($2 = ANY (content_types) OR is_default)
                     ORDER BY ($2 = ANY (content_types)) DESC LIMIT 1) f ON true
               LEFT JOIN site_stylesheet s ON s.site_id = here.site_id",
        )
        .bind(site)
        .bind(type_name)
        .fetch_one(conn),
    )
    .await?;
    let frame = match (id, machine_name, label, content_types, is_default) {
        (Some(id), Some(machine_name), Some(label), Some(content_types), Some(is_default)) => {
            Some(Frame {
                id,
                machine_name,
                label,
                content_types,
                is_default,
            })
        }
        _ => None,
    };
    let link = hash.map(|h| Link::new(&h, &preload.unwrap_or_default()));
    Ok((frame, link, phone_menu))
}

pub async fn blocks(conn: &mut PgConnection, frame: Uuid) -> Result<Vec<Block>> {
    Ok(timing::db(
        sqlx::query_as(
            "SELECT b.id, b.region, b.weight, b.kind, b.heading, b.body,
                    m.machine_name AS menu, m.label AS menu_label,
                    l.machine_name AS listing, l.label AS listing_label
               FROM frame_block b
               LEFT JOIN menu m ON m.id = b.menu_id
               LEFT JOIN listing l ON l.id = b.listing_id
              WHERE b.frame_id = $1
              ORDER BY array_position(ARRAY['header', 'side', 'footer'], b.region), b.weight, b.id",
        )
        .bind(frame)
        .fetch_all(conn),
    )
    .await?)
}

/// Content types each frame is used by, in words: "Page, Service, News".
pub async fn used_by(conn: &mut PgConnection, site: Uuid, f: &Frame) -> Result<String> {
    let all: Vec<(String, String)> = timing::db(
        sqlx::query_as(
            "SELECT machine_name, label FROM content_type WHERE site_id = $1 ORDER BY label",
        )
        .bind(site)
        .fetch_all(&mut *conn),
    )
    .await?;
    let claimed: Vec<String> = if f.is_default {
        frames(conn, site)
            .await?
            .into_iter()
            .filter(|x| !x.is_default)
            .flat_map(|x| x.content_types)
            .collect()
    } else {
        Vec::new()
    };
    let labels: Vec<String> = all
        .into_iter()
        .filter(|(m, _)| {
            if f.is_default {
                !claimed.contains(m)
            } else {
                f.content_types.contains(m)
            }
        })
        .map(|(_, l)| l)
        .collect();
    Ok(labels.join(", "))
}

fn bad(path: &str, msg: &str) -> Problem {
    Problem::validation(vec![FieldError::new(
        path.to_owned(),
        "invalid",
        msg.to_owned(),
    )])
}

/// Checks a block and resolves what it points at.
async fn resolve(
    conn: &mut PgConnection,
    site: Uuid,
    region: &str,
    b: &BlockInput,
) -> Result<(Option<Uuid>, Option<Uuid>)> {
    if !REGIONS.iter().any(|r| r.0 == region) {
        return Err(bad("region", "Choose the header, side or footer."));
    }
    if b.heading.chars().count() > 80 {
        return Err(bad(
            "heading",
            "Keep the heading to 80 characters or fewer.",
        ));
    }
    match b.kind.as_str() {
        "menu" => {
            let name = b.menu.as_deref().unwrap_or("");
            let id: Option<Uuid> = timing::db(
                sqlx::query_scalar("SELECT id FROM menu WHERE site_id = $1 AND machine_name = $2")
                    .bind(site)
                    .bind(name)
                    .fetch_optional(conn),
            )
            .await?;
            id.map(|id| (Some(id), None))
                .ok_or_else(|| bad("menu", "Choose a menu."))
        }
        "listing" => {
            let name = b.listing.as_deref().unwrap_or("");
            let id: Option<Uuid> = timing::db(
                sqlx::query_scalar(
                    "SELECT id FROM listing WHERE site_id = $1 AND machine_name = $2",
                )
                .bind(site)
                .bind(name)
                .fetch_optional(conn),
            )
            .await?;
            id.map(|id| (None, Some(id)))
                .ok_or_else(|| bad("listing", "Choose a listing."))
        }
        "text" => {
            if b.body.trim().is_empty() {
                return Err(bad("body", "Write the text."));
            }
            crate::content::html::check(&b.body).map_err(|m| bad("body", &m))?;
            Ok((None, None))
        }
        "search" => {
            if region != "header" {
                return Err(bad("region", "A search box goes in the header."));
            }
            // Plain text on one line, unlike a text block's.
            let hint = b.body.trim();
            if hint.chars().count() > super::search_box::HINT_MAX || hint.contains(char::is_control)
            {
                return Err(bad(
                    "body",
                    "Keep the hint to one line of 200 characters or fewer.",
                ));
            }
            Ok((None, None))
        }
        _ => Err(bad(
            "kind",
            "A block is a menu, text, a listing or, in the header, a search box.",
        )),
    }
}

async fn changed(
    conn: &mut PgConnection,
    site: Uuid,
    actor: &Actor,
    f: &Frame,
    what: &str,
) -> Result<Purge> {
    timing::db(
        sqlx::query("UPDATE page_frame SET updated_at = now() WHERE id = $1")
            .bind(f.id)
            .execute(&mut *conn),
    )
    .await?;
    audit::record(
        conn,
        actor.id,
        what,
        "page_frame",
        &f.machine_name,
        None,
        None,
    )
    .await?;
    render::invalidate(conn, Some(site), &[format!("frame:{}", f.machine_name)]).await
}

/// Adds a block at the end of a region.
pub async fn add_block(
    conn: &mut PgConnection,
    site: Uuid,
    actor: &Actor,
    frame: &str,
    region: &str,
    b: BlockInput,
) -> Result<(Uuid, Purge)> {
    actor.require(PERMISSION)?;
    let f = get(conn, site, frame).await?;
    let (menu, listing) = resolve(conn, site, region, &b).await?;
    let id = Uuid::now_v7();
    timing::db(
        sqlx::query(
            "INSERT INTO frame_block (id, frame_id, region, weight, kind, heading, body, menu_id, listing_id)
             VALUES ($1, $2, $3, coalesce((SELECT max(weight) + 1 FROM frame_block WHERE frame_id = $2 AND region = $3), 0),
                     $4, $5, $6, $7, $8)",
        )
        .bind(id)
        .bind(f.id)
        .bind(region)
        .bind(&b.kind)
        .bind(b.heading.trim())
        .bind(b.stored_body())
        .bind(menu)
        .bind(listing)
        .execute(&mut *conn),
    )
    .await?;
    Ok((
        id,
        changed(conn, site, actor, &f, "page_frame.block.create").await?,
    ))
}

async fn block_frame(conn: &mut PgConnection, site: Uuid, id: Uuid) -> Result<(Frame, String)> {
    let row: Option<(String, String)> = timing::db(
        sqlx::query_as(
            "SELECT f.machine_name, b.region FROM frame_block b JOIN page_frame f ON f.id = b.frame_id
              WHERE b.id = $1 AND f.site_id = $2",
        )
        .bind(id)
        .bind(site)
        .fetch_optional(&mut *conn),
    )
    .await?;
    let (name, region) = row.ok_or_else(|| Problem::not_found("Block"))?;
    Ok((get(conn, site, &name).await?, region))
}

pub async fn update_block(
    conn: &mut PgConnection,
    site: Uuid,
    actor: &Actor,
    id: Uuid,
    b: BlockInput,
) -> Result<Purge> {
    actor.require(PERMISSION)?;
    let (f, region) = block_frame(conn, site, id).await?;
    let (menu, listing) = resolve(conn, site, &region, &b).await?;
    timing::db(
        sqlx::query(
            "UPDATE frame_block SET kind = $2, heading = $3, body = $4, menu_id = $5, listing_id = $6
              WHERE id = $1",
        )
        .bind(id)
        .bind(&b.kind)
        .bind(b.heading.trim())
        .bind(b.stored_body())
        .bind(menu)
        .bind(listing)
        .execute(&mut *conn),
    )
    .await?;
    changed(conn, site, actor, &f, "page_frame.block.update").await
}

pub async fn delete_block(
    conn: &mut PgConnection,
    site: Uuid,
    actor: &Actor,
    id: Uuid,
) -> Result<Purge> {
    actor.require(PERMISSION)?;
    let (f, _) = block_frame(conn, site, id).await?;
    timing::db(
        sqlx::query("DELETE FROM frame_block WHERE id = $1")
            .bind(id)
            .execute(&mut *conn),
    )
    .await?;
    changed(conn, site, actor, &f, "page_frame.block.delete").await
}

/// Reorders one region: `order` holds each block's chosen 1-based position.
pub async fn arrange_region(
    conn: &mut PgConnection,
    site: Uuid,
    actor: &Actor,
    frame: &str,
    region: &str,
    order: &[(Uuid, usize)],
) -> Result<Purge> {
    actor.require(PERMISSION)?;
    let f = get(conn, site, frame).await?;
    let current: Vec<(Uuid, Option<Uuid>)> = blocks(conn, f.id)
        .await?
        .into_iter()
        .filter(|b| b.region == region)
        .map(|b| (b.id, None))
        .collect();
    let chosen: Vec<crate::taxonomy::Placement> = order
        .iter()
        .map(|(id, p)| crate::taxonomy::Placement {
            id: *id,
            parent_id: None,
            position: *p,
        })
        .collect();
    let placed =
        crate::taxonomy::arrange(&current, &chosen, Some(0)).map_err(|m| bad("order", &m))?;
    let ids: Vec<Uuid> = placed.iter().map(|p| p.0).collect();
    let weights: Vec<i32> = placed.iter().map(|p| p.2).collect();
    let n = timing::db(
        sqlx::query(
            "UPDATE frame_block b SET weight = x.weight
               FROM unnest($1::uuid[], $2::int[]) AS x(id, weight)
              WHERE b.id = x.id AND b.frame_id = $3 AND b.weight <> x.weight",
        )
        .bind(&ids)
        .bind(&weights)
        .bind(f.id)
        .execute(&mut *conn),
    )
    .await?
    .rows_affected();
    if n == 0 {
        return Ok(Purge::default());
    }
    changed(conn, site, actor, &f, "page_frame.arrange").await
}

/// Replaces every block of a frame (the JSON API): `regions` maps region to blocks in order.
pub async fn replace(
    conn: &mut PgConnection,
    site: Uuid,
    actor: &Actor,
    frame: &str,
    regions: &std::collections::BTreeMap<String, Vec<BlockInput>>,
) -> Result<Purge> {
    actor.require(PERMISSION)?;
    let f = get(conn, site, frame).await?;
    let mut rows = Vec::new();
    for (region, list) in regions {
        for (i, b) in list.iter().enumerate() {
            let (menu, listing) = resolve(conn, site, region, b).await.map_err(|mut p| {
                for e in &mut p.errors {
                    e.path = format!("regions.{region}[{i}].{}", e.path);
                }
                p
            })?;
            rows.push((region.clone(), i as i32, b.clone(), menu, listing));
        }
    }
    let regions_named: Vec<String> = regions.keys().cloned().collect();
    timing::db(
        sqlx::query("DELETE FROM frame_block WHERE frame_id = $1 AND region = ANY ($2)")
            .bind(f.id)
            .bind(&regions_named)
            .execute(&mut *conn),
    )
    .await?;
    for (region, weight, b, menu, listing) in rows {
        timing::db(
            sqlx::query(
                "INSERT INTO frame_block (id, frame_id, region, weight, kind, heading, body, menu_id, listing_id)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
            )
            .bind(Uuid::now_v7())
            .bind(f.id)
            .bind(&region)
            .bind(weight)
            .bind(&b.kind)
            .bind(b.heading.trim())
            .bind(b.stored_body())
            .bind(menu)
            .bind(listing)
            .execute(&mut *conn),
        )
        .await?;
    }
    changed(conn, site, actor, &f, "page_frame.update").await
}

// ---------------------------------------------------------------------------------------------
// As visitors see it

/// One block, ready for the theme.
#[derive(Clone, Debug)]
pub struct BlockView {
    pub kind: &'static str,
    pub heading: String,
    /// The heading's id (for `aria-labelledby`).
    pub heading_id: String,
    /// Text, listings and search boxes: safe HTML.
    pub html: String,
    pub nav: Option<Nav>,
    /// The navigation's accessible name, unique on the page.
    pub nav_label: String,
}

#[derive(Clone, Debug, Default)]
pub struct FrameView {
    pub header: Vec<BlockView>,
    pub side: Vec<BlockView>,
    pub footer: Vec<BlockView>,
    /// The site's own stylesheet, for the page's `<head>`; `None` when it has none.
    pub stylesheet: Option<Link>,
    /// That stylesheet has a rule for `.head-menus`: the header gets a menu button.
    pub phone_menu: bool,
}

/// Some of the header's blocks, in order: as they are, or in the box the menu button opens.
#[derive(Clone, Debug)]
pub struct HeadPart<'a> {
    pub menus: bool,
    pub blocks: Vec<&'a BlockView>,
}

impl FrameView {
    /// The first menu in the header: the site's main menu (breadcrumbs and the section menu
    /// follow it).
    pub fn main_nav(&self) -> Option<&Nav> {
        self.header.iter().find_map(|b| b.nav.as_ref())
    }

    /// The header's blocks as the theme draws them. With a menu button, every menu and search
    /// box goes in the one box it opens, where the first of them was; text stays where it is.
    /// Without one (no stylesheet, a stylesheet with no rule for the box, or no menu to put in
    /// it) they are drawn in place, one after another.
    pub fn head(&self) -> Vec<HeadPart<'_>> {
        let part = |menus, blocks| HeadPart { menus, blocks };
        let all: Vec<&BlockView> = self.header.iter().collect();
        if !self.phone_menu || self.main_nav().is_none() {
            return vec![part(false, all)];
        }
        let inside = |b: &BlockView| b.nav.is_some() || b.kind == "search";
        let at = all.iter().position(|b| inside(b)).unwrap_or(0);
        let (before, after) = all.split_at(at);
        let (menus, rest) = after.iter().copied().partition(|b| inside(b));
        vec![
            part(false, before.to_vec()),
            part(true, menus),
            part(false, rest),
        ]
    }
}

/// region, kind, heading, body, menu, listing machine name, id.
type BlockRow = (
    String,
    String,
    String,
    String,
    Option<Uuid>,
    Option<String>,
    Uuid,
);

/// The frame for a page of `type_name` at `path`, recording `frame:<name>` and what its blocks
/// show, and the site's stylesheet, recording [`super::stylesheet::KEY`] whether or not there
/// is one (a page drawn before a stylesheet exists is dropped when one is set).
pub async fn view(
    conn: &mut PgConnection,
    site: Uuid,
    type_name: &str,
    path: &str,
    deps: &mut BTreeSet<String>,
) -> Result<FrameView> {
    let (frame, stylesheet, phone_menu) = frame_for(conn, site, type_name).await?;
    deps.insert(super::stylesheet::KEY.to_owned());
    let mut out = FrameView {
        stylesheet,
        phone_menu,
        ..FrameView::default()
    };
    let Some(f) = frame else {
        return Ok(out);
    };
    deps.insert(format!("frame:{}", f.machine_name));
    let rows: Vec<BlockRow> = timing::db(
        sqlx::query_as(
            "SELECT b.region, b.kind, b.heading, b.body, b.menu_id, l.machine_name, b.id
               FROM frame_block b LEFT JOIN listing l ON l.id = b.listing_id
              WHERE b.frame_id = $1
              ORDER BY array_position(ARRAY['header', 'side', 'footer'], b.region), b.weight, b.id",
        )
        .bind(f.id)
        .fetch_all(&mut *conn),
    )
    .await?;
    let mut labels: Vec<String> = Vec::new();
    for (region, kind, heading, body, menu_id, listing, id) in rows {
        let hid = format!("b-{}", &id.simple().to_string()[20..]);
        let mut v = BlockView {
            kind: "text",
            heading: heading.clone(),
            heading_id: hid.clone(),
            html: String::new(),
            nav: None,
            nav_label: String::new(),
        };
        match kind.as_str() {
            "menu" => {
                let Some(m) = menu_id else { continue };
                let Some(nav) = menus::nav(conn, site, m, path, deps).await? else {
                    continue;
                };
                if nav.links.is_empty() {
                    continue;
                }
                let mut label = if heading.is_empty() {
                    nav.label.clone()
                } else {
                    heading.clone()
                };
                if labels.contains(&label) {
                    label = format!("{label}, {}", region_label(&region).to_lowercase());
                }
                labels.push(label.clone());
                v.kind = "menu";
                v.nav_label = label;
                v.nav = Some(nav);
            }
            "listing" => {
                let Some(name) = listing else { continue };
                v.kind = "listing";
                v.html = crate::listings::public_html(
                    conn,
                    site,
                    &name,
                    crate::listings::Display::List,
                    "",
                    &heading,
                    &hid,
                    None,
                    deps,
                )
                .await?;
                v.heading = String::new(); // drawn inside the listing's own markup
            }
            "search" => {
                // The site wrote the label and hint in its default language.
                let lang = super::page_lang()
                    .filter(|p| p.lang != p.default)
                    .map_or(String::new(), |p| p.default.clone());
                v.kind = "search";
                v.html = super::search_box::in_header(
                    &format!("q-{}", &id.simple().to_string()[20..]),
                    &heading,
                    &body,
                    &lang,
                    deps,
                );
                if v.html.is_empty() {
                    continue; // Search is off
                }
                v.heading = String::new(); // the box's label
            }
            // As the site wrote it: a stylesheet made for the header has no other markup in it.
            _ if region == "header" => v.html = body,
            _ => {
                v.html = crate::content::html::drawn(&body).into_owned();
            }
        }
        match region.as_str() {
            "header" => out.header.push(v),
            "side" => out.side.push(v),
            _ => out.footer.push(v),
        }
    }
    Ok(out)
}
