//! Agents, their tokens, approvals and call log are per site (H05): another site's agent is
//! not there at all, and its token is refused like an unknown one.
use crate::sites::tests::{Two, two};
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

const A: &str = "portalder.gov";
const B: &str = "parks.portalder.gov";

/// A request with an agent token and no session.
pub(crate) async fn bearer(
    t: &Two,
    method: &str,
    host: &str,
    uri: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, Option<String>, String) {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, host)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::ACCEPT, "application/json, text/event-stream");
    if body.is_some() {
        req = req.header(header::CONTENT_TYPE, "application/json");
    }
    let body = body.map(|b| Body::from(b.to_string())).unwrap_or_default();
    let res = t
        .router
        .clone()
        .oneshot(req.body(body).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let challenge = res
        .headers()
        .get(header::WWW_AUTHENTICATE)
        .map(|v| v.to_str().unwrap().to_owned());
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 24)
        .await
        .unwrap();
    (
        status,
        challenge,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

pub(crate) async fn tool(
    t: &Two,
    host: &str,
    token: &str,
    name: &str,
    args: Value,
) -> (StatusCode, String) {
    let (s, _, body) = bearer(
        t,
        "POST",
        host,
        "/mcp",
        token,
        Some(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                    "params": {"name": name, "arguments": args}})),
    )
    .await;
    (s, body)
}

/// Makes an agent through the API on `host`: (id, token).
pub(crate) async fn agent(t: &Two, host: &str, name: &str, policy: &str) -> (Uuid, String) {
    let (s, body) = t
        .send(
            "POST",
            host,
            "/api/v1/agents",
            Some(
                json!({"name": name, "role_id": crate::auth::people::ADMIN_ROLE_ID,
                        "policy": policy}),
            ),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    (
        v["agent"]["id"].as_str().unwrap().parse().unwrap(),
        v["token"].as_str().unwrap().to_owned(),
    )
}

async fn page(t: &Two, host: &str, title: &str) -> String {
    let (s, body) = t
        .send(
            "POST",
            host,
            "/api/v1/content",
            Some(json!({"type": "page", "values": {"title": title}, "sections": []})),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    v["id"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn agents_belong_to_their_site() {
    let t = two().await;
    t.admin_of(t.b).await;
    let (a_agent, _) = agent(&t, A, "Harbor bot", "act_alone").await;
    let (b_agent, _) = agent(&t, B, "Trail bot", "act_alone").await;
    let sites: Vec<(Uuid, Uuid)> =
        sqlx::query_as("SELECT id, site_id FROM agent WHERE id IN ($1, $2) ORDER BY name")
            .bind(a_agent)
            .bind(b_agent)
            .fetch_all(&t.db)
            .await
            .unwrap();
    assert_eq!(sites, vec![(a_agent, t.a), (b_agent, t.b)]);

    // Lists.
    let (s, list) = t.get(A, "/api/v1/agents").await;
    assert_eq!(s, StatusCode::OK, "{list}");
    assert!(
        list.contains("Harbor bot") && !list.contains("Trail bot"),
        "{list}"
    );
    let (_, list) = t.get(B, "/api/v1/agents").await;
    assert!(
        list.contains("Trail bot") && !list.contains("Harbor bot"),
        "{list}"
    );
    let (_, page) = t.get(A, "/admin/people/agents").await;
    assert!(page.contains("Harbor bot") && !page.contains("Trail bot"));
    let (_, summary) = t.get(A, "/api/v1/agents/calls/summary").await;
    assert!(!summary.contains("Trail bot"), "{summary}");

    // By id: 404 from the other site, and nothing changes.
    let missing = t
        .get(A, &format!("/api/v1/agents/{}", Uuid::now_v7()))
        .await;
    assert_eq!(missing.0, StatusCode::NOT_FOUND);
    let b_uri = format!("/api/v1/agents/{b_agent}");
    for (method, uri, body) in [
        ("GET", b_uri.clone(), None),
        ("PATCH", b_uri.clone(), Some(json!({"name": "Hijacked"}))),
        ("GET", format!("{b_uri}/activity"), None),
        ("GET", format!("{b_uri}/tokens"), None),
        ("POST", format!("{b_uri}/tokens"), Some(json!({}))),
        ("POST", format!("{b_uri}/revoke"), None),
    ] {
        let (s, body) = t.send(method, A, &uri, body).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{method} {uri}: {body}");
        assert_eq!(body, missing.1, "{method} {uri}");
    }
    let (s, _) = t.get(A, &format!("/admin/people/agents/{b_agent}")).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    // A token of B's agent cannot be revoked from A.
    let token_id: Uuid = sqlx::query_scalar("SELECT id FROM agent_token WHERE agent_id = $1")
        .bind(b_agent)
        .fetch_one(&t.db)
        .await
        .unwrap();
    let (s, _) = t
        .send("DELETE", A, &format!("{b_uri}/tokens/{token_id}"), None)
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (name, live): (String, bool) = sqlx::query_as(
        "SELECT a.name, bool_and(t.revoked_at IS NULL) FROM agent a
           JOIN agent_token t ON t.agent_id = a.id WHERE a.id = $1 GROUP BY a.name",
    )
    .bind(b_agent)
    .fetch_one(&t.db)
    .await
    .unwrap();
    assert_eq!((name.as_str(), live), ("Trail bot", true));
    // On its own site it is all there.
    let (s, _) = t.get(B, &b_uri).await;
    assert_eq!(s, StatusCode::OK);
}

#[tokio::test]
async fn a_token_works_only_on_its_agents_site() {
    let t = two().await;
    t.admin_of(t.b).await;
    let (_, a_token) = agent(&t, A, "Harbor bot", "act_alone").await;
    let (_, b_token) = agent(&t, B, "Trail bot", "act_alone").await;
    let a_page = page(&t, A, "Harbor hours").await;

    // On its own site the token reads its site's content.
    let (s, body) = tool(&t, A, &a_token, "content.list", json!({})).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(body.contains("Harbor hours"), "{body}");
    let (s, body) = tool(&t, A, &a_token, "content.get", json!({"id": a_page})).await;
    assert_eq!(s, StatusCode::OK);
    assert!(body.contains("Harbor hours"), "{body}");

    // On the other site it is refused exactly like a token that does not exist.
    let unknown = format!("{}{}", super::tokens::PREFIX, "0".repeat(32));
    let refused = bearer(
        &t,
        "POST",
        B,
        "/mcp",
        &unknown,
        Some(json!({"jsonrpc": "2.0", "id": 1, "method": "ping"})),
    )
    .await;
    assert_eq!(refused.0, StatusCode::UNAUTHORIZED);
    let cross = bearer(
        &t,
        "POST",
        B,
        "/mcp",
        &a_token,
        Some(json!({"jsonrpc": "2.0", "id": 1, "method": "ping"})),
    )
    .await;
    assert_eq!(cross, refused);
    let cross = bearer(&t, "GET", B, "/api/v1/content", &a_token, None).await;
    let unknown_get = bearer(&t, "GET", B, "/api/v1/content", &unknown, None).await;
    assert_eq!(cross.0, StatusCode::UNAUTHORIZED);
    assert_eq!(cross, unknown_get);
    // And a revoked token of another site's agent says nothing about it either.
    sqlx::query("UPDATE agent_token SET revoked_at = now() WHERE agent_id IN (SELECT id FROM agent WHERE name = 'Trail bot')")
        .execute(&t.db)
        .await
        .unwrap();
    let cross = bearer(&t, "GET", A, "/api/v1/content", &b_token, None).await;
    assert_eq!(
        cross,
        bearer(&t, "GET", A, "/api/v1/content", &unknown, None).await
    );

    // B's agent does not see A's content.
    let (_, b_token) = {
        let id: Uuid = sqlx::query_scalar("SELECT id FROM agent WHERE name = 'Trail bot'")
            .fetch_one(&t.db)
            .await
            .unwrap();
        let (s, body) = t
            .send(
                "POST",
                B,
                &format!("/api/v1/agents/{id}/tokens"),
                Some(json!({})),
            )
            .await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
        let v: Value = serde_json::from_str(&body).unwrap();
        (id, v["token"].as_str().unwrap().to_owned())
    };
    let (s, body) = tool(&t, B, &b_token, "content.list", json!({})).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(!body.contains("Harbor hours"), "{body}");
}

#[tokio::test]
async fn system_agents_act_on_any_site_with_that_sites_roles() {
    let t = two().await;
    // The load-test agent, as the install's own (no site), reading on B with B's role only.
    let id = crate::agents::dev::LOADTEST_AGENT_ID;
    crate::sites::scope(t.a, crate::agents::dev::ensure_loadtest_agent(&t.db))
        .await
        .unwrap();
    sqlx::query("UPDATE agent SET site_id = NULL WHERE id = $1")
        .bind(id)
        .execute(&t.db)
        .await
        .unwrap();
    // A token is for one site (its claim): one for each.
    let mint = |site| {
        crate::sites::scope(
            site,
            super::tokens::mint(
                &t.db,
                id,
                None,
                chrono::Duration::days(1),
                "api",
                None,
                None,
            ),
        )
    };
    let (_, token, _) = mint(t.a).await.unwrap();
    let (_, b_token, _) = mint(t.b).await.unwrap();
    page(&t, A, "Harbor hours").await;
    let (s, body) = tool(&t, A, &token, "content.list", json!({})).await;
    assert_eq!(s, StatusCode::OK);
    assert!(body.contains("Harbor hours"), "{body}");
    // Port Alder's token is refused on Parks; Parks' own is let in, with no role there yet.
    let (s, _) = tool(&t, B, &token, "content.list", json!({})).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, body) = tool(&t, B, &b_token, "content.list", json!({})).await;
    assert_eq!(s, StatusCode::OK);
    assert!(
        body.contains("missing_permission") || body.contains("content.view"),
        "{body}"
    );
    sqlx::query("INSERT INTO principal_role (principal_id, role_id, site_id) VALUES ($1, $2, $3)")
        .bind(id)
        .bind(crate::agents::dev::LOADTEST_ROLE_ID)
        .bind(t.b)
        .execute(&t.db)
        .await
        .unwrap();
    let (s, body) = tool(&t, B, &b_token, "content.list", json!({})).await;
    assert_eq!(s, StatusCode::OK);
    assert!(!body.contains("\"isError\":true"), "{body}");
    assert!(!body.contains("Harbor hours"), "{body}");
}

#[tokio::test]
async fn approvals_and_calls_stay_on_their_site() {
    let t = two().await;
    t.admin_of(t.b).await;
    let (b_agent, b_token) = agent(&t, B, "Trail bot", "draft").await;
    let b_page = page(&t, B, "Trail map").await;
    // A delete under "draft" waits for a person.
    let (s, _, body) = bearer(
        &t,
        "DELETE",
        B,
        &format!("/api/v1/content/{b_page}"),
        &b_token,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let approval = v["approval"]["id"].as_str().unwrap().to_owned();
    let site: Uuid = sqlx::query_scalar("SELECT site_id FROM agent_approval WHERE id = $1::uuid")
        .bind(&approval)
        .fetch_one(&t.db)
        .await
        .unwrap();
    assert_eq!(site, t.b);
    let call_sites: Vec<Option<Uuid>> =
        sqlx::query_scalar("SELECT site_id FROM agent_call WHERE agent_id = $1")
            .bind(b_agent)
            .fetch_all(&t.db)
            .await
            .unwrap();
    assert!(!call_sites.is_empty() && call_sites.iter().all(|s| *s == Some(t.b)));

    // A sees none of it.
    let (s, body) = t.get(A, "/api/v1/agents/approvals?status=all").await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(
        !body.contains(&approval) && !body.contains("Trail map"),
        "{body}"
    );
    assert!(body.contains("\"all\":0"), "{body}");
    let (_, body) = t.get(A, "/api/v1/agents/calls").await;
    assert!(!body.contains("Trail bot"), "{body}");
    let (_, body) = t
        .get(A, &format!("/api/v1/agents/calls?agent={b_agent}"))
        .await;
    assert!(!body.contains("Trail bot"), "{body}");
    let (_, body) = t.get(A, "/admin/people/waiting-for-approval").await;
    assert!(!body.contains("Trail map"));
    let (_, body) = t
        .get(
            A,
            &format!("/admin/people/waiting-for-approval?show={approval}"),
        )
        .await;
    assert!(!body.contains("Trail map"));
    let (_, body) = t.get(A, "/admin/reports/agent-activity").await;
    assert!(!body.contains("Trail bot"));
    let (_, body) = t.get(A, "/admin/people/agents").await;
    assert!(!body.contains("Trail"));

    // By id: 404, and the request is still waiting.
    let uri = format!("/api/v1/agents/approvals/{approval}");
    for (method, uri, body) in [
        ("GET", uri.clone(), None),
        ("POST", format!("{uri}/approve"), Some(json!({}))),
        (
            "POST",
            format!("{uri}/decline"),
            Some(json!({"reason": "No."})),
        ),
    ] {
        let (s, body) = t.send(method, A, &uri, body).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{method} {uri}: {body}");
    }
    let status: String =
        sqlx::query_scalar("SELECT status FROM agent_approval WHERE id = $1::uuid")
            .bind(&approval)
            .fetch_one(&t.db)
            .await
            .unwrap();
    assert_eq!(status, "pending");

    // On B it is there, and approving runs it on B.
    let (_, body) = t.get(B, "/api/v1/agents/approvals").await;
    assert!(body.contains(&approval), "{body}");
    let (_, body) = t.get(B, "/api/v1/agents/calls").await;
    assert!(body.contains("Trail bot"), "{body}");
    let (s, body) = t
        .send("POST", B, &format!("{uri}/approve"), Some(json!({})))
        .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    // It ran (on B: it found B's item; deleting a draft wants the trash first).
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["result"]["status"], 409, "{body}");
    assert_eq!(v["result"]["body"]["type"], "not_trashed", "{body}");
    let calls_on_a: i64 = sqlx::query_scalar("SELECT count(*) FROM agent_call WHERE site_id = $1")
        .bind(t.a)
        .fetch_one(&t.db)
        .await
        .unwrap();
    assert_eq!(calls_on_a, 0);
}

#[tokio::test]
async fn oauth_grants_use_this_sites_agents() {
    let t = two().await;
    t.admin_of(t.b).await;
    let (b_agent, _) = agent(&t, B, "Trail bot", "act_alone").await;
    let client = "client-x";
    sqlx::query(
        "INSERT INTO oauth_client (id, name, uri, redirect_uris)
         VALUES ($1, 'Desk app', '', '{http://127.0.0.1:9/cb}')",
    )
    .bind(client)
    .execute(&t.db)
    .await
    .unwrap();
    let grant = |id: Uuid| {
        sqlx::query(
            "INSERT INTO oauth_grant (id, client_id, redirect_uri, code_challenge, scope, expires_at)
             VALUES ($1, $2, 'http://127.0.0.1:9/cb', $3, 'mcp', now() + interval '10 minutes')",
        )
        .bind(id)
        .bind(client)
        .bind("x".repeat(43))
        .execute(&t.db)
    };
    // Connecting on A to B's agent: there is no such agent here.
    let g1 = Uuid::now_v7();
    grant(g1).await.unwrap();
    let (s, body) = t
        .send(
            "POST",
            A,
            &format!("/api/v1/oauth/requests/{g1}/approve"),
            Some(json!({"agent_id": b_agent})),
        )
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{body}");
    // Connected on B, the grant is B's: A cannot see it, and the client shows on B only.
    let (s, body) = t
        .send(
            "POST",
            B,
            &format!("/api/v1/oauth/requests/{g1}/approve"),
            Some(json!({"agent_id": b_agent})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let (s, _) = t.get(A, &format!("/api/v1/oauth/requests/{g1}")).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = t.get(B, &format!("/api/v1/oauth/requests/{g1}")).await;
    assert_eq!(s, StatusCode::OK);
    let (_, body) = t.get(A, "/api/v1/oauth/clients").await;
    assert!(!body.contains("Desk app"), "{body}");
    let (_, body) = t.get(B, "/api/v1/oauth/clients").await;
    assert!(body.contains("Desk app"), "{body}");
    // A new agent made while connecting on A is A's.
    let g2 = Uuid::now_v7();
    grant(g2).await.unwrap();
    let (s, body) = t
        .send(
            "POST",
            A,
            &format!("/api/v1/oauth/requests/{g2}/approve"),
            Some(json!({"name": "Desk agent", "role_id": crate::auth::people::ADMIN_ROLE_ID})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let site: Uuid = sqlx::query_scalar("SELECT site_id FROM agent WHERE id = $1::uuid")
        .bind(v["agent_id"].as_str().unwrap())
        .fetch_one(&t.db)
        .await
        .unwrap();
    assert_eq!(site, t.a);
}
