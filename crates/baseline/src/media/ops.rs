//! Each media operation described once, for the MCP operation registry: a name, what it does,
//! the HTTP route that performs it (in the route manifest), the permission it needs, whether it
//! reads or writes, and a JSON Schema for its input. Each maps to one function in
//! [`super::service`] with a typed input.
//!
//! The registry (`crate::mcp::registry`, on its own branch) has the same fields; registering
//! these is `OPS.iter().map(|o| Op { name: o.name, … })` plus adding them to its sources.

use crate::manifest::Method;
use serde_json::{Value, json};

/// What a call does, in the registry's terms.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    Read,
    /// Changes what pages show (alt text, focal point, a new file).
    Publish,
    /// A new file that nothing uses yet.
    Draft,
    Delete,
}

#[derive(Clone, Copy)]
pub struct MediaOp {
    /// Also the MCP tool name.
    pub name: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub method: Method,
    /// The route, exactly as in the manifest.
    pub path: &'static str,
    pub permission: &'static str,
    pub effect: Effect,
    /// The arguments' JSON Schema (an object); path parameters are required properties.
    pub input: fn() -> Value,
    /// The service function that does it.
    pub function: &'static str,
}

fn obj(props: Value, required: &[&str]) -> Value {
    json!({"type": "object", "properties": props, "required": required, "additionalProperties": false})
}

fn id() -> Value {
    json!({"type": "string", "format": "uuid", "description": "The media item's id"})
}

pub const OPS: &[MediaOp] = &[
    MediaOp {
        name: "media.list",
        title: "List media",
        description: "Images, documents, video and audio in the library, newest first. Filter by kind, by use (used, unused, no_alt: images missing alt text) and by words in the file name or alt text.",
        method: Method::Get,
        path: "/api/v1/media",
        permission: super::MEDIA_VIEW,
        effect: Effect::Read,
        input: || {
            obj(
                json!({
                    "kind": {"type": "string", "enum": ["image", "document", "video", "audio"]},
                    "use": {"type": "string", "enum": ["used", "unused", "no_alt"]},
                    "q": {"type": "string", "description": "Words in the file name or alt text"},
                    "page": {"type": "integer", "minimum": 1},
                    "per_page": {"type": "integer", "minimum": 1, "maximum": 100},
                }),
                &[],
            )
        },
        function: "media::service::list",
    },
    MediaOp {
        name: "media.get",
        title: "Get a media item",
        description: "One file: name, kind, size, dimensions, alt text, caption, credit, focal point, crops, its URLs and ready derivatives, and every page that uses it.",
        method: Method::Get,
        path: "/api/v1/media/{id}",
        permission: super::MEDIA_VIEW,
        effect: Effect::Read,
        input: || obj(json!({"id": id()}), &["id"]),
        function: "media::service::get",
    },
    MediaOp {
        name: "media.usage",
        title: "Where a file is used",
        description: "The content items (and their sections and fields) that use a file. Check this before replacing or deleting it.",
        method: Method::Get,
        path: "/api/v1/media/{id}/usage",
        permission: super::MEDIA_VIEW,
        effect: Effect::Read,
        input: || obj(json!({"id": id()}), &["id"]),
        function: "media::service::usage",
    },
    MediaOp {
        name: "media.sizes",
        title: "Image sizes and crops",
        description: "The named image sizes and crops every image gets, the upload size limit and the accepted file types.",
        method: Method::Get,
        path: "/api/v1/media/sizes",
        permission: super::MEDIA_VIEW,
        effect: Effect::Read,
        input: || obj(json!({}), &[]),
        function: "media::service::sizes",
    },
    MediaOp {
        name: "media.upload",
        title: "Upload a file",
        description: "Adds a file to the library. Send filename and data (base64). Images need alt_text describing them for someone who cannot see them, or decorative: true; filler such as \"image\" or the file name is refused.",
        method: Method::Post,
        path: "/api/v1/media",
        permission: super::MEDIA_UPLOAD,
        effect: Effect::Draft,
        input: || {
            obj(
                json!({
                    "filename": {"type": "string"},
                    "data": {"type": "string", "contentEncoding": "base64"},
                    "alt_text": {"type": "string"},
                    "decorative": {"type": "boolean"},
                    "caption": {"type": "string"},
                    "credit": {"type": "string"},
                }),
                &["filename", "data"],
            )
        },
        function: "media::service::upload",
    },
    MediaOp {
        name: "media.update",
        title: "Change a file's details",
        description: "Alt text, decorative, caption, credit, file name, focal point (focal_x, focal_y from 0 to 1) and crops ({style: {x, y, w, h}} as shares, or null to follow the focal point). Only what you send changes.",
        method: Method::Patch,
        path: "/api/v1/media/{id}",
        permission: super::MEDIA_EDIT,
        effect: Effect::Publish,
        input: || {
            obj(
                json!({
                    "id": id(),
                    "alt_text": {"type": "string"},
                    "decorative": {"type": "boolean"},
                    "caption": {"type": "string"},
                    "credit": {"type": "string"},
                    "filename": {"type": "string"},
                    "focal_x": {"type": "number", "minimum": 0, "maximum": 1},
                    "focal_y": {"type": "number", "minimum": 0, "maximum": 1},
                    "crops": {"type": "object"},
                }),
                &["id"],
            )
        },
        function: "media::service::update",
    },
    MediaOp {
        name: "media.replace",
        title: "Replace a file",
        description: "Swaps the file and keeps every use: the same id, so every page shows the new file. Must be the same kind. keep_alt (default true) keeps the alt text; otherwise send new alt_text.",
        method: Method::Put,
        path: "/api/v1/media/{id}/file",
        permission: super::MEDIA_EDIT,
        effect: Effect::Publish,
        input: || {
            obj(
                json!({
                    "id": id(),
                    "filename": {"type": "string"},
                    "data": {"type": "string", "contentEncoding": "base64"},
                    "keep_alt": {"type": "boolean"},
                    "alt_text": {"type": "string"},
                }),
                &["id", "data"],
            )
        },
        function: "media::service::replace",
    },
    MediaOp {
        name: "media.delete",
        title: "Delete a file",
        description: "Deletes a file for good. A file in use answers 409 in_use unless confirm is true; those pages lose it.",
        method: Method::Delete,
        path: "/api/v1/media/{id}",
        permission: super::MEDIA_DELETE,
        effect: Effect::Delete,
        input: || {
            obj(
                json!({"id": id(), "confirm": {"type": "boolean"}}),
                &["id"],
            )
        },
        function: "media::service::delete",
    },
    MediaOp {
        name: "media.derive",
        title: "Remake image sizes",
        description: "Queues the image's sizes and crops to be made again (after the sizes change). They appear within a minute; until then pages use the original.",
        method: Method::Post,
        path: "/api/v1/media/{id}/derive",
        permission: super::MEDIA_EDIT,
        effect: Effect::Publish,
        input: || obj(json!({"id": id()}), &["id"]),
        function: "media::service::rederive",
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    /// Every operation is a registered route, and every media API route has an operation.
    #[test]
    fn ops_match_the_manifest() {
        let routes = crate::routes::manifest();
        for op in OPS {
            assert!(
                routes
                    .iter()
                    .any(|r| r.path == op.path && r.method == op.method),
                "{} names {:?} {} which is not registered",
                op.name,
                op.method,
                op.path
            );
            let input = (op.input)();
            for p in op.path.split('/').filter_map(|s| s.strip_prefix('{')?.strip_suffix('}')) {
                assert!(
                    input["required"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|r| r == p),
                    "{}: {p} must be required",
                    op.name
                );
            }
        }
        for r in routes.iter().filter(|r| r.path.starts_with("/api/v1/media")) {
            assert!(
                OPS.iter().any(|o| o.path == r.path && o.method == r.method),
                "{:?} {} has no operation",
                r.method,
                r.path
            );
        }
    }
}
