//! Structure operations (`admin::structure::api`): deleting types, one field at a time, field
//! impact and order, one redirect. All need `structure.change`, as the handlers check.
use super::registry::{Effect, Op, array, boolean, obj, object, string, uuid};
use crate::auth::permissions::STRUCTURE_CHANGE as STRUCTURE;
use crate::manifest::Method;
use serde_json::{Value, json};

fn field_def() -> Value {
    object(
        "The field: name, label, kind (text, formatted_text, number, list, link, media, …) and its \
         settings, required, help, default, cardinality. content.types.get shows examples.",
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
