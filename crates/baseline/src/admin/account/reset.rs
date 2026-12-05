//! G03 Reset access: a lost password or a lost device. Both send a one-use
//! link (`people::request_reset`); the link sets a new password, ends every
//! session, and then asks for the second step, where a lost device is what
//! the recovery codes are for.
use super::{form, to_second_step, with_status};
use crate::AppState;
use crate::admin::gate::{self, Site};
use crate::auth::{ApiJson, password, people, session::ClientInfo};
use crate::manifest::{Kind, Route, Routes};
use askama::Template;
use axum::{
    Form,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::{get, post},
};
use serde::Deserialize;

const T_RESET: &[&str] = &["crates/baseline/templates/admin/account/reset.html"];
const T_NEW: &[&str] = &["crates/baseline/templates/admin/account/reset_password.html"];
const TOKEN: &[(&str, &str)] = &[("token", "no-such-token")];

pub fn routes(r: Routes) -> Routes {
    r.add(
        Route {
            path: "/reset",
            templates: T_RESET,
            ..Route::GET
        },
        get(page),
    )
    .add(
        Route {
            path: "/reset",
            body: form("what=password&email=nobody%40example.org"),
            // Rate-limited to five per account, and may send mail.
            load_test: false,
            ..Route::POST
        },
        post(request),
    )
    .add(
        Route {
            path: "/reset/{token}",
            params: TOKEN,
            templates: T_NEW,
            expect_status: 410,
            ..Route::GET
        },
        get(new_password_page),
    )
    .add(
        Route {
            path: "/reset/{token}",
            params: TOKEN,
            body: form("password=long+enough+password"),
            kind: Kind::Html,
            templates: T_NEW,
            expect_status: 410,
            load_test: false, // Argon2id, ~50ms by design
            ..Route::POST
        },
        post(set_password),
    )
}

#[derive(Template)]
#[template(path = "admin/account/reset.html")]
struct ResetPage {
    site: Site,
    lost_device: bool,
    email: String,
    sent: bool,
    error: String,
    minutes: i64,
}

#[derive(Deserialize, Default)]
pub struct ResetQuery {
    #[serde(default)]
    sent: Option<String>,
    #[serde(default)]
    what: Option<String>,
    #[serde(default)]
    email: Option<String>,
}

async fn page(State(state): State<AppState>, Query(q): Query<ResetQuery>) -> Response {
    gate::render(&ResetPage {
        site: gate::site(&state).await,
        lost_device: q.what.as_deref() == Some("device"),
        email: q.email.unwrap_or_default(),
        sent: q.sent.is_some(),
        error: String::new(),
        minutes: state.auth.config.reset_ttl.num_minutes(),
    })
}

#[derive(Deserialize)]
pub struct ResetForm {
    #[serde(default)]
    what: String,
    #[serde(default)]
    email: String,
}

/// `POST /reset`: always "sent", so it does not reveal who has an account.
async fn request(
    State(state): State<AppState>,
    headers: HeaderMap,
    client: ClientInfo,
    Form(f): Form<ResetForm>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    let email = f.email.trim().to_string();
    let lost_device = f.what == "device";
    let page = |error: String| ResetPage {
        site: Site {
            name: String::new(),
            host: String::new(),
            origin: String::new(),
        },
        lost_device,
        email: email.clone(),
        sent: false,
        error,
        minutes: state.auth.config.reset_ttl.num_minutes(),
    };
    if !email.contains('@') {
        let mut p = page("Enter the email you sign in with, like name@example.org.".into());
        p.site = gate::site(&state).await;
        return with_status(StatusCode::BAD_REQUEST, gate::render(&p));
    }
    match people::request_reset(
        State(state.clone()),
        client,
        ApiJson(people::ResetRequestInput {
            email: email.clone(),
        }),
    )
    .await
    {
        Ok(_) => gate::see_other(&format!(
            "/reset?sent=1&what={}",
            if lost_device { "device" } else { "password" }
        )),
        Err(e) => {
            let mut p = page(e.message.clone());
            p.site = gate::site(&state).await;
            with_status(e.status, gate::render(&p))
        }
    }
}

#[derive(Template)]
#[template(path = "admin/account/reset_password.html")]
struct NewPasswordPage {
    token: String,
    email: String,
    second_step: bool,
    min_len: usize,
    error: String,
    gone: bool,
}

async fn new_password_page(State(state): State<AppState>, Path(token): Path<String>) -> Response {
    match people::show_reset(State(state.clone()), Path(token.clone())).await {
        Ok(axum::Json(v)) => gate::render(&NewPasswordPage {
            token,
            email: v["email"].as_str().unwrap_or_default().to_string(),
            second_step: v["second_step"].as_bool().unwrap_or(false),
            min_len: password::MIN_LEN,
            error: String::new(),
            gone: false,
        }),
        Err(e) if e.status == StatusCode::GONE => gate::render_status(
            StatusCode::GONE,
            &NewPasswordPage {
                token: String::new(),
                email: String::new(),
                second_step: false,
                min_len: password::MIN_LEN,
                error: e.message,
                gone: true,
            },
        ),
        Err(e) => gate::api_problem(e),
    }
}

#[derive(Deserialize)]
pub struct PasswordForm {
    #[serde(default)]
    password: String,
}

/// `POST /reset/{token}`: `people::complete_reset`, then the second step.
async fn set_password(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(token): Path<String>,
    Form(f): Form<PasswordForm>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    let res = people::complete_reset(
        State(state.clone()),
        Path(token.clone()),
        ApiJson(people::ResetInput {
            password: f.password,
        }),
    )
    .await;
    match res {
        Ok(axum::Json(v)) => to_second_step(&state, &v, gate::DEFAULT_NEXT),
        Err(e) => {
            let gone = e.status == StatusCode::GONE;
            let page = NewPasswordPage {
                token: if gone { String::new() } else { token },
                email: String::new(),
                second_step: false,
                min_len: password::MIN_LEN,
                error: e.message,
                gone,
            };
            gate::render_status(e.status, &page)
        }
    }
}
