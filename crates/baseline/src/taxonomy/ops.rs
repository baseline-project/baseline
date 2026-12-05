//! Taxonomy operations (`super::api`), for agents. All need `structure.change`.
use crate::auth::permissions::STRUCTURE_CHANGE as STRUCTURE;
use crate::manifest::Method;
use crate::mcp::registry::{Effect, Op, array, obj, object, string, uuid};
use serde_json::json;

fn named(extra: serde_json::Value, required: &[&str]) -> serde_json::Value {
    let mut p = json!({"name": string("The taxonomy's machine name, e.g. topics")});
    if let serde_json::Value::Object(m) = extra {
        for (k, v) in m {
            p[k] = v;
        }
    }
    let mut req = vec!["name"];
    req.extend_from_slice(required);
    obj(p, &req)
}

pub const OPS: &[Op] = &[
    Op {
        name: "taxonomies.list",
        title: "List taxonomies",
        description: "Every taxonomy (vocabulary) with its term count and the content types that use it.",
        path: "/api/v1/vocabularies",
        permission: Some(STRUCTURE),
        ..Op::GET
    },
    Op {
        name: "taxonomies.create",
        title: "Create a taxonomy",
        description: "Creates a taxonomy. The machine name is made from the label when left out.",
        path: "/api/v1/vocabularies",
        permission: Some(STRUCTURE),
        input: || {
            obj(
                json!({
                    "label": string("The name people see, e.g. Topics"),
                    "machine_name": string("Lower case letters, digits and underscores"),
                    "description": string("What it is for"),
                }),
                &["label"],
            )
        },
        ..Op::write(Effect::Admin, "create")
    },
    Op {
        name: "taxonomies.get",
        title: "Get a taxonomy and its terms",
        description: "One taxonomy with its terms in tree order (id, parent_id, name, depth, items).",
        path: "/api/v1/vocabularies/{name}",
        permission: Some(STRUCTURE),
        input: || named(json!({}), &[]),
        ..Op::GET
    },
    Op {
        name: "taxonomies.update",
        title: "Rename a taxonomy",
        description: "Changes a taxonomy's label and description.",
        method: Method::Put,
        path: "/api/v1/vocabularies/{name}",
        permission: Some(STRUCTURE),
        input: || {
            named(
                json!({"label": string("New label"), "description": string("New description")}),
                &["label"],
            )
        },
        ..Op::write(Effect::Admin, "change")
    },
    Op {
        name: "taxonomies.delete",
        title: "Delete a taxonomy",
        description: "Deletes a taxonomy and all its terms. Content keeps the ids, which then show nothing.",
        method: Method::Delete,
        path: "/api/v1/vocabularies/{name}",
        permission: Some(STRUCTURE),
        input: || named(json!({}), &[]),
        ..Op::write(Effect::Delete, "delete")
    },
    Op {
        name: "taxonomies.terms.add",
        title: "Add a term",
        description: "Adds a term at the end of its siblings, at the top level or under parent_id.",
        path: "/api/v1/vocabularies/{name}/terms",
        permission: Some(STRUCTURE),
        body: Some("term"),
        input: || {
            named(
                json!({"term": object("{\"name\": \"Building\", \"parent_id\": \"<term uuid or null>\"}")}),
                &["term"],
            )
        },
        ..Op::write(Effect::Admin, "create")
    },
    Op {
        name: "taxonomies.terms.arrange",
        title: "Reorder and nest terms",
        description: "Moves terms: each placement gives a term's parent (null for top level) and its 1-based position among its new siblings. Terms left out keep their place.",
        method: Method::Put,
        path: "/api/v1/vocabularies/{name}/term-order",
        permission: Some(STRUCTURE),
        input: || {
            named(
                json!({"placements": array(
                    "Where each moved term goes",
                    json!({"type": "object", "properties": {
                        "id": {"type": "string", "format": "uuid"},
                        "parent_id": {"type": ["string", "null"], "format": "uuid"},
                        "position": {"type": "integer", "minimum": 1}},
                        "required": ["id", "position"]}),
                )}),
                &["placements"],
            )
        },
        ..Op::write(Effect::Admin, "change")
    },
    Op {
        name: "taxonomies.terms.update",
        title: "Rename or move a term",
        description: "Renames a term, and/or moves it to the end of another parent's terms (parent: \"\" for the top level).",
        method: Method::Put,
        path: "/api/v1/terms/{id}",
        permission: Some(STRUCTURE),
        input: || {
            obj(
                json!({
                    "id": uuid("The term"),
                    "name": string("New name"),
                    "parent": string("\"\" for the top level, or the new parent's id"),
                }),
                &["id"],
            )
        },
        ..Op::write(Effect::Admin, "change")
    },
    Op {
        name: "taxonomies.terms.delete",
        title: "Delete a term",
        description: "Deletes a term; the terms under it move up a level.",
        method: Method::Delete,
        path: "/api/v1/terms/{id}",
        permission: Some(STRUCTURE),
        input: || obj(json!({"id": uuid("The term")}), &["id"]),
        ..Op::write(Effect::Delete, "delete")
    },
];
