//! JSON API for sites and their domains, with their operations (`OPS`, an MCP tool each).
//!
//! | Route | Operation |
//! |---|---|
//! | `GET /api/v1/sites` | `sites.list`: the sites the caller can reach, the current one marked |
//! | `POST /api/v1/sites` | `sites.create`: add a site (install administrators) |
//! | `GET /api/v1/sites/{id}` | `sites.get`: a site and its addresses |
//! | `POST /api/v1/sites/{id}/domains` | `sites.domains.add` |
//! | `DELETE /api/v1/sites/{id}/domains/{host}` | `sites.domains.remove` |
//!
//! An agent's token is for one site (`agent_token.site_id`), so an agent only ever sees its own.
use super::manage::{self, SiteRow};
use crate::AppState;
use crate::auth::{ApiError, ApiResult, CurrentPrincipal, permissions};
use crate::manifest::{Auth, Body, Kind, Method, Route, Routes};
use crate::mcp::registry::{Effect, Op, obj, string, uuid};
use axum::{
    Json,
    extract::{Path, State},
    routing::{delete, get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

const JSON: &str = "application/json";
const NO_SUCH: &[(&str, &str)] = &[("id", "01938a00-0000-7000-8000-0000000000ff")];

pub fn routes(r: Routes) -> Routes {
    const API: Route = Route {
        auth: Auth::Admin,
        kind: Kind::Json,
        ..Route::GET
    };
    r.add(
        Route {
            path: "/api/v1/sites",
            ..API
        },
        get(list),
    )
    .add(
        Route {
            method: Method::Post,
            path: "/api/v1/sites",
            body: Some(Body {
                content_type: JSON,
                data: "{}",
            }),
            load_test: false, // makes a site
            expect_status: 400,
            ..API
        },
        post(create),
    )
    .add(
        Route {
            path: "/api/v1/sites/{id}",
            params: NO_SUCH,
            expect_status: 404,
            ..API
        },
        get(show),
    )
    .add(
        Route {
            method: Method::Post,
            path: "/api/v1/sites/{id}/domains",
            params: NO_SUCH,
            body: Some(Body {
                content_type: JSON,
                data: "{\"host\":\"www.example.org\"}",
            }),
            load_test: false, // changes where a site answers
            expect_status: 404,
            ..API
        },
        post(add_domain),
    )
    .add(
        Route {
            method: Method::Delete,
            path: "/api/v1/sites/{id}/domains/{host}",
            params: &[
                ("id", "01938a00-0000-7000-8000-0000000000ff"),
                ("host", "www.example.org"),
            ],
            load_test: false, // changes where a site answers
            expect_status: 404,
            ..API
        },
        delete(remove_domain),
    )
    .add(
        Route {
            method: Method::Delete,
            path: "/api/v1/sites/{id}",
            params: NO_SUCH,
            query: "confirm=Nothing",
            load_test: false, // removes a site
            expect_status: 404,
            ..API
        },
        delete(remove_site),
    )
}

pub const OPS: &[Op] = &[
    Op {
        name: "sites.list",
        title: "List sites",
        description: "The sites this install runs that you can reach, oldest first, with each one's address; `current` is the site this request is for. An agent sees only its own site.",
        path: "/api/v1/sites",
        ..Op::GET
    },
    Op {
        name: "sites.create",
        title: "Add a site",
        description: "Adds a site at a new address. It starts with copies of this site's content types and workflows, and nothing else. Install administrators only.",
        method: Method::Post,
        path: "/api/v1/sites",
        permission: Some(permissions::SETTINGS_CHANGE),
        input: || {
            obj(
                json!({
                    "name": string("The site's name, as visitors know it"),
                    "address": string("Its address, like https://parks.portalder.gov"),
                    "time_zone": string("IANA time zone, like America/Toronto; default this site's")
                }),
                &["name", "address"],
            )
        },
        people_only: true,
        ..Op::write(Effect::Admin, "change")
    },
    Op {
        name: "sites.get",
        title: "Read a site",
        description: "A site you can reach: its name, address, time zone and every address it answers at.",
        path: "/api/v1/sites/{id}",
        input: || obj(json!({"id": uuid("The site")}), &["id"]),
        ..Op::GET
    },
    Op {
        name: "sites.domains.add",
        title: "Add an address to a site",
        description: "Makes a site also answer at another address (a host such as www.parks.portalder.gov). Install administrators only.",
        method: Method::Post,
        path: "/api/v1/sites/{id}/domains",
        permission: Some(permissions::SETTINGS_CHANGE),
        input: || {
            obj(
                json!({"id": uuid("The site"), "host": string("The address, like www.parks.portalder.gov")}),
                &["id", "host"],
            )
        },
        people_only: true,
        ..Op::write(Effect::Admin, "change")
    },
    Op {
        name: "sites.domains.remove",
        title: "Remove an address from a site",
        description: "The site stops answering at that address. A site's own address can't be removed; change it in Settings › Site basics. Install administrators only.",
        method: Method::Delete,
        path: "/api/v1/sites/{id}/domains/{host}",
        permission: Some(permissions::SETTINGS_CHANGE),
        input: || {
            obj(
                json!({"id": uuid("The site"), "host": string("The address to remove")}),
                &["id", "host"],
            )
        },
        people_only: true,
        ..Op::write(Effect::Delete, "delete")
    },
    Op {
        name: "sites.remove",
        title: "Remove a site",
        description: "Deletes a site and everything on it for good: content, media, menus, forms, settings and addresses (people keep their accounts). Give the site's exact name as `confirm`. Not the site this request is for, and not the install's last site. The deleting happens in the background. Install administrators only.",
        method: Method::Delete,
        path: "/api/v1/sites/{id}",
        permission: Some(permissions::SETTINGS_CHANGE),
        input: || {
            obj(
                json!({"id": uuid("The site"), "confirm": string("The site's name, exactly")}),
                &["id", "confirm"],
            )
        },
        query: &["confirm"],
        people_only: true,
        ..Op::write(Effect::Delete, "delete")
    },
];

fn site_json(s: &SiteRow, current: Option<Uuid>) -> Value {
    json!({
        "id": s.id,
        "name": s.name,
        "address": s.origin,
        "host": s.host,
        "time_zone": s.time_zone,
        "current": Some(s.id) == current,
    })
}

async fn list(State(s): State<AppState>, me: CurrentPrincipal) -> ApiResult<Json<Value>> {
    let current = super::current();
    let sites = manage::reachable(&s.db, &me).await?;
    Ok(Json(json!({
        "sites": sites.iter().map(|x| site_json(x, current)).collect::<Vec<_>>(),
    })))
}

/// The site, if `me` may see it: one they can reach, or any for those who manage sites.
async fn visible(s: &AppState, me: &CurrentPrincipal, id: Uuid) -> ApiResult<SiteRow> {
    let reach = manage::reachable(&s.db, me).await?;
    if let Some(x) = reach.into_iter().find(|x| x.id == id) {
        return Ok(x);
    }
    Err(ApiError::not_found("That site"))
}

async fn show(
    State(s): State<AppState>,
    me: CurrentPrincipal,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Value>> {
    let site = visible(&s, &me, id).await?;
    let domains = manage::domains(&s.db, id).await?;
    let mut v = site_json(&site, super::current());
    v["domains"] = json!(domains);
    Ok(Json(v))
}

async fn manager(s: &AppState, me: &CurrentPrincipal) -> ApiResult<()> {
    me.require(permissions::SETTINGS_CHANGE)?;
    if manage::may_manage(&s.db, me).await? {
        Ok(())
    } else {
        Err(super::shared_forbidden())
    }
}

#[derive(Deserialize)]
pub struct CreateInput {
    #[serde(default)]
    name: String,
    #[serde(default)]
    address: String,
    time_zone: Option<String>,
}

async fn create(
    State(s): State<AppState>,
    me: CurrentPrincipal,
    crate::auth::ApiJson(input): crate::auth::ApiJson<CreateInput>,
) -> ApiResult<(axum::http::StatusCode, Json<Value>)> {
    let name = input.name.trim();
    if name.is_empty() || name.chars().count() > 120 {
        return Err(ApiError::bad_request(
            "name_required",
            "Give the site a name, as visitors know it.",
        ));
    }
    manager(&s, &me).await?;
    let address = input.address.trim();
    let full = if address.contains("://") {
        address.to_owned()
    } else {
        format!("https://{address}")
    };
    if address.is_empty() || super::origin_and_host(&full).is_none() {
        return Err(ApiError::bad_request(
            "invalid_address",
            "Give the site's address, like https://parks.portalder.gov.",
        ));
    }
    let zone = input
        .time_zone
        .as_deref()
        .map(str::trim)
        .filter(|z| !z.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(crate::admin::content::fmt::site_zone_name);
    if jiff::tz::TimeZone::get(&zone).is_err() {
        return Err(ApiError::bad_request(
            "invalid_time_zone",
            "Give an IANA time zone, like America/Toronto.",
        ));
    }
    let id = match super::admin::api_create(&s, &me, name, &full, &zone).await {
        Ok(id) => id,
        Err(super::CreateError::HostTaken(h)) => {
            return Err(ApiError::conflict(
                "domain_taken",
                format!("A site already answers at {h}."),
            ));
        }
        Err(super::CreateError::BadAddress) => {
            return Err(ApiError::bad_request(
                "invalid_address",
                "Give the site's address, like https://parks.portalder.gov.",
            ));
        }
        Err(super::CreateError::Db(e)) => return Err(e.into()),
    };
    let site = manage::get(&s.db, id)
        .await?
        .ok_or_else(|| ApiError::not_found("That site"))?;
    Ok((
        axum::http::StatusCode::CREATED,
        Json(site_json(&site, super::current())),
    ))
}

#[derive(Deserialize)]
pub struct DomainInput {
    #[serde(default)]
    host: String,
}

async fn add_domain(
    State(s): State<AppState>,
    me: CurrentPrincipal,
    Path(id): Path<Uuid>,
    crate::auth::ApiJson(input): crate::auth::ApiJson<DomainInput>,
) -> ApiResult<(axum::http::StatusCode, Json<Value>)> {
    visible(&s, &me, id).await?;
    manager(&s, &me).await?;
    let host = manage::add_domain(&s.db, id, &input.host).await??;
    Ok((
        axum::http::StatusCode::CREATED,
        Json(json!({"host": host, "is_primary": false})),
    ))
}

async fn remove_domain(
    State(s): State<AppState>,
    me: CurrentPrincipal,
    Path((id, host)): Path<(Uuid, String)>,
) -> ApiResult<Json<Value>> {
    visible(&s, &me, id).await?;
    manager(&s, &me).await?;
    manage::remove_domain(&s.db, id, host.trim()).await??;
    Ok(Json(json!({"removed": host.trim()})))
}

#[derive(Deserialize)]
pub struct RemoveQuery {
    #[serde(default)]
    confirm: String,
}

async fn remove_site(
    State(s): State<AppState>,
    me: CurrentPrincipal,
    Path(id): Path<Uuid>,
    axum::extract::Query(q): axum::extract::Query<RemoveQuery>,
) -> ApiResult<(axum::http::StatusCode, Json<Value>)> {
    visible(&s, &me, id).await?;
    manager(&s, &me).await?;
    manage::queue_removal(&s.db, &me, id, &q.confirm).await?;
    Ok((
        axum::http::StatusCode::ACCEPTED,
        Json(json!({"removing": id})),
    ))
}
