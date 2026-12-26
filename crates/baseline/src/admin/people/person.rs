//! P02 Person: name, email, roles (those from single sign-on say so and are changed in Role
//! mapping), the departments they can edit, how they sign in and the groups their provider
//! sends, their sessions, their content and what they did lately. "Turn off account" and
//! "Remove" (with a confirmation page).
//!
//! Without script, each × on a role or department chip is a submit button: the form saves
//! without that chip. "Add role" and "Add department" open in place (`<details>`).
use super::fmt::{self, Clock};
use crate::AppState;
use crate::admin::gate::{self, SignedIn};
use crate::auth::{
    ApiJson, CurrentPrincipal, audit as auth_audit,
    people::{self, PersonInput, RoleGrantInput, RolesInput},
    permissions, session,
};
use crate::manifest::{Auth, Body, Kind, Route, Routes};
use askama::Template;
use axum::{
    Form,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::{get, post},
};
use baseline_ui::{Choice, Crumb, Section, Shell};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

const T: &[&str] = &["crates/baseline/templates/admin/people/person.html"];
const T_REMOVE: &[&str] = &["crates/baseline/templates/admin/people/remove.html"];
const ME: &[(&str, &str)] = &[("id", crate::auth::dev::LOADTEST_ADMIN_ID_STR)];
const NO_ONE: &[(&str, &str)] = &[("id", "01938a00-0000-7000-8000-0000000000ff")];

pub fn routes(r: Routes) -> Routes {
    r.add(
        Route {
            path: "/admin/people/{id}",
            params: ME,
            auth: Auth::Admin,
            templates: T,
            ..Route::GET
        },
        get(page),
    )
    .add(
        Route {
            path: "/admin/people/{id}",
            params: NO_ONE,
            auth: Auth::Admin,
            body: Some(Body {
                content_type: super::FORM,
                data: "name=x",
            }),
            kind: Kind::Html,
            expect_status: 404,
            load_test: false, // writes
            ..Route::POST
        },
        post(save),
    )
    .add(
        Route {
            path: "/admin/people/{id}/status",
            params: NO_ONE,
            auth: Auth::Admin,
            body: Some(Body {
                content_type: super::FORM,
                data: "status=active",
            }),
            kind: Kind::Html,
            expect_status: 404,
            load_test: false, // writes
            ..Route::POST
        },
        post(set_status),
    )
    .add(
        Route {
            path: "/admin/people/{id}/remove",
            params: ME,
            auth: Auth::Admin,
            templates: T_REMOVE,
            ..Route::GET
        },
        get(remove_page),
    )
    .add(
        Route {
            path: "/admin/people/{id}/remove",
            params: NO_ONE,
            auth: Auth::Admin,
            body: Some(Body {
                content_type: super::FORM,
                data: "",
            }),
            kind: Kind::Html,
            expect_status: 404,
            load_test: false, // writes
            ..Route::POST
        },
        post(remove),
    )
    .add(
        Route {
            path: "/admin/people/{id}/sessions/{session}",
            params: &[
                ("id", "01938a00-0000-7000-8000-0000000000ff"),
                ("session", "01938a00-0000-7000-8000-0000000000ff"),
            ],
            auth: Auth::Admin,
            body: Some(Body {
                content_type: super::FORM,
                data: "",
            }),
            kind: Kind::Html,
            expect_status: 404,
            load_test: false, // writes
            ..Route::POST
        },
        post(end_session),
    )
}

#[derive(sqlx::FromRow)]
struct PersonRow {
    id: Uuid,
    name: String,
    email: String,
    status: String,
    emergency_access: bool,
    sso_groups: Vec<String>,
    last_sign_in_at: Option<DateTime<Utc>>,
    last_sign_in_method: Option<String>,
    provider_name: Option<String>,
    provider_vendor: Option<String>,
    password: bool,
    totp: bool,
    passkeys: i64,
}

pub struct Grant {
    pub id: String,
    pub name: String,
    pub sso: bool,
}

pub struct SessionLine {
    pub id: String,
    pub device: String,
    pub detail: String,
    pub current: bool,
}

/// (id, title, type, status, changed, live, when a scheduled revision goes live)
type ContentRow = (
    Uuid,
    String,
    String,
    String,
    DateTime<Utc>,
    bool,
    Option<DateTime<Utc>>,
);

pub struct ContentLine {
    pub href: String,
    pub title: String,
    pub kind: String,
    pub status: &'static str,
    pub status_label: String,
    /// The day of a live page's update, after the words (`fmt::status_day`).
    pub status_day: String,
    pub updated: String,
}

pub struct ActivityLine {
    pub text: String,
    pub item: String,
    pub when: String,
}

pub struct Fact {
    pub label: &'static str,
    pub value: String,
    pub mono: bool,
}

#[derive(Template)]
#[template(path = "admin/people/person.html")]
struct PersonPage {
    shell: Shell,
    id: Uuid,
    title: String,
    name: String,
    email: String,
    status: String,
    grants: Vec<Grant>,
    sso_note: String,
    add_roles: Vec<Choice>,
    departments: Vec<String>,
    facts: Vec<Fact>,
    sessions: Vec<SessionLine>,
    content: Vec<ContentLine>,
    activity: Vec<ActivityLine>,
    audit_href: String,
    remove_href: String,
    can_manage: bool,
    is_me: bool,
    notice: String,
    error: String,
    error_name: String,
    error_email: String,
}

fn device(ua: &str) -> String {
    let browser = if ua.contains("Edg/") {
        "Edge"
    } else if ua.contains("Firefox/") || ua.contains("FxiOS") {
        "Firefox"
    } else if ua.contains("Chrome/") || ua.contains("CriOS") {
        "Chrome"
    } else if ua.contains("Safari/") {
        "Safari"
    } else {
        ""
    };
    let os = [
        ("iPhone", "iPhone"),
        ("iPad", "iPad"),
        ("Android", "Android"),
        ("Macintosh", "Mac"),
        ("Windows", "Windows"),
        ("CrOS", "Chromebook"),
        ("Linux", "Linux"),
    ]
    .iter()
    .find(|(k, _)| ua.contains(k))
    .map(|(_, v)| *v)
    .unwrap_or("");
    match (os, browser) {
        ("", "") => "A device".into(),
        (o, "") => o.into(),
        ("", b) => b.into(),
        (o, b) => format!("{o}, {b}"),
    }
}

#[derive(Default)]
struct Extra {
    notice: String,
    error: String,
    error_name: String,
    error_email: String,
    /// The posted name and email, shown again after a failed save.
    form: Option<(String, String)>,
}

async fn render(
    state: &AppState,
    me: &CurrentPrincipal,
    id: Uuid,
    x: Extra,
    status: StatusCode,
) -> Response {
    // Someone who does not show on this site (`people::here_sql`) is not found here; your
    // own page always is.
    let person_sql = format!(
        "SELECT pe.id, pe.name, pe.email, pe.status, pe.emergency_access, pe.sso_groups,
                    pe.last_sign_in_at, pe.last_sign_in_method,
                    op.name AS provider_name, NULLIF(op.vendor, '') AS provider_vendor,
                    pe.password_hash IS NOT NULL AS password,
                    EXISTS (SELECT 1 FROM totp t WHERE t.person_id = pe.id) AS totp,
                    (SELECT count(*) FROM passkey k WHERE k.person_id = pe.id) AS passkeys
               FROM person pe LEFT JOIN oidc_provider op ON op.id = pe.sso_provider_id
              WHERE pe.id = $1 AND ($3 OR {})",
        people::here_sql("pe.id", 2)
    );
    let p = crate::timing::db(
        sqlx::query_as::<_, PersonRow>(&person_sql)
            .bind(id)
            .bind(crate::sites::current())
            .bind(me.id == id)
            .fetch_optional(&state.db),
    );
    // Their roles on this site.
    let grants = crate::timing::db(
        sqlx::query_as::<_, (Uuid, String, String, Vec<String>)>(
            "SELECT r.id, r.name, pr.source, pr.departments
               FROM principal_role pr JOIN role r ON r.id = pr.role_id
              WHERE pr.principal_id = $1
                AND pr.site_id IS NOT DISTINCT FROM COALESCE($2::uuid, site_only())
              ORDER BY r.name",
        )
        .bind(id)
        .bind(crate::sites::current())
        .fetch_all(&state.db),
    );
    let roles = crate::timing::db(
        sqlx::query_as::<_, (Uuid, String, Vec<String>)>(
            "SELECT id, name, permissions FROM role ORDER BY name",
        )
        .fetch_all(&state.db),
    );
    let content = crate::timing::db(
        sqlx::query_as::<_, ContentRow>(
            "SELECT i.id, i.title, COALESCE(t.label, i.type), i.status, i.updated_at,
                    i.published_revision_id IS NOT NULL, i.publish_at
               FROM content_item i LEFT JOIN content_type t ON t.machine_name = i.type AND t.site_id = i.site_id
              WHERE i.site_id = COALESCE($2::uuid, site_only())
                AND i.created_by = $1 AND i.trashed_at IS NULL
              ORDER BY i.updated_at DESC, i.id DESC LIMIT 5",
        )
        .bind(id)
        .bind(crate::sites::current()).fetch_all(&state.db),
    );
    let show_sessions = me.id == id || me.can(permissions::PEOPLE_MANAGE);
    let sessions = async {
        if show_sessions {
            session::list(state, id, Some(me.session_id)).await.ok()
        } else {
            None
        }
    };
    let activity = async {
        if me.can(permissions::AUDIT_VIEW) {
            super::audit::latest_by(&state.db, me.id, id, 5).await.ok()
        } else {
            None
        }
    };
    let (p, grants, roles, content, sessions, activity, clock) = tokio::join!(
        p,
        grants,
        roles,
        content,
        sessions,
        activity,
        Clock::load(&state.db)
    );
    let (p, grants, roles, content, clock) = match (p, grants, roles, content, clock) {
        (Ok(Some(p)), Ok(g), Ok(r), Ok(c), Ok(k)) => (p, g, r, c, k),
        (Ok(None), ..) => return gate::not_found(),
        (Err(e), ..)
        | (_, Err(e), ..)
        | (_, _, Err(e), ..)
        | (_, _, _, Err(e), _)
        | (.., Err(e)) => {
            return gate::internal(e);
        }
    };
    let held: Vec<Uuid> = grants.iter().map(|g| g.0).collect();
    let sso: Vec<&String> = grants
        .iter()
        .filter(|g| g.2 == "sso")
        .map(|g| &g.1)
        .collect();
    let departments: Vec<String> = {
        let mut d: Vec<String> = grants
            .iter()
            .filter(|g| g.2 == "manual")
            .flat_map(|g| g.3.clone())
            .collect();
        d.sort();
        d.dedup();
        d
    };
    let display = if p.name.trim().is_empty() {
        p.email.clone()
    } else {
        p.name.clone()
    };
    let mut facts = Vec::new();
    match &p.provider_name {
        Some(prov) => {
            facts.push(Fact {
                label: "Signs in with",
                value: prov.clone(),
                mono: false,
            });
            if let Some(v) = &p.provider_vendor {
                facts.push(Fact {
                    label: "Provider",
                    value: v.clone(),
                    mono: false,
                });
            }
        }
        None => facts.push(Fact {
            label: "Signs in with",
            value: match (p.passkeys, p.password, p.totp) {
                (0, false, _) => "Not set up yet".into(),
                (0, true, true) => "Password and app".into(),
                (0, true, false) => "Password".into(),
                (n, false, _) => fmt::count(n, "passkey", "passkeys"),
                (n, true, _) => format!("{} or password", fmt::count(n, "passkey", "passkeys")),
            },
            mono: false,
        }),
    }
    facts.push(Fact {
        label: "Last sign-in",
        value: p
            .last_sign_in_at
            .map(|t| clock.when(t))
            .unwrap_or_else(|| "Never".into()),
        mono: false,
    });
    if p.provider_name.is_some() || !p.sso_groups.is_empty() {
        facts.push(Fact {
            label: "Groups",
            // One group per line: names never break in the middle.
            value: if p.sso_groups.is_empty() {
                "None".into()
            } else {
                p.sso_groups.join("\n")
            },
            mono: !p.sso_groups.is_empty(),
        });
    }
    if p.emergency_access {
        facts.push(Fact {
            label: "Emergency access",
            value: "Yes, with a passkey".into(),
            mono: false,
        });
    }
    let _ = p.last_sign_in_method;
    let (name, email) = x.form.unwrap_or((p.name.clone(), p.email.clone()));
    let page = PersonPage {
        shell: gate::shell(state, me)
            .await
            .at(Section::People, "People")
            .crumbs(vec![
                Crumb::link("People", "/admin/people"),
                Crumb::here(display.clone()),
            ]),
        id: p.id,
        title: display,
        name,
        email,
        status: p.status.clone(),
        grants: grants
            .iter()
            .map(|(rid, name, source, _)| Grant {
                id: rid.to_string(),
                name: name.clone(),
                sso: source == "sso",
            })
            .collect(),
        sso_note: match sso.as_slice() {
            [] => String::new(),
            [one] => format!("{one} comes from single sign-on groups."),
            many => format!(
                "{} come from single sign-on groups.",
                fmt::and_list(&many.iter().map(|s| (*s).clone()).collect::<Vec<_>>())
            ),
        },
        add_roles: roles
            .iter()
            .filter(|(rid, _, perms)| !held.contains(rid) && super::roles::can_give(me, perms))
            .map(|(rid, name, _)| Choice::new(&rid.to_string(), name, "", false))
            .collect(),
        departments,
        facts,
        sessions: sessions
            .unwrap_or_default()
            .into_iter()
            .map(|s| SessionLine {
                id: s.id.to_string(),
                device: device(&s.user_agent),
                detail: if s.current {
                    "This session".into()
                } else {
                    format!("Started {}", clock.when(s.created_at).to_lowercase())
                        .replace("started today, ", "started today, ")
                },
                current: s.current,
            })
            .collect(),
        content: content
            .into_iter()
            .map(|(cid, title, kind, st, at, live, publish_at)| {
                let now = Utc::now();
                let (status, status_label) = crate::fmt::item_status(&st, live, None, now);
                ContentLine {
                    href: format!("/admin/content/{cid}"),
                    title: if title.trim().is_empty() {
                        "Untitled".into()
                    } else {
                        title
                    },
                    kind,
                    status,
                    status_label,
                    status_day: crate::fmt::status_day(&st, live, publish_at, now),
                    updated: clock.day(at),
                }
            })
            .collect(),
        activity: activity
            .unwrap_or_default()
            .iter()
            .map(|r| ActivityLine {
                text: r.words(),
                item: match r.item() {
                    _ if r.target_id == id.to_string() => String::new(),
                    i if i == "—" => String::new(),
                    i => i,
                },
                when: clock.day(r.at),
            })
            .collect(),
        audit_href: format!("{}?who={id}", super::audit::BASE),
        remove_href: format!("/admin/people/{id}/remove"),
        can_manage: me.can(permissions::PEOPLE_MANAGE),
        is_me: me.id == id,
        notice: x.notice,
        error: x.error,
        error_name: x.error_name,
        error_email: x.error_email,
    };
    gate::render_status(status, &page)
}

#[derive(Deserialize, Default)]
struct PageQuery {
    #[serde(default)]
    done: Option<String>,
}

async fn page(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    Path(id): Path<Uuid>,
    Query(q): Query<PageQuery>,
) -> Response {
    if me.id != id
        && let Err(r) = gate::require(&state, &me, permissions::PEOPLE_VIEW, "People").await
    {
        return r;
    }
    let notice = match q.done.as_deref() {
        Some("saved") => "Saved.",
        Some("role-removed") => "Role removed.",
        Some("role-added") => "Role added.",
        Some("dep-removed") => "Department removed.",
        Some("dep-added") => "Department added.",
        Some("off") => "Account turned off. Their sessions have ended.",
        Some("on") => "Account turned on. They can sign in again.",
        Some("signed-out") => "Signed out of that session.",
        _ => "",
    };
    render(
        &state,
        &me,
        id,
        Extra {
            notice: notice.into(),
            ..Extra::default()
        },
        StatusCode::OK,
    )
    .await
}

async fn manage(state: &AppState, me: &CurrentPrincipal) -> Result<(), Response> {
    gate::require(state, me, permissions::PEOPLE_MANAGE, "People").await
}

/// An API error as a page; the account being every site's gets the shared 403 page.
async fn api_problem(
    state: &AppState,
    me: &CurrentPrincipal,
    e: crate::auth::ApiError,
) -> Response {
    if e.code == "install_admin_only" {
        gate::shared_forbidden(state, me, "Their account").await
    } else {
        gate::api_problem(e)
    }
}

/// The person exists and shows on this site (`people::here_sql`); else the 404 page.
async fn exists(state: &AppState, id: Uuid) -> Result<(), Response> {
    match people::shows_here(&state.db, id).await {
        Ok(true) => Ok(()),
        Ok(false) => Err(gate::not_found()),
        Err(e) => Err(gate::internal(e)),
    }
}

/// `POST /admin/people/{id}`: name, email, roles kept (`role`), a role to add (`add_role`),
/// departments (`dep`, `add_dep`), and which chip's × was pressed (`remove_role`, `remove_dep`).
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
    if let Err(r) = manage(&state, &me).await {
        return r;
    }
    if let Err(r) = exists(&state, id).await {
        return r;
    }
    let one = |k: &str| {
        pairs
            .iter()
            .find(|(a, _)| a == k)
            .map(|(_, v)| v.trim().to_owned())
            .unwrap_or_default()
    };
    let all = |k: &str| -> Vec<String> {
        pairs
            .iter()
            .filter(|(a, _)| a == k)
            .map(|(_, v)| v.trim().to_owned())
            .filter(|v| !v.is_empty())
            .collect()
    };
    let (name, email) = (one("name"), one("email"));
    let remove_role = one("remove_role");
    let remove_dep = one("remove_dep");
    let add_role = one("add_role");
    let add_dep = one("add_dep");
    let mut roles: Vec<String> = all("role")
        .into_iter()
        .filter(|r| *r != remove_role)
        .collect();
    if !add_role.is_empty() && !roles.contains(&add_role) {
        roles.push(add_role.clone());
    }
    let mut deps: Vec<String> = all("dep")
        .into_iter()
        .filter(|d| *d != remove_dep)
        .collect();
    for d in super::invite::split_list(&add_dep) {
        if !deps.iter().any(|x| x.eq_ignore_ascii_case(&d)) {
            deps.push(d);
        }
    }
    if name.is_empty() {
        return render(
            &state,
            &me,
            id,
            Extra {
                error_name: "Enter their name.".into(),
                form: Some((name, email)),
                ..Extra::default()
            },
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    let r = people::update(
        State(state.clone()),
        me.clone(),
        Path(id),
        ApiJson(PersonInput {
            name: Some(name.clone()),
            email: Some(email.clone()),
            status: None,
        }),
    )
    .await;
    if let Err(e) = r {
        let mut x = Extra {
            form: Some((name, email)),
            ..Extra::default()
        };
        match e.code {
            "invalid_email" | "email_taken" | "already_exists" => x.error_email = e.message,
            "install_admin_only" => return api_problem(&state, &me, e).await,
            _ if e.status.is_server_error() => return gate::api_problem(e),
            _ => x.error = e.message,
        }
        return render(&state, &me, id, x, StatusCode::BAD_REQUEST).await;
    }
    // Hand-given roles; those from single sign-on are left alone by `set_roles`.
    let manual: Vec<(Uuid, Vec<String>)> = match crate::timing::db(
        sqlx::query_as(
            "SELECT pr.role_id, r.permissions FROM principal_role pr JOIN role r ON r.id = pr.role_id
              WHERE pr.principal_id = $1 AND pr.source = 'manual'
                AND pr.site_id IS NOT DISTINCT FROM COALESCE($2::uuid, site_only())",
        )
        .bind(id)
        .bind(crate::sites::current())
        .fetch_all(&state.db),
    )
    .await
    {
        Ok(m) => m,
        Err(e) => return gate::internal(e),
    };
    let wanted: Vec<Uuid> = roles.iter().filter_map(|r| r.parse().ok()).collect();
    // A role you could not give yourself is kept as it was.
    let mut keep: Vec<Uuid> = manual
        .iter()
        .filter(|(rid, perms)| !super::roles::can_give(&me, perms) && !wanted.contains(rid))
        .map(|(rid, _)| *rid)
        .collect();
    let givable: Vec<(Uuid, Vec<String>)> = crate::timing::db(
        sqlx::query_as("SELECT id, permissions FROM role WHERE id = ANY($1)")
            .bind(&wanted)
            .fetch_all(&state.db),
    )
    .await
    .unwrap_or_default();
    for (rid, perms) in &givable {
        if super::roles::can_give(&me, perms) || manual.iter().any(|m| m.0 == *rid) {
            keep.push(*rid);
        }
    }
    keep.sort();
    keep.dedup();
    let sso_held: Vec<Uuid> = crate::timing::db(
        sqlx::query_scalar(
            "SELECT role_id FROM principal_role WHERE principal_id = $1 AND source = 'sso'
                AND site_id IS NOT DISTINCT FROM COALESCE($2::uuid, site_only())",
        )
        .bind(id)
        .bind(crate::sites::current())
        .fetch_all(&state.db),
    )
    .await
    .unwrap_or_default();
    let input = RolesInput {
        roles: keep
            .into_iter()
            .filter(|r| !sso_held.contains(r))
            .map(|role_id| RoleGrantInput {
                role_id,
                departments: deps.clone(),
            })
            .collect(),
    };
    if let Err(e) =
        people::set_roles(State(state.clone()), me.clone(), Path(id), ApiJson(input)).await
    {
        return api_problem(&state, &me, e).await;
    }
    let done = if !remove_role.is_empty() {
        "role-removed"
    } else if !add_role.is_empty() {
        "role-added"
    } else if !remove_dep.is_empty() {
        "dep-removed"
    } else if !add_dep.is_empty() {
        "dep-added"
    } else {
        "saved"
    };
    gate::see_other(&format!("/admin/people/{id}?done={done}"))
}

#[derive(Deserialize)]
struct StatusForm {
    status: String,
}

async fn set_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    SignedIn(me): SignedIn,
    Path(id): Path<Uuid>,
    Form(f): Form<StatusForm>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    if let Err(r) = manage(&state, &me).await {
        return r;
    }
    if let Err(r) = exists(&state, id).await {
        return r;
    }
    if let Err(r) = gate::require_shared(&state, &me, "Their account").await {
        return r;
    }
    let status = if f.status == "suspended" {
        "suspended"
    } else {
        "active"
    };
    match people::update(
        State(state.clone()),
        me.clone(),
        Path(id),
        ApiJson(PersonInput {
            name: None,
            email: None,
            status: Some(status.into()),
        }),
    )
    .await
    {
        Ok(_) => gate::see_other(&format!(
            "/admin/people/{id}?done={}",
            if status == "active" { "on" } else { "off" }
        )),
        Err(e) if e.status.is_client_error() && e.status != StatusCode::NOT_FOUND => {
            render(
                &state,
                &me,
                id,
                Extra {
                    error: e.message,
                    ..Extra::default()
                },
                e.status,
            )
            .await
        }
        Err(e) => gate::api_problem(e),
    }
}

async fn end_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    SignedIn(me): SignedIn,
    Path((id, sid)): Path<(Uuid, Uuid)>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    match people::revoke_person_session(State(state.clone()), me.clone(), Path((id, sid))).await {
        Ok(_) if sid == me.session_id => gate::see_other("/sign-in"),
        Ok(_) => gate::see_other(&format!("/admin/people/{id}?done=signed-out")),
        Err(e) => api_problem(&state, &me, e).await,
    }
}

#[derive(Template)]
#[template(path = "admin/people/remove.html")]
struct RemovePage {
    shell: Shell,
    id: Uuid,
    name: String,
    title: String,
    button: String,
    back: String,
    content: i64,
    error: String,
}

async fn remove_view(
    state: &AppState,
    me: &CurrentPrincipal,
    id: Uuid,
    error: String,
    status: StatusCode,
) -> Response {
    let row: Option<(String, String, i64)> = match crate::timing::db(
        sqlx::query_as(
            "SELECT pe.name, pe.email,
                    (SELECT count(*) FROM content_item i WHERE i.created_by = pe.id AND i.trashed_at IS NULL
                        AND i.site_id = COALESCE($2::uuid, site_only()))
               FROM person pe WHERE pe.id = $1",
        )
        .bind(id)
        .bind(crate::sites::current())
        .fetch_optional(&state.db),
    )
    .await
    {
        Ok(r) => r,
        Err(e) => return gate::internal(e),
    };
    let Some((name, email, content)) = row else {
        return gate::not_found();
    };
    let name = if name.trim().is_empty() { email } else { name };
    let page = RemovePage {
        shell: gate::shell(state, me)
            .await
            .at(Section::People, "People")
            .crumbs(vec![
                Crumb::link("People", "/admin/people"),
                Crumb::link(name.clone(), format!("/admin/people/{id}")),
                Crumb::here("Remove"),
            ]),
        id,
        title: format!("Remove {name}?"),
        button: format!("Remove {name}"),
        back: format!("/admin/people/{id}"),
        name,
        content,
        error,
    };
    gate::render_status(status, &page)
}

async fn remove_page(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    Path(id): Path<Uuid>,
) -> Response {
    if let Err(r) = manage(&state, &me).await {
        return r;
    }
    if let Err(r) = exists(&state, id).await {
        return r;
    }
    if let Err(r) = gate::require_shared(&state, &me, "Their account").await {
        return r;
    }
    remove_view(&state, &me, id, String::new(), StatusCode::OK).await
}

/// Removes the account: sign-in methods, sessions and roles go; the principal stays, so the
/// audit log and authorship still point somewhere ("A removed person").
async fn remove(
    State(state): State<AppState>,
    headers: HeaderMap,
    SignedIn(me): SignedIn,
    Path(id): Path<Uuid>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    if let Err(r) = manage(&state, &me).await {
        return r;
    }
    if let Err(r) = exists(&state, id).await {
        return r;
    }
    if let Err(r) = gate::require_shared(&state, &me, "Their account").await {
        return r;
    }
    if id == me.id {
        return remove_view(
            &state,
            &me,
            id,
            "You cannot remove your own account. Ask another administrator.".into(),
            StatusCode::CONFLICT,
        )
        .await;
    }
    let last_emergency: bool = crate::timing::db(
        sqlx::query_scalar(
            "SELECT pe.emergency_access AND (SELECT count(*) FROM person x
                                               WHERE x.emergency_access AND x.status = 'active') <= 1
               FROM person pe WHERE pe.id = $1",
        )
        .bind(id)
        .fetch_one(&state.db),
    )
    .await
    .unwrap_or(false);
    if last_emergency {
        return remove_view(
            &state,
            &me,
            id,
            "This is the only person with emergency access. Give it to someone else first, in Settings › Single sign-on.".into(),
            StatusCode::CONFLICT,
        )
        .await;
    }
    let r: Result<(), sqlx::Error> = async {
        let mut tx = crate::timing::db(state.db.begin()).await?;
        let email: String = crate::timing::db(
            sqlx::query_scalar("SELECT email FROM person WHERE id = $1")
                .bind(id)
                .fetch_one(&mut *tx),
        )
        .await?;
        for sql in [
            "DELETE FROM auth_session WHERE principal_id = $1",
            "DELETE FROM principal_role WHERE principal_id = $1",
            "DELETE FROM person WHERE id = $1",
        ] {
            crate::timing::db(sqlx::query(sql).bind(id).execute(&mut *tx)).await?;
        }
        auth_audit::record(
            &mut *tx,
            me.id,
            "person.remove",
            "person",
            id,
            Some(json!({"email": email})),
        )
        .await
        .map_err(|e| sqlx::Error::Protocol(e.message))?;
        crate::timing::db(tx.commit()).await
    }
    .await;
    match r {
        Ok(()) => gate::see_other("/admin/people?removed=1"),
        Err(e) => gate::internal(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn devices() {
        assert_eq!(
            device(
                "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Safari/605.1.15"
            ),
            "Mac, Safari"
        );
        assert_eq!(device(""), "A device");
    }
}
