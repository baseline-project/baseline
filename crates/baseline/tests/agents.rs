//! Agents and MCP end to end, through the real router, against a throwaway database per test:
//! tokens, the MCP handshake and tools, permissions, the four policies, approvals, the call
//! log, OAuth, and the agent HTTP path.
// The manage build only: the public edition has none of this (docs/public-edition.md).
#![cfg(feature = "manage")]
use axum::{
    Router,
    body::Body,
    http::{HeaderMap, Method, Request, StatusCode, header},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use baseline::{
    AppState, Config,
    auth::{AuthConfig, AuthState, ConsoleMailer, dev},
    mcp::registry::registry,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::sync::Arc;
use tower::ServiceExt;

const ORIGIN: &str = "http://localhost:8090";

struct App {
    router: Router,
    db: PgPool,
    admin: String,
}

struct Res {
    status: StatusCode,
    headers: HeaderMap,
    body: Value,
}

async fn app(db: PgPool) -> App {
    baseline::content::seed::ensure_site(&db).await.unwrap();
    let mut cfg = AuthConfig::new(ORIGIN).unwrap();
    cfg.argon2 = argon2::Params::new(8, 1, 1, None).unwrap();
    cfg.secret_key = Some([7u8; 32]);
    let state = AppState {
        db: db.clone(),
        config: Arc::new(Config {
            bind: "127.0.0.1:0".into(),
            database_url: String::new(),
            origin: ORIGIN.into(),
            allow_unsigned_extensions: false,
        }),
        auth: AuthState::new(cfg, Arc::new(ConsoleMailer::default())).unwrap(),
    };
    let id = dev::ensure_loadtest_admin(&db).await.unwrap();
    let admin = dev::mint_session_cookie(&db, &AuthConfig::new(ORIGIN).unwrap(), id)
        .await
        .unwrap();
    App {
        router: baseline::routes::router(state),
        db,
        admin,
    }
}

enum Who<'a> {
    Admin,
    Token(&'a str),
    /// Another person's session cookie ([`App::person`]).
    Person(&'a str),
    Nobody,
}

impl App {
    async fn send(&self, method: Method, path: &str, who: Who<'_>, body: Option<Value>) -> Res {
        self.raw(
            method,
            path,
            who,
            body.map(|b| ("application/json", b.to_string())),
            &[],
        )
        .await
    }

    async fn raw(
        &self,
        method: Method,
        path: &str,
        who: Who<'_>,
        body: Option<(&str, String)>,
        headers: &[(&str, &str)],
    ) -> Res {
        let mut req = Request::builder().method(method).uri(path);
        match who {
            Who::Admin => req = req.header(header::COOKIE, &self.admin),
            Who::Token(t) => req = req.header(header::AUTHORIZATION, format!("Bearer {t}")),
            Who::Person(c) => req = req.header(header::COOKIE, c),
            Who::Nobody => {}
        }
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let body = match body {
            Some((ct, b)) => {
                req = req.header(header::CONTENT_TYPE, ct);
                Body::from(b)
            }
            None => Body::empty(),
        };
        let res = self
            .router
            .clone()
            .oneshot(req.body(body).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let bytes = axum::body::to_bytes(res.into_body(), 16 << 20)
            .await
            .unwrap();
        Res {
            status,
            headers,
            body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        }
    }

    async fn admin_ok(&self, method: Method, path: &str, body: Option<Value>) -> Value {
        let r = self.send(method.clone(), path, Who::Admin, body).await;
        assert!(
            r.status.is_success(),
            "{method} {path}: {} {:#}",
            r.status,
            r.body
        );
        r.body
    }

    async fn role(&self, name: &str, perms: &[&str]) -> String {
        let v = self
            .admin_ok(
                Method::POST,
                "/api/v1/people/roles",
                Some(json!({"name": name, "permissions": perms})),
            )
            .await;
        v["id"].as_str().unwrap().to_owned()
    }

    /// A new agent with a new role; returns (agent id, token).
    async fn agent(&self, name: &str, perms: &[&str], policy: &str) -> (String, String) {
        let role = self.role(&format!("{name} role"), perms).await;
        let r = self
            .send(
                Method::POST,
                "/api/v1/agents",
                Who::Admin,
                Some(json!({"name": name, "role_id": role, "policy": policy,
                            "connects_as": "Claude, over MCP"})),
            )
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{:#}", r.body);
        let token = r.body["token"].as_str().unwrap().to_owned();
        assert!(token.starts_with("bl_agt_"));
        (r.body["agent"]["id"].as_str().unwrap().to_owned(), token)
    }

    /// An active person with a new role holding `perms`; returns their session cookie.
    async fn person(&self, name: &str, perms: &[&str]) -> String {
        let role = self.role(&format!("{name}'s role"), perms).await;
        let id = uuid::Uuid::now_v7();
        sqlx::query("INSERT INTO principal (id, kind) VALUES ($1, 'person')")
            .bind(id)
            .execute(&self.db)
            .await
            .unwrap();
        sqlx::query("INSERT INTO person (id, name, email, status) VALUES ($1, $2, $3, 'active')")
            .bind(id)
            .bind(name)
            .bind(format!("{}@example.org", name.to_lowercase()))
            .execute(&self.db)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO principal_role (principal_id, role_id, site_id)
             VALUES ($1, $2::uuid, site_only())",
        )
        .bind(id)
        .bind(role)
        .execute(&self.db)
        .await
        .unwrap();
        dev::mint_session_cookie(&self.db, &AuthConfig::new(ORIGIN).unwrap(), id)
            .await
            .unwrap()
    }

    /// A page at `path`, published by the administrator when `live`; returns its id.
    async fn page_at(&self, title: &str, path: &str, live: bool) -> String {
        let mut input = page_input(title);
        input["path"] = json!(path);
        let item = self
            .admin_ok(Method::POST, "/api/v1/content", Some(input))
            .await;
        let id = item["id"].as_str().unwrap().to_owned();
        if live {
            self.admin_ok(
                Method::POST,
                &format!("/api/v1/content/{id}/transitions"),
                Some(json!({"action": "publish"})),
            )
            .await;
        }
        id
    }

    /// (address, title for search) as stored.
    async fn settings_of(&self, id: &str) -> (String, String) {
        sqlx::query_as("SELECT path, search_title FROM content_item WHERE id = $1::uuid")
            .bind(id)
            .fetch_one(&self.db)
            .await
            .unwrap()
    }

    async fn rpc(&self, token: &str, msg: Value) -> Res {
        self.raw(
            Method::POST,
            "/mcp",
            Who::Token(token),
            Some(("application/json", msg.to_string())),
            &[("accept", "application/json, text/event-stream")],
        )
        .await
    }

    /// `tools/call`; returns the tool result.
    async fn tool(&self, token: &str, name: &str, args: Value) -> Value {
        let r = self
            .rpc(
                token,
                json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call",
                       "params": {"name": name, "arguments": args}}),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{:#}", r.body);
        assert!(r.body["error"].is_null(), "{name}: {:#}", r.body);
        r.body["result"].clone()
    }

    async fn page(&self, title: &str) -> Value {
        self.admin_ok(
            Method::POST,
            "/api/v1/content",
            Some(json!({"type": "page", "values": {"title": title},
                        "sections": [{"type": "page_head"},
                                     {"type": "text", "values": {"body": "<p>Open 8 to 4.</p>"}}]})),
        )
        .await
    }
}

fn page_input(title: &str) -> Value {
    json!({"type": "page", "values": {"title": title},
           "sections": [{"type": "page_head"}, {"type": "text", "values": {"body": "<p>Hello.</p>"}}]})
}

fn ok(result: &Value) -> &Value {
    assert_eq!(result["isError"], false, "{result:#}");
    &result["structuredContent"]
}

fn err(result: &Value) -> String {
    assert_eq!(result["isError"], true, "{result:#}");
    result["content"][0]["text"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn mcp_handshake() {
    let db = baseline::db::test_database().await;
    let app = app(db).await;
    let (_, token) = app.agent("Reader", &["content.view"], "read_only").await;

    for (asked, got) in [
        ("2025-03-26", "2025-03-26"),
        ("2025-06-18", "2025-06-18"),
        ("2024-11-05", "2025-06-18"),
    ] {
        let r = app
            .rpc(
                &token,
                json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                    "protocolVersion": asked, "capabilities": {},
                    "clientInfo": {"name": "test", "version": "1"}}}),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK);
        assert_eq!(r.headers[header::CONTENT_TYPE], "application/json");
        let res = &r.body["result"];
        assert_eq!(res["protocolVersion"], got, "{asked}");
        assert_eq!(res["capabilities"]["tools"]["listChanged"], false);
        assert_eq!(res["serverInfo"]["name"], "baseline");
        assert!(res["instructions"].as_str().unwrap().contains("Reader"));
        assert_eq!(r.body["id"], 1);
    }
    let r = app
        .rpc(
            &token,
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    let r = app
        .rpc(
            &token,
            json!({"jsonrpc": "2.0", "id": "p", "method": "ping"}),
        )
        .await;
    assert_eq!(r.body, json!({"jsonrpc": "2.0", "id": "p", "result": {}}));
    let r = app
        .rpc(
            &token,
            json!({"jsonrpc": "2.0", "id": 2, "method": "resources/list"}),
        )
        .await;
    assert_eq!(r.body["error"]["code"], -32601);
    let r = app
        .rpc(&token, json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "no.such"}}))
        .await;
    assert_eq!(r.body["error"]["code"], -32602);
    // A 2025-03-26 batch.
    let r = app
        .rpc(
            &token,
            json!([{"jsonrpc": "2.0", "id": 1, "method": "ping"},
                   {"jsonrpc": "2.0", "method": "notifications/initialized"}]),
        )
        .await;
    assert_eq!(r.body.as_array().unwrap().len(), 1);
    // Parse error.
    let r = app
        .raw(
            Method::POST,
            "/mcp",
            Who::Token(&token),
            Some(("application/json", "{".into())),
            &[],
        )
        .await;
    assert_eq!(r.body["error"]["code"], -32700);

    // Transport rules.
    let r = app
        .raw(
            Method::POST,
            "/mcp",
            Who::Token(&token),
            Some((
                "application/json",
                json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}).to_string(),
            )),
            &[("mcp-protocol-version", "1999-01-01")],
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = app
        .raw(
            Method::POST,
            "/mcp",
            Who::Token(&token),
            Some((
                "application/json",
                json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}).to_string(),
            )),
            &[("mcp-protocol-version", "2025-06-18"), ("origin", ORIGIN)],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let r = app
        .raw(
            Method::POST,
            "/mcp",
            Who::Token(&token),
            Some(("application/json", "{}".into())),
            &[("origin", "https://evil.example")],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = app
        .send(Method::GET, "/mcp", Who::Token(&token), None)
        .await;
    assert_eq!(r.status, StatusCode::METHOD_NOT_ALLOWED);

    // No token: 401 pointing at the OAuth metadata.
    let r = app
        .raw(
            Method::POST,
            "/mcp",
            Who::Nobody,
            Some(("application/json", "{}".into())),
            &[],
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let challenge = r.headers[header::WWW_AUTHENTICATE].to_str().unwrap();
    assert!(
        challenge.contains(&format!(
            r#"resource_metadata="{ORIGIN}/.well-known/oauth-protected-resource""#
        )),
        "{challenge}"
    );
    let meta = app
        .send(
            Method::GET,
            "/.well-known/oauth-protected-resource",
            Who::Nobody,
            None,
        )
        .await;
    assert_eq!(meta.body["resource"], format!("{ORIGIN}/mcp"));
    assert_eq!(meta.body["authorization_servers"][0], ORIGIN);
}

#[tokio::test]
async fn tools_list_has_every_operation() {
    let db = baseline::db::test_database().await;
    let app = app(db).await;
    let (_, token) = app.agent("Reader", &["content.view"], "read_only").await;
    let r = app
        .rpc(
            &token,
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
        )
        .await;
    let tools = r.body["result"]["tools"].as_array().unwrap();
    let mut listed: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    let mut ops: Vec<&str> = registry().ops().iter().map(|o| o.name).collect();
    listed.sort();
    ops.sort();
    assert_eq!(listed, ops);
    assert!(ops.len() >= 80, "{} tools", ops.len());
    for t in tools {
        assert_eq!(t["inputSchema"]["type"], "object", "{t}");
        assert!(!t["description"].as_str().unwrap().is_empty());
        assert!(t["annotations"]["readOnlyHint"].is_boolean());
    }
    let list = tools.iter().find(|t| t["name"] == "content.list").unwrap();
    assert_eq!(list["annotations"]["readOnlyHint"], true);
    let catalogue = app
        .admin_ok(Method::GET, "/api/v1/agents/tools", None)
        .await;
    assert_eq!(catalogue["count"], json!(ops.len()));
    assert_eq!(catalogue["mcp_url"], format!("{ORIGIN}/mcp"));
}

#[tokio::test]
async fn permission_denied_names_the_permission_and_roles() {
    let db = baseline::db::test_database().await;
    let app = app(db).await;
    app.role("Writer", &["content.view", "content.edit"]).await;
    let (_, token) = app.agent("Looker", &["content.view"], "act_alone").await;
    let r = app
        .tool(
            &token,
            "content.create",
            json!({"type": "page", "values": {"title": "Hi"}}),
        )
        .await;
    let text = err(&r);
    assert!(text.contains("content.edit"), "{text}");
    assert!(text.contains("Writer"), "{text}");
    assert!(text.contains("Looker role"), "{text}");
    assert_eq!(
        r["structuredContent"]["error"]["code"],
        "missing_permission"
    );
    assert_eq!(r["structuredContent"]["error"]["status"], 403);
    let roles = &r["structuredContent"]["error"]["detail"]["roles_with_permission"];
    assert!(
        roles.as_array().unwrap().iter().any(|v| v == "Writer"),
        "{roles}"
    );

    // The same over plain HTTP with the token.
    let r = app
        .send(
            Method::POST,
            "/api/v1/content",
            Who::Token(&token),
            Some(json!({"type": "page", "values": {"title": "Hi"}})),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(r.body["error"]["code"], "missing_permission");
    // People-only tools refuse agents.
    let r = app
        .tool(
            &token,
            "agents.approvals.approve",
            json!({"id": "01938a00-0000-7000-8000-0000000000ff"}),
        )
        .await;
    assert!(err(&r).contains("Only a person"));
    // Reads work over both.
    let r = app.tool(&token, "content.list", json!({"limit": 5})).await;
    assert!(ok(&r)["items"].is_array());
    let r = app
        .send(
            Method::GET,
            "/api/v1/content/counts",
            Who::Token(&token),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
}

const EDITOR: &[&str] = &[
    "content.view",
    "content.edit",
    "content.publish",
    "content.delete",
];

/// An agent reads and changes a file's title with the tools it reads and changes alt text
/// with (`media.get`, `media.upload`, `media.update`), under the same permission.
#[tokio::test]
async fn an_agent_reads_and_changes_a_files_title() {
    // Uploads go to a folder of their own, not the working tree's `media/`.
    baseline::media::set_store(Box::new(baseline::media::store::LocalStore::new(
        std::env::temp_dir().join("baseline-media-tests"),
    )));
    let db = baseline::db::test_database().await;
    let app = app(db).await;
    let (_, token) = app
        .agent(
            "Clerk",
            &["media.view", "media.upload", "media.edit"],
            "act_alone",
        )
        .await;
    let r = app
        .rpc(
            &token,
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
        )
        .await;
    let tools = r.body["result"]["tools"].as_array().unwrap();
    for name in ["media.upload", "media.update"] {
        let tool = tools.iter().find(|t| t["name"] == name).unwrap();
        // Beside alt text, wherever that can be sent.
        for field in ["alt_text", "title"] {
            assert_eq!(
                tool["inputSchema"]["properties"][field]["type"], "string",
                "{name}.{field}"
            );
        }
    }
    let pdf = base64::engine::general_purpose::STANDARD.encode(b"%PDF-1.7\n% the minutes\n");
    let r = app
        .tool(
            &token,
            "media.upload",
            json!({"filename": "sb-minutes-0304.pdf", "data": pdf}),
        )
        .await;
    let file = ok(&r);
    assert_eq!(file["title"], "Sb minutes 0304");
    let id = file["id"].as_str().unwrap();
    let r = app
        .tool(
            &token,
            "media.update",
            json!({"id": id, "title": "Select Board minutes, March 4"}),
        )
        .await;
    assert_eq!(ok(&r)["title"], "Select Board minutes, March 4");
    let r = app.tool(&token, "media.get", json!({"id": id})).await;
    assert_eq!(ok(&r)["title"], "Select Board minutes, March 4");
    assert_eq!(ok(&r)["filename"], "sb-minutes-0304.pdf");
    // And at upload.
    let pdf = base64::engine::general_purpose::STANDARD.encode(b"%PDF-1.7\n% the agenda\n");
    let r = app
        .tool(
            &token,
            "media.upload",
            json!({"filename": "scan-0042.pdf", "title": "Select Board agenda, March 4", "data": pdf}),
        )
        .await;
    assert_eq!(ok(&r)["title"], "Select Board agenda, March 4");

    // An agent that may look at files and not change them reads the title and cannot set it.
    let (_, looker) = app.agent("Looker", &["media.view"], "act_alone").await;
    let r = app.tool(&looker, "media.get", json!({"id": id})).await;
    assert_eq!(ok(&r)["title"], "Select Board minutes, March 4");
    let r = app
        .tool(
            &looker,
            "media.update",
            json!({"id": id, "title": "Mine now"}),
        )
        .await;
    assert!(err(&r).contains("media.edit"), "{r:#}");
    let kept: String = sqlx::query_scalar("SELECT title FROM media WHERE id = $1::uuid")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(kept, "Select Board minutes, March 4");
}

#[tokio::test]
async fn act_alone() {
    let db = baseline::db::test_database().await;
    let app = app(db).await;
    let (agent, token) = app.agent("Clerk", EDITOR, "act_alone").await;
    let r = app
        .tool(&token, "content.create", page_input("Holiday hours"))
        .await;
    let item = ok(&r);
    assert_eq!(item["created_by"], agent.as_str());
    let id = item["id"].as_str().unwrap();
    let r = app
        .tool(
            &token,
            "content.transition",
            json!({"id": id, "action": "publish"}),
        )
        .await;
    assert_eq!(ok(&r)["status"], "published");
    let actor: uuid::Uuid = sqlx::query_scalar(
        "SELECT actor_id FROM audit_event WHERE action = 'content.publish' AND target_id = $1",
    )
    .bind(id)
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert_eq!(actor.to_string(), agent);
}

#[tokio::test]
async fn draft_people_publish() {
    let db = baseline::db::test_database().await;
    let app = app(db).await;
    let (_, token) = app.agent("Drafter", EDITOR, "draft").await;
    let r = app
        .tool(&token, "content.create", page_input("Board meeting"))
        .await;
    let id = ok(&r)["id"].as_str().unwrap().to_owned();
    let r = app
        .tool(
            &token,
            "content.transition",
            json!({"id": id, "action": "submit"}),
        )
        .await;
    assert_eq!(ok(&r)["status"], "in_review");
    let r = app
        .tool(
            &token,
            "content.transition",
            json!({"id": id, "action": "publish"}),
        )
        .await;
    let s = ok(&r);
    assert_eq!(s["status"], "waiting_for_approval");
    assert_eq!(s["approval"]["verb"], "publish");
    assert_eq!(s["approval"]["target"]["label"], "Board meeting");
    let item = app
        .admin_ok(Method::GET, &format!("/api/v1/content/{id}"), None)
        .await;
    assert_eq!(
        item["status"], "in_review",
        "not published until a person approves"
    );
    let r = app.tool(&token, "content.trash", json!({"id": id})).await;
    assert_eq!(ok(&r)["status"], "waiting_for_approval");
    // Plain HTTP gets the same answer: 202.
    let r = app
        .send(
            Method::POST,
            &format!("/api/v1/content/{id}/transitions"),
            Who::Token(&token),
            Some(json!({"action": "publish"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    let list = app
        .admin_ok(Method::GET, "/api/v1/agents/approvals", None)
        .await;
    assert_eq!(list["counts"]["all"], 3);
    assert_eq!(list["counts"]["publish"], 2);
    assert_eq!(list["counts"]["delete"], 1);
}

#[tokio::test]
async fn suggest_only() {
    let db = baseline::db::test_database().await;
    let app = app(db).await;
    let page = app.page("Transfer station").await;
    let id = page["id"].as_str().unwrap();
    let (agent, token) = app.agent("Permit Desk agent", EDITOR, "suggest").await;
    let mut sections = page["latest_revision"]["sections"].clone();
    sections[1]["values"]["body"] = json!("<p>Open 8 to 2.</p>");
    let r = app
        .tool(
            &token,
            "content.draft.save",
            json!({"id": id, "values": page["latest_revision"]["values"], "sections": sections,
                   "message": "Saturday hours changed"}),
        )
        .await;
    let s = ok(&r);
    assert_eq!(s["status"], "suggested", "{s:#}");
    assert_eq!(s["suggestions"].as_array().unwrap().len(), 1);
    assert_eq!(s["suggestions"][0]["suggested_by"], agent.as_str());
    assert_eq!(s["suggestions"][0]["note"], "Saturday hours changed");
    let item = app
        .admin_ok(Method::GET, &format!("/api/v1/content/{id}"), None)
        .await;
    assert_eq!(item["latest_revision"]["number"], 1, "nothing saved");
    assert_eq!(item["pending_suggestions"], 1);
    // Suggesting directly is fine; a title change can't be a suggestion, so it waits.
    let r = app
        .tool(
            &token,
            "content.draft.save",
            json!({"id": id, "values": {"title": "Transfer station hours"}, "sections": sections}),
        )
        .await;
    assert_eq!(ok(&r)["status"], "waiting_for_approval");
    let r = app
        .tool(
            &token,
            "content.create",
            json!({"type": "page", "values": {"title": "New"}}),
        )
        .await;
    assert_eq!(ok(&r)["status"], "waiting_for_approval");
    let r = app
        .tool(
            &token,
            "content.suggestions.create",
            json!({"id": id, "section_id": sections[1]["id"],
                   "values": {"body": "<p>Open 9 to 2.</p>"}, "note": "Earlier"}),
        )
        .await;
    assert_eq!(ok(&r)["status"], "pending");
}

#[tokio::test]
async fn read_only() {
    let db = baseline::db::test_database().await;
    let app = app(db).await;
    let (_, token) = app.agent("Link checker", EDITOR, "read_only").await;
    let r = app.tool(&token, "content.list", json!({})).await;
    assert!(ok(&r)["items"].is_array());
    let r = app
        .tool(
            &token,
            "content.create",
            json!({"type": "page", "values": {"title": "X"}}),
        )
        .await;
    assert!(err(&r).contains("read only"));
    assert_eq!(r["structuredContent"]["error"]["code"], "read_only");
}

#[tokio::test]
async fn approve_and_decline() {
    let db = baseline::db::test_database().await;
    let app = app(db).await;
    let page = app.page("Holiday hours").await;
    let id = page["id"].as_str().unwrap();
    let (agent, token) = app.agent("Meeting clerk", EDITOR, "draft").await;
    // A draft save goes through (visitors don't see it); publishing waits.
    let mut sections = page["latest_revision"]["sections"].clone();
    sections[1]["values"]["body"] = json!("<p>Closed on Christmas Day and January 1.</p>");
    let r = app
        .tool(
            &token,
            "content.draft.save",
            json!({"id": id, "values": page["latest_revision"]["values"], "sections": sections}),
        )
        .await;
    assert_eq!(ok(&r)["latest_revision"]["number"], 2);
    let r = app
        .tool(
            &token,
            "content.transition",
            json!({"id": id, "action": "publish"}),
        )
        .await;
    let approval = ok(&r)["approval"]["id"].as_str().unwrap().to_owned();
    assert_eq!(ok(&r)["approval"]["summary"], "Page, new");

    let full = app
        .admin_ok(
            Method::GET,
            &format!("/api/v1/agents/approvals/{approval}"),
            None,
        )
        .await;
    assert_eq!(full["request"]["method"], "POST");
    assert_eq!(full["request"]["body"], json!({"action": "publish"}));
    assert_eq!(full["agent"]["name"], "Meeting clerk");
    assert_eq!(full["status"], "pending");

    let done = app
        .admin_ok(
            Method::POST,
            &format!("/api/v1/agents/approvals/{approval}/approve"),
            None,
        )
        .await;
    assert_eq!(done["status"], "approved", "{done:#}");
    assert_eq!(done["result"]["status"], 200);
    assert_eq!(done["decided_by"]["id"], dev::LOADTEST_ADMIN_ID_STR);
    let item = app
        .admin_ok(Method::GET, &format!("/api/v1/content/{id}"), None)
        .await;
    assert_eq!(item["status"], "published");
    // Credited to both: the change by the agent, the approval by the person.
    let actor: uuid::Uuid = sqlx::query_scalar(
        "SELECT actor_id FROM audit_event WHERE action = 'content.publish' AND target_id = $1",
    )
    .bind(id)
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert_eq!(actor.to_string(), agent);
    let approver: uuid::Uuid = sqlx::query_scalar(
        "SELECT actor_id FROM audit_event WHERE action = 'agent.approval.approve' AND target_id = $1",
    )
    .bind(&approval)
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert_eq!(approver, dev::LOADTEST_ADMIN_ID);
    let (via, by): (String, Option<uuid::Uuid>) =
        sqlx::query_as("SELECT via, approved_by FROM agent_call WHERE approval_id = $1::uuid")
            .bind(&approval)
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert_eq!(
        (via.as_str(), by),
        ("approval", Some(dev::LOADTEST_ADMIN_ID))
    );
    // Twice: refused.
    let r = app
        .send(
            Method::POST,
            &format!("/api/v1/agents/approvals/{approval}/approve"),
            Who::Admin,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);

    // With a published revision, the preview is a diff of what would go live.
    sections[1]["values"]["body"] =
        json!("<p>Closed on Christmas Day, December 26 and January 1.</p>");
    app.tool(
        &token,
        "content.draft.save",
        json!({"id": id, "values": page["latest_revision"]["values"], "sections": sections}),
    )
    .await;
    let r = app
        .tool(
            &token,
            "content.transition",
            json!({"id": id, "action": "publish"}),
        )
        .await;
    let second = ok(&r)["approval"]["id"].as_str().unwrap().to_owned();
    let summary = ok(&r)["approval"]["summary"].as_str().unwrap().to_owned();
    assert!(
        summary.starts_with("Page, ") && summary.ends_with("words changed"),
        "{summary}"
    );
    let full = app
        .admin_ok(
            Method::GET,
            &format!("/api/v1/agents/approvals/{second}"),
            None,
        )
        .await;
    assert!(full["preview"]["sections"].is_array(), "{full:#}");

    let r = app
        .send(
            Method::POST,
            &format!("/api/v1/agents/approvals/{second}/decline"),
            Who::Admin,
            Some(json!({"reason": ""})),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let d = app
        .admin_ok(
            Method::POST,
            &format!("/api/v1/agents/approvals/{second}/decline"),
            Some(json!({"reason": "Wait for the council vote"})),
        )
        .await;
    assert_eq!(d["status"], "declined");
    assert_eq!(d["decline_reason"], "Wait for the council vote");
    let item = app
        .admin_ok(Method::GET, &format!("/api/v1/content/{id}"), None)
        .await;
    assert_eq!(
        item["published_revision"]["number"], 2,
        "still the approved revision"
    );
    // The agent can read its own request and see why.
    let r = app
        .tool(&token, "agents.approvals.get", json!({"id": second}))
        .await;
    assert_eq!(ok(&r)["decline_reason"], "Wait for the council vote");
    let r = app.tool(&token, "agents.approvals.list", json!({})).await;
    assert!(
        err(&r).contains("agents.review"),
        "others' requests need the permission"
    );
    let calls = app
        .admin_ok(
            Method::GET,
            &format!("/api/v1/agents/calls?agent={agent}&result=declined"),
            None,
        )
        .await;
    assert_eq!(calls["items"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn token_expiry_and_revocation() {
    let db = baseline::db::test_database().await;
    let app = app(db).await;
    let (agent, token) = app.agent("Importer", &["content.view"], "act_alone").await;
    let r = app
        .send(Method::GET, "/api/v1/content", Who::Token(&token), None)
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let used: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("SELECT last_used_at FROM agent_token WHERE agent_id = $1::uuid")
            .bind(&agent)
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert!(used.is_some(), "last used is tracked");
    // Hashed at rest.
    let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM agent_token WHERE hint = $1")
        .bind(&token[token.len() - 4..])
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(stored, 1);

    sqlx::query(
        "UPDATE agent_token SET expires_at = now() - interval '1 day' WHERE agent_id = $1::uuid",
    )
    .bind(&agent)
    .execute(&app.db)
    .await
    .unwrap();
    let r = app
        .send(Method::GET, "/api/v1/content", Who::Token(&token), None)
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert_eq!(r.body["error"]["code"], "token_expired");
    assert!(
        r.headers[header::WWW_AUTHENTICATE]
            .to_str()
            .unwrap()
            .contains("invalid_token")
    );
    let r = app
        .rpc(&token, json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}))
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let detail = app
        .admin_ok(Method::GET, &format!("/api/v1/agents/{agent}"), None)
        .await;
    assert_eq!(detail["status"], "expired");

    // Renew: a new token works, the old ones are revoked.
    let renewed = app
        .admin_ok(
            Method::POST,
            &format!("/api/v1/agents/{agent}/tokens"),
            Some(json!({"days": 30})),
        )
        .await;
    let fresh = renewed["token"].as_str().unwrap().to_owned();
    let r = app
        .send(Method::GET, "/api/v1/content", Who::Token(&fresh), None)
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let tokens = app
        .admin_ok(Method::GET, &format!("/api/v1/agents/{agent}/tokens"), None)
        .await;
    let fresh_id = renewed["id"].as_str().unwrap();
    let t = tokens["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == fresh_id)
        .unwrap();
    assert_eq!(t["state"], "active");
    assert_eq!(t["hint"], &fresh[fresh.len() - 4..]);

    // Pause, resume, revoke.
    app.admin_ok(
        Method::PATCH,
        &format!("/api/v1/agents/{agent}"),
        Some(json!({"status": "suspended"})),
    )
    .await;
    let r = app
        .send(Method::GET, "/api/v1/content", Who::Token(&fresh), None)
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(r.body["error"]["code"], "agent_paused");
    app.admin_ok(
        Method::PATCH,
        &format!("/api/v1/agents/{agent}"),
        Some(json!({"status": "active"})),
    )
    .await;
    let r = app
        .send(
            Method::DELETE,
            &format!("/api/v1/agents/{agent}/tokens/{fresh_id}"),
            Who::Admin,
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let r = app
        .send(Method::GET, "/api/v1/content", Who::Token(&fresh), None)
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert_eq!(r.body["error"]["code"], "token_revoked");
    let r = app
        .send(
            Method::GET,
            "/api/v1/content",
            Who::Token("bl_agt_nonsense"),
            None,
        )
        .await;
    assert_eq!(r.body["error"]["code"], "invalid_token");
}

#[tokio::test]
async fn audit_entries() {
    let db = baseline::db::test_database().await;
    let app = app(db).await;
    let (agent, token) = app.agent("Clerk", EDITOR, "act_alone").await;
    app.tool(&token, "content.list", json!({"limit": 3})).await;
    let r = app
        .tool(
            &token,
            "content.create",
            json!({"type": "page", "values": {"title": "Fees", "summary": format!("<p>{}</p>", "x".repeat(250))}}),
        )
        .await;
    let item = ok(&r)["id"].as_str().unwrap().to_owned();
    app.tool(&token, "content.get", json!({"id": "not-a-uuid"}))
        .await;
    app.send(
        Method::GET,
        "/api/v1/content/counts",
        Who::Token(&token),
        None,
    )
    .await;

    let calls = app
        .admin_ok(
            Method::GET,
            &format!("/api/v1/agents/calls?agent={agent}"),
            None,
        )
        .await;
    let items = calls["items"].as_array().unwrap();
    let tools: Vec<&str> = items.iter().map(|c| c["tool"].as_str().unwrap()).collect();
    assert_eq!(
        tools,
        [
            "content.counts",
            "content.get",
            "content.create",
            "content.list"
        ]
    );
    let by_tool = |t: &str| items.iter().find(|c| c["tool"] == t).unwrap();
    assert_eq!(by_tool("content.counts")["via"], "http");
    let list = by_tool("content.list");
    assert_eq!(list["via"], "mcp");
    assert_eq!(list["result"], "done");
    assert_eq!(list["args"], json!({"limit": "3"}));
    assert!(list["duration_ms"].as_f64().unwrap() > 0.0);
    let create = by_tool("content.create");
    assert_eq!(create["write"], true);
    assert_eq!(create["target"]["id"], item.as_str());
    assert_eq!(create["target"]["label"], "Fees");
    assert!(
        create["args"]["values"]["summary"]
            .as_str()
            .unwrap()
            .chars()
            .count()
            <= 121
    );
    assert_eq!(by_tool("content.get")["result"], "error");
    // The change itself is in the audit log, by the agent.
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_event WHERE actor_id = $1::uuid AND action = 'content.create'",
    )
    .bind(&agent)
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert_eq!(n, 1);
    // Append-only.
    assert!(
        sqlx::query("DELETE FROM agent_call")
            .execute(&app.db)
            .await
            .is_err()
    );
    let summary = app
        .admin_ok(Method::GET, "/api/v1/agents/calls/summary", None)
        .await;
    let row = summary["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["agent"]["id"] == agent.as_str())
        .unwrap();
    assert_eq!(row["calls_today"], 4);
    assert_eq!(row["changes_made"], 1);
    assert_eq!(row["errors"], 1);
    let detail = app
        .admin_ok(Method::GET, &format!("/api/v1/agents/{agent}"), None)
        .await;
    assert_eq!(detail["last_action"]["tool"], "content.counts");
    assert_eq!(detail["policy_label"], "Act alone within its role");
    let list = app.admin_ok(Method::GET, "/api/v1/agents", None).await;
    assert_eq!(list["items"][0]["connects_as"], "Claude, over MCP");
}

#[tokio::test]
async fn limits() {
    let db = baseline::db::test_database().await;
    let app = app(db).await;
    let (agent, token) = app.agent("Busy", EDITOR, "act_alone").await;
    app.admin_ok(
        Method::PATCH,
        &format!("/api/v1/agents/{agent}"),
        Some(json!({"actions_per_hour": 1, "content_types": ["news"]})),
    )
    .await;
    let r = app
        .tool(
            &token,
            "content.create",
            json!({"type": "page", "values": {"title": "A"}}),
        )
        .await;
    assert!(err(&r).contains("only change these content types: news"));
    let r = app
        .tool(
            &token,
            "content.create",
            json!({"type": "news", "values": {"title": "A", "summary": "<p>S</p>"}}),
        )
        .await;
    ok(&r);
    let r = app
        .tool(
            &token,
            "content.create",
            json!({"type": "news", "values": {"title": "B", "summary": "<p>S</p>"}}),
        )
        .await;
    assert_eq!(r["structuredContent"]["error"]["code"], "action_limit");
    // An agent can't change itself, or give roles broader than its own.
    let r = app
        .tool(
            &token,
            "agents.update",
            json!({"id": agent, "policy": "act_alone"}),
        )
        .await;
    assert!(err(&r).contains("agents.connect"));
}

#[tokio::test]
async fn oauth_flow() {
    let db = baseline::db::test_database().await;
    let app = app(db).await;
    let meta = app
        .send(
            Method::GET,
            "/.well-known/oauth-authorization-server",
            Who::Nobody,
            None,
        )
        .await;
    assert_eq!(
        meta.body["code_challenge_methods_supported"],
        json!(["S256"])
    );
    let reg = app
        .send(
            Method::POST,
            "/oauth/register",
            Who::Nobody,
            Some(json!({"client_name": "Claude", "redirect_uris": ["https://claude.ai/api/mcp/auth_callback"]})),
        )
        .await;
    assert_eq!(reg.status, StatusCode::CREATED, "{:#}", reg.body);
    let client = reg.body["client_id"].as_str().unwrap().to_owned();
    let bad = app
        .send(
            Method::POST,
            "/oauth/register",
            Who::Nobody,
            Some(json!({"redirect_uris": ["http://evil.example/cb"]})),
        )
        .await;
    assert_eq!(bad.body["error"], "invalid_redirect_uri");

    let verifier = "a-very-long-code-verifier-of-at-least-43-characters-abc";
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let auth = app
        .send(
            Method::GET,
            &format!(
                "/oauth/authorize?response_type=code&client_id={client}&redirect_uri=https%3A%2F%2Fclaude.ai%2Fapi%2Fmcp%2Fauth_callback&code_challenge={challenge}&code_challenge_method=S256&state=xyz&resource=http%3A%2F%2Flocalhost%3A8090%2Fmcp"
            ),
            Who::Nobody,
            None,
        )
        .await;
    assert_eq!(auth.status, StatusCode::SEE_OTHER);
    let page = auth.headers[header::LOCATION].to_str().unwrap().to_owned();
    let request = page
        .strip_prefix("/admin/agents/authorize?request=")
        .unwrap()
        .to_owned();
    // Without PKCE: back to the client with an error.
    let nopkce = app
        .send(
            Method::GET,
            &format!("/oauth/authorize?response_type=code&client_id={client}&state=s"),
            Who::Nobody,
            None,
        )
        .await;
    let loc = nopkce.headers[header::LOCATION].to_str().unwrap();
    assert!(
        loc.starts_with("https://claude.ai/api/mcp/auth_callback?error=invalid_request"),
        "{loc}"
    );

    let req = app
        .admin_ok(
            Method::GET,
            &format!("/api/v1/oauth/requests/{request}"),
            None,
        )
        .await;
    assert_eq!(req["client"]["name"], "Claude");
    let role = app.role("Reader", &["content.view"]).await;
    let approved = app
        .admin_ok(
            Method::POST,
            &format!("/api/v1/oauth/requests/{request}/approve"),
            Some(json!({"role_id": role, "policy": "read_only"})),
        )
        .await;
    let agent = approved["agent_id"].as_str().unwrap().to_owned();
    let to = url::Url::parse(approved["redirect_to"].as_str().unwrap()).unwrap();
    let q: std::collections::HashMap<_, _> = to.query_pairs().into_owned().collect();
    assert_eq!(q["state"], "xyz");
    assert_eq!(q["iss"], ORIGIN);
    let code = q["code"].clone();

    let form = |pairs: &[(&str, &str)]| -> String {
        url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(pairs)
            .finish()
    };
    let exchange = |body: String| {
        app.raw(
            Method::POST,
            "/oauth/token",
            Who::Nobody,
            Some(("application/x-www-form-urlencoded", body)),
            &[],
        )
    };
    let wrong = exchange(form(&[
        ("grant_type", "authorization_code"),
        ("code", &code),
        (
            "code_verifier",
            "wrong-verifier-wrong-verifier-wrong-verifier-x",
        ),
        ("client_id", &client),
    ]))
    .await;
    assert_eq!(wrong.body["error"], "invalid_grant");
    let tok = exchange(form(&[
        ("grant_type", "authorization_code"),
        ("code", &code),
        ("code_verifier", verifier),
        ("client_id", &client),
        ("redirect_uri", "https://claude.ai/api/mcp/auth_callback"),
    ]))
    .await;
    assert_eq!(tok.status, StatusCode::OK, "{:#}", tok.body);
    assert_eq!(tok.headers[header::CACHE_CONTROL], "no-store");
    let access = tok.body["access_token"].as_str().unwrap().to_owned();
    let refresh = tok.body["refresh_token"].as_str().unwrap().to_owned();
    assert_eq!(tok.body["token_type"], "Bearer");
    let r = app
        .rpc(
            &access,
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                                    "params": {"protocolVersion": "2025-06-18"}}),
        )
        .await;
    assert!(
        r.body["result"]["instructions"]
            .as_str()
            .unwrap()
            .contains("Claude")
    );
    let detail = app
        .admin_ok(Method::GET, &format!("/api/v1/agents/{agent}"), None)
        .await;
    assert_eq!(detail["connects_as"], "Claude, over MCP");
    assert_eq!(detail["policy"], "read_only");
    // Agents can't approve connections.
    let r = app
        .tool(&access, "oauth.requests.approve", json!({"id": request}))
        .await;
    assert!(err(&r).contains("Only a person"));

    // Refresh rotates; reusing the old refresh token revokes the family.
    let r2 = exchange(form(&[
        ("grant_type", "refresh_token"),
        ("refresh_token", &refresh),
        ("client_id", &client),
    ]))
    .await;
    assert_eq!(r2.status, StatusCode::OK, "{:#}", r2.body);
    let access2 = r2.body["access_token"].as_str().unwrap().to_owned();
    let ping = json!({"jsonrpc": "2.0", "id": 1, "method": "ping"});
    assert_eq!(app.rpc(&access2, ping.clone()).await.status, StatusCode::OK);
    let reuse = exchange(form(&[
        ("grant_type", "refresh_token"),
        ("refresh_token", &refresh),
    ]))
    .await;
    assert_eq!(reuse.body["error"], "invalid_grant");
    assert_eq!(
        app.rpc(&access2, ping.clone()).await.status,
        StatusCode::UNAUTHORIZED
    );
    // The code works once.
    let again = exchange(form(&[
        ("grant_type", "authorization_code"),
        ("code", &code),
        ("code_verifier", verifier),
    ]))
    .await;
    assert_eq!(again.body["error"], "invalid_grant");
}

#[tokio::test]
async fn structure_tools() {
    let db = baseline::db::test_database().await;
    let app = app(db).await;
    let (_, token) = app
        .agent(
            "Builder",
            &["content.view", "structure.change"],
            "act_alone",
        )
        .await;
    let r = app
        .tool(
            &token,
            "content.types.fields.add",
            json!({"name": "page", "definition": {"name": "note", "label": "Note", "kind": "text"}}),
        )
        .await;
    assert_eq!(ok(&r)["name"], "note");
    let r = app
        .tool(
            &token,
            "content.types.fields.impact",
            json!({"name": "page", "field": "note"}),
        )
        .await;
    assert!(ok(&r)["impact"].is_object());
    let r = app
        .tool(
            &token,
            "content.types.fields.delete",
            json!({"name": "page", "field": "note", "confirm": true}),
        )
        .await;
    ok(&r);
    // Without structure.change: the gate names it.
    let (_, reader) = app.agent("Reader", &["content.view"], "act_alone").await;
    let r = app
        .tool(
            &reader,
            "content.types.fields.impact",
            json!({"name": "page", "field": "title"}),
        )
        .await;
    assert!(err(&r).contains("structure.change"));
}

/// Agents that translate: suggest-only agents get suggested translations, a draft agent saves,
/// and publishing a translation waits for a person, as for any other agent edit.
#[tokio::test]
async fn translating_agents() {
    let db = baseline::db::test_database().await;
    let app = app(db).await;
    app.admin_ok(
        Method::POST,
        "/api/v1/languages",
        Some(json!({"code": "es", "live": true})),
    )
    .await;
    let page = app.page("Transfer station").await;
    let id = page["id"].as_str().unwrap();
    let text = page["latest_revision"]["sections"][1]["id"]
        .as_str()
        .unwrap();

    // Suggest only: a save becomes one suggestion per part.
    let (agent, token) = app.agent("Translator", EDITOR, "suggest").await;
    let r = app
        .tool(&token, "translations.get", json!({"id": id, "lang": "es"}))
        .await;
    assert_eq!(ok(&r)["parts"][0]["key"], "field:title");
    let r = app
        .tool(
            &token,
            "translations.save",
            json!({"id": id, "lang": "es", "values": {"title": "Estación de transferencia"},
                   "sections": {text: {"body": "<p>Abierto de 8 a 4.</p>"}}, "message": "First pass"}),
        )
        .await;
    let s = ok(&r);
    assert_eq!(s["status"], "suggested", "{s:#}");
    assert_eq!(s["suggestions"].as_array().unwrap().len(), 2);
    assert_eq!(s["suggestions"][0]["suggested_by"], agent.as_str());
    let t = app
        .admin_ok(
            Method::GET,
            &format!("/api/v1/content/{id}/translations/es"),
            None,
        )
        .await;
    assert_eq!(t["exists"], false, "nothing saved");
    assert_eq!(t["pending_suggestions"].as_array().unwrap().len(), 2);
    // Suggesting directly is fine.
    let r = app
        .tool(
            &token,
            "translations.suggest",
            json!({"id": id, "lang": "es", "part": "field:title", "values": {"title": "Estación"}}),
        )
        .await;
    assert_eq!(ok(&r)["status"], "pending");

    // Draft: saves; publishing waits for a person.
    let (_, token) = app.agent("Draft translator", EDITOR, "draft").await;
    let r = app
        .tool(
            &token,
            "translations.save",
            json!({"id": id, "lang": "es", "values": {"title": "Estación de transferencia"}}),
        )
        .await;
    assert_eq!(ok(&r)["latest_revision"]["number"], 1);
    let r = app
        .tool(
            &token,
            "translations.transition",
            json!({"id": id, "lang": "es", "action": "publish"}),
        )
        .await;
    assert_eq!(ok(&r)["status"], "waiting_for_approval");
    // Settings are a person's (or an admin agent's) to change.
    let r = app
        .tool(&token, "languages.add", json!({"code": "pt"}))
        .await;
    assert!(err(&r).contains("settings.change"), "{r:#}");
}

/// Finding 2026-12-25-baseline-live-settings-need-only-content-edit, for agents: a live page's
/// address, title for search and sharing image need `content.publish`, over MCP and over plain
/// HTTP with the token, and the refusal names the permission. A page nobody has published, and
/// values that are already stored, stay `content.edit`'s.
#[tokio::test]
async fn a_live_pages_settings_need_content_publish_from_agents() {
    let db = baseline::db::test_database().await;
    let app = app(db).await;
    app.role(
        "Desk lead",
        &["content.view", "content.edit", "content.publish"],
    )
    .await;
    let live = app.page_at("Winter parking", "/winter", true).await;
    let draft = app.page_at("Spring cleanup", "/spring", false).await;
    let (_, token) = app
        .agent("Writer", &["content.view", "content.edit"], "act_alone")
        .await;

    for (tool, args) in [
        (
            "content.settings.set",
            json!({"id": live, "search_title": "Anything"}),
        ),
        (
            "content.settings.set",
            json!({"id": live, "share_image": "01938a00-0000-7000-8000-0000000000ff"}),
        ),
        (
            "content.path.set",
            json!({"id": live, "path": "/elsewhere"}),
        ),
    ] {
        let r = app.tool(&token, tool, args.clone()).await;
        let text = err(&r);
        assert!(text.contains("content.publish"), "{tool} {args}: {text}");
        assert!(text.contains("Desk lead"), "the roles that have it: {text}");
        assert_eq!(
            r["structuredContent"]["error"]["code"], "missing_permission",
            "{tool}"
        );
        assert_eq!(r["structuredContent"]["error"]["status"], 403);
    }
    // The same over plain HTTP with the token.
    let r = app
        .send(
            Method::PATCH,
            &format!("/api/v1/content/{live}/settings"),
            Who::Token(&token),
            Some(json!({"search_title": "Anything"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(r.body["error"]["code"], "missing_permission");
    let r = app
        .send(
            Method::PUT,
            &format!("/api/v1/content/{live}/path"),
            Who::Token(&token),
            Some(json!({"path": "/elsewhere"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(
        app.settings_of(&live).await,
        ("/winter".into(), String::new())
    );

    // A move of several pages: the draft moves, the live one is reported with the reason.
    let r = app
        .tool(
            &token,
            "content.move",
            json!({"ids": [live, draft], "parent": "/services"}),
        )
        .await;
    let moved = ok(&r)["items"].clone();
    let why = moved[0]["error"].as_str().unwrap();
    assert!(
        why.contains("is live") && why.contains("content.publish"),
        "{moved:#}"
    );
    assert_eq!(moved[1]["error"], "", "{moved:#}");
    assert_eq!(app.settings_of(&live).await.0, "/winter");
    assert_eq!(app.settings_of(&draft).await.0, "/services/spring");
    let page = app
        .raw(Method::GET, "/winter", Who::Nobody, None, &[])
        .await;
    assert_eq!(page.status, StatusCode::OK, "the live page is where it was");
    assert!(
        app.raw(Method::GET, "/elsewhere", Who::Nobody, None, &[])
            .await
            .status
            == StatusCode::NOT_FOUND
    );

    // What is already stored is not refused, and a page nobody has published is theirs.
    let r = app
        .tool(
            &token,
            "content.settings.set",
            json!({"id": live, "search_title": ""}),
        )
        .await;
    assert_eq!(ok(&r)["path"], "/winter");
    let r = app
        .tool(
            &token,
            "content.path.set",
            json!({"id": live, "path": "/winter"}),
        )
        .await;
    assert_eq!(ok(&r)["path"], "/winter");
    let r = app
        .tool(
            &token,
            "content.settings.set",
            json!({"id": draft, "search_title": "Spring cleanup week"}),
        )
        .await;
    assert_eq!(ok(&r)["search_title"], "Spring cleanup week");
    let r = app
        .tool(
            &token,
            "content.path.set",
            json!({"id": draft, "path": "/cleanup"}),
        )
        .await;
    assert_eq!(ok(&r)["path"], "/cleanup");

    // An agent whose role may publish changes the live page.
    let (_, token) = app.agent("Clerk", EDITOR, "act_alone").await;
    let r = app
        .tool(
            &token,
            "content.settings.set",
            json!({"id": live, "search_title": "Winter parking rules"}),
        )
        .await;
    assert_eq!(ok(&r)["search_title"], "Winter parking rules");
    let r = app
        .tool(
            &token,
            "content.path.set",
            json!({"id": live, "path": "/parking/winter"}),
        )
        .await;
    assert_eq!(ok(&r)["path"], "/parking/winter");
}

/// Nobody approves what they could not do themselves: an agent's request to move a live page,
/// or to change its title for search, is `content.publish`'s to approve.
#[tokio::test]
async fn approving_a_change_to_a_live_page_needs_content_publish() {
    let db = baseline::db::test_database().await;
    let app = app(db).await;
    let live = app.page_at("Winter parking", "/winter", true).await;
    let draft = app.page_at("Spring cleanup", "/spring", false).await;
    // The agent's role may publish; its policy sends what visitors would see to a person.
    let (_, token) = app.agent("Clerk", EDITOR, "draft").await;
    let reviewer = app
        .person("Rae", &["agents.review", "content.view", "content.edit"])
        .await;
    let mut asked = Vec::new();
    for (tool, args) in [
        (
            "content.path.set",
            json!({"id": live, "path": "/elsewhere"}),
        ),
        (
            "content.settings.set",
            json!({"id": live, "search_title": "Anything"}),
        ),
        (
            "content.move",
            json!({"ids": [live, draft], "parent": "/services"}),
        ),
    ] {
        let r = app.tool(&token, tool, args).await;
        let s = ok(&r);
        assert_eq!(s["status"], "waiting_for_approval", "{tool}: {s:#}");
        asked.push(s["approval"]["id"].as_str().unwrap().to_owned());
    }
    for id in &asked {
        let r = app
            .send(
                Method::POST,
                &format!("/api/v1/agents/approvals/{id}/approve"),
                Who::Person(&reviewer),
                None,
            )
            .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{:#}", r.body);
        assert_eq!(r.body["error"]["code"], "missing_permission");
        assert!(
            r.body["error"]["message"]
                .as_str()
                .unwrap()
                .contains("content.publish"),
            "{:#}",
            r.body
        );
        let full = app
            .admin_ok(Method::GET, &format!("/api/v1/agents/approvals/{id}"), None)
            .await;
        assert_eq!(full["status"], "pending", "still to be decided");
    }
    assert_eq!(
        app.settings_of(&live).await,
        ("/winter".into(), String::new())
    );
    assert_eq!(app.settings_of(&draft).await.0, "/spring");

    // A page nobody has published: the reviewer approves its move, as before.
    let r = app
        .tool(
            &token,
            "content.path.set",
            json!({"id": draft, "path": "/cleanup"}),
        )
        .await;
    let id = ok(&r)["approval"]["id"].as_str().unwrap().to_owned();
    let r = app
        .send(
            Method::POST,
            &format!("/api/v1/agents/approvals/{id}/approve"),
            Who::Person(&reviewer),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:#}", r.body);
    assert_eq!(r.body["status"], "approved", "{:#}", r.body);
    assert_eq!(app.settings_of(&draft).await.0, "/cleanup");

    // Someone who may publish approves the live page's.
    let done = app
        .admin_ok(
            Method::POST,
            &format!("/api/v1/agents/approvals/{}/approve", asked[0]),
            None,
        )
        .await;
    assert_eq!(done["status"], "approved", "{done:#}");
    assert_eq!(app.settings_of(&live).await.0, "/elsewhere");
}

/// Trashing and restoring a live page need `content.publish` from agents too: they are told
/// which permission is missing before a request is filed, and approving one needs it as well.
#[tokio::test]
async fn trashing_and_restoring_a_live_page_need_content_publish_from_agents() {
    let db = baseline::db::test_database().await;
    let app = app(db).await;
    let live = app.page_at("Winter parking", "/winter", true).await;
    let gone = app.page_at("Summer parking", "/summer", true).await;
    app.admin_ok(Method::POST, &format!("/api/v1/content/{gone}/trash"), None)
        .await;
    let draft = app.page_at("Spring cleanup", "/spring", false).await;
    let visit = async |path: &str| {
        app.raw(Method::GET, path, Who::Nobody, None, &[])
            .await
            .status
    };

    // `draft`: what visitors would see goes to a person. Refused all the same, not filed.
    for policy in ["act_alone", "draft"] {
        let (_, token) = app
            .agent(
                &format!("Writer {policy}"),
                &["content.view", "content.edit"],
                policy,
            )
            .await;
        for (tool, id) in [("content.trash", &live), ("content.untrash", &gone)] {
            let r = app.tool(&token, tool, json!({"id": id})).await;
            assert!(err(&r).contains("content.publish"), "{tool}: {r:#}");
            assert_eq!(
                r["structuredContent"]["error"]["code"], "missing_permission",
                "{tool}"
            );
        }
        let r = app
            .send(
                Method::POST,
                &format!("/api/v1/content/{live}/trash"),
                Who::Token(&token),
                None,
            )
            .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{:#}", r.body);
        assert_eq!(r.body["error"]["code"], "missing_permission");
    }
    let filed: i64 = sqlx::query_scalar("SELECT count(*) FROM agent_approval")
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(filed, 0);
    assert_eq!(visit("/winter").await, StatusCode::OK);
    assert_eq!(visit("/summer").await, StatusCode::NOT_FOUND);

    // An item nobody has published is theirs.
    let (_, token) = app
        .agent("Tidier", &["content.view", "content.edit"], "act_alone")
        .await;
    for tool in ["content.trash", "content.untrash"] {
        let r = app.tool(&token, tool, json!({"id": draft})).await;
        assert_eq!(ok(&r)["id"], draft.as_str(), "{tool}");
    }

    // An agent whose role may publish, and whose policy asks a person first.
    let (_, token) = app.agent("Clerk", EDITOR, "draft").await;
    let r = app.tool(&token, "content.trash", json!({"id": live})).await;
    let asked = ok(&r)["approval"]["id"].as_str().unwrap().to_owned();
    let approve = format!("/api/v1/agents/approvals/{asked}/approve");
    let reviewer = app
        .person("Rae", &["agents.review", "content.view", "content.edit"])
        .await;
    let r = app
        .send(Method::POST, &approve, Who::Person(&reviewer), None)
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{:#}", r.body);
    assert!(r.body.to_string().contains("content.publish"));
    assert_eq!(visit("/winter").await, StatusCode::OK);
    let publisher = app
        .person(
            "Pat",
            &[
                "agents.review",
                "content.view",
                "content.edit",
                "content.publish",
            ],
        )
        .await;
    let r = app
        .send(Method::POST, &approve, Who::Person(&publisher), None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:#}", r.body);
    assert_eq!(r.body["status"], "approved", "{:#}", r.body);
    assert_eq!(visit("/winter").await, StatusCode::NOT_FOUND);
}

/// Redirects are `structure.change`'s for agents, over MCP and plain HTTP, and to approve. The
/// one an address change makes is part of the change.
#[tokio::test]
async fn changing_redirects_needs_structure_change_from_agents() {
    let db = baseline::db::test_database().await;
    let app = app(db).await;
    let live = app.page_at("Winter parking", "/winter", true).await;
    let made = app
        .admin_ok(
            Method::POST,
            "/api/v1/redirects",
            Some(json!({"from_path": "/snow", "to_path": "/winter"})),
        )
        .await;
    let made = made["id"].as_str().unwrap().to_owned();
    // Where an address leads, for a visitor.
    let leads = async |path: &str| {
        let r = app.raw(Method::GET, path, Who::Nobody, None, &[]).await;
        r.headers
            .get(header::LOCATION)
            .map(|l| l.to_str().unwrap().to_owned())
    };

    let (_, token) = app.agent("Clerk", EDITOR, "act_alone").await;
    for to in ["/winter", "https://parking.example/apply"] {
        for (tool, args) in [
            (
                "redirects.create",
                json!({"from_path": "/ice", "to_path": to}),
            ),
            (
                "redirects.update",
                json!({"id": made, "from_path": "/snow", "to_path": to}),
            ),
            ("redirects.delete", json!({"id": made})),
        ] {
            let r = app.tool(&token, tool, args).await;
            assert!(err(&r).contains("structure.change"), "{tool}: {r:#}");
            assert_eq!(
                r["structuredContent"]["error"]["code"], "missing_permission",
                "{tool}"
            );
        }
        let r = app
            .send(
                Method::POST,
                "/api/v1/redirects",
                Who::Token(&token),
                Some(json!({"from_path": "/ice", "to_path": to})),
            )
            .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{:#}", r.body);
    }
    assert_eq!(leads("/ice").await, None);
    assert_eq!(leads("/snow").await.as_deref(), Some("/winter"));
    // Reading them is not a change.
    let r = app.tool(&token, "redirects.list", json!({})).await;
    assert_eq!(ok(&r)["items"][0]["id"], made.as_str());
    // The page moves, and both addresses lead to where it is now.
    let r = app
        .tool(
            &token,
            "content.path.set",
            json!({"id": live, "path": "/parking"}),
        )
        .await;
    assert_eq!(ok(&r)["path"], "/parking");
    for old in ["/winter", "/snow"] {
        assert_eq!(leads(old).await.as_deref(), Some("/parking"), "{old}");
    }

    // An agent that may, whose policy asks a person first: one who may too.
    let builder = &["content.view", "structure.change"];
    let (_, token) = app.agent("Builder", builder, "draft").await;
    let r = app
        .tool(
            &token,
            "redirects.create",
            json!({"from_path": "/ice", "to_path": "/parking"}),
        )
        .await;
    let asked = ok(&r)["approval"]["id"].as_str().unwrap().to_owned();
    let approve = format!("/api/v1/agents/approvals/{asked}/approve");
    let publisher = app
        .person(
            "Rae",
            &[
                "agents.review",
                "content.view",
                "content.edit",
                "content.publish",
            ],
        )
        .await;
    let r = app
        .send(Method::POST, &approve, Who::Person(&publisher), None)
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{:#}", r.body);
    assert!(r.body.to_string().contains("structure.change"));
    assert_eq!(leads("/ice").await, None);
    let done = app.admin_ok(Method::POST, &approve, None).await;
    assert_eq!(done["status"], "approved", "{done:#}");
    assert_eq!(leads("/ice").await.as_deref(), Some("/parking"));
}

/// Unpublishing a live page with a newer draft, from agents: `content.publish`, the workflow's
/// word on agents, and a person's approval when the policy asks for one. The draft stays.
#[tokio::test]
async fn unpublishing_under_a_draft_from_agents() {
    let db = baseline::db::test_database().await;
    let app = app(db).await;
    let id = app.page_at("Winter parking", "/winter", true).await;
    let mut draft = page_input("Winter parking 2027");
    draft.as_object_mut().unwrap().remove("type");
    app.admin_ok(
        Method::PUT,
        &format!("/api/v1/content/{id}/draft"),
        Some(draft),
    )
    .await;
    let visit = async || {
        app.raw(Method::GET, "/winter", Who::Nobody, None, &[])
            .await
            .status
    };
    let args = json!({"id": id, "action": "unpublish"});

    let (_, token) = app
        .agent("Writer", &["content.view", "content.edit"], "act_alone")
        .await;
    let r = app.tool(&token, "content.transition", args.clone()).await;
    assert!(err(&r).contains("content.publish"), "{r:#}");
    assert_eq!(visit().await, StatusCode::OK);

    // One that may, with a person asked first: the request says what stays.
    let (_, token) = app.agent("Clerk", EDITOR, "draft").await;
    let r = app.tool(&token, "content.get", json!({"id": id})).await;
    assert!(
        ok(&r)["allowed_actions"]
            .as_array()
            .unwrap()
            .contains(&json!("unpublish")),
        "{r:#}"
    );
    let r = app.tool(&token, "content.transition", args.clone()).await;
    let asked = ok(&r)["approval"].clone();
    assert_eq!(
        asked["summary"], "Page, live as revision 1; revision 2 stays as it is",
        "{asked:#}"
    );
    let approve = format!(
        "/api/v1/agents/approvals/{}/approve",
        asked["id"].as_str().unwrap()
    );
    let editor = app
        .person("Rae", &["agents.review", "content.view", "content.edit"])
        .await;
    let r = app
        .send(Method::POST, &approve, Who::Person(&editor), None)
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{:#}", r.body);
    assert_eq!(visit().await, StatusCode::OK);
    let done = app.admin_ok(Method::POST, &approve, None).await;
    assert_eq!(done["status"], "approved", "{done:#}");
    assert_eq!(visit().await, StatusCode::NOT_FOUND);
    let item = app
        .admin_ok(Method::GET, &format!("/api/v1/content/{id}"), None)
        .await;
    assert_eq!(item["status"], "draft");
    assert_eq!(item["latest_revision"]["title"], "Winter parking 2027");

    // A workflow that does not let agents unpublish means this too.
    app.admin_ok(
        Method::POST,
        &format!("/api/v1/content/{id}/transitions"),
        Some(json!({"action": "publish"})),
    )
    .await;
    app.admin_ok(
        Method::PUT,
        &format!("/api/v1/content/{id}/draft"),
        Some(json!({"values": {"title": "Winter parking 2028"}, "sections": []})),
    )
    .await;
    sqlx::query("UPDATE workflow_transition SET agents = false WHERE name = 'Unpublish'")
        .execute(&app.db)
        .await
        .unwrap();
    let (_, token) = app.agent("Night clerk", EDITOR, "act_alone").await;
    let r = app.tool(&token, "content.transition", args).await;
    assert!(err(&r).contains("does not let agents"), "{r:#}");
    assert_eq!(visit().await, StatusCode::OK);
}
