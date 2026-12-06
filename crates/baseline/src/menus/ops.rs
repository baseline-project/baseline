//! Menu operations (`super::api`), for agents. All need `structure.change`.
use crate::auth::permissions::STRUCTURE_CHANGE as STRUCTURE;
use crate::manifest::Method;
use crate::mcp::registry::{Effect, Op, array, obj, object, string, uuid};
use serde_json::{Value, json};

fn named(extra: Value, required: &[&str]) -> Value {
    let mut p = json!({"name": string("The menu's machine name, e.g. main")});
    if let Value::Object(m) = extra {
        for (k, v) in m {
            p[k] = v;
        }
    }
    let mut req = vec!["name"];
    req.extend_from_slice(required);
    obj(p, &req)
}

fn link_props() -> Value {
    json!({
        "label": string("The words visitors read"),
        "item_id": uuid("A page to link to (follows its address); or give url"),
        "url": string("An address: https://…, mailto:…, tel:… or /path; or give item_id"),
        "parent_id": uuid("A top-level link to put this under (menus go one level deep)"),
        "translations": object("Its title in the site's other languages, by code: {\"es\": \"Servicios\"}. Empty takes one out; languages left out keep theirs (languages.list has the codes)"),
    })
}

pub const OPS: &[Op] = &[
    Op {
        name: "menus.list",
        title: "List menus",
        description: "Every menu with its link count and where it appears on the site.",
        path: "/api/v1/menus",
        permission: Some(STRUCTURE),
        ..Op::GET
    },
    Op {
        name: "menus.create",
        title: "Create a menu",
        description: "Creates an empty menu. Place it on pages through the page frame (page_frames.update).",
        path: "/api/v1/menus",
        permission: Some(STRUCTURE),
        input: || {
            obj(
                json!({
                    "label": string("The name, e.g. Quick links"),
                    "machine_name": string("Lower case letters, digits and underscores"),
                    "description": string("Where it is meant to go"),
                }),
                &["label"],
            )
        },
        ..Op::write(Effect::Admin, "create")
    },
    Op {
        name: "menus.get",
        title: "Get a menu",
        description: "One menu with its links in tree order (label, href, item_id or url, depth, live).",
        path: "/api/v1/menus/{name}",
        permission: Some(STRUCTURE),
        input: || named(json!({}), &[]),
        ..Op::GET
    },
    Op {
        name: "menus.update",
        title: "Rename a menu",
        description: "Changes a menu's label (also the name screen readers hear) and description.",
        method: Method::Put,
        path: "/api/v1/menus/{name}",
        permission: Some(STRUCTURE),
        input: || {
            named(
                json!({"label": string("New label"), "description": string("New description")}),
                &["label"],
            )
        },
        ..Op::write(Effect::Publish, "change")
    },
    Op {
        name: "menus.delete",
        title: "Delete a menu",
        description: "Deletes a menu and its links, and takes it off every page frame.",
        method: Method::Delete,
        path: "/api/v1/menus/{name}",
        permission: Some(STRUCTURE),
        input: || named(json!({}), &[]),
        ..Op::write(Effect::Delete, "delete")
    },
    Op {
        name: "menus.links.add",
        title: "Add a link to a menu",
        description: "Adds a link to a page or an address at the end of the menu (or under parent_id). Visitors see it at once.",
        path: "/api/v1/menus/{name}/links",
        permission: Some(STRUCTURE),
        input: || named(link_props(), &["label"]),
        ..Op::write(Effect::Publish, "create")
    },
    Op {
        name: "menus.links.arrange",
        title: "Reorder and nest menu links",
        description: "Moves links: each placement gives a link's parent (null for top level) and its 1-based position among its new siblings.",
        method: Method::Put,
        path: "/api/v1/menus/{name}/link-order",
        permission: Some(STRUCTURE),
        input: || {
            named(
                json!({"placements": array(
                    "Where each moved link goes",
                    json!({"type": "object", "properties": {
                        "id": {"type": "string", "format": "uuid"},
                        "parent_id": {"type": ["string", "null"], "format": "uuid"},
                        "position": {"type": "integer", "minimum": 1}},
                        "required": ["id", "position"]}),
                )}),
                &["placements"],
            )
        },
        ..Op::write(Effect::Publish, "change")
    },
    Op {
        name: "menus.links.update",
        title: "Change a menu link",
        description: "Replaces a link's label, target (item_id or url) and parent.",
        method: Method::Put,
        path: "/api/v1/menu-links/{id}",
        permission: Some(STRUCTURE),
        input: || {
            let mut p = link_props();
            p["id"] = uuid("The link");
            obj(p, &["id", "label"])
        },
        ..Op::write(Effect::Publish, "change")
    },
    Op {
        name: "menus.links.delete",
        title: "Remove a menu link",
        description: "Removes a link and the links under it.",
        method: Method::Delete,
        path: "/api/v1/menu-links/{id}",
        permission: Some(STRUCTURE),
        input: || obj(json!({"id": uuid("The link")}), &["id"]),
        ..Op::write(Effect::Delete, "delete")
    },
    Op {
        name: "menus.page.get",
        title: "Where a page is in the menus",
        description: "A page's link in the menus (C10 \"Show in menu\"): place is the one page settings manages (menu, parent, label), all every link to the page. place is null when the page is in no menu.",
        path: "/api/v1/content/{id}/menu-link",
        permission: Some(STRUCTURE),
        input: || obj(json!({"id": uuid("The content item")}), &["id"]),
        ..Op::GET
    },
    Op {
        name: "menus.page.set",
        title: "Show a page in a menu",
        description: "Puts a page in a menu, at the top or under a top-level link (parent_id), with the words visitors read (label, the page title when empty). Moves and relabels the page's link if it has one. A draft page's link shows once the page is published.",
        method: Method::Put,
        path: "/api/v1/content/{id}/menu-link",
        permission: Some(STRUCTURE),
        input: || {
            obj(
                json!({
                    "id": uuid("The content item"),
                    "menu": string("The menu's machine name, e.g. main"),
                    "parent_id": uuid("A top-level link in that menu to put it under; leave out for the top"),
                    "label": string("The words visitors read; empty for the page's title"),
                }),
                &["id", "menu"],
            )
        },
        ..Op::write(Effect::Publish, "change")
    },
    Op {
        name: "menus.page.remove",
        title: "Take a page out of its menu",
        description: "Removes the page's menu link (the one menus.page.get calls place). Refused while other links sit under it.",
        method: Method::Delete,
        path: "/api/v1/content/{id}/menu-link",
        permission: Some(STRUCTURE),
        input: || obj(json!({"id": uuid("The content item")}), &["id"]),
        ..Op::write(Effect::Delete, "delete")
    },
];
