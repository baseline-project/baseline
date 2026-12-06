//! Sign-in and people JSON API: `/api/v1/auth/*`, `/api/v1/people/*`, and the
//! OIDC callback at `/sso/callback`. Handlers live in `crate::auth`.
//!
//! Every mutating endpoint takes JSON (or no body). Cross-site pages cannot
//! send `application/json` or `DELETE` without a CORS preflight, which this
//! server never grants, and the cookie is SameSite=Lax: that is the CSRF guard.
use crate::auth::{dev, oidc, passkey, password, people, totp};
use crate::manifest::{Auth, Body, Kind, Route, Routes};
use axum::routing::{delete, get, patch, post, put};

const JSON: &str = "application/json";
const fn body(data: &'static str) -> Option<Body> {
    Some(Body {
        content_type: JSON,
        data,
    })
}

const ADMIN_ID: &[(&str, &str)] = &[("id", dev::LOADTEST_ADMIN_ID_STR)];
const PROVIDER_ID: &[(&str, &str)] = &[("id", dev::LOADTEST_PROVIDER_ID_STR)];
const NO_SUCH_ID: &[(&str, &str)] = &[("id", "01938a00-0000-7000-8000-0000000000ff")];
const TOKEN: &[(&str, &str)] = &[("token", "no-such-token")];

/// Public JSON endpoint.
const PUB_GET: Route = Route {
    kind: Kind::Json,
    ..Route::GET
};
const PUB_POST: Route = Route {
    kind: Kind::Json,
    expect_status: 200,
    ..Route::POST
};
/// Signed-in JSON endpoint.
const ME_GET: Route = Route {
    auth: Auth::Editor,
    ..PUB_GET
};
const ME_POST: Route = Route {
    auth: Auth::Editor,
    ..PUB_POST
};
/// Admin JSON endpoint.
const ADMIN_GET: Route = Route {
    auth: Auth::Admin,
    ..PUB_GET
};
const ADMIN_POST: Route = Route {
    auth: Auth::Admin,
    ..PUB_POST
};

pub fn routes(r: Routes) -> Routes {
    let r = sign_in(r);
    let r = me(r);
    let r = sso(r);
    people_routes(r)
}

fn sign_in(r: Routes) -> Routes {
    r.add(
        Route {
            path: "/api/v1/auth/start",
            body: body(r#"{"email":"someone@example.org"}"#),
            ..PUB_POST
        },
        post(oidc::start),
    )
    .add(
        Route {
            path: "/api/v1/auth/methods",
            ..PUB_GET
        },
        get(oidc::methods),
    )
    .add(
        Route {
            path: "/api/v1/auth/password",
            body: body(r#"{"email":"nobody@example.org","password":"not the password"}"#),
            expect_status: 401,
            // Argon2id takes ~50ms on purpose; outside the 15ms budget by design.
            load_test: false,
            ..PUB_POST
        },
        post(password::sign_in),
    )
    .add(
        Route {
            path: "/api/v1/auth/second-step",
            body: body(r#"{"challenge":"none","code":"000000"}"#),
            expect_status: 400,
            ..PUB_POST
        },
        post(password::second_step),
    )
    .add(
        Route {
            path: "/api/v1/auth/second-step/later",
            body: body(r#"{"challenge":"none"}"#),
            expect_status: 400,
            ..PUB_POST
        },
        post(password::later),
    )
    .add(
        Route {
            path: "/api/v1/auth/totp/setup",
            body: body("{}"),
            expect_status: 401,
            ..PUB_POST
        },
        post(totp::setup),
    )
    .add(
        Route {
            path: "/api/v1/auth/totp/confirm",
            body: body(r#"{"setup_id":"none","code":"000000"}"#),
            expect_status: 400,
            ..PUB_POST
        },
        post(totp::confirm),
    )
    .add(
        Route {
            path: "/api/v1/auth/passkeys/login/start",
            body: body("{}"),
            ..PUB_POST
        },
        post(passkey::login_start),
    )
    .add(
        Route {
            path: "/api/v1/auth/passkeys/login/finish",
            body: body(r#"{"challenge":"none","credential":{}}"#),
            expect_status: 422,
            ..PUB_POST
        },
        post(passkey::login_finish),
    )
    .add(
        Route {
            path: "/api/v1/auth/passkeys/register/finish",
            body: body(r#"{"challenge":"none","credential":{}}"#),
            expect_status: 422,
            ..PUB_POST
        },
        post(passkey::register_finish),
    )
    .add(
        Route {
            path: "/api/v1/auth/invitations/{token}",
            params: TOKEN,
            expect_status: 410,
            ..PUB_GET
        },
        get(people::show_invitation),
    )
    .add(
        Route {
            path: "/api/v1/auth/invitations/{token}/accept",
            params: TOKEN,
            body: body(
                r#"{"name":"Sample","method":"password","password":"long enough password"}"#,
            ),
            expect_status: 410,
            ..PUB_POST
        },
        post(people::accept_invitation),
    )
    .add(
        Route {
            path: "/api/v1/auth/reset",
            body: body(r#"{"email":"nobody@example.org"}"#),
            expect_status: 202,
            // Rate-limited to five per account, and may send mail.
            load_test: false,
            ..PUB_POST
        },
        post(people::request_reset),
    )
    .add(
        Route {
            path: "/api/v1/auth/reset/{token}",
            params: TOKEN,
            expect_status: 410,
            ..PUB_GET
        },
        get(people::show_reset),
    )
    .add(
        Route {
            path: "/api/v1/auth/reset/{token}",
            params: TOKEN,
            body: body(r#"{"password":"long enough password"}"#),
            expect_status: 410,
            ..PUB_POST
        },
        post(people::complete_reset),
    )
    .add(
        Route {
            path: "/api/v1/auth/sign-out",
            ..PUB_POST
        },
        post(people::sign_out),
    )
    .add(
        Route {
            path: "/api/v1/auth/bootstrap",
            body: body(r#"{"name":"Owner","email":"not an email"}"#),
            expect_status: 400,
            ..PUB_POST
        },
        post(people::bootstrap),
    )
}

fn me(r: Routes) -> Routes {
    r.add(
        Route {
            path: "/api/v1/auth/me",
            ..ME_GET
        },
        get(people::me),
    )
    .add(
        Route {
            method: crate::manifest::Method::Patch,
            path: "/api/v1/auth/me",
            body: body("{}"),
            expect_status: 204,
            ..ME_POST
        },
        patch(people::update_me),
    )
    .add(
        Route {
            path: "/api/v1/auth/sessions",
            ..ME_GET
        },
        get(people::my_sessions),
    )
    .add(
        Route {
            method: crate::manifest::Method::Delete,
            path: "/api/v1/auth/sessions/{id}",
            params: NO_SUCH_ID,
            expect_status: 404,
            load_test: false, // would end sessions
            ..ME_POST
        },
        delete(people::revoke_my_session),
    )
    .add(
        Route {
            path: "/api/v1/auth/sign-out-everywhere",
            load_test: false, // would end the load test's own session
            ..ME_POST
        },
        post(people::sign_out_everywhere),
    )
    .add(
        Route {
            method: crate::manifest::Method::Put,
            path: "/api/v1/auth/me/password",
            body: body(r#"{"new_password":"long enough password"}"#),
            expect_status: 204,
            load_test: false, // Argon2id, ~50ms by design
            ..ME_POST
        },
        put(password::change),
    )
    .add(
        Route {
            path: "/api/v1/auth/me/passkeys",
            ..ME_GET
        },
        get(passkey::list_mine),
    )
    .add(
        Route {
            method: crate::manifest::Method::Patch,
            path: "/api/v1/auth/me/passkeys/{id}",
            params: NO_SUCH_ID,
            body: body(r#"{"name":"Laptop"}"#),
            expect_status: 404,
            load_test: false, // sample id does not exist
            ..ME_POST
        },
        patch(passkey::rename_mine),
    )
    .add(
        Route {
            method: crate::manifest::Method::Delete,
            path: "/api/v1/auth/me/passkeys/{id}",
            params: NO_SUCH_ID,
            expect_status: 404,
            load_test: false, // sample id does not exist
            ..ME_POST
        },
        delete(passkey::delete_mine),
    )
    .add(
        Route {
            path: "/api/v1/auth/passkeys/register/start",
            ..ME_POST
        },
        post(passkey::register_start),
    )
    .add(
        Route {
            method: crate::manifest::Method::Delete,
            path: "/api/v1/auth/me/totp",
            expect_status: 204,
            load_test: false, // removes a sign-in method
            ..ME_POST
        },
        delete(totp::remove),
    )
    .add(
        Route {
            path: "/api/v1/auth/me/recovery-codes",
            expect_status: 400,
            load_test: false, // replaces recovery codes
            ..ME_POST
        },
        post(totp::regenerate_codes),
    )
}

fn sso(r: Routes) -> Routes {
    r.add(
        Route {
            path: "/api/v1/auth/oidc/{id}/start",
            params: NO_SUCH_ID,
            kind: Kind::Redirect,
            expect_status: 303,
            ..Route::GET
        },
        get(oidc::flow_start),
    )
    .add(
        Route {
            path: "/sso/callback",
            kind: Kind::Redirect,
            expect_status: 303,
            ..Route::GET
        },
        get(oidc::callback),
    )
    .add(
        Route {
            path: "/api/v1/auth/oidc/callback",
            kind: Kind::Redirect,
            expect_status: 303,
            ..Route::GET
        },
        get(oidc::callback),
    )
    .add(
        Route {
            path: "/api/v1/auth/providers",
            ..ADMIN_GET
        },
        get(oidc::list_providers),
    )
    .add(
        Route {
            path: "/api/v1/auth/providers",
            body: body(r#"{}"#),
            expect_status: 400,
            load_test: false, // creates providers
            ..ADMIN_POST
        },
        post(oidc::create_provider),
    )
    .add(
        Route {
            path: "/api/v1/auth/providers/test",
            body: body(r#"{"issuer_url":"https://idp.invalid"}"#),
            load_test: false, // calls out to the provider
            ..ADMIN_POST
        },
        post(oidc::test_unsaved),
    )
    .add(
        Route {
            path: "/api/v1/auth/providers/{id}",
            params: PROVIDER_ID,
            ..ADMIN_GET
        },
        get(oidc::get_provider),
    )
    .add(
        Route {
            method: crate::manifest::Method::Patch,
            path: "/api/v1/auth/providers/{id}",
            params: PROVIDER_ID,
            body: body("{}"),
            load_test: false, // writes settings
            ..ADMIN_POST
        },
        patch(oidc::update_provider),
    )
    .add(
        Route {
            method: crate::manifest::Method::Delete,
            path: "/api/v1/auth/providers/{id}",
            params: NO_SUCH_ID,
            expect_status: 404,
            load_test: false, // deletes
            ..ADMIN_POST
        },
        delete(oidc::delete_provider),
    )
    .add(
        Route {
            path: "/api/v1/auth/providers/{id}/test",
            params: PROVIDER_ID,
            load_test: false, // calls out to the provider
            ..ADMIN_POST
        },
        post(oidc::test_provider),
    )
    .add(
        Route {
            path: "/api/v1/auth/providers/{id}/mapping",
            params: PROVIDER_ID,
            ..ADMIN_GET
        },
        get(oidc::get_mapping),
    )
    .add(
        Route {
            method: crate::manifest::Method::Put,
            path: "/api/v1/auth/providers/{id}/mapping",
            params: PROVIDER_ID,
            body: body(r#"{"remove_stale_roles":true,"rules":[]}"#),
            load_test: false, // writes settings
            ..ADMIN_POST
        },
        put(oidc::put_mapping),
    )
    .add(
        Route {
            path: "/api/v1/auth/providers/{id}/mapping/check",
            params: PROVIDER_ID,
            body: body(r#"{"email":"someone@example.org","groups":["Staff"]}"#),
            ..ADMIN_POST
        },
        post(oidc::check_person),
    )
}

fn people_routes(r: Routes) -> Routes {
    r.add(
        Route {
            path: "/api/v1/people",
            ..ADMIN_GET
        },
        get(people::list),
    )
    .add(
        Route {
            path: "/api/v1/people/invitations",
            body: body(r#"{"email":"new.person@example.org"}"#),
            expect_status: 201,
            load_test: false, // sends mail
            ..ADMIN_POST
        },
        post(people::create_invitation),
    )
    .add(
        Route {
            path: "/api/v1/people/roles",
            ..ADMIN_GET
        },
        get(people::list_roles),
    )
    .add(
        Route {
            path: "/api/v1/people/roles",
            body: body(r#"{"name":"Sample role"}"#),
            expect_status: 201,
            load_test: false, // creates roles
            ..ADMIN_POST
        },
        post(people::create_role),
    )
    .add(
        Route {
            path: "/api/v1/people/roles/{id}",
            method: crate::manifest::Method::Patch,
            params: NO_SUCH_ID,
            body: body("{}"),
            expect_status: 404,
            load_test: false, // sample id does not exist
            ..ADMIN_POST
        },
        patch(people::update_role),
    )
    .add(
        Route {
            path: "/api/v1/people/roles/{id}",
            method: crate::manifest::Method::Delete,
            params: NO_SUCH_ID,
            expect_status: 404,
            load_test: false, // deletes
            ..ADMIN_POST
        },
        delete(people::delete_role),
    )
    .add(
        Route {
            path: "/api/v1/people/permissions",
            ..ADMIN_GET
        },
        get(people::permission_catalogue),
    )
    .add(
        Route {
            path: "/api/v1/people/agents",
            ..ADMIN_GET
        },
        get(people::list_agents),
    )
    .add(
        Route {
            path: "/api/v1/people/agents",
            body: body(r#"{"name":"Sample agent"}"#),
            expect_status: 201,
            load_test: false, // creates agents
            ..ADMIN_POST
        },
        post(people::create_agent),
    )
    .add(
        Route {
            path: "/api/v1/people/{id}",
            params: ADMIN_ID,
            ..ADMIN_GET
        },
        get(people::get),
    )
    .add(
        Route {
            method: crate::manifest::Method::Patch,
            path: "/api/v1/people/{id}",
            params: ADMIN_ID,
            body: body("{}"),
            expect_status: 204,
            load_test: false, // writes
            ..ADMIN_POST
        },
        patch(people::update),
    )
    .add(
        Route {
            method: crate::manifest::Method::Put,
            path: "/api/v1/people/{id}/roles",
            params: ADMIN_ID,
            body: body(r#"{"roles":[]}"#),
            load_test: false, // would take the load test's own roles away
            ..ADMIN_POST
        },
        put(people::set_roles),
    )
    .add(
        Route {
            method: crate::manifest::Method::Put,
            path: "/api/v1/people/{id}/emergency-access",
            params: ADMIN_ID,
            body: body(r#"{"enabled":true}"#),
            expect_status: 204,
            load_test: false, // writes
            ..ADMIN_POST
        },
        put(people::set_emergency_access),
    )
    .add(
        Route {
            path: "/api/v1/people/{id}/sessions",
            params: ADMIN_ID,
            ..ADMIN_GET
        },
        get(people::person_sessions),
    )
    .add(
        Route {
            method: crate::manifest::Method::Delete,
            path: "/api/v1/people/{id}/sessions/{session_id}",
            params: &[
                ("id", dev::LOADTEST_ADMIN_ID_STR),
                ("session_id", "01938a00-0000-7000-8000-0000000000ff"),
            ],
            expect_status: 404,
            load_test: false, // ends sessions
            ..ADMIN_POST
        },
        delete(people::revoke_person_session),
    )
    .add(
        Route {
            path: "/api/v1/people/{id}/sign-out-everywhere",
            params: ADMIN_ID,
            load_test: false, // would end the load test's own session
            ..ADMIN_POST
        },
        post(people::person_sign_out_everywhere),
    )
    .add(
        Route {
            path: "/api/v1/people/{id}/reset-second-step",
            params: ADMIN_ID,
            expect_status: 204,
            load_test: false, // ends sessions
            ..ADMIN_POST
        },
        post(people::reset_second_step),
    )
}
