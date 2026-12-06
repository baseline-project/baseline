//! Request bodies as Microsoft Entra ID and Okta send them, recorded from their provisioning
//! (Entra's "SCIM 2.0 user and group schema" requests, Okta's SCIM 2.0 connector). `{USER}` and
//! `{GROUP}` stand for ids Baseline gave out earlier in a test.

// ---- Microsoft Entra ID ---------------------------------------------------------------------

pub const ENTRA_CREATE_USER: &str = r#"{
  "schemas": [
    "urn:ietf:params:scim:schemas:core:2.0:User",
    "urn:ietf:params:scim:schemas:extension:enterprise:2.0:User"
  ],
  "externalId": "8c1d7b2e-5f4a-4c2b-9e3d-2a7f1b6c0d91",
  "userName": "Sam.Lee@portalder.gov",
  "active": true,
  "addresses": [],
  "displayName": "Sam Lee",
  "emails": [
    { "primary": true, "type": "work", "value": "Sam.Lee@portalder.gov" }
  ],
  "meta": { "resourceType": "User" },
  "name": { "formatted": "Sam Lee", "familyName": "Lee", "givenName": "Sam" },
  "phoneNumbers": [],
  "roles": [],
  "title": "Crew lead",
  "urn:ietf:params:scim:schemas:extension:enterprise:2.0:User": {
    "department": "Public Works",
    "employeeNumber": "4417"
  }
}"#;

pub const ENTRA_UPDATE_USER: &str = r#"{
  "schemas": ["urn:ietf:params:scim:api:messages:2.0:PatchOp"],
  "Operations": [
    { "op": "Replace", "path": "displayName", "value": "Samantha Lee" },
    { "op": "Replace", "path": "name.givenName", "value": "Samantha" },
    { "op": "Replace", "path": "name.formatted", "value": "Samantha Lee" },
    { "op": "Replace", "path": "emails[type eq \"work\"].value", "value": "Samantha.Lee@portalder.gov" },
    { "op": "Add", "path": "urn:ietf:params:scim:schemas:extension:enterprise:2.0:User:department", "value": "Parks" },
    { "op": "Add", "path": "phoneNumbers[type eq \"work\"].value", "value": "+1 555 0100" }
  ]
}"#;

/// Entra's booleans come as strings.
pub const ENTRA_DISABLE_USER: &str = r#"{
  "schemas": ["urn:ietf:params:scim:api:messages:2.0:PatchOp"],
  "Operations": [{ "op": "Replace", "path": "active", "value": "False" }]
}"#;

pub const ENTRA_ENABLE_USER: &str = r#"{
  "schemas": ["urn:ietf:params:scim:api:messages:2.0:PatchOp"],
  "Operations": [{ "op": "Replace", "path": "active", "value": "True" }]
}"#;

pub const ENTRA_CREATE_GROUP: &str = r#"{
  "schemas": [
    "urn:ietf:params:scim:schemas:core:2.0:Group",
    "http://schemas.microsoft.com/2006/11/ResourceManagement/ADSCIM/2.0/Group"
  ],
  "externalId": "a3f9e0c4-0b7d-4e55-8f21-3c6d9b1e7a02",
  "displayName": "WEB-Editors-DPW",
  "meta": { "resourceType": "Group" }
}"#;

pub const ENTRA_CREATE_UNMAPPED_GROUP: &str = r#"{
  "schemas": ["urn:ietf:params:scim:schemas:core:2.0:Group"],
  "externalId": "5d2c8a71-6e3f-4b90-a1d4-7f0e2b9c3d18",
  "displayName": "All staff",
  "meta": { "resourceType": "Group" }
}"#;

pub const ENTRA_ADD_MEMBER: &str = r#"{
  "schemas": ["urn:ietf:params:scim:api:messages:2.0:PatchOp"],
  "Operations": [
    { "op": "Add", "path": "members", "value": [{ "value": "{USER}" }] }
  ]
}"#;

/// Entra removes members with the member in `value`, not in a path filter.
pub const ENTRA_REMOVE_MEMBER: &str = r#"{
  "schemas": ["urn:ietf:params:scim:api:messages:2.0:PatchOp"],
  "Operations": [
    { "op": "Remove", "path": "members", "value": [{ "value": "{USER}" }] }
  ]
}"#;

pub const ENTRA_RENAME_GROUP: &str = r#"{
  "schemas": ["urn:ietf:params:scim:api:messages:2.0:PatchOp"],
  "Operations": [{ "op": "Replace", "path": "displayName", "value": "WEB-Editors-Parks" }]
}"#;

// ---- Okta -----------------------------------------------------------------------------------

pub const OKTA_CREATE_USER: &str = r#"{
  "schemas": ["urn:ietf:params:scim:schemas:core:2.0:User"],
  "userName": "rae.okafor@portalder.gov",
  "name": { "givenName": "Rae", "familyName": "Okafor" },
  "emails": [
    { "primary": true, "value": "rae.okafor@portalder.gov", "type": "work" }
  ],
  "displayName": "Rae Okafor",
  "locale": "en-US",
  "externalId": "00u1a2b3c4D5e6F7g8h9",
  "groups": [],
  "password": "1mz050nq",
  "active": true
}"#;

/// Okta sends the whole profile back with PUT.
pub const OKTA_REPLACE_USER: &str = r#"{
  "schemas": ["urn:ietf:params:scim:schemas:core:2.0:User"],
  "id": "{USER}",
  "userName": "rae.okafor@portalder.gov",
  "name": { "givenName": "Rae", "familyName": "Okafor-Grant" },
  "emails": [
    { "primary": true, "value": "rae.okafor@portalder.gov", "type": "work" }
  ],
  "displayName": "Rae Okafor-Grant",
  "locale": "en-US",
  "externalId": "00u1a2b3c4D5e6F7g8h9",
  "groups": [],
  "active": true,
  "meta": { "resourceType": "User" }
}"#;

/// Okta deactivates with a value object and no path.
pub const OKTA_DEACTIVATE_USER: &str = r#"{
  "schemas": ["urn:ietf:params:scim:api:messages:2.0:PatchOp"],
  "Operations": [{ "op": "replace", "value": { "active": false } }]
}"#;

pub const OKTA_CREATE_GROUP: &str = r#"{
  "schemas": ["urn:ietf:params:scim:schemas:core:2.0:Group"],
  "displayName": "Reviewers",
  "members": [{ "value": "{USER}", "display": "rae.okafor@portalder.gov" }]
}"#;

pub const OKTA_REMOVE_MEMBER: &str = r#"{
  "schemas": ["urn:ietf:params:scim:api:messages:2.0:PatchOp"],
  "Operations": [{ "op": "remove", "path": "members[value eq \"{USER}\"]" }]
}"#;

pub const OKTA_ADD_MEMBER: &str = r#"{
  "schemas": ["urn:ietf:params:scim:api:messages:2.0:PatchOp"],
  "Operations": [
    { "op": "add", "path": "members", "value": [{ "value": "{USER}", "display": "rae.okafor@portalder.gov" }] }
  ]
}"#;

/// Okta renames with a value object that carries the id.
pub const OKTA_RENAME_GROUP: &str = r#"{
  "schemas": ["urn:ietf:params:scim:api:messages:2.0:PatchOp"],
  "Operations": [{ "op": "replace", "value": { "id": "{GROUP}", "displayName": "WEB-Reviewers" } }]
}"#;
