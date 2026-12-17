//! Single sign-on screens over the OIDC handlers in `crate::auth::oidc`:
//!
//! - T12 Settings › Single sign-on (this file): providers, add or edit one,
//!   test the connection, turn off, remove; the rules; emergency access; and
//!   "Require a second step for all password accounts" (`sign_in` settings).
//!   A saved provider's form also has "Provisioning (SCIM)" (`crate::scim::admin`): the
//!   endpoint address, "Make a token" (shown once), the last sync and recent errors.
//! - P12 People › Role mapping (`mapping`).
//!
//! Every action is a form post that comes back to the page, so nothing needs
//! script. The Copy button copies with script; without it, clicking the
//! address selects it for ⌘C.
use crate::AppState;
use crate::admin::account::form;
use crate::admin::gate::{self, SignedIn};
use crate::auth::{ApiJson, CurrentPrincipal, dev, oidc, permissions};
use crate::manifest::{Auth, Kind, Route, Routes};
use askama::Template;
use axum::{
    Form,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::{get, post},
};
use baseline_ui::{ActionItem, Section, Shell};
use serde::Deserialize;
use uuid::Uuid;

pub mod mapping;

pub const BASE: &str = "/admin/settings/single-sign-on";
const T: &[&str] = &["crates/baseline/templates/admin/sso/providers.html"];
const PROVIDER: &[(&str, &str)] = &[("id", dev::LOADTEST_PROVIDER_ID_STR)];
const NO_SUCH: &[(&str, &str)] = &[("id", "01938a00-0000-7000-8000-0000000000ff")];

pub fn routes(r: Routes) -> Routes {
    const POST: Route = Route {
        auth: Auth::Admin,
        load_test: false, // writes settings
        ..Route::POST
    };
    let r = r
        .add(
            Route {
                path: BASE,
                auth: Auth::Admin,
                templates: T,
                ..Route::GET
            },
            get(page),
        )
        .add(
            Route {
                path: "/admin/settings/single-sign-on/provider",
                auth: Auth::Admin,
                query: "id=01938a00-0000-7000-8000-00000000a002",
                templates: T,
                ..Route::GET
            },
            get(edit_page),
        )
        .add(
            Route {
                path: BASE,
                body: form("name=&issuer_url=&client_id="),
                kind: Kind::Html,
                expect_status: 400,
                templates: T,
                ..POST
            },
            post(create),
        )
        .add(
            Route {
                path: "/admin/settings/single-sign-on/test",
                body: form("issuer_url=https%3A%2F%2Fidp.invalid"),
                kind: Kind::Html,
                expect_status: 200,
                templates: T,
                load_test: false, // calls out to the provider
                ..POST
            },
            post(test_unsaved),
        )
        .add(
            Route {
                path: "/admin/settings/single-sign-on/passwords",
                body: form(""),
                ..POST
            },
            post(save_passwords),
        )
        .add(
            Route {
                path: "/admin/settings/single-sign-on/{id}",
                params: PROVIDER,
                body: form("name=Load+test+provider"),
                ..POST
            },
            post(update),
        )
        .add(
            Route {
                path: "/admin/settings/single-sign-on/{id}/test",
                params: PROVIDER,
                body: form(""),
                load_test: false, // calls out to the provider
                ..POST
            },
            post(test_saved),
        )
        .add(
            Route {
                path: "/admin/settings/single-sign-on/{id}/turn",
                params: PROVIDER,
                body: form("on=false"),
                ..POST
            },
            post(turn),
        )
        .add(
            Route {
                path: "/admin/settings/single-sign-on/{id}/scim-token",
                params: PROVIDER,
                body: form(""),
                kind: Kind::Html,
                expect_status: 201,
                templates: T,
                ..POST
            },
            post(make_scim_token),
        )
        .add(
            Route {
                path: "/admin/settings/single-sign-on/{id}/scim-stop",
                params: PROVIDER,
                body: form(""),
                load_test: false, // stops provisioning
                ..POST
            },
            post(stop_scim),
        )
        .add(
            Route {
                path: "/admin/settings/single-sign-on/{id}/remove",
                params: NO_SUCH,
                body: form(""),
                kind: Kind::Html,
                expect_status: 404,
                ..POST
            },
            post(remove),
        );
    mapping::routes(r)
}

// ---- View ---------------------------------------------------------------------------

pub struct ProviderRow {
    pub id: Uuid,
    pub name: String,
    pub vendor: String,
    pub domains: String,
    pub status: &'static str,
    pub status_label: &'static str,
    pub actions: Vec<ActionItem>,
}

#[derive(Default)]
pub struct EditForm {
    /// `None` while adding.
    pub id: Option<Uuid>,
    pub name: String,
    pub vendor: String,
    pub issuer_url: String,
    pub client_id: String,
    pub secret_hint: String,
    pub secret_set: bool,
    /// A secret typed but not saved yet, kept when the form comes back (after a test).
    pub secret_typed: String,
    pub redirect_url: String,
    pub domains: String,
    pub sso_only: bool,
    pub jit_create: bool,
    pub single_logout: bool,
    /// The last "Test connection": (worked, words).
    pub test: Option<(bool, String)>,
    /// A refused save: the summary at the top of the form and the marked fields.
    pub errors: baseline_ui::FormErrors,
}

impl EditForm {
    pub fn action(&self) -> String {
        match self.id {
            Some(id) => format!("{BASE}/{id}"),
            None => BASE.to_string(),
        }
    }
}

pub struct SideLink {
    pub label: String,
    pub href: String,
    pub current: bool,
    /// The first page of an extension's group: the extension's name, drawn above it under a
    /// 1px rule with the puzzle mark (as in the menu). Empty otherwise.
    pub group: String,
}

/// Settings' own page list (desktop), beside the menu's dropdown: the menu's Settings pages
/// for this shell (Sites only for install administrators), then the pages extensions add under
/// Settings, in the same groups as the menu.
pub fn side_nav(shell: &Shell, current: &str) -> Vec<SideLink> {
    let link = |label: &str, href: String, current: bool| SideLink {
        label: label.to_owned(),
        href,
        current,
        group: String::new(),
    };
    let mut out: Vec<SideLink> = Section::Settings
        .pages()
        .iter()
        .filter(|&&p| shell.shows(Section::Settings, p))
        .map(|&p| link(p, Section::Settings.page_href(p), p == current))
        .collect();
    if shell.sites_page {
        out.push(link(
            baseline_ui::SITES_PAGE,
            format!("{}/sites", baseline_ui::ADMIN),
            current == baseline_ui::SITES_PAGE,
        ));
    }
    for g in shell.groups(Section::Settings) {
        for (i, p) in g.pages.into_iter().enumerate() {
            out.push(SideLink {
                group: if i == 0 {
                    g.title.clone()
                } else {
                    String::new()
                },
                ..link(&p.label, p.href, false)
            });
        }
    }
    out
}

/// "Provisioning (SCIM)" in a saved provider's form: the endpoint, the token, the last sync
/// and recent errors, for this site.
pub struct ScimSection {
    pub provider_id: Uuid,
    pub endpoint: String,
    /// The live token's last four characters; empty before the first.
    pub token_hint: String,
    pub token_made: String,
    pub last_sync: String,
    pub last_change: String,
    /// The provider's agent on the audit log, once there is one.
    pub audit_href: String,
    pub errors: Vec<ScimErrorLine>,
    /// A token just made, shown once.
    pub new_token: String,
    /// The status line: mark kind, words, and a link (the agent's page, when paused).
    pub state_kind: &'static str,
    pub state_label: String,
    pub state_href: String,
    /// "Changes are made by the agent …", once there is one.
    pub agent_name: String,
    pub agent_href: String,
    /// The confirm dialog to show over the page: `new-token` or `stop`; empty for none.
    pub confirm: &'static str,
}

impl ScimSection {
    pub fn base(&self) -> String {
        format!("{BASE}/provider?id={}", self.provider_id)
    }
}

pub struct ScimErrorLine {
    pub when: String,
    pub request: String,
    pub problem: String,
}

/// `None` before install: provisioning is per site, and there is no site yet.
async fn scim_section(
    state: &AppState,
    provider: Uuid,
    new_token: String,
    confirm: &'static str,
) -> Result<Option<ScimSection>, Response> {
    use crate::admin::content::fmt::{ago, when};
    if crate::sites::id(&state.db).await.is_err() {
        return Ok(None);
    }
    let s = crate::scim::admin::status(state, provider)
        .await
        .map_err(gate::api_problem)?;
    let now = chrono::Utc::now();
    let agent_href = s
        .agent_id
        .map(|a| format!("/admin/people/agents/{a}"))
        .unwrap_or_default();
    let (state_kind, state_label, state_href) = if s.agent_status == "suspended" {
        ("archived", "Paused".to_owned(), agent_href.clone())
    } else if s.token_hint.is_none() {
        ("off", "Not set up".to_owned(), String::new())
    } else if s.errors_today > 0 {
        let n = s.errors_today;
        (
            "failed",
            format!("{n} {} today", if n == 1 { "error" } else { "errors" }),
            String::new(),
        )
    } else {
        ("working", "Working".to_owned(), String::new())
    };
    // A confirm only makes sense with a token to replace or stop.
    let confirm = if s.token_hint.is_some() { confirm } else { "" };
    Ok(Some(ScimSection {
        state_kind,
        state_label,
        state_href,
        agent_name: s.agent_name.clone(),
        agent_href,
        confirm,
        provider_id: provider,
        endpoint: s.endpoint,
        token_hint: s.token_hint.unwrap_or_default(),
        // "today, 8:45 pm" inside a sentence.
        token_made: s
            .token_created_at
            .map(|t| {
                let w = when(t, now);
                match w.strip_prefix("Today") {
                    Some(rest) => format!("today{rest}"),
                    None => w,
                }
            })
            .unwrap_or_default(),
        last_sync: match s.last_sync_at {
            Some(t) => ago(t, now),
            None => "Never".into(),
        },
        last_change: match (s.last_change.is_empty(), s.last_change_at) {
            (false, Some(t)) => format!("{}, {}", s.last_change, ago(t, now).to_lowercase()),
            _ => String::new(),
        },
        audit_href: s
            .agent_id
            .map(|a| format!("{}?who={a}", crate::admin::people::audit::BASE))
            .unwrap_or_default(),
        errors: s
            .errors
            .into_iter()
            .map(|e| ScimErrorLine {
                when: when(e.at, now),
                request: format!("{} {}", e.method, e.path),
                problem: format!("{} ({})", e.detail, e.status),
            })
            .collect(),
        new_token,
    }))
}

#[derive(Template)]
#[template(path = "admin/sso/providers.html")]
struct SsoPage {
    shell: Shell,
    side: Vec<SideLink>,
    providers: Vec<ProviderRow>,
    edit: Option<EditForm>,
    confirm_remove: Option<(Uuid, String)>,
    scim: Option<ScimSection>,
    emergency: Vec<String>,
    notice: String,
    error: String,
    require_second_step: bool,
}

fn status(v: &oidc::ProviderView) -> (&'static str, &'static str) {
    match v.status {
        "working" => ("working", "Working"),
        "failing" => ("failed", "Test failed"),
        "untested" => ("draft", "Not tested"),
        _ => ("off", "Off"),
    }
}

fn row(v: &oidc::ProviderView) -> ProviderRow {
    let (status, status_label) = status(v);
    let mut actions = vec![
        ActionItem::link(
            "Edit",
            "pencil",
            &format!("{BASE}/provider?id={}#edit", v.id),
        ),
        ActionItem::post(
            "Test connection",
            "plug-zap",
            &format!("{BASE}/{}/test", v.id),
        ),
    ];
    actions.push(if v.enabled {
        ActionItem::post(
            "Turn off",
            "power",
            &format!("{BASE}/{}/turn?on=false", v.id),
        )
    } else {
        ActionItem::post("Turn on", "power", &format!("{BASE}/{}/turn?on=true", v.id))
    });
    actions.push(
        ActionItem::link(
            "Remove",
            "trash-2",
            &format!("{BASE}?remove={}#remove", v.id),
        )
        .danger(),
    );
    ProviderRow {
        id: v.id,
        name: v.name.clone(),
        vendor: if v.vendor.is_empty() {
            "OpenID Connect".into()
        } else {
            format!("{}, OpenID Connect", v.vendor)
        },
        domains: v.email_domains.join(", "),
        status,
        status_label,
        actions,
    }
}

pub fn edit_form(state: &AppState, v: Option<&oidc::ProviderView>) -> EditForm {
    match v {
        None => EditForm {
            redirect_url: format!("{}/sso/callback", state.auth.config.base()),
            jit_create: false,
            ..EditForm::default()
        },
        Some(v) => EditForm {
            id: Some(v.id),
            name: v.name.clone(),
            vendor: v.vendor.clone(),
            issuer_url: v.issuer_url.clone(),
            client_id: v.client_id.clone(),
            secret_hint: v.client_secret_hint.clone(),
            secret_set: v.client_secret_set,
            secret_typed: String::new(),
            redirect_url: v.redirect_url.clone(),
            domains: v.email_domains.join(", "),
            sso_only: v.sso_only,
            jit_create: v.jit_create,
            single_logout: v.single_logout,
            test: v
                .last_test_at
                .map(|_| (v.status == "working", v.last_test_message.clone())),
            errors: baseline_ui::FormErrors::default(),
        },
    }
}

async fn providers(
    state: &AppState,
    me: &CurrentPrincipal,
) -> Result<Vec<oidc::ProviderView>, Response> {
    match oidc::list_providers(State(state.clone()), me.clone()).await {
        Ok(axum::Json(v)) => serde_json::from_value::<Vec<ViewDe>>(v["providers"].clone())
            .map(|list| list.into_iter().map(ViewDe::into_view).collect())
            .map_err(gate::internal),
        Err(e) => Err(gate::api_problem(e)),
    }
}

/// `ProviderView` only serializes; read it back from the JSON handler's answer.
#[derive(Deserialize)]
struct ViewDe {
    id: Uuid,
    name: String,
    vendor: String,
    issuer_url: String,
    client_id: String,
    client_secret_set: bool,
    client_secret_hint: String,
    redirect_url: String,
    email_domains: Vec<String>,
    enabled: bool,
    sso_only: bool,
    jit_create: bool,
    single_logout: bool,
    scopes: Vec<String>,
    groups_claim: String,
    default_role_id: Option<Uuid>,
    remove_stale_roles: bool,
    status: String,
    last_test_message: String,
    last_test_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl ViewDe {
    fn into_view(self) -> oidc::ProviderView {
        oidc::ProviderView {
            id: self.id,
            name: self.name,
            vendor: self.vendor,
            issuer_url: self.issuer_url,
            client_id: self.client_id,
            client_secret_set: self.client_secret_set,
            client_secret_hint: self.client_secret_hint,
            redirect_url: self.redirect_url,
            email_domains: self.email_domains,
            enabled: self.enabled,
            sso_only: self.sso_only,
            jit_create: self.jit_create,
            single_logout: self.single_logout,
            scopes: self.scopes,
            groups_claim: self.groups_claim,
            default_role_id: self.default_role_id,
            remove_stale_roles: self.remove_stale_roles,
            status: match self.status.as_str() {
                "working" => "working",
                "failing" => "failing",
                "untested" => "untested",
                _ => "off",
            },
            last_test_message: self.last_test_message,
            last_test_at: self.last_test_at,
        }
    }
}

struct Render {
    edit: Option<EditForm>,
    confirm_remove: Option<Uuid>,
    /// A provisioning token just made, shown once.
    scim_token: String,
    /// The provisioning confirm dialog: `new-token` or `stop`.
    scim_confirm: &'static str,
    notice: String,
    error: String,
    status: StatusCode,
}

impl Render {
    fn new() -> Self {
        Render {
            edit: None,
            confirm_remove: None,
            scim_token: String::new(),
            scim_confirm: "",
            notice: String::new(),
            error: String::new(),
            status: StatusCode::OK,
        }
    }
}

async fn render(
    state: &AppState,
    me: &CurrentPrincipal,
    list: Vec<oidc::ProviderView>,
    r: Render,
) -> Response {
    let emergency: Vec<String> = crate::timing::db(
        sqlx::query_scalar(
            "SELECT CASE WHEN name = '' THEN email ELSE name END FROM person
              WHERE emergency_access AND status = 'active' ORDER BY name",
        )
        .fetch_all(&state.db),
    )
    .await
    .unwrap_or_default();
    let confirm_remove = r.confirm_remove.and_then(|id| {
        list.iter()
            .find(|p| p.id == id)
            .map(|p| (p.id, p.name.clone()))
    });
    let scim = match r.edit.as_ref().and_then(|e| e.id) {
        Some(id) => match scim_section(state, id, r.scim_token, r.scim_confirm).await {
            Ok(s) => s,
            Err(res) => return res,
        },
        None => None,
    };
    let shell = gate::shell(state, me)
        .await
        .at(Section::Settings, "Single sign-on");
    let page = SsoPage {
        scim,
        side: side_nav(&shell, "Single sign-on"),
        shell,
        providers: list.iter().map(row).collect(),
        edit: r.edit,
        confirm_remove,
        emergency,
        notice: r.notice,
        error: r.error,
        require_second_step: crate::auth::password::second_step_required(state).await,
    };
    gate::render_status(r.status, &page)
}

// ---- Handlers -------------------------------------------------------------------------

#[derive(Deserialize, Default)]
pub struct PageQuery {
    #[serde(default)]
    remove: Option<Uuid>,
    #[serde(default)]
    new: Option<String>,
    #[serde(default)]
    done: Option<String>,
    #[serde(default)]
    id: Option<Uuid>,
    /// `new-token` or `stop`: the provisioning confirm dialog.
    #[serde(default)]
    scim: Option<String>,
}

async fn admin(state: &AppState, me: &CurrentPrincipal) -> Result<(), Response> {
    gate::require(state, me, permissions::SETTINGS_CHANGE, "Settings").await
}

/// `GET /admin/settings/single-sign-on`: the list; `?new=1` adds a provider.
async fn page(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    Query(q): Query<PageQuery>,
) -> Response {
    if let Err(r) = admin(&state, &me).await {
        return r;
    }
    let list = match providers(&state, &me).await {
        Ok(l) => l,
        Err(r) => return r,
    };
    let mut r = Render::new();
    r.confirm_remove = q.remove;
    if q.new.is_some() {
        r.edit = Some(edit_form(&state, None));
    }
    r.notice = match q.done.as_deref() {
        Some("saved") => "Provider saved.".into(),
        Some("removed") => "Provider removed. People who used it now sign in another way.".into(),
        Some("passwords-on") => {
            "Saved. Everyone who signs in with a password now adds an authenticator app.".into()
        }
        Some("passwords-off") => {
            "Saved. People who sign in with a password may set up a second step later.".into()
        }
        Some("on") => "Provider turned on.".into(),
        Some("off") => {
            "Provider turned off. Its people sign in another way until it is back.".into()
        }
        _ => String::new(),
    };
    render(&state, &me, list, r).await
}

/// `GET /admin/settings/single-sign-on/provider?id=`: the list with one provider open to edit.
async fn edit_page(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    Query(q): Query<PageQuery>,
) -> Response {
    if let Err(r) = admin(&state, &me).await {
        return r;
    }
    let list = match providers(&state, &me).await {
        Ok(l) => l,
        Err(r) => return r,
    };
    let Some(v) = q.id.and_then(|id| list.iter().find(|p| p.id == id)) else {
        return gate::not_found();
    };
    let mut r = Render::new();
    r.edit = Some(edit_form(&state, Some(v)));
    match q.done.as_deref() {
        Some("scim-stopped") => {
            r.notice =
                "Provisioning stopped. The token no longer works; people already added stay.".into()
        }
        _ => r.notice = String::new(),
    }
    r.scim_confirm = match q.scim.as_deref() {
        Some("new-token") => "new-token",
        Some("stop") => "stop",
        _ => "",
    };
    render(&state, &me, list, r).await
}

#[derive(Deserialize, Default)]
pub struct ProviderForm {
    /// Set when testing a saved provider's edited settings.
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    vendor: String,
    #[serde(default)]
    issuer_url: String,
    #[serde(default)]
    client_id: String,
    #[serde(default)]
    client_secret: String,
    #[serde(default)]
    email_domains: String,
    #[serde(default)]
    sso_only: Option<String>,
    #[serde(default)]
    jit_create: Option<String>,
    #[serde(default)]
    single_logout: Option<String>,
}

impl ProviderForm {
    fn domains(&self) -> Vec<String> {
        self.email_domains
            .split([',', ' ', '\n'])
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .map(str::to_string)
            .collect()
    }

    fn input(&self) -> oidc::ProviderInput {
        oidc::ProviderInput {
            name: Some(self.name.clone()),
            vendor: Some(self.vendor.clone()),
            issuer_url: Some(self.issuer_url.clone()),
            client_id: Some(self.client_id.clone()),
            // Blank keeps the saved secret: it is never shown, so it is never sent back.
            client_secret: Some(self.client_secret.clone()).filter(|s| !s.trim().is_empty()),
            email_domains: Some(self.domains()),
            sso_only: Some(self.sso_only.is_some()),
            jit_create: Some(self.jit_create.is_some()),
            single_logout: Some(self.single_logout.is_some()),
            ..oidc::ProviderInput::default()
        }
    }

    /// The form as typed, to show again with a message.
    fn again(&self, state: &AppState, saved: Option<&oidc::ProviderView>) -> EditForm {
        let mut e = edit_form(state, saved);
        e.name = self.name.clone();
        e.vendor = self.vendor.clone();
        e.issuer_url = self.issuer_url.clone();
        e.client_id = self.client_id.clone();
        e.domains = self.email_domains.clone();
        e.secret_typed = self.client_secret.clone();
        e.sso_only = self.sso_only.is_some();
        e.jit_create = self.jit_create.is_some();
        e.single_logout = self.single_logout.is_some();
        e
    }
}

/// Every problem with the form at once, each at its field: the empty required fields (the
/// API stops at the first), then the API's own answer, placed by its code.
fn form_errors(
    f: &ProviderForm,
    adding: bool,
    e: &crate::auth::ApiError,
) -> baseline_ui::FormErrors {
    let mut out = baseline_ui::FormErrors::new();
    if f.name.trim().is_empty() {
        out.add("name", "Give the provider a name.");
    }
    if adding && f.issuer_url.trim().is_empty() {
        out.add(
            "issuer_url",
            "Enter the issuer address, starting with https://.",
        );
    }
    if adding && f.client_id.trim().is_empty() {
        out.add("client_id", "Enter the client ID.");
    }
    let field = match e.code {
        "name_required" => "name",
        "client_id_required" => "client_id",
        "invalid_url" if e.message.contains("issuer") => "issuer_url",
        "invalid_domain" | "domain_taken" => "email_domains",
        _ => "",
    };
    let covered = !field.is_empty() && !out.get(field).is_empty();
    if !covered {
        out.add(field, e.message.clone());
    }
    out.finish()
}

async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    SignedIn(me): SignedIn,
    Form(f): Form<ProviderForm>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    if let Err(r) = admin(&state, &me).await {
        return r;
    }
    if let Err(r) = gate::require_shared(&state, &me, "Single sign-on").await {
        return r;
    }
    let mut input = f.input();
    input.enabled = Some(true);
    match oidc::create_provider(State(state.clone()), me.clone(), ApiJson(input)).await {
        Ok((_, axum::Json(v))) => {
            gate::see_other(&format!("{BASE}/provider?id={}&done=saved#edit", v.id))
        }
        Err(e) if e.status.is_client_error() => {
            let list = match providers(&state, &me).await {
                Ok(l) => l,
                Err(r) => return r,
            };
            let mut r = Render::new();
            let mut edit = f.again(&state, None);
            edit.errors = form_errors(&f, true, &e);
            r.edit = Some(edit);
            r.status = e.status;
            render(&state, &me, list, r).await
        }
        Err(e) => gate::api_problem(e),
    }
}

async fn update(
    State(state): State<AppState>,
    headers: HeaderMap,
    SignedIn(me): SignedIn,
    Path(id): Path<Uuid>,
    Form(f): Form<ProviderForm>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    if let Err(r) = admin(&state, &me).await {
        return r;
    }
    if let Err(r) = gate::require_shared(&state, &me, "Single sign-on").await {
        return r;
    }
    let mut input = f.input();
    // A partial post (the load test, or a script) changes only what it sends.
    if f.issuer_url.is_empty() {
        input.issuer_url = None;
    }
    if f.client_id.is_empty() {
        input.client_id = None;
    }
    if f.email_domains.is_empty() && f.issuer_url.is_empty() {
        input.email_domains = None;
    }
    match oidc::update_provider(State(state.clone()), me.clone(), Path(id), ApiJson(input)).await {
        Ok(_) => gate::see_other(&format!("{BASE}?done=saved")),
        Err(e) if e.status.is_client_error() && e.status != StatusCode::NOT_FOUND => {
            let list = match providers(&state, &me).await {
                Ok(l) => l,
                Err(r) => return r,
            };
            let saved = list.iter().find(|p| p.id == id);
            let mut r = Render::new();
            let mut edit = f.again(&state, saved);
            edit.errors = form_errors(&f, false, &e);
            r.edit = Some(edit);
            r.status = e.status;
            render(&state, &me, list, r).await
        }
        Err(e) => gate::api_problem(e),
    }
}

/// `POST …/{id}/test`: test the saved settings; the result shows in the form.
async fn test_saved(
    State(state): State<AppState>,
    headers: HeaderMap,
    SignedIn(me): SignedIn,
    Path(id): Path<Uuid>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    if let Err(r) = admin(&state, &me).await {
        return r;
    }
    match oidc::test_provider(State(state.clone()), me, Path(id)).await {
        Ok(_) => gate::see_other(&format!("{BASE}/provider?id={id}#test-result")),
        Err(e) => gate::api_problem(e),
    }
}

/// `POST …/test`: test the issuer typed into an unsaved form, and show the form again.
async fn test_unsaved(
    State(state): State<AppState>,
    headers: HeaderMap,
    SignedIn(me): SignedIn,
    Form(f): Form<ProviderForm>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    if let Err(r) = admin(&state, &me).await {
        return r;
    }
    let list = match providers(&state, &me).await {
        Ok(l) => l,
        Err(r) => return r,
    };
    let result = oidc::test_unsaved(
        State(state.clone()),
        me.clone(),
        ApiJson(oidc::TestInput {
            issuer_url: f.issuer_url.clone(),
        }),
    )
    .await;
    let saved =
        f.id.parse::<Uuid>()
            .ok()
            .and_then(|id| list.iter().find(|p| p.id == id));
    let mut edit = f.again(&state, saved);
    let mut r = Render::new();
    match result {
        Ok(axum::Json(t)) => edit.test = Some((t.ok, t.message)),
        // The address itself is wrong (empty, or not a web address): that is a mistake in the
        // form, so it follows the form rule (summary linking to Issuer address, the mark and
        // message there, everything typed kept), not a connection result.
        Err(e) if e.status.is_client_error() => {
            let mut out = baseline_ui::FormErrors::new();
            out.add(
                "issuer_url",
                if f.issuer_url.trim().is_empty() {
                    "Enter the issuer address, starting with https://.".to_owned()
                } else {
                    e.message
                },
            );
            edit.errors = out.finish();
            r.status = StatusCode::UNPROCESSABLE_ENTITY;
        }
        Err(e) => edit.test = Some((false, e.message)),
    }
    r.edit = Some(edit);
    render(&state, &me, list, r).await
}

#[derive(Deserialize)]
pub struct TurnQuery {
    #[serde(default)]
    on: Option<bool>,
}

async fn turn(
    State(state): State<AppState>,
    headers: HeaderMap,
    SignedIn(me): SignedIn,
    Path(id): Path<Uuid>,
    Query(q): Query<TurnQuery>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    if let Err(r) = admin(&state, &me).await {
        return r;
    }
    if let Err(r) = gate::require_shared(&state, &me, "Single sign-on").await {
        return r;
    }
    let on = q.on.unwrap_or(false);
    let input = oidc::ProviderInput {
        enabled: Some(on),
        ..oidc::ProviderInput::default()
    };
    match oidc::update_provider(State(state.clone()), me, Path(id), ApiJson(input)).await {
        Ok(_) => gate::see_other(&format!("{BASE}?done={}", if on { "on" } else { "off" })),
        Err(e) => gate::api_problem(e),
    }
}

#[derive(Deserialize, Default)]
pub struct PasswordsForm {
    #[serde(default)]
    require_second_step: Option<String>,
}

/// `POST …/passwords`: "Require a second step for all password accounts" (the `sign_in`
/// settings page, as `settings.update` changes it).
async fn save_passwords(
    State(state): State<AppState>,
    headers: HeaderMap,
    SignedIn(me): SignedIn,
    Form(f): Form<PasswordsForm>,
) -> Response {
    use crate::admin::settings::store::{self, SignIn};
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    if let Err(r) = admin(&state, &me).await {
        return r;
    }
    if let Err(r) = gate::require_shared(&state, &me, "Single sign-on").await {
        return r;
    }
    let on = f.require_second_step.is_some();
    let v = SignIn {
        require_second_step: on,
    };
    if let Err(e) = store::put(&state.db, &v, me.id).await {
        return gate::internal(e);
    }
    crate::checks::activity::log(
        &state.db,
        crate::checks::activity::Level::Info,
        "Settings",
        &format!(
            "{} turned {} \"Require a second step for all password accounts\".",
            me.name,
            if on { "on" } else { "off" }
        ),
    )
    .await;
    gate::see_other(&format!(
        "{BASE}?done={}",
        if on { "passwords-on" } else { "passwords-off" }
    ))
}

/// `POST …/{id}/scim-token`: a new provisioning token for this site, shown once on the
/// provider's form this answers with.
async fn make_scim_token(
    State(state): State<AppState>,
    headers: HeaderMap,
    SignedIn(me): SignedIn,
    Path(id): Path<Uuid>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    if let Err(r) = admin(&state, &me).await {
        return r;
    }
    let token =
        match crate::scim::admin::make_token(State(state.clone()), me.clone(), Path(id)).await {
            Ok((_, axum::Json(v))) => v["token"].as_str().unwrap_or_default().to_owned(),
            Err(e) => return gate::api_problem(e),
        };
    let list = match providers(&state, &me).await {
        Ok(l) => l,
        Err(r) => return r,
    };
    let Some(v) = list.iter().find(|p| p.id == id) else {
        return gate::not_found();
    };
    let mut r = Render::new();
    r.edit = Some(edit_form(&state, Some(v)));
    r.scim_token = token;
    r.notice = "Provisioning token made. The one before no longer works.".into();
    r.status = StatusCode::CREATED;
    render(&state, &me, list, r).await
}

/// `POST …/{id}/scim-stop`: stops provisioning on this site (the token stops working).
async fn stop_scim(
    State(state): State<AppState>,
    headers: HeaderMap,
    SignedIn(me): SignedIn,
    Path(id): Path<Uuid>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    if let Err(r) = admin(&state, &me).await {
        return r;
    }
    match crate::scim::admin::stop(State(state.clone()), me, Path(id)).await {
        Ok(_) => gate::see_other(&format!("{BASE}/provider?id={id}&done=scim-stopped#scim")),
        Err(e) => gate::api_problem(e),
    }
}

async fn remove(
    State(state): State<AppState>,
    headers: HeaderMap,
    SignedIn(me): SignedIn,
    Path(id): Path<Uuid>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    if let Err(r) = admin(&state, &me).await {
        return r;
    }
    if let Err(r) = gate::require_shared(&state, &me, "Single sign-on").await {
        return r;
    }
    match oidc::delete_provider(State(state.clone()), me, Path(id)).await {
        Ok(_) => gate::see_other(&format!("{BASE}?done=removed")),
        Err(e) => gate::api_problem(e),
    }
}
