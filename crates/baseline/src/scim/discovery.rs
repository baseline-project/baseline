//! Discovery (RFC 7644 §4): what this server supports, without a token.
use super::filter::{CORE_GROUP, CORE_USER, ENTERPRISE};
use super::{LIST_SCHEMA, ScimError, scim_json};
use crate::AppState;
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

async fn base(state: &AppState) -> String {
    super::endpoint(state).await
}

/// `GET /scim/v2/ServiceProviderConfig`.
pub async fn service_provider_config(State(state): State<AppState>) -> Response {
    let base = base(&state).await;
    scim_json(
        StatusCode::OK,
        &json!({
            "schemas": ["urn:ietf:params:scim:schemas:core:2.0:ServiceProviderConfig"],
            "patch": {"supported": true},
            "bulk": {"supported": false, "maxOperations": 0, "maxPayloadSize": 0},
            "filter": {"supported": true, "maxResults": super::MAX_COUNT},
            "changePassword": {"supported": false},
            "sort": {"supported": false},
            "etag": {"supported": false},
            "authenticationSchemes": [{
                "type": "oauthbearertoken",
                "name": "Bearer token",
                "description": "The provisioning token made on Settings › Single sign-on, sent as Authorization: Bearer bl_scim_…",
                "primary": true,
            }],
            "meta": {"resourceType": "ServiceProviderConfig", "location": format!("{base}/ServiceProviderConfig")},
        }),
    )
}

fn type_doc(base: &str, name: &str) -> Option<Value> {
    let (endpoint, schema, ext) = match name {
        "User" => ("/Users", CORE_USER, true),
        "Group" => ("/Groups", CORE_GROUP, false),
        _ => return None,
    };
    let mut v = json!({
        "schemas": ["urn:ietf:params:scim:schemas:core:2.0:ResourceType"],
        "id": name,
        "name": name,
        "endpoint": endpoint,
        "schema": schema,
        "meta": {"resourceType": "ResourceType", "location": format!("{base}/ResourceTypes/{name}")},
    });
    if ext {
        v["schemaExtensions"] = json!([{"schema": ENTERPRISE, "required": false}]);
    }
    Some(v)
}

fn list(items: Vec<Value>) -> Response {
    scim_json(
        StatusCode::OK,
        &json!({
            "schemas": [LIST_SCHEMA],
            "totalResults": items.len(),
            "startIndex": 1,
            "itemsPerPage": items.len(),
            "Resources": items,
        }),
    )
}

/// `GET /scim/v2/ResourceTypes`.
pub async fn resource_types(State(state): State<AppState>) -> Response {
    let base = base(&state).await;
    list(
        ["User", "Group"]
            .iter()
            .filter_map(|n| type_doc(&base, n))
            .collect(),
    )
}

/// `GET /scim/v2/ResourceTypes/{id}`.
pub async fn resource_type_one(state: &AppState, id: &str) -> Response {
    match type_doc(&base(state).await, id) {
        Some(v) => scim_json(StatusCode::OK, &v),
        None => ScimError::not_found("resource type").into_response(),
    }
}

pub async fn resource_type(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    resource_type_one(&state, &id).await
}

fn attr(name: &str, kind: &str, multi: bool, required: bool, desc: &str) -> Value {
    json!({
        "name": name, "type": kind, "multiValued": multi, "description": desc,
        "required": required, "caseExact": false, "mutability": "readWrite",
        "returned": "default", "uniqueness": if name == "userName" || name == "displayName" { "server" } else { "none" },
    })
}

fn complex(name: &str, multi: bool, desc: &str, subs: Vec<Value>) -> Value {
    let mut v = attr(name, "complex", multi, false, desc);
    v["subAttributes"] = Value::Array(subs);
    v
}

fn schema_docs(base: &str) -> Vec<Value> {
    let s = |n: &str, d: &str| attr(n, "string", false, false, d);
    let user = json!({
        "id": CORE_USER,
        "name": "User",
        "description": "A person who can sign in to Baseline.",
        "attributes": [
            attr("userName", "string", false, true, "Unique here. An email address unless emails gives one."),
            complex("name", false, "The person's name.", vec![
                s("formatted", "The whole name, as shown."),
                s("givenName", "Given name."),
                s("familyName", "Family name."),
            ]),
            s("displayName", "Used as the name when name is not sent."),
            attr("active", "boolean", false, false, "false turns the person off and ends their sessions."),
            complex("emails", true, "The primary (else work, else first) is the person's email.", vec![
                s("value", "Email address."),
                s("type", "work, home or other."),
                attr("primary", "boolean", false, false, "The one Baseline uses."),
            ]),
            complex("groups", true, "Read only: the groups the person is in here.", vec![
                s("value", "The group's id."),
                s("display", "The group's name."),
            ]),
        ],
        "meta": {"resourceType": "Schema", "location": format!("{base}/Schemas/{CORE_USER}")},
    });
    let group = json!({
        "id": CORE_GROUP,
        "name": "Group",
        "description": "A group from the identity provider. Role mapping turns it into roles.",
        "attributes": [
            attr("displayName", "string", false, true, "Matched against Role mapping's group names."),
            complex("members", true, "The group's users.", vec![
                s("value", "The user's id."),
                s("display", "The user's name."),
            ]),
        ],
        "meta": {"resourceType": "Schema", "location": format!("{base}/Schemas/{CORE_GROUP}")},
    });
    let enterprise = json!({
        "id": ENTERPRISE,
        "name": "EnterpriseUser",
        "description": "Kept and given back as sent.",
        "attributes": [
            s("employeeNumber", "Employee number."),
            s("department", "Department."),
            s("organization", "Organization."),
            complex("manager", false, "Manager.", vec![s("value", "The manager's id.")]),
        ],
        "meta": {"resourceType": "Schema", "location": format!("{base}/Schemas/{ENTERPRISE}")},
    });
    vec![user, group, enterprise]
}

/// `GET /scim/v2/Schemas`.
pub async fn schemas(State(state): State<AppState>) -> Response {
    list(schema_docs(&base(&state).await))
}

/// `GET /scim/v2/Schemas/{id}`.
pub async fn schema(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let base = base(&state).await;
    match schema_docs(&base).into_iter().find(|s| {
        s["id"]
            .as_str()
            .is_some_and(|i| i.eq_ignore_ascii_case(&id))
    }) {
        Some(s) => scim_json(StatusCode::OK, &s),
        None => ScimError::not_found("schema").into_response(),
    }
}
