//! G01 sign in: work email first, then single sign-on, a passkey or a password;
//! the password is always followed by the second step.
use super::{carry_cookies, clear_step, form, read_step, to_second_step, with_status};
use crate::AppState;
use crate::admin::gate::{self, Site};
use crate::auth::{
    ApiJson, CurrentPrincipal, oidc, password, people,
    session::{ClientInfo, challenge},
};
use crate::manifest::{Kind, Route, Routes};
use askama::Template;
use axum::{
    Form,
    extract::{Query, State},
    http::{HeaderMap, header},
    response::Response,
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::Value;

const T_SIGN_IN: &[&str] = &[
    "crates/baseline/templates/admin/account/sign_in.html",
    "crates/baseline/templates/admin/account/providers.html",
];
const T_LOCAL: &[&str] = &[
    "crates/baseline/templates/admin/account/sign_in_local.html",
    "crates/baseline/templates/admin/account/providers.html",
];
const T_SECOND: &[&str] = &["crates/baseline/templates/admin/account/second_step.html"];

pub fn routes(r: Routes) -> Routes {
    r.add(
        Route {
            path: "/sign-in",
            templates: T_SIGN_IN,
            ..Route::GET
        },
        get(page),
    )
    .add(
        Route {
            path: "/sign-in",
            body: form("email=someone%40example.org"),
            // Draws the passkey-or-password page itself, so the email stays out of addresses.
            kind: Kind::Html,
            expect_status: 200,
            templates: T_LOCAL,
            ..Route::POST
        },
        post(continue_with_email),
    )
    .add(
        Route {
            path: "/sign-in/local",
            query: "email=someone%40example.org",
            templates: T_LOCAL,
            ..Route::GET
        },
        get(local_page),
    )
    .add(
        Route {
            path: "/sign-in/local",
            body: form("email=nobody%40example.org&password=not+the+password"),
            kind: Kind::Html,
            expect_status: 401,
            templates: T_LOCAL,
            // Argon2id takes ~50ms on purpose; outside the 15ms budget by design.
            load_test: false,
            ..Route::POST
        },
        post(local_password),
    )
    .add(
        Route {
            path: "/sign-in/second-step",
            templates: T_SECOND,
            // Without a password step in progress it sends you back to sign in.
            kind: Kind::Redirect,
            expect_status: 303,
            ..Route::GET
        },
        get(second_step_page),
    )
    .add(
        Route {
            path: "/sign-in/second-step",
            body: form("code=000000"),
            ..Route::POST
        },
        post(second_step),
    )
    .add(
        Route {
            path: "/sign-out",
            load_test: false, // would end the load test's own session
            ..Route::POST
        },
        post(sign_out),
    )
}

// ---- Providers and messages -----------------------------------------------------------

pub struct ProviderButton {
    pub name: String,
    pub href: String,
}

/// Enabled providers, as "Sign in with …" buttons that come back to `next`.
pub async fn provider_buttons(state: &AppState, next: &str) -> Vec<ProviderButton> {
    let rows: Vec<(uuid::Uuid, String)> = crate::timing::db(
        sqlx::query_as("SELECT id, name FROM oidc_provider WHERE enabled ORDER BY name")
            .fetch_all(&state.db),
    )
    .await
    .unwrap_or_default();
    rows.into_iter()
        .map(|(id, name)| ProviderButton {
            href: if next == gate::DEFAULT_NEXT {
                format!("/api/v1/auth/oidc/{id}/start")
            } else {
                format!("/api/v1/auth/oidc/{id}/start?return_to={}", gate::enc(next))
            },
            name,
        })
        .collect()
}

/// Plain words for `/sign-in?sso_error=<code>`.
pub fn sso_message(code: &str) -> &'static str {
    match code {
        "no_account" => {
            "You do not have an account here yet. Ask an administrator for an invitation."
        }
        "no_access" => {
            "You signed in with your organization, but none of your groups gives access to this site. Ask an administrator."
        }
        "account_suspended" => "This account is turned off. Ask an administrator.",
        "provider_off" | "provider_missing" => {
            "That way of signing in is turned off. Use another way, or ask an administrator."
        }
        "provider_unreachable" => {
            "Baseline could not reach your organization's sign-in service. Try again in a minute."
        }
        "state_mismatch" | "state_expired" | "state_missing" | "code_missing" => {
            "That sign-in took too long or started in another browser. Start again."
        }
        "provider_error" => "Your organization's sign-in service said no. Try again.",
        "email_not_verified" | "no_email" => {
            "Your organization did not confirm your email address, so Baseline cannot sign you in."
        }
        "domain_not_claimed" => {
            "Your email's domain does not sign in through that provider. Use your work email."
        }
        _ => "Single sign-on did not work. Try again, or ask an administrator.",
    }
}

// ---- G01: work email first -----------------------------------------------------

#[derive(Deserialize, Default)]
pub struct PageQuery {
    #[serde(default)]
    next: Option<String>,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    sso_error: Option<String>,
    #[serde(default)]
    expired: Option<String>,
    #[serde(default)]
    signed_out: Option<String>,
}

pub struct Hint {
    pub domain: String,
    pub provider: String,
}

#[derive(Template)]
#[template(path = "admin/account/sign_in.html")]
struct SignInPage {
    site: Site,
    email: String,
    next: String,
    error: String,
    notice: String,
    hint: Option<Hint>,
    providers: Vec<ProviderButton>,
    local_href: String,
}

/// The passkey-or-password page, carrying `next` but never the email (see `continue_with_email`).
fn local_href(next: &str) -> String {
    let mut q = url::form_urlencoded::Serializer::new(String::new());
    if next != gate::DEFAULT_NEXT {
        q.append_pair("next", next);
    }
    let q = q.finish();
    if q.is_empty() {
        "/sign-in/local".into()
    } else {
        format!("/sign-in/local?{q}")
    }
}

async fn hint_for(state: &AppState, email: &str) -> Option<Hint> {
    let p = oidc::provider_for_email(&state.db, email).await.ok()??;
    Some(Hint {
        domain: oidc::email_domain(email).unwrap_or_default(),
        provider: if p.vendor.is_empty() {
            p.name
        } else {
            format!("{} ({})", p.name, p.vendor)
        },
    })
}

async fn render_sign_in(
    state: &AppState,
    email: String,
    next: String,
    error: String,
    notice: String,
) -> Response {
    let hint = if email.contains('@') {
        hint_for(state, &email).await
    } else {
        None
    };
    let page = SignInPage {
        site: gate::site(state).await,
        providers: provider_buttons(state, &next).await,
        local_href: local_href(&next),
        email,
        next,
        error,
        notice,
        hint,
    };
    gate::render(&page)
}

/// `GET /sign-in`. Signed in already: straight on to `next`.
async fn page(
    State(state): State<AppState>,
    me: Option<CurrentPrincipal>,
    Query(q): Query<PageQuery>,
) -> Response {
    let next = gate::next_or_default(q.next.as_deref());
    if me.is_some() {
        return gate::see_other(&next);
    }
    let error = match (&q.sso_error, &q.expired) {
        (Some(code), _) => sso_message(code).to_string(),
        (None, Some(_)) => "That sign-in step expired. Start again.".to_string(),
        _ => String::new(),
    };
    let notice = if q.signed_out.is_some() {
        "You are signed out.".to_string()
    } else {
        String::new()
    };
    render_sign_in(&state, q.email.unwrap_or_default(), next, error, notice).await
}

#[derive(Deserialize)]
pub struct EmailForm {
    #[serde(default)]
    email: String,
    #[serde(default)]
    next: Option<String>,
}

/// `POST /sign-in`: the same lookup as `POST /api/v1/auth/start`. A claimed
/// domain goes straight to its provider; anything else to passkey or password.
async fn continue_with_email(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(f): Form<EmailForm>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    let next = gate::next_or_default(f.next.as_deref());
    let email = f.email.trim().to_string();
    let started = oidc::start(
        State(state.clone()),
        ApiJson(oidc::StartInput {
            email: email.clone(),
            return_to: Some(next.clone()),
        }),
    )
    .await;
    match started {
        Ok(axum::Json(v)) if v["method"] == "sso" => {
            gate::see_other(v["redirect_url"].as_str().unwrap_or("/sign-in"))
        }
        // Drawn here, not redirected to: an address with the email in it would leave it in
        // access logs and browser history.
        Ok(_) => render_local(&state, email.to_lowercase(), next, String::new(), false).await,
        Err(e) => with_status(
            e.status,
            render_sign_in(&state, email, next, e.message, String::new()).await,
        ),
    }
}

// ---- G01, local: a passkey, or a password -------------------------------------------

#[derive(Template)]
#[template(path = "admin/account/sign_in_local.html")]
struct LocalPage {
    site: Site,
    email: String,
    next: String,
    /// A refused password: the summary at the top and the marked field.
    errors: baseline_ui::FormErrors,
    open_password: bool,
    providers: Vec<ProviderButton>,
    change_href: String,
}

async fn render_local(
    state: &AppState,
    email: String,
    next: String,
    error: String,
    open_password: bool,
) -> Response {
    let change_href = if next == gate::DEFAULT_NEXT {
        "/sign-in".to_string()
    } else {
        gate::sign_in_url(&next)
    };
    let mut errors = baseline_ui::FormErrors::new();
    if !error.is_empty() {
        // Throttling and the like are about the attempt, not a field.
        let field = if error.contains("password") {
            "password"
        } else {
            ""
        };
        errors.add(field, error);
    }
    let errors = baseline_ui::FormErrors {
        title: "You are not signed in.".into(),
        ..errors
    }
    .then("Try again, or", "reset access", "/reset");
    let page = LocalPage {
        site: gate::site(state).await,
        providers: provider_buttons(state, &next).await,
        email,
        next,
        errors,
        open_password,
        change_href,
    };
    gate::render(&page)
}

/// `GET /sign-in/local?email=`.
async fn local_page(
    State(state): State<AppState>,
    me: Option<CurrentPrincipal>,
    Query(q): Query<PageQuery>,
) -> Response {
    let next = gate::next_or_default(q.next.as_deref());
    if me.is_some() {
        return gate::see_other(&next);
    }
    let email = q.email.unwrap_or_default();
    // An SSO-only domain cannot use a passkey or password: say so before they try.
    let error = match oidc::refuse_if_sso_only(&state.db, &email).await {
        Err(e) if !email.is_empty() => e.message,
        _ => String::new(),
    };
    render_local(&state, email, next, error, false).await
}

#[derive(Deserialize)]
pub struct PasswordForm {
    #[serde(default)]
    email: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    next: Option<String>,
}

/// `POST /sign-in/local`: `password::sign_in`, then the second step.
async fn local_password(
    State(state): State<AppState>,
    headers: HeaderMap,
    client: ClientInfo,
    Form(f): Form<PasswordForm>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    let next = gate::next_or_default(f.next.as_deref());
    let res = password::sign_in(
        State(state.clone()),
        client,
        ApiJson(password::SignInInput {
            email: f.email.clone(),
            password: f.password,
        }),
    )
    .await;
    match res {
        Ok(axum::Json(v)) => to_second_step(&state, &v, &next),
        Err(e) => with_status(
            e.status,
            render_local(&state, f.email.trim().to_string(), next, e.message, true).await,
        ),
    }
}

// ---- The second step: a code from the app, or a recovery code ---------------------------

#[derive(Template)]
#[template(path = "admin/account/second_step.html")]
struct SecondStepPage {
    site: Site,
    next: String,
    error: String,
    recovery: bool,
}

#[derive(Deserialize)]
pub struct NextQuery {
    #[serde(default)]
    next: Option<String>,
}

/// `GET /sign-in/second-step`. Needs the step cookie from a correct password.
async fn second_step_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<NextQuery>,
) -> Response {
    let next = gate::next_or_default(q.next.as_deref());
    let Some(token) = read_step(&headers, &state) else {
        return gate::see_other("/sign-in?expired=1");
    };
    if challenge::peek::<Value>(&state, &token, &[challenge::SECOND_STEP])
        .await
        .is_err()
    {
        return expired(&state);
    }
    gate::render(&SecondStepPage {
        site: gate::site(&state).await,
        next,
        error: String::new(),
        recovery: false,
    })
}

fn expired(state: &AppState) -> Response {
    let mut res = gate::see_other("/sign-in?expired=1");
    res.headers_mut()
        .append(header::SET_COOKIE, clear_step(state));
    res
}

#[derive(Deserialize)]
pub struct CodeForm {
    #[serde(default)]
    code: String,
    #[serde(default)]
    recovery_code: String,
    #[serde(default)]
    next: Option<String>,
}

/// `POST /sign-in/second-step`: `password::second_step`; signed in, on to `next`.
async fn second_step(
    State(state): State<AppState>,
    headers: HeaderMap,
    client: ClientInfo,
    Form(f): Form<CodeForm>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    let next = gate::next_or_default(f.next.as_deref());
    let Some(token) = read_step(&headers, &state) else {
        return gate::see_other("/sign-in?expired=1");
    };
    let code = Some(f.code.trim().to_string()).filter(|c| !c.is_empty());
    let recovery = Some(f.recovery_code.trim().to_string()).filter(|c| !c.is_empty());
    let used_recovery = code.is_none() && recovery.is_some();
    let res = password::second_step(
        State(state.clone()),
        client,
        ApiJson(password::SecondStepInput {
            challenge: token,
            code,
            recovery_code: recovery,
        }),
    )
    .await;
    match res {
        Ok(api) => {
            let mut out = gate::see_other(&next);
            carry_cookies(&api, &mut out);
            out.headers_mut()
                .append(header::SET_COOKIE, clear_step(&state));
            out
        }
        Err(e) if e.code == "challenge_expired" => expired(&state),
        Err(e) => with_status(
            e.status,
            gate::render(&SecondStepPage {
                site: gate::site(&state).await,
                next,
                error: e.message,
                recovery: used_recovery,
            }),
        ),
    }
}

/// `POST /sign-out`: end this session, back to sign in.
async fn sign_out(
    State(state): State<AppState>,
    headers: HeaderMap,
    me: Option<CurrentPrincipal>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    match people::sign_out(State(state.clone()), me).await {
        Ok(api) => {
            let mut out = gate::see_other("/sign-in?signed_out=1");
            carry_cookies(&api, &mut out);
            out
        }
        Err(e) => gate::api_problem(e),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn local_links_keep_next_and_never_the_email() {
        assert_eq!(super::local_href("/admin"), "/sign-in/local");
        assert_eq!(
            super::local_href("/admin/account"),
            "/sign-in/local?next=%2Fadmin%2Faccount"
        );
    }
}
