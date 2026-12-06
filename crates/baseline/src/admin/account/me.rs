//! H04 My account: name and email, sign-in methods (passkeys, authenticator
//! app, recovery codes, password), sessions, and preferences.
//!
//! Every change is a small form that posts here, calls the JSON handler for
//! it, and comes back to `/admin/account?done=<what>`, so the page works
//! without script. Adding a passkey is the exception (WebAuthn needs script);
//! without it, "Add a passkey" goes to G02, which says so.
use super::{carry_cookies, form, setup::CodesPage, with_status};
use crate::AppState;
use crate::admin::gate::{self, SignedIn};
use crate::auth::{
    ApiError, ApiJson, CurrentPrincipal, passkey, password, people,
    session::{self, ClientInfo},
    totp,
};
use crate::manifest::{Auth, Kind, Route, Routes};
use askama::Template;
use axum::{
    Form,
    extract::{Path, Query, State},
    http::{HeaderMap, header},
    response::Response,
    routing::{get, post},
};
use baseline_ui::Shell;
use serde::Deserialize;
use uuid::Uuid;

const T: &[&str] = &["crates/baseline/templates/admin/account/account.html"];
const NO_SUCH: &[(&str, &str)] = &[("id", "01938a00-0000-7000-8000-0000000000ff")];

pub fn routes(r: Routes) -> Routes {
    const POST: Route = Route {
        auth: Auth::Editor,
        ..Route::POST
    };
    r.add(
        Route {
            path: "/admin/account",
            auth: Auth::Editor,
            templates: T,
            ..Route::GET
        },
        get(page),
    )
    .add(
        Route {
            path: "/admin/account/profile",
            body: form(""),
            ..POST
        },
        post(profile),
    )
    .add(
        Route {
            path: "/admin/account/password",
            body: form("new_password=long+enough+password"),
            load_test: false, // Argon2id, ~50ms by design
            ..POST
        },
        post(change_password),
    )
    .add(
        Route {
            path: "/admin/account/passkeys/{id}/remove",
            params: NO_SUCH,
            body: form(""),
            kind: Kind::Html,
            expect_status: 404,
            load_test: false, // removes a sign-in method
            ..POST
        },
        post(remove_passkey),
    )
    .add(
        Route {
            path: "/admin/account/totp/remove",
            body: form("totp_off_password=not+the+password"),
            load_test: false, // removes a sign-in method
            ..POST
        },
        post(remove_totp),
    )
    .add(
        Route {
            path: "/admin/account/recovery-codes",
            body: form(""),
            kind: Kind::Html,
            expect_status: 400,
            templates: &["crates/baseline/templates/admin/account/recovery_codes.html"],
            load_test: false, // replaces recovery codes
            ..POST
        },
        post(new_codes),
    )
    .add(
        Route {
            path: "/admin/account/sessions/{id}/sign-out",
            params: NO_SUCH,
            body: form(""),
            kind: Kind::Html,
            expect_status: 404,
            load_test: false, // ends sessions
            ..POST
        },
        post(revoke_session),
    )
    .add(
        Route {
            path: "/admin/account/sign-out-everywhere",
            body: form(""),
            load_test: false, // would end the load test's own session
            ..POST
        },
        post(sign_out_everywhere),
    )
    .add(
        Route {
            path: "/admin/account/preferences",
            body: form("theme=system&email_review=on"),
            ..POST
        },
        post(preferences),
    )
}

// ---- The page -----------------------------------------------------------------------

pub struct Row {
    pub id: String,
    pub icon: &'static str,
    pub title: String,
    pub sub: String,
}

/// A message at the top of one panel.
#[derive(Default)]
pub struct Notice {
    /// `profile`, `methods`, `sessions` or `prefs`.
    pub panel: &'static str,
    pub ok: bool,
    pub text: String,
}

#[derive(Template)]
#[template(path = "admin/account/account.html")]
struct AccountPage {
    shell: Shell,
    name: String,
    email: String,
    sso_provider: String,
    passkeys: Vec<Row>,
    totp: Option<Row>,
    codes_left: i64,
    has_password: bool,
    sessions: Vec<Row>,
    theme: String,
    email_review: bool,
    email_mention: bool,
    email_agent: bool,
    email_checks: bool,
    notice: Notice,
    open_password: bool,
    /// The "Turn off" form for the authenticator app is open (after a wrong password).
    open_totp_off: bool,
    /// The site requires a second step for password accounts.
    required: bool,
}

impl AccountPage {
    fn notice_for(&self, panel: &str) -> Option<&Notice> {
        (self.notice.panel == panel && !self.notice.text.is_empty()).then_some(&self.notice)
    }
}

#[derive(sqlx::FromRow)]
struct MeRow {
    name: String,
    email: String,
    provider: Option<String>,
    has_password: bool,
    totp_added: Option<chrono::DateTime<chrono::Utc>>,
    totp_used: Option<chrono::DateTime<chrono::Utc>>,
    codes_left: i64,
    theme: String,
    email_review: bool,
    email_mention: bool,
    email_agent: bool,
    email_checks: bool,
}

fn used(
    added: chrono::DateTime<chrono::Utc>,
    last: Option<chrono::DateTime<chrono::Utc>>,
) -> String {
    let mut s = format!("Added {}.", super::day(added));
    match last {
        Some(l) => s.push_str(&format!(" Last used {}.", super::day(l))),
        None => s.push_str(" Not used yet."),
    }
    s
}

async fn render(
    state: &AppState,
    me: &CurrentPrincipal,
    notice: Notice,
    open: &'static str,
) -> Response {
    let row = crate::timing::db(
        sqlx::query_as::<_, MeRow>(
            "SELECT pe.name, pe.email, p.name AS provider, (pe.password_hash IS NOT NULL) AS has_password,
                    t.created_at AS totp_added, t.last_used_at AS totp_used,
                    (SELECT count(*) FROM recovery_code rc WHERE rc.person_id = pe.id AND rc.used_at IS NULL) AS codes_left,
                    COALESCE(ap.theme, 'system') AS theme,
                    COALESCE(ap.email_review, true) AS email_review,
                    COALESCE(ap.email_mention, true) AS email_mention,
                    COALESCE(ap.email_agent, true) AS email_agent,
                    COALESCE(ap.email_checks, false) AS email_checks
               FROM person pe
               LEFT JOIN oidc_provider p ON p.id = pe.sso_provider_id AND pe.sso_subject IS NOT NULL
               LEFT JOIN totp t ON t.person_id = pe.id
               LEFT JOIN account_preference ap ON ap.person_id = pe.id
              WHERE pe.id = $1",
        )
        .bind(me.id)
        .fetch_optional(&state.db),
    )
    .await;
    let row = match row {
        Ok(Some(r)) => r,
        // Agents have no account page.
        Ok(None) => return gate::not_found(),
        Err(e) => return gate::internal(e),
    };
    let passkeys = match passkey::views(state, me.id).await {
        Ok(v) => v,
        Err(e) => return gate::internal(e.message),
    };
    // Times read in the site's time zone, named, as C10 does.
    let zone_name: String = crate::timing::db(
        sqlx::query_scalar("SELECT time_zone FROM site WHERE id = COALESCE($1::uuid, site_only())")
            .bind(crate::sites::current())
            .fetch_optional(&state.db),
    )
    .await
    .ok()
    .flatten()
    .unwrap_or_else(|| "UTC".into());
    let zone_words = match crate::admin::content::fmt::zone_place(&zone_name) {
        p if p == zone_name => p,
        p => format!("{p} time"),
    };
    let sessions = match session::list(state, me.id, Some(me.session_id)).await {
        Ok(v) => v,
        Err(e) => return gate::internal(e.message),
    };
    let page = AccountPage {
        // H04 is outside the menu's sections, and its frame has no crumbs.
        shell: gate::shell(state, me).await,
        name: row.name,
        email: row.email,
        sso_provider: row.provider.unwrap_or_default(),
        passkeys: passkeys
            .into_iter()
            .map(|p| Row {
                id: p.id.to_string(),
                icon: "key-round",
                title: p.name,
                sub: used(p.created_at, p.last_used_at),
            })
            .collect(),
        totp: row.totp_added.map(|added| Row {
            id: String::new(),
            icon: "smartphone",
            title: "Authenticator app".into(),
            sub: used(added, row.totp_used),
        }),
        codes_left: row.codes_left,
        has_password: row.has_password,
        sessions: sessions
            .into_iter()
            .map(|s| {
                let (label, icon) = super::describe_user_agent(&s.user_agent);
                let how = match (s.method.as_str(), &s.provider_name) {
                    ("passkey", _) => "a passkey".to_string(),
                    ("sso", Some(p)) => p.clone(),
                    ("sso", None) => "single sign-on".to_string(),
                    _ => "a password".to_string(),
                };
                let from =
                    s.ip.as_deref()
                        .map(|ip| format!("From {ip}. "))
                        .unwrap_or_default();
                let sub = if s.current {
                    let at = s.created_at;
                    format!(
                        "{from}Signed in {}, {} {zone_words}, with {how}.",
                        super::day(at),
                        crate::admin::content::fmt::clock(at)
                    )
                } else {
                    format!(
                        "{from}Last active {}. Signed in with {how}.",
                        super::ago(s.last_seen_at)
                    )
                };
                Row {
                    id: s.id.to_string(),
                    icon,
                    title: if s.current {
                        format!("{label} (this device)")
                    } else {
                        label
                    },
                    sub,
                }
            })
            .collect(),
        theme: row.theme,
        email_review: row.email_review,
        email_mention: row.email_mention,
        email_agent: row.email_agent,
        email_checks: row.email_checks,
        notice,
        open_password: open == "password",
        open_totp_off: open == "totp",
        required: password::second_step_required(state).await,
    };
    gate::render(&page)
}

#[derive(Deserialize, Default)]
pub struct DoneQuery {
    #[serde(default)]
    done: Option<String>,
}

/// `GET /admin/account`. `?done=` says what the last change did.
async fn page(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    Query(q): Query<DoneQuery>,
) -> Response {
    let notice = match q.done.as_deref() {
        Some("profile") => ok("profile", "Saved your name and email."),
        Some("password") => ok("methods", "Saved your new password."),
        Some("passkey") => ok("methods", "Passkey added."),
        Some("passkey-removed") => ok("methods", "Passkey removed."),
        Some("app-removed") => ok(
            "methods",
            "Authenticator app turned off and recovery codes removed. Password sign-in no longer asks for a code.",
        ),
        Some("session") => ok("sessions", "That session is signed out."),
        Some("prefs") => ok("prefs", "Saved your preferences."),
        _ => Notice::default(),
    };
    render(&state, &me, notice, "").await
}

fn ok(panel: &'static str, text: &str) -> Notice {
    Notice {
        panel,
        ok: true,
        text: text.into(),
    }
}

async fn failed(
    state: &AppState,
    me: &CurrentPrincipal,
    panel: &'static str,
    e: ApiError,
    open: &'static str,
) -> Response {
    let status = e.status;
    if status.is_server_error() {
        return gate::api_problem(e);
    }
    with_status(
        status,
        render(
            state,
            me,
            Notice {
                panel,
                ok: false,
                text: e.message,
            },
            open,
        )
        .await,
    )
}

// ---- Changes --------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct ProfileForm {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    email: Option<String>,
}

async fn profile(
    State(state): State<AppState>,
    headers: HeaderMap,
    SignedIn(me): SignedIn,
    Form(f): Form<ProfileForm>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    let input = people::MeInput {
        name: f.name,
        email: f.email.filter(|e| !e.trim().is_empty()),
    };
    match people::update_me(State(state.clone()), me.clone(), ApiJson(input)).await {
        Ok(_) => gate::see_other("/admin/account?done=profile"),
        Err(e) => failed(&state, &me, "profile", e, "").await,
    }
}

#[derive(Deserialize)]
pub struct PasswordForm {
    #[serde(default)]
    current_password: Option<String>,
    #[serde(default)]
    new_password: String,
}

async fn change_password(
    State(state): State<AppState>,
    headers: HeaderMap,
    client: session::ClientInfo,
    SignedIn(me): SignedIn,
    Form(f): Form<PasswordForm>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    let input = password::ChangeInput {
        current_password: f.current_password,
        new_password: f.new_password,
    };
    match password::change(State(state.clone()), client, me.clone(), ApiJson(input)).await {
        Ok(_) => gate::see_other("/admin/account?done=password"),
        Err(e) => failed(&state, &me, "methods", e, "password").await,
    }
}

async fn remove_passkey(
    State(state): State<AppState>,
    headers: HeaderMap,
    SignedIn(me): SignedIn,
    Path(id): Path<Uuid>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    match passkey::delete_mine(State(state.clone()), me.clone(), Path(id)).await {
        Ok(_) => gate::see_other("/admin/account?done=passkey-removed"),
        Err(e) => failed(&state, &me, "methods", e, "").await,
    }
}

#[derive(Deserialize, Default)]
pub struct TotpOffForm {
    #[serde(default)]
    totp_off_password: String,
    #[serde(default)]
    code: String,
}

/// `POST /admin/account/totp/remove`: turn the app off, after the current password (or, without
/// one, a code from the app).
async fn remove_totp(
    State(state): State<AppState>,
    headers: HeaderMap,
    client: ClientInfo,
    SignedIn(me): SignedIn,
    Form(f): Form<TotpOffForm>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    let filled = |s: String| Some(s.trim().to_string()).filter(|s| !s.is_empty());
    let body = serde_json::to_vec(&serde_json::json!({
        "password": filled(f.totp_off_password),
        "code": filled(f.code),
    }))
    .unwrap_or_default();
    match totp::remove(State(state.clone()), client, me.clone(), body.into()).await {
        Ok(_) => gate::see_other("/admin/account?done=app-removed"),
        Err(e) => failed(&state, &me, "methods", e, "totp").await,
    }
}

/// `POST /admin/account/recovery-codes`: new codes, shown once.
async fn new_codes(
    State(state): State<AppState>,
    headers: HeaderMap,
    SignedIn(me): SignedIn,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    match totp::regenerate_codes(State(state.clone()), me.clone()).await {
        Ok(axum::Json(v)) => {
            let codes = v["recovery_codes"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|c| c.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let mut res = gate::render(&CodesPage {
                codes,
                continue_href: "/admin/account".into(),
                replaced: true,
            });
            res.headers_mut().insert(
                header::CACHE_CONTROL,
                header::HeaderValue::from_static("no-store"),
            );
            res
        }
        Err(e) => failed(&state, &me, "methods", e, "").await,
    }
}

async fn revoke_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    SignedIn(me): SignedIn,
    Path(id): Path<Uuid>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    if id == me.session_id {
        // Signing out this device is just signing out.
        return match people::sign_out(State(state.clone()), Some(me)).await {
            Ok(api) => {
                let mut out = gate::see_other("/sign-in?signed_out=1");
                carry_cookies(&api, &mut out);
                out
            }
            Err(e) => gate::api_problem(e),
        };
    }
    match people::revoke_my_session(State(state.clone()), me.clone(), Path(id)).await {
        Ok(_) => gate::see_other("/admin/account?done=session"),
        Err(e) => failed(&state, &me, "sessions", e, "").await,
    }
}

async fn sign_out_everywhere(
    State(state): State<AppState>,
    headers: HeaderMap,
    SignedIn(me): SignedIn,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    match people::sign_out_everywhere(State(state.clone()), me).await {
        Ok(api) => {
            let mut out = gate::see_other("/sign-in?signed_out=1");
            carry_cookies(&api, &mut out);
            out
        }
        Err(e) => gate::api_problem(e),
    }
}

#[derive(Deserialize)]
pub struct PrefsForm {
    #[serde(default)]
    theme: String,
    #[serde(default)]
    email_review: Option<String>,
    #[serde(default)]
    email_mention: Option<String>,
    #[serde(default)]
    email_agent: Option<String>,
    #[serde(default)]
    email_checks: Option<String>,
}

/// `POST /admin/account/preferences`. Writes only when something changed.
async fn preferences(
    State(state): State<AppState>,
    headers: HeaderMap,
    SignedIn(me): SignedIn,
    Form(f): Form<PrefsForm>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    let theme = match f.theme.as_str() {
        "light" | "dark" => f.theme.as_str(),
        _ => "system",
    };
    let want = (
        theme.to_string(),
        f.email_review.is_some(),
        f.email_mention.is_some(),
        f.email_agent.is_some(),
        f.email_checks.is_some(),
    );
    // Saving an unchanged form costs one read and writes nothing.
    let have: Option<(String, bool, bool, bool, bool)> = match crate::timing::db(
        sqlx::query_as(
            "SELECT theme, email_review, email_mention, email_agent, email_checks
               FROM account_preference WHERE person_id = $1",
        )
        .bind(me.id)
        .fetch_optional(&state.db),
    )
    .await
    {
        Ok(h) => h,
        Err(e) => return gate::internal(e),
    };
    let res = if have.as_ref() == Some(&want) {
        Ok(())
    } else {
        crate::timing::db(
            sqlx::query(
                "INSERT INTO account_preference (person_id, theme, email_review, email_mention, email_agent, email_checks)
                 SELECT $1, $2, $3, $4, $5, $6 WHERE EXISTS (SELECT 1 FROM person WHERE id = $1)
                 ON CONFLICT (person_id) DO UPDATE SET theme = EXCLUDED.theme,
                     email_review = EXCLUDED.email_review, email_mention = EXCLUDED.email_mention,
                     email_agent = EXCLUDED.email_agent, email_checks = EXCLUDED.email_checks, updated_at = now()",
            )
            .bind(me.id)
            .bind(&want.0)
            .bind(want.1)
            .bind(want.2)
            .bind(want.3)
            .bind(want.4)
            .execute(&state.db),
        )
        .await
        .map(|_| ())
    };
    match res {
        Ok(_) => gate::see_other("/admin/account?done=prefs"),
        Err(e) => gate::internal(e),
    }
}
