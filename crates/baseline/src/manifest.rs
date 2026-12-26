//! The route manifest: every route the server answers is registered here,
//! with enough detail for the origin load test, axe and Lighthouse to drive
//! it without being told about it.
//!
//! A module adds its routes through [`Routes::add`] instead of
//! `Router::route`, describing each one with a [`Route`]:
//!
//! ```ignore
//! use crate::manifest::{Auth, Kind, Route, Routes};
//!
//! pub fn routes(r: Routes) -> Routes {
//!     r.add(
//!         Route {
//!             path: "/admin/content/{id}",
//!             params: &[("id", "00000000-0000-8000-8000-000000000001")],
//!             auth: Auth::Editor,
//!             templates: &["crates/baseline/templates/admin/content/edit.html"],
//!             ..Route::GET
//!         },
//!         get(edit),
//!     )
//! }
//! ```
//!
//! then calls its `routes` from [`crate::routes::register`]. A test fails if
//! any `.route(`, `.nest(`, `.merge(` or `.route_service(` appears outside
//! this file, so an unregistered route can't ship. `baseline routes` prints the
//! manifest as JSON for the tools in `tools/`. See docs/performance.md.
use crate::AppState;
use axum::{Router, routing::MethodRouter};
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Method {
    Get,
    Post,
    Put,
    Patch,
    Delete,
}

/// Who may load the route. `Editor` and `Admin` need a session cookie in the
/// load test and the browser checks; `Agent` needs an agent token
/// (`BASELINE_AGENT_TOKEN`, from `baseline agent-token`); `Scim` a SCIM provisioning token
/// (`BASELINE_SCIM_TOKEN`, from `baseline scim-token`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Auth {
    Public,
    Editor,
    Admin,
    Agent,
    Scim,
}

/// What the route returns. `Html` routes are scanned by axe and Lighthouse.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Html,
    Json,
    Text,
    Asset,
    Redirect,
}

/// A request body the load test sends to a non-GET route.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Body {
    pub content_type: &'static str,
    pub data: &'static str,
}

/// One registered route. Start from [`Route::GET`] or [`Route::POST`] and
/// override what differs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Route {
    pub method: Method,
    /// The axum path template, e.g. `/admin/content/{id}`.
    pub path: &'static str,
    /// A sample value for every `{param}` in `path`. Use ids the reference
    /// seed creates (they are deterministic; see `baseline-loadtest seed`).
    pub params: &'static [(&'static str, &'static str)],
    /// Query string for the sample request, without `?`.
    pub query: &'static str,
    pub body: Option<Body>,
    pub auth: Auth,
    pub kind: Kind,
    /// Repo-relative template files this route renders. On pull requests,
    /// axe and Lighthouse only scan routes whose templates changed.
    pub templates: &'static [&'static str],
    /// Drive this route in the origin load test. Turn off only with a reason
    /// in a comment (e.g. it sends email).
    pub load_test: bool,
    /// The status the sample request must answer with.
    pub expect_status: u16,
}

impl Route {
    pub const GET: Route = Route {
        method: Method::Get,
        path: "",
        params: &[],
        query: "",
        body: None,
        auth: Auth::Public,
        kind: Kind::Html,
        templates: &[],
        load_test: true,
        expect_status: 200,
    };
    pub const POST: Route = Route {
        method: Method::Post,
        kind: Kind::Redirect,
        expect_status: 303,
        ..Route::GET
    };

    /// `path` with its sample params filled in, plus the query.
    pub fn sample_path(&self) -> String {
        let mut out = String::with_capacity(self.path.len() + 32);
        let mut rest = self.path;
        while let Some(open) = rest.find('{') {
            out.push_str(&rest[..open]);
            let close = open + rest[open..].find('}').expect("unclosed { in route path");
            let name = rest[open + 1..close].trim_start_matches('*');
            let value = self
                .params
                .iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| *v)
                .unwrap_or_else(|| panic!("route {} has no sample for {{{name}}}", self.path));
            out.push_str(value);
            rest = &rest[close + 1..];
        }
        out.push_str(rest);
        if !self.query.is_empty() {
            out.push('?');
            out.push_str(self.query);
        }
        out
    }
}

impl Serialize for Route {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let params: serde_json::Map<String, serde_json::Value> = self
            .params
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).into()))
            .collect();
        let mut st = s.serialize_struct("Route", 10)?;
        st.serialize_field("method", &self.method)?;
        st.serialize_field("path", self.path)?;
        st.serialize_field("sample_path", &self.sample_path())?;
        st.serialize_field("params", &params)?;
        st.serialize_field("body", &self.body)?;
        st.serialize_field("auth", &self.auth)?;
        st.serialize_field("kind", &self.kind)?;
        st.serialize_field("templates", self.templates)?;
        st.serialize_field("load_test", &self.load_test)?;
        st.serialize_field("expect_status", &self.expect_status)?;
        st.end()
    }
}

/// Builds the router and the manifest together, so they can't drift.
pub struct Routes {
    router: Router<AppState>,
    list: Vec<Route>,
}

impl Default for Routes {
    fn default() -> Self {
        Self::new()
    }
}

impl Routes {
    pub fn new() -> Self {
        Self {
            router: Router::new(),
            list: Vec::new(),
        }
    }

    /// Registers `route` and mounts `handler` at its path. `handler` must
    /// answer `route.method`; a test checks every sample request.
    ///
    /// Panics on a duplicate method and path, or a `{param}` without a sample.
    pub fn add(mut self, route: Route, handler: MethodRouter<AppState>) -> Self {
        assert!(
            route.path.starts_with('/'),
            "route path {:?} must start with /",
            route.path
        );
        assert!(
            !self
                .list
                .iter()
                .any(|r| r.method == route.method && r.path == route.path),
            "route {:?} {} registered twice",
            route.method,
            route.path
        );
        let _ = route.sample_path(); // panics on a missing sample param
        self.router = self.router.route(route.path, handler);
        self.list.push(route);
        self
    }

    /// Another sample request for a route that is mounted already, for the load test, axe and
    /// Lighthouse: the same address asked another way does other work (`?month=` draws a page
    /// that is not stored). Mounts nothing.
    ///
    /// Panics when no route has its method and path, or the sample is one there is.
    pub fn sample(mut self, route: Route) -> Self {
        let same: Vec<&Route> = self
            .list
            .iter()
            .filter(|r| r.method == route.method && r.path == route.path)
            .collect();
        assert!(
            !same.is_empty(),
            "a sample for {:?} {}, which is not registered",
            route.method,
            route.path
        );
        let path = route.sample_path();
        assert!(
            same.iter().all(|r| r.sample_path() != path),
            "the sample {path} is there twice"
        );
        self.list.push(route);
        self
    }

    pub fn list(&self) -> &[Route] {
        &self.list
    }

    pub fn into_router(self) -> Router<AppState> {
        self.router
    }

    pub fn into_list(self) -> Vec<Route> {
        self.list
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_path_fills_params() {
        let r = Route {
            path: "/a/{id}/b/{*rest}",
            params: &[("id", "7"), ("rest", "x/y")],
            query: "page=2",
            ..Route::GET
        };
        assert_eq!(r.sample_path(), "/a/7/b/x/y?page=2");
    }

    #[test]
    #[should_panic(expected = "which is not registered")]
    fn a_sample_needs_its_route() {
        let _ = Routes::new().sample(Route {
            path: "/a",
            ..Route::GET
        });
    }

    #[test]
    #[should_panic(expected = "no sample for {id}")]
    fn missing_sample_panics() {
        let _ = Route {
            path: "/a/{id}",
            ..Route::GET
        }
        .sample_path();
    }
}
