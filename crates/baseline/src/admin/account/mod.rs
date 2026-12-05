//! Getting in and My account: sign-in (G01), the second step and its setup
//! (G02), reset access (G03), invitations (G04), the problem pages (G08) and
//! My account (H04).
//!
//! These are HTML forms over the JSON handlers in `crate::auth`: each form
//! handler checks the origin ([`gate::same_origin`]), calls the same function
//! the JSON route calls, and turns the answer into a redirect or a page.
//! Every screen works without script except passkeys (see `assets`).
//!
//! Between a correct password and the second step, the challenge token rides
//! in a short-lived HttpOnly cookie (`baseline_step`), never in the address.
use crate::AppState;
use crate::admin::gate;
use crate::auth::session;
use crate::manifest::{Auth, Body, Route, Routes};
use axum::{
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::Response,
    routing::get,
};
use serde_json::Value;

pub mod assets;
mod invite;
mod me;
mod reset;
mod setup;
mod sign_in;
mod ua;

pub use ua::describe as describe_user_agent;

pub const FORM: &str = "application/x-www-form-urlencoded";

/// A form body for the route manifest.
pub const fn form(data: &'static str) -> Option<Body> {
    Some(Body {
        content_type: FORM,
        data,
    })
}

pub fn routes(r: Routes) -> Routes {
    let r = assets::routes(r);
    let r = sign_in::routes(r);
    let r = setup::routes(r);
    let r = reset::routes(r);
    let r = invite::routes(r);
    let r = me::routes(r);
    problems(r)
}

/// G08 as real handlers: the admin's 404, and the offline page.
fn problems(r: Routes) -> Routes {
    r.add(
        Route {
            path: "/admin/{*rest}",
            params: &[("rest", "no-such-page")],
            auth: Auth::Editor,
            templates: &["crates/baseline/templates/admin/account/problem.html"],
            expect_status: 404,
            ..Route::GET
        },
        get(admin_not_found),
    )
    .add(
        Route {
            path: "/offline",
            templates: &["crates/baseline/templates/admin/account/problem.html"],
            ..Route::GET
        },
        get(|| async { gate::offline() }),
    )
}

/// An admin address nobody answers: sign in first, then the 404 page.
async fn admin_not_found(gate::SignedIn(_): gate::SignedIn) -> Response {
    gate::not_found()
}

// ---- The step cookie ------------------------------------------------------------

fn step_cookie_name(state: &AppState) -> &'static str {
    if state.auth.config.cookie_secure {
        "__Host-baseline_step"
    } else {
        "baseline_step"
    }
}

fn totp_cookie_name(state: &AppState) -> &'static str {
    if state.auth.config.cookie_secure {
        "__Host-baseline_totp"
    } else {
        "baseline_totp"
    }
}

pub(crate) fn read_step(headers: &HeaderMap, state: &AppState) -> Option<String> {
    session::read_cookie(headers, step_cookie_name(state)).filter(|s| !s.is_empty())
}

pub(crate) fn set_step(state: &AppState, token: &str) -> HeaderValue {
    session::cookie(&state.auth.config, step_cookie_name(state), token, 600)
}

pub(crate) fn clear_step(state: &AppState) -> HeaderValue {
    session::cookie(&state.auth.config, step_cookie_name(state), "", 0)
}

/// Copy every `Set-Cookie` from an API response onto ours (the session cookie).
pub(crate) fn carry_cookies(from: &Response, to: &mut Response) {
    for v in from.headers().get_all(header::SET_COOKIE) {
        to.headers_mut().append(header::SET_COOKIE, v.clone());
    }
}

/// After a correct password (sign-in, reset or invitation) the API answers
/// `{next: "totp" | "totp_setup", challenge}`: keep the challenge in the step
/// cookie and go to the second step, or to setting one up.
pub(crate) fn to_second_step(state: &AppState, v: &Value, next: &str) -> Response {
    let challenge = v["challenge"].as_str().unwrap_or_default();
    let path = if v["next"] == "totp_setup" {
        "/sign-in/set-up"
    } else {
        "/sign-in/second-step"
    };
    let location = if next == gate::DEFAULT_NEXT {
        path.to_string()
    } else {
        format!("{path}?next={}", gate::enc(next))
    };
    let mut res = gate::see_other(&location);
    res.headers_mut()
        .append(header::SET_COOKIE, set_step(state, challenge));
    res
}

/// A page answered with the API error's status (a form shown again with its message).
pub(crate) fn with_status(status: StatusCode, res: Response) -> Response {
    let mut res = res;
    if res.status() == StatusCode::OK {
        *res.status_mut() = status;
    }
    res
}

/// The body of an API response as JSON (for handlers that answer `Response`).
pub(crate) async fn json_body(res: Response) -> Value {
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20)
        .await
        .unwrap_or_default();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

/// "Oct 3", "today", "yesterday", or "Oct 3, 2025" outside this year.
pub(crate) fn day(at: chrono::DateTime<chrono::Utc>) -> String {
    let now = chrono::Utc::now();
    let d = at.date_naive();
    let today = now.date_naive();
    if d == today {
        "today".into()
    } else if Some(d) == today.pred_opt() {
        "yesterday".into()
    } else if d.format("%Y").to_string() == today.format("%Y").to_string() {
        at.format("%b %-d").to_string()
    } else {
        at.format("%b %-d, %Y").to_string()
    }
}

/// "just now", "5 minutes ago", "3 hours ago", "yesterday", "4 days ago".
pub(crate) fn ago(at: chrono::DateTime<chrono::Utc>) -> String {
    let secs = (chrono::Utc::now() - at).num_seconds().max(0);
    match secs {
        0..60 => "just now".into(),
        60..3600 => plural(secs / 60, "minute"),
        3600..86400 => plural(secs / 3600, "hour"),
        86400..172800 => "yesterday".into(),
        _ => plural(secs / 86400, "day"),
    }
}

fn plural(n: i64, unit: &str) -> String {
    format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_days() {
        let now = chrono::Utc::now();
        assert_eq!(day(now), "today");
        assert_eq!(ago(now), "just now");
        assert_eq!(ago(now - chrono::Duration::minutes(1)), "1 minute ago");
        assert_eq!(ago(now - chrono::Duration::days(3)), "3 days ago");
    }
}
