//! S17 (workflows) and S18 (one workflow: its states, the moves between them and who may make
//! each), the name dialog for a new workflow, and the X04 confirm for deleting one. Every
//! change goes through `content::workflows`, the same code the JSON API uses.
//!
//! S18 is one form with tables and works without script. Above it, the states are drawn
//! read-only: an SVG on desktop (left to right, with the moves back drawn underneath) and a
//! column of boxes on the phone.

use super::dialog::{Confirm, Dialog, NameDialog};
use super::form::{Form, Query};
use super::types::reorder;
use super::{
    BASE, Editor, Errors, PAGE, PageResult, fixable, html, page_get, post, see_other, shell,
};
use crate::AppState;
use crate::content::Actor;
use crate::content::Problem;
use crate::content::workflow::Status;
use crate::content::workflows::{
    self as svc, BUILT_IN, CreateInput, StateInput, TransitionInput, Workflow, WorkflowInput,
};
use crate::manifest::{Route, Routes};
use askama::Template;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::post as post_route;
use baseline_ui::{Choice, Crumb, Shell};
use sqlx::PgConnection;
use std::collections::HashSet;
use uuid::Uuid;

const LIST: &[&str] = &[
    "crates/baseline/templates/admin/structure/workflows.html",
    "crates/baseline/templates/admin/structure/_dialog.html",
    "crates/baseline-ui/templates/kit/layout.html",
    "crates/baseline-ui/templates/kit/ui.html",
];
const ONE: &[&str] = &[
    "crates/baseline/templates/admin/structure/workflow.html",
    "crates/baseline/templates/admin/structure/_dialog.html",
    "crates/baseline-ui/templates/kit/layout.html",
    "crates/baseline-ui/templates/kit/ui.html",
];

const LIST_HREF: &str = "/admin/structure/workflows";

pub fn routes(r: Routes) -> Routes {
    let one = &[("id", super::workflow_api::SAMPLE)][..];
    r.add(
        Route {
            path: LIST_HREF,
            templates: LIST,
            ..PAGE
        },
        page_get(list),
    )
    .add(post(LIST_HREF, "name=Route+check"), post_route(create))
    .add(
        Route {
            path: "/admin/structure/workflows/{id}",
            params: one,
            templates: ONE,
            ..PAGE
        },
        page_get(edit),
    )
    .add(
        Route {
            params: one,
            ..post("/admin/structure/workflows/{id}", "name=Standard")
        },
        post_route(save),
    )
    .add(
        Route {
            path: "/admin/structure/workflows/{id}/delete",
            params: one,
            templates: ONE,
            ..PAGE
        },
        page_get(confirm_delete),
    )
    .add(
        Route {
            params: one,
            // The sample is the built-in workflow: refused, and the confirm shown again.
            expect_status: 409,
            ..post("/admin/structure/workflows/{id}/delete", "")
        },
        post_route(delete),
    )
}

fn href(id: Uuid) -> String {
    format!("{BASE}/workflows/{id}")
}

/// "Page, Service and Department".
fn and_list(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// One state in a line of states (S17) or a box (S18).
pub struct StateMark {
    pub name: String,
    pub kind: &'static str,
}

fn marks(w: &Workflow) -> Vec<StateMark> {
    w.states
        .iter()
        .map(|s| StateMark {
            name: s.name.clone(),
            kind: s.shape.kind(),
        })
        .collect()
}

// --- S17 ------------------------------------------------------------------------------------

pub struct Row {
    pub href: String,
    pub name: String,
    pub states: Vec<StateMark>,
    pub used_by: String,
}

#[derive(Template)]
#[template(path = "admin/structure/workflows.html")]
struct ListPage {
    shell: Shell,
    rows: Vec<Row>,
    dialog: Option<Dialog>,
}

async fn render_list(
    c: &mut PgConnection,
    ed: &Editor,
    dialog: Option<Dialog>,
    status: StatusCode,
) -> PageResult {
    let (shell, _) = shell(
        c,
        &ed.name,
        &ed.actor,
        "Workflows",
        vec![Crumb::here("Workflows")],
    )
    .await?;
    let all = svc::list(c).await?;
    let rows = all
        .iter()
        .map(|w| Row {
            href: href(w.id),
            name: w.name.clone(),
            states: marks(w),
            used_by: if w.content_types.is_empty() {
                "No content type yet".into()
            } else {
                w.content_types
                    .iter()
                    .map(|t| t.label.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            },
        })
        .collect();
    let page = ListPage {
        shell,
        rows,
        dialog,
    };
    html(status, crate::timing::render(&page))
}

async fn name_dialog(
    c: &mut PgConnection,
    value: &str,
    copy_of: Option<Uuid>,
    error: String,
) -> Result<Dialog, Problem> {
    let all = svc::list(c).await?;
    let from = copy_of
        .or_else(|| all.iter().find(|w| w.built_in).map(|w| w.id))
        .unwrap_or(BUILT_IN);
    Ok(Dialog::Name(NameDialog {
        title: "New workflow".into(),
        action: LIST_HREF.into(),
        value: value.to_owned(),
        error,
        help: "For example, News desk.".into(),
        choices: all
            .iter()
            .map(|w| Choice::new(&w.id.to_string(), &w.name, "", w.id == from))
            .collect(),
        choices_label: "Start from a copy of".into(),
        button: "Create workflow".into(),
        cancel: LIST_HREF.into(),
    }))
}

async fn list(State(s): State<AppState>, ed: Editor, Query(q): Query) -> PageResult {
    let mut c = s.db.acquire().await?;
    let dialog = if q.has("new") {
        Some(name_dialog(&mut c, "", None, String::new()).await?)
    } else {
        None
    };
    render_list(&mut c, &ed, dialog, StatusCode::OK).await
}

async fn create(State(s): State<AppState>, ed: Editor, form: Form) -> PageResult {
    let copy_of = Uuid::parse_str(form.get("copy_of")).ok();
    let input = CreateInput {
        name: form.get("name").to_owned(),
        copy_of,
    };
    let mut tx = s.db.begin().await?;
    match svc::create(&mut tx, &ed.actor, input).await {
        Ok(w) => {
            tx.commit().await?;
            Ok(see_other(&href(w.id)))
        }
        Err(p) if fixable(&p) => {
            drop(tx);
            let mut c = s.db.acquire().await?;
            let e = Errors::from_problem(&p);
            let msg = match e.get("name") {
                m if m.is_empty() => e.summary.clone(),
                m => m,
            };
            let d = name_dialog(&mut c, form.get("name"), copy_of, msg).await?;
            render_list(&mut c, &ed, Some(d), StatusCode::UNPROCESSABLE_ENTITY).await
        }
        Err(p) => Err(p.into()),
    }
}

// --- S18 ------------------------------------------------------------------------------------

/// A role column in "Who can move content".
pub struct RoleCol {
    pub id: Uuid,
    pub name: String,
    permissions: Vec<String>,
}

pub struct Cell {
    pub id: String,
    pub value: String,
    pub label: String,
    pub checked: bool,
}

pub struct StateRow {
    pub index: usize,
    /// Empty for a state not saved yet.
    pub id: String,
    pub name: String,
    pub shapes: Vec<Choice>,
    pub positions: Vec<Choice>,
    pub error: String,
}

pub struct MoveRow {
    pub index: usize,
    pub name: String,
    /// The phone's closed summary: "Publish: Editor, Publisher and 4 more".
    pub summary: String,
    pub from: String,
    pub to: String,
    pub from_name: String,
    pub to_name: String,
    pub cells: Vec<Cell>,
    pub agents: bool,
    pub error: String,
}

/// The diagram: boxes left to right, the moves back drawn under them.
pub struct Diagram {
    pub svg: String,
    pub label: String,
    pub states: Vec<StateMark>,
    pub back: Vec<String>,
}

#[derive(Template)]
#[template(path = "admin/structure/workflow.html")]
struct OnePage {
    shell: Shell,
    title: String,
    action: String,
    used_by: String,
    name_value: String,
    diagram: Diagram,
    states: Vec<StateRow>,
    new_shapes: Vec<Choice>,
    roles: Vec<RoleCol>,
    moves: Vec<MoveRow>,
    state_choices: Vec<Choice>,
    errors: Errors,
    saved: bool,
    delete_href: String,
    built_in: bool,
    dialog: Option<Dialog>,
}

impl OnePage {
    fn err(&self, key: &str) -> String {
        self.errors.get(key)
    }
}

/// A move on the form: (name, from, to, roles, agents).
type MoveDraft = (String, Uuid, Uuid, Option<Vec<Uuid>>, bool);

/// What the form shows: as saved, or as sent when a save was refused.
struct Draft {
    name: String,
    /// (id, name, shape); id `None` for a state not saved yet.
    states: Vec<(Option<Uuid>, String, Status)>,
    /// (name, from, to, roles, agents).
    moves: Vec<MoveDraft>,
}

impl Draft {
    fn of(w: &Workflow) -> Self {
        Draft {
            name: w.name.clone(),
            states: w
                .states
                .iter()
                .map(|s| (Some(s.id), s.name.clone(), s.shape))
                .collect(),
            moves: w
                .transitions
                .iter()
                .map(|t| (t.name.clone(), t.from, t.to, t.roles.clone(), t.agents))
                .collect(),
        }
    }
}

async fn roles(c: &mut PgConnection) -> Result<Vec<RoleCol>, Problem> {
    let rows: Vec<(Uuid, String, Vec<String>)> = crate::timing::db(
        sqlx::query_as("SELECT id, name, permissions FROM role ORDER BY lower(name), id")
            .fetch_all(&mut *c),
    )
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, name, permissions)| RoleCol {
            id,
            name,
            permissions,
        })
        .collect())
}

/// The roles that may make a move whose roles are "anyone with the permission".
fn by_permission(roles: &[RoleCol], from: Status, to: Status) -> Vec<Uuid> {
    let m = svc::Move {
        id: None,
        name: String::new(),
        to: None,
        to_name: String::new(),
        status: to,
        action: crate::content::workflow::action_between(from, to),
        roles: None,
        agents: true,
    };
    let need = svc::move_permission(&m);
    roles
        .iter()
        .filter(|r| Actor::new(r.id, r.permissions.clone()).can(need))
        .map(|r| r.id)
        .collect()
}

fn shape_choices(selected: Status) -> Vec<Choice> {
    Status::ALL
        .into_iter()
        .map(|s| Choice::new(s.as_str(), s.label(), "", s == selected))
        .collect()
}

#[allow(clippy::too_many_arguments)]
async fn render_one(
    c: &mut PgConnection,
    ed: &Editor,
    w: &Workflow,
    draft: Draft,
    errors: Errors,
    saved: bool,
    dialog: Option<Dialog>,
    status: StatusCode,
) -> PageResult {
    let (shell, _) = shell(
        c,
        &ed.name,
        &ed.actor,
        "Workflows",
        vec![
            Crumb::link("Workflows", LIST_HREF),
            Crumb::here(w.name.clone()),
        ],
    )
    .await?;
    let roles = roles(c).await?;
    let types: Vec<&str> = w.content_types.iter().map(|t| t.label.as_str()).collect();
    let n = draft.states.len();
    let states = draft
        .states
        .iter()
        .enumerate()
        .map(|(i, (id, name, shape))| StateRow {
            index: i,
            id: id.map(|u| u.to_string()).unwrap_or_default(),
            name: name.clone(),
            shapes: shape_choices(*shape),
            positions: super::types::positions(n, i),
            error: errors.get(&format!("states[{i}]")),
        })
        .collect();
    let state_name = |id: Uuid| {
        draft
            .states
            .iter()
            .find(|s| s.0 == Some(id))
            .map(|s| (s.1.clone(), s.2))
    };
    let moves = draft
        .moves
        .iter()
        .enumerate()
        .filter_map(|(i, (name, from, to, rs, agents))| {
            let (from_name, fs) = state_name(*from)?;
            let (to_name, ts) = state_name(*to)?;
            let ticked = rs.clone().unwrap_or_else(|| by_permission(&roles, fs, ts));
            let who: Vec<&str> = roles
                .iter()
                .filter(|r| ticked.contains(&r.id))
                .map(|r| r.name.as_str())
                .chain(agents.then_some("Agents"))
                .collect();
            let summary = match who.as_slice() {
                [] => format!("{name}: nobody yet"),
                [a] => format!("{name}: {a}"),
                [a, b] => format!("{name}: {a} and {b}"),
                [a, b, rest @ ..] => format!("{name}: {a}, {b} and {} more", rest.len()),
            };
            Some(MoveRow {
                index: i,
                name: name.clone(),
                summary,
                from: from.to_string(),
                to: to.to_string(),
                from_name,
                to_name,
                cells: roles
                    .iter()
                    .map(|r| Cell {
                        id: format!("m{i}-{}", r.id.simple()),
                        value: r.id.to_string(),
                        label: r.name.clone(),
                        checked: ticked.contains(&r.id),
                    })
                    .collect(),
                agents: *agents,
                error: errors.get(&format!("transitions[{i}]")),
            })
        })
        .collect();
    let mut state_choices = vec![Choice::new("", "Choose a state", "", true)];
    state_choices.extend(
        w.states
            .iter()
            .map(|s| Choice::new(&s.id.to_string(), &s.name, "", false)),
    );
    let page = OnePage {
        shell,
        title: w.name.clone(),
        action: href(w.id),
        used_by: if types.is_empty() {
            "No content type uses it yet. Choose it on a content type.".into()
        } else {
            format!("Used by {}.", and_list(&types))
        },
        name_value: draft.name,
        diagram: diagram(w),
        states,
        new_shapes: shape_choices(Status::Draft),
        roles,
        moves,
        state_choices,
        errors,
        saved,
        delete_href: format!("{}/delete", href(w.id)),
        built_in: w.built_in,
        dialog,
    };
    html(status, crate::timing::render(&page))
}

fn parse_id(id: &str) -> Result<Uuid, Problem> {
    Uuid::parse_str(id).map_err(|_| Problem::not_found("Workflow"))
}

async fn edit(
    State(s): State<AppState>,
    ed: Editor,
    Path(id): Path<String>,
    Query(q): Query,
) -> PageResult {
    let id = parse_id(&id)?;
    let mut c = s.db.acquire().await?;
    let w = svc::get(&mut c, id).await?;
    let d = Draft::of(&w);
    render_one(
        &mut c,
        &ed,
        &w,
        d,
        Errors::default(),
        q.has("saved"),
        None,
        StatusCode::OK,
    )
    .await
}

/// The S18 form as a change, plus what to show if it is refused.
fn read_form(form: &Form, w: &Workflow, roles: &[RoleCol]) -> (WorkflowInput, Draft) {
    let removed: HashSet<&str> = form.all("remove_state").into_iter().collect();
    let ids = form.all("state_id");
    let names = form.all("state_name");
    let shapes = form.all("state_shape");
    let pos = form.all("state_pos");
    let mut rows: Vec<(Option<Uuid>, String, Status)> = Vec::new();
    let mut chosen = Vec::new();
    for (i, name) in names.iter().enumerate() {
        let id = ids.get(i).copied().unwrap_or("");
        if !id.is_empty() && removed.contains(id) {
            continue;
        }
        let shape = shapes
            .get(i)
            .and_then(|s| Status::parse(s))
            .unwrap_or(Status::Draft);
        rows.push((Uuid::parse_str(id).ok(), (*name).to_owned(), shape));
        chosen.push(pos.get(i).and_then(|p| p.parse::<usize>().ok()));
    }
    let mut rows = reorder(rows, &chosen);
    let new_name = form.get("new_state_name").trim();
    if !new_name.is_empty() {
        rows.push((
            None,
            new_name.to_owned(),
            Status::parse(form.get("new_state_shape")).unwrap_or(Status::Draft),
        ));
    }
    let kept: HashSet<Uuid> = rows.iter().filter_map(|r| r.0).collect();
    let shape_of = |id: Uuid| {
        rows.iter()
            .find(|r| r.0 == Some(id))
            .map(|r| r.2)
            .or_else(|| w.state(id).map(|s| s.shape))
    };

    let from = form.all("move_from");
    let to = form.all("move_to");
    let mnames = form.all("move_name");
    let mut moves: Vec<MoveDraft> = Vec::new();
    for (i, (f, t)) in from.iter().zip(to.iter()).enumerate() {
        if form.has(&format!("m{i}_remove")) {
            continue;
        }
        let (Ok(f), Ok(t)) = (Uuid::parse_str(f), Uuid::parse_str(t)) else {
            continue;
        };
        if !kept.contains(&f) || !kept.contains(&t) {
            continue; // a removed state takes its moves with it
        }
        let ticked: Vec<Uuid> = form
            .all(&format!("m{i}_role"))
            .into_iter()
            .filter_map(|r| Uuid::parse_str(r).ok())
            .collect();
        let (fs, ts) = (
            shape_of(f).unwrap_or(Status::Draft),
            shape_of(t).unwrap_or(Status::Draft),
        );
        // Ticked exactly as "anyone with the permission" would be: keep that rule, so a role
        // made later with the permission can make the move too.
        let by_perm: HashSet<Uuid> = by_permission(roles, fs, ts).into_iter().collect();
        let roles_set: HashSet<Uuid> = ticked.iter().copied().collect();
        let roles = if roles_set == by_perm {
            None
        } else {
            Some(ticked)
        };
        moves.push((
            mnames.get(i).copied().unwrap_or("").to_owned(),
            f,
            t,
            roles,
            form.has(&format!("m{i}_agents")),
        ));
    }
    let nf = Uuid::parse_str(form.get("new_move_from")).ok();
    let nt = Uuid::parse_str(form.get("new_move_to")).ok();
    let mut new_move = None;
    if let (Some(f), Some(t)) = (nf, nt) {
        new_move = Some(TransitionInput {
            name: Some(form.get("new_move_name").trim().to_owned()).filter(|n| !n.is_empty()),
            from: f.to_string(),
            to: t.to_string(),
            roles: None,
            agents: Some(true),
        });
    }
    let mut transitions: Vec<TransitionInput> = moves
        .iter()
        .map(|(n, f, t, r, a)| TransitionInput {
            name: Some(n.clone()).filter(|n| !n.trim().is_empty()),
            from: f.to_string(),
            to: t.to_string(),
            roles: r.clone(),
            agents: Some(*a),
        })
        .collect();
    if let Some(m) = new_move {
        if let (Some(f), Some(t)) = (nf, nt) {
            moves.push((
                m.name.clone().unwrap_or_else(|| {
                    let ts = shape_of(t).unwrap_or(Status::Draft);
                    let to_name = rows
                        .iter()
                        .find(|r| r.0 == Some(t))
                        .map_or(String::new(), |r| r.1.clone());
                    svc::default_move_name(shape_of(f).unwrap_or(Status::Draft), ts, &to_name)
                }),
                f,
                t,
                None,
                true,
            ));
        }
        transitions.push(m);
    }
    let input = WorkflowInput {
        name: Some(form.get("name").to_owned()),
        states: Some(
            rows.iter()
                .map(|(id, name, shape)| StateInput {
                    id: *id,
                    name: name.clone(),
                    shape: *shape,
                })
                .collect(),
        ),
        transitions: Some(transitions),
    };
    let draft = Draft {
        name: form.get("name").to_owned(),
        states: rows,
        moves,
    };
    (input, draft)
}

async fn save(
    State(s): State<AppState>,
    ed: Editor,
    Path(id): Path<String>,
    form: Form,
) -> PageResult {
    let id = parse_id(&id)?;
    let mut tx = s.db.begin().await?;
    let w = svc::get(&mut tx, id).await?;
    let roles = roles(&mut tx).await?;
    let (input, draft) = read_form(&form, &w, &roles);
    match svc::update(&mut tx, &ed.actor, id, input).await {
        Ok(_) => {
            tx.commit().await?;
            let to = match form.get("then") {
                "add_move" => format!("{}?saved=1#moves", href(id)),
                "add_state" => format!("{}?saved=1#states", href(id)),
                _ => format!("{}?saved=1", href(id)),
            };
            Ok(see_other(&to))
        }
        Err(p) if fixable(&p) => {
            drop(tx);
            let mut c = s.db.acquire().await?;
            render_one(
                &mut c,
                &ed,
                &w,
                draft,
                Errors::from_problem(&p),
                false,
                None,
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await
        }
        Err(p) => Err(p.into()),
    }
}

// --- X04: delete a workflow -----------------------------------------------------------------

fn delete_dialog(w: &Workflow) -> Dialog {
    let base = href(w.id);
    let types: Vec<&str> = w.content_types.iter().map(|t| t.label.as_str()).collect();
    Dialog::Confirm(if w.built_in {
        Confirm {
            title: format!("{} cannot be deleted", w.name),
            lead: "It is Baseline's own workflow, and new content types use it. You can rename it and change its states and moves.".into(),
            items: Vec::new(),
            paragraphs: Vec::new(),
            action: String::new(),
            hidden: Vec::new(),
            button: String::new(),
            cancel: base,
            blocked: true,
            links: Vec::new(),
        }
    } else if !types.is_empty() {
        Confirm {
            title: format!("{} is in use", w.name),
            lead: format!(
                "{} {} it. Choose another workflow for {} on {} first.",
                and_list(&types),
                if types.len() == 1 { "uses" } else { "use" },
                if types.len() == 1 { "it" } else { "each" },
                if types.len() == 1 {
                    "its content type page"
                } else {
                    "their content type pages"
                }
            ),
            items: Vec::new(),
            paragraphs: Vec::new(),
            action: String::new(),
            hidden: Vec::new(),
            button: String::new(),
            cancel: base,
            blocked: true,
            links: w
                .content_types
                .iter()
                .map(|t| {
                    (
                        t.label.clone(),
                        format!("/admin/structure/content-types/{}#workflow", t.name),
                    )
                })
                .collect(),
        }
    } else {
        Confirm {
            title: format!("Delete {}?", w.name),
            lead: "No content type uses it. Deleting it removes for good:".into(),
            items: vec![
                format!(
                    "Its states: {}",
                    w.states
                        .iter()
                        .map(|s| s.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                format!(
                    "Its {} and who may make each",
                    super::count(w.transitions.len() as i64, "move", "moves")
                ),
            ],
            paragraphs: Vec::new(),
            action: format!("{base}/delete"),
            hidden: Vec::new(),
            button: format!("Delete {}", w.name),
            cancel: base,
            blocked: false,
            links: Vec::new(),
        }
    })
}

async fn confirm_delete(
    State(s): State<AppState>,
    ed: Editor,
    Path(id): Path<String>,
) -> PageResult {
    let id = parse_id(&id)?;
    let mut c = s.db.acquire().await?;
    let w = svc::get(&mut c, id).await?;
    let d = Draft::of(&w);
    let dialog = delete_dialog(&w);
    render_one(
        &mut c,
        &ed,
        &w,
        d,
        Errors::default(),
        false,
        Some(dialog),
        StatusCode::OK,
    )
    .await
}

async fn delete(State(s): State<AppState>, ed: Editor, Path(id): Path<String>) -> PageResult {
    let id = parse_id(&id)?;
    let mut tx = s.db.begin().await?;
    match svc::delete(&mut tx, &ed.actor, id).await {
        Ok(()) => {
            tx.commit().await?;
            Ok(see_other(LIST_HREF))
        }
        Err(p) if p.status == StatusCode::CONFLICT => {
            drop(tx);
            let mut c = s.db.acquire().await?;
            let w = svc::get(&mut c, id).await?;
            let d = Draft::of(&w);
            let dialog = delete_dialog(&w);
            render_one(
                &mut c,
                &ed,
                &w,
                d,
                Errors::default(),
                false,
                Some(dialog),
                StatusCode::CONFLICT,
            )
            .await
        }
        Err(p) => Err(p.into()),
    }
}

// --- The diagram ----------------------------------------------------------------------------

const BOX_H: i32 = 64;
const GAP: i32 = 56;
const MAX_W: i32 = 1320;
const LANE: i32 = 34;

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The status mark for `shape`, centred on (cx, cy), in the kit's colours.
fn svg_mark(shape: Status, cx: i32, cy: i32) -> String {
    match shape {
        Status::Draft => format!(
            r#"<circle cx="{cx}" cy="{cy}" r="6" fill="var(--color-white)" stroke="var(--color-black)" stroke-width="2"/>"#
        ),
        Status::InReview => format!(
            r#"<circle cx="{cx}" cy="{cy}" r="6" fill="var(--color-yellow)" stroke="var(--color-black)" stroke-width="2"/>"#
        ),
        Status::Scheduled => format!(
            r#"<rect x="{}" y="{}" width="11" height="11" fill="var(--color-blue)" transform="rotate(45 {cx} {cy})"/>"#,
            cx - 5,
            cy - 5
        ),
        Status::Published => {
            format!(r#"<circle cx="{cx}" cy="{cy}" r="7" fill="var(--color-green)"/>"#)
        }
        Status::Archived => format!(
            r#"<rect x="{}" y="{}" width="13" height="13" fill="var(--color-grey)"/>"#,
            cx - 6,
            cy - 6
        ),
    }
}

/// Boxes left to right with an arrow between neighbours (the way content moves on), and each
/// move back to an earlier state drawn as a labelled line underneath, one lane each.
fn diagram(w: &Workflow) -> Diagram {
    let n = w.states.len().max(1) as i32;
    let box_w = ((MAX_W - GAP * (n - 1)) / n).clamp(120, 220);
    let x_of = |i: usize| i as i32 * (box_w + GAP);
    let index = |id: Uuid| w.states.iter().position(|s| s.id == id);
    let back: Vec<(usize, usize, &str)> = w
        .transitions
        .iter()
        .filter_map(|t| {
            let (f, to) = (index(t.from)?, index(t.to)?);
            (to < f).then_some((f, to, t.name.as_str()))
        })
        .collect();
    let width = x_of(w.states.len().saturating_sub(1)) + box_w;
    let height = BOX_H + 2 + back.len() as i32 * LANE + if back.is_empty() { 0 } else { 18 };
    let mut svg = String::with_capacity(4096);
    svg.push_str(&format!(
        r#"<svg class="wf-svg" xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="-2 -2 {} {}" aria-hidden="true" focusable="false">"#,
        width + 4,
        height + 4
    ));
    for (i, s) in w.states.iter().enumerate() {
        let x = x_of(i);
        svg.push_str(&format!(
            r#"<rect x="{}" y="1" width="{}" height="{}" fill="var(--color-white)" stroke="var(--color-black)" stroke-width="2"/>"#,
            x + 1,
            box_w - 2,
            BOX_H - 2
        ));
        // Mark and name centred together (the name is measured roughly: 9.5px a character).
        let text_w = (s.name.chars().count() as i32 * 19) / 2;
        let group = 14 + 10 + text_w;
        let left = x + (box_w - group).max(8) / 2;
        svg.push_str(&svg_mark(s.shape, left + 7, BOX_H / 2));
        svg.push_str(&format!(
            r#"<text x="{}" y="{}" class="wf-svg-name">{}</text>"#,
            left + 24,
            BOX_H / 2 + 6,
            esc(&s.name)
        ));
        if i + 1 < w.states.len() {
            let ax = x + box_w + GAP / 2;
            let y = BOX_H / 2;
            svg.push_str(&format!(
                r#"<path d="M{} {y}h22M{} {}l8 8-8 8" fill="none" stroke="var(--color-black)" stroke-width="2.6" stroke-linecap="round" stroke-linejoin="round"/>"#,
                ax - 11,
                ax + 3,
                y - 8
            ));
        }
    }
    for (k, (f, to, name)) in back.iter().enumerate() {
        let x1 = x_of(*f) + box_w / 2;
        let x2 = x_of(*to) + box_w / 2;
        let bottom = BOX_H + 2 + (k as i32 + 1) * LANE - 6;
        svg.push_str(&format!(
            r#"<path d="M{x1} {}V{bottom}H{x2}V{}" fill="none" stroke="var(--color-black)" stroke-width="2"/>"#,
            BOX_H,
            BOX_H + 6
        ));
        svg.push_str(&format!(
            r#"<path d="M{} {}l7-7 7 7" fill="none" stroke="var(--color-black)" stroke-width="2.6" stroke-linecap="round" stroke-linejoin="round"/>"#,
            x2 - 7,
            BOX_H + 10
        ));
        let mid = (x1 + x2) / 2;
        let label_w = (name.chars().count() as i32 * 17) / 2 + 20;
        svg.push_str(&format!(
            r#"<rect x="{}" y="{}" width="{label_w}" height="24" fill="var(--color-white)"/><text x="{mid}" y="{}" class="wf-svg-back" text-anchor="middle">{}</text>"#,
            mid - label_w / 2,
            bottom - 12,
            bottom + 5,
            esc(name)
        ));
    }
    svg.push_str("</svg>");
    let names: Vec<&str> = w.states.iter().map(|s| s.name.as_str()).collect();
    let back_words: Vec<String> = back
        .iter()
        .map(|(f, to, name)| {
            format!(
                "{name}: {} back to {}",
                w.states[*f].name, w.states[*to].name
            )
        })
        .collect();
    let mut label = format!("States, in order: {}.", names.join(", "));
    if !back_words.is_empty() {
        label.push_str(&format!(" Moves back: {}.", back_words.join("; ")));
    }
    Diagram {
        svg,
        label,
        states: marks(w),
        back: back_words,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::content::workflows::{State as WState, Transition};

    fn wf() -> Workflow {
        let s = |n: u128, name: &str, shape| WState {
            id: Uuid::from_u128(n),
            name: name.into(),
            shape,
        };
        let t = |n: u128, name: &str, f: u128, to: u128| Transition {
            id: Uuid::from_u128(n),
            name: name.into(),
            from: Uuid::from_u128(f),
            to: Uuid::from_u128(to),
            roles: None,
            agents: true,
        };
        Workflow {
            id: Uuid::from_u128(9),
            name: "Standard".into(),
            built_in: true,
            states: vec![
                s(1, "Draft", Status::Draft),
                s(2, "In review", Status::InReview),
                s(3, "Published", Status::Published),
                s(4, "Archived", Status::Archived),
            ],
            transitions: vec![
                t(11, "Send for review", 1, 2),
                t(12, "Approve and publish", 2, 3),
                t(13, "Request changes", 2, 1),
                t(14, "Archive", 3, 4),
            ],
            content_types: Vec::new(),
        }
    }

    #[test]
    fn draws_states_and_moves_back() {
        let d = diagram(&wf());
        assert_eq!(d.states.len(), 4);
        assert_eq!(d.back, vec!["Request changes: In review back to Draft"]);
        assert!(d.svg.contains("Request changes"));
        assert!(d.svg.starts_with("<svg"));
        assert!(d.label.contains("Draft, In review, Published, Archived"));
        // Four boxes of 220 with three gaps of 56 fit the 1320px column.
        assert!(d.svg.contains(r#"width="1048""#), "{}", &d.svg[..200]);
    }

    #[test]
    fn names_join_with_and() {
        assert_eq!(and_list(&["Page"]), "Page");
        assert_eq!(
            and_list(&["Page", "Service", "Department"]),
            "Page, Service and Department"
        );
    }
}
