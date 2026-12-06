//! G02 Secure your account: add a passkey or an authenticator app, then show
//! the recovery codes once. Two ways in:
//!
//! - `/sign-in/set-up`: the first sign-in with a password and no second step
//!   yet (the step cookie holds the `second_step_setup` challenge). Finishing
//!   it signs the person in.
//! - `/admin/account/second-step`: from My account, signed in.
//!
//! "Set up later" goes back to My account, or (at sign-in) posts to `/sign-in/set-up/later`,
//! which signs the person in without an app. It is not offered when the site requires a second
//! step for password accounts (`sign_in.require_second_step`).
use super::{carry_cookies, clear_step, form, json_body, read_step, totp_cookie_name, with_status};
use crate::AppState;
use crate::admin::gate::{self, SignedIn, Site};
use crate::auth::{
    ApiJson, CurrentPrincipal,
    session::{self, ClientInfo, challenge},
    totp,
};
use crate::manifest::{Auth, Kind, Route, Routes};
use askama::Template;
use axum::{
    Form,
    extract::{Query, State},
    http::{HeaderMap, StatusCode, header},
    response::Response,
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

const T_CHOOSE: &[&str] = &["crates/baseline/templates/admin/account/set_up.html"];
const T_APP: &[&str] = &["crates/baseline/templates/admin/account/set_up_app.html"];
const T_CODES: &[&str] = &["crates/baseline/templates/admin/account/recovery_codes.html"];

/// Where the screens are reached from.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ctx {
    SignIn,
    Account,
}

impl Ctx {
    fn base(self) -> &'static str {
        match self {
            Ctx::SignIn => "/sign-in/set-up",
            Ctx::Account => "/admin/account/second-step",
        }
    }
}

pub fn routes(r: Routes) -> Routes {
    r.add(
        Route {
            path: "/sign-in/set-up",
            templates: T_CHOOSE,
            // Only during a password sign-in; otherwise back to sign in.
            kind: Kind::Redirect,
            expect_status: 303,
            ..Route::GET
        },
        get(|st, h, q| choose(st, h, None, q, Ctx::SignIn)),
    )
    .add(
        Route {
            path: "/sign-in/set-up/later",
            body: form(""),
            // Without a sign-in in progress it goes back to sign in.
            kind: Kind::Redirect,
            expect_status: 303,
            load_test: false, // signs in
            ..Route::POST
        },
        post(later),
    )
    .add(
        Route {
            path: "/sign-in/set-up/app",
            body: form(""),
            load_test: false, // starts a TOTP setup
            ..Route::POST
        },
        post(|st, h, f| start_app(st, h, None, f, Ctx::SignIn)),
    )
    .add(
        Route {
            path: "/sign-in/set-up/app",
            templates: T_APP,
            kind: Kind::Redirect,
            expect_status: 303,
            ..Route::GET
        },
        get(|st, h, q| app_page(st, h, None, q, Ctx::SignIn)),
    )
    .add(
        Route {
            path: "/sign-in/set-up/app/confirm",
            body: form("code=000000"),
            templates: T_CODES,
            load_test: false, // saves a second step
            ..Route::POST
        },
        post(|st, h, c, q, f| confirm(st, h, c, None, q, f, Ctx::SignIn)),
    )
    .add(
        Route {
            path: "/admin/account/second-step",
            auth: Auth::Editor,
            templates: T_CHOOSE,
            ..Route::GET
        },
        get(|st, h, SignedIn(me), q| choose(st, h, Some(me), q, Ctx::Account)),
    )
    .add(
        Route {
            path: "/admin/account/second-step/app",
            auth: Auth::Editor,
            body: form(""),
            load_test: false, // starts a TOTP setup
            ..Route::POST
        },
        post(|st, h, SignedIn(me), f| start_app(st, h, Some(me), f, Ctx::Account)),
    )
    .add(
        Route {
            path: "/admin/account/second-step/app",
            auth: Auth::Editor,
            templates: T_APP,
            // Without a setup in progress it goes back to the choice.
            kind: Kind::Redirect,
            expect_status: 303,
            ..Route::GET
        },
        get(|st, h, SignedIn(me), q| app_page(st, h, Some(me), q, Ctx::Account)),
    )
    .add(
        Route {
            path: "/admin/account/second-step/app/confirm",
            auth: Auth::Editor,
            body: form("code=000000"),
            templates: T_CODES,
            load_test: false, // saves a second step
            ..Route::POST
        },
        post(|st, h, c, SignedIn(me), q, f| confirm(st, h, c, Some(me), q, f, Ctx::Account)),
    )
}

#[derive(Deserialize, Default)]
pub struct NextQuery {
    #[serde(default)]
    next: Option<String>,
}

#[derive(Template)]
#[template(path = "admin/account/set_up.html")]
struct ChoosePage {
    /// Signed in: from My account. Otherwise the first sign-in.
    account: bool,
    first_name: String,
    action: String,
    has_totp: bool,
    error: String,
    /// At sign-in: where "Set up later" posts, or "" when the site requires the step.
    later_action: String,
}

fn first_name(name: &str) -> String {
    name.split_whitespace().next().unwrap_or("").to_string()
}

async fn person_name(state: &AppState, id: Uuid) -> String {
    crate::timing::db(
        sqlx::query_scalar::<_, String>("SELECT name FROM person WHERE id = $1")
            .bind(id)
            .fetch_optional(&state.db),
    )
    .await
    .ok()
    .flatten()
    .unwrap_or_default()
}

/// Who a sign-in setup is for, from the step cookie.
async fn sign_in_person(state: &AppState, headers: &HeaderMap) -> Option<(String, Uuid)> {
    let token = read_step(headers, state)?;
    let (_, t) = challenge::peek::<Value>(state, &token, &[challenge::SECOND_STEP_SETUP])
        .await
        .ok()?;
    Some((token, t.principal_id?))
}

fn expired(state: &AppState) -> Response {
    let mut res = gate::see_other("/sign-in?expired=1");
    res.headers_mut()
        .append(header::SET_COOKIE, clear_step(state));
    res
}

fn suffix(next: &str) -> String {
    if next == gate::DEFAULT_NEXT {
        String::new()
    } else {
        format!("?next={}", gate::enc(next))
    }
}

/// `GET …/set-up`: passkey or authenticator app.
async fn choose(
    State(state): State<AppState>,
    headers: HeaderMap,
    me: Option<CurrentPrincipal>,
    Query(q): Query<NextQuery>,
    ctx: Ctx,
) -> Response {
    let next = gate::next_or_default(q.next.as_deref());
    let (person, account) = match (&me, ctx) {
        (Some(me), Ctx::Account) => (me.id, true),
        _ => match sign_in_person(&state, &headers).await {
            Some((_, id)) => (id, false),
            None => return expired(&state),
        },
    };
    let has_totp = crate::timing::db(
        sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT 1 FROM totp WHERE person_id = $1)")
            .bind(person)
            .fetch_one(&state.db),
    )
    .await
    .unwrap_or(false);
    let name = match &me {
        Some(me) if account => me.name.clone(),
        _ => person_name(&state, person).await,
    };
    let later_action = if !account && !crate::auth::password::second_step_required(&state).await {
        format!("{}/later{}", ctx.base(), suffix(&next))
    } else {
        String::new()
    };
    gate::render(&ChoosePage {
        account,
        first_name: first_name(&name),
        action: format!("{}/app{}", ctx.base(), suffix(&next)),
        has_totp,
        error: String::new(),
        later_action,
    })
}

/// `POST /sign-in/set-up/later`: "Set up later" (`password::later`); signed in, on to `next`.
async fn later(
    State(state): State<AppState>,
    headers: HeaderMap,
    client: ClientInfo,
    Query(q): Query<NextQuery>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    let next = gate::next_or_default(q.next.as_deref());
    let Some((token, _)) = sign_in_person(&state, &headers).await else {
        return expired(&state);
    };
    match crate::auth::password::later(
        State(state.clone()),
        client,
        ApiJson(crate::auth::password::LaterInput { challenge: token }),
    )
    .await
    {
        Ok(api) => {
            let mut out = gate::see_other(&next);
            carry_cookies(&api, &mut out);
            out.headers_mut()
                .append(header::SET_COOKIE, clear_step(&state));
            out
        }
        // Required after all (the setting changed meanwhile): back to the choice.
        Err(e) if e.code == "second_step_required" => {
            gate::see_other(&format!("{}{}", Ctx::SignIn.base(), suffix(&next)))
        }
        Err(_) => expired(&state),
    }
}

/// `POST …/app`: start an authenticator app setup (`totp::setup`).
async fn start_app(
    State(state): State<AppState>,
    headers: HeaderMap,
    me: Option<CurrentPrincipal>,
    Query(q): Query<NextQuery>,
    ctx: Ctx,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    let next = gate::next_or_default(q.next.as_deref());
    let challenge = match ctx {
        Ctx::Account => None,
        Ctx::SignIn => match sign_in_person(&state, &headers).await {
            Some((token, _)) => Some(token),
            None => return expired(&state),
        },
    };
    let started = totp::setup(
        State(state.clone()),
        if ctx == Ctx::Account { me } else { None },
        ApiJson(totp::SetupInput { challenge }),
    )
    .await;
    match started {
        Ok(axum::Json(v)) => {
            let id = v["setup_id"].as_str().unwrap_or_default();
            let mut res = gate::see_other(&format!("{}/app{}", ctx.base(), suffix(&next)));
            res.headers_mut().append(
                header::SET_COOKIE,
                session::cookie(&state.auth.config, totp_cookie_name(&state), id, 600),
            );
            res
        }
        Err(e) => gate::api_problem(e),
    }
}

#[derive(Template)]
#[template(path = "admin/account/set_up_app.html")]
struct AppPage {
    site: Site,
    qr_svg: String,
    secret: String,
    action: String,
    back: String,
    error: String,
}

/// The secret and its `otpauth:` address for a setup in progress.
async fn setup_secret(state: &AppState, setup_id: &str, person: Uuid) -> Option<(String, String)> {
    let (_, t) = challenge::peek::<Value>(state, setup_id, &[challenge::TOTP_SETUP])
        .await
        .ok()?;
    if t.principal_id != Some(person) {
        return None;
    }
    let enc = STANDARD.decode(t.data["secret_enc"].as_str()?).ok()?;
    let secret = state.auth.secrets().ok()?.decrypt(&enc).ok()?;
    let b32 = totp::base32(&secret);
    let email: String = crate::timing::db(
        sqlx::query_scalar("SELECT email FROM person WHERE id = $1")
            .bind(person)
            .fetch_optional(&state.db),
    )
    .await
    .ok()??;
    let issuer = &state.auth.config.site_name;
    let uri = format!(
        "otpauth://totp/{}:{}?secret={b32}&issuer={}&algorithm=SHA1&digits=6&period=30",
        pct(issuer),
        pct(&email),
        pct(issuer)
    );
    Some((b32, uri))
}

fn pct(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~@".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// An SVG QR code for `data`, drawn server-side.
pub fn qr_svg(data: &str) -> String {
    match qrcode::QrCode::new(data.as_bytes()) {
        Ok(code) => code
            .render::<qrcode::render::svg::Color>()
            .min_dimensions(200, 200)
            .quiet_zone(true)
            .build(),
        Err(_) => String::new(),
    }
}

/// "ABCD EFGH IJKL …", easier to type.
fn grouped(b32: &str) -> String {
    b32.as_bytes()
        .chunks(4)
        .map(|c| std::str::from_utf8(c).unwrap_or(""))
        .collect::<Vec<_>>()
        .join(" ")
}

async fn who(
    state: &AppState,
    headers: &HeaderMap,
    me: &Option<CurrentPrincipal>,
    ctx: Ctx,
) -> Option<(Option<String>, Uuid)> {
    match (me, ctx) {
        (Some(me), Ctx::Account) => Some((None, me.id)),
        _ => sign_in_person(state, headers)
            .await
            .map(|(t, id)| (Some(t), id)),
    }
}

/// `GET …/app`: the QR code, the secret in DM Mono, and the first code.
async fn app_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    me: Option<CurrentPrincipal>,
    Query(q): Query<NextQuery>,
    ctx: Ctx,
) -> Response {
    let next = gate::next_or_default(q.next.as_deref());
    let Some((_, person)) = who(&state, &headers, &me, ctx).await else {
        return expired(&state);
    };
    let setup_id = session::read_cookie(&headers, totp_cookie_name(&state)).unwrap_or_default();
    let Some((secret, uri)) = setup_secret(&state, &setup_id, person).await else {
        return gate::see_other(&format!("{}{}", ctx.base(), suffix(&next)));
    };
    render_app(&state, ctx, &next, &secret, &uri, String::new()).await
}

async fn render_app(
    state: &AppState,
    ctx: Ctx,
    next: &str,
    secret: &str,
    uri: &str,
    error: String,
) -> Response {
    gate::render(&AppPage {
        site: gate::site(state).await,
        qr_svg: qr_svg(uri),
        secret: grouped(secret),
        action: format!("{}/app/confirm{}", ctx.base(), suffix(next)),
        back: format!("{}{}", ctx.base(), suffix(next)),
        error,
    })
}

#[derive(Template)]
#[template(path = "admin/account/recovery_codes.html")]
pub struct CodesPage {
    pub codes: Vec<String>,
    pub continue_href: String,
    pub replaced: bool,
}

#[derive(Deserialize)]
pub struct ConfirmForm {
    #[serde(default)]
    code: String,
}

/// `POST …/app/confirm`: `totp::confirm`, then the recovery codes, shown once.
/// From a sign-in, this also signs the person in.
async fn confirm(
    State(state): State<AppState>,
    headers: HeaderMap,
    client: ClientInfo,
    me: Option<CurrentPrincipal>,
    Query(q): Query<NextQuery>,
    Form(f): Form<ConfirmForm>,
    ctx: Ctx,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    let next = gate::next_or_default(q.next.as_deref());
    let Some((challenge, person)) = who(&state, &headers, &me, ctx).await else {
        return expired(&state);
    };
    let setup_id = session::read_cookie(&headers, totp_cookie_name(&state)).unwrap_or_default();
    let api = totp::confirm(
        State(state.clone()),
        client,
        if ctx == Ctx::Account { me } else { None },
        ApiJson(totp::ConfirmInput {
            setup_id: setup_id.clone(),
            code: f.code,
            challenge,
        }),
    )
    .await;
    match api {
        Ok(api) => {
            let mut cookies = gate::see_other("/");
            carry_cookies(&api, &mut cookies);
            let body = json_body(api).await;
            let codes = body["recovery_codes"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|c| c.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let mut res = gate::render(&CodesPage {
                codes,
                continue_href: if ctx == Ctx::Account {
                    "/admin/account".into()
                } else {
                    next
                },
                replaced: false,
            });
            res.headers_mut().insert(
                header::CACHE_CONTROL,
                header::HeaderValue::from_static("no-store"),
            );
            carry_cookies(&cookies, &mut res);
            let h = res.headers_mut();
            h.append(
                header::SET_COOKIE,
                session::cookie(&state.auth.config, totp_cookie_name(&state), "", 0),
            );
            if ctx == Ctx::SignIn {
                h.append(header::SET_COOKIE, clear_step(&state));
            }
            res
        }
        Err(e) if e.code == "challenge_expired" => expired(&state),
        Err(e) => {
            let Some((secret, uri)) = setup_secret(&state, &setup_id, person).await else {
                return gate::api_problem(e);
            };
            with_status(
                StatusCode::BAD_REQUEST,
                render_app(&state, ctx, &next, &secret, &uri, e.message).await,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn qr_is_svg() {
        let svg = super::qr_svg("otpauth://totp/Baseline:a@b.org?secret=ABC");
        assert!(svg.contains("<svg"));
        assert_eq!(super::grouped("ABCDEFGHIJ"), "ABCD EFGH IJ");
        assert_eq!(super::first_name("Dana Okafor"), "Dana");
    }
}
