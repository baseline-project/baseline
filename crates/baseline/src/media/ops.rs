//! Media operations for the MCP registry (`crate::mcp::registry`): each JSON API route in
//! `media::api`, described once. Each maps to one function in [`super::service`] with a typed
//! input; the handlers check the same permissions. Upload and changes are `Draft` (nothing a
//! visitor sees until content using the file is published); delete is `Delete`.

use crate::manifest::Method;
use crate::mcp::registry::{Effect, Op, boolean, integer, obj, object, one_of, string, uuid};
use serde_json::json;

fn id() -> serde_json::Value {
    uuid("The media item's id")
}

pub const OPS: &[Op] = &[
    Op {
        name: "media.list",
        title: "List media",
        description: "Images, documents, video and audio in the library, newest first. Filter by kind, by use (used, unused, no_alt: images missing alt text) and by words in the file name or alt text.",
        path: "/api/v1/media",
        permission: Some(super::MEDIA_VIEW),
        input: || {
            obj(
                json!({
                    "kind": one_of("Kind of file", &["image", "document", "video", "audio"]),
                    "use": one_of("Use filter", &["used", "unused", "no_alt"]),
                    "q": string("Words in the file name or alt text"),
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
        description: "One file: name, kind, size, dimensions, alt text, caption, credit, focal point, crops, its URLs, ready derivatives, <picture> markup, and every page that uses it.",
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
        description: "Adds a file to the library: filename and data (base64). Images need alt_text describing them for someone who cannot see them, or decorative: true; filler such as \"image\" or the file name is refused.",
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
                }),
                &["filename", "data"],
            )
        },
        ..Op::write(Effect::Draft, "create")
    },
    Op {
        name: "media.update",
        title: "Change a file's details",
        description: "Alt text, decorative, caption, credit, file name, focal point (focal_x, focal_y from 0 to 1) and crops ({style: {x, y, w, h}} as shares, or null to follow the focal point). Only what you send changes.",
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
        description: "Swaps the file and keeps every use: the same id, so every page shows the new file. Must be the same kind. keep_alt (default true) keeps the alt text; otherwise send new alt_text.",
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
];
