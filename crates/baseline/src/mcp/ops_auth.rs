//! People, roles and single sign-on operations (`routes::auth`), for the registry. The
//! handlers check permissions themselves too; the ones here are what the gate checks first and
//! what `tools/list` shows. See `crate::mcp::registry`.
use super::registry::{Effect, Op, array, boolean, integer, obj, one_of, string, uuid};
use crate::auth::permissions::{
    AGENTS_CONNECT, PEOPLE_INVITE, PEOPLE_MANAGE, PEOPLE_VIEW, SETTINGS_CHANGE,
};
use crate::manifest::Method;
use serde_json::{Value, json};

fn person_id() -> Value {
    uuid("The person's id")
}
fn provider_id() -> Value {
    uuid("The single sign-on provider's id")
}
fn role_grants() -> Value {
    array(
        "Roles to give",
        json!({"type": "object", "properties": {
            "role_id": uuid("From people.roles.list"),
            "departments": array("Limit the role to these departments; empty means all", json!({"type": "string"})),
        }, "required": ["role_id"]}),
    )
}
fn provider_fields() -> Value {
    json!({
        "name": string("Shown on the sign-in button"),
        "vendor": string("e.g. Microsoft Entra ID"),
        "issuer_url": string("The provider's issuer address"),
        "client_id": string("Client ID"),
        "client_secret": string("Client secret (write-only; empty removes it)"),
        "redirect_url": string("Redirect address registered with the provider"),
        "email_domains": array("Email domains that sign in here", json!({"type": "string"})),
        "enabled": boolean("Turned on"),
        "sso_only": boolean("Single sign-on only for these domains"),
        "jit_create": boolean("Create an account at first sign-in"),
        "single_logout": boolean("Sign out of the provider too"),
        "scopes": array("OpenID scopes", json!({"type": "string"})),
        "groups_claim": string("Claim that holds groups"),
    })
}
fn mapping_rules() -> Value {
    array(
        "Rules, first match wins",
        json!({"type": "object", "properties": {
            "group": string("Provider group"),
            "role_id": uuid("Role to give"),
            "departments": array("Departments; empty means all", json!({"type": "string"})),
        }}),
    )
}

const PEOPLE_GET: Op = Op {
    permission: Some(PEOPLE_VIEW),
    ..Op::GET
};
const SETTINGS_GET: Op = Op {
    permission: Some(SETTINGS_CHANGE),
    ..Op::GET
};

pub const OPS: &[Op] = &[
    Op {
        name: "auth.me",
        title: "Who am I",
        description: "The calling person or agent: name, kind, roles and permissions.",
        path: "/api/v1/auth/me",
        ..Op::GET
    },
    // --- Single sign-on (T12, P12) ---------------------------------------------------------
    Op {
        name: "auth.providers.list",
        title: "List sign-on providers",
        description: "Single sign-on providers with their domains and last test result.",
        path: "/api/v1/auth/providers",
        ..SETTINGS_GET
    },
    Op {
        name: "auth.providers.get",
        title: "Get a sign-on provider",
        description: "One single sign-on provider. The client secret is never shown, only its last four characters.",
        path: "/api/v1/auth/providers/{id}",
        input: || obj(json!({"id": provider_id()}), &["id"]),
        ..SETTINGS_GET
    },
    Op {
        name: "auth.providers.create",
        title: "Add a sign-on provider",
        description: "Adds an OpenID Connect provider.",
        path: "/api/v1/auth/providers",
        permission: Some(SETTINGS_CHANGE),
        input: || obj(provider_fields(), &["name", "issuer_url", "client_id"]),
        ..Op::write(Effect::Admin, "create")
    },
    Op {
        name: "auth.providers.update",
        title: "Change a sign-on provider",
        description: "Changes the fields given; the rest stay.",
        method: Method::Patch,
        path: "/api/v1/auth/providers/{id}",
        permission: Some(SETTINGS_CHANGE),
        input: || {
            let mut p = provider_fields();
            p["id"] = provider_id();
            obj(p, &["id"])
        },
        ..Op::write(Effect::Admin, "change")
    },
    Op {
        name: "auth.providers.delete",
        title: "Remove a sign-on provider",
        description: "Removes a provider. People who signed in with it keep their accounts.",
        method: Method::Delete,
        path: "/api/v1/auth/providers/{id}",
        permission: Some(SETTINGS_CHANGE),
        input: || obj(json!({"id": provider_id()}), &["id"]),
        ..Op::write(Effect::Delete, "delete")
    },
    Op {
        name: "auth.providers.test_unsaved",
        title: "Test an issuer address",
        description: "Fetches the provider's discovery document before saving, and says what is wrong if anything.",
        method: Method::Post,
        path: "/api/v1/auth/providers/test",
        permission: Some(SETTINGS_CHANGE),
        input: || {
            obj(
                json!({"issuer_url": string("The issuer address")}),
                &["issuer_url"],
            )
        },
        ..Op::GET
    },
    Op {
        name: "auth.providers.test",
        title: "Test a sign-on provider",
        description: "Tests a saved provider's connection and records the result.",
        path: "/api/v1/auth/providers/{id}/test",
        permission: Some(SETTINGS_CHANGE),
        input: || obj(json!({"id": provider_id()}), &["id"]),
        ..Op::write(Effect::Admin, "change")
    },
    Op {
        name: "auth.providers.mapping.get",
        title: "Get role mapping",
        description: "How a provider's groups map to roles and departments (P12).",
        path: "/api/v1/auth/providers/{id}/mapping",
        input: || obj(json!({"id": provider_id()}), &["id"]),
        ..SETTINGS_GET
    },
    Op {
        name: "auth.providers.mapping.set",
        title: "Change role mapping",
        description: "Replaces a provider's whole role mapping.",
        method: Method::Put,
        path: "/api/v1/auth/providers/{id}/mapping",
        permission: Some(SETTINGS_CHANGE),
        input: || {
            obj(
                json!({
                    "id": provider_id(),
                    "groups_claim": string("Claim that holds groups"),
                    "default_role_id": uuid("Role when no rule matches; null for no access"),
                    "remove_stale_roles": boolean("Take roles away when someone leaves a group"),
                    "rules": mapping_rules(),
                }),
                &["id", "remove_stale_roles", "rules"],
            )
        },
        ..Op::write(Effect::Admin, "change")
    },
    Op {
        name: "auth.providers.mapping.check",
        title: "Check a person's roles",
        description: "Which roles a person would get from these groups, with the saved or unsaved rules. Changes nothing.",
        method: Method::Post,
        path: "/api/v1/auth/providers/{id}/mapping/check",
        permission: Some(SETTINGS_CHANGE),
        input: || {
            obj(
                json!({
                    "id": provider_id(),
                    "email": string("The person's email"),
                    "groups": array("Groups to try", json!({"type": "string"})),
                    "rules": mapping_rules(),
                    "default_role_id": uuid("With unsaved rules"),
                }),
                &["id", "email"],
            )
        },
        ..Op::GET
    },
    // --- People (P01–P06) -------------------------------------------------------------------
    Op {
        name: "people.list",
        title: "List people",
        description: "People, by name, filtered by status or a search.",
        path: "/api/v1/people",
        input: || {
            obj(
                json!({
                    "status": one_of("Only this status", &["active", "invited", "suspended"]),
                    "q": string("Search name and email"),
                    "limit": integer("How many"),
                    "offset": integer("Skip this many"),
                }),
                &[],
            )
        },
        ..PEOPLE_GET
    },
    Op {
        name: "people.get",
        title: "Get a person",
        description: "One person with roles, sign-in methods and status.",
        path: "/api/v1/people/{id}",
        input: || obj(json!({"id": person_id()}), &["id"]),
        ..PEOPLE_GET
    },
    Op {
        name: "people.invite",
        title: "Invite a person",
        description: "Creates an account and emails an invitation.",
        path: "/api/v1/people/invitations",
        permission: Some(PEOPLE_INVITE),
        input: || {
            obj(
                json!({"email": string("Their email"), "name": string("Their name"), "roles": role_grants()}),
                &["email"],
            )
        },
        ..Op::write(Effect::Admin, "create")
    },
    Op {
        name: "people.update",
        title: "Change a person",
        description: "Changes name, email or status (`suspended` turns the account off).",
        method: Method::Patch,
        path: "/api/v1/people/{id}",
        permission: Some(PEOPLE_MANAGE),
        input: || {
            obj(
                json!({
                    "id": person_id(),
                    "name": string("Name"),
                    "email": string("Email"),
                    "status": one_of("Account status", &["active", "suspended"]),
                }),
                &["id"],
            )
        },
        ..Op::write(Effect::Admin, "change")
    },
    Op {
        name: "people.roles.set",
        title: "Set a person's roles",
        description: "Replaces the roles given by hand; roles from single sign-on stay.",
        method: Method::Put,
        path: "/api/v1/people/{id}/roles",
        permission: Some(PEOPLE_MANAGE),
        input: || {
            obj(
                json!({"id": person_id(), "roles": role_grants()}),
                &["id", "roles"],
            )
        },
        ..Op::write(Effect::Admin, "change")
    },
    Op {
        name: "people.emergency_access.set",
        title: "Set emergency access",
        description: "Lets a person always sign in with a passkey, even when single sign-on is required.",
        method: Method::Put,
        path: "/api/v1/people/{id}/emergency-access",
        permission: Some(SETTINGS_CHANGE),
        input: || {
            obj(
                json!({"id": person_id(), "enabled": boolean("On or off")}),
                &["id", "enabled"],
            )
        },
        ..Op::write(Effect::Admin, "change")
    },
    Op {
        name: "people.sessions.list",
        title: "List a person's sessions",
        description: "Where a person is signed in.",
        path: "/api/v1/people/{id}/sessions",
        permission: Some(PEOPLE_MANAGE),
        input: || obj(json!({"id": person_id()}), &["id"]),
        ..Op::GET
    },
    Op {
        name: "people.sessions.revoke",
        title: "Sign a person out of one session",
        description: "Ends one of a person's sessions.",
        method: Method::Delete,
        path: "/api/v1/people/{id}/sessions/{session_id}",
        permission: Some(PEOPLE_MANAGE),
        input: || {
            obj(
                json!({"id": person_id(), "session_id": uuid("The session")}),
                &["id", "session_id"],
            )
        },
        ..Op::write(Effect::Admin, "change")
    },
    Op {
        name: "people.sign_out_everywhere",
        title: "Sign a person out everywhere",
        description: "Ends all of a person's sessions.",
        path: "/api/v1/people/{id}/sign-out-everywhere",
        permission: Some(PEOPLE_MANAGE),
        input: || obj(json!({"id": person_id()}), &["id"]),
        ..Op::write(Effect::Admin, "change")
    },
    Op {
        name: "people.second_step.reset",
        title: "Reset a person's second step",
        description: "Removes their authenticator app and recovery codes, so they set them up again.",
        path: "/api/v1/people/{id}/reset-second-step",
        permission: Some(PEOPLE_MANAGE),
        input: || obj(json!({"id": person_id()}), &["id"]),
        ..Op::write(Effect::Admin, "change")
    },
    // --- Roles (P04, P05) -------------------------------------------------------------------
    Op {
        name: "people.roles.list",
        title: "List roles",
        description: "Roles with their permissions and how many people and agents hold each.",
        path: "/api/v1/people/roles",
        ..PEOPLE_GET
    },
    Op {
        name: "people.permissions",
        title: "List permissions",
        description: "Every permission a role can grant, grouped.",
        path: "/api/v1/people/permissions",
        ..PEOPLE_GET
    },
    Op {
        name: "people.roles.create",
        title: "Create a role",
        description: "Adds a role with a set of permissions.",
        path: "/api/v1/people/roles",
        permission: Some(SETTINGS_CHANGE),
        input: || {
            obj(
                json!({
                    "name": string("Role name"),
                    "slug": string("Machine name; made from the name if left out"),
                    "description": string("One line"),
                    "permissions": array("Permission keys, from people.permissions", json!({"type": "string"})),
                }),
                &["name"],
            )
        },
        ..Op::write(Effect::Admin, "create")
    },
    Op {
        name: "people.roles.update",
        title: "Change a role",
        description: "Changes a role's name, description or permissions.",
        method: Method::Patch,
        path: "/api/v1/people/roles/{id}",
        permission: Some(SETTINGS_CHANGE),
        input: || {
            obj(
                json!({
                    "id": uuid("The role's id"),
                    "name": string("Role name"),
                    "description": string("One line"),
                    "permissions": array("Permission keys", json!({"type": "string"})),
                }),
                &["id"],
            )
        },
        ..Op::write(Effect::Admin, "change")
    },
    Op {
        name: "people.roles.delete",
        title: "Delete a role",
        description: "Deletes a role; whoever held it loses it.",
        method: Method::Delete,
        path: "/api/v1/people/roles/{id}",
        permission: Some(SETTINGS_CHANGE),
        input: || obj(json!({"id": uuid("The role's id")}), &["id"]),
        ..Op::write(Effect::Delete, "delete")
    },
    // --- Agents, the minimal list in People (the full set is agents.*) ----------------------
    Op {
        name: "people.agents.list",
        title: "List agents (short)",
        description: "Agents with their roles. agents.list has policy, status and last action.",
        path: "/api/v1/people/agents",
        ..PEOPLE_GET
    },
    Op {
        name: "people.agents.create",
        title: "Add an agent (no token)",
        description: "Adds an agent with roles but no token. agents.create also sets its policy and limits and returns a token.",
        path: "/api/v1/people/agents",
        permission: Some(AGENTS_CONNECT),
        input: || {
            obj(
                json!({"name": string("The agent's name"), "roles": role_grants()}),
                &["name"],
            )
        },
        ..Op::write(Effect::Admin, "create")
    },
];
