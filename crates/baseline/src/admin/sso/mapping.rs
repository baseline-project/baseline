//! P12 People › Role mapping: provider groups to roles and departments, the
//! role when no rule matches, removing roles when a group is left, and
//! "Check a person". Over `oidc::get_mapping`, `put_mapping` and `check_person`.
//!
//! Rule changes (add, edit, move, remove) save at once; "Save mapping" saves
//! the claim, the default role and the "when groups change" switch.
use crate::AppState;
use crate::admin::account::form;
use crate::admin::gate::{self, SignedIn};
use crate::auth::{ApiJson, CurrentPrincipal, dev, mapping, oidc, permissions};
use crate::manifest::{Auth, Kind, Route, Routes};
use askama::Template;
use axum::{
    Form,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::{get, post},
};
use baseline_ui::{ActionItem, Choice, Section, Shell};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

pub const BASE: &str = "/admin/people/role-mapping";
const T: &[&str] = &["crates/baseline/templates/admin/sso/mapping.html"];
const PROVIDER: &[(&str, &str)] = &[("id", dev::LOADTEST_PROVIDER_ID_STR)];

pub fn routes(r: Routes) -> Routes {
    r.add(
        Route {
            path: BASE,
            auth: Auth::Admin,
            query: "provider=01938a00-0000-7000-8000-00000000a002&check=loadtest-admin%40baseline.invalid",
            templates: T,
            ..Route::GET
        },
        get(page),
    )
    .add(
        Route {
            path: "/admin/people/role-mapping/{id}",
            params: PROVIDER,
            auth: Auth::Admin,
            body: form("groups_claim=groups&default_role=&remove_stale=on"),
            load_test: false, // writes settings
            ..Route::POST
        },
        post(save),
    )
    .add(
        Route {
            path: "/admin/people/role-mapping/{id}/rules",
            params: PROVIDER,
            auth: Auth::Admin,
            query: "op=up&index=99",
            body: form(""),
            kind: Kind::Html,
            expect_status: 400,
            load_test: false, // writes settings
            ..Route::POST
        },
        post(rule),
    )
}

pub struct RuleRow {
    pub index: usize,
    pub group: String,
    pub role_id: Uuid,
    pub role: String,
    pub departments: String,
    pub people: i64,
    pub actions: Vec<ActionItem>,
}

pub struct CheckView {
    pub email: String,
    pub access: bool,
    pub summary: String,
    pub groups: String,
    pub roles: String,
    pub person: String,
}

#[derive(Template)]
#[template(path = "admin/sso/mapping.html")]
struct MappingPage {
    shell: Shell,
    providers: Vec<Choice>,
    provider: Option<Uuid>,
    groups_claim: String,
    rules: Vec<RuleRow>,
    roles: Vec<Choice>,
    default_roles: Vec<Choice>,
    remove_stale: bool,
    edit: Option<usize>,
    adding: bool,
    check: Option<CheckView>,
    check_email: String,
    notice: String,
    error: String,
}

impl MappingPage {
    fn is_editing(&self, i: &usize) -> bool {
        self.edit == Some(*i)
    }

    fn role_choices(&self, selected: &Uuid) -> Vec<Choice> {
        self.roles
            .iter()
            .map(|c| Choice {
                selected: c.value == selected.to_string(),
                ..c.clone()
            })
            .collect()
    }
}

#[derive(Deserialize, Default)]
pub struct PageQuery {
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    edit: Option<usize>,
    #[serde(default)]
    add: Option<String>,
    #[serde(default)]
    check: Option<String>,
    #[serde(default)]
    done: Option<String>,
}

fn here(provider: Uuid) -> String {
    format!("{BASE}?provider={provider}")
}

fn departments(list: &[String]) -> String {
    if list.is_empty() {
        "All".into()
    } else {
        list.join(", ")
    }
}

/// "Editor for Public Works and Parks. Reviewer for all departments."
fn roles_sentence(roles: &[Value]) -> String {
    roles
        .iter()
        .map(|r| {
            let name = r["role_name"].as_str().unwrap_or("A role");
            let deps: Vec<&str> = r["departments"]
                .as_array()
                .map(|a| a.iter().filter_map(|d| d.as_str()).collect())
                .unwrap_or_default();
            match deps.as_slice() {
                [] => format!("{name} for all departments."),
                [one] => format!("{name} for {one}."),
                [rest @ .., last] => format!("{name} for {} and {last}.", rest.join(", ")),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

struct Extra {
    notice: String,
    error: String,
    status: StatusCode,
    edit: Option<usize>,
    adding: bool,
}

async fn render(
    state: &AppState,
    me: &CurrentPrincipal,
    provider: Option<Uuid>,
    check_email: Option<String>,
    x: Extra,
) -> Response {
    let providers: Vec<(Uuid, String)> = match crate::timing::db(
        sqlx::query_as("SELECT id, name FROM oidc_provider ORDER BY name").fetch_all(&state.db),
    )
    .await
    {
        Ok(p) => p,
        Err(e) => return gate::internal(e),
    };
    let provider = provider
        .filter(|id| providers.iter().any(|(p, _)| p == id))
        .or_else(|| providers.first().map(|(id, _)| *id));
    let roles: Vec<(Uuid, String)> = match crate::timing::db(
        sqlx::query_as("SELECT id, name FROM role ORDER BY name").fetch_all(&state.db),
    )
    .await
    {
        Ok(r) => r,
        Err(e) => return gate::internal(e),
    };
    let mut page = MappingPage {
        shell: gate::shell(state, me)
            .await
            .at(Section::People, "Role mapping"),
        providers: providers
            .iter()
            .map(|(id, name)| Choice::new(&id.to_string(), name, "", Some(*id) == provider))
            .collect(),
        provider,
        groups_claim: "groups".into(),
        rules: vec![],
        roles: roles
            .iter()
            .map(|(id, name)| Choice::new(&id.to_string(), name, "", false))
            .collect(),
        default_roles: vec![],
        remove_stale: true,
        edit: x.edit,
        adding: x.adding,
        check: None,
        check_email: check_email.clone().unwrap_or_default(),
        notice: x.notice,
        error: x.error,
    };
    if let Some(id) = provider {
        let m = match oidc::get_mapping(State(state.clone()), me.clone(), Path(id)).await {
            Ok(axum::Json(v)) => v,
            Err(e) => return gate::api_problem(e),
        };
        page.groups_claim = m["groups_claim"].as_str().unwrap_or("groups").into();
        page.remove_stale = m["remove_stale_roles"].as_bool().unwrap_or(true);
        let default = m["default_role_id"].as_str().unwrap_or("").to_string();
        page.default_roles = std::iter::once(Choice::new("", "No access", "", default.is_empty()))
            .chain(roles.iter().map(|(rid, name)| {
                Choice::new(&rid.to_string(), name, "", rid.to_string() == default)
            }))
            .collect();
        let rules = m["rules"].as_array().cloned().unwrap_or_default();
        let n = rules.len();
        page.rules = rules
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let deps: Vec<String> = r["departments"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|d| d.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                let mut actions = vec![ActionItem::link(
                    "Edit",
                    "pencil",
                    &format!("{BASE}?provider={id}&edit={i}#rule-{i}"),
                )];
                if i > 0 {
                    actions.push(ActionItem::post(
                        "Move up",
                        "arrow-up",
                        &format!("{BASE}/{id}/rules?op=up&index={i}"),
                    ));
                }
                if i + 1 < n {
                    actions.push(ActionItem::post(
                        "Move down",
                        "arrow-down",
                        &format!("{BASE}/{id}/rules?op=down&index={i}"),
                    ));
                }
                actions.push(
                    ActionItem::post(
                        "Remove",
                        "trash-2",
                        &format!("{BASE}/{id}/rules?op=remove&index={i}"),
                    )
                    .danger(),
                );
                RuleRow {
                    index: i,
                    group: r["group"].as_str().unwrap_or_default().into(),
                    role_id: r["role_id"]
                        .as_str()
                        .and_then(|s| s.parse().ok())
                        .unwrap_or_default(),
                    role: r["role_name"].as_str().unwrap_or_default().into(),
                    departments: departments(&deps),
                    people: r["people"].as_i64().unwrap_or(0),
                    actions,
                }
            })
            .collect();
        if let Some(email) = check_email.filter(|e| !e.trim().is_empty()) {
            let res = oidc::check_person(
                State(state.clone()),
                me.clone(),
                Path(id),
                ApiJson(oidc::CheckInput {
                    email: email.clone(),
                    groups: None,
                    rules: None,
                    default_role_id: None,
                }),
            )
            .await;
            page.check = Some(match res {
                Ok(axum::Json(v)) => {
                    let groups: Vec<&str> = v["groups"]
                        .as_array()
                        .map(|a| a.iter().filter_map(|g| g.as_str()).collect())
                        .unwrap_or_default();
                    let roles = v["roles"].as_array().cloned().unwrap_or_default();
                    CheckView {
                        email: email.clone(),
                        access: v["access"].as_bool().unwrap_or(false),
                        summary: v["summary"].as_str().unwrap_or_default().into(),
                        groups: if groups.is_empty() {
                            "No groups from the last sign-in through this provider.".into()
                        } else {
                            format!("Groups: {}", groups.join(", "))
                        },
                        roles: if v["used_default"].as_bool().unwrap_or(false) {
                            format!(
                                "No rule matches, so the default: {}",
                                roles_sentence(&roles)
                            )
                        } else {
                            roles_sentence(&roles)
                        },
                        person: v["person"]["name"].as_str().unwrap_or_default().into(),
                    }
                }
                Err(e) => CheckView {
                    email,
                    access: false,
                    summary: e.message,
                    groups: String::new(),
                    roles: String::new(),
                    person: String::new(),
                },
            });
        }
    }
    gate::render_status(x.status, &page)
}

async fn admin(state: &AppState, me: &CurrentPrincipal) -> Result<(), Response> {
    gate::require(state, me, permissions::SETTINGS_CHANGE, "Role mapping").await
}

/// `GET /admin/people/role-mapping?provider=&edit=&add=&check=`.
async fn page(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    Query(q): Query<PageQuery>,
) -> Response {
    if let Err(r) = admin(&state, &me).await {
        return r;
    }
    let provider = q.provider.as_deref().and_then(|p| p.parse().ok());
    let notice = match q.done.as_deref() {
        Some("saved") => "Mapping saved. It applies at each person's next sign-in.",
        Some("rule") => "Rule saved. It applies at each person's next sign-in.",
        Some("removed") => "Rule removed.",
        Some("moved") => "Rule moved.",
        _ => "",
    };
    render(
        &state,
        &me,
        provider,
        q.check,
        Extra {
            notice: notice.into(),
            error: String::new(),
            status: StatusCode::OK,
            edit: q.edit,
            adding: q.add.is_some(),
        },
    )
    .await
}

#[derive(Deserialize)]
pub struct SaveForm {
    #[serde(default)]
    groups_claim: String,
    #[serde(default)]
    default_role: String,
    #[serde(default)]
    remove_stale: Option<String>,
}

/// `POST …/{id}`: "Save mapping". Keeps the rules as they are.
async fn save(
    State(state): State<AppState>,
    headers: HeaderMap,
    SignedIn(me): SignedIn,
    Path(id): Path<Uuid>,
    Form(f): Form<SaveForm>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    if let Err(r) = admin(&state, &me).await {
        return r;
    }
    let m = match mapping::load(&state.db, id).await {
        Ok(Some(m)) => m,
        Ok(None) => return gate::not_found(),
        Err(e) => return gate::internal(e),
    };
    let input = oidc::MappingInput {
        groups_claim: Some(f.groups_claim),
        default_role_id: f.default_role.parse().ok(),
        remove_stale_roles: f.remove_stale.is_some(),
        rules: m.rules,
    };
    match oidc::put_mapping(State(state.clone()), me.clone(), Path(id), ApiJson(input)).await {
        Ok(_) => gate::see_other(&format!("{}&done=saved", here(id))),
        Err(e) => failed(&state, &me, id, e, None, false).await,
    }
}

async fn failed(
    state: &AppState,
    me: &CurrentPrincipal,
    id: Uuid,
    e: crate::auth::ApiError,
    edit: Option<usize>,
    adding: bool,
) -> Response {
    if !e.status.is_client_error() || e.status == StatusCode::NOT_FOUND {
        return gate::api_problem(e);
    }
    if e.code == "install_admin_only" {
        return gate::shared_forbidden(state, me, "The provider's sign-in settings").await;
    }
    render(
        state,
        me,
        Some(id),
        None,
        Extra {
            notice: String::new(),
            error: e.message,
            status: e.status,
            edit,
            adding,
        },
    )
    .await
}

#[derive(Deserialize)]
pub struct RuleQuery {
    #[serde(default)]
    op: String,
    #[serde(default)]
    index: Option<usize>,
}

#[derive(Deserialize, Default)]
pub struct RuleForm {
    #[serde(default)]
    group: String,
    #[serde(default)]
    role: String,
    #[serde(default)]
    departments: String,
}

/// `POST …/{id}/rules?op=add|save|up|down|remove&index=`: change one rule and save.
async fn rule(
    State(state): State<AppState>,
    headers: HeaderMap,
    SignedIn(me): SignedIn,
    Path(id): Path<Uuid>,
    Query(q): Query<RuleQuery>,
    Form(f): Form<RuleForm>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    if let Err(r) = admin(&state, &me).await {
        return r;
    }
    let m = match mapping::load(&state.db, id).await {
        Ok(Some(m)) => m,
        Ok(None) => return gate::not_found(),
        Err(e) => return gate::internal(e),
    };
    let mut rules = m.rules;
    let n = rules.len();
    let bad = |msg: &str| crate::auth::ApiError::bad_request("invalid_rule", msg.to_string());
    let typed = || -> Result<mapping::Rule, crate::auth::ApiError> {
        let role_id = f
            .role
            .parse()
            .map_err(|_| bad("Choose the role this group gets."))?;
        Ok(mapping::Rule {
            group: f.group.trim().to_string(),
            role_id,
            departments: f
                .departments
                .split(',')
                .map(str::trim)
                .filter(|d| !d.is_empty() && !d.eq_ignore_ascii_case("all"))
                .map(str::to_string)
                .collect(),
        })
    };
    let (done, edit, adding) = match (q.op.as_str(), q.index) {
        ("add", _) => match typed() {
            Ok(r) => {
                rules.push(r);
                ("rule", None, true)
            }
            Err(e) => return failed(&state, &me, id, e, None, true).await,
        },
        ("save", Some(i)) if i < n => match typed() {
            Ok(r) => {
                rules[i] = r;
                ("rule", Some(i), false)
            }
            Err(e) => return failed(&state, &me, id, e, Some(i), false).await,
        },
        ("up", Some(i)) if i > 0 && i < n => {
            rules.swap(i, i - 1);
            ("moved", None, false)
        }
        ("down", Some(i)) if i + 1 < n => {
            rules.swap(i, i + 1);
            ("moved", None, false)
        }
        ("remove", Some(i)) if i < n => {
            rules.remove(i);
            ("removed", None, false)
        }
        _ => {
            return failed(
                &state,
                &me,
                id,
                bad("That rule has changed since this page loaded. Try again."),
                None,
                false,
            )
            .await;
        }
    };
    let input = oidc::MappingInput {
        groups_claim: None,
        default_role_id: m.default_role_id,
        remove_stale_roles: m.remove_stale_roles,
        rules,
    };
    match oidc::put_mapping(State(state.clone()), me.clone(), Path(id), ApiJson(input)).await {
        Ok(_) => gate::see_other(&format!("{}&done={done}", here(id))),
        Err(e) => failed(&state, &me, id, e, edit, adding).await,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn check_reads_as_a_sentence() {
        let roles = vec![
            json!({"role_name": "Editor", "departments": ["Public Works", "Parks"]}),
            json!({"role_name": "Reviewer", "departments": []}),
        ];
        assert_eq!(
            super::roles_sentence(&roles),
            "Editor for Public Works and Parks. Reviewer for all departments."
        );
    }
}
