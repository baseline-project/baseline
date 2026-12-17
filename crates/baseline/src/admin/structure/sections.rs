//! S05 (every section type and where it is used) and S06 (new or edit section: name, icon,
//! fields, where it can be added), and the X04 confirm for deleting a section type.
//!
//! The S06 icon search is a GET of the whole form (`formmethod="get"`), so what the builder
//! has typed comes back with the results instead of being lost.

use super::dialog::{Confirm, Dialog};
use super::fields::Of;
use super::form::{Form, Query};
use super::icons::{self, Picker};
use super::kinds;
use super::types::{FieldRow, field_rows, reorder};
use super::{
    BASE, Editor, Errors, PAGE, PageResult, count, fixable, html, icon_or_default, page_get, post,
    see_other, shell, thousands,
};
use crate::AppState;
use crate::content::Problem;
use crate::content::schema::SectionType;
use crate::content::types as svc;
use crate::manifest::{Route, Routes};
use askama::Template;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::post as post_route;
use baseline_ui::{Choice, Crumb, Shell};
use sqlx::PgConnection;
use std::collections::HashMap;

const LIST: &[&str] = &[
    "crates/baseline/templates/admin/structure/sections.html",
    "crates/baseline-ui/templates/kit/layout.html",
    "crates/baseline-ui/templates/kit/ui.html",
];
const ONE: &[&str] = &[
    "crates/baseline/templates/admin/structure/section.html",
    "crates/baseline/templates/admin/structure/_fields.html",
    "crates/baseline/templates/admin/structure/_dialog.html",
    "crates/baseline-ui/templates/kit/layout.html",
    "crates/baseline-ui/templates/kit/ui.html",
];

pub fn routes(r: Routes) -> Routes {
    let callout = &[("name", "callout")][..];
    r.add(
        Route {
            path: "/admin/structure/sections",
            templates: LIST,
            ..PAGE
        },
        page_get(list),
    )
    .add(
        Route {
            path: "/admin/structure/sections/new",
            query: "icon_q=bell",
            templates: ONE,
            ..PAGE
        },
        page_get(new),
    )
    .add(
        post("/admin/structure/sections", "label=Notice&icon=bell"),
        post_route(create),
    )
    .add(
        Route {
            path: "/admin/structure/sections/{name}",
            params: callout,
            templates: ONE,
            ..PAGE
        },
        page_get(edit),
    )
    .add(
        Route {
            params: callout,
            ..post("/admin/structure/sections/{name}", "label=Callout")
        },
        post_route(save),
    )
    .add(
        Route {
            path: "/admin/structure/sections/{name}/delete",
            params: callout,
            templates: ONE,
            ..PAGE
        },
        page_get(confirm_delete),
    )
    .add(
        Route {
            params: callout,
            ..post("/admin/structure/sections/{name}/delete", "")
        },
        post_route(delete),
    )
}

fn href(name: &str) -> String {
    format!("{BASE}/sections/{name}")
}

// --- S05 ------------------------------------------------------------------------------------

pub struct SectionRow {
    pub href: String,
    pub label: String,
    pub description: String,
    pub icon: String,
    pub fields: String,
    pub used: String,
    pub origin: &'static str,
    pub meta: String,
}

#[derive(Template)]
#[template(path = "admin/structure/sections.html")]
struct ListPage {
    shell: Shell,
    rows: Vec<SectionRow>,
    total: String,
}

async fn list(State(s): State<AppState>, ed: Editor) -> PageResult {
    let mut c = s.db.acquire().await?;
    let (shell, site) = shell(&mut c, &ed.name, &ed.actor, "Sections", Vec::new()).await?;
    // "Used on pages" is the maintained counter (migration 0320).
    let rows: Vec<(String, String, String, String, i32, bool, i64)> = crate::timing::db(
        sqlx::query_as(
            "SELECT s.machine_name, s.label, s.description, s.icon,
                    jsonb_array_length(s.fields), s.built_in,
                    coalesce((SELECT n FROM structure_usage u
                               WHERE u.site_id = $1 AND u.key = 'section:' || s.machine_name), 0)
               FROM section_type s ORDER BY s.label",
        )
        .bind(site)
        .fetch_all(&mut *c),
    )
    .await?;
    let total = count(rows.len() as i64, "section type", "section types");
    let rows = rows
        .into_iter()
        .map(|(m, label, description, icon, f, built_in, used)| {
            let origin = if built_in { "Built in" } else { "Made here" };
            SectionRow {
                href: href(&m),
                label,
                description,
                icon: icon_or_default(&icon, "layers"),
                fields: thousands(f.into()),
                used: thousands(used),
                origin,
                meta: format!(
                    "{} · used on {} · {origin}",
                    count(f.into(), "field", "fields"),
                    count(used, "page", "pages")
                ),
            }
        })
        .collect();
    html(
        StatusCode::OK,
        crate::timing::render(&ListPage { shell, rows, total }),
    )
}

// --- S06 ------------------------------------------------------------------------------------

#[derive(Template)]
#[template(path = "admin/structure/section.html")]
struct SectionPage {
    shell: Shell,
    is_new: bool,
    title: String,
    action: String,
    machine_name: String,
    label_value: String,
    description: String,
    icon: String,
    icon_q: String,
    picker: Picker,
    fields: Vec<FieldRow>,
    everywhere: bool,
    types: Vec<Choice>,
    errors: Errors,
    saved: bool,
    delete_href: String,
    dialog: Option<Dialog>,
}

impl SectionPage {
    fn err(&self, key: &str) -> String {
        self.errors.get(key)
    }
}

/// How the page draws the icon grid.
#[derive(Default)]
struct IconView {
    q: String,
    all: bool,
}

#[allow(clippy::too_many_arguments)]
async fn render(
    c: &mut PgConnection,
    ed: &Editor,
    st: &SectionType,
    is_new: bool,
    icons_view: IconView,
    errors: Errors,
    saved: bool,
    dialog: Option<Dialog>,
    status: StatusCode,
) -> PageResult {
    let here = if is_new {
        "New section".to_owned()
    } else {
        st.label.clone()
    };
    let (shell, _) = shell(
        c,
        &ed.name,
        &ed.actor,
        "Sections",
        vec![
            Crumb::link(
                "Sections",
                baseline_ui::Section::Structure.page_href("Sections"),
            ),
            Crumb::here(here.clone()),
        ],
    )
    .await?;
    let types: Vec<(String, String)> = crate::timing::db(
        sqlx::query_as("SELECT machine_name, label FROM content_type WHERE site_id IS NOT DISTINCT FROM COALESCE($1::uuid, site_only()) ORDER BY label")
            .bind(crate::sites::current())
            .fetch_all(&mut *c),
    )
    .await?;
    let labels: HashMap<String, String> = types.iter().cloned().collect();
    let page = SectionPage {
        shell,
        is_new,
        title: here,
        action: if is_new {
            format!("{BASE}/sections")
        } else {
            href(&st.machine_name)
        },
        machine_name: st.machine_name.clone(),
        label_value: st.label.clone(),
        description: st.description.clone(),
        icon: icon_or_default(&st.icon, "layers"),
        picker: icons::picker(&icons_view.q, &st.icon, icons_view.all),
        icon_q: icons_view.q,
        fields: field_rows(Of::Section, &st.machine_name, &st.fields, &labels),
        everywhere: st.allowed_everywhere,
        types: types
            .iter()
            .map(|(m, l)| Choice::new(m, l, &format!("on-{m}"), st.allowed_on.contains(m)))
            .collect(),
        errors,
        saved,
        delete_href: format!("{}/delete", href(&st.machine_name)),
        dialog,
    };
    html(status, crate::timing::render(&page))
}

/// S06 as stored, with an optional dialog over it (S03, X04).
pub async fn page(
    c: &mut PgConnection,
    ed: &Editor,
    name: &str,
    dialog: Option<Dialog>,
) -> PageResult {
    let st = load(c, name).await?;
    render(
        c,
        ed,
        &st,
        false,
        IconView::default(),
        Errors::default(),
        false,
        dialog,
        StatusCode::OK,
    )
    .await
}

async fn load(c: &mut PgConnection, name: &str) -> Result<SectionType, Problem> {
    svc::section_types(c)
        .await?
        .remove(name)
        .ok_or_else(|| Problem::not_found("Section type"))
}

fn blank() -> SectionType {
    SectionType {
        machine_name: String::new(),
        label: String::new(),
        description: String::new(),
        icon: "megaphone".into(),
        fields: Vec::new(),
        allowed_everywhere: false,
        allowed_on: Vec::new(),
    }
}

/// Applies the S06 form (a POST, or the GET a search makes) to `st`.
fn apply(st: &mut SectionType, form: &Form) {
    st.label = form.get("label").trim().to_owned();
    st.description = form.get("description").trim().to_owned();
    if let Some(i) = form.opt("icon").filter(|i| !i.is_empty()) {
        st.icon = i.to_owned();
    }
    st.allowed_everywhere = form.has("everywhere");
    st.allowed_on = form
        .all("allowed_on")
        .into_iter()
        .map(str::to_owned)
        .collect();
    let chosen: Vec<Option<usize>> = st
        .fields
        .iter()
        .map(|f| {
            form.get(&format!("pos.{}", f.name))
                .parse()
                .ok()
                .filter(|p| *p > 0)
        })
        .collect();
    st.fields = reorder(std::mem::take(&mut st.fields), &chosen);
}

fn icons_view(q: &Form) -> IconView {
    IconView {
        q: q.get("icon_q").to_owned(),
        all: q.has("all_icons"),
    }
}

async fn new(State(s): State<AppState>, ed: Editor, Query(q): Query) -> PageResult {
    let mut c = s.db.acquire().await?;
    let mut st = blank();
    if q.has("draft") {
        apply(&mut st, &q);
    }
    render(
        &mut c,
        &ed,
        &st,
        true,
        icons_view(&q),
        Errors::default(),
        false,
        None,
        StatusCode::OK,
    )
    .await
}

async fn edit(
    State(s): State<AppState>,
    ed: Editor,
    Path(name): Path<String>,
    Query(q): Query,
) -> PageResult {
    let mut c = s.db.acquire().await?;
    let mut st = load(&mut c, &name).await?;
    if q.has("draft") {
        apply(&mut st, &q);
    }
    let saved = q.has("saved");
    render(
        &mut c,
        &ed,
        &st,
        false,
        icons_view(&q),
        Errors::default(),
        saved,
        None,
        StatusCode::OK,
    )
    .await
}

fn next(form: &Form, name: &str) -> String {
    match form.get("then") {
        "add_field" => format!("{}/add-field", href(name)),
        _ => format!("{}?saved=1", href(name)),
    }
}

async fn create(State(s): State<AppState>, ed: Editor, form: Form) -> PageResult {
    if let Some(r) = super::shared_gate(&s, ed.id).await? {
        return Ok(r);
    }
    let mut st = blank();
    apply(&mut st, &form);
    st.machine_name = match form.get("machine_name").trim() {
        "" => kinds::machine(&st.label),
        m => m.to_owned(),
    };
    if st.machine_name == "new" {
        st.machine_name = "new_section".into();
    }
    let mut tx = s.db.begin().await?;
    match svc::save_section_type(&mut tx, ed.id, st.clone(), false).await {
        Ok((saved, purge)) => {
            tx.commit().await?;
            purge.send();
            Ok(see_other(&next(&form, &saved.machine_name)))
        }
        Err(p) if fixable(&p) => {
            drop(tx);
            let mut c = s.db.acquire().await?;
            let errors = Errors::from_problem(&p);
            render(
                &mut c,
                &ed,
                &st,
                true,
                icons_view(&form),
                errors,
                false,
                None,
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await
        }
        Err(p) => Err(p.into()),
    }
}

async fn save(
    State(s): State<AppState>,
    ed: Editor,
    Path(name): Path<String>,
    form: Form,
) -> PageResult {
    if let Some(r) = super::shared_gate(&s, ed.id).await? {
        return Ok(r);
    }
    let mut tx = s.db.begin().await?;
    let mut st = load(&mut tx, &name).await?;
    apply(&mut st, &form);
    match svc::save_section_type(&mut tx, ed.id, st.clone(), true).await {
        Ok((_, purge)) => {
            tx.commit().await?;
            purge.send();
            Ok(see_other(&next(&form, &name)))
        }
        Err(p) if fixable(&p) => {
            drop(tx);
            let mut c = s.db.acquire().await?;
            let errors = Errors::from_problem(&p);
            render(
                &mut c,
                &ed,
                &st,
                false,
                icons_view(&form),
                errors,
                false,
                None,
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await
        }
        Err(p) => Err(p.into()),
    }
}

// --- X04: delete a section type ------------------------------------------------------------

async fn confirm_delete(
    State(s): State<AppState>,
    ed: Editor,
    Path(name): Path<String>,
) -> PageResult {
    let mut c = s.db.acquire().await?;
    let st = load(&mut c, &name).await?;
    let used = svc::section_type_use(&mut c, &name).await?;
    let base = href(&name);
    let blocked = used.items > 0 || !used.default_in.is_empty();
    let dialog = if blocked {
        let mut items = Vec::new();
        if used.items > 0 {
            items.push(format!("It is on {}", count(used.items, "page", "pages")));
        }
        if !used.default_in.is_empty() {
            items.push(format!("New {} start with it", used.default_in.join(", ")));
        }
        Confirm {
            title: format!("{} cannot be deleted yet", st.label),
            lead: "Deleting it now would leave pages with sections nobody can edit:".into(),
            items,
            paragraphs: vec![
                "Take it off those pages, and out of what new items start with, first.".into(),
            ],
            action: String::new(),
            hidden: Vec::new(),
            button: String::new(),
            cancel: base,
            blocked: true,
            links: Vec::new(),
        }
    } else {
        Confirm {
            title: format!("Delete {}?", st.label),
            lead: format!("No page uses {}. Deleting it removes for good:", st.label),
            items: vec![
                format!(
                    "Its {}{}",
                    count(st.fields.len() as i64, "field", "fields"),
                    if st.fields.is_empty() {
                        String::new()
                    } else {
                        format!(
                            ": {}",
                            st.fields
                                .iter()
                                .map(|f| f.label.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    }
                ),
                "Its place in the Add section menu".into(),
            ],
            paragraphs: vec![format!(
                "Agents lose the section.{}.add tool.",
                st.machine_name
            )],
            action: format!("{base}/delete"),
            hidden: Vec::new(),
            button: format!("Delete {}", st.label),
            cancel: base,
            blocked: false,
            links: Vec::new(),
        }
    };
    render(
        &mut c,
        &ed,
        &st,
        false,
        IconView::default(),
        Errors::default(),
        false,
        Some(Dialog::Confirm(dialog)),
        StatusCode::OK,
    )
    .await
}

async fn delete(State(s): State<AppState>, ed: Editor, Path(name): Path<String>) -> PageResult {
    if let Some(r) = super::shared_gate(&s, ed.id).await? {
        return Ok(r);
    }
    let mut tx = s.db.begin().await?;
    let purge = svc::delete_section_type(&mut tx, ed.id, &name).await?;
    tx.commit().await?;
    purge.send();
    Ok(see_other(&format!("{BASE}/sections")))
}
