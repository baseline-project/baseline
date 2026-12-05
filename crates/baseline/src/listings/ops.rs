//! Listing operations (`super::api`), for agents. All need `structure.change`.
use crate::auth::permissions::STRUCTURE_CHANGE as STRUCTURE;
use crate::manifest::Method;
use crate::mcp::registry::{Effect, Op, array, integer, obj, object, string};
use serde_json::{Value, json};

fn definition() -> Value {
    json!({
        "label": string("The name, e.g. Latest news"),
        "machine_name": string("Lower case letters, digits and underscores (made from the label when left out)"),
        "content_type": string("Machine name of the content type to list; leave out for every type"),
        "filters": object(
            "{\"status\": \"published\" | \"any\", \"rules\": [{\"kind\": \"term\", \"term\": uuid}, \
             {\"kind\": \"author\", \"author\": uuid}, {\"kind\": \"published_after\", \"date\": \"YYYY-MM-DD\"}, \
             {\"kind\": \"published_before\", \"date\": \"YYYY-MM-DD\"}, \
             {\"kind\": \"date_field\", \"field\": \"<date field of the content type>\", \
             \"when\": \"today_or_later\" | \"before_today\"}, {\"kind\": \"related\"}]}. Every rule must \
             hold; a term rule includes the terms under it; a date_field rule needs content_type and \
             compares the field's day with today on the site's clock (upcoming meetings: \
             today_or_later); a related rule keeps items sharing a term with the page the listing is \
             on, never that page (related content: put the listing on a page or in the page frame)."
        ),
        "sort": string(
            "Order: newest, oldest, title, title_desc, updated, or f:<date field> (soonest first) \
             and f:<date field>:desc (latest first) for a date field of the content type",
        ),
        "per_page": integer("How many per page, 1 to 100"),
        "fields": array(
            "Fields to show, in order: title, published, summary, type, author, updated, or f:<field name>",
            json!({"type": "string"}),
        ),
    })
}

fn named(extra: Value, required: &[&str]) -> Value {
    let mut p = json!({"name": string("The listing's machine name, e.g. latest_news")});
    if let Value::Object(m) = extra {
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
        name: "listings.list",
        title: "List listings",
        description: "Every saved listing: what it shows, where it is used and how many items it holds now.",
        path: "/api/v1/listings",
        permission: Some(STRUCTURE),
        ..Op::GET
    },
    Op {
        name: "listings.create",
        title: "Create a listing",
        description: "Saves a listing definition. Show it on a page with a Listing section whose listing is the machine name.",
        path: "/api/v1/listings",
        permission: Some(STRUCTURE),
        input: || obj(definition(), &["label"]),
        ..Op::write(Effect::Admin, "create")
    },
    Op {
        name: "listings.preview",
        title: "Try a listing",
        description: "Runs a listing definition without saving it and returns the first page of results. A related-content listing runs as on `item` (a content item id; the query string), else the newest page with a term; `as_on` says which.",
        path: "/api/v1/listing-preview",
        permission: Some(STRUCTURE),
        input: || {
            let mut d = definition();
            d["item"] = string("For related content: the page (content item id) to run it as on");
            obj(d, &["label"])
        },
        query: &["item"],
        ..Op {
            method: Method::Post,
            ..Op::GET
        }
    },
    Op {
        name: "listings.get",
        title: "Get a listing",
        description: "One listing's definition.",
        path: "/api/v1/listings/{name}",
        permission: Some(STRUCTURE),
        input: || named(json!({}), &[]),
        ..Op::GET
    },
    Op {
        name: "listings.update",
        title: "Change a listing",
        description: "Replaces a listing's definition. Pages showing it are rebuilt.",
        method: Method::Put,
        path: "/api/v1/listings/{name}",
        permission: Some(STRUCTURE),
        input: || {
            let mut d = definition();
            d.as_object_mut().map(|m| m.remove("machine_name"));
            named(d, &["label"])
        },
        ..Op::write(Effect::Publish, "change")
    },
    Op {
        name: "listings.delete",
        title: "Delete a listing",
        description: "Deletes a listing. Listing sections that name it show nothing until changed.",
        method: Method::Delete,
        path: "/api/v1/listings/{name}",
        permission: Some(STRUCTURE),
        input: || named(json!({}), &[]),
        ..Op::write(Effect::Delete, "delete")
    },
    Op {
        name: "listings.read",
        title: "Read a listing",
        description: "Runs a saved listing: a page of items (title, path, status and the chosen fields), with the total. A related-content listing runs as on `item` (a content item id), else the newest page with a term; `as_on` says which.",
        path: "/api/v1/listings/{name}/results",
        permission: Some(STRUCTURE),
        input: || {
            named(
                json!({"page": integer("Page number, from 1"), "item": string("For related content: the page (content item id) to run it as on")}),
                &[],
            )
        },
        ..Op::GET
    },
];
