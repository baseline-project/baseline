//! P04 Roles (with how many people and agents hold each), P05 Role permissions (in plain
//! groups: content, media, structure, people, agents, settings) and P06 Who can do this? (every
//! person and agent who can do one thing today, and the agents that must ask first).
//!
//! `GET /api/v1/people/who-can?permission=&type=` is the `people.who_can` tool.
use super::fmt;
use crate::AppState;
use crate::admin::gate::{self, SignedIn};
use crate::agents::{Decision, Policy};
use crate::auth::{
    ApiError, ApiJson, ApiResult, CurrentPrincipal,
    people::{self, ADMIN_ROLE_ID, RoleInput},
    permissions,
};
use crate::manifest::{Auth, Body, Kind, Route, Routes};
use crate::mcp::registry::{Effect, Op, obj, string};
use askama::Template;
use axum::{
    Form, Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::{get, post},
};
use baseline_ui::{Choice, Crumb, Section, Shell};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

pub const BASE: &str = "/admin/people/roles";
pub const WHO_CAN: &str = "/admin/people/roles/who-can";
pub const WHO_CAN_API: &str = "/api/v1/people/who-can";
const T_LIST: &[&str] = &["crates/baseline/templates/admin/people/roles.html"];
const T_ROLE: &[&str] = &["crates/baseline/templates/admin/people/role.html"];
const T_WHO: &[&str] = &["crates/baseline/templates/admin/people/who_can.html"];
const ADMIN_ROLE: &[(&str, &str)] = &[("id", "01938a00-0000-7000-8000-000000000001")];

pub fn routes(r: Routes) -> Routes {
    r.add(
        Route {
            path: BASE,
            auth: Auth::Admin,
            templates: T_LIST,
            ..Route::GET
        },
        get(list),
    )
    .add(
        Route {
            path: "/admin/people/roles/new",
            auth: Auth::Admin,
            templates: T_ROLE,
            ..Route::GET
        },
        get(new_role),
    )
    .add(
        Route {
            path: "/admin/people/roles/new",
            auth: Auth::Admin,
            body: Some(Body {
                content_type: super::FORM,
                data: "name=",
            }),
            kind: Kind::Html,
            expect_status: 400,
            load_test: false, // writes
            ..Route::POST
        },
        post(create),
    )
    .add(
        Route {
            path: WHO_CAN,
            auth: Auth::Admin,
            query: "action=content.publish",
            templates: T_WHO,
            ..Route::GET
        },
        get(who_can_page),
    )
    .add(
        Route {
            path: WHO_CAN_API,
            auth: Auth::Admin,
            query: "permission=content.publish",
            kind: Kind::Json,
            ..Route::GET
        },
        get(who_can_api),
    )
    .add(
        Route {
            path: "/admin/people/roles/{id}",
            params: ADMIN_ROLE,
            auth: Auth::Admin,
            templates: T_ROLE,
            ..Route::GET
        },
        get(role_page),
    )
    .add(
        Route {
            path: "/admin/people/roles/{id}",
            params: ADMIN_ROLE,
            auth: Auth::Admin,
            body: Some(Body {
                content_type: super::FORM,
                data: "name=Site+administrator",
            }),
            load_test: false, // writes
            ..Route::POST
        },
        post(save),
    )
}

pub const OPS: &[Op] = &[Op {
    name: "people.who_can",
    title: "Who can do this?",
    description: "Every person and agent who can do one thing today (a permission such as \
                  content.publish, optionally for one content type), and the agents whose policy \
                  makes them ask a person first.",
    path: WHO_CAN_API,
    permission: Some(permissions::PEOPLE_VIEW),
    input: || {
        obj(
            json!({
                "permission": string("A permission, e.g. content.publish"),
                "type": string("A content type's machine name, e.g. service"),
            }),
            &["permission"],
        )
    },
    ..Op::GET
}];

// --- Permissions in plain groups -------------------------------------------------------------

/// (group, permission, label, help). Permissions other modules add later (the catalogue in
/// `auth::permissions`) are shown too, in the group their prefix names.
pub const PLAIN: &[(&str, &str, &str, &str)] = &[
    (
        "Content",
        "content.view",
        "See all content",
        "Includes revisions and the trash.",
    ),
    (
        "Content",
        "content.edit",
        "Create and edit content",
        "Includes sending it for review.",
    ),
    (
        "Content",
        "content.review",
        "Send content back to its author",
        "",
    ),
    (
        "Content",
        "content.publish",
        "Publish content",
        "Makes it live for visitors. Also needed to delete or restore a live page, or change its address, title for search or sharing image.",
    ),
    ("Content", "content.delete", "Delete content for good", ""),
    ("Media", "media.view", "See the media library", ""),
    ("Media", "media.upload", "Upload files", ""),
    ("Media", "media.edit", "Edit alt text and replace files", ""),
    ("Media", "media.delete", "Delete files", ""),
    (
        "Structure",
        "structure.change",
        "Add or change content types, sections and addresses",
        "Also needed to add, change or remove a redirect.",
    ),
    ("People", "people.view", "See the list of people", ""),
    ("People", "people.invite", "Invite people", ""),
    (
        "People",
        "people.manage",
        "Change roles and departments",
        "Also turns accounts off and signs people out.",
    ),
    (
        "Agents",
        "agents.connect",
        "Connect agents",
        "Make tokens and set what each agent may do.",
    ),
    (
        "Agents",
        "agents.review",
        "Approve or decline what agents ask to do",
        "",
    ),
    (
        "Settings",
        "settings.change",
        "Change site settings",
        "Includes roles and single sign-on.",
    ),
    ("Settings", "audit.view", "See the audit log", ""),
];
const GROUPS: &[&str] = &[
    "Content",
    "Media",
    "Structure",
    "People",
    "Agents",
    "Settings",
];

fn group_of(perm: &str) -> &'static str {
    match perm.split('.').next().unwrap_or("") {
        "content" => "Content",
        "media" => "Media",
        "structure" => "Structure",
        "people" => "People",
        "agents" => "Agents",
        _ => "Settings",
    }
}

/// Every permission a role can hold: (group, key, label, help).
pub fn catalogue() -> Vec<(&'static str, &'static str, &'static str, &'static str)> {
    let mut out: Vec<_> = PLAIN.to_vec();
    for (_, key, label) in permissions::CATALOGUE {
        if !out.iter().any(|p| p.1 == *key) {
            out.push((group_of(key), key, label, ""));
        }
    }
    out
}

/// "Publish content", or the permission itself when unknown.
pub fn label_of(perm: &str) -> String {
    catalogue()
        .iter()
        .find(|p| p.1 == perm)
        .map(|p| p.2.to_owned())
        .unwrap_or_else(|| perm.to_owned())
}

/// How far a permission reaches, where it is limited: content changes stay in the departments
/// set on each person (P02) or agent (P09).
pub fn limit_of(perm: &str) -> &'static str {
    match perm {
        "content.edit" | "content.review" | "content.publish" | "content.delete" => {
            "Only in their departments"
        }
        _ => "",
    }
}

/// Whether `perms` (a role's) includes `perm`: exactly, by `area.*`, or by `*`.
pub fn grants(perms: &[String], perm: &str) -> bool {
    perms.iter().any(|p| {
        p == "*"
            || p == perm
            || p.strip_suffix(".*").is_some_and(|area| {
                perm.strip_prefix(area)
                    .is_some_and(|rest| rest.starts_with('.'))
            })
    })
}

/// Someone may give a role only if they hold every permission in it.
pub fn can_give(me: &CurrentPrincipal, perms: &[String]) -> bool {
    let all = me.permissions.iter().any(|x| x == "*");
    all || perms
        .iter()
        .all(|p| (p != "*" && !p.ends_with(".*") && me.can(p)) || me.permissions.contains(p))
}

/// What a permission's writes count as, for an agent's policy.
pub fn effect_of(perm: &str) -> Effect {
    match perm {
        "content.view" | "people.view" | "media.view" | "audit.view" => Effect::Read,
        "content.edit" | "content.review" | "media.upload" | "media.edit" => Effect::Draft,
        "content.publish" => Effect::Publish,
        "content.delete" | "media.delete" => Effect::Delete,
        p if p.ends_with(".view") => Effect::Read,
        _ => Effect::Admin,
    }
}

// --- P04 -------------------------------------------------------------------------------------

pub struct RoleLine {
    pub href: String,
    pub name: String,
    pub description: String,
    pub people: i64,
    pub agents: i64,
    pub counts: String,
}

#[derive(Template)]
#[template(path = "admin/people/roles.html")]
struct RolesPage {
    shell: Shell,
    roles: Vec<RoleLine>,
    can_change: bool,
}

fn crumbs_roles(here: &str) -> Vec<Crumb> {
    vec![
        Crumb::link("People", "/admin/people"),
        Crumb::link("Roles", BASE),
        Crumb::here(here),
    ]
}

async fn list(State(state): State<AppState>, SignedIn(me): SignedIn) -> Response {
    if let Err(r) = gate::require(&state, &me, permissions::PEOPLE_VIEW, "Roles").await {
        return r;
    }
    let rows = crate::timing::db(
        sqlx::query_as::<_, (Uuid, String, String, i64, i64)>(
            "SELECT r.id, r.name, r.description,
                    count(pr.principal_id) FILTER (WHERE p.kind = 'person'),
                    count(pr.principal_id) FILTER (WHERE p.kind = 'agent')
               FROM role r
               LEFT JOIN principal_role pr ON pr.role_id = r.id
                    AND pr.site_id IS NOT DISTINCT FROM COALESCE($1::uuid, site_only())
               LEFT JOIN principal p ON p.id = pr.principal_id
              GROUP BY r.id
              ORDER BY ('*' = ANY (r.permissions)) DESC, cardinality(r.permissions) DESC, r.name",
        )
        .bind(crate::sites::current())
        .fetch_all(&state.db),
    )
    .await;
    let shared = crate::sites::may_change_shared(&state.db, me.id)
        .await
        .unwrap_or(false);
    let rows = match rows {
        Ok(r) => r,
        Err(e) => return gate::internal(e),
    };
    let page = RolesPage {
        shell: gate::shell(&state, &me)
            .await
            .at(Section::People, "Roles")
            .crumbs(vec![
                Crumb::link("People", "/admin/people"),
                Crumb::here("Roles"),
            ]),
        roles: rows
            .into_iter()
            .map(|(id, name, description, people, agents)| RoleLine {
                href: format!("{BASE}/{id}"),
                name,
                description,
                counts: format!(
                    "{} · {}",
                    fmt::count(people, "person", "people"),
                    fmt::count(agents, "agent", "agents")
                ),
                people,
                agents,
            })
            .collect(),
        can_change: me.can(permissions::SETTINGS_CHANGE) && shared,
    };
    gate::render(&page)
}

// --- P05 -------------------------------------------------------------------------------------

pub struct PermLine {
    pub id: String,
    pub key: String,
    pub label: String,
    pub help: String,
    /// Where the permission is limited, in words ("In their departments").
    pub limit: &'static str,
    pub checked: bool,
}

pub struct PermGroup {
    pub name: String,
    pub perms: Vec<PermLine>,
    /// An extension's group (P05-ext): the puzzle mark and "Extension".
    pub ext: bool,
    /// Its extension is off: the boxes can't be changed, and say why.
    pub locked: bool,
}

pub struct Member {
    pub name: String,
    pub initials: String,
    pub agent: bool,
    pub href: String,
}

#[derive(Template)]
#[template(path = "admin/people/role.html")]
struct RolePage {
    shell: Shell,
    /// Empty for a new role.
    id: String,
    title: String,
    action: String,
    button: &'static str,
    name: String,
    description: String,
    groups: Vec<PermGroup>,
    /// Any extension groups: the "From extensions" panel says how they work.
    from_extensions: bool,
    /// The administrator role: every permission, always.
    everything: bool,
    can_change: bool,
    people: i64,
    agents: i64,
    members: Vec<Member>,
    see_all: String,
    example: String,
    example_href: String,
    notice: String,
    error: String,
    error_name: String,
}

fn groups(perms: &[String], everything: bool, ext: &[ExtGroup]) -> Vec<PermGroup> {
    let cat = catalogue();
    let mut out: Vec<PermGroup> = GROUPS
        .iter()
        .map(|g| PermGroup {
            name: (*g).to_owned(),
            perms: cat
                .iter()
                .filter(|p| p.0 == *g)
                .map(|p| PermLine {
                    id: format!("perm-{}", p.1.replace('.', "-")),
                    key: p.1.to_owned(),
                    label: p.2.to_owned(),
                    help: p.3.to_owned(),
                    limit: limit_of(p.1),
                    checked: everything || grants(perms, p.1),
                })
                .collect(),
            ext: false,
            locked: false,
        })
        .filter(|g| !g.perms.is_empty())
        .collect();
    // After Baseline's own groups, one per extension, A to Z (P05-ext).
    out.extend(ext.iter().map(|g| {
        PermGroup {
            name: g.title.clone(),
            perms: g
                .perms
                .iter()
                .map(|(key, label, help)| PermLine {
                    id: format!("perm-{}", key.replace('.', "-")),
                    key: key.clone(),
                    label: label.clone(),
                    help: help.clone(),
                    limit: "",
                    checked: everything || grants(perms, key),
                })
                .collect(),
            ext: true,
            locked: !g.enabled,
        }
    }));
    out
}

/// An extension's permissions on this site (`extensions::pages::perm_groups`).
type ExtGroup = crate::extensions::pages::PermGroup;

async fn ext_groups(state: &AppState) -> Vec<ExtGroup> {
    crate::extensions::pages::perm_groups(&state.db)
        .await
        .unwrap_or_default()
}

/// The extension permissions a role page can change: those of extensions that are on.
fn editable(ext: &[ExtGroup]) -> Vec<String> {
    ext.iter()
        .filter(|g| g.enabled)
        .flat_map(|g| g.perms.iter().map(|p| p.0.clone()))
        .collect()
}

#[derive(Deserialize, Default)]
struct RoleQuery {
    #[serde(default)]
    done: Option<String>,
}

struct RoleExtra {
    notice: String,
    error: String,
    error_name: String,
    status: StatusCode,
    /// Shown instead of the saved values after a failed save.
    form: Option<(String, String, Vec<String>)>,
}

async fn render_role(
    state: &AppState,
    me: &CurrentPrincipal,
    id: Option<Uuid>,
    x: RoleExtra,
) -> Response {
    let (name, description, perms) = match id {
        Some(id) => {
            let row: Option<(String, String, Vec<String>)> = match crate::timing::db(
                sqlx::query_as("SELECT name, description, permissions FROM role WHERE id = $1")
                    .bind(id)
                    .fetch_optional(&state.db),
            )
            .await
            {
                Ok(r) => r,
                Err(e) => return gate::internal(e),
            };
            match row {
                Some(r) => r,
                None => return gate::not_found(),
            }
        }
        None => (String::new(), String::new(), vec![]),
    };
    let everything = id == Some(ADMIN_ROLE_ID) || perms.iter().any(|p| p == "*");
    let ext = ext_groups(state).await;
    // A failed save shows what was ticked, but a locked group always shows what the role has.
    let (name, description, perms) = match x.form {
        Some((n, d, mut ticked)) => {
            for g in ext.iter().filter(|g| !g.enabled) {
                ticked.retain(|t| !g.perms.iter().any(|p| p.0 == *t));
                ticked.extend(
                    g.perms
                        .iter()
                        .filter(|p| grants(&perms, &p.0))
                        .map(|p| p.0.clone()),
                );
            }
            (n, d, ticked)
        }
        None => (name, description, perms),
    };
    let (people, agents, members) = match id {
        Some(id) => {
            let rows: Vec<(Uuid, String, bool, i64, i64)> = crate::timing::db(
                sqlx::query_as(
                    // Up to four people, then up to two agents, so agents always show.
                    "WITH h AS (
                       SELECT p.id, COALESCE(NULLIF(pe.name, ''), pe.email, a.name, '') AS name,
                              p.kind = 'agent' AS agent,
                              count(*) FILTER (WHERE p.kind = 'person') OVER () AS np,
                              count(*) FILTER (WHERE p.kind = 'agent') OVER () AS na,
                              row_number() OVER (PARTITION BY p.kind
                                  ORDER BY COALESCE(pe.last_sign_in_at, a.updated_at) DESC NULLS LAST) AS k
                         FROM principal_role pr JOIN principal p ON p.id = pr.principal_id
                         LEFT JOIN person pe ON pe.id = p.id LEFT JOIN agent a ON a.id = p.id
                        WHERE pr.role_id = $1
                          AND pr.site_id IS NOT DISTINCT FROM COALESCE($2::uuid, site_only()))
                     SELECT id, name, agent, np, na FROM h
                      WHERE (NOT agent AND k <= 4) OR (agent AND k <= 2)
                      ORDER BY agent, k",
                )
                .bind(id)
                .bind(crate::sites::current())
                .fetch_all(&state.db),
            )
            .await
            .unwrap_or_default();
            let (np, na) = rows.first().map(|r| (r.3, r.4)).unwrap_or((0, 0));
            (
                np,
                na,
                rows.into_iter()
                    .map(|(pid, name, agent, _, _)| Member {
                        initials: fmt::initials(&name),
                        href: if agent {
                            format!("/admin/people/agents/{pid}")
                        } else {
                            format!("/admin/people/{pid}")
                        },
                        name,
                        agent,
                    })
                    .collect(),
            )
        }
        None => (0, 0, vec![]),
    };
    // "Who can publish a Service page?": the role's most telling permission.
    let example = ["content.publish", "content.edit", "content.view"]
        .into_iter()
        .find(|p| grants(&perms, p))
        .unwrap_or("content.publish");
    let title = if id.is_none() {
        "New role".to_owned()
    } else {
        name.clone()
    };
    let mut shell = gate::shell(state, me)
        .await
        .at(Section::People, "Roles")
        .crumbs(crumbs_roles(&title));
    if id.is_none() {
        shell = shell.crumbs(crumbs_roles("New role"));
    }
    let page = RolePage {
        shell,
        id: id.map(|i| i.to_string()).unwrap_or_default(),
        title: title.clone(),
        action: match id {
            Some(i) => format!("{BASE}/{i}"),
            None => format!("{BASE}/new"),
        },
        button: if id.is_some() {
            "Save role"
        } else {
            "Add role"
        },
        from_extensions: !ext.is_empty(),
        groups: groups(&perms, everything, &ext),
        everything,
        can_change: me.can(permissions::SETTINGS_CHANGE)
            && !everything
            && crate::sites::may_change_shared(&state.db, me.id)
                .await
                .unwrap_or(false),
        people,
        agents,
        members,
        see_all: id
            .map(|i| format!("/admin/people?role={i}"))
            .unwrap_or_default(),
        example: format!("Who can {}?", label_of(example).to_lowercase()),
        example_href: format!("{WHO_CAN}?action={example}"),
        name,
        description,
        notice: x.notice,
        error: x.error,
        error_name: x.error_name,
    };
    gate::render_status(x.status, &page)
}

fn ok_extra(notice: &str) -> RoleExtra {
    RoleExtra {
        notice: notice.into(),
        error: String::new(),
        error_name: String::new(),
        status: StatusCode::OK,
        form: None,
    }
}

async fn role_page(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    Path(id): Path<Uuid>,
    Query(q): Query<RoleQuery>,
) -> Response {
    if let Err(r) = gate::require(&state, &me, permissions::PEOPLE_VIEW, "Roles").await {
        return r;
    }
    let notice = match q.done.as_deref() {
        Some("saved") => "Role saved. It applies at once to everyone who has it.",
        Some("created") => "Role added. Give it to people on their page, or when you invite them.",
        _ => "",
    };
    render_role(&state, &me, Some(id), ok_extra(notice)).await
}

async fn new_role(State(state): State<AppState>, SignedIn(me): SignedIn) -> Response {
    if let Err(r) = gate::require(&state, &me, permissions::SETTINGS_CHANGE, "Roles").await {
        return r;
    }
    if let Err(r) = gate::require_shared(&state, &me, "Roles").await {
        return r;
    }
    render_role(&state, &me, None, ok_extra("")).await
}

/// The form posts `name`, `description` and one `perm` per ticked box. Repeated keys need
/// the raw pairs.
fn parse_role_form(pairs: &[(String, String)]) -> (String, String, Vec<String>) {
    let get = |k: &str| {
        pairs
            .iter()
            .find(|(a, _)| a == k)
            .map(|(_, v)| v.trim().to_owned())
            .unwrap_or_default()
    };
    let perms = pairs
        .iter()
        .filter(|(k, _)| k == "perm")
        .map(|(_, v)| v.clone())
        .collect();
    (get("name"), get("description"), perms)
}

/// The new permission list: what was ticked, plus what the role held that this screen does not
/// let anyone change (so saving never drops a permission another module added, nor one of an
/// extension that is off or removed and held for 30 days). `ext` are the extension
/// permissions the screen can change.
fn merged(old: &[String], ticked: Vec<String>, ext: &[String]) -> Vec<String> {
    let cat = catalogue();
    let known = |p: &str| cat.iter().any(|c| c.1 == p) || ext.iter().any(|e| e == p);
    let shown = |p: &str| {
        known(p)
            || p.strip_suffix(".*")
                .is_some_and(|area| cat.iter().any(|c| c.1.starts_with(&format!("{area}."))))
    };
    let mut out: Vec<String> = ticked.into_iter().filter(|p| known(p)).collect();
    out.extend(old.iter().filter(|p| !shown(p) && *p != "*").cloned());
    out.sort();
    out.dedup();
    out
}

async fn save(
    State(state): State<AppState>,
    headers: HeaderMap,
    SignedIn(me): SignedIn,
    Path(id): Path<Uuid>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    if let Err(r) = gate::require(&state, &me, permissions::SETTINGS_CHANGE, "Roles").await {
        return r;
    }
    if let Err(r) = gate::require_shared(&state, &me, "Roles").await {
        return r;
    }
    let (name, description, ticked) = parse_role_form(&pairs);
    let old: Option<Vec<String>> = match crate::timing::db(
        sqlx::query_scalar("SELECT permissions FROM role WHERE id = $1")
            .bind(id)
            .fetch_optional(&state.db),
    )
    .await
    {
        Ok(o) => o,
        Err(e) => return gate::internal(e),
    };
    let Some(old) = old else {
        return gate::not_found();
    };
    if name.is_empty() {
        return render_role(
            &state,
            &me,
            Some(id),
            RoleExtra {
                error_name: "Give the role a name.".into(),
                status: StatusCode::BAD_REQUEST,
                form: Some((name, description, ticked)),
                ..ok_extra("")
            },
        )
        .await;
    }
    let fixed = id == ADMIN_ROLE_ID || old.iter().any(|p| p == "*");
    let ext = editable(&ext_groups(&state).await);
    let input = RoleInput {
        slug: None,
        name: Some(name),
        description: Some(description),
        permissions: (!fixed).then(|| merged(&old, ticked, &ext)),
    };
    match people::update_role(State(state.clone()), me.clone(), Path(id), ApiJson(input)).await {
        Ok(_) => gate::see_other(&format!("{BASE}/{id}?done=saved")),
        Err(e) if e.status.is_client_error() && e.status != StatusCode::NOT_FOUND => {
            render_role(
                &state,
                &me,
                Some(id),
                RoleExtra {
                    error: e.message,
                    status: e.status,
                    ..ok_extra("")
                },
            )
            .await
        }
        Err(e) => gate::api_problem(e),
    }
}

async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    SignedIn(me): SignedIn,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    if let Err(r) = gate::require(&state, &me, permissions::SETTINGS_CHANGE, "Roles").await {
        return r;
    }
    if let Err(r) = gate::require_shared(&state, &me, "Roles").await {
        return r;
    }
    let (name, description, ticked) = parse_role_form(&pairs);
    if name.is_empty() {
        return render_role(
            &state,
            &me,
            None,
            RoleExtra {
                error_name: "Give the role a name.".into(),
                status: StatusCode::BAD_REQUEST,
                form: Some((name, description, ticked)),
                ..ok_extra("")
            },
        )
        .await;
    }
    let input = RoleInput {
        slug: None,
        name: Some(name.clone()),
        description: Some(description.clone()),
        permissions: Some(merged(
            &[],
            ticked.clone(),
            &editable(&ext_groups(&state).await),
        )),
    };
    match people::create_role(State(state.clone()), me.clone(), ApiJson(input)).await {
        Ok((_, Json(v))) => gate::see_other(&format!(
            "{BASE}/{}?done=created",
            v["id"].as_str().unwrap_or_default()
        )),
        Err(e) if e.status.is_client_error() => {
            render_role(
                &state,
                &me,
                None,
                RoleExtra {
                    error_name: if e.code == "already_exists" {
                        "There is already a role with that name.".into()
                    } else {
                        e.message
                    },
                    status: e.status,
                    form: Some((name, description, ticked)),
                    ..ok_extra("")
                },
            )
            .await
        }
        Err(e) => gate::api_problem(e),
    }
}

// --- P06 -------------------------------------------------------------------------------------

#[derive(Deserialize, Default)]
pub struct WhoQuery {
    /// `content.publish` or `content.publish:service` (screens).
    #[serde(default)]
    action: Option<String>,
    /// The API's names.
    #[serde(default)]
    permission: Option<String>,
    #[serde(default, rename = "type")]
    content_type: Option<String>,
}

#[derive(sqlx::FromRow)]
struct Holder {
    id: Uuid,
    agent: bool,
    name: String,
    role: String,
    departments: Vec<String>,
    policy: Option<String>,
    content_types: Vec<String>,
    agent_departments: Vec<String>,
}

pub struct WhoLine {
    pub name: String,
    pub initials: String,
    pub agent: bool,
    pub href: String,
    pub role: String,
    pub detail: String,
}

pub struct WhoCan {
    pub can: Vec<WhoLine>,
    pub ask: Vec<WhoLine>,
}

fn policy_reason(p: Policy) -> &'static str {
    match p {
        Policy::Suggest => "Set to suggest only. Someone approves each change.",
        Policy::Draft => "Set to draft, people publish. Someone approves before it goes live.",
        _ => "Someone approves first.",
    }
}

/// Who can do `perm` (for content type `ty`, if given) today.
pub async fn who_can(state: &AppState, perm: &str, ty: Option<&str>) -> ApiResult<WhoCan> {
    let area = perm.split('.').next().unwrap_or("").to_owned() + ".*";
    let rows: Vec<Holder> = crate::timing::db(
        sqlx::query_as(
            "SELECT DISTINCT ON (p.id) p.id, p.kind = 'agent' AS agent,
                    COALESCE(NULLIF(pe.name, ''), pe.email, a.name, '') AS name,
                    r.name AS role, pr.departments, a.policy,
                    COALESCE(a.content_types, '{}') AS content_types,
                    COALESCE(a.departments, '{}') AS agent_departments
               FROM principal_role pr
               JOIN role r ON r.id = pr.role_id
               JOIN principal p ON p.id = pr.principal_id
               LEFT JOIN person pe ON pe.id = p.id
               LEFT JOIN agent a ON a.id = p.id
              WHERE ($1 = ANY (r.permissions) OR '*' = ANY (r.permissions) OR $2 = ANY (r.permissions))
                AND COALESCE(pe.status, a.status) = 'active'
                AND pr.site_id IS NOT DISTINCT FROM COALESCE($3::uuid, site_only())
              ORDER BY p.id, ('*' = ANY (r.permissions)) DESC, cardinality(pr.departments)",
        )
        .bind(perm)
        .bind(&area)
        .bind(crate::sites::current())
        .fetch_all(&state.db),
    )
    .await?;
    let effect = if perm.starts_with("ext.") {
        ext_effect(state, perm).await
    } else {
        effect_of(perm)
    };
    let content = perm.starts_with("content.");
    let where_ = |deps: &[String]| -> String {
        if deps.is_empty() {
            if content {
                "Any content".into()
            } else {
                "Everywhere".into()
            }
        } else if content {
            format!("{} pages", fmt::and_list(deps))
        } else {
            fmt::and_list(deps)
        }
    };
    let mut can = Vec::new();
    let mut ask = Vec::new();
    for h in rows {
        let line = |detail: String| WhoLine {
            initials: fmt::initials(&h.name),
            href: if h.agent {
                format!("/admin/people/agents/{}", h.id)
            } else {
                format!("/admin/people/{}", h.id)
            },
            name: h.name.clone(),
            agent: h.agent,
            role: fmt::role_label(&h.role, &h.departments),
            detail,
        };
        if !h.agent {
            can.push(line(where_(&h.departments)));
            continue;
        }
        if let Some(t) = ty
            && content
            && !h.content_types.is_empty()
            && !h.content_types.iter().any(|c| c == t)
        {
            continue;
        }
        let deps = if h.agent_departments.is_empty() {
            &h.departments
        } else {
            &h.agent_departments
        };
        let policy = Policy::parse(h.policy.as_deref().unwrap_or("")).unwrap_or(Policy::Suggest);
        match policy.decide(effect) {
            Decision::Allow => can.push(line(where_(deps))),
            Decision::Approve | Decision::SuggestOrApprove => {
                ask.push(line(policy_reason(policy).to_owned()))
            }
            Decision::Deny => {}
        }
    }
    let key = |l: &WhoLine| {
        (
            l.agent,
            !l.role.starts_with("Site administrator"),
            l.name.to_lowercase(),
        )
    };
    can.sort_by_key(key);
    ask.sort_by_key(key);
    Ok(WhoCan { can, ask })
}

/// What an extension's permission lets an agent do: the most its tools that need it do
/// (a page alone only shows things).
async fn ext_effect(state: &AppState, perm: &str) -> Effect {
    let effects: Vec<String> = crate::timing::db(
        sqlx::query_scalar(
            "SELECT effect FROM extension_tool
              WHERE site_id = COALESCE($1::uuid, site_only()) AND permission = $2",
        )
        .bind(crate::sites::current())
        .bind(perm)
        .fetch_all(&state.db),
    )
    .await
    .unwrap_or_default();
    let rank = |e: &str| {
        ["read", "draft", "publish", "delete", "admin"]
            .iter()
            .position(|x| *x == e)
    };
    effects
        .iter()
        .max_by_key(|e| rank(e))
        .map(|e| crate::extensions::tools::effect_of(e))
        .unwrap_or(Effect::Read)
}

/// A permission's words: Baseline's, or the extension's own ("See event reminders").
async fn label_in(state: &AppState, perm: &str) -> String {
    if perm.starts_with("ext.") {
        ext_groups(state)
            .await
            .iter()
            .flat_map(|g| g.perms.iter())
            .find(|p| p.0 == perm)
            .map(|p| p.1.clone())
            .unwrap_or_else(|| perm.to_owned())
    } else {
        label_of(perm)
    }
}

async fn who_can_api(
    State(state): State<AppState>,
    me: CurrentPrincipal,
    Query(q): Query<WhoQuery>,
) -> ApiResult<Json<Value>> {
    me.require(permissions::PEOPLE_VIEW)?;
    let perm = q
        .permission
        .or(q.action)
        .filter(|p| !p.trim().is_empty())
        .ok_or_else(|| ApiError::bad_request("permission_required", "Say which permission."))?;
    let w = who_can(&state, perm.trim(), q.content_type.as_deref()).await?;
    let view = |l: &WhoLine| {
        json!({"name": l.name, "kind": if l.agent { "agent" } else { "person" }, "role": l.role,
               "where": l.detail})
    };
    Ok(Json(json!({
        "permission": perm,
        "label": label_in(&state, &perm).await,
        "can": w.can.iter().map(view).collect::<Vec<_>>(),
        "must_ask_first": w.ask.iter().map(|l| {
            json!({"name": l.name, "kind": "agent", "role": l.role, "why": l.detail})
        }).collect::<Vec<_>>(),
    })))
}

#[derive(Template)]
#[template(path = "admin/people/who_can.html")]
struct WhoPage {
    shell: Shell,
    actions: Vec<Choice>,
    heading: String,
    can: Vec<WhoLine>,
    ask: Vec<WhoLine>,
}

/// "Publish a Service page".
fn action_label(perm: &str, ty: Option<&str>) -> String {
    let verb = match perm {
        "content.view" => "See",
        "content.edit" => "Edit",
        "content.review" => "Send back",
        "content.publish" => "Publish",
        "content.delete" => "Delete for good",
        _ => return label_of(perm),
    };
    match ty {
        // "Publish a page", not "Publish a Page page".
        Some(t) if t.eq_ignore_ascii_case("page") => format!("{verb} a page"),
        Some(t) => format!("{verb} {} {t} page", gate::article(t)),
        None => format!("{verb} any content"),
    }
}

async fn who_can_page(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    Query(q): Query<WhoQuery>,
) -> Response {
    if let Err(r) = gate::require(&state, &me, permissions::PEOPLE_VIEW, "Roles").await {
        return r;
    }
    let types: Vec<(String, String)> = crate::timing::db(
        sqlx::query_as("SELECT machine_name, label FROM content_type WHERE site_id IS NOT DISTINCT FROM COALESCE($1::uuid, site_only()) ORDER BY label")
            .bind(crate::sites::current())
            .fetch_all(&state.db),
    )
    .await
    .unwrap_or_default();
    let picked = q
        .action
        .clone()
        .or(q.permission.clone())
        .unwrap_or_else(|| "content.publish".into());
    let (perm, ty) = match picked.split_once(':') {
        Some((p, t)) => (p.to_owned(), Some(t.to_owned())),
        None => (picked.clone(), q.content_type.clone()),
    };
    let mut actions = Vec::new();
    for (_, key, _, _) in catalogue() {
        if key.starts_with("content.") {
            actions.push(Choice::new(
                key,
                &action_label(key, None),
                "",
                perm == key && ty.is_none(),
            ));
            for (mn, label) in &types {
                let v = format!("{key}:{mn}");
                actions.push(Choice::new(
                    &v,
                    &action_label(key, Some(label)),
                    "",
                    perm == key && ty.as_deref() == Some(mn.as_str()),
                ));
            }
        } else {
            actions.push(Choice::new(key, &label_of(key), "", perm == key));
        }
    }
    // Extensions' own permissions too, named with their extension.
    for g in ext_groups(&state).await {
        for (key, label, _) in &g.perms {
            actions.push(Choice::new(
                key,
                &format!("{label} ({} extension)", g.title),
                "",
                perm == *key,
            ));
        }
    }
    let w = match who_can(&state, &perm, ty.as_deref()).await {
        Ok(w) => w,
        Err(e) => return gate::api_problem(e),
    };
    let n_people = w.can.iter().filter(|l| !l.agent).count() as i64;
    let n_agents = w.can.iter().filter(|l| l.agent).count() as i64;
    let heading = match (n_people, n_agents) {
        (0, 0) => "Nobody can do this".to_owned(),
        (p, 0) => format!("{} can do this", fmt::count(p, "person", "people")),
        (0, a) => format!("{} can do this", fmt::count(a, "agent", "agents")),
        (p, a) => format!(
            "{} and {} can do this",
            fmt::count(p, "person", "people"),
            fmt::count(a, "agent", "agents")
        ),
    };
    let page = WhoPage {
        shell: gate::shell(&state, &me)
            .await
            .at(Section::People, "Roles")
            .crumbs(crumbs_roles("Who can do this?")),
        actions,
        heading,
        can: w.can,
        ask: w.ask,
    };
    gate::render(&page)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn me(perms: &[&str]) -> CurrentPrincipal {
        CurrentPrincipal {
            id: Uuid::nil(),
            kind: crate::auth::PrincipalKind::Person,
            name: String::new(),
            email: None,
            session_id: Uuid::nil(),
            permissions: perms.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn plain_groups_cover_the_catalogue() {
        let cat = catalogue();
        for (_, key, _) in permissions::CATALOGUE {
            assert!(cat.iter().any(|c| c.1 == *key), "{key} missing");
        }
        assert!(GROUPS.iter().all(|g| cat.iter().any(|c| c.0 == *g)));
    }

    #[test]
    fn giving_and_granting() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert!(grants(&s(&["content.*"]), "content.publish"));
        assert!(!grants(&s(&["content.view"]), "content.publish"));
        assert!(can_give(&me(&["*"]), &s(&["*"])));
        assert!(!can_give(&me(&["content.*"]), &s(&["*"])));
        assert!(can_give(&me(&["content.*"]), &s(&["content.publish"])));
        assert_eq!(
            merged(
                &s(&["content.view", "x.custom", "content.*"]),
                s(&["content.edit"]),
                &[]
            ),
            s(&["content.edit", "x.custom"])
        );
        // An extension's permissions change only while it is on; an off one's are kept.
        let on = s(&["ext.hello.see"]);
        assert_eq!(
            merged(
                &s(&["ext.hello.see", "ext.lab.poke"]),
                s(&["ext.lab.poke"]),
                &on
            ),
            s(&["ext.lab.poke"])
        );
        assert_eq!(
            merged(&s(&["ext.lab.poke"]), s(&["ext.hello.see"]), &on),
            s(&["ext.hello.see", "ext.lab.poke"])
        );
        assert_eq!(
            action_label("content.publish", Some("Service")),
            "Publish a Service page"
        );
    }
}
