//! Calling an operation in-process: build the HTTP request and send it through the router,
//! so a tool call, an approved request and a plain HTTP call run the same code. The gate sees
//! the agent already resolved (in the request's extensions) and does the rest.
use crate::AppState;
use crate::agents::{AgentCtx, CallOrigin};
use crate::auth::CurrentPrincipal;
use axum::body::Bytes;
use axum::{
    Extension, Router,
    body::Body,
    http::{Request, StatusCode, header},
};
use serde_json::Value;
use tower::Service;

/// The router, without the outer layers, for in-process calls. Every request carries it.
#[derive(Clone)]
pub struct Dispatch(Router);

/// Wraps the app: adds the agent gate to every route, and the [`Dispatch`] extension.
pub fn wire(routes: Router<AppState>, state: AppState) -> Router {
    let inner = routes
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::agents::gate::gate,
        ))
        .with_state(state);
    inner.clone().layer(Extension(Dispatch(inner)))
}

pub struct Reply {
    pub status: StatusCode,
    pub bytes: Bytes,
}

impl Reply {
    pub fn json(&self) -> Option<Value> {
        serde_json::from_slice(&self.bytes).ok()
    }
}

impl Dispatch {
    pub async fn send(
        &self,
        method: &str,
        uri: &str,
        body: Option<&Value>,
        principal: CurrentPrincipal,
        agent: Option<AgentCtx>,
        origin: CallOrigin,
    ) -> Reply {
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::ACCEPT, "application/json");
        let body = match body {
            Some(v) => {
                b = b.header(header::CONTENT_TYPE, "application/json");
                Body::from(v.to_string())
            }
            None => Body::empty(),
        };
        let mut req = match b.body(body) {
            Ok(r) => r,
            Err(e) => {
                return Reply {
                    status: StatusCode::BAD_REQUEST,
                    bytes: Bytes::from(
                        serde_json::json!({"error": {"code": "bad_request", "message": e.to_string()}})
                            .to_string(),
                    ),
                };
            }
        };
        let ext = req.extensions_mut();
        ext.insert(principal);
        if let Some(a) = agent {
            ext.insert(a);
        }
        ext.insert(origin);
        ext.insert(self.clone());
        let mut router = self.0.clone();
        let res = match std::future::poll_fn(|cx| {
            <Router as Service<Request<Body>>>::poll_ready(&mut router, cx)
        })
        .await
        {
            Ok(()) => router.call(req).await,
            Err(e) => match e {},
        };
        let res = match res {
            Ok(r) => r,
            Err(e) => match e {},
        };
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), 32 << 20)
            .await
            .unwrap_or_default();
        Reply { status, bytes }
    }
}
