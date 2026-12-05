//! JSON API for the page frame (S13). Every call needs `structure.change`.
//!
//! | Method and path | What |
//! |---|---|
//! | `GET /api/v1/page-frames` | every frame, with the content types it is used by |
//! | `GET /api/v1/page-frames/{name}` | one frame's regions and their blocks |
//! | `PUT /api/v1/page-frames/{name}` | `{"regions": {"footer": [{kind, heading, body, menu, listing}]}}`: replaces the regions given |

use super::frame::{self, BlockInput};
use crate::AppState;
use crate::admin::structure::ApiEditor;
use crate::content::Problem;
use crate::manifest::{Method, Route, Routes};
use crate::taxonomy::api::{API, write};
use axum::Json;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, put};
use serde::Deserialize;
use serde_json::json;
use std::collections::BTreeMap;

type ApiResult = Result<Response, Problem>;

pub fn routes(r: Routes) -> Routes {
    let one = &[("name", "default")][..];
    r.add(
        Route {
            path: "/api/v1/page-frames",
            ..API
        },
        get(list),
    )
    .add(
        Route {
            path: "/api/v1/page-frames/{name}",
            params: one,
            ..API
        },
        get(one_frame),
    )
    .add(
        Route {
            params: one,
            ..write(
                Method::Put,
                "/api/v1/page-frames/{name}",
                r#"{"regions":{}}"#,
            )
        },
        put(update),
    )
}

async fn list(State(s): State<AppState>, ApiEditor(a): ApiEditor) -> ApiResult {
    a.require(frame::PERMISSION)?;
    let mut c = s.db.acquire().await?;
    let site = super::site_id(&mut c).await?;
    let mut items = Vec::new();
    for f in frame::frames(&mut c, site).await? {
        let used_by = frame::used_by(&mut c, site, &f).await?;
        items.push(json!({
            "machine_name": f.machine_name,
            "label": f.label,
            "is_default": f.is_default,
            "content_types": f.content_types,
            "used_by": used_by,
        }));
    }
    Ok(Json(json!({ "items": items })).into_response())
}

async fn frame_json(
    c: &mut sqlx::PgConnection,
    site: uuid::Uuid,
    name: &str,
) -> Result<serde_json::Value, Problem> {
    let f = frame::get(c, site, name).await?;
    let blocks = frame::blocks(c, f.id).await?;
    let mut regions = serde_json::Map::new();
    for (r, _, _) in frame::REGIONS {
        let list: Vec<_> = blocks.iter().filter(|b| b.region == *r).collect();
        regions.insert((*r).to_owned(), json!(list));
    }
    Ok(json!({
        "machine_name": f.machine_name,
        "label": f.label,
        "is_default": f.is_default,
        "content_types": f.content_types,
        "regions": regions,
    }))
}

async fn one_frame(
    State(s): State<AppState>,
    ApiEditor(a): ApiEditor,
    Path(name): Path<String>,
) -> ApiResult {
    a.require(frame::PERMISSION)?;
    let mut c = s.db.acquire().await?;
    let site = super::site_id(&mut c).await?;
    Ok(Json(frame_json(&mut c, site, &name).await?).into_response())
}

#[derive(Deserialize)]
struct Update {
    regions: BTreeMap<String, Vec<BlockInput>>,
}

async fn update(
    State(s): State<AppState>,
    ApiEditor(a): ApiEditor,
    Path(name): Path<String>,
    Json(u): Json<Update>,
) -> ApiResult {
    let mut tx = s.db.begin().await?;
    let site = super::site_id(&mut tx).await?;
    let purge = if u.regions.is_empty() {
        a.require(frame::PERMISSION)?;
        crate::content::render::Purge::default()
    } else {
        frame::replace(&mut tx, site, &a, &name, &u.regions).await?
    };
    let out = frame_json(&mut tx, site, &name).await?;
    tx.commit().await?;
    purge.send();
    Ok(Json(out).into_response())
}
