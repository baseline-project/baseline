//! S13: the page frame. Pick a template, pick a region, and change what it holds: an ordered
//! list of blocks, each a menu, some text, a listing or, in the header, a search box.

use super::{BASE, Editor, PAGE, fixable, html, positions, post, see_other, shell};
use crate::AppState;
use crate::admin::structure::{Errors, Form, PageResult, Query};
use crate::content::Problem;
use crate::manifest::{Route, Routes};
use crate::theme::frame::{self as svc, BlockInput, REGIONS};
use askama::Template;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post as post_route};
use baseline_ui::{Choice, Crumb, Shell};
use uuid::Uuid;

const FRAME: &[&str] = &["crates/baseline/templates/admin/sitebuild/frame.html"];
const HREF: &str = "/admin/structure/page-frame";

/// The same words as the content editor's formatted-text help (C09).
const TEXT_HELP: &str = "Leave a blank line between paragraphs. Start a line with ## for a heading, \
    - for a list item or 1. for a numbered one. **Bold**, _italic_. Links: [the words](/the-address)";

pub fn routes(r: Routes) -> Routes {
    let frame = &[("frame", "default")][..];
    // `baseline-loadtest id frame_block 2`: the footer's Contact text.
    let block = &[("id", "2d752839-a579-8e8a-a167-96da78155880")][..];
    let _ = BASE;
    r.add(
        Route {
            path: HREF,
            query: "region=footer",
            templates: FRAME,
            ..PAGE
        },
        get(page),
    )
    .add(
        Route {
            params: frame,
            ..post("/admin/structure/page-frame/{frame}", "region=footer")
        },
        post_route(save_order),
    )
    .add(
        Route {
            params: frame,
            ..post(
                "/admin/structure/page-frame/{frame}/blocks",
                "region=footer&kind=text&heading=Contact&body=%3Cp%3EHi%3C%2Fp%3E",
            )
        },
        post_route(add_block),
    )
    .add(
        Route {
            params: block,
            ..post("/admin/structure/page-frame/blocks/{id}", "heading=Contact")
        },
        post_route(save_block),
    )
    .add(
        Route {
            params: block,
            ..post("/admin/structure/page-frame/blocks/{id}/delete", "")
        },
        post_route(delete_block),
    )
}

fn here(frame: &str, region: &str) -> String {
    format!("{HREF}?frame={frame}&region={region}")
}

struct RegionBox {
    key: &'static str,
    label: &'static str,
    sub: String,
    href: String,
    current: bool,
}

struct BlockRow {
    id: String,
    title: String,
    sub: String,
    editing: bool,
    kind: String,
    heading: String,
    body: String,
    menus: Vec<Choice>,
    listings: Vec<Choice>,
    positions: Vec<Choice>,
    edit_href: String,
}

#[derive(Template)]
#[template(path = "admin/sitebuild/frame.html")]
struct FramePage {
    shell: Shell,
    frames: Vec<Choice>,
    frame: String,
    region: String,
    region_label: String,
    region_help: String,
    regions: Vec<RegionBox>,
    main_box: String,
    rows: Vec<BlockRow>,
    /// Drag to reorder (sort.js), off while a block is open for editing.
    sortable: bool,
    adding: String,
    text_help: &'static str,
    label_help: &'static str,
    hint_help: &'static str,
    add_menus: Vec<Choice>,
    add_listings: Vec<Choice>,
    add_heading: String,
    add_body: String,
    here: String,
    errors: Errors,
    saved: bool,
}

#[derive(Default)]
struct View {
    frame: String,
    region: String,
    edit: Option<Uuid>,
    adding: String,
    input: Option<BlockInput>,
    errors: Errors,
    saved: bool,
}

async fn page(State(s): State<AppState>, ed: Editor, Query(q): Query) -> PageResult {
    let view = View {
        frame: q.get("frame").to_owned(),
        region: q.get("region").to_owned(),
        edit: Uuid::parse_str(q.get("edit")).ok(),
        adding: q.get("add").to_owned(),
        saved: q.has("saved"),
        ..View::default()
    };
    let mut c = s.db.acquire().await?;
    render(&mut c, &ed, view, StatusCode::OK).await
}

fn choices(all: &[(String, String)], current: Option<&str>, none: &str) -> Vec<Choice> {
    let mut out = vec![Choice::new("", none, "", current.is_none())];
    for (m, l) in all {
        out.push(Choice::new(m, l, "", current == Some(m.as_str())));
    }
    out
}

async fn render(
    c: &mut sqlx::PgConnection,
    ed: &Editor,
    mut v: View,
    status: StatusCode,
) -> PageResult {
    let (shell, site) = shell(c, ed, "Page frame", vec![Crumb::here("Page frame")]).await?;
    let frames = svc::frames(c, site).await?;
    let f = frames
        .iter()
        .find(|f| f.machine_name == v.frame)
        .or_else(|| frames.first())
        .cloned()
        .ok_or_else(|| Problem::not_found("Page frame"))?;
    if !REGIONS.iter().any(|r| r.0 == v.region) {
        v.region = "footer".into();
    }
    let blocks = svc::blocks(c, f.id).await?;
    let mut frame_choices = Vec::new();
    for x in &frames {
        let used = svc::used_by(c, site, x).await?;
        frame_choices.push(Choice::new(
            &x.machine_name,
            &if used.is_empty() {
                x.label.clone()
            } else {
                format!("{} (used by {used})", x.label)
            },
            "",
            x.machine_name == f.machine_name,
        ));
    }
    let menus: Vec<(String, String)> = crate::timing::db(
        sqlx::query_as("SELECT machine_name, label FROM menu WHERE site_id = $1 ORDER BY label")
            .bind(site)
            .fetch_all(&mut *c),
    )
    .await?;
    let listings: Vec<(String, String)> = crate::timing::db(
        sqlx::query_as("SELECT machine_name, label FROM listing WHERE site_id = $1 ORDER BY label")
            .bind(site)
            .fetch_all(&mut *c),
    )
    .await?;
    let summary = |r: &str| -> String {
        let titles: Vec<String> = blocks
            .iter()
            .filter(|b| b.region == r)
            .map(|b| b.title())
            .collect();
        if titles.is_empty() {
            "Empty".into()
        } else {
            titles.join(", ")
        }
    };
    let regions = REGIONS
        .iter()
        .map(|(k, l, _)| RegionBox {
            key: k,
            label: l,
            sub: if *k == "header" {
                format!("Site name, {}", summary(k).to_lowercase())
            } else {
                summary(k)
            },
            href: format!("{}#region", here(&f.machine_name, k)),
            current: *k == v.region,
        })
        .collect();
    let in_region: Vec<&svc::Block> = blocks.iter().filter(|b| b.region == v.region).collect();
    let n = in_region.len();
    let rows = in_region
        .iter()
        .enumerate()
        .map(|(i, b)| {
            let editing = v.edit == Some(b.id);
            let input = v.input.as_ref().filter(|_| editing);
            BlockRow {
                id: b.id.to_string(),
                title: b.title(),
                sub: b.sub(),
                editing,
                kind: b.kind.clone(),
                heading: input.map_or(b.heading.clone(), |x| x.heading.clone()),
                body: typed_body(&b.kind, input.map_or(b.body.as_str(), |x| x.body.as_str())),
                menus: choices(&menus, b.menu.as_deref(), "Choose a menu"),
                listings: choices(&listings, b.listing.as_deref(), "Choose a listing"),
                positions: positions(n, i + 1),
                edit_href: format!(
                    "{}&edit={}#b-{}",
                    here(&f.machine_name, &v.region),
                    b.id,
                    b.id
                ),
            }
        })
        .collect();
    let (label, help) = REGIONS
        .iter()
        .find(|r| r.0 == v.region)
        .map(|r| (r.1, r.2))
        .unwrap_or(("Footer", ""));
    let region_help = match v.region.as_str() {
        "header" => "Beside the site name at the top of every page that uses this template. The first menu here is the main menu: breadcrumbs and section menus follow it.".to_owned(),
        "side" => "Beside the page on wide screens and after it on phones, on every page that uses this template.".to_owned(),
        _ => format!("{help}. Sections here show on every page that uses this template."),
    };
    let input = v.input.clone().unwrap_or_default();
    let adding = if ["menu", "text", "listing"].contains(&v.adding.as_str())
        || (v.adding == "search" && v.region == "header")
    {
        v.adding.clone()
    } else {
        String::new()
    };
    html(
        status,
        crate::timing::render(&FramePage {
            shell,
            frames: frame_choices,
            here: here(&f.machine_name, &v.region),
            frame: f.machine_name.clone(),
            region: v.region.clone(),
            region_label: label.to_owned(),
            region_help,
            regions,
            main_box: "The page itself, its sections".into(),
            text_help: TEXT_HELP,
            label_help: "The words above the box. Leave empty for \u{201c}Search this site\u{201d}.",
            hint_help: "An example under the label, like: For example: mooring permit",
            sortable: v.edit.is_none(),
            rows,
            add_menus: choices(&menus, input.menu.as_deref(), "Choose a menu"),
            add_listings: choices(&listings, input.listing.as_deref(), "Choose a listing"),
            add_heading: input.heading.clone(),
            add_body: typed_body(&adding, &input.body),
            adding,
            errors: v.errors,
            saved: v.saved,
        }),
    )
}

/// A block's words as its form shows them: formatted text as it is typed, a search box's hint
/// as it is.
fn typed_body(kind: &str, body: &str) -> String {
    if kind == "search" {
        body.to_owned()
    } else {
        crate::content::plain::to_text(body)
    }
}

fn block_input(f: &Form, kind: &str) -> BlockInput {
    let opt = |k: &str| {
        let v = f.get(k).trim();
        (!v.is_empty()).then(|| v.to_owned())
    };
    BlockInput {
        kind: kind.to_owned(),
        heading: f.get("heading").trim().to_owned(),
        // Typed as plain text (## headings, - lists, **bold**, [words](/address)), stored as
        // the formatted-text subset, as on C09.
        body: if kind == "search" {
            f.get("body").trim().to_owned()
        } else {
            crate::content::plain::to_html(f.get("body").trim())
        },
        menu: opt("menu"),
        listing: opt("listing"),
    }
}

async fn add_block(
    State(s): State<AppState>,
    ed: Editor,
    Path(frame): Path<String>,
    f: Form,
) -> PageResult {
    let region = f.get("region").to_owned();
    let input = block_input(&f, f.get("kind"));
    let mut tx = s.db.begin().await?;
    let site = crate::theme::site_id(&mut tx).await?;
    match svc::add_block(&mut tx, site, &ed.actor, &frame, &region, input.clone()).await {
        Ok((id, purge)) => {
            tx.commit().await?;
            purge.send();
            Ok(see_other(&format!(
                "{}&saved=1#b-{id}",
                here(&frame, &region)
            )))
        }
        Err(p) => {
            drop(tx);
            let errors = fixable(p)?;
            let mut c = s.db.acquire().await?;
            render(
                &mut c,
                &ed,
                View {
                    frame,
                    region,
                    adding: input.kind.clone(),
                    input: Some(input),
                    errors,
                    ..View::default()
                },
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await
        }
    }
}

async fn block_place(
    c: &mut sqlx::PgConnection,
    site: Uuid,
    id: Uuid,
) -> Result<(String, String, String), Problem> {
    let row: Option<(String, String, String)> = crate::timing::db(
        sqlx::query_as(
            "SELECT f.machine_name, b.region, b.kind FROM frame_block b JOIN page_frame f ON f.id = b.frame_id
              WHERE b.id = $1 AND f.site_id = $2",
        )
        .bind(id)
        .bind(site)
        .fetch_optional(c),
    )
    .await?;
    row.ok_or_else(|| Problem::not_found("Block"))
}

async fn save_block(
    State(s): State<AppState>,
    ed: Editor,
    Path(id): Path<Uuid>,
    f: Form,
) -> PageResult {
    let mut tx = s.db.begin().await?;
    let site = crate::theme::site_id(&mut tx).await?;
    let (frame, region, kind) = block_place(&mut tx, site, id).await?;
    let input = block_input(&f, &kind);
    let result = async {
        let mut purge = svc::update_block(&mut tx, site, &ed.actor, id, input.clone()).await?;
        if let Ok(p) = f.get("position").parse::<usize>() {
            purge.extend(
                svc::arrange_region(&mut tx, site, &ed.actor, &frame, &region, &[(id, p)]).await?,
            );
        }
        Ok::<_, Problem>(purge)
    }
    .await;
    match result {
        Ok(purge) => {
            tx.commit().await?;
            purge.send();
            Ok(see_other(&format!(
                "{}&saved=1#b-{id}",
                here(&frame, &region)
            )))
        }
        Err(p) => {
            drop(tx);
            let errors = fixable(p)?;
            let mut c = s.db.acquire().await?;
            render(
                &mut c,
                &ed,
                View {
                    frame,
                    region,
                    edit: Some(id),
                    input: Some(input),
                    errors,
                    ..View::default()
                },
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await
        }
    }
}

async fn delete_block(State(s): State<AppState>, ed: Editor, Path(id): Path<Uuid>) -> PageResult {
    let mut tx = s.db.begin().await?;
    let site = crate::theme::site_id(&mut tx).await?;
    let (frame, region, _) = block_place(&mut tx, site, id).await?;
    let purge = svc::delete_block(&mut tx, site, &ed.actor, id).await?;
    tx.commit().await?;
    purge.send();
    Ok(see_other(&format!(
        "{}&saved=1#region",
        here(&frame, &region)
    )))
}

/// "Save frame": the order of the blocks in the region on screen.
async fn save_order(
    State(s): State<AppState>,
    ed: Editor,
    Path(frame): Path<String>,
    f: Form,
) -> PageResult {
    let region = f.get("region").to_owned();
    let ids = f.all("block");
    let pos = f.all("block_pos");
    let order: Vec<(Uuid, usize)> = ids
        .iter()
        .zip(pos.iter())
        .filter_map(|(i, p)| Some((Uuid::parse_str(i).ok()?, p.parse().ok()?)))
        .collect();
    let mut tx = s.db.begin().await?;
    let site = crate::theme::site_id(&mut tx).await?;
    let purge = if order.is_empty() {
        svc::get(&mut tx, site, &frame).await?;
        Default::default()
    } else {
        svc::arrange_region(&mut tx, site, &ed.actor, &frame, &region, &order).await?
    };
    tx.commit().await?;
    purge.send();
    let region = if REGIONS.iter().any(|r| r.0 == region) {
        region
    } else {
        "footer".into()
    };
    Ok(see_other(&format!("{}&saved=1", here(&frame, &region))))
}
