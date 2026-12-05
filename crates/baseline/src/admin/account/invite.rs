//! G04 Accept an invitation: your name and how you will sign in.
//!
//! - Password: saved, then the second step is set up (G02), which signs in.
//! - Passkey: needs script; `auth.js` posts the same choice to the JSON API
//!   and runs WebAuthn. Without script the page says so.
//! - Single sign-on (a claimed domain): straight to the provider.
use super::{form, to_second_step, with_status};
use crate::AppState;
use crate::admin::gate::{self, Site};
use crate::auth::{ApiJson, people};
use crate::manifest::{Kind, Route, Routes};
use askama::Template;
use axum::{
    Form,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::Value;

const T_INVITE: &[&str] = &["crates/baseline/templates/admin/account/invite.html"];

pub fn routes(r: Routes) -> Routes {
    r.add(
        Route {
            path: "/invite/{token}",
            params: &[("token", "no-such-token")],
            templates: T_INVITE,
            expect_status: 410,
            ..Route::GET
        },
        get(page),
    )
    .add(
        Route {
            path: "/invite/{token}",
            params: &[("token", "no-such-token")],
            body: form("name=Sample&method=password&password=long+enough+password"),
            kind: Kind::Html,
            templates: T_INVITE,
            expect_status: 410,
            load_test: false, // Argon2id when the invitation is live
            ..Route::POST
        },
        post(accept),
    )
}

pub struct Invitation {
    pub email: String,
    pub name: String,
    pub inviter: String,
    pub inviter_initials: String,
    pub role: String,
    pub role_help: String,
    pub expires: String,
    pub sso: Option<String>,
    pub sso_only: bool,
}

#[derive(Template)]
#[template(path = "admin/account/invite.html")]
struct InvitePage {
    site: Site,
    token: String,
    inv: Option<Invitation>,
    name: String,
    method: String,
    min_len: usize,
    error: String,
}

fn invitation(v: &Value) -> Invitation {
    let roles = v["roles"].as_array().cloned().unwrap_or_default();
    let inviter = v["invited_by"].as_str().unwrap_or_default().to_string();
    let methods: Vec<&str> = v["methods"]
        .as_array()
        .map(|a| a.iter().filter_map(|m| m.as_str()).collect())
        .unwrap_or_default();
    Invitation {
        email: v["email"].as_str().unwrap_or_default().into(),
        name: v["name"].as_str().unwrap_or_default().into(),
        inviter_initials: baseline_ui::initials(&inviter),
        inviter,
        role: {
            let names = roles
                .iter()
                .filter_map(|r| r["name"].as_str())
                .collect::<Vec<_>>()
                .join(", ");
            if names.is_empty() {
                names
            } else {
                format!("{} {names}", crate::admin::gate::article(&names))
            }
        },
        role_help: roles
            .first()
            .and_then(|r| r["description"].as_str())
            .unwrap_or_default()
            .into(),
        expires: v["expires_at"]
            .as_str()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|d| d.format("%-d %B").to_string())
            .unwrap_or_default(),
        sso: v["provider"]["name"].as_str().map(str::to_string),
        sso_only: methods == ["sso"],
    }
}

async fn load(state: &AppState, token: &str) -> Result<Invitation, crate::auth::ApiError> {
    people::show_invitation(State(state.clone()), Path(token.to_string()))
        .await
        .map(|axum::Json(v)| invitation(&v))
}

async fn render(
    state: &AppState,
    token: String,
    inv: Result<Invitation, crate::auth::ApiError>,
    name: String,
    method: String,
    error: String,
) -> Response {
    let site = gate::site(state).await;
    match inv {
        Ok(inv) => {
            let method = if !method.is_empty() {
                method
            } else if inv.sso.is_some() {
                "sso".into()
            } else {
                "passkey".into()
            };
            let name = if name.is_empty() {
                inv.name.clone()
            } else {
                name
            };
            gate::render(&InvitePage {
                site,
                token,
                inv: Some(inv),
                name,
                method,
                min_len: crate::auth::password::MIN_LEN,
                error,
            })
        }
        Err(e) if e.status == StatusCode::GONE => gate::render_status(
            StatusCode::GONE,
            &InvitePage {
                site,
                token,
                inv: None,
                name,
                method,
                min_len: crate::auth::password::MIN_LEN,
                error: e.message,
            },
        ),
        Err(e) => gate::api_problem(e),
    }
}

async fn page(State(state): State<AppState>, Path(token): Path<String>) -> Response {
    let inv = load(&state, &token).await;
    let name = String::new();
    render(&state, token, inv, name, String::new(), String::new()).await
}

#[derive(Deserialize)]
pub struct AcceptForm {
    #[serde(default)]
    name: String,
    #[serde(default)]
    method: String,
    #[serde(default)]
    password: String,
}

/// `POST /invite/{token}`: `people::accept_invitation` with the form's choice.
async fn accept(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(token): Path<String>,
    Form(f): Form<AcceptForm>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    if f.method == "passkey" {
        // Only reached without script: auth.js handles passkeys itself.
        let inv = load(&state, &token).await;
        return with_status(
            StatusCode::BAD_REQUEST,
            render(
                &state,
                token,
                inv,
                f.name,
                f.method,
                "A passkey needs JavaScript in this browser. Turn it on, or choose a password."
                    .into(),
            )
            .await,
        );
    }
    let res = people::accept_invitation(
        State(state.clone()),
        Path(token.clone()),
        ApiJson(people::AcceptInput {
            name: f.name.clone(),
            method: f.method.clone(),
            password: Some(f.password),
        }),
    )
    .await;
    match res {
        Ok(axum::Json(v)) if v["next"] == "sso" => {
            gate::see_other(v["redirect_url"].as_str().unwrap_or("/sign-in"))
        }
        Ok(axum::Json(v)) => to_second_step(&state, &v, gate::DEFAULT_NEXT),
        Err(e) => {
            let status = e.status;
            let inv = load(&state, &token).await;
            with_status(
                status,
                render(&state, token, inv, f.name, f.method, e.message).await,
            )
        }
    }
}
