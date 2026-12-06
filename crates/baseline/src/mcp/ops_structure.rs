//! Structure operations (`admin::structure::api`, `admin::structure::workflow_api`): deleting
//! types, one field at a time, field impact and order, one redirect, and workflows. All need
//! `structure.change`, as the handlers check.
use super::registry::{Effect, Op, array, boolean, obj, object, one_of, string, uuid};
use crate::auth::permissions::STRUCTURE_CHANGE as STRUCTURE;
use crate::manifest::Method;
use serde_json::{Value, json};

fn field_def() -> Value {
    object(
        "The field: name, label, kind (text, formatted_text, number, list, link, media, …) and its \
         settings, required, help, default, cardinality. content.types.get shows examples.",
    )
}

const SHAPES: &[&str] = &["draft", "in_review", "scheduled", "published", "archived"];

fn workflow_body() -> Value {
    obj(
        json!({
            "id": uuid("The workflow"),
            "name": string("A new name"),
            "states": array(
                "Every state, left to right; replaces the list. Keep a state's id to keep it; one without an id is new. A state left out is removed and its items go to the first state of their shape.",
                obj(
                    json!({
                        "id": uuid("An existing state's id"),
                        "name": string("What people see, e.g. Legal review"),
                        "shape": one_of("Its status shape: decides whether visitors see it (published) and what moves it can make", SHAPES),
                    }),
                    &["name", "shape"],
                ),
            ),
            "transitions": array(
                "Every move; replaces the list. A move between two shapes is the action between them (In review to Published is publish); Archived to Published and similar are not moves. Two states of one shape can be joined, except Scheduled.",
                obj(
                    json!({
                        "name": string("e.g. Approve and publish; named after the action when left out"),
                        "from": string("The state it starts from: id, or name"),
                        "to": string("The state it goes to: id, or name"),
                        "roles": array("Role ids that may make it; leave out for anyone with the permission", json!({"type": "string", "format": "uuid"})),
                        "agents": boolean("Whether agents may make it (default true)"),
                    }),
                    &["from", "to"],
                ),
            ),
        }),
        &["id"],
    )
}

fn named(kind: &str, extra: Value, required: &[&str]) -> Value {
    let mut p = json!({"name": string(&format!("The {kind} type's machine name"))});
    if let Value::Object(m) = extra {
        for (k, v) in m {
            p[k] = v;
        }
    }
    let mut req = vec!["name"];
    req.extend_from_slice(required);
    obj(p, &req)
}

macro_rules! field_ops {
    ($kind:literal, $base:literal, $prefix:literal) => {
        [
            Op {
                name: concat!($prefix, ".delete"),
                title: concat!("Delete a ", $kind, " type"),
                description: concat!("Deletes a ", $kind, " type that nothing uses (409 in_use otherwise)."),
                method: Method::Delete,
                path: concat!($base, "/{name}"),
                permission: Some(STRUCTURE),
                input: || named($kind, json!({}), &[]),
                ..Op::write(Effect::Delete, "delete")
            },
            Op {
                name: concat!($prefix, ".fields.add"),
                title: "Add a field",
                description: concat!("Adds a field to a ", $kind, " type."),
                path: concat!($base, "/{name}/fields"),
                permission: Some(STRUCTURE),
                body: Some("definition"),
                input: || named($kind, json!({"definition": field_def()}), &["definition"]),
                ..Op::write(Effect::Admin, "create")
            },
            Op {
                name: concat!($prefix, ".fields.update"),
                title: "Change a field",
                description: "Replaces a field's settings. A new kind converts its values; if values would be lost it answers 409 confirm_needed until you send confirm: true (check fields.impact first).",
                method: Method::Put,
                path: concat!($base, "/{name}/fields/{field}"),
                permission: Some(STRUCTURE),
                query: &["confirm"],
                body: Some("definition"),
                input: || {
                    named(
                        $kind,
                        json!({
                            "field": string("The field's current name"),
                            "definition": field_def(),
                            "confirm": boolean("Accept losing values"),
                        }),
                        &["field", "definition"],
                    )
                },
                ..Op::write(Effect::Admin, "change")
            },
            Op {
                name: concat!($prefix, ".fields.delete"),
                title: "Delete a field",
                description: "Deletes a field and its values; send confirm: true when values would be lost.",
                method: Method::Delete,
                path: concat!($base, "/{name}/fields/{field}"),
                permission: Some(STRUCTURE),
                input: || {
                    named(
                        $kind,
                        json!({"field": string("The field's name"), "confirm": boolean("Accept losing values")}),
                        &["field"],
                    )
                },
                ..Op::write(Effect::Delete, "delete")
            },
            Op {
                name: concat!($prefix, ".fields.impact"),
                title: "What deleting a field would lose",
                description: "How many items and values deleting or re-kinding a field would affect.",
                path: concat!($base, "/{name}/fields/{field}/impact"),
                permission: Some(STRUCTURE),
                input: || named($kind, json!({"field": string("The field's name")}), &["field"]),
                ..Op::GET
            },
            Op {
                name: concat!($prefix, ".fields.reorder"),
                title: "Reorder fields",
                description: "Sets the field order: every field's name once.",
                method: Method::Put,
                path: concat!($base, "/{name}/field-order"),
                permission: Some(STRUCTURE),
                input: || {
                    named(
                        $kind,
                        json!({"names": array("Every field name, in the new order", json!({"type": "string"}))}),
                        &["names"],
                    )
                },
                ..Op::write(Effect::Admin, "change")
            },
        ]
    };
}

const CONTENT: [Op; 6] = field_ops!("content", "/api/v1/content-types", "content.types");
const SECTION: [Op; 6] = field_ops!("section", "/api/v1/section-types", "content.section_types");

pub const OPS: &[Op] = &[
    CONTENT[0],
    CONTENT[1],
    CONTENT[2],
    CONTENT[3],
    CONTENT[4],
    CONTENT[5],
    SECTION[0],
    SECTION[1],
    SECTION[2],
    SECTION[3],
    SECTION[4],
    SECTION[5],
    Op {
        name: "workflows.list",
        title: "List workflows",
        description: "Every workflow: its states (each with a status shape), the moves between them with who may make each, and the content types that use it.",
        path: "/api/v1/workflows",
        permission: Some(STRUCTURE),
        ..Op::GET
    },
    Op {
        name: "workflows.get",
        title: "Get a workflow",
        description: "One workflow's states, moves and content types.",
        path: "/api/v1/workflows/{id}",
        permission: Some(STRUCTURE),
        input: || obj(json!({"id": uuid("The workflow")}), &["id"]),
        ..Op::GET
    },
    Op {
        name: "workflows.create",
        title: "Create a workflow",
        description: "Makes a workflow, starting as a copy of copy_of (or of the built-in Standard workflow). Change it with workflows.update.",
        path: "/api/v1/workflows",
        permission: Some(STRUCTURE),
        input: || {
            obj(
                json!({"name": string("Its name, e.g. News desk"), "copy_of": uuid("A workflow to copy")}),
                &["name"],
            )
        },
        ..Op::write(Effect::Admin, "create")
    },
    Op {
        name: "workflows.update",
        title: "Change a workflow",
        description: "Renames a workflow and replaces its states and moves. Send only what changes; states and transitions are whole lists.",
        method: Method::Put,
        path: "/api/v1/workflows/{id}",
        permission: Some(STRUCTURE),
        input: workflow_body,
        ..Op::write(Effect::Admin, "change")
    },
    Op {
        name: "workflows.delete",
        title: "Delete a workflow",
        description: "Deletes a workflow no content type uses (409 in_use otherwise). The built-in one cannot be deleted.",
        method: Method::Delete,
        path: "/api/v1/workflows/{id}",
        permission: Some(STRUCTURE),
        input: || obj(json!({"id": uuid("The workflow")}), &["id"]),
        ..Op::write(Effect::Delete, "delete")
    },
    Op {
        name: "content.types.workflow.set",
        title: "Choose a content type's workflow",
        description: "Sets the workflow a content type's items move through. Items keep their status and go to the first state of its shape.",
        method: Method::Put,
        path: "/api/v1/content-types/{name}/workflow",
        permission: Some(STRUCTURE),
        input: || {
            obj(
                json!({"name": string("The content type's machine name"), "workflow": uuid("The workflow")}),
                &["name", "workflow"],
            )
        },
        ..Op::write(Effect::Admin, "change")
    },
    Op {
        name: "redirects.get",
        title: "Get a redirect",
        description: "One redirect, with its hits.",
        path: "/api/v1/redirects/{id}",
        permission: Some(STRUCTURE),
        input: || obj(json!({"id": uuid("The redirect's id")}), &["id"]),
        ..Op::GET
    },
    Op {
        name: "redirects.update",
        title: "Change a redirect",
        description: "Changes where a redirect goes from and to, and its status code.",
        method: Method::Put,
        path: "/api/v1/redirects/{id}",
        permission: Some(STRUCTURE),
        input: || {
            obj(
                json!({
                    "id": uuid("The redirect's id"),
                    "from_path": string("The old address"),
                    "to_path": string("Where to send visitors"),
                    "status_code": {"type": "integer", "description": "301 or 302"},
                }),
                &["id", "from_path", "to_path"],
            )
        },
        ..Op::write(Effect::Publish, "change")
    },
];
