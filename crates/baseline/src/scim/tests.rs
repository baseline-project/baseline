//! SCIM end to end, through the router, with Entra-style and Okta-style bodies
//! (`super::fixtures`) on a two-site install.
use super::fixtures::*;
use crate::auth::dev::{LOADTEST_PROVIDER_ID, LOADTEST_PROVIDER_ID_STR};
use crate::sites::tests::{Two, two};
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

const A: &str = "portalder.gov";
const B: &str = "parks.portalder.gov";
const EDITOR: Uuid = Uuid::from_u128(0x01938a00_0000_7000_8000_0000000e0001);
const REVIEWER: Uuid = Uuid::from_u128(0x01938a00_0000_7000_8000_0000000e0002);

struct Res {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    json: Value,
    text: String,
}

async fn scim(
    t: &Two,
    host: &str,
    token: &str,
    method: &str,
    uri: &str,
    body: Option<&str>,
) -> Res {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, host);
    if !token.is_empty() {
        req = req.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    if body.is_some() {
        req = req.header(header::CONTENT_TYPE, "application/scim+json");
    }
    let res = t
        .router
        .clone()
        .oneshot(
            req.body(body.map(|b| Body::from(b.to_owned())).unwrap_or_default())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 24)
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    Res {
        status,
        headers,
        json: serde_json::from_str(&text).unwrap_or(Value::Null),
        text,
    }
}

/// Fills `{USER}` and `{GROUP}`.
fn fill(body: &str, user: &str, group: &str) -> String {
    body.replace("{USER}", user).replace("{GROUP}", group)
}

/// Two sites; the load-test administrator administers both. Roles for the mapping, and the
/// load-test provider's rules on site A: WEB-Editors-DPW gives Editor, WEB-Reviewers Reviewer.
async fn setup() -> Two {
    let t = two().await;
    t.admin_of(t.b).await;
    sqlx::query(
        "INSERT INTO role (id, slug, name, permissions) VALUES
           ($1, 'scim_editor', 'Editor', '{content.view,content.edit}'),
           ($2, 'scim_reviewer', 'Reviewer', '{content.view}')",
    )
    .bind(EDITOR)
    .bind(REVIEWER)
    .execute(&t.db)
    .await
    .unwrap();
    let (s, b) = t
        .send(
            "PUT",
            A,
            &format!("/api/v1/auth/providers/{LOADTEST_PROVIDER_ID_STR}/mapping"),
            Some(json!({
                "remove_stale_roles": true,
                "rules": [
                    {"group": "WEB-Editors-DPW", "role_id": EDITOR},
                    {"group": "WEB-Reviewers", "role_id": REVIEWER},
                ],
            })),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    t
}

/// A token for the load-test provider on `host`'s site, made through the API.
async fn token(t: &Two, host: &str) -> String {
    let (s, b) = t
        .send(
            "POST",
            host,
            &format!("/api/v1/auth/providers/{LOADTEST_PROVIDER_ID_STR}/scim/token"),
            None,
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let v: Value = serde_json::from_str(&b).unwrap();
    v["token"].as_str().unwrap().to_owned()
}

async fn person(t: &Two, email: &str) -> (Uuid, String, String) {
    sqlx::query_as("SELECT id, name, status FROM person WHERE lower(email) = lower($1)")
        .bind(email)
        .fetch_one(&t.db)
        .await
        .unwrap()
}

async fn roles_on(t: &Two, person: Uuid, site: Uuid) -> Vec<Uuid> {
    sqlx::query_scalar(
        "SELECT role_id FROM principal_role WHERE principal_id = $1 AND site_id = $2 ORDER BY role_id",
    )
    .bind(person)
    .bind(site)
    .fetch_all(&t.db)
    .await
    .unwrap()
}

async fn add_session(t: &Two, person: Uuid) {
    sqlx::query(
        "INSERT INTO auth_session (id, principal_id, token_hash, method, expires_at)
         VALUES ($1, $2, $3, 'sso', now() + interval '1 day')",
    )
    .bind(Uuid::now_v7())
    .bind(person)
    .bind(Uuid::now_v7().as_bytes().to_vec())
    .execute(&t.db)
    .await
    .unwrap();
}

async fn sessions(t: &Two, person: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM auth_session WHERE principal_id = $1")
        .bind(person)
        .fetch_one(&t.db)
        .await
        .unwrap()
}

fn is_error(r: &Res, status: u16, scim_type: Option<&str>) {
    assert_eq!(r.status.as_u16(), status, "{}", r.text);
    assert_eq!(r.json["schemas"][0], super::ERROR_SCHEMA, "{}", r.text);
    assert_eq!(r.json["status"], status.to_string());
    assert_eq!(r.json["scimType"].as_str(), scim_type, "{}", r.text);
    assert_eq!(r.headers[header::CONTENT_TYPE], super::CONTENT_TYPE);
}

#[tokio::test]
async fn discovery_needs_no_token() {
    let t = setup().await;
    let r = scim(&t, A, "", "GET", "/scim/v2/ServiceProviderConfig", None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json["patch"]["supported"], true);
    assert_eq!(r.json["bulk"]["supported"], false);
    assert_eq!(
        r.json["authenticationSchemes"][0]["type"],
        "oauthbearertoken"
    );
    let r = scim(&t, A, "", "GET", "/scim/v2/ResourceTypes", None).await;
    assert_eq!(r.json["totalResults"], 2);
    let r = scim(&t, A, "", "GET", "/scim/v2/ResourceTypes/Group", None).await;
    assert_eq!(r.json["endpoint"], "/Groups");
    let r = scim(&t, A, "", "GET", "/scim/v2/Schemas", None).await;
    assert_eq!(r.json["totalResults"], 3);
    let r = scim(
        &t,
        A,
        "",
        "GET",
        "/scim/v2/Schemas/urn:ietf:params:scim:schemas:core:2.0:User",
        None,
    )
    .await;
    assert_eq!(r.json["name"], "User");
    let r = scim(&t, A, "", "GET", "/scim/v2/Schemas/nope", None).await;
    is_error(&r, 404, None);
}

#[tokio::test]
async fn entra_provisions_groups_and_turns_off() {
    let t = setup().await;
    let tok = token(&t, A).await;

    // Entra looks the user up first, then creates them.
    let r = scim(
        &t,
        A,
        &tok,
        "GET",
        "/scim/v2/Users?filter=userName+eq+%22Sam.Lee%40portalder.gov%22",
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.json["totalResults"], 0);
    assert_eq!(r.json["schemas"][0], super::LIST_SCHEMA);

    let r = scim(
        &t,
        A,
        &tok,
        "POST",
        "/scim/v2/Users",
        Some(ENTRA_CREATE_USER),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    let user = r.json["id"].as_str().unwrap().to_owned();
    assert_eq!(
        r.headers[header::LOCATION].to_str().unwrap(),
        format!("https://portalder.gov/scim/v2/Users/{user}")
    );
    assert_eq!(r.json["userName"], "Sam.Lee@portalder.gov");
    assert_eq!(r.json["active"], true);
    assert_eq!(r.json["title"], "Crew lead");
    assert_eq!(
        r.json[super::filter::ENTERPRISE]["department"],
        "Public Works"
    );
    let (sam, name, status) = person(&t, "sam.lee@portalder.gov").await;
    assert_eq!((name.as_str(), status.as_str()), ("Sam Lee", "active"));
    assert_ne!(
        sam.to_string(),
        user,
        "the SCIM id is its own, not the person's"
    );

    // Again: a conflict, in the SCIM error schema, and kept for T12.
    let r = scim(
        &t,
        A,
        &tok,
        "POST",
        "/scim/v2/Users",
        Some(ENTRA_CREATE_USER),
    )
    .await;
    is_error(&r, 409, Some("uniqueness"));

    for q in [
        "filter=userName+eq+%22sam.lee%40PORTALDER.gov%22",
        "filter=externalId+eq+%228c1d7b2e-5f4a-4c2b-9e3d-2a7f1b6c0d91%22",
        &format!("filter=id+eq+%22{user}%22"),
    ] {
        let r = scim(&t, A, &tok, "GET", &format!("/scim/v2/Users?{q}"), None).await;
        assert_eq!(r.json["totalResults"], 1, "{q}: {}", r.text);
        assert_eq!(r.json["Resources"][0]["id"], user.as_str());
    }

    // Groups: one the mapping names, one it doesn't.
    let r = scim(
        &t,
        A,
        &tok,
        "POST",
        "/scim/v2/Groups",
        Some(ENTRA_CREATE_GROUP),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    let editors = r.json["id"].as_str().unwrap().to_owned();
    let r = scim(
        &t,
        A,
        &tok,
        "POST",
        "/scim/v2/Groups",
        Some(ENTRA_CREATE_UNMAPPED_GROUP),
    )
    .await;
    let all_staff = r.json["id"].as_str().unwrap().to_owned();
    assert!(
        roles_on(&t, sam, t.a).await.is_empty(),
        "no groups, no default role: nothing"
    );

    let add = fill(ENTRA_ADD_MEMBER, &user, "");
    let r = scim(
        &t,
        A,
        &tok,
        "PATCH",
        &format!("/scim/v2/Groups/{all_staff}"),
        Some(&add),
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text);
    assert!(
        roles_on(&t, sam, t.a).await.is_empty(),
        "an unmapped group gives nothing"
    );
    let r = scim(
        &t,
        A,
        &tok,
        "PATCH",
        &format!("/scim/v2/Groups/{editors}"),
        Some(&add),
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text);
    assert_eq!(roles_on(&t, sam, t.a).await, vec![EDITOR]);
    assert!(
        roles_on(&t, sam, t.b).await.is_empty(),
        "site A's groups give nothing on B"
    );
    let source: String =
        sqlx::query_scalar("SELECT source FROM principal_role WHERE principal_id = $1")
            .bind(sam)
            .fetch_one(&t.db)
            .await
            .unwrap();
    assert_eq!(source, "sso");

    let r = scim(&t, A, &tok, "GET", &format!("/scim/v2/Users/{user}"), None).await;
    let groups: Vec<&str> = r.json["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| g["display"].as_str().unwrap())
        .collect();
    assert_eq!(groups, ["All staff", "WEB-Editors-DPW"]);
    let r = scim(
        &t,
        A,
        &tok,
        "GET",
        "/scim/v2/Groups?excludedAttributes=members&filter=displayName+eq+%22WEB-Editors-DPW%22",
        None,
    )
    .await;
    assert_eq!(r.json["totalResults"], 1);
    assert!(r.json["Resources"][0].get("members").is_none());
    let r = scim(
        &t,
        A,
        &tok,
        "GET",
        &format!("/scim/v2/Groups/{editors}"),
        None,
    )
    .await;
    assert_eq!(r.json["members"][0]["value"], user.as_str());

    // Entra's attribute changes.
    let r = scim(
        &t,
        A,
        &tok,
        "PATCH",
        &format!("/scim/v2/Users/{user}"),
        Some(ENTRA_UPDATE_USER),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.json["displayName"], "Samantha Lee");
    assert_eq!(r.json["phoneNumbers"][0]["value"], "+1 555 0100");
    assert_eq!(r.json[super::filter::ENTERPRISE]["department"], "Parks");
    let (_, name, _) = person(&t, "samantha.lee@portalder.gov").await;
    assert_eq!(name, "Samantha Lee");

    // Removed from the group (Entra's value form): the role goes.
    let remove = fill(ENTRA_REMOVE_MEMBER, &user, "");
    let r = scim(
        &t,
        A,
        &tok,
        "PATCH",
        &format!("/scim/v2/Groups/{editors}"),
        Some(&remove),
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text);
    assert!(roles_on(&t, sam, t.a).await.is_empty());
    scim(
        &t,
        A,
        &tok,
        "PATCH",
        &format!("/scim/v2/Groups/{editors}"),
        Some(&add),
    )
    .await;
    assert_eq!(roles_on(&t, sam, t.a).await, vec![EDITOR]);

    // Turned off ("False"): the account is off, sessions end, roles go.
    add_session(&t, sam).await;
    let r = scim(
        &t,
        A,
        &tok,
        "PATCH",
        &format!("/scim/v2/Users/{user}"),
        Some(ENTRA_DISABLE_USER),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.json["active"], false);
    let (_, _, status) = person(&t, "samantha.lee@portalder.gov").await;
    assert_eq!(status, "suspended");
    assert_eq!(sessions(&t, sam).await, 0);
    assert!(roles_on(&t, sam, t.a).await.is_empty());

    // And on again: roles come back from the groups.
    let r = scim(
        &t,
        A,
        &tok,
        "PATCH",
        &format!("/scim/v2/Users/{user}"),
        Some(ENTRA_ENABLE_USER),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(person(&t, "samantha.lee@portalder.gov").await.2, "active");
    assert_eq!(roles_on(&t, sam, t.a).await, vec![EDITOR]);

    // A rename to a group the mapping doesn't name takes the role away.
    let r = scim(
        &t,
        A,
        &tok,
        "PATCH",
        &format!("/scim/v2/Groups/{editors}"),
        Some(ENTRA_RENAME_GROUP),
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text);
    assert!(roles_on(&t, sam, t.a).await.is_empty());

    // DELETE turns the person off and never deletes them; the user is gone from SCIM.
    add_session(&t, sam).await;
    let r = scim(
        &t,
        A,
        &tok,
        "DELETE",
        &format!("/scim/v2/Users/{user}"),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text);
    let (id, _, status) = person(&t, "samantha.lee@portalder.gov").await;
    assert_eq!((id, status.as_str()), (sam, "suspended"));
    assert_eq!(sessions(&t, sam).await, 0);
    let r = scim(&t, A, &tok, "GET", &format!("/scim/v2/Users/{user}"), None).await;
    is_error(&r, 404, None);
    let r = scim(
        &t,
        A,
        &tok,
        "GET",
        &format!("/scim/v2/Groups/{all_staff}"),
        None,
    )
    .await;
    assert_eq!(r.json["members"], json!([]));

    // Every change is the provider's agent's, in the audit log.
    let agent: Uuid = sqlx::query_scalar(
        "SELECT agent_id FROM scim_client WHERE provider_id = $1 AND site_id = $2",
    )
    .bind(LOADTEST_PROVIDER_ID)
    .bind(t.a)
    .fetch_one(&t.db)
    .await
    .unwrap();
    let actions: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT action FROM audit_event WHERE actor_id = $1 ORDER BY 1",
    )
    .bind(agent)
    .fetch_all(&t.db)
    .await
    .unwrap();
    for a in [
        "person.provision",
        "person.roles",
        "person.update",
        "scim_group.create",
        "scim_group.update",
    ] {
        assert!(actions.iter().any(|x| x == a), "{a} in {actions:?}");
    }
    let (s, b) = t.get(A, "/admin/people/audit-log").await;
    assert_eq!(s, StatusCode::OK);
    assert!(
        b.contains("Load test provider provisioning"),
        "the audit log names the provider's agent"
    );

    // T12's status: the last change and the 409.
    let (s, b) = t
        .get(
            A,
            &format!("/api/v1/auth/providers/{LOADTEST_PROVIDER_ID_STR}/scim"),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    let v: Value = serde_json::from_str(&b).unwrap();
    let endpoint = v["endpoint"].as_str().unwrap();
    assert!(
        endpoint.contains("portalder.gov") && endpoint.ends_with("/scim/v2"),
        "site A's own address: {endpoint}"
    );
    assert!(
        v["last_change"].as_str().unwrap().starts_with("Removed"),
        "{b}"
    );
    assert_eq!(
        v["errors"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["status"] == 409)
            .count(),
        1,
        "{b}"
    );
    assert_eq!(v["token_hint"].as_str().unwrap(), &tok[tok.len() - 4..]);

    // Provisioned again with the same email: the same person, on again.
    let r = scim(
        &t,
        A,
        &tok,
        "POST",
        "/scim/v2/Users",
        Some(&ENTRA_CREATE_USER.replace("Sam.Lee@", "Samantha.Lee@")),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    assert_eq!(r.json["id"], user.as_str(), "the deleted user comes back");
    assert_eq!(
        person(&t, "samantha.lee@portalder.gov").await,
        (sam, "Sam Lee".into(), "active".into())
    );
}

#[tokio::test]
async fn okta_provisions_and_deactivates() {
    let t = setup().await;
    let tok = token(&t, A).await;
    let r = scim(
        &t,
        A,
        &tok,
        "POST",
        "/scim/v2/Users",
        Some(OKTA_CREATE_USER),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    assert!(r.json.get("password").is_none(), "a password is never kept");
    let user = r.json["id"].as_str().unwrap().to_owned();
    let (rae, name, _) = person(&t, "rae.okafor@portalder.gov").await;
    assert_eq!(name, "Rae Okafor");

    let put = fill(OKTA_REPLACE_USER, &user, "");
    let r = scim(
        &t,
        A,
        &tok,
        "PUT",
        &format!("/scim/v2/Users/{user}"),
        Some(&put),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(
        person(&t, "rae.okafor@portalder.gov").await.1,
        "Rae Okafor-Grant"
    );

    // A group pushed with its members, under a name the mapping doesn't know...
    let r = scim(
        &t,
        A,
        &tok,
        "POST",
        "/scim/v2/Groups",
        Some(&fill(OKTA_CREATE_GROUP, &user, "")),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    let group = r.json["id"].as_str().unwrap().to_owned();
    assert_eq!(r.json["members"][0]["value"], user.as_str());
    assert!(roles_on(&t, rae, t.a).await.is_empty());
    // ...renamed to one it does: the role comes.
    let rename = fill(OKTA_RENAME_GROUP, &user, &group);
    let r = scim(
        &t,
        A,
        &tok,
        "PATCH",
        &format!("/scim/v2/Groups/{group}"),
        Some(&rename),
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text);
    assert_eq!(roles_on(&t, rae, t.a).await, vec![REVIEWER]);
    // Okta's filter-path remove, then add again.
    let r = scim(
        &t,
        A,
        &tok,
        "PATCH",
        &format!("/scim/v2/Groups/{group}"),
        Some(&fill(OKTA_REMOVE_MEMBER, &user, &group)),
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text);
    assert!(roles_on(&t, rae, t.a).await.is_empty());
    scim(
        &t,
        A,
        &tok,
        "PATCH",
        &format!("/scim/v2/Groups/{group}"),
        Some(&fill(OKTA_ADD_MEMBER, &user, &group)),
    )
    .await;
    assert_eq!(roles_on(&t, rae, t.a).await, vec![REVIEWER]);

    // Deactivated with a value object.
    add_session(&t, rae).await;
    let r = scim(
        &t,
        A,
        &tok,
        "PATCH",
        &format!("/scim/v2/Users/{user}"),
        Some(OKTA_DEACTIVATE_USER),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.json["active"], false);
    assert_eq!(person(&t, "rae.okafor@portalder.gov").await.2, "suspended");
    assert_eq!(sessions(&t, rae).await, 0);
    assert!(roles_on(&t, rae, t.a).await.is_empty());

    // Deleting the group: kept nowhere, gives nothing.
    let r = scim(
        &t,
        A,
        &tok,
        "DELETE",
        &format!("/scim/v2/Groups/{group}"),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let r = scim(
        &t,
        A,
        &tok,
        "GET",
        &format!("/scim/v2/Groups/{group}"),
        None,
    )
    .await;
    is_error(&r, 404, None);
}

/// A SCIM token for site A cannot see or change site B, and B's cannot see or change A.
#[tokio::test]
async fn a_token_stays_on_its_own_site() {
    let t = setup().await;
    let tok_a = token(&t, A).await;
    let tok_b = token(&t, B).await;
    let r = scim(
        &t,
        A,
        &tok_a,
        "POST",
        "/scim/v2/Users",
        Some(ENTRA_CREATE_USER),
    )
    .await;
    let user_a = r.json["id"].as_str().unwrap().to_owned();
    let r = scim(
        &t,
        A,
        &tok_a,
        "POST",
        "/scim/v2/Groups",
        Some(ENTRA_CREATE_GROUP),
    )
    .await;
    let group_a = r.json["id"].as_str().unwrap().to_owned();
    scim(
        &t,
        A,
        &tok_a,
        "PATCH",
        &format!("/scim/v2/Groups/{group_a}"),
        Some(&fill(ENTRA_ADD_MEMBER, &user_a, "")),
    )
    .await;
    let (sam, _, _) = person(&t, "sam.lee@portalder.gov").await;

    // A's token at B's address is no token at all.
    let r = scim(&t, B, &tok_a, "GET", "/scim/v2/Users", None).await;
    is_error(&r, 401, None);
    assert!(r.headers.contains_key(header::WWW_AUTHENTICATE));
    let r = scim(
        &t,
        B,
        &tok_a,
        "PATCH",
        &format!("/scim/v2/Users/{user_a}"),
        Some(ENTRA_DISABLE_USER),
    )
    .await;
    is_error(&r, 401, None);

    // B's own token sees nothing of A's.
    let r = scim(&t, B, &tok_b, "GET", "/scim/v2/Users", None).await;
    assert_eq!(r.json["totalResults"], 0, "{}", r.text);
    let r = scim(
        &t,
        B,
        &tok_b,
        "GET",
        "/scim/v2/Users?filter=userName+eq+%22Sam.Lee%40portalder.gov%22",
        None,
    )
    .await;
    assert_eq!(r.json["totalResults"], 0);
    let r = scim(&t, B, &tok_b, "GET", "/scim/v2/Groups", None).await;
    assert_eq!(r.json["totalResults"], 0);
    for (m, uri, body) in [
        ("GET", format!("/scim/v2/Users/{user_a}"), None),
        (
            "PUT",
            format!("/scim/v2/Users/{user_a}"),
            Some(ENTRA_CREATE_USER.to_owned()),
        ),
        (
            "PATCH",
            format!("/scim/v2/Users/{user_a}"),
            Some(ENTRA_DISABLE_USER.to_owned()),
        ),
        ("DELETE", format!("/scim/v2/Users/{user_a}"), None),
        ("GET", format!("/scim/v2/Groups/{group_a}"), None),
        (
            "PATCH",
            format!("/scim/v2/Groups/{group_a}"),
            Some(ENTRA_RENAME_GROUP.to_owned()),
        ),
        ("DELETE", format!("/scim/v2/Groups/{group_a}"), None),
    ] {
        let r = scim(&t, B, &tok_b, m, &uri, body.as_deref()).await;
        is_error(&r, 404, None);
    }
    // Nor can it put A's user in one of its groups.
    let r = scim(
        &t,
        B,
        &tok_b,
        "POST",
        "/scim/v2/Groups",
        Some(&fill(OKTA_CREATE_GROUP, &user_a, "")),
    )
    .await;
    is_error(&r, 400, Some("invalidValue"));

    // A's side is as it was.
    assert_eq!(person(&t, "sam.lee@portalder.gov").await.2, "active");
    assert_eq!(roles_on(&t, sam, t.a).await, vec![EDITOR]);
    let r = scim(
        &t,
        A,
        &tok_a,
        "GET",
        &format!("/scim/v2/Users/{user_a}"),
        None,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json["active"], true);
    // B's refusals are B's errors, not A's.
    let a_errors: i64 = sqlx::query_scalar("SELECT count(*) FROM scim_error WHERE site_id = $1")
        .bind(t.a)
        .fetch_one(&t.db)
        .await
        .unwrap();
    assert_eq!(a_errors, 0);
}

/// Someone who also works on another site keeps their account when this site turns them off.
#[tokio::test]
async fn a_person_on_another_site_keeps_their_account() {
    let t = setup().await;
    let tok = token(&t, A).await;
    let r = scim(
        &t,
        A,
        &tok,
        "POST",
        "/scim/v2/Users",
        Some(ENTRA_CREATE_USER),
    )
    .await;
    let user = r.json["id"].as_str().unwrap().to_owned();
    let r = scim(
        &t,
        A,
        &tok,
        "POST",
        "/scim/v2/Groups",
        Some(ENTRA_CREATE_GROUP),
    )
    .await;
    let group = r.json["id"].as_str().unwrap().to_owned();
    scim(
        &t,
        A,
        &tok,
        "PATCH",
        &format!("/scim/v2/Groups/{group}"),
        Some(&fill(ENTRA_ADD_MEMBER, &user, "")),
    )
    .await;
    let (sam, _, _) = person(&t, "sam.lee@portalder.gov").await;
    sqlx::query("INSERT INTO principal_role (principal_id, role_id, site_id) VALUES ($1, $2, $3)")
        .bind(sam)
        .bind(REVIEWER)
        .bind(t.b)
        .execute(&t.db)
        .await
        .unwrap();
    add_session(&t, sam).await;
    let r = scim(
        &t,
        A,
        &tok,
        "PATCH",
        &format!("/scim/v2/Users/{user}"),
        Some(ENTRA_DISABLE_USER),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(person(&t, "sam.lee@portalder.gov").await.2, "active");
    assert!(roles_on(&t, sam, t.a).await.is_empty(), "off here");
    assert_eq!(
        roles_on(&t, sam, t.b).await,
        vec![REVIEWER],
        "B's role stays"
    );
    assert_eq!(sessions(&t, sam).await, 0);
    // Nor do their name or email change from here.
    let r = scim(
        &t,
        A,
        &tok,
        "PATCH",
        &format!("/scim/v2/Users/{user}"),
        Some(ENTRA_UPDATE_USER),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(person(&t, "sam.lee@portalder.gov").await.1, "Sam Lee");
}

#[tokio::test]
async fn refusals_are_scim_errors() {
    let t = setup().await;
    let r = scim(&t, A, "", "GET", "/scim/v2/Users", None).await;
    is_error(&r, 401, None);
    let r = scim(&t, A, "bl_scim_nope", "GET", "/scim/v2/Users", None).await;
    is_error(&r, 401, None);
    // An agent token is not a SCIM token, and the agent gate lets SCIM answer for itself.
    let agent_token = crate::sites::scope(t.a, crate::agents::dev::loadtest_token(&t.db))
        .await
        .unwrap();
    let r = scim(
        &t,
        A,
        &agent_token,
        "POST",
        "/scim/v2/Users",
        Some(OKTA_CREATE_USER),
    )
    .await;
    is_error(&r, 401, None);

    let tok = token(&t, A).await;
    let r = scim(
        &t,
        A,
        &tok,
        "GET",
        "/scim/v2/Users?filter=userName+co+%22sam%22",
        None,
    )
    .await;
    is_error(&r, 400, Some("invalidFilter"));
    let r = scim(
        &t,
        A,
        &tok,
        "GET",
        "/scim/v2/Users?filter=title+eq+%22x%22",
        None,
    )
    .await;
    is_error(&r, 400, Some("invalidFilter"));
    let r = scim(&t, A, &tok, "GET", "/scim/v2/Users?count=many", None).await;
    is_error(&r, 400, Some("invalidValue"));
    let r = scim(&t, A, &tok, "POST", "/scim/v2/Users", Some("{not json")).await;
    is_error(&r, 400, Some("invalidSyntax"));
    let r = scim(
        &t,
        A,
        &tok,
        "POST",
        "/scim/v2/Users",
        Some(r#"{"userName":"no email"}"#),
    )
    .await;
    is_error(&r, 400, Some("invalidValue"));
    let r = scim(
        &t,
        A,
        &tok,
        "PATCH",
        "/scim/v2/Users/not-an-id",
        Some(ENTRA_DISABLE_USER),
    )
    .await;
    is_error(&r, 404, None);
    let r = scim(
        &t,
        A,
        &tok,
        "POST",
        "/scim/v2/Groups",
        Some(ENTRA_CREATE_GROUP),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED);
    let r = scim(
        &t,
        A,
        &tok,
        "POST",
        "/scim/v2/Groups",
        Some(&ENTRA_CREATE_GROUP.replace("WEB-Editors-DPW", "web-editors-dpw")),
    )
    .await;
    is_error(&r, 409, Some("uniqueness"));
    let r = scim(
        &t,
        A,
        &tok,
        "PATCH",
        &format!("/scim/v2/Users/{}", Uuid::now_v7()),
        Some(r#"{"Operations":[{"op":"jump"}]}"#),
    )
    .await;
    is_error(&r, 400, Some("invalidSyntax"));

    // Kept for T12, newest first, at most 20.
    let errors: i64 = sqlx::query_scalar("SELECT count(*) FROM scim_error WHERE site_id = $1")
        .bind(t.a)
        .fetch_one(&t.db)
        .await
        .unwrap();
    assert_eq!(errors, 8);
    for _ in 0..25 {
        scim(&t, A, &tok, "GET", "/scim/v2/Users?filter=bad", None).await;
    }
    let errors: i64 = sqlx::query_scalar("SELECT count(*) FROM scim_error WHERE site_id = $1")
        .bind(t.a)
        .fetch_one(&t.db)
        .await
        .unwrap();
    assert_eq!(errors, 20);

    // A new token stops the old one.
    let newer = token(&t, A).await;
    let r = scim(&t, A, &tok, "GET", "/scim/v2/Users", None).await;
    is_error(&r, 401, None);
    let r = scim(&t, A, &newer, "GET", "/scim/v2/Users", None).await;
    assert_eq!(r.status, StatusCode::OK);

    // A paused provisioning agent stops provisioning.
    sqlx::query("UPDATE agent SET status = 'suspended' WHERE id = (SELECT agent_id FROM scim_client WHERE site_id = $1)")
        .bind(t.a)
        .execute(&t.db)
        .await
        .unwrap();
    let r = scim(&t, A, &newer, "GET", "/scim/v2/Users", None).await;
    is_error(&r, 403, None);
}

#[tokio::test]
async fn lists_page() {
    let t = setup().await;
    let tok = token(&t, A).await;
    for i in 0..5 {
        let body = OKTA_CREATE_USER.replace("rae.okafor@", &format!("person{i}@"));
        let r = scim(&t, A, &tok, "POST", "/scim/v2/Users", Some(&body)).await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    }
    let r = scim(
        &t,
        A,
        &tok,
        "GET",
        "/scim/v2/Users?startIndex=1&count=2",
        None,
    )
    .await;
    assert_eq!(
        (
            r.json["totalResults"].as_i64(),
            r.json["itemsPerPage"].as_i64()
        ),
        (Some(5), Some(2))
    );
    let first = r.json["Resources"][0]["id"].clone();
    let r = scim(
        &t,
        A,
        &tok,
        "GET",
        "/scim/v2/Users?startIndex=5&count=2",
        None,
    )
    .await;
    assert_eq!(r.json["totalResults"], 5);
    assert_eq!(r.json["itemsPerPage"], 1);
    assert_eq!(r.json["startIndex"], 5);
    assert_ne!(r.json["Resources"][0]["id"], first);
    let r = scim(&t, A, &tok, "GET", "/scim/v2/Users?count=0", None).await;
    assert_eq!(
        (
            r.json["totalResults"].as_i64(),
            r.json["Resources"].as_array().map(Vec::len)
        ),
        (Some(5), Some(0))
    );
}

/// T12: the section, a token shown once, and its last four characters after.
#[tokio::test]
async fn t12_makes_a_token_once() {
    let t = setup().await;
    let edit = format!("/admin/settings/single-sign-on/provider?id={LOADTEST_PROVIDER_ID_STR}");
    let (s, b) = t.get(A, &edit).await;
    assert_eq!(s, StatusCode::OK);
    assert!(b.contains("Provisioning (SCIM)"));
    assert!(b.contains("Make a token"));
    assert!(b.contains("None yet"));
    assert!(b.contains("scim/<wbr>v2"), "the endpoint address");

    let mut req = Request::builder()
        .method("POST")
        .uri(format!(
            "/admin/settings/single-sign-on/{LOADTEST_PROVIDER_ID_STR}/scim-token"
        ))
        .header(header::HOST, A)
        .header(header::COOKIE, &t.cookie)
        .header(header::ORIGIN, "http://localhost")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
    req = req.header("sec-fetch-site", "same-origin");
    let res = t
        .router
        .clone()
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::CREATED);
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 24)
        .await
        .unwrap();
    let page = String::from_utf8_lossy(&bytes);
    let start = page.find("bl_scim_").expect("the token is on the page");
    let shown = &page[start..start + 8 + 32];
    assert!(page.contains("shown only now"));

    // It works, and is never shown again.
    let r = scim(&t, A, shown, "GET", "/scim/v2/Users", None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let (_, b) = t.get(A, &edit).await;
    assert!(!b.contains(shown));
    assert!(b.contains(&shown[shown.len() - 4..]), "ends in …");
    assert!(b.contains("Make a new token"));
    assert!(b.contains("Last sync"));
    // Token made by a person, in the audit log.
    let n: i64 =
        sqlx::query_scalar("SELECT count(*) FROM audit_event WHERE action = 'scim.token.create'")
            .fetch_one(&t.db)
            .await
            .unwrap();
    assert_eq!(n, 1);
}

/// T12 after Bauhaus's check: the status line in each state, the agent named, the confirm
/// dialog before a new token, Stop provisioning, errors in plain words.
#[tokio::test]
async fn t12_status_confirm_and_stop() {
    let t = setup().await;
    let edit = format!("/admin/settings/single-sign-on/provider?id={LOADTEST_PROVIDER_ID_STR}");
    let (_, b) = t.get(A, &edit).await;
    assert!(b.contains("Not set up"));
    assert!(!b.contains("Changes are made by the agent"));
    assert!(!b.contains("Stop provisioning"));
    // No token, nothing to confirm: the dialog doesn't open.
    let (_, b) = t.get(A, &format!("{edit}&scim=new-token")).await;
    assert!(!b.contains("Make a new token?"));

    let tok = token(&t, A).await;
    let (_, b) = t.get(A, &edit).await;
    assert!(b.contains("Working"), "a live token and no errors");
    assert!(b.contains("Changes are made by the agent"));
    assert!(b.contains("Load test provider provisioning"));
    assert!(b.contains("/admin/people/agents/"));
    assert!(
        b.contains(", made today, "),
        "lower-case today mid-sentence"
    );
    assert!(b.contains("Stop provisioning"));

    // Errors today, in plain words with the code last.
    scim(
        &t,
        A,
        &tok,
        "POST",
        "/scim/v2/Users",
        Some(ENTRA_CREATE_USER),
    )
    .await;
    let r = scim(
        &t,
        A,
        &tok,
        "POST",
        "/scim/v2/Users",
        Some(ENTRA_CREATE_USER),
    )
    .await;
    assert_eq!(
        r.json["detail"],
        "Sam Lee (sam.lee@portalder.gov) is already here."
    );
    let r = scim(
        &t,
        A,
        &tok,
        "GET",
        "/scim/v2/Users?filter=title+eq+%22x%22",
        None,
    )
    .await;
    let unknown_attr = r.json["detail"].as_str().unwrap().to_owned();
    let r = scim(
        &t,
        A,
        &tok,
        "GET",
        "/scim/v2/Users?filter=userName+sw+%22s%22",
        None,
    )
    .await;
    let bad_op = r.json["detail"].as_str().unwrap().to_owned();
    assert_eq!(
        unknown_attr.split(" It could not").next(),
        bad_op.split(" It could not").next(),
        "one wording for a filter Baseline can't use"
    );
    assert!(!bad_op.contains('`'));
    let (_, b) = t.get(A, &edit).await;
    assert!(b.contains("3 errors today"), "{b}");
    assert!(b.contains("Sam Lee (sam.lee@portalder.gov) is already here. (409)"));

    // The confirm dialog over an inert page.
    let (_, b) = t.get(A, &format!("{edit}&scim=new-token")).await;
    assert!(b.contains("Make a new token?"));
    assert!(b.contains("Provisioning fails until you paste the new one into your provider."));
    assert!(b.contains(" inert"));
    let (_, b) = t.get(A, &format!("{edit}&scim=stop")).await;
    assert!(b.contains("Stop provisioning?"));

    // Paused on its agent page: said here, with the link.
    sqlx::query("UPDATE agent SET status = 'suspended' WHERE id = (SELECT agent_id FROM scim_client WHERE site_id = $1)")
        .bind(t.a)
        .execute(&t.db)
        .await
        .unwrap();
    let (_, b) = t.get(A, &edit).await;
    assert!(
        b.contains("Paused") && b.contains(">See the agent</a>"),
        "{b}"
    );
    sqlx::query("UPDATE agent SET status = 'active'")
        .execute(&t.db)
        .await
        .unwrap();

    // Stop provisioning: the token stops, people stay.
    let res = t
        .router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/admin/settings/single-sign-on/{LOADTEST_PROVIDER_ID_STR}/scim-stop"
                ))
                .header(header::HOST, A)
                .header(header::COOKIE, &t.cookie)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::SEE_OTHER);
    let r = scim(&t, A, &tok, "GET", "/scim/v2/Users", None).await;
    is_error(&r, 401, None);
    assert_eq!(person(&t, "sam.lee@portalder.gov").await.2, "active");
    let (_, b) = t.get(A, &format!("{edit}&done=scim-stopped")).await;
    assert!(b.contains("Provisioning stopped."));
    assert!(b.contains("Not set up"));
    assert!(b.contains("Make a token"));
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_event WHERE action = 'scim.stop'")
        .fetch_one(&t.db)
        .await
        .unwrap();
    assert_eq!(n, 1);
    // The API says so too, and stopping again is harmless.
    let (s, b) = t
        .send(
            "POST",
            A,
            &format!("/api/v1/auth/providers/{LOADTEST_PROVIDER_ID_STR}/scim/stop"),
            None,
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    assert!(b.contains("\"stopped\":false"));
}

/// Agents can neither make a provisioning token nor stop provisioning.
#[tokio::test]
async fn agents_cannot_make_or_stop_tokens() {
    let reg = crate::mcp::registry::registry();
    for name in ["auth.providers.scim.token", "auth.providers.scim.stop"] {
        assert!(reg.get(name).unwrap().people_only, "{name}");
    }
}
