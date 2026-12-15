//! The installer, G05–G07, on the bare layout (no menu).
//!
//! 1. Site and first admin (G05): saves the site's name and address and makes
//!    the owner with `people::create_owner` (the auth bootstrap): an invited
//!    administrator with emergency access. The browser that did it keeps the
//!    invitation token in an HttpOnly cookie, so only it can go on.
//! 2. Database and checks (G06), each with a fix in plain words.
//! 3. Starting point (G07): blank, a starter site, or import from Drupal (which saves the
//!    Drupal address and starts the import's read-only plan; Content › Import takes it from
//!    there). Then on to the owner's invitation (G04) to choose a passkey or password.
//!
//! With `BASELINE_INSTALL_TOKEN` set, step 1 also asks for that value ("Install code"), so only
//! someone who can read the server's settings can claim a new install (docs/install.md).
//! `people::create_owner` enforces it, so the JSON door (`POST /api/v1/auth/bootstrap`) needs
//! it too.
//!
//! The installer is open only while no active administrator exists. After
//! that every step shows "Baseline is installed" (200, so the gates can scan
//! it) and changes nothing.
use crate::AppState;
use crate::admin::account::form;
use crate::admin::gate::{self, Site};
use crate::auth::{crypto, people, session};
use crate::manifest::{Kind, Route, Routes};
use askama::Template;
use axum::{
    Form,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::Response,
    routing::{get, post},
};
use serde::Deserialize;
use uuid::Uuid;

pub mod checks;
pub mod starter;

const T_SITE: &[&str] = &[
    "crates/baseline/templates/admin/install/site.html",
    "crates/baseline/templates/admin/install/locked.html",
];
const T_CHECKS: &[&str] = &[
    "crates/baseline/templates/admin/install/checks.html",
    "crates/baseline/templates/admin/install/locked.html",
];
const T_START: &[&str] = &[
    "crates/baseline/templates/admin/install/start.html",
    "crates/baseline/templates/admin/install/locked.html",
];

pub fn routes(r: Routes) -> Routes {
    r.add(
        Route {
            path: "/install",
            templates: T_SITE,
            ..Route::GET
        },
        get(site_page),
    )
    .add(
        Route {
            path: "/install",
            // Missing fields: 400 whatever state the install is in.
            body: form("site_name="),
            kind: Kind::Html,
            expect_status: 400,
            templates: T_SITE,
            load_test: false, // creates the owner on a fresh install
            ..Route::POST
        },
        post(save_site),
    )
    .add(
        Route {
            path: "/install/checks",
            templates: T_CHECKS,
            // Only the browser that did step 1 sees it; anyone else goes back to step 1.
            kind: Kind::Redirect,
            expect_status: 303,
            ..Route::GET
        },
        get(checks_page),
    )
    .add(
        Route {
            path: "/install/checks",
            body: form(""),
            templates: T_CHECKS,
            load_test: false, // runs the checks, which call out to the origin
            ..Route::POST
        },
        post(checks_continue),
    )
    .add(
        Route {
            path: "/install/start",
            templates: T_START,
            kind: Kind::Redirect,
            expect_status: 303,
            ..Route::GET
        },
        get(start_page),
    )
    .add(
        Route {
            path: "/install/start",
            body: form("start=blank"),
            templates: T_START,
            load_test: false, // may create pages on a fresh install
            ..Route::POST
        },
        post(finish),
    )
}

// ---- Where the install is ----------------------------------------------------------

enum Stage {
    /// An active administrator exists: locked.
    Installed,
    /// Nobody yet: step 1 is open.
    Fresh,
    /// Step 1 was done in this browser.
    Ours { owner: Uuid, token: String },
    /// Step 1 was done in another browser.
    Elsewhere,
}

fn cookie_name(state: &AppState) -> &'static str {
    if state.auth.config.cookie_secure {
        "__Host-baseline_install"
    } else {
        "baseline_install"
    }
}

async fn stage(state: &AppState, headers: &HeaderMap) -> Result<Stage, Response> {
    let token = session::read_cookie(headers, cookie_name(state)).unwrap_or_default();
    let row: (bool, bool, Option<Uuid>) = crate::timing::db(
        sqlx::query_as(
            "SELECT
               EXISTS (SELECT 1 FROM person pe
                         JOIN principal_role pr ON pr.principal_id = pe.id
                         JOIN role r ON r.id = pr.role_id
                        WHERE pe.status = 'active' AND '*' = ANY (r.permissions)),
               EXISTS (SELECT 1 FROM person),
               (SELECT i.person_id FROM invitation i JOIN person pe ON pe.id = i.person_id
                 WHERE i.token_hash = $1 AND i.accepted_at IS NULL AND i.expires_at > now()
                   AND pe.emergency_access)",
        )
        .bind(crypto::hash_token(&token))
        .fetch_one(&state.db),
    )
    .await
    .map_err(gate::internal)?;
    Ok(match row {
        (true, _, _) => Stage::Installed,
        (false, false, _) => Stage::Fresh,
        (false, true, Some(owner)) if !token.is_empty() => Stage::Ours { owner, token },
        _ => Stage::Elsewhere,
    })
}

#[derive(Template)]
#[template(path = "admin/install/locked.html")]
struct Locked {
    elsewhere: bool,
}

fn locked(st: &Stage) -> Response {
    gate::render(&Locked {
        elsewhere: matches!(st, Stage::Elsewhere),
    })
}

// ---- G05 Site and first admin --------------------------------------------------------

#[derive(Template)]
#[template(path = "admin/install/site.html")]
struct SitePage {
    step: u8,
    site_name: String,
    site_address: String,
    name: String,
    email: String,
    /// Ask for the install code (`BASELINE_INSTALL_TOKEN` is set).
    ask_code: bool,
    error: String,
}

async fn site_page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    match stage(&state, &headers).await {
        Err(r) => r,
        Ok(Stage::Fresh) => gate::render(&SitePage {
            step: 1,
            site_name: String::new(),
            site_address: state.auth.config.base(),
            name: String::new(),
            email: String::new(),
            ask_code: state.auth.config.install_token.is_some(),
            error: String::new(),
        }),
        Ok(Stage::Ours { .. }) => gate::see_other("/install/checks"),
        Ok(st) => locked(&st),
    }
}

#[derive(Deserialize)]
pub struct SiteForm {
    #[serde(default)]
    site_name: String,
    #[serde(default)]
    site_address: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    email: String,
    #[serde(default)]
    install_code: String,
}

fn check_address(s: &str) -> Result<String, String> {
    let u = url::Url::parse(s.trim()).map_err(|_| {
        "Enter the site's address with https://, like https://example.org.".to_string()
    })?;
    if !matches!(u.scheme(), "https" | "http") || u.host_str().is_none() {
        return Err("Enter the site's address with https://, like https://example.org.".into());
    }
    Ok(u.origin().ascii_serialization())
}

async fn save_site(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(f): Form<SiteForm>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    // Checked before the install's state, so a bad form always answers 400.
    let again = |error: String| {
        gate::render_status(
            StatusCode::BAD_REQUEST,
            &SitePage {
                step: 1,
                site_name: f.site_name.clone(),
                site_address: f.site_address.clone(),
                name: f.name.clone(),
                email: f.email.clone(),
                // Never sent back: it is typed again.
                ask_code: state.auth.config.install_token.is_some(),
                error,
            },
        )
    };
    let site_name = f.site_name.trim();
    if site_name.is_empty() {
        return again("Enter the site's name, as visitors know it.".into());
    }
    let origin = match check_address(&f.site_address) {
        Ok(o) => o,
        Err(e) => return again(e),
    };
    if f.name.trim().is_empty() {
        return again("Enter your name.".into());
    }
    match stage(&state, &headers).await {
        Err(r) => return r,
        Ok(Stage::Fresh) => {}
        Ok(Stage::Ours { .. }) => return gate::see_other("/install/checks"),
        Ok(st) => return locked(&st),
    }
    // Before anything is written: without the code, a stranger changes nothing.
    // (`create_owner` checks it again; that is the lock, this keeps the site row untouched.)
    if !state.auth.config.install_code_matches(&f.install_code) {
        tracing::warn!("install refused: wrong or missing install code");
        return again(people::INSTALL_CODE_NEEDED.into());
    }
    let saved = crate::timing::db(
        sqlx::query(
            "WITH updated AS (
               UPDATE site SET name = $2, origin = $3
                WHERE id = COALESCE($4::uuid, site_only()) RETURNING id)
             INSERT INTO site (id, name, origin) SELECT $1, $2, $3 WHERE NOT EXISTS (SELECT 1 FROM updated)",
        )
        .bind(Uuid::now_v7())
        .bind(site_name)
        .bind(&origin)
        .bind(crate::sites::current()).execute(&state.db),
    )
    .await;
    if let Err(e) = saved {
        return gate::internal(e);
    }
    match people::create_owner(&state, f.name.trim(), &f.email, &f.install_code).await {
        Ok((_, token)) => {
            let mut res = gate::see_other("/install/checks");
            res.headers_mut().append(
                header::SET_COOKIE,
                session::cookie(&state.auth.config, cookie_name(&state), &token, 86_400),
            );
            res
        }
        Err(e) if e.status.is_client_error() => again(e.message),
        Err(e) => gate::api_problem(e),
    }
}

// ---- G06 Database and checks -----------------------------------------------------------

#[derive(Template)]
#[template(path = "admin/install/checks.html")]
struct ChecksPage {
    step: u8,
    db: checks::DbInfo,
    checks: Vec<checks::Check>,
    blocked: bool,
}

async fn render_checks(state: &AppState, status: StatusCode) -> Response {
    let list = checks::run(state).await;
    let blocked = list.iter().any(|c| c.kind == "failed");
    gate::render_status(
        status,
        &ChecksPage {
            step: 2,
            db: checks::db_info(&state.config.database_url),
            checks: list,
            blocked,
        },
    )
}

async fn checks_page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    match stage(&state, &headers).await {
        Err(r) => r,
        Ok(Stage::Ours { .. }) => render_checks(&state, StatusCode::OK).await,
        Ok(_) => gate::see_other("/install"),
    }
}

async fn checks_continue(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    match stage(&state, &headers).await {
        Err(r) => r,
        Ok(Stage::Ours { .. }) => {
            let list = checks::run(&state).await;
            if list.iter().any(|c| c.kind == "failed") {
                render_checks(&state, StatusCode::CONFLICT).await
            } else {
                gate::see_other("/install/start")
            }
        }
        Ok(_) => gate::see_other("/install"),
    }
}

// ---- G07 Starting point --------------------------------------------------------------

#[derive(Template)]
#[template(path = "admin/install/start.html")]
struct StartPage {
    step: u8,
    site: Site,
    choice: String,
    error: String,
    drupal_url: String,
    url_error: String,
    errors: baseline_ui::FormErrors,
}

async fn start_page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    match stage(&state, &headers).await {
        Err(r) => r,
        Ok(Stage::Ours { .. }) => gate::render(&StartPage {
            step: 3,
            site: gate::site(&state).await,
            choice: "starter".into(),
            error: String::new(),
            drupal_url: String::new(),
            url_error: String::new(),
            errors: baseline_ui::FormErrors::new(),
        }),
        Ok(_) => gate::see_other("/install"),
    }
}

#[derive(Deserialize)]
pub struct StartForm {
    #[serde(default)]
    start: String,
    #[serde(default)]
    drupal_url: String,
}

async fn finish(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(f): Form<StartForm>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    let (owner, token) = match stage(&state, &headers).await {
        Err(r) => return r,
        Ok(Stage::Ours { owner, token }) => (owner, token),
        Ok(_) => return gate::see_other("/install"),
    };
    if f.start == "starter" {
        let site = gate::site(&state).await;
        // Only once: a second press finds the pages already there.
        let have: bool = crate::timing::db(
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM content_item)").fetch_one(&state.db),
        )
        .await
        .unwrap_or(false);
        if !have && let Err(e) = starter::create(&state.db, owner, &site.name).await {
            return gate::render_status(
                StatusCode::INTERNAL_SERVER_ERROR,
                &StartPage {
                    step: 3,
                    site,
                    choice: f.start,
                    error: format!(
                        "The starter pages could not be made, so nothing was added. Choose Blank site, or try again. ({e})"
                    ),
                    drupal_url: f.drupal_url,
                    url_error: String::new(),
                    errors: baseline_ui::FormErrors::new(),
                },
            );
        }
    }
    if f.start == "drupal" {
        // The plan starts now, as the owner; after signing in, Content › Import shows it.
        let input = crate::import::SourceInput {
            url: f.drupal_url.clone(),
            ..crate::import::SourceInput::default()
        };
        let owner_actor = crate::content::Actor::system(owner);
        if let Err(p) = crate::import::save_source(&state.db, &owner_actor, None, input).await {
            let message = p
                .errors
                .first()
                .map(|e| e.message.clone())
                .unwrap_or_else(|| p.title.clone());
            let mut errors = baseline_ui::FormErrors::new();
            errors.add("drupal_url", message.clone());
            return gate::render_status(
                StatusCode::UNPROCESSABLE_ENTITY,
                &StartPage {
                    step: 3,
                    site: gate::site(&state).await,
                    choice: f.start,
                    error: String::new(),
                    drupal_url: f.drupal_url,
                    url_error: message,
                    errors: errors.finish(),
                },
            );
        }
    }
    let mut res = gate::see_other(&format!("/invite/{token}"));
    res.headers_mut().append(
        header::SET_COOKIE,
        session::cookie(&state.auth.config, cookie_name(&state), "", 0),
    );
    res
}

#[cfg(test)]
mod tests {
    #[test]
    fn site_address_is_an_origin() {
        assert_eq!(
            super::check_address("https://portalder.gov/about").unwrap(),
            "https://portalder.gov"
        );
        assert!(super::check_address("portalder.gov").is_err());
        assert!(super::check_address("ftp://x.org").is_err());
    }
}
