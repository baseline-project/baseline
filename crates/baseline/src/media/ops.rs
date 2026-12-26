//! Media operations for the MCP registry (`crate::mcp::registry`): each JSON API route in
//! `media::api`, described once. Each maps to one function in [`super::service`] with a typed
//! input; the handlers check the same permissions. Upload and changes are `Draft` (nothing a
//! visitor sees until content using the file is published); delete is `Delete`.

use crate::manifest::Method;
use crate::mcp::registry::{
    Effect, Op, array, boolean, integer, obj, object, one_of, string, uuid,
};
use serde_json::json;

fn id() -> serde_json::Value {
    uuid("The media item's id")
}

fn collection_id() -> serde_json::Value {
    uuid("The collection's id")
}

fn grants() -> serde_json::Value {
    array(
        "Who can add files besides site administrators, replacing the list: roles and people or agents. An empty list is administrators only. Needs settings.change.",
        json!({
            "type": "object",
            "properties": {
                "kind": {"type": "string", "enum": ["role", "principal"]},
                "id": {"type": "string", "format": "uuid", "description": "The role's id, or the person's or agent's id"},
            },
            "required": ["kind", "id"],
        }),
    )
}

fn media_ids() -> serde_json::Value {
    array(
        "Files (media item ids), at most 500",
        json!({"type": "string", "format": "uuid"}),
    )
}

pub const OPS: &[Op] = &[
    Op {
        name: "media.list",
        title: "List media",
        description: "Images, documents, video and audio in the library, newest first. Filter by kind, by use (used, unused, no_alt: images missing alt text), by collection and by words in the file name or alt text.",
        path: "/api/v1/media",
        permission: Some(super::MEDIA_VIEW),
        input: || {
            obj(
                json!({
                    "kind": one_of("Kind of file", &["image", "document", "video", "audio"]),
                    "use": one_of("Use filter", &["used", "unused", "no_alt"]),
                    "q": string("Words in the file name or alt text"),
                    "collection": uuid("Only files in this collection (media.collections.list)"),
                    "page": integer("Page, from 1"),
                    "per_page": integer("Files per page, 1 to 100 (default 18)"),
                }),
                &[],
            )
        },
        ..Op::GET
    },
    Op {
        name: "media.sizes",
        title: "Image sizes and crops",
        description: "The named image sizes and crops every image gets, the upload size limit and the accepted file types.",
        path: "/api/v1/media/sizes",
        permission: Some(super::MEDIA_VIEW),
        ..Op::GET
    },
    Op {
        name: "media.get",
        title: "Get a media item",
        description: "One file: name, title, kind, size, dimensions, alt text, caption, credit, focal point, crops, its URLs, ready derivatives, <picture> markup, every page that uses it and the collections it is in. For a file that is not an image, title is the words visitors read as the link to it.",
        path: "/api/v1/media/{id}",
        permission: Some(super::MEDIA_VIEW),
        input: || obj(json!({"id": id()}), &["id"]),
        ..Op::GET
    },
    Op {
        name: "media.usage",
        title: "Where a file is used",
        description: "The content items (with their sections and fields) that use a file. Check before replacing or deleting it.",
        path: "/api/v1/media/{id}/usage",
        permission: Some(super::MEDIA_VIEW),
        input: || obj(json!({"id": id()}), &["id"]),
        ..Op::GET
    },
    Op {
        name: "media.upload",
        title: "Upload a file",
        description: "Adds a file to the library: filename and data (base64). Images need alt_text describing them for someone who cannot see them, or decorative: true; filler such as \"image\" or the file name is refused. A file that is not an image gets a title, the words visitors read as the link to it: the one you send, else one worked out from the file name.",
        path: "/api/v1/media",
        permission: Some(super::MEDIA_UPLOAD),
        input: || {
            obj(
                json!({
                    "filename": string("The file's name, e.g. harbor-ferry-dock.jpg"),
                    "data": string("The file, base64"),
                    "alt_text": string("What the image shows, for people who cannot see it"),
                    "decorative": boolean("The image adds nothing to the text; no alt text"),
                    "caption": string("Caption"),
                    "credit": string("Credit, e.g. the photographer"),
                    "title": string("For a file that is not an image: the words visitors read as the link to it, at most 255 characters. Left out: worked out from the file name"),
                }),
                &["filename", "data"],
            )
        },
        ..Op::write(Effect::Draft, "create")
    },
    Op {
        name: "media.update",
        title: "Change a file's details",
        description: "Alt text, decorative, caption, credit, file name, focal point (focal_x, focal_y from 0 to 1) and crops ({style: {x, y, w, h}} as shares, or null to follow the focal point); and, for a file that is not an image, its title: the words visitors read as the link to it. Only what you send changes. Pages that show the file are drawn again.",
        method: Method::Patch,
        path: "/api/v1/media/{id}",
        permission: Some(super::MEDIA_EDIT),
        input: || {
            obj(
                json!({
                    "id": id(),
                    "alt_text": string("What the image shows"),
                    "decorative": boolean("No alt text needed"),
                    "caption": string("Caption"),
                    "credit": string("Credit"),
                    "filename": string("File name"),
                    "title": string("For a file that is not an image: the words visitors read as the link to it, at most 255 characters. Empty: the link reads as the name worked out from the file name"),
                    "focal_x": {"type": "number", "minimum": 0, "maximum": 1, "description": "Focal point across, 0 (left) to 1"},
                    "focal_y": {"type": "number", "minimum": 0, "maximum": 1, "description": "Focal point down, 0 (top) to 1"},
                    "crops": object("Crop rectangles by style name, as shares {x, y, w, h}; null follows the focal point"),
                }),
                &["id"],
            )
        },
        ..Op::write(Effect::Draft, "change")
    },
    Op {
        name: "media.replace",
        title: "Replace a file",
        description: "Swaps the file and keeps every use: the same id, so every page shows the new file. Must be the same kind. keep_alt (default true) keeps the alt text; otherwise send new alt_text. The title is kept.",
        method: Method::Put,
        path: "/api/v1/media/{id}/file",
        permission: Some(super::MEDIA_EDIT),
        input: || {
            obj(
                json!({
                    "id": id(),
                    "filename": string("The new file's name"),
                    "data": string("The new file, base64"),
                    "keep_alt": boolean("Keep the current alt text (default true)"),
                    "alt_text": string("New alt text, when not keeping the old"),
                }),
                &["id", "data"],
            )
        },
        ..Op::write(Effect::Draft, "change")
    },
    Op {
        name: "media.delete",
        title: "Delete a file",
        description: "Deletes a file for good. A file in use answers 409 in_use unless confirm is true; those pages lose it.",
        method: Method::Delete,
        path: "/api/v1/media/{id}",
        permission: Some(super::MEDIA_DELETE),
        input: || {
            obj(
                json!({"id": id(), "confirm": boolean("Delete even if pages use it")}),
                &["id"],
            )
        },
        ..Op::write(Effect::Delete, "delete")
    },
    Op {
        name: "media.derive",
        title: "Remake image sizes",
        description: "Queues the image's sizes and crops to be made again (after the sizes change). Until they are ready, pages use the original.",
        path: "/api/v1/media/{id}/derive",
        permission: Some(super::MEDIA_EDIT),
        input: || obj(json!({"id": id()}), &["id"]),
        ..Op::write(Effect::Draft, "change")
    },
    Op {
        name: "media.collections.list",
        title: "List media collections",
        description: "Collections group files by topic or department (Harbor, Town Hall). Each has its file count, who can add files (you_can_add says whether you can) and when it last changed.",
        path: "/api/v1/media/collections",
        permission: Some(super::MEDIA_VIEW),
        ..Op::GET
    },
    Op {
        name: "media.collections.get",
        title: "Get a media collection",
        description: "One collection: name, file count, who can add files and when it last changed. List its files with media.list and collection.",
        path: "/api/v1/media/collections/{id}",
        permission: Some(super::MEDIA_VIEW),
        input: || obj(json!({"id": collection_id()}), &["id"]),
        ..Op::GET
    },
    Op {
        name: "media.collections.create",
        title: "Make a media collection",
        description: "Makes an empty collection with a name (unique, at most 80 characters). Unless can_add is given, its maker can add files to it.",
        path: "/api/v1/media/collections",
        permission: Some(super::MEDIA_EDIT),
        input: || {
            obj(
                json!({"name": string("The collection's name, e.g. Harbor"), "can_add": grants()}),
                &["name"],
            )
        },
        ..Op::write(Effect::Draft, "create")
    },
    Op {
        name: "media.collections.update",
        title: "Rename a media collection",
        description: "Renames a collection, or changes who can add files to it (can_add, needs settings.change). Only what you send changes.",
        method: Method::Patch,
        path: "/api/v1/media/collections/{id}",
        permission: Some(super::MEDIA_EDIT),
        input: || {
            obj(
                json!({"id": collection_id(), "name": string("The new name"), "can_add": grants()}),
                &["id"],
            )
        },
        ..Op::write(Effect::Draft, "change")
    },
    Op {
        name: "media.collections.delete",
        title: "Delete a media collection",
        description: "Deletes a collection. Its files stay in the library and on every page that uses them.",
        method: Method::Delete,
        path: "/api/v1/media/collections/{id}",
        permission: Some(super::MEDIA_DELETE),
        input: || obj(json!({"id": collection_id()}), &["id"]),
        ..Op::write(Effect::Delete, "delete")
    },
    Op {
        name: "media.collections.add_items",
        title: "Add files to a collection",
        description: "Adds files to a collection; files already in it are skipped. Needs to be someone who can add to it (media.collections.get: you_can_add).",
        path: "/api/v1/media/collections/{id}/items",
        permission: Some(super::MEDIA_EDIT),
        input: || {
            obj(
                json!({"id": collection_id(), "media_ids": media_ids()}),
                &["id", "media_ids"],
            )
        },
        ..Op::write(Effect::Draft, "change")
    },
    Op {
        name: "media.collections.remove_items",
        title: "Take files out of a collection",
        description: "Takes files out of a collection. The files stay in the library and on every page that uses them.",
        path: "/api/v1/media/collections/{id}/items/remove",
        permission: Some(super::MEDIA_EDIT),
        input: || {
            obj(
                json!({"id": collection_id(), "media_ids": media_ids()}),
                &["id", "media_ids"],
            )
        },
        ..Op::write(Effect::Draft, "change")
    },
];
