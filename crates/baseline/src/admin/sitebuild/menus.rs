//! S09 (menus) and S10 (the menu editor), new menu and the delete confirm.
//!
//! S10's "Add a link" works without script: type part of a page's title or address and press
//! Add to menu. One match is added at once; several come back as a choice.

use super::taxonomies::{ConfirmPage, NamedForm};
use super::{
    BASE, Editor, PAGE, count, fixable, html, link, moved_words, page_href, positions, post,
    see_other, shell,
};
use crate::AppState;
use crate::admin::structure::{Errors, Form, PageResult, Query};
use crate::content::Problem;
use crate::manifest::{Route, Routes};
use crate::menus::{self as svc, LinkInput, MenuInput};
use crate::taxonomy::Placement;
use askama::Template;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post as post_route};
use baseline_ui::{Choice, Crumb, Shell};
use uuid::Uuid;

const LIST: &[&str] = &["crates/baseline/templates/admin/sitebuild/menus.html"];
const EDITOR: &[&str] = &["crates/baseline/templates/admin/sitebuild/menu.html"];
const FORM: &[&str] = &["crates/baseline/templates/admin/sitebuild/named_form.html"];
const CONFIRM: &[&str] = &["crates/baseline/templates/admin/sitebuild/confirm.html"];

pub fn routes(r: Routes) -> Routes {
    let main = &[("name", "main")][..];
    let one = &[("name", "main"), ("id", crate::menus::api::SAMPLE_LINK)][..];
    r.add(
        Route {
            path: "/admin/structure/menus",
            templates: LIST,
            ..PAGE
        },
        get(list),
    )
    .add(
        Route {
            path: "/admin/structure/menus/new",
            templates: FORM,
            ..PAGE
        },
        get(new),
    )
    .add(
        post("/admin/structure/menus", "label=Quick+links"),
        post_route(create),
    )
    .add(
        Route {
            path: "/admin/structure/menus/{name}",
            params: main,
            templates: EDITOR,
            ..PAGE
        },
        get(editor),
    )
    .add(
        Route {
            params: main,
            ..post("/admin/structure/menus/{name}", "label=Main+menu")
        },
        post_route(save_settings),
    )
    .add(
        Route {
            params: main,
            ..post("/admin/structure/menus/{name}/links", "add-q=about")
        },
        post_route(add_link),
    )
    .add(
        Route {
            params: one,
            ..post(
                "/admin/structure/menus/{name}/links/{id}",
                "link-label=Services",
            )
        },
        post_route(save_link),
    )
    .add(
        Route {
            params: one,
            ..post("/admin/structure/menus/{name}/links/{id}/delete", "")
        },
        post_route(delete_link),
    )
    .add(
        Route {
            path: "/admin/structure/menus/{name}/delete",
            params: main,
            templates: CONFIRM,
            ..PAGE
        },
        get(confirm_delete),
    )
    .add(
        Route {
            params: main,
            ..post("/admin/structure/menus/{name}/delete", "")
        },
        post_route(delete),
    )
}

fn href(name: &str) -> String {
    format!("{BASE}/menus/{name}")
}

// --- S09 ------------------------------------------------------------------------------------

struct Row {
    href: String,
    label: String,
    links: String,
    appears: String,
    changed: String,
}

#[derive(Template)]
#[template(path = "admin/sitebuild/menus.html")]
struct ListPage {
    shell: Shell,
    rows: Vec<Row>,
    total: String,
}

fn short_day(at: chrono::DateTime<chrono::Utc>) -> String {
    let d = crate::listings::human_day(&at.format("%Y-%m-%d").to_string());
    // "Dec 2, 2026" → "Dec 2" in the current year.
    let this_year = chrono::Utc::now().format(", %Y").to_string();
    d.strip_suffix(&this_year).map_or(d.clone(), str::to_owned)
}

async fn list(State(s): State<AppState>, ed: Editor) -> PageResult {
    let mut c = s.db.acquire().await?;
    let (shell, site) = shell(&mut c, &ed, "Menus", vec![Crumb::here("Menus")]).await?;
    let all = svc::list(&mut c, site).await?;
    let total = count(all.len() as i64, "menu", "menus");
    let rows = all
        .into_iter()
        .map(|m| Row {
            href: href(&m.menu.machine_name),
            label: m.menu.label,
            links: count(m.links, "link", "links"),
            appears: m.appears,
            changed: if m.updated_by_name.is_empty() {
                short_day(m.menu.updated_at)
            } else {
                format!("{}, by {}", short_day(m.menu.updated_at), m.updated_by_name)
            },
        })
        .collect();
    html(
        StatusCode::OK,
        crate::timing::render(&ListPage { shell, rows, total }),
    )
}

// --- New menu ---------------------------------------------------------------------------------

async fn new(State(s): State<AppState>, ed: Editor) -> PageResult {
    let mut c = s.db.acquire().await?;
    new_form(
        &mut c,
        &ed,
        MenuInput::default(),
        Errors::default(),
        StatusCode::OK,
    )
    .await
}

async fn new_form(
    c: &mut sqlx::PgConnection,
    ed: &Editor,
    input: MenuInput,
    errors: Errors,
    status: StatusCode,
) -> PageResult {
    let (shell, _) = shell(
        c,
        ed,
        "Menus",
        vec![link(&page_href("Menus"), "Menus"), Crumb::here("New menu")],
    )
    .await?;
    html(
        status,
        crate::timing::render(&NamedForm {
            shell,
            title: "New menu".into(),
            icon: "network",
            action: format!("{BASE}/menus"),
            cancel: page_href("Menus"),
            save_label: "Create menu",
            is_new: true,
            noun: "menu",
            label_value: input.label,
            description: input.description,
            machine_name: input.machine_name,
            errors,
            delete_href: String::new(),
            delete_help: String::new(),
        }),
    )
}

fn menu_input(f: &Form) -> MenuInput {
    MenuInput {
        machine_name: f.get("machine_name").trim().to_owned(),
        label: f.get("label").trim().to_owned(),
        description: f.get("description").trim().to_owned(),
    }
}

async fn create(State(s): State<AppState>, ed: Editor, f: Form) -> PageResult {
    let input = menu_input(&f);
    let mut tx = s.db.begin().await?;
    let site = crate::theme::site_id(&mut tx).await?;
    match svc::create(&mut tx, site, &ed.actor, input.clone()).await {
        Ok(m) => {
            tx.commit().await?;
            Ok(see_other(&href(&m.machine_name)))
        }
        Err(p) => {
            drop(tx);
            let errors = fixable(p)?;
            let mut c = s.db.acquire().await?;
            new_form(&mut c, &ed, input, errors, StatusCode::UNPROCESSABLE_ENTITY).await
        }
    }
}

// --- S10 ------------------------------------------------------------------------------------

/// The site's languages other than the default: (code, name).
async fn other_languages(
    c: &mut sqlx::PgConnection,
    site: Uuid,
) -> Result<Vec<(String, String)>, Problem> {
    Ok(crate::content::languages::load(c, site)
        .await?
        .list
        .into_iter()
        .filter(|l| !l.is_default)
        .map(|l| (l.code, l.name))
        .collect())
}

/// A link's title in one other language, for S10's edit row.
struct LinkTitle {
    code: String,
    /// Where a problem with it is reported (`translations.es`).
    key: String,
    name: String,
    value: String,
}

struct LinkRow {
    /// Its titles in other languages: the edit fields, and a line on the row.
    titles: Vec<LinkTitle>,
    titles_line: String,
    id: String,
    url_help: String,
    label: String,
    sub: bool,
    target: String,
    path: String,
    hidden: bool,
    edit_href: String,
    editing: bool,
    url: String,
    parents: Vec<Choice>,
    positions: Vec<Choice>,
}

struct Found {
    id: String,
    title: String,
    path: String,
}

#[derive(Template)]
#[template(path = "admin/sitebuild/menu.html")]
struct EditorPage {
    shell: Shell,
    moved: String,
    /// Drag to reorder (sort.js), off while a link is open for editing.
    sortable: bool,
    title: String,
    base: String,
    lead: String,
    rows: Vec<LinkRow>,
    preview: Vec<(String, Vec<String>)>,
    preview_note: String,
    label_value: String,
    description: String,
    add_label: String,
    add_q: String,
    add_url: String,
    add_parents: Vec<Choice>,
    found: Vec<Found>,
    errors: Errors,
    saved: bool,
    machine_name: String,
}

#[derive(Default)]
struct View {
    edit: Option<Uuid>,
    edit_label: Option<String>,
    edit_url: Option<String>,
    add_label: String,
    add_q: String,
    add_url: String,
    add_parent: Option<Uuid>,
    found: Vec<(Uuid, String, String)>,
    label_value: Option<String>,
    description: Option<String>,
    errors: Errors,
    saved: bool,
    /// A link whose place just changed: say where it is now.
    moved: Option<Uuid>,
}

async fn editor(
    State(s): State<AppState>,
    ed: Editor,
    Path(name): Path<String>,
    Query(q): Query,
) -> PageResult {
    let view = View {
        edit: Uuid::parse_str(q.get("edit")).ok(),
        saved: q.has("saved"),
        moved: Uuid::parse_str(q.get("moved")).ok(),
        ..View::default()
    };
    let mut c = s.db.acquire().await?;
    editor_page(&mut c, &ed, &name, view, StatusCode::OK).await
}

async fn editor_page(
    c: &mut sqlx::PgConnection,
    ed: &Editor,
    name: &str,
    view: View,
    status: StatusCode,
) -> PageResult {
    let site = crate::theme::site_id(c).await?;
    let m = svc::get(c, site, name).await?;
    let links = svc::links(c, m.id).await?;
    let appears = svc::list(c, site)
        .await?
        .into_iter()
        .find(|x| x.menu.machine_name == name)
        .map(|x| x.appears)
        .unwrap_or_default();
    let (shell, _) = shell(
        c,
        ed,
        "Menus",
        vec![
            link(&page_href("Menus"), "Menus"),
            Crumb::here(m.label.clone()),
        ],
    )
    .await?;
    let base = href(name);
    let others = other_languages(c, site).await?;
    let tops: Vec<&svc::TreeLink> = links.iter().filter(|l| l.depth == 0).collect();
    let rows = links
        .iter()
        .map(|l| {
            let editing = view.edit == Some(l.link.id);
            let siblings: Vec<&svc::TreeLink> = links
                .iter()
                .filter(|x| x.link.parent_id == l.link.parent_id)
                .collect();
            let pos = siblings
                .iter()
                .position(|x| x.link.id == l.link.id)
                .map_or(1, |p| p + 1);
            let has_children = links.iter().any(|x| x.link.parent_id == Some(l.link.id));
            let mut parents = vec![Choice::new("", "Top level", "", l.link.parent_id.is_none())];
            if !has_children {
                for t in &tops {
                    if t.link.id != l.link.id {
                        parents.push(Choice::new(
                            &t.link.id.to_string(),
                            &format!("Under {}", t.link.label),
                            "",
                            l.link.parent_id == Some(t.link.id),
                        ));
                    }
                }
            }
            let titles: Vec<LinkTitle> = others
                .iter()
                .map(|(code, lname)| LinkTitle {
                    key: format!("translations.{code}"),
                    code: code.clone(),
                    name: lname.clone(),
                    value: l
                        .link
                        .translations
                        .get(code)
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_owned(),
                })
                .collect();
            let titles_line = titles
                .iter()
                .filter(|t| !t.value.is_empty())
                .map(|t| format!("{}: {}", t.name, t.value))
                .collect::<Vec<_>>()
                .join(" · ");
            LinkRow {
                titles,
                titles_line,
                id: l.link.id.to_string(),
                url_help: match &l.link.title {
                    Some(t) => format!(
                        "The page {t}. It follows the page if its address changes. Type another address to link somewhere else."
                    ),
                    None => "Where the link goes.".to_owned(),
                },
                label: if editing {
                    view.edit_label.clone().unwrap_or_else(|| l.link.label.clone())
                } else {
                    l.link.label.clone()
                },
                sub: l.depth > 0,
                target: l
                    .link
                    .title
                    .clone()
                    .unwrap_or_else(|| "An address".into()),
                path: l.link.href.clone(),
                hidden: !l.link.live,
                edit_href: format!("{base}?edit={}#l-{}", l.link.id, l.link.id),
                editing,
                url: if editing {
                    view.edit_url
                        .clone()
                        .unwrap_or_else(|| l.link.href.clone())
                } else {
                    String::new()
                },
                parents,
                positions: positions(siblings.len(), pos),
            }
        })
        .collect();
    // As visitors get it: the raw-HTML theme draws the menu as a plain nested list.
    let preview: Vec<(String, Vec<String>)> = tops
        .iter()
        .filter(|t| t.link.live)
        .map(|t| {
            let kids = links
                .iter()
                .filter(|x| x.link.parent_id == Some(t.link.id) && x.link.live)
                .map(|x| x.link.label.clone())
                .collect();
            (t.link.label.clone(), kids)
        })
        .collect();
    let preview_note = tops
        .iter()
        .find_map(|t| {
            let kids: Vec<String> = links
                .iter()
                .filter(|x| x.link.parent_id == Some(t.link.id) && x.link.live)
                .map(|x| x.link.label.clone())
                .collect();
            if kids.is_empty() {
                return None;
            }
            let names = match kids.len() {
                1 => kids[0].clone(),
                n => format!("{} and {}", kids[..n - 1].join(", "), kids[n - 1]),
            };
            Some(format!(
                "The header shows the top level. {names} {} beside the pages under {}.",
                if kids.len() == 1 {
                    "is listed"
                } else {
                    "are listed"
                },
                t.link.label
            ))
        })
        .unwrap_or_default();
    let mut add_parents = vec![Choice::new("", "Top level", "", view.add_parent.is_none())];
    for t in &tops {
        add_parents.push(Choice::new(
            &t.link.id.to_string(),
            &format!("Under {}", t.link.label),
            "",
            view.add_parent == Some(t.link.id),
        ));
    }
    let lead = format!(
        "{}, {}",
        count(links.len() as i64, "link", "links"),
        appears.to_lowercase()
    );
    html(
        status,
        crate::timing::render(&EditorPage {
            shell,
            sortable: view.edit.is_none(),
            moved: view.moved.map_or(String::new(), |id| {
                let rows: Vec<(Uuid, Option<Uuid>, &str)> = links
                    .iter()
                    .map(|l| (l.link.id, l.link.parent_id, l.link.label.as_str()))
                    .collect();
                moved_words(&rows, id)
            }),
            title: m.label.clone(),
            base,
            lead,
            rows,
            preview,
            preview_note,
            label_value: view.label_value.unwrap_or(m.label),
            description: view.description.unwrap_or(m.description),
            add_label: view.add_label,
            add_q: view.add_q,
            add_url: view.add_url,
            add_parents,
            found: view
                .found
                .into_iter()
                .map(|(id, title, path)| Found {
                    id: id.to_string(),
                    title,
                    path,
                })
                .collect(),
            errors: view.errors,
            saved: view.saved,
            machine_name: m.machine_name,
        }),
    )
}

async fn save_settings(
    State(s): State<AppState>,
    ed: Editor,
    Path(name): Path<String>,
    f: Form,
) -> PageResult {
    let input = menu_input(&f);
    let mut tx = s.db.begin().await?;
    let site = crate::theme::site_id(&mut tx).await?;
    match svc::update(&mut tx, site, &ed.actor, &name, input.clone()).await {
        Ok((_, purge)) => {
            tx.commit().await?;
            purge.send();
            Ok(see_other(&format!("{}?saved=1", href(&name))))
        }
        Err(p) => {
            drop(tx);
            let errors = fixable(p)?;
            let mut c = s.db.acquire().await?;
            editor_page(
                &mut c,
                &ed,
                &name,
                View {
                    label_value: Some(input.label),
                    description: Some(input.description),
                    errors,
                    ..View::default()
                },
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await
        }
    }
}

async fn add_link(
    State(s): State<AppState>,
    ed: Editor,
    Path(name): Path<String>,
    f: Form,
) -> PageResult {
    let label = f.get("add-label").trim().to_owned();
    let q = f.get("add-q").trim().to_owned();
    let url = f.get("add-url").trim().to_owned();
    let parent = Uuid::parse_str(f.get("add-parent")).ok();
    let mut item = Uuid::parse_str(f.get("item")).ok();
    let mut tx = s.db.begin().await?;
    let site = crate::theme::site_id(&mut tx).await?;
    let mut found = Vec::new();
    let mut page_title = String::new();
    if item.is_none() && url.is_empty() && !q.is_empty() {
        found = svc::search_pages(&mut tx, site, &q).await?;
        let exact: Vec<&(Uuid, String, String)> = found
            .iter()
            .filter(|(_, t, p)| p == &q || t.eq_ignore_ascii_case(&q))
            .collect();
        if exact.len() == 1 {
            item = Some(exact[0].0);
            page_title = exact[0].1.clone();
        } else if found.len() == 1 {
            item = Some(found[0].0);
            page_title = found[0].1.clone();
        }
    } else if let Some(id) = item {
        page_title = crate::timing::db(
            sqlx::query_scalar("SELECT title FROM content_item WHERE id = $1 AND site_id = $2")
                .bind(id)
                .bind(site)
                .fetch_optional(&mut *tx),
        )
        .await?
        .unwrap_or_default();
    }
    let input = LinkInput {
        label: if label.is_empty() {
            page_title
        } else {
            label.clone()
        },
        item_id: item,
        url: (!url.is_empty()).then(|| url.clone()),
        parent_id: parent,
        translations: None,
    };
    let result = if item.is_none() && url.is_empty() && !q.is_empty() {
        Err(Problem::validation(vec![
            crate::content::error::FieldError::new(
                "q",
                "choose",
                if found.is_empty() {
                    format!("No live page matches “{q}”. Try other words, or paste an address.")
                } else {
                    format!(
                        "{} match. Choose one.",
                        count(found.len() as i64, "page", "pages")
                    )
                },
            ),
        ]))
    } else {
        svc::add_link(&mut tx, site, &ed.actor, &name, input).await
    };
    match result {
        Ok((l, purge)) => {
            tx.commit().await?;
            purge.send();
            Ok(see_other(&format!("{}?saved=1#l-{}", href(&name), l.id)))
        }
        Err(p) => {
            drop(tx);
            let errors = fixable(p)?;
            let mut c = s.db.acquire().await?;
            editor_page(
                &mut c,
                &ed,
                &name,
                View {
                    add_label: label,
                    add_q: q,
                    add_url: url,
                    add_parent: parent,
                    found,
                    errors,
                    ..View::default()
                },
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await
        }
    }
}

async fn save_link(
    State(s): State<AppState>,
    ed: Editor,
    Path((name, id)): Path<(String, Uuid)>,
    f: Form,
) -> PageResult {
    let label = f.get("link-label").trim().to_owned();
    let url = f.get("link-url").trim().to_owned();
    let parent = Uuid::parse_str(f.get("link-parent")).ok();
    let position: Option<usize> = f.get("link-position").parse().ok();
    let mut moved = false;
    let mut tx = s.db.begin().await?;
    let site = crate::theme::site_id(&mut tx).await?;
    // Titles in the site's other languages, as typed (T02).
    let others = other_languages(&mut tx, site).await?;
    let typed: std::collections::BTreeMap<String, String> = others
        .iter()
        .filter(|(code, _)| f.has(&format!("link-label-{code}")))
        .map(|(code, _)| {
            (
                code.clone(),
                f.get(&format!("link-label-{code}")).trim().to_owned(),
            )
        })
        .collect();
    let result = async {
        let m = svc::get(&mut tx, site, &name).await?;
        let all = svc::links(&mut tx, m.id).await?;
        let l = all
            .iter()
            .find(|l| l.link.id == id)
            .ok_or_else(|| Problem::not_found("Link"))?
            .link
            .clone();
        let was = all
            .iter()
            .filter(|x| x.link.parent_id == l.parent_id)
            .position(|x| x.link.id == id)
            .map(|p| p + 1);
        moved = (f.has("link-parent") && parent != l.parent_id)
            || (position.is_some() && parent == l.parent_id && position != was);
        // An address typed in replaces the page; otherwise the link keeps its target.
        let (item_id, url) = if url.is_empty() || (l.item_id.is_some() && url == l.href) {
            (l.item_id, l.url.clone())
        } else {
            (None, Some(url.clone()))
        };
        let mut purge = Default::default();
        let translations_changed = typed.iter().any(|(code, v)| {
            l.translations
                .get(code)
                .and_then(|x| x.as_str())
                .unwrap_or("")
                != v
        });
        if l.label != label
            || translations_changed
            || l.url != url
            || l.item_id != item_id
            || (f.has("link-parent") && parent != l.parent_id)
        {
            purge = svc::update_link(
                &mut tx,
                site,
                &ed.actor,
                id,
                LinkInput {
                    label: label.clone(),
                    item_id,
                    url,
                    parent_id: if f.has("link-parent") {
                        parent
                    } else {
                        l.parent_id
                    },
                    translations: (!typed.is_empty()).then(|| typed.clone()),
                },
            )
            .await?;
        }
        if let Some(p) = position
            && parent == l.parent_id
        {
            let more = svc::arrange_links(
                &mut tx,
                site,
                &ed.actor,
                &name,
                &[Placement {
                    id,
                    parent_id: parent,
                    position: p,
                }],
                &[],
            )
            .await?;
            let mut all: crate::content::render::Purge = purge;
            all.extend(more);
            return Ok(all);
        }
        Ok::<_, Problem>(purge)
    }
    .await;
    match result {
        Ok(purge) => {
            tx.commit().await?;
            purge.send();
            let and = if moved {
                format!("&moved={id}")
            } else {
                String::new()
            };
            Ok(see_other(&format!("{}?saved=1{and}#l-{id}", href(&name))))
        }
        Err(p) => {
            drop(tx);
            let errors = fixable(p)?;
            let mut c = s.db.acquire().await?;
            editor_page(
                &mut c,
                &ed,
                &name,
                View {
                    edit: Some(id),
                    edit_label: Some(label),
                    edit_url: Some(url),
                    errors,
                    ..View::default()
                },
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await
        }
    }
}

async fn delete_link(
    State(s): State<AppState>,
    ed: Editor,
    Path((name, id)): Path<(String, Uuid)>,
) -> PageResult {
    let mut tx = s.db.begin().await?;
    let site = crate::theme::site_id(&mut tx).await?;
    let purge = svc::delete_link(&mut tx, site, &ed.actor, id).await?;
    tx.commit().await?;
    purge.send();
    Ok(see_other(&format!("{}?saved=1", href(&name))))
}

async fn confirm_delete(
    State(s): State<AppState>,
    ed: Editor,
    Path(name): Path<String>,
) -> PageResult {
    let mut c = s.db.acquire().await?;
    let site = crate::theme::site_id(&mut c).await?;
    let m = svc::get(&mut c, site, &name).await?;
    let n = svc::links(&mut c, m.id).await?.len() as i64;
    let (shell, _) = shell(
        &mut c,
        &ed,
        "Menus",
        vec![
            link(&page_href("Menus"), "Menus"),
            link(&href(&name), &m.label),
            Crumb::here("Delete"),
        ],
    )
    .await?;
    html(
        StatusCode::OK,
        crate::timing::render(&ConfirmPage {
            shell,
            title: format!("Delete {}?", m.label),
            body: format!(
                "This deletes the menu and its {} for good, and takes it off every page that shows it.",
                count(n, "link", "links")
            ),
            action: format!("{}/delete", href(&name)),
            confirm: "Delete menu".into(),
            cancel: href(&name),
        }),
    )
}

async fn delete(State(s): State<AppState>, ed: Editor, Path(name): Path<String>) -> PageResult {
    let mut tx = s.db.begin().await?;
    let site = crate::theme::site_id(&mut tx).await?;
    let purge = svc::delete(&mut tx, site, &ed.actor, &name).await?;
    tx.commit().await?;
    purge.send();
    Ok(see_other(&page_href("Menus")))
}
