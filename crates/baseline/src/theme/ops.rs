//! Page frame operations (`super::api`), for agents. All need `structure.change`.
use crate::auth::permissions::STRUCTURE_CHANGE as STRUCTURE;
use crate::manifest::Method;
use crate::mcp::registry::{Effect, Op, obj, object, string};
use serde_json::json;

pub const OPS: &[Op] = &[
    Op {
        name: "page_frames.list",
        title: "List page frames",
        description: "The page frames (templates) and the content types each is used by.",
        path: "/api/v1/page-frames",
        permission: Some(STRUCTURE),
        ..Op::GET
    },
    Op {
        name: "page_frames.get",
        title: "Get a page frame",
        description: "What sits in a frame's header, side and footer: blocks showing a menu, some text or a listing.",
        path: "/api/v1/page-frames/{name}",
        permission: Some(STRUCTURE),
        input: || {
            obj(
                json!({"name": string("The frame's machine name, e.g. default")}),
                &["name"],
            )
        },
        ..Op::GET
    },
    Op {
        name: "page_frames.update",
        title: "Change a page frame",
        description: "Replaces the blocks of the regions given. Every page drawn with the frame changes.",
        method: Method::Put,
        path: "/api/v1/page-frames/{name}",
        permission: Some(STRUCTURE),
        input: || {
            obj(
                json!({
                    "name": string("The frame's machine name, e.g. default"),
                    "regions": object(
                        "{\"header\" | \"side\" | \"footer\": [{\"kind\": \"menu\", \"menu\": \"main\"}, \
                         {\"kind\": \"text\", \"heading\": \"Contact\", \"body\": \"<p>…</p>\"}, \
                         {\"kind\": \"listing\", \"listing\": \"latest_news\", \"heading\": \"News\"}]}. \
                         Regions left out stay as they are."
                    ),
                }),
                &["name", "regions"],
            )
        },
        ..Op::write(Effect::Publish, "change")
    },
];
