//! The operation registry: every JSON API operation, described once.
//!
//! An [`Op`] names an HTTP route that is already in the route manifest and says what calling
//! it means: a name (`content.list`), a description, a JSON Schema for its input, the
//! permission it needs and whether it reads or writes. From that one description:
//!
//! - `/mcp` lists it as a tool and calls it by sending the HTTP request through the router, so
//!   a tool and its HTTP route can never behave differently;
//! - the agent gate (`crate::agents::gate`) checks the permission, applies the agent's policy
//!   (act alone, draft, suggest, read only) and logs the call, whether the agent came in over
//!   MCP or plain HTTP.
//!
//! # Adding operations
//!
//! Next to your routes, describe each one:
//!
//! ```ignore
//! use crate::mcp::registry::{Effect, Op, obj, uuid};
//! use serde_json::json;
//!
//! pub const OPS: &[Op] = &[
//!     Op {
//!         name: "media.list",
//!         title: "List media",
//!         description: "Images and files, newest first.",
//!         path: "/api/v1/media",
//!         permission: Some("media.view"),
//!         input: || obj(json!({"cursor": {"type": "string"}}), &[]),
//!         ..Op::GET
//!     },
//!     Op {
//!         name: "media.delete",
//!         title: "Delete a file",
//!         description: "Deletes the file for good.",
//!         method: Method::Delete,
//!         path: "/api/v1/media/{id}",
//!         permission: Some("media.delete"),
//!         input: || obj(json!({"id": uuid("The file")}), &["id"]),
//!         ..Op::write(Effect::Delete, "delete")
//!     },
//! ];
//! ```
//!
//! then add `my_module::OPS` to [`SOURCES`]. Path parameters (`{id}`) are taken from the
//! arguments by name; the rest go in the query string (GET, DELETE) or the JSON body.
//!
//! `registry::tests::every_api_route_has_a_tool` fails if a signed-in JSON route under `/api/`
//! has no operation, so "every screen has a matching tool" stays true. A route agents should
//! never call (a person's own passkeys, say) goes in [`NOT_TOOLS`] with the reason.
use crate::manifest::Method;
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::LazyLock;

/// What a call does, for the agent's policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    /// Changes nothing.
    Read,
    /// Proposes a change for a person to accept (C08). Any policy but read only allows it.
    Suggest,
    /// Changes nothing visitors see: a new draft revision, a new draft item.
    Draft,
    /// Changes what visitors see: publishing, addresses, redirects.
    Publish,
    /// Removes something.
    Delete,
    /// Changes structure, people or settings.
    Admin,
}

impl Effect {
    pub fn is_write(self) -> bool {
        self != Effect::Read
    }
}

/// The effect, verb and permission of one particular call. Usually the op's own; an op whose
/// meaning depends on its input (`content.transition` with `submit` or `publish`) works it out
/// in [`Op::classify`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Class {
    pub effect: Effect,
    /// For approval requests and their filter chips: "publish", "create", "delete", "change".
    pub verb: &'static str,
    pub permission: Option<&'static str>,
}

/// Works out a call's [`Class`] from its arguments.
pub type Classify = fn(&Map<String, Value>) -> Class;

/// One operation. Start from [`Op::GET`] or [`Op::write`] and override what differs.
#[derive(Clone, Copy)]
pub struct Op {
    /// `area.thing.action`, e.g. `content.draft.save`. Also the MCP tool name.
    pub name: &'static str,
    /// Short, for people: "Save a draft".
    pub title: &'static str,
    /// For the agent: what it does and when to use it. One or two sentences.
    pub description: &'static str,
    pub method: Method,
    /// The route's path template, exactly as in the manifest.
    pub path: &'static str,
    /// Needed to call it. `None`: anyone signed in.
    pub permission: Option<&'static str>,
    pub effect: Effect,
    pub verb: &'static str,
    /// The JSON Schema of the arguments (an object). Path parameters must be in it, required.
    pub input: fn() -> Value,
    /// Overrides effect, verb and permission from the arguments.
    pub classify: Option<Classify>,
    /// Only a person may do this (deciding on an agent's request, approving a connection).
    pub people_only: bool,
    /// Arguments that go in the query string even on POST, PUT and PATCH (`confirm`).
    pub query: &'static [&'static str],
    /// Send this one argument as the whole body, instead of the remaining arguments (when
    /// the body has a field named like a path parameter).
    pub body: Option<&'static str>,
}

fn no_input() -> Value {
    obj(json!({}), &[])
}

impl Op {
    pub const GET: Op = Op {
        name: "",
        title: "",
        description: "",
        method: Method::Get,
        path: "",
        permission: None,
        effect: Effect::Read,
        verb: "read",
        input: no_input,
        classify: None,
        people_only: false,
        query: &[],
        body: None,
    };

    /// A POST that does `effect`. Override `method` for PUT, PATCH or DELETE.
    pub const fn write(effect: Effect, verb: &'static str) -> Op {
        Op {
            method: Method::Post,
            effect,
            verb,
            ..Op::GET
        }
    }

    pub fn class(&self, args: &Map<String, Value>) -> Class {
        match self.classify {
            Some(f) => f(args),
            None => Class {
                effect: self.effect,
                verb: self.verb,
                permission: self.permission,
            },
        }
    }

    /// Names of the `{params}` in the path.
    pub fn path_params(&self) -> impl Iterator<Item = &'static str> {
        self.path
            .split('/')
            .filter_map(|s| s.strip_prefix('{')?.strip_suffix('}'))
            .map(|s| s.trim_start_matches('*'))
    }

    fn sends_body(&self) -> bool {
        matches!(self.method, Method::Post | Method::Put | Method::Patch)
    }

    /// The request for a call: path with params filled in (plus a query for GET and DELETE),
    /// and the JSON body for the rest. `Err` names a missing or unusable path argument.
    pub fn request_parts(
        &self,
        args: &Map<String, Value>,
    ) -> Result<(String, Option<Value>), String> {
        let mut rest = args.clone();
        let mut uri = String::with_capacity(self.path.len() + 40);
        for seg in self.path.split('/').skip(1) {
            uri.push('/');
            match seg.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
                Some(name) => {
                    let name = name.trim_start_matches('*');
                    let v = rest
                        .remove(name)
                        .ok_or_else(|| format!("`{name}` is required."))?;
                    let s = match v {
                        Value::String(s) if !s.is_empty() => s,
                        Value::Number(n) => n.to_string(),
                        _ => return Err(format!("`{name}` must be a non-empty string.")),
                    };
                    encode_segment(&s, &mut uri);
                }
                None => uri.push_str(seg),
            }
        }
        let body = self.sends_body();
        let mut q = url::form_urlencoded::Serializer::new(String::new());
        let in_query: Vec<(String, Value)> = if body {
            self.query
                .iter()
                .filter_map(|k| rest.remove(*k).map(|v| ((*k).to_owned(), v)))
                .collect()
        } else {
            std::mem::take(&mut rest).into_iter().collect()
        };
        for (k, v) in &in_query {
            match v {
                Value::Null => {}
                Value::String(s) => {
                    q.append_pair(k, s);
                }
                Value::Bool(_) | Value::Number(_) => {
                    q.append_pair(k, &v.to_string());
                }
                other => {
                    q.append_pair(k, &other.to_string());
                }
            }
        }
        let q = q.finish();
        if !q.is_empty() {
            uri.push('?');
            uri.push_str(&q);
        }
        let payload = match self.body {
            Some(k) => rest.remove(k).unwrap_or(Value::Object(Map::new())),
            None => Value::Object(rest),
        };
        Ok((uri, body.then_some(payload)))
    }

    /// The MCP tool description: the op's own words plus what it needs.
    fn tool(&self) -> Value {
        let needs = match self.permission {
            Some(p) => format!(" Needs the {p} permission."),
            None => String::new(),
        };
        let people = if self.people_only {
            " Only a person can do this; agents get an error."
        } else {
            ""
        };
        let destructive = matches!(
            self.effect,
            Effect::Delete | Effect::Admin | Effect::Publish
        );
        json!({
            "name": self.name,
            "title": self.title,
            "description": format!("{}{needs}{people}", self.description),
            "inputSchema": (self.input)(),
            "annotations": {
                "title": self.title,
                "readOnlyHint": self.effect == Effect::Read,
                "destructiveHint": destructive,
                "idempotentHint": matches!(self.method, Method::Get | Method::Put | Method::Delete),
                "openWorldHint": false,
            },
            "_meta": {
                "baseline/permission": self.permission,
                "baseline/effect": self.effect,
                "baseline/http": format!("{} {}", method_str(self.method), self.path),
            },
        })
    }
}

pub fn method_str(m: Method) -> &'static str {
    match m {
        Method::Get => "GET",
        Method::Post => "POST",
        Method::Put => "PUT",
        Method::Patch => "PATCH",
        Method::Delete => "DELETE",
    }
}

pub fn parse_method(m: &axum::http::Method) -> Option<Method> {
    Some(match *m {
        axum::http::Method::GET => Method::Get,
        axum::http::Method::POST => Method::Post,
        axum::http::Method::PUT => Method::Put,
        axum::http::Method::PATCH => Method::Patch,
        axum::http::Method::DELETE => Method::Delete,
        _ => return None,
    })
}

/// Every module's operations. Add yours here.
pub const SOURCES: &[&[Op]] = &[
    super::ops_auth::OPS,
    super::ops_content::OPS,
    crate::content::views::OPS,
    crate::content::translate_api::OPS,
    super::ops_structure::OPS,
    crate::agents::api::OPS,
    super::oauth::OPS,
    crate::media::ops::OPS,
    crate::admin::editor::OPS,
    crate::admin::people::audit::OPS,
    crate::admin::people::roles::OPS,
    crate::admin::home::api::OPS,
    crate::admin::reports::api::OPS,
    crate::admin::reports::terms::OPS,
    crate::configsync::api::OPS,
    crate::backups::api::OPS,
    crate::admin::settings::api::OPS,
    crate::sites::api::OPS,
    crate::taxonomy::ops::OPS,
    crate::menus::ops::OPS,
    crate::listings::ops::OPS,
    crate::theme::ops::OPS,
    crate::theme::alert::OPS,
    crate::theme::stylesheet::OPS,
    crate::auth::templates::OPS,
    crate::forms::ops::OPS,
    crate::import::api::OPS,
    crate::scim::admin::OPS,
    crate::extensions::api::OPS,
    crate::extensions::tools::OPS,
    crate::extensions::settings::OPS,
];

/// Protocol endpoints: other software's protocols with their own credentials, not the API, so
/// no tools. A path is one when it is the prefix without its slash or starts with it. The
/// agent gate lets agent tokens through to them (their own handlers answer), and the coverage
/// test leaves them out.
pub const PROTOCOLS: &[(&str, &str)] = &[
    ("/mcp", "the MCP endpoint itself"),
    ("/oauth/", "OAuth for MCP clients"),
    ("/.well-known/", "OAuth discovery for MCP clients"),
    (
        "/scim/v2/",
        "SCIM provisioning from an identity provider, with its own token",
    ),
];

/// Whether `path` (a route template) is a protocol endpoint ([`PROTOCOLS`]).
pub fn is_protocol(path: &str) -> bool {
    PROTOCOLS
        .iter()
        .any(|(p, _)| path == p.trim_end_matches('/') || path.starts_with(p))
}

/// Signed-in JSON routes that are deliberately not tools, with the reason.
pub const NOT_TOOLS: &[(Method, &str, &str)] = &[
    (
        Method::Patch,
        "/api/v1/auth/me",
        "a person's own name and email",
    ),
    (
        Method::Get,
        "/api/v1/auth/sessions",
        "agents have tokens, not sessions",
    ),
    (
        Method::Delete,
        "/api/v1/auth/sessions/{id}",
        "agents have tokens, not sessions",
    ),
    (
        Method::Post,
        "/api/v1/auth/sign-out-everywhere",
        "agents have tokens, not sessions",
    ),
    (
        Method::Put,
        "/api/v1/auth/me/password",
        "a person's own sign-in method",
    ),
    (
        Method::Get,
        "/api/v1/auth/me/passkeys",
        "a person's own sign-in method",
    ),
    (
        Method::Patch,
        "/api/v1/auth/me/passkeys/{id}",
        "a person's own sign-in method",
    ),
    (
        Method::Delete,
        "/api/v1/auth/me/passkeys/{id}",
        "a person's own sign-in method",
    ),
    (
        Method::Post,
        "/api/v1/auth/passkeys/register/start",
        "a person's own sign-in method",
    ),
    (
        Method::Delete,
        "/api/v1/auth/me/totp",
        "a person's own sign-in method",
    ),
    (
        Method::Post,
        "/api/v1/auth/me/recovery-codes",
        "a person's own sign-in method",
    ),
];

pub struct Registry {
    ops: Vec<&'static Op>,
    by_name: HashMap<&'static str, usize>,
    by_route: HashMap<(Method, &'static str), usize>,
    /// The `tools` array for `tools/list`, serialised once.
    tools_json: String,
}

static REGISTRY: LazyLock<Registry> = LazyLock::new(|| {
    let ops: Vec<&'static Op> = SOURCES.iter().flat_map(|s| s.iter()).collect();
    let mut by_name = HashMap::new();
    let mut by_route = HashMap::new();
    for (i, op) in ops.iter().enumerate() {
        assert!(
            by_name.insert(op.name, i).is_none(),
            "operation {} registered twice",
            op.name
        );
        assert!(
            by_route.insert((op.method, op.path), i).is_none(),
            "two operations for {} {}",
            method_str(op.method),
            op.path
        );
    }
    let tools: Vec<Value> = ops.iter().map(|o| o.tool()).collect();
    Registry {
        tools_json: serde_json::to_string(&tools).expect("tools serialise"),
        ops,
        by_name,
        by_route,
    }
});

pub fn registry() -> &'static Registry {
    &REGISTRY
}

impl Registry {
    pub fn ops(&self) -> &[&'static Op] {
        &self.ops
    }
    pub fn len(&self) -> usize {
        self.ops.len()
    }
    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }
    /// By name; MCP clients that cannot send dots may use `_` (`content_list`).
    pub fn get(&self, name: &str) -> Option<&'static Op> {
        if let Some(i) = self.by_name.get(name) {
            return Some(self.ops[*i]);
        }
        self.ops
            .iter()
            .find(|o| o.name.replace('.', "_") == name)
            .copied()
    }
    pub fn by_route(&self, method: Method, path: &str) -> Option<&'static Op> {
        self.by_route.get(&(method, path)).map(|i| self.ops[*i])
    }
    pub fn tools_json(&self) -> &str {
        &self.tools_json
    }
}

/// Path parameters of `uri_path` against the op's template.
pub fn path_args(template: &str, uri_path: &str) -> Map<String, Value> {
    let mut out = Map::new();
    let mut actual = uri_path.split('/');
    for seg in template.split('/') {
        let a = actual.next().unwrap_or("");
        if let Some(name) = seg.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
            let v = percent_decode(a);
            out.insert(name.trim_start_matches('*').to_owned(), Value::String(v));
        }
    }
    out
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && b[i + 1].is_ascii_hexdigit()
            && b[i + 2].is_ascii_hexdigit()
            && let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16)
        {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Percent-encodes one path segment (everything but RFC 3986 unreserved characters).
fn encode_segment(s: &str, out: &mut String) {
    for &c in s.as_bytes() {
        if c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.' | b'_' | b'~') {
            out.push(c as char);
        } else {
            out.push_str(&format!("%{c:02X}"));
        }
    }
}

// --- Schema helpers --------------------------------------------------------------------------

/// `{"type": "object", "properties": props, "required": required}`.
pub fn obj(props: Value, required: &[&str]) -> Value {
    let mut o = json!({"type": "object", "properties": props});
    if !required.is_empty() {
        o["required"] = json!(required);
    }
    o
}
pub fn uuid(what: &str) -> Value {
    json!({"type": "string", "format": "uuid", "description": what})
}
pub fn string(what: &str) -> Value {
    json!({"type": "string", "description": what})
}
pub fn integer(what: &str) -> Value {
    json!({"type": "integer", "description": what})
}
pub fn boolean(what: &str) -> Value {
    json!({"type": "boolean", "description": what})
}
pub fn one_of(what: &str, values: &[&str]) -> Value {
    json!({"type": "string", "enum": values, "description": what})
}
pub fn object(what: &str) -> Value {
    json!({"type": "object", "description": what})
}
pub fn array(what: &str, items: Value) -> Value {
    json!({"type": "array", "items": items, "description": what})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::{Auth, Kind};

    #[test]
    fn every_api_route_has_a_tool() {
        let reg = registry();
        let manifest = crate::routes::manifest();
        let mut missing = Vec::new();
        for r in &manifest {
            if r.kind != Kind::Json || r.auth == Auth::Public || is_protocol(r.path) {
                continue;
            }
            if !r.path.starts_with("/api/") {
                continue;
            }
            let exempt = NOT_TOOLS
                .iter()
                .any(|(m, p, _)| *m == r.method && *p == r.path);
            if reg.by_route(r.method, r.path).is_none() && !exempt {
                missing.push(format!("{} {}", method_str(r.method), r.path));
            }
        }
        assert!(
            missing.is_empty(),
            "every signed-in JSON API route needs an operation in the registry, so agents can \
             do what people can (see crate::mcp::registry). Missing:\n{}",
            missing.join("\n")
        );
        for (p, why) in PROTOCOLS {
            assert!(
                manifest
                    .iter()
                    .any(|r| is_protocol(r.path) && r.path.starts_with(p.trim_end_matches('/'))),
                "PROTOCOLS lists {p} ({why}), which has no routes any more"
            );
            assert!(
                reg.ops().iter().all(|o| !o.path.starts_with(p)),
                "{p} is a protocol and also has tools"
            );
        }
        for (m, p, why) in NOT_TOOLS {
            assert!(
                manifest.iter().any(|r| r.method == *m && r.path == *p),
                "NOT_TOOLS lists {} {p} ({why}), which is not a route any more",
                method_str(*m)
            );
            assert!(
                reg.by_route(*m, p).is_none(),
                "{p} is both a tool and exempt"
            );
        }
    }

    #[test]
    fn every_op_is_a_route() {
        let manifest = crate::routes::manifest();
        for op in registry().ops() {
            assert!(
                manifest
                    .iter()
                    .any(|r| r.method == op.method && r.path == op.path),
                "{} points at {} {}, which is not in the route manifest",
                op.name,
                method_str(op.method),
                op.path
            );
        }
    }

    #[test]
    fn ops_are_well_formed() {
        let catalogue: Vec<&str> = crate::auth::permissions::CATALOGUE
            .iter()
            .map(|(_, k, _)| *k)
            .collect();
        for op in registry().ops() {
            assert!(
                op.name
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c == b'.' || c == b'_'),
                "{}: names are lower case, dots and underscores",
                op.name
            );
            assert!(
                !op.title.is_empty() && !op.description.is_empty(),
                "{}",
                op.name
            );
            let schema = (op.input)();
            assert_eq!(schema["type"], "object", "{}", op.name);
            let required: Vec<&str> = schema["required"]
                .as_array()
                .map(|a| a.iter().filter_map(|v| v.as_str()).collect())
                .unwrap_or_default();
            for p in op.path_params() {
                assert!(
                    schema["properties"].get(p).is_some() && required.contains(&p),
                    "{}: path parameter {p} must be a required property",
                    op.name
                );
            }
            if let Some(p) = op.permission {
                assert!(
                    catalogue.contains(&p),
                    "{}: permission {p} is not in auth::permissions::CATALOGUE",
                    op.name
                );
            }
            if op.method == Method::Get {
                assert_eq!(op.effect, Effect::Read, "{}: a GET only reads", op.name);
            }
        }
    }

    #[test]
    fn request_parts_fill_path_query_and_body() {
        let op = registry().get("content.compare").unwrap();
        let args = json!({"id": "a b", "from": 1, "to": 2});
        let (uri, body) = op.request_parts(args.as_object().unwrap()).unwrap();
        assert_eq!(uri, "/api/v1/content/a%20b/compare?from=1&to=2");
        assert!(body.is_none());
        let op = registry().get("content.transition").unwrap();
        let args = json!({"id": "x", "action": "publish"});
        let (uri, body) = op.request_parts(args.as_object().unwrap()).unwrap();
        assert_eq!(uri, "/api/v1/content/x/transitions");
        assert_eq!(body.unwrap(), json!({"action": "publish"}));
        assert!(op.request_parts(&Map::new()).unwrap_err().contains("`id`"));
        assert_eq!(
            path_args(
                "/api/v1/content/{id}/revisions/{n}",
                "/api/v1/content/x/revisions/3"
            ),
            json!({"id": "x", "n": "3"}).as_object().unwrap().clone()
        );
        assert!(registry().get("content_list").is_some());
        // A body argument, and a query argument on a PUT.
        let op = registry().get("content.types.fields.update").unwrap();
        let args = json!({"name": "page", "field": "title", "confirm": true,
                          "definition": {"name": "title", "label": "Title", "kind": "text"}});
        let (uri, body) = op.request_parts(args.as_object().unwrap()).unwrap();
        assert_eq!(uri, "/api/v1/content-types/page/fields/title?confirm=true");
        assert_eq!(body.unwrap()["name"], "title");
    }
}
