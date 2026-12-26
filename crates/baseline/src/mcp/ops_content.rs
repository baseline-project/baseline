//! Content operations (`routes::content`), for the registry. See `crate::mcp::registry`.
//! Permissions are the ones the content service enforces (`content::actor`).
use super::registry::{Class, Effect, Op, array, integer, obj, object, one_of, string, uuid};
use crate::manifest::Method;
use serde_json::{Map, Value, json};

use crate::permissions::{
    CONTENT_DELETE as DELETE, CONTENT_EDIT as EDIT, CONTENT_PUBLISH as PUBLISH,
    CONTENT_VIEW as VIEW,
};

use crate::permissions::STRUCTURE_CHANGE as STRUCTURE;

const STATUSES: &[&str] = &["draft", "in_review", "scheduled", "published", "archived"];
const ACTIONS: &[&str] = &[
    "submit",
    "return",
    "schedule",
    "unschedule",
    "publish",
    "unpublish",
    "archive",
    "unarchive",
];

fn item_id() -> Value {
    uuid("The content item's id")
}

fn sections() -> Value {
    array(
        "Sections in order. Keep each existing section's id; leave id out for a new one.",
        json!({"type": "object", "properties": {
            "id": uuid("The section's id, from the latest revision"),
            "type": string("Section type machine name"),
            "values": object("Field values, by field name"),
        }, "required": ["type"]}),
    )
}

fn type_definition(kind: &str) -> Value {
    obj(
        json!({
            "machine_name": string(&format!("The {kind} type's machine name, e.g. `news`")),
            "label": string("Shown to editors"),
            "description": string("One line for editors"),
            "icon": string("A Lucide icon name, e.g. `file-text`"),
            "fields": array("Field definitions", json!({"type": "object"})),
        }),
        &["machine_name", "label", "fields"],
    )
}

/// Submitting, returning and unarchiving move work between people; the rest change what
/// visitors see. The permission is the one the content service checks for the action.
pub(crate) fn classify_transition(args: &Map<String, Value>) -> Class {
    use crate::content::workflow::Action;
    let action: Option<Action> = args
        .get("action")
        .and_then(|a| serde_json::from_value(a.clone()).ok());
    let Some(action) = action else {
        // A move to a named state: the content service checks the move's own permission and
        // the workflow's roles; until then it counts as changing what visitors see.
        if args.get("to").is_some_and(|t| t.is_string()) {
            return Class {
                effect: Effect::Publish,
                verb: "publish",
                permission: Some(EDIT),
            };
        }
        return Class {
            effect: Effect::Publish,
            verb: "publish",
            permission: Some(PUBLISH),
        };
    };
    let draftish = matches!(action, Action::Submit | Action::Return | Action::Unarchive);
    Class {
        effect: if draftish {
            Effect::Draft
        } else {
            Effect::Publish
        },
        verb: if draftish { "change" } else { action.as_str() },
        permission: Some(crate::content::actor::action_permission(action)),
    }
}

/// "Unpublish on" needs content.publish; the title for search and the image, content.edit.
/// On a live or scheduled page those two need content.publish as well, which depends on the
/// page, not the arguments: the gate asks `content::page::live_change_permission`, and the
/// service checks again.
fn classify_settings(args: &Map<String, Value>) -> Class {
    Class {
        effect: Effect::Publish,
        verb: "change",
        permission: Some(if args.contains_key("unpublish_at") {
            PUBLISH
        } else {
            EDIT
        }),
    }
}

const VIEW_GET: Op = Op {
    permission: Some(VIEW),
    ..Op::GET
};

pub const OPS: &[Op] = &[
    // --- Content types and section types (Structure) -------------------------------------
    Op {
        name: "content.types.list",
        title: "List content types",
        description: "Every content type with its label, icon and how many items use it.",
        path: "/api/v1/content-types",
        ..VIEW_GET
    },
    Op {
        name: "content.types.get",
        title: "Get a content type",
        description: "One content type: its fields, default sections and allowed section types. Read this before creating or saving items of the type.",
        path: "/api/v1/content-types/{name}",
        input: || {
            obj(
                json!({"name": string("Machine name, e.g. `page`")}),
                &["name"],
            )
        },
        ..VIEW_GET
    },
    Op {
        name: "content.types.create",
        title: "Create a content type",
        description: "Adds a content type.",
        path: "/api/v1/content-types",
        permission: Some(STRUCTURE),
        input: || type_definition("content"),
        ..Op::write(Effect::Admin, "create")
    },
    Op {
        name: "content.types.replace",
        title: "Change a content type",
        description: "Replaces a content type's definition. `name` and `machine_name` must match.",
        method: Method::Put,
        path: "/api/v1/content-types/{name}",
        permission: Some(STRUCTURE),
        input: || {
            let mut s = type_definition("content");
            s["properties"]["name"] = string("The machine name being changed");
            s["required"] = json!(["name", "machine_name", "label", "fields"]);
            s
        },
        ..Op::write(Effect::Admin, "change")
    },
    Op {
        name: "content.section_types.list",
        title: "List section types",
        description: "Every section type (Drupal's Paragraphs) with its fields.",
        path: "/api/v1/section-types",
        ..VIEW_GET
    },
    Op {
        name: "content.section_types.get",
        title: "Get a section type",
        description: "One section type and its fields.",
        path: "/api/v1/section-types/{name}",
        input: || {
            obj(
                json!({"name": string("Machine name, e.g. `text`")}),
                &["name"],
            )
        },
        ..VIEW_GET
    },
    Op {
        name: "content.section_types.create",
        title: "Create a section type",
        description: "Adds a section type.",
        path: "/api/v1/section-types",
        permission: Some(STRUCTURE),
        input: || type_definition("section"),
        ..Op::write(Effect::Admin, "create")
    },
    Op {
        name: "content.section_types.replace",
        title: "Change a section type",
        description: "Replaces a section type's definition. `name` and `machine_name` must match.",
        method: Method::Put,
        path: "/api/v1/section-types/{name}",
        permission: Some(STRUCTURE),
        input: || {
            let mut s = type_definition("section");
            s["properties"]["name"] = string("The machine name being changed");
            s["required"] = json!(["name", "machine_name", "label", "fields"]);
            s
        },
        ..Op::write(Effect::Admin, "change")
    },
    // --- Items ------------------------------------------------------------------------------
    Op {
        name: "content.list",
        title: "List content",
        description: "Content items, most recently changed first, 50 at a time. Filter by status, type or author; pass `next_cursor` back as `cursor` for the next page.",
        path: "/api/v1/content",
        input: || {
            obj(
                json!({
                    "status": one_of("Only items in this status", STATUSES),
                    "type": string("Only this content type (machine name)"),
                    "author": uuid("Only items created by this person or agent"),
                    "cursor": string("From the previous page's next_cursor"),
                    "limit": integer("1 to 200; default 50"),
                }),
                &[],
            )
        },
        ..VIEW_GET
    },
    Op {
        name: "content.counts",
        title: "Count content",
        description: "How many items are in each status, plus all and the trash.",
        path: "/api/v1/content/counts",
        ..VIEW_GET
    },
    Op {
        name: "content.get",
        title: "Get a content item",
        description: "One item with its latest revision in full (values and sections), what visitors see, and the workflow actions allowed now.",
        path: "/api/v1/content/{id}",
        input: || obj(json!({"id": item_id()}), &["id"]),
        ..VIEW_GET
    },
    Op {
        name: "content.create",
        title: "Create a content item",
        description: "Creates a draft item (revision 1). Visitors see nothing until it is published.",
        path: "/api/v1/content",
        permission: Some(EDIT),
        input: || {
            obj(
                json!({
                    "type": string("Content type machine name"),
                    "values": object("Field values, by field name; `title` is usually required"),
                    "sections": sections(),
                    "path": string("The address, e.g. `/news/holiday-hours`; leave out for the type's pattern"),
                    "message": string("A revision note"),
                }),
                &["type", "values"],
            )
        },
        ..Op::write(Effect::Draft, "create")
    },
    Op {
        name: "content.draft.save",
        title: "Save a draft",
        description: "Saves a new revision of an item. Visitors keep seeing the published revision until it is published. Send every section you want to keep. Agents that may only suggest get a suggestion per changed section instead.",
        method: Method::Put,
        path: "/api/v1/content/{id}/draft",
        permission: Some(EDIT),
        input: || {
            obj(
                json!({
                    "id": item_id(),
                    "values": object("Field values, by field name"),
                    "sections": sections(),
                    "message": string("A revision note: what changed and why"),
                    "base_revision_id": uuid("The revision you started from; the save is refused if someone saved since"),
                }),
                &["id", "values"],
            )
        },
        ..Op::write(Effect::Draft, "change")
    },
    Op {
        name: "content.revisions.list",
        title: "List revisions",
        description: "An item's revisions, newest first, with who made each and which is published.",
        path: "/api/v1/content/{id}/revisions",
        input: || obj(json!({"id": item_id()}), &["id"]),
        ..VIEW_GET
    },
    Op {
        name: "content.revisions.get",
        title: "Get a revision",
        description: "One revision of an item, by number.",
        path: "/api/v1/content/{id}/revisions/{n}",
        input: || {
            obj(
                json!({"id": item_id(), "n": string("Revision number")}),
                &["id", "n"],
            )
        },
        ..VIEW_GET
    },
    Op {
        name: "content.revisions.restore",
        title: "Restore a revision",
        description: "Copies an old revision as the newest draft revision.",
        path: "/api/v1/content/{id}/revisions/{n}/restore",
        permission: Some(EDIT),
        input: || {
            obj(
                json!({"id": item_id(), "n": string("Revision number")}),
                &["id", "n"],
            )
        },
        ..Op::write(Effect::Draft, "change")
    },
    Op {
        name: "content.compare",
        title: "Compare revisions",
        description: "A structured diff of two revisions, per field and section, with word-level changes in text. When `to` is the newest revision, `settings` has the page's address, title for search and sharing image (a media id) when it was last published and now; null when that is not known.",
        path: "/api/v1/content/{id}/compare",
        input: || {
            obj(
                json!({"id": item_id(), "from": integer("Older revision number"), "to": integer("Newer revision number")}),
                &["id", "from", "to"],
            )
        },
        ..VIEW_GET
    },
    Op {
        name: "content.transition",
        title: "Move through the workflow",
        description: "Moves an item through its content type's workflow: an action (submit for review, return, schedule with publish_at, publish, unpublish, archive, unarchive), or `to`, a state id from the item's `moves` in `content.get`. unpublish takes the live page off the site; a newer draft over it, or one in review or scheduled, stays as it is. The workflow decides which moves exist and which roles, and whether agents, may make them.",
        path: "/api/v1/content/{id}/transitions",
        permission: Some(PUBLISH),
        classify: Some(classify_transition),
        input: || {
            obj(
                json!({
                    "id": item_id(),
                    "action": one_of("The workflow action", ACTIONS),
                    "to": uuid("Or the state to move to (from the item's moves)"),
                    "publish_at": string("For schedule: when it goes live, RFC 3339"),
                    "message": string("A note for the audit log"),
                }),
                &["id"],
            )
        },
        ..Op::write(Effect::Publish, "publish")
    },
    Op {
        name: "content.path.set",
        title: "Change an address",
        description: "Changes an item's address. The old address redirects to the new one. Needs content.publish when the page is live or scheduled: it moves for visitors at once.",
        method: Method::Put,
        path: "/api/v1/content/{id}/path",
        permission: Some(EDIT),
        input: || {
            obj(
                json!({"id": item_id(), "path": string("The new address, e.g. `/services/permits`")}),
                &["id", "path"],
            )
        },
        ..Op::write(Effect::Publish, "change")
    },
    Op {
        name: "content.settings.set",
        title: "Change page settings",
        description: "Sets when a live page comes off the site (unpublish_at; a job takes it down then, null cancels), the title search engines show (search_title, at most 60 characters, empty for the page title) and the picture shown when it is shared (share_image, an image's media id, null for the site's default). Send only what changes. On a live or scheduled page, changing search_title or share_image needs content.publish: visitors see it at once.",
        method: Method::Patch,
        path: "/api/v1/content/{id}/settings",
        permission: Some(EDIT),
        classify: Some(classify_settings),
        input: || {
            obj(
                json!({
                    "id": item_id(),
                    "unpublish_at": string("When the page comes off the site, RFC 3339; null to cancel. Needs content.publish"),
                    "search_title": string("The page's <title> in search results, at most 60 characters; empty to use the page title. Needs content.publish on a live or scheduled page"),
                    "share_image": uuid("The image shown when the page is shared; null for the site's default. Needs content.publish on a live or scheduled page"),
                }),
                &["id"],
            )
        },
        ..Op::write(Effect::Publish, "change")
    },
    Op {
        name: "content.move",
        title: "Move pages",
        description: "Puts pages under another address, keeping the last part of each address (/news/permit-fees under /services becomes /services/permit-fees). Old addresses redirect to the new ones. Moving a live or scheduled page needs content.publish. Returns each page's move, with an error for any that could not move.",
        path: "/api/v1/content/move",
        permission: Some(EDIT),
        input: || {
            obj(
                json!({
                    "ids": array("The pages to move, 1 to 100", json!({"type": "string", "format": "uuid"})),
                    "parent": string("The address to put them under, e.g. /services; / for the top level"),
                }),
                &["ids", "parent"],
            )
        },
        ..Op::write(Effect::Publish, "change")
    },
    Op {
        name: "content.trash",
        title: "Move to the trash",
        description: "Takes an item off the site and puts it in the trash, where it can be restored. Needs content.publish when the item is live or scheduled: it leaves the site at once.",
        path: "/api/v1/content/{id}/trash",
        permission: Some(EDIT),
        input: || obj(json!({"id": item_id()}), &["id"]),
        ..Op::write(Effect::Delete, "delete")
    },
    Op {
        name: "content.untrash",
        title: "Restore from the trash",
        description: "Brings an item back from the trash as it was. Needs content.publish when it was live or scheduled: it is back on the site at once. One whose scheduled time passed in the trash comes back as a draft, with its schedule cleared.",
        path: "/api/v1/content/{id}/untrash",
        permission: Some(EDIT),
        input: || obj(json!({"id": item_id()}), &["id"]),
        ..Op::write(Effect::Publish, "restore")
    },
    Op {
        name: "content.delete",
        title: "Delete for good",
        description: "Deletes an item that is in the trash, with all its revisions. Cannot be undone.",
        method: Method::Delete,
        path: "/api/v1/content/{id}",
        permission: Some(DELETE),
        input: || obj(json!({"id": item_id()}), &["id"]),
        ..Op::write(Effect::Delete, "delete")
    },
    Op {
        name: "content.trash.list",
        title: "List the trash",
        description: "Items in the trash, most recently trashed first.",
        path: "/api/v1/trash",
        ..VIEW_GET
    },
    // --- Suggestions (C08) ------------------------------------------------------------------
    Op {
        name: "content.suggestions.list",
        title: "List suggestions",
        description: "Suggestions on an item, newest first.",
        path: "/api/v1/content/{id}/suggestions",
        input: || {
            obj(
                json!({"id": item_id(), "status": one_of("Only this status", &["pending", "accepted", "dismissed"])}),
                &["id"],
            )
        },
        ..VIEW_GET
    },
    Op {
        name: "content.suggestions.create",
        title: "Suggest a change",
        description: "Proposes new values for one section of the latest revision. A person accepts or dismisses it; it shows as a tracked change in the editor.",
        path: "/api/v1/content/{id}/suggestions",
        permission: Some(EDIT),
        input: || {
            obj(
                json!({
                    "id": item_id(),
                    "section_id": uuid("The section, from the latest revision"),
                    "values": object("The section's complete new values"),
                    "note": string("Why, in a sentence"),
                }),
                &["id", "section_id", "values"],
            )
        },
        ..Op::write(Effect::Suggest, "suggest")
    },
    Op {
        name: "content.suggestions.accept",
        title: "Accept a suggestion",
        description: "Saves a new revision with the suggested values. The suggester is credited.",
        path: "/api/v1/suggestions/{id}/accept",
        permission: Some(EDIT),
        input: || obj(json!({"id": uuid("The suggestion's id")}), &["id"]),
        ..Op::write(Effect::Draft, "change")
    },
    Op {
        name: "content.suggestions.dismiss",
        title: "Dismiss a suggestion",
        description: "Turns a suggestion down, with a reason.",
        path: "/api/v1/suggestions/{id}/dismiss",
        permission: Some(EDIT),
        input: || {
            obj(
                json!({"id": uuid("The suggestion's id"), "reason": string("Why")}),
                &["id", "reason"],
            )
        },
        ..Op::write(Effect::Draft, "change")
    },
    // --- Redirects (S14) --------------------------------------------------------------------
    Op {
        name: "redirects.list",
        title: "List redirects",
        description: "Redirects, newest first. Pass the last id as `after` for the next page.",
        path: "/api/v1/redirects",
        input: || {
            obj(
                json!({"after": uuid("Show redirects older than this one"), "limit": integer("1 to 200")}),
                &[],
            )
        },
        ..VIEW_GET
    },
    Op {
        name: "redirects.conflicts",
        title: "Find clashing addresses",
        description: "Addresses where a redirect and a page clash, or redirects chain.",
        path: "/api/v1/redirects/conflicts",
        ..VIEW_GET
    },
    Op {
        name: "redirects.create",
        title: "Add a redirect",
        description: "Sends visitors from an old address to a page on this site or a full https:// address. Changing a page's address makes its redirect by itself.",
        path: "/api/v1/redirects",
        permission: Some(STRUCTURE),
        input: || {
            obj(
                json!({
                    "from_path": string("The old address"),
                    "to_path": string("Where to send visitors"),
                    "status_code": integer("301 (default) or 302"),
                }),
                &["from_path", "to_path"],
            )
        },
        ..Op::write(Effect::Publish, "create")
    },
    Op {
        name: "redirects.delete",
        title: "Remove a redirect",
        description: "Removes a redirect.",
        method: Method::Delete,
        path: "/api/v1/redirects/{id}",
        permission: Some(STRUCTURE),
        input: || obj(json!({"id": uuid("The redirect's id")}), &["id"]),
        ..Op::write(Effect::Delete, "delete")
    },
];
