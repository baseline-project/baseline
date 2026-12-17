//! Extension tools (API 1.1): each `[[tool]]` is an MCP tool named `<extension>.<tool>` and the
//! route `POST /api/v1/x/<extension>/<tool>`.
//!
//! The route is one registered operation, `extensions.call`, whose effect, verb and permission
//! come from the tool being called ([`classify`]), so the agent gate treats an extension's tool
//! exactly like Baseline's own: the permission from the agent's roles, actions per hour, the
//! policy (a write the policy doesn't allow alone becomes an approval request), and the call
//! log. `tools/list` on `/mcp` adds the site's tools ([`mcp_tools`]) and `tools/call` sends them
//! to the route ([`mcp_target`]).
//!
//! The gate classifies before any database read, so the site's tools are kept in memory
//! ([`refresh_site`]): loaded with the runtime settings, and at once when an extension changes on
//! this server. A tool the memory doesn't know is treated as an administrator's change.
use crate::AppState;
use crate::auth::{ApiError, CurrentPrincipal, permissions};
use crate::manifest::{Auth, Body, Kind, Method, Route, Routes};
use crate::mcp::registry::{Class, Effect, Op, obj, string};
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    routing::post,
};
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use std::collections::HashMap;
use std::sync::{LazyLock, RwLock};
use uuid::Uuid;

/// One tool, as the gate and `tools/list` need it.
#[derive(Clone, Debug)]
pub struct Tool {
    pub extension: String,
    pub name: String,
    pub title: String,
    pub description: String,
    pub effect: Effect,
    pub permission: Option<&'static str>,
    pub input: Value,
}

impl Tool {
    /// `hello.count_events`.
    pub fn mcp_name(&self) -> String {
        format!("{}.{}", self.extension, self.name)
    }
}

static TOOLS: LazyLock<RwLock<HashMap<Uuid, Vec<Tool>>>> = LazyLock::new(Default::default);

pub fn effect_of(s: &str) -> Effect {
    match s {
        "read" => Effect::Read,
        "draft" => Effect::Draft,
        "publish" => Effect::Publish,
        "delete" => Effect::Delete,
        _ => Effect::Admin,
    }
}

fn verb_of(e: Effect) -> &'static str {
    match e {
        Effect::Read => "read",
        Effect::Draft | Effect::Suggest => "create",
        Effect::Publish => "publish",
        Effect::Delete => "delete",
        Effect::Admin => "change",
    }
}

/// A Baseline permission by name, as the `'static` the gate wants; `None` for an unknown one.
pub fn permission(name: &str) -> Option<&'static str> {
    permissions::CATALOGUE
        .iter()
        .map(|(_, p, _)| *p)
        .chain([permissions::SETTINGS_CHANGE, permissions::CONTENT_VIEW])
        .find(|p| *p == name)
}

/// (extension, name, title, description, effect, permission, input).
type ToolRow = (
    String,
    String,
    String,
    String,
    String,
    Option<String>,
    Value,
);

/// Reads this site's tools (of extensions that are on) into memory. Runs in the site's scope.
pub async fn refresh_site(db: &PgPool) {
    let Ok(site) = crate::sites::id(db).await else {
        return;
    };
    let rows: Vec<ToolRow> = sqlx::query_as(
        "SELECT t.extension, t.name, t.title, t.description, t.effect, t.permission, t.input
               FROM extension_tool t
               JOIN extension e ON e.site_id = t.site_id AND e.name = t.extension
              WHERE t.site_id = $1 AND e.enabled
              ORDER BY t.extension, t.name",
    )
    .bind(site)
    .fetch_all(db)
    .await
    .unwrap_or_default();
    let tools = rows
        .into_iter()
        .map(
            |(extension, name, title, description, effect, perm, input)| Tool {
                extension,
                name,
                title,
                description,
                effect: effect_of(&effect),
                permission: perm.as_deref().and_then(super::pages::tool_permission),
                input,
            },
        )
        .collect();
    if let Ok(mut m) = TOOLS.write() {
        m.insert(site, tools);
    }
    super::pages::refresh_menu(db, site).await;
}

fn site_tools() -> Vec<Tool> {
    let Some(site) = crate::sites::current() else {
        return Vec::new();
    };
    TOOLS
        .read()
        .ok()
        .and_then(|m| m.get(&site).cloned())
        .unwrap_or_default()
}

fn find(ext: &str, tool: &str) -> Option<Tool> {
    site_tools()
        .into_iter()
        .find(|t| t.extension == ext && t.name == tool)
}

/// The gate's view of a call to `extensions.call`: the tool's own effect and permission.
fn classify(args: &Map<String, Value>) -> Class {
    let ext = args.get("ext").and_then(Value::as_str).unwrap_or("");
    let tool = args.get("tool").and_then(Value::as_str).unwrap_or("");
    match find(ext, tool) {
        Some(t) => Class {
            effect: t.effect,
            verb: verb_of(t.effect),
            permission: t.permission,
        },
        None => Class {
            effect: Effect::Admin,
            verb: "change",
            permission: Some(permissions::SETTINGS_CHANGE),
        },
    }
}

/// The site's extension tools for `tools/list`, shaped like Baseline's own.
pub fn mcp_tools() -> Vec<Value> {
    site_tools()
        .iter()
        .map(|t| {
            let needs = t
                .permission
                .map(|p| format!(" Needs the {p} permission."))
                .unwrap_or_default();
            json!({
                "name": t.mcp_name(),
                "title": t.title,
                "description": format!("{}{needs} From the {} extension.", t.description, t.extension),
                "inputSchema": t.input,
                "annotations": {
                    "title": t.title,
                    "readOnlyHint": t.effect == Effect::Read,
                    "destructiveHint": matches!(t.effect, Effect::Delete | Effect::Admin | Effect::Publish),
                    "idempotentHint": false,
                    "openWorldHint": false,
                },
                "_meta": {
                    "baseline/permission": t.permission,
                    "baseline/effect": t.effect,
                    "baseline/http": format!("POST /api/v1/x/{}/{}", t.extension, t.name),
                },
            })
        })
        .collect()
}

/// For `tools/call`: the route of an extension tool named `hello.count_events` (or
/// `hello_count_events`, for clients that can't send dots).
pub fn mcp_target(name: &str) -> Option<String> {
    site_tools()
        .into_iter()
        .find(|t| t.mcp_name() == name || t.mcp_name().replace('.', "_") == name)
        .map(|t| format!("/api/v1/x/{}/{}", t.extension, t.name))
}

pub fn routes(r: Routes) -> Routes {
    r.add(
        Route {
            method: Method::Post,
            path: "/api/v1/x/{ext}/{tool}",
            params: &[("ext", "nosuch"), ("tool", "nothing")],
            auth: Auth::Editor,
            kind: Kind::Json,
            body: Some(Body {
                content_type: "application/json",
                data: "{}",
            }),
            load_test: false, // runs an extension's code, which may change content
            expect_status: 404,
            ..Route::GET
        },
        post(call),
    )
}

pub const OPS: &[Op] = &[Op {
    name: "extensions.call",
    title: "Run an extension's tool",
    description: "Runs a tool an extension adds (tools/list lists each as <extension>.<tool>, with its own arguments): ext and tool name it, the rest are its arguments. Its effect and permission are the tool's own.",
    method: Method::Post,
    path: "/api/v1/x/{ext}/{tool}",
    input: || {
        obj(
            json!({"ext": string("The extension, e.g. hello"), "tool": string("The tool, e.g. count_events")}),
            &["ext", "tool"],
        )
    },
    classify: Some(classify),
    ..Op::write(Effect::Admin, "change")
}];

/// Checks `args` against the tool's input schema: required properties, and their JSON types.
pub fn check_args(input: &Value, args: &Map<String, Value>) -> Result<(), String> {
    let props = input["properties"].as_object().cloned().unwrap_or_default();
    for r in input["required"].as_array().into_iter().flatten() {
        let r = r.as_str().unwrap_or("");
        if args.get(r).is_none_or(Value::is_null) {
            return Err(format!("{r} is required."));
        }
    }
    for (k, v) in args {
        let Some(p) = props.get(k) else {
            return Err(format!("{k} is not one of this tool's arguments."));
        };
        let ok = match p["type"].as_str().unwrap_or("") {
            "string" => v.is_string(),
            "integer" => v.is_i64() || v.is_u64(),
            "number" => v.is_number(),
            "boolean" => v.is_boolean(),
            "array" => v.is_array(),
            "object" => v.is_object(),
            _ => true,
        };
        if !ok && !v.is_null() {
            return Err(format!(
                "{k} must be a {}.",
                p["type"].as_str().unwrap_or("value")
            ));
        }
    }
    Ok(())
}

async fn call(
    State(s): State<AppState>,
    me: CurrentPrincipal,
    Path((ext, tool)): Path<(String, String)>,
    body: Option<Json<Value>>,
) -> Result<Json<Value>, ApiError> {
    let args = match body.map(|b| b.0) {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(m)) => m,
        Some(_) => {
            return Err(ApiError::bad_request(
                "invalid_arguments",
                "Send the tool's arguments as a JSON object.",
            ));
        }
    };
    let out = super::run_tool(&s.db, &me, &ext, &tool, args).await?;
    Ok(Json(out))
}

/// An error from the extension itself, for the caller.
pub fn tool_error(e: baseline_ext::ExtError) -> ApiError {
    match e {
        baseline_ext::ExtError::Guest(why) => {
            ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "tool_refused", why)
        }
        other => ApiError::new(StatusCode::BAD_GATEWAY, "tool_failed", other.to_string()),
    }
}
