//! An extension's settings (API 1.1): `[[setting]]`s in its manifest, in Baseline's field kinds
//! (text, number, yes/no, a list of choices, email). A site administrator fills them in on its
//! page (E02); the extension reads them with `settings.get`. A page whose section read them
//! depends on `ext-settings:<name>`, so saving them draws those pages again.
//!
//! | Route | Operation |
//! |---|---|
//! | `GET /api/v1/extensions/{name}/settings` | `extensions.settings.get` |
//! | `PUT /api/v1/extensions/{name}/settings` | `extensions.settings.set`: send only what changes; null clears |
use crate::AppState;
use crate::auth::{ApiError, CurrentPrincipal, permissions};
use crate::content::schema::{FieldDef, FieldKind};
use crate::manifest::{Auth, Body, Kind, Method, Route, Routes};
use crate::mcp::registry::{Effect, Op, obj, object, string};
use crate::timing;
use axum::{
    Json,
    extract::{Path, State},
    routing::get,
};
use baseline_ext::Manifest;
use serde_json::{Map, Value, json};
use sqlx::PgPool;

/// The settings form's fields, checked: only kinds a plain form can hold.
pub fn fields_of(m: &Manifest) -> Result<Vec<FieldDef>, ApiError> {
    let fields: Vec<FieldDef> =
        serde_json::from_value(Value::Array(m.settings.clone())).map_err(|e| {
            ApiError::bad_request(
                "invalid_manifest",
                format!("The settings are not Baseline fields: {e}."),
            )
        })?;
    let mut errors = Vec::new();
    crate::content::schema::check_fields("settings", &fields, &mut errors);
    if let Some(e) = errors.first() {
        return Err(ApiError::bad_request(
            "invalid_manifest",
            format!("A setting has a problem: {}", e.message),
        ));
    }
    for f in &fields {
        let ok = matches!(
            f.kind,
            FieldKind::Text { .. }
                | FieldKind::Number { .. }
                | FieldKind::Boolean
                | FieldKind::List { .. }
                | FieldKind::Email
        ) && f.cardinality == 1;
        if !ok {
            return Err(ApiError::bad_request(
                "invalid_manifest",
                format!(
                    "The setting {} must be one text, number, boolean, list or email value.",
                    f.name
                ),
            ));
        }
    }
    Ok(fields)
}

/// An installed extension's settings form and values on this site.
pub async fn values(
    db: &PgPool,
    name: &str,
) -> Result<(Vec<FieldDef>, Map<String, Value>), ApiError> {
    let site = crate::sites::id(db).await?;
    let row: Option<(Value, Value)> = timing::db(
        sqlx::query_as("SELECT manifest, settings FROM extension WHERE site_id = $1 AND name = $2")
            .bind(site)
            .bind(name)
            .fetch_optional(db),
    )
    .await?;
    let Some((manifest, values)) = row else {
        return Err(ApiError::not_found("Extension"));
    };
    let m: Manifest = serde_json::from_value(manifest)
        .map_err(|e| ApiError::internal(format!("stored manifest: {e}")))?;
    let fields = fields_of(&m)?;
    let mut values: Map<String, Value> = serde_json::from_value(values).unwrap_or_default();
    for f in &fields {
        if !values.contains_key(&f.name) {
            values.insert(f.name.clone(), f.default.clone().unwrap_or(Value::Null));
        }
    }
    Ok((fields, values))
}

/// Saves settings: `change` holds only what changes (null clears one). Problems come back as
/// (field, message).
pub async fn set(
    db: &PgPool,
    actor: uuid::Uuid,
    name: &str,
    change: Map<String, Value>,
) -> Result<Result<Map<String, Value>, Vec<(String, String)>>, ApiError> {
    let site = crate::sites::id(db).await?;
    let (fields, mut values) = values(db, name).await?;
    for (k, v) in change {
        values.insert(k, v);
    }
    values.retain(|_, v| !v.is_null());
    let mut errors = Vec::new();
    crate::content::validate::check_values(
        "settings",
        &fields,
        &values,
        &mut errors,
        crate::content::validate::Mode::Complete,
    );
    if !errors.is_empty() {
        return Ok(Err(errors
            .into_iter()
            .map(|e| (e.path.trim_start_matches("settings.").to_owned(), e.message))
            .collect()));
    }
    let mut tx = db.begin().await?;
    timing::db(
        sqlx::query(
            "UPDATE extension SET settings = $3, updated_at = now() WHERE site_id = $1 AND name = $2",
        )
        .bind(site)
        .bind(name)
        .bind(Value::Object(values.clone()))
        .execute(&mut *tx),
    )
    .await?;
    crate::auth::audit::record(
        &mut *tx,
        actor,
        "extension.settings",
        "extension",
        name,
        Some(Value::Object(values.clone())),
    )
    .await?;
    let purge = super::rerender(&mut tx, site, &[format!("ext-settings:{name}")]).await?;
    tx.commit().await?;
    purge.send();
    Ok(Ok(values))
}

pub fn routes(r: Routes) -> Routes {
    r.add(
        Route {
            path: "/api/v1/extensions/{name}/settings",
            params: &[("name", "nosuch")],
            auth: Auth::Admin,
            kind: Kind::Json,
            expect_status: 404,
            ..Route::GET
        },
        get(read),
    )
    .add(
        Route {
            method: Method::Put,
            path: "/api/v1/extensions/{name}/settings",
            params: &[("name", "nosuch")],
            auth: Auth::Admin,
            kind: Kind::Json,
            body: Some(Body {
                content_type: "application/json",
                data: "{}",
            }),
            load_test: false, // changes settings
            expect_status: 404,
            ..Route::GET
        },
        axum::routing::put(write),
    )
}

pub const OPS: &[Op] = &[
    Op {
        name: "extensions.settings.get",
        title: "Get an extension's settings",
        description: "The settings an extension asks for on this site (its form: names, labels, kinds, help) and their values.",
        path: "/api/v1/extensions/{name}/settings",
        permission: Some(permissions::SETTINGS_CHANGE),
        input: || {
            obj(
                json!({"name": string("The extension, e.g. hello")}),
                &["name"],
            )
        },
        ..Op::GET
    },
    Op {
        name: "extensions.settings.set",
        title: "Change an extension's settings",
        description: "Sets an extension's settings on this site: values holds only what changes, by setting name (null clears one). Pages that show them are drawn again.",
        method: Method::Put,
        path: "/api/v1/extensions/{name}/settings",
        permission: Some(permissions::SETTINGS_CHANGE),
        input: || {
            obj(
                json!({"name": string("The extension, e.g. hello"),
                       "values": object("Setting name to value")}),
                &["name", "values"],
            )
        },
        ..Op::write(Effect::Admin, "change")
    },
];

async fn read(
    State(s): State<AppState>,
    me: CurrentPrincipal,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    me.require(permissions::SETTINGS_CHANGE)?;
    let (fields, values) = values(&s.db, &name).await?;
    Ok(Json(json!({"fields": fields, "values": values})))
}

#[derive(serde::Deserialize)]
pub struct SetBody {
    #[serde(default)]
    values: Map<String, Value>,
}

async fn write(
    State(s): State<AppState>,
    me: CurrentPrincipal,
    Path(name): Path<String>,
    Json(b): Json<SetBody>,
) -> Result<Json<Value>, ApiError> {
    me.require(permissions::SETTINGS_CHANGE)?;
    match set(&s.db, me.id, &name, b.values).await? {
        Ok(values) => Ok(Json(json!({"values": values}))),
        Err(problems) => Err(ApiError::new(
            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_value",
            problems
                .iter()
                .map(|(f, m)| format!("{f}: {m}"))
                .collect::<Vec<_>>()
                .join(" "),
        )),
    }
}
