//! S01 (content types) and S02 (one content type: fields, sections it allows and starts with,
//! its address pattern), the icon picker over S02, and the X04 confirm for deleting a type.

use super::dialog::{Confirm, Dialog, Icons};
use super::fields::Of;
use super::form::{Form, Query};
use super::icons;
use super::kinds;
use super::{
    BASE, Editor, Errors, PAGE, PageResult, count, fixable, html, icon_or_default, page_get, post,
    see_other, shell, thousands,
};
use crate::AppState;
use crate::content::Problem;
use crate::content::path;
use crate::content::schema::{ContentType, DefaultSection, FieldDef, FieldKind};
use crate::content::types as svc;
use crate::content::workflows;
use crate::manifest::{Route, Routes};
use askama::Template;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::post as post_route;
use baseline_ui::{Choice, Crumb, Shell};
use sqlx::PgConnection;
use std::collections::HashMap;
use uuid::Uuid;

const LIST: &[&str] = &[
    "crates/baseline/templates/admin/structure/types.html",
    "crates/baseline-ui/templates/kit/layout.html",
    "crates/baseline-ui/templates/kit/ui.html",
];
const ONE: &[&str] = &[
    "crates/baseline/templates/admin/structure/type.html",
    "crates/baseline/templates/admin/structure/_fields.html",
    "crates/baseline/templates/admin/structure/_dialog.html",
    "crates/baseline-ui/templates/kit/layout.html",
    "crates/baseline-ui/templates/kit/ui.html",
];

pub fn routes(r: Routes) -> Routes {
    let page = &[("name", "page")][..];
    r.add(
        Route {
            path: "/admin/structure",
            templates: LIST,
            ..PAGE
        },
        page_get(list),
    )
    .add(
        Route {
            path: "/admin/structure/content-types/new",
            templates: ONE,
            ..PAGE
        },
        page_get(new),
    )
    .add(
        post("/admin/structure/content-types", "label=Notice"),
        post_route(create),
    )
    .add(
        Route {
            path: "/admin/structure/content-types/{name}",
            params: page,
            templates: ONE,
            ..PAGE
        },
        page_get(edit),
    )
    .add(
        Route {
            params: page,
            ..post("/admin/structure/content-types/{name}", "label=Page")
        },
        post_route(save),
    )
    .add(
        Route {
            path: "/admin/structure/content-types/{name}/icon",
            params: page,
            query: "q=file",
            templates: ONE,
            ..PAGE
        },
        page_get(icon_page),
    )
    .add(
        Route {
            params: page,
            ..post("/admin/structure/content-types/{name}/icon", "icon=file")
        },
        post_route(save_icon),
    )
    .add(
        Route {
            path: "/admin/structure/content-types/{name}/delete",
            params: page,
            templates: ONE,
            ..PAGE
        },
        page_get(confirm_delete),
    )
    .add(
        Route {
            params: page,
            ..post("/admin/structure/content-types/{name}/delete", "")
        },
        post_route(delete),
    )
}

fn href(name: &str) -> String {
    format!("{BASE}/content-types/{name}")
}

// --- S01 ------------------------------------------------------------------------------------

pub struct TypeRow {
    pub href: String,
    pub label: String,
    pub description: String,
    pub icon: String,
    pub fields: String,
    pub sections: String,
    pub items: String,
    pub meta: String,
}

#[derive(Template)]
#[template(path = "admin/structure/types.html")]
struct ListPage {
    shell: Shell,
    rows: Vec<TypeRow>,
    total: String,
}

async fn list(State(s): State<AppState>, ed: Editor) -> PageResult {
    let mut c = s.db.acquire().await?;
    let (shell, site) = shell(&mut c, &ed.name, &ed.actor, "Content types", Vec::new()).await?;
    // Items come from the maintained counters (migration 0320), never a COUNT over content.
    let rows: Vec<(String, String, String, String, i32, i64, i64)> = crate::timing::db(
        sqlx::query_as(
            "SELECT c.machine_name, c.label, c.description, c.icon,
                    jsonb_array_length(c.fields),
                    (SELECT count(*) FROM section_type s
                      WHERE s.allowed_everywhere
                         OR EXISTS (SELECT 1 FROM content_type_section_type j
                                     WHERE j.site_id = c.site_id AND j.content_type = c.machine_name
                                       AND j.section_type = s.machine_name)),
                    coalesce((SELECT n FROM structure_usage u
                               WHERE u.site_id = $1 AND u.key = 'type:' || c.machine_name), 0)
               FROM content_type c WHERE c.site_id = $1 AND NOT EXISTS (SELECT 1 FROM extension x WHERE x.site_id = c.site_id AND x.name = c.extension AND x.removed_at IS NOT NULL)
              ORDER BY c.label",
        )
        .bind(site)
        .fetch_all(&mut *c),
    )
    .await?;
    let total = count(rows.len() as i64, "content type", "content types");
    let rows = rows
        .into_iter()
        .map(|(m, label, description, icon, f, sec, items)| TypeRow {
            href: href(&m),
            label,
            description,
            icon: icon_or_default(&icon, "file-text"),
            fields: thousands(f.into()),
            sections: thousands(sec),
            items: thousands(items),
            meta: format!(
                "{} · {} · {}",
                count(f.into(), "field", "fields"),
                count(sec, "section type", "section types"),
                count(items, "item", "items")
            ),
        })
        .collect();
    let page = ListPage { shell, rows, total };
    html(StatusCode::OK, crate::timing::render(&page))
}

// --- S02 ------------------------------------------------------------------------------------

/// A field row on S02 and S06.
pub struct FieldRow {
    pub name: String,
    pub label: String,
    pub kind: &'static str,
    pub rules: String,
    pub href: String,
    pub positions: Vec<Choice>,
}

pub fn field_rows(
    of: Of,
    owner: &str,
    fields: &[FieldDef],
    types: &HashMap<String, String>,
) -> Vec<FieldRow> {
    let n = fields.len();
    fields
        .iter()
        .enumerate()
        .map(|(i, f)| FieldRow {
            name: f.name.clone(),
            label: f.label.clone(),
            kind: kinds::info_of(&f.kind).label,
            rules: kinds::rules(f, types),
            href: format!("{}/fields/{}", of.href(owner), f.name),
            positions: positions(n, i),
        })
        .collect()
}

pub fn positions(n: usize, at: usize) -> Vec<Choice> {
    (1..=n)
        .map(|p| Choice::new(&p.to_string(), &format!("{p} of {n}"), "", p == at + 1))
        .collect()
}

/// Reorders `items` by the 1-based positions chosen for them: the rows whose position changed
/// are lifted out and put back at their new places, so "move Fee to 1" puts it first and
/// "move Title to 3" puts it third.
pub fn reorder<T>(items: Vec<T>, chosen: &[Option<usize>]) -> Vec<T> {
    let mut stayed = Vec::with_capacity(items.len());
    let mut moved = Vec::new();
    for (i, t) in items.into_iter().enumerate() {
        match chosen.get(i).copied().flatten() {
            Some(p) if p != i + 1 => moved.push((p, i, t)),
            _ => stayed.push(t),
        }
    }
    moved.sort_by_key(|(p, i, _)| (*p, *i));
    for (p, _, t) in moved {
        let at = (p - 1).min(stayed.len());
        stayed.insert(at, t);
    }
    stayed
}

pub struct SectionCheck {
    pub id: String,
    pub machine: String,
    pub label: String,
    pub checked: bool,
    pub everywhere: bool,
}

pub struct DefaultRow {
    pub index: usize,
    pub machine: String,
    pub label: String,
    pub icon: String,
    pub hint: String,
    pub positions: Vec<Choice>,
}

pub struct AddOption {
    pub machine: String,
    pub label: String,
    pub icon: String,
    pub description: String,
}

#[derive(Template)]
#[template(path = "admin/structure/type.html")]
struct TypePage {
    shell: Shell,
    is_new: bool,
    title: String,
    title_icon: String,
    action: String,
    machine_name: String,
    label_value: String,
    description: String,
    icon: String,
    fields: Vec<FieldRow>,
    sections: Vec<SectionCheck>,
    defaults: Vec<DefaultRow>,
    add_options: Vec<AddOption>,
    url_pattern: String,
    pattern_example: String,
    noun: String,
    plural: String,
    has_everywhere: bool,
    errors: Errors,
    saved: bool,
    delete_href: String,
    dialog: Option<Dialog>,
    /// The workflows to choose from (S17), the type's selected.
    workflows: Vec<Choice>,
    /// The chosen workflow's states: "Draft, In review, Published".
    workflow_states: String,
}

impl TypePage {
    fn err(&self, key: &str) -> String {
        self.errors.get(key)
    }
}

struct SectionInfo {
    label: String,
    icon: String,
    description: String,
    everywhere: bool,
}

async fn section_info(c: &mut PgConnection) -> Result<Vec<(String, SectionInfo)>, Problem> {
    let rows: Vec<(String, String, String, String, bool)> = crate::timing::db(
        sqlx::query_as(
            "SELECT machine_name, label, icon, description, allowed_everywhere
               FROM section_type ORDER BY label",
        )
        .fetch_all(&mut *c),
    )
    .await?;
    Ok(rows
        .into_iter()
        .map(|(m, label, icon, description, everywhere)| {
            (
                m,
                SectionInfo {
                    label,
                    icon: icon_or_default(&icon, "layers"),
                    description,
                    everywhere,
                },
            )
        })
        .collect())
}

async fn type_labels(c: &mut PgConnection) -> Result<HashMap<String, String>, Problem> {
    let rows: Vec<(String, String)> = crate::timing::db(
        sqlx::query_as("SELECT machine_name, label FROM content_type WHERE site_id IS NOT DISTINCT FROM COALESCE($1::uuid, site_only())")
            .bind(crate::sites::current())
            .fetch_all(&mut *c),
    )
    .await?;
    Ok(rows.into_iter().collect())
}

fn example(pattern: &str, ty: &ContentType) -> String {
    let p = if pattern.is_empty() {
        "/{title}"
    } else {
        pattern
    };
    if path::check_pattern(p).is_err() {
        return String::new();
    }
    let title = match ty.machine_name.as_str() {
        "news" => "Winter parking ban begins December 15",
        _ => "Apply for a building permit",
    };
    let raw = path::expand(
        p,
        title,
        &ty.machine_name,
        uuid::Uuid::nil(),
        chrono::Utc::now(),
    );
    path::normalise(&raw).unwrap_or(raw)
}

#[allow(clippy::too_many_arguments)]
async fn render(
    c: &mut PgConnection,
    ed: &Editor,
    ty: &ContentType,
    is_new: bool,
    errors: Errors,
    saved: bool,
    dialog: Option<Dialog>,
    status: StatusCode,
    workflow: Option<Uuid>,
) -> PageResult {
    let here = if is_new {
        "New content type".to_owned()
    } else {
        ty.label.clone()
    };
    let (shell, _) = shell(
        c,
        &ed.name,
        &ed.actor,
        "Content types",
        vec![
            Crumb::link("Content types", baseline_ui::Section::Structure.href()),
            Crumb::here(here.clone()),
        ],
    )
    .await?;
    let sections = section_info(c).await?;
    let labels = type_labels(c).await?;
    let fields = field_rows(Of::Type, &ty.machine_name, &ty.fields, &labels);
    let checks = sections
        .iter()
        .map(|(m, s)| SectionCheck {
            id: format!("allow-{m}"),
            machine: m.clone(),
            label: s.label.clone(),
            checked: s.everywhere || ty.allowed_section_types.contains(m),
            everywhere: s.everywhere,
        })
        .collect();
    let by_name: HashMap<&str, &SectionInfo> =
        sections.iter().map(|(m, s)| (m.as_str(), s)).collect();
    let n = ty.default_sections.len();
    let defaults = ty
        .default_sections
        .iter()
        .enumerate()
        .map(|(i, d)| {
            let info = by_name.get(d.section_type.as_str());
            DefaultRow {
                index: i,
                machine: d.section_type.clone(),
                label: info.map_or(d.section_type.clone(), |s| s.label.clone()),
                icon: info.map_or("layers".into(), |s| s.icon.clone()),
                hint: d.hint.clone(),
                positions: positions(n, i),
            }
        })
        .collect();
    let add_options = sections
        .iter()
        .filter(|(m, s)| s.everywhere || ty.allowed_section_types.contains(m))
        .map(|(m, s)| AddOption {
            machine: m.clone(),
            label: s.label.clone(),
            icon: s.icon.clone(),
            description: s.description.clone(),
        })
        .collect();
    let pattern = ty.url_pattern.clone().unwrap_or_default();
    // One query: every workflow, its states in order, and the one this type uses.
    let rows: Vec<(Uuid, String, String, bool)> = crate::timing::db(
        sqlx::query_as(
            "SELECT w.id, w.name,
                    coalesce((SELECT string_agg(s.name, ', ' ORDER BY s.position)
                                FROM workflow_state s WHERE s.workflow_id = w.id), ''),
                    w.id = coalesce($1, (SELECT workflow_id FROM content_type
                                          WHERE machine_name = $2 AND site_id = w.site_id),
                                    (SELECT id FROM workflow b WHERE b.built_in AND b.site_id = w.site_id))
               FROM workflow w
              WHERE w.site_id IS NOT DISTINCT FROM COALESCE($3::uuid, site_only())
              ORDER BY w.built_in DESC, lower(w.name), w.id",
        )
        .bind(workflow)
        .bind(if is_new { "" } else { ty.machine_name.as_str() })
        .bind(crate::sites::current())
        .fetch_all(&mut *c),
    )
    .await?;
    let workflow_states = rows
        .iter()
        .find(|r| r.3)
        .map(|r| r.2.clone())
        .unwrap_or_default();
    let workflow_choices = rows
        .iter()
        .map(|(id, name, _, chosen)| Choice::new(&id.to_string(), name, "", *chosen))
        .collect();
    let page = TypePage {
        shell,
        is_new,
        title: here,
        title_icon: icon_or_default(&ty.icon, "file-text"),
        action: if is_new {
            format!("{BASE}/content-types")
        } else {
            href(&ty.machine_name)
        },
        machine_name: ty.machine_name.clone(),
        label_value: ty.label.clone(),
        description: ty.description.clone(),
        icon: ty.icon.clone(),
        fields,
        sections: checks,
        defaults,
        add_options,
        pattern_example: example(&pattern, ty),
        url_pattern: pattern,
        noun: if ty.label.is_empty() {
            "item".into()
        } else {
            ty.label.clone()
        },
        plural: plural(&ty.label),
        has_everywhere: sections.iter().any(|(_, s)| s.everywhere),
        errors,
        saved,
        delete_href: format!("{}/delete", href(&ty.machine_name)),
        dialog,
        workflows: workflow_choices,
        workflow_states,
    };
    html(status, crate::timing::render(&page))
}

/// S02 as stored, with an optional dialog over it (S03, the icon picker, X04).
pub async fn page(
    c: &mut PgConnection,
    ed: &Editor,
    name: &str,
    dialog: Option<Dialog>,
) -> PageResult {
    let ty = svc::content_type(c, name)
        .await?
        .ok_or_else(|| Problem::not_found("Content type"))?;
    render(
        c,
        ed,
        &ty,
        false,
        Errors::default(),
        false,
        dialog,
        StatusCode::OK,
        None,
    )
    .await
}

/// "Service" → "Services"; "News" stays; empty → "items".
fn plural(label: &str) -> String {
    match label {
        "" => "items".into(),
        l if l.ends_with('s') => l.into(),
        l if l.ends_with('y') && !l.ends_with("ey") => format!("{}ies", &l[..l.len() - 1]),
        l => format!("{l}s"),
    }
}

fn blank() -> ContentType {
    ContentType {
        machine_name: String::new(),
        label: String::new(),
        description: String::new(),
        icon: "file-text".into(),
        fields: vec![FieldDef {
            name: "title".into(),
            label: "Title".into(),
            kind: FieldKind::Text {
                min_length: None,
                max_length: Some(80),
            },
            required: true,
            help: String::new(),
            default: None,
            cardinality: 1,
            group: None,
        }],
        default_sections: Vec::new(),
        allowed_section_types: Vec::new(),
        url_pattern: None,
    }
}

async fn new(State(s): State<AppState>, ed: Editor) -> PageResult {
    let mut c = s.db.acquire().await?;
    render(
        &mut c,
        &ed,
        &blank(),
        true,
        Errors::default(),
        false,
        None,
        StatusCode::OK,
        None,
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
    let ty = svc::content_type(&mut c, &name)
        .await?
        .ok_or_else(|| Problem::not_found("Content type"))?;
    let saved = q.has("saved");
    render(
        &mut c,
        &ed,
        &ty,
        false,
        Errors::default(),
        saved,
        None,
        StatusCode::OK,
        None,
    )
    .await
}

fn pos(v: &str) -> Option<usize> {
    v.parse().ok().filter(|p| *p > 0)
}

/// Applies the S02 form to `ty`.
fn apply(ty: &mut ContentType, form: &Form, everywhere: &[String]) {
    ty.label = form.get("label").trim().to_owned();
    ty.description = form.get("description").trim().to_owned();
    if let Some(i) = form.opt("icon") {
        ty.icon = i.trim().to_owned();
    }
    let pattern = form.get("url_pattern").trim();
    ty.url_pattern = (!pattern.is_empty()).then(|| pattern.to_owned());
    if form.has("sections_shown") {
        ty.allowed_section_types = form
            .all("allowed")
            .into_iter()
            .map(str::to_owned)
            .filter(|s| !everywhere.contains(s))
            .collect();
    } else {
        ty.allowed_section_types.retain(|s| !everywhere.contains(s));
    }
    let chosen: Vec<Option<usize>> = ty
        .fields
        .iter()
        .map(|f| pos(form.get(&format!("pos.{}", f.name))))
        .collect();
    ty.fields = reorder(std::mem::take(&mut ty.fields), &chosen);

    let types = form.all("default_type");
    let hints = form.all("default_hint");
    let dpos = form.all("default_pos");
    if form.has("defaults_shown") {
        let mut defaults: Vec<DefaultSection> = types
            .iter()
            .enumerate()
            .map(|(i, t)| DefaultSection {
                section_type: (*t).to_owned(),
                hint: hints.get(i).map_or("", |h| h.trim()).to_owned(),
            })
            .collect();
        if let Some(r) = form
            .opt("remove_default")
            .and_then(|v| v.parse::<usize>().ok())
            && r < defaults.len()
        {
            defaults.remove(r);
        } else {
            let chosen: Vec<Option<usize>> = (0..defaults.len())
                .map(|i| dpos.get(i).and_then(|p| pos(p)))
                .collect();
            defaults = reorder(defaults, &chosen);
        }
        ty.default_sections = defaults;
    }
    if let Some(add) = form.opt("add_default").filter(|a| !a.is_empty()) {
        ty.default_sections.push(DefaultSection {
            section_type: add.to_owned(),
            hint: String::new(),
        });
    }
}

/// The workflow chosen on the form, if any.
fn chosen_workflow(form: &Form) -> Option<Uuid> {
    Uuid::parse_str(form.get("workflow")).ok()
}

async fn everywhere(c: &mut PgConnection) -> Result<Vec<String>, Problem> {
    Ok(crate::timing::db(
        sqlx::query_scalar("SELECT machine_name FROM section_type WHERE allowed_everywhere")
            .fetch_all(&mut *c),
    )
    .await?)
}

/// Where a save goes next: the button pressed decides.
fn next(form: &Form, name: &str) -> String {
    let base = href(name);
    match form.get("then") {
        "add_field" => format!("{base}/add-field"),
        "icon" => format!("{base}/icon"),
        _ if form.has("add_default") || form.has("remove_default") => {
            format!("{base}#starts-with")
        }
        _ => format!("{base}?saved=1"),
    }
}

/// Saves the type, then the workflow it uses (when the form chose one).
async fn save_with_workflow(
    tx: &mut PgConnection,
    ed: &Editor,
    ty: ContentType,
    replace: bool,
    workflow: Option<Uuid>,
) -> Result<(ContentType, crate::content::render::Purge), Problem> {
    let (t, purge) = svc::save_content_type(&mut *tx, ed.id, ty, replace).await?;
    if let Some(w) = workflow {
        workflows::set_type_workflow(&mut *tx, &ed.actor, &t.machine_name, w).await?;
    }
    Ok((t, purge))
}

async fn create(State(s): State<AppState>, ed: Editor, form: Form) -> PageResult {
    let mut tx = s.db.begin().await?;
    let all = everywhere(&mut tx).await?;
    let mut ty = blank();
    apply(&mut ty, &form, &all);
    ty.machine_name = match form.get("machine_name").trim() {
        "" => kinds::machine(&ty.label),
        m => m.to_owned(),
    };
    if ty.machine_name == "new" {
        ty.machine_name = "new_type".into();
    }
    match save_with_workflow(&mut tx, &ed, ty.clone(), false, chosen_workflow(&form)).await {
        Ok((t, purge)) => {
            tx.commit().await?;
            purge.send();
            Ok(see_other(&next(&form, &t.machine_name)))
        }
        Err(p) if fixable(&p) => {
            drop(tx);
            let mut c = s.db.acquire().await?;
            let errors = Errors::from_problem(&p);
            render(
                &mut c,
                &ed,
                &ty,
                true,
                errors,
                false,
                None,
                StatusCode::UNPROCESSABLE_ENTITY,
                chosen_workflow(&form),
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
    let mut tx = s.db.begin().await?;
    let mut ty = svc::content_type(&mut tx, &name)
        .await?
        .ok_or_else(|| Problem::not_found("Content type"))?;
    let all = everywhere(&mut tx).await?;
    apply(&mut ty, &form, &all);
    match save_with_workflow(&mut tx, &ed, ty.clone(), true, chosen_workflow(&form)).await {
        Ok((_, purge)) => {
            tx.commit().await?;
            purge.send();
            Ok(see_other(&next(&form, &name)))
        }
        Err(p) if fixable(&p) => {
            drop(tx);
            let mut c = s.db.acquire().await?;
            // Show what they chose, with the everywhere ones ticked as always.
            let mut shown = ty;
            shown.allowed_section_types.extend(all);
            let errors = Errors::from_problem(&p);
            render(
                &mut c,
                &ed,
                &shown,
                false,
                errors,
                false,
                None,
                StatusCode::UNPROCESSABLE_ENTITY,
                chosen_workflow(&form),
            )
            .await
        }
        Err(p) => Err(p.into()),
    }
}

// --- Icon picker over S02 --------------------------------------------------------------------

async fn icon_page(
    State(s): State<AppState>,
    ed: Editor,
    Path(name): Path<String>,
    Query(q): Query,
) -> PageResult {
    let mut c = s.db.acquire().await?;
    let ty = svc::content_type(&mut c, &name)
        .await?
        .ok_or_else(|| Problem::not_found("Content type"))?;
    let base = href(&name);
    let selected = match q.get("icon") {
        "" => ty.icon.clone(),
        i => i.to_owned(),
    };
    let dialog = Icons {
        title: format!("Icon for {}", ty.label),
        search_action: format!("{base}/icon"),
        save_action: format!("{base}/icon"),
        q: q.get("q").to_owned(),
        picker: icons::picker(q.get("q"), &selected, q.has("all")),
        cancel: base,
    };
    render(
        &mut c,
        &ed,
        &ty,
        false,
        Errors::default(),
        false,
        Some(Dialog::Icons(dialog)),
        StatusCode::OK,
        None,
    )
    .await
}

async fn save_icon(
    State(s): State<AppState>,
    ed: Editor,
    Path(name): Path<String>,
    form: Form,
) -> PageResult {
    let mut tx = s.db.begin().await?;
    let mut ty = svc::content_type(&mut tx, &name)
        .await?
        .ok_or_else(|| Problem::not_found("Content type"))?;
    let all = everywhere(&mut tx).await?;
    ty.allowed_section_types.retain(|s| !all.contains(s));
    ty.icon = form.get("icon").to_owned();
    let (_, purge) = svc::save_content_type(&mut tx, ed.id, ty, true).await?;
    tx.commit().await?;
    purge.send();
    Ok(see_other(&format!("{}?saved=1", href(&name))))
}

// --- X04: delete a content type ------------------------------------------------------------

async fn confirm_delete(
    State(s): State<AppState>,
    ed: Editor,
    Path(name): Path<String>,
) -> PageResult {
    let mut c = s.db.acquire().await?;
    let ty = svc::content_type(&mut c, &name)
        .await?
        .ok_or_else(|| Problem::not_found("Content type"))?;
    // The live count is the maintained counter; the trash is small and indexed. This site's.
    let site = crate::sites::id(&mut *c).await.map_err(Problem::from)?;
    let n: i64 = crate::timing::db(
        sqlx::query_scalar(
            "SELECT coalesce((SELECT sum(n) FROM structure_usage
                               WHERE site_id = $2 AND key = 'type:' || $1), 0)::bigint
                  + (SELECT count(*) FROM content_item
                      WHERE site_id = $2 AND type = $1 AND trashed_at IS NOT NULL)",
        )
        .bind(&name)
        .bind(site)
        .fetch_one(&mut *c),
    )
    .await?;
    let base = href(&name);
    let dialog = if n > 0 {
        Confirm {
            title: format!("{} cannot be deleted yet", ty.label),
            lead: format!(
                "{} {} of this type, counting the trash. Delete them, or wait for the trash to empty, first.",
                count(n, "item is", "items are"),
                ty.label
            ),
            items: Vec::new(),
            paragraphs: Vec::new(),
            action: String::new(),
            hidden: Vec::new(),
            button: String::new(),
            cancel: base,
            blocked: true,
            links: Vec::new(),
        }
    } else {
        Confirm {
            title: format!("Delete {}?", ty.label),
            lead: format!("No item is a {}. Deleting it removes for good:", ty.label),
            items: vec![
                format!(
                    "Its {}: {}",
                    count(ty.fields.len() as i64, "field", "fields"),
                    ty.fields
                        .iter()
                        .map(|f| f.label.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                format!(
                    "What a new {} starts with, and which sections it allows",
                    ty.label
                ),
                match &ty.url_pattern {
                    Some(p) => format!("Its address pattern, {p}"),
                    None => "Its address settings".into(),
                },
            ],
            paragraphs: vec![format!(
                "Agents lose the content.{0}.create and content.{0}.update tools.",
                ty.machine_name
            )],
            action: format!("{base}/delete"),
            hidden: Vec::new(),
            button: format!("Delete {}", ty.label),
            cancel: base,
            blocked: false,
            links: Vec::new(),
        }
    };
    render(
        &mut c,
        &ed,
        &ty,
        false,
        Errors::default(),
        false,
        Some(Dialog::Confirm(dialog)),
        StatusCode::OK,
        None,
    )
    .await
}

async fn delete(State(s): State<AppState>, ed: Editor, Path(name): Path<String>) -> PageResult {
    let mut tx = s.db.begin().await?;
    let purge = svc::delete_content_type(&mut tx, ed.id, &name).await?;
    tx.commit().await?;
    purge.send();
    Ok(see_other(BASE))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moved_rows_go_first_on_a_tie() {
        let v = reorder(
            vec!["a", "b", "c", "d"],
            &[Some(1), Some(2), Some(3), Some(1)],
        );
        assert_eq!(v, ["d", "a", "b", "c"]);
        let v = reorder(vec!["a", "b", "c"], &[Some(3), Some(2), Some(3)]);
        assert_eq!(v, ["b", "c", "a"]);
        let v = reorder(vec!["a", "b", "c"], &[Some(1), Some(9), Some(3)]);
        assert_eq!(v, ["a", "c", "b"]);
        let v = reorder(vec!["a", "b", "c"], &[Some(3), Some(2), Some(3)]);
        assert_eq!(v, ["b", "c", "a"]);
        let v = reorder(vec!["a", "b"], &[None, None]);
        assert_eq!(v, ["a", "b"]);
    }
}
