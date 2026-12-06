//! S07 (taxonomies) and S08 (a taxonomy's terms), the taxonomy settings form and the delete
//! confirms.

use super::{
    BASE, Editor, LAYOUT, PAGE, count, fixable, html, link, page_href, positions, post, see_other,
    shell,
};
use crate::AppState;
use crate::admin::structure::{Errors, Form, PageResult};
use crate::content::Problem;
use crate::manifest::{Route, Routes};
use crate::taxonomy::{self as svc, Placement, TermInput, VocabularyInput};
use askama::Template;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post as post_route};
use baseline_ui::{Choice, Crumb, Shell};
use uuid::Uuid;

const LIST: &[&str] = &["crates/baseline/templates/admin/sitebuild/taxonomies.html"];
const TERMS: &[&str] = &["crates/baseline/templates/admin/sitebuild/terms.html"];
const FORM: &[&str] = &["crates/baseline/templates/admin/sitebuild/named_form.html"];
const CONFIRM: &[&str] = &["crates/baseline/templates/admin/sitebuild/confirm.html"];

pub fn routes(r: Routes) -> Routes {
    let topics = &[("name", "topics")][..];
    let term = &[
        ("name", "topics"),
        ("id", crate::taxonomy::api::SAMPLE_TERM),
    ][..];
    let _ = LAYOUT;
    r.add(
        Route {
            path: "/admin/structure/taxonomies",
            templates: LIST,
            ..PAGE
        },
        get(list),
    )
    .add(
        Route {
            path: "/admin/structure/taxonomies/new",
            templates: FORM,
            ..PAGE
        },
        get(new),
    )
    .add(
        post("/admin/structure/taxonomies", "label=Places"),
        post_route(create),
    )
    .add(
        Route {
            path: "/admin/structure/taxonomies/{name}",
            params: topics,
            templates: TERMS,
            ..PAGE
        },
        get(terms),
    )
    .add(
        Route {
            path: "/admin/structure/taxonomies/{name}/settings",
            params: topics,
            templates: FORM,
            ..PAGE
        },
        get(settings),
    )
    .add(
        Route {
            params: topics,
            ..post(
                "/admin/structure/taxonomies/{name}/settings",
                "label=Topics",
            )
        },
        post_route(save_settings),
    )
    .add(
        Route {
            path: "/admin/structure/taxonomies/{name}/delete",
            params: topics,
            templates: CONFIRM,
            ..PAGE
        },
        get(confirm_delete),
    )
    .add(
        Route {
            params: topics,
            ..post("/admin/structure/taxonomies/{name}/delete", "")
        },
        post_route(delete),
    )
    .add(
        Route {
            params: topics,
            ..post("/admin/structure/taxonomies/{name}/terms", "new-name=Parks")
        },
        post_route(add_term),
    )
    .add(
        Route {
            params: term,
            ..post(
                "/admin/structure/taxonomies/{name}/terms/{id}",
                "name=Permits",
            )
        },
        post_route(save_term),
    )
    .add(
        Route {
            path: "/admin/structure/taxonomies/{name}/terms/{id}/delete",
            params: term,
            templates: CONFIRM,
            ..PAGE
        },
        get(confirm_delete_term),
    )
    .add(
        Route {
            params: term,
            ..post("/admin/structure/taxonomies/{name}/terms/{id}/delete", "")
        },
        post_route(delete_term),
    )
}

fn href(name: &str) -> String {
    format!("{BASE}/taxonomies/{name}")
}

// --- S07 ------------------------------------------------------------------------------------

struct Row {
    href: String,
    label: String,
    description: String,
    terms: String,
    used_by: String,
    /// The phone's line under the name.
    sub: String,
}

#[derive(Template)]
#[template(path = "admin/sitebuild/taxonomies.html")]
struct ListPage {
    shell: Shell,
    rows: Vec<Row>,
    total: String,
}

async fn list(State(s): State<AppState>, ed: Editor) -> PageResult {
    let mut c = s.db.acquire().await?;
    let (shell, site) = shell(&mut c, &ed, "Taxonomies", vec![Crumb::here("Taxonomies")]).await?;
    let all = svc::list(&mut c, site).await?;
    let total = count(all.len() as i64, "taxonomy", "taxonomies");
    let rows = all
        .into_iter()
        .map(|v| {
            let used_by = if v.used_by.is_empty() {
                "Not used by a content type yet".to_owned()
            } else {
                v.used_by.join(", ")
            };
            Row {
                href: href(&v.vocabulary.machine_name),
                label: v.vocabulary.label,
                description: v.vocabulary.description,
                terms: crate::admin::structure::thousands(v.terms),
                sub: format!(
                    "{} · {}",
                    count(v.terms, "term", "terms"),
                    if v.used_by.is_empty() {
                        used_by.clone()
                    } else {
                        format!("used by {used_by}")
                    }
                ),
                used_by,
            }
        })
        .collect();
    html(
        StatusCode::OK,
        crate::timing::render(&ListPage { shell, rows, total }),
    )
}

// --- New taxonomy, settings ------------------------------------------------------------------

/// The small "name, description" form shared by new taxonomy, taxonomy settings, new menu.
#[derive(Template)]
#[template(path = "admin/sitebuild/named_form.html")]
pub(super) struct NamedForm {
    pub shell: Shell,
    pub title: String,
    pub icon: &'static str,
    pub action: String,
    pub cancel: String,
    pub save_label: &'static str,
    pub is_new: bool,
    pub noun: &'static str,
    pub label_value: String,
    pub description: String,
    pub machine_name: String,
    pub errors: Errors,
    pub delete_href: String,
    pub delete_help: String,
}

impl NamedForm {
    fn err(&self, k: &str) -> String {
        self.errors.get(k)
    }
    fn delete_label(&self) -> String {
        format!("Delete {}", self.noun)
    }
}

async fn new(State(s): State<AppState>, ed: Editor) -> PageResult {
    let mut c = s.db.acquire().await?;
    new_form(
        &mut c,
        &ed,
        VocabularyInput::default(),
        Errors::default(),
        StatusCode::OK,
    )
    .await
}

async fn new_form(
    c: &mut sqlx::PgConnection,
    ed: &Editor,
    input: VocabularyInput,
    errors: Errors,
    status: StatusCode,
) -> PageResult {
    let (shell, _) = shell(
        c,
        ed,
        "Taxonomies",
        vec![
            link(&page_href("Taxonomies"), "Taxonomies"),
            Crumb::here("New taxonomy"),
        ],
    )
    .await?;
    html(
        status,
        crate::timing::render(&NamedForm {
            shell,
            title: "New taxonomy".into(),
            icon: "network",
            action: format!("{BASE}/taxonomies"),
            cancel: page_href("Taxonomies"),
            save_label: "Create taxonomy",
            is_new: true,
            noun: "taxonomy",
            label_value: input.label,
            description: input.description,
            machine_name: input.machine_name,
            errors,
            delete_href: String::new(),
            delete_help: String::new(),
        }),
    )
}

fn vocab_input(f: &Form) -> VocabularyInput {
    VocabularyInput {
        machine_name: f.get("machine_name").trim().to_owned(),
        label: f.get("label").trim().to_owned(),
        description: f.get("description").trim().to_owned(),
    }
}

async fn create(State(s): State<AppState>, ed: Editor, f: Form) -> PageResult {
    let input = vocab_input(&f);
    let mut tx = s.db.begin().await?;
    let site = crate::theme::site_id(&mut tx).await?;
    match svc::create(&mut tx, site, &ed.actor, input.clone()).await {
        Ok(v) => {
            tx.commit().await?;
            Ok(see_other(&href(&v.machine_name)))
        }
        Err(p) => {
            drop(tx);
            let errors = fixable(p)?;
            let mut c = s.db.acquire().await?;
            new_form(&mut c, &ed, input, errors, StatusCode::UNPROCESSABLE_ENTITY).await
        }
    }
}

async fn settings(State(s): State<AppState>, ed: Editor, Path(name): Path<String>) -> PageResult {
    let mut c = s.db.acquire().await?;
    let site = crate::theme::site_id(&mut c).await?;
    let v = svc::get(&mut c, site, &name).await?;
    settings_form(
        &mut c,
        &ed,
        &name,
        VocabularyInput {
            machine_name: name.clone(),
            label: v.label.clone(),
            description: v.description,
        },
        &v.label,
        Errors::default(),
        StatusCode::OK,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn settings_form(
    c: &mut sqlx::PgConnection,
    ed: &Editor,
    name: &str,
    input: VocabularyInput,
    label: &str,
    errors: Errors,
    status: StatusCode,
) -> PageResult {
    let (shell, _) = shell(
        c,
        ed,
        "Taxonomies",
        vec![
            link(&page_href("Taxonomies"), "Taxonomies"),
            link(&href(name), label),
            Crumb::here("Settings"),
        ],
    )
    .await?;
    html(
        status,
        crate::timing::render(&NamedForm {
            shell,
            title: format!("{label} settings"),
            icon: "network",
            action: format!("{}/settings", href(name)),
            cancel: href(name),
            save_label: "Save taxonomy",
            is_new: false,
            noun: "taxonomy",
            label_value: input.label,
            description: input.description,
            machine_name: name.to_owned(),
            errors,
            delete_href: format!("{}/delete", href(name)),
            delete_help: "Deletes the taxonomy and every term in it. Content keeps working; it just stops showing those terms.".into(),
        }),
    )
}

async fn save_settings(
    State(s): State<AppState>,
    ed: Editor,
    Path(name): Path<String>,
    f: Form,
) -> PageResult {
    let input = vocab_input(&f);
    let mut tx = s.db.begin().await?;
    let site = crate::theme::site_id(&mut tx).await?;
    match svc::update(&mut tx, site, &ed.actor, &name, input.clone()).await {
        Ok(_) => {
            tx.commit().await?;
            Ok(see_other(&format!("{}?saved=1", href(&name))))
        }
        Err(p) => {
            drop(tx);
            let errors = fixable(p)?;
            let mut c = s.db.acquire().await?;
            let site = crate::theme::site_id(&mut c).await?;
            let v = svc::get(&mut c, site, &name).await?;
            settings_form(
                &mut c,
                &ed,
                &name,
                input,
                &v.label,
                errors,
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await
        }
    }
}

// --- Confirm pages ----------------------------------------------------------------------------

#[derive(Template)]
#[template(path = "admin/sitebuild/confirm.html")]
pub(super) struct ConfirmPage {
    pub shell: Shell,
    pub title: String,
    pub body: String,
    pub action: String,
    pub confirm: String,
    pub cancel: String,
}

async fn confirm_delete(
    State(s): State<AppState>,
    ed: Editor,
    Path(name): Path<String>,
) -> PageResult {
    let mut c = s.db.acquire().await?;
    let site = crate::theme::site_id(&mut c).await?;
    let v = svc::get(&mut c, site, &name).await?;
    let n = svc::tree(&mut c, v.id).await?.len() as i64;
    let (shell, _) = shell(
        &mut c,
        &ed,
        "Taxonomies",
        vec![
            link(&page_href("Taxonomies"), "Taxonomies"),
            link(&href(&name), &v.label),
            Crumb::here("Delete"),
        ],
    )
    .await?;
    html(
        StatusCode::OK,
        crate::timing::render(&ConfirmPage {
            shell,
            title: format!("Delete {}?", v.label),
            body: format!(
                "This deletes {} for good. Pages that show them stop showing them.",
                count(n, "term", "terms")
            ),
            action: format!("{}/delete", href(&name)),
            confirm: "Delete taxonomy".into(),
            cancel: format!("{}/settings", href(&name)),
        }),
    )
}

async fn delete(State(s): State<AppState>, ed: Editor, Path(name): Path<String>) -> PageResult {
    let mut tx = s.db.begin().await?;
    let site = crate::theme::site_id(&mut tx).await?;
    let purge = svc::delete(&mut tx, site, &ed.actor, &name).await?;
    tx.commit().await?;
    purge.send();
    Ok(see_other(&page_href("Taxonomies")))
}

// --- S08 ------------------------------------------------------------------------------------

struct TermRow {
    id: String,
    name: String,
    depth: usize,
    indent: usize,
    items: String,
    edit_href: String,
    editing: bool,
    parents: Vec<Choice>,
    positions: Vec<Choice>,
    delete_href: String,
}

#[derive(Template)]
#[template(path = "admin/sitebuild/terms.html")]
struct TermsPage {
    shell: Shell,
    add_href: String,
    settings_href: String,
    title: String,
    base: String,
    back: String,
    meta: String,
    rows: Vec<TermRow>,
    adding: bool,
    /// Drag to reorder (sort.js): the arrange API, off while a term is open or being added.
    sortable: bool,
    sort_api: String,
    moved: String,
    add_parents: Vec<Choice>,
    new_name: String,
    errors: Errors,
    saved: bool,
}

#[derive(Default)]
struct TermsView {
    edit: Option<Uuid>,
    add: bool,
    new_name: String,
    edit_name: Option<String>,
    errors: Errors,
    saved: bool,
    /// A term whose place just changed: say where it is now.
    moved: Option<Uuid>,
}

async fn terms(
    State(s): State<AppState>,
    ed: Editor,
    Path(name): Path<String>,
    crate::admin::structure::Query(q): crate::admin::structure::Query,
) -> PageResult {
    let view = TermsView {
        edit: Uuid::parse_str(q.get("edit")).ok(),
        add: q.has("add"),
        saved: q.has("saved"),
        moved: Uuid::parse_str(q.get("moved")).ok(),
        ..TermsView::default()
    };
    let mut c = s.db.acquire().await?;
    terms_page(&mut c, &ed, &name, view, StatusCode::OK).await
}

/// Parent choices for a term: top level, then every term that isn't it or under it.
fn parent_choices(all: &[svc::TreeTerm], me: Option<Uuid>, current: Option<Uuid>) -> Vec<Choice> {
    let mut out = vec![Choice::new("", "Top level", "", current.is_none())];
    let mut skip_depth: Option<usize> = None;
    for t in all {
        if let Some(d) = skip_depth {
            if t.depth > d {
                continue;
            }
            skip_depth = None;
        }
        if Some(t.term.id) == me {
            skip_depth = Some(t.depth);
            continue;
        }
        let label = format!("{}{}", "– ".repeat(t.depth), t.term.name);
        out.push(Choice::new(
            &t.term.id.to_string(),
            &label,
            "",
            current == Some(t.term.id),
        ));
    }
    out
}

async fn terms_page(
    c: &mut sqlx::PgConnection,
    ed: &Editor,
    name: &str,
    view: TermsView,
    status: StatusCode,
) -> PageResult {
    let site = crate::theme::site_id(c).await?;
    let v = svc::get(c, site, name).await?;
    let all = svc::tree(c, v.id).await?;
    let used = svc::list(c, site)
        .await?
        .into_iter()
        .find(|x| x.vocabulary.machine_name == name)
        .map(|x| x.used_by)
        .unwrap_or_default();
    let (shell, _) = shell(
        c,
        ed,
        "Taxonomies",
        vec![
            link(&page_href("Taxonomies"), "Taxonomies"),
            Crumb::here(v.label.clone()),
        ],
    )
    .await?;
    let base = href(name);
    let rows = all
        .iter()
        .map(|t| {
            let editing = view.edit == Some(t.term.id);
            let siblings = all
                .iter()
                .filter(|x| x.term.parent_id == t.term.parent_id)
                .count();
            let pos = all
                .iter()
                .filter(|x| x.term.parent_id == t.term.parent_id)
                .position(|x| x.term.id == t.term.id)
                .map_or(1, |p| p + 1);
            TermRow {
                id: t.term.id.to_string(),
                name: if editing {
                    view.edit_name
                        .clone()
                        .unwrap_or_else(|| t.term.name.clone())
                } else {
                    t.term.name.clone()
                },
                depth: t.depth,
                indent: t.depth.min(4),
                items: count(t.term.items, "item", "items"),
                edit_href: format!("{base}?edit={}#t-{}", t.term.id, t.term.id),
                editing,
                parents: if editing {
                    parent_choices(&all, Some(t.term.id), t.term.parent_id)
                } else {
                    Vec::new()
                },
                // Under a new parent it goes at the end; the positions are for its current
                // siblings.
                positions: if editing {
                    positions(siblings, pos)
                } else {
                    Vec::new()
                },
                delete_href: format!("{base}/terms/{}/delete", t.term.id),
            }
        })
        .collect();
    let meta = format!(
        "{}, used by {}.",
        crate::admin::content::fmt::count(all.len() as i64, "term", "terms"),
        if used.is_empty() {
            "no content type yet".to_owned()
        } else {
            used.join(", ")
        }
    );
    html(
        status,
        crate::timing::render(&TermsPage {
            shell,
            add_href: format!("{base}?add=1#new-term"),
            settings_href: format!("{base}/settings"),
            title: v.label,
            back: page_href("Taxonomies"),
            meta,
            sortable: !view.add && view.edit.is_none(),
            sort_api: format!("/api/v1/vocabularies/{name}/term-order"),
            moved: view.moved.map_or(String::new(), |id| {
                let rows: Vec<(Uuid, Option<Uuid>, &str)> = all
                    .iter()
                    .map(|t| (t.term.id, t.term.parent_id, t.term.name.as_str()))
                    .collect();
                super::moved_words(&rows, id)
            }),
            rows,
            adding: view.add,
            add_parents: parent_choices(&all, None, None),
            new_name: view.new_name,
            errors: view.errors,
            saved: view.saved,
            base,
        }),
    )
}

async fn add_term(
    State(s): State<AppState>,
    ed: Editor,
    Path(name): Path<String>,
    f: Form,
) -> PageResult {
    let input = TermInput {
        name: f.get("new-name").trim().to_owned(),
        parent_id: Uuid::parse_str(f.get("new-parent")).ok(),
    };
    let mut tx = s.db.begin().await?;
    let site = crate::theme::site_id(&mut tx).await?;
    match svc::add_term(&mut tx, site, &ed.actor, &name, input.clone()).await {
        Ok((t, purge)) => {
            tx.commit().await?;
            purge.send();
            Ok(see_other(&format!("{}?saved=1#t-{}", href(&name), t.id)))
        }
        Err(p) => {
            drop(tx);
            let errors = fixable(p)?;
            let mut c = s.db.acquire().await?;
            terms_page(
                &mut c,
                &ed,
                &name,
                TermsView {
                    add: true,
                    new_name: input.name,
                    errors,
                    ..TermsView::default()
                },
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await
        }
    }
}

async fn save_term(
    State(s): State<AppState>,
    ed: Editor,
    Path((name, id)): Path<(String, Uuid)>,
    f: Form,
) -> PageResult {
    let new_name = f.get("name").trim().to_owned();
    let parent = Uuid::parse_str(f.get("parent")).ok();
    let position: Option<usize> = f.get("position").parse().ok();
    let mut moved = false;
    let mut tx = s.db.begin().await?;
    let site = crate::theme::site_id(&mut tx).await?;
    let result = async {
        let v = svc::get(&mut tx, site, &name).await?;
        let tree = svc::tree(&mut tx, v.id).await?;
        let current = tree
            .iter()
            .find(|t| t.term.id == id)
            .ok_or_else(|| Problem::not_found("Term"))?
            .clone();
        let was = tree
            .iter()
            .filter(|t| t.term.parent_id == current.term.parent_id)
            .position(|t| t.term.id == id)
            .map(|p| p + 1);
        moved = (f.has("parent") && parent != current.term.parent_id)
            || (position.is_some() && parent == current.term.parent_id && position != was);
        let mut placements = Vec::new();
        if f.has("parent") {
            let pos = if parent == current.term.parent_id {
                position.unwrap_or(usize::MAX / 2)
            } else {
                usize::MAX / 2 // a new parent: at the end of its terms
            };
            placements.push(Placement {
                id,
                parent_id: parent,
                position: pos,
            });
        }
        svc::arrange_terms(
            &mut tx,
            site,
            &ed.actor,
            &name,
            &placements,
            &[(id, new_name.clone())],
        )
        .await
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
            Ok(see_other(&format!("{}?saved=1{and}#t-{id}", href(&name))))
        }
        Err(p) => {
            drop(tx);
            let errors = fixable(p)?;
            let mut c = s.db.acquire().await?;
            terms_page(
                &mut c,
                &ed,
                &name,
                TermsView {
                    edit: Some(id),
                    edit_name: Some(new_name),
                    errors,
                    ..TermsView::default()
                },
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await
        }
    }
}

async fn confirm_delete_term(
    State(s): State<AppState>,
    ed: Editor,
    Path((name, id)): Path<(String, Uuid)>,
) -> PageResult {
    let mut c = s.db.acquire().await?;
    let site = crate::theme::site_id(&mut c).await?;
    let v = svc::get(&mut c, site, &name).await?;
    let all = svc::tree(&mut c, v.id).await?;
    let t = all
        .iter()
        .find(|t| t.term.id == id)
        .ok_or_else(|| Problem::not_found("Term"))?;
    let children = all.iter().filter(|x| x.term.parent_id == Some(id)).count() as i64;
    let mut body = format!(
        "{} it; their pages stop showing it.",
        count(t.term.items, "live item uses", "live items use")
    );
    if children > 0 {
        body.push_str(&format!(
            " The {} under it move up a level.",
            count(children, "term", "terms")
        ));
    }
    let (shell, _) = shell(
        &mut c,
        &ed,
        "Taxonomies",
        vec![
            link(&page_href("Taxonomies"), "Taxonomies"),
            link(&href(&name), &v.label),
            Crumb::here("Delete term"),
        ],
    )
    .await?;
    html(
        StatusCode::OK,
        crate::timing::render(&ConfirmPage {
            shell,
            title: format!("Delete {}?", t.term.name),
            body,
            action: format!("{}/terms/{id}/delete", href(&name)),
            confirm: "Delete term".into(),
            cancel: format!("{}?edit={id}#t-{id}", href(&name)),
        }),
    )
}

async fn delete_term(
    State(s): State<AppState>,
    ed: Editor,
    Path((name, id)): Path<(String, Uuid)>,
) -> PageResult {
    let mut tx = s.db.begin().await?;
    let site = crate::theme::site_id(&mut tx).await?;
    let purge = svc::delete_term(&mut tx, site, &ed.actor, id).await?;
    tx.commit().await?;
    purge.send();
    Ok(see_other(&format!("{}?saved=1", href(&name))))
}
