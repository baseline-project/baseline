//! The importer against a mock Drupal: an axum server answering realistic JSON:API documents
//! for two node types, two paragraph types, a vocabulary with a hierarchy, a menu, media and
//! files, users, aliases and redirects. Each test gets its own (`db::test_database`) database.

use super::*;
use crate::auth::crypto::SecretBox;
use crate::content::seed;
use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use uuid::Uuid;

const KEY: [u8; 32] = [7u8; 32];
/// `admin:secret`
const BASIC: &str = "Basic YWRtaW46c2VjcmV0";

fn id(n: u128) -> String {
    Uuid::from_u128(0x0d7a_0000_0000_4000_8000_0000_0000_0000 + n).to_string()
}

fn res(ty: &str, id: &str, attrs: Value, rels: Value) -> Value {
    json!({"type": ty, "id": id, "attributes": attrs, "relationships": rels})
}

fn one(ty: &str, id: &str) -> Value {
    json!({"data": {"type": ty, "id": id}})
}

fn many(list: &[(&str, &str)]) -> Value {
    json!({"data": list.iter().map(|(t, i)| json!({"type": t, "id": i})).collect::<Vec<_>>()})
}

fn png(r: u8, g: u8, b: u8) -> Vec<u8> {
    let img =
        image::RgbImage::from_fn(64, 48, |x, y| image::Rgb([r ^ (x as u8), g ^ (y as u8), b]));
    let mut buf = std::io::Cursor::new(Vec::new());
    img.write_to(&mut buf, image::ImageFormat::Png).unwrap();
    buf.into_inner()
}

/// The Drupal site's content.
struct Fx {
    /// Collection path → resources.
    collections: HashMap<String, Vec<Value>>,
    files: HashMap<String, Vec<u8>>,
}

struct MockState {
    fx: RwLock<Fx>,
    base: RwLock<String>,
    requests: AtomicUsize,
    authed: AtomicUsize,
}

struct Mock {
    base: String,
    state: Arc<MockState>,
}

impl Mock {
    fn requests(&self) -> usize {
        self.state.requests.load(Ordering::Relaxed)
    }
    fn edit(&self, path: &str, uuid: &str, f: impl FnOnce(&mut Value)) {
        let mut fx = self.state.fx.write().unwrap();
        let r = fx
            .collections
            .get_mut(path)
            .unwrap()
            .iter_mut()
            .find(|r| r["id"] == uuid)
            .unwrap();
        f(r);
    }
}

const CONFIG: &[&str] = &[
    "/jsonapi/field_config/field_config",
    "/jsonapi/field_storage_config/field_storage_config",
    "/jsonapi/node_type/node_type",
    "/jsonapi/paragraphs_type/paragraphs_type",
    "/jsonapi/taxonomy_vocabulary/taxonomy_vocabulary",
    "/jsonapi/media_type/media_type",
    "/jsonapi/menu/menu",
];

fn storage(et: &str, name: &str, ty: &str, card: i64, settings: Value) -> Value {
    res(
        "field_storage_config--field_storage_config",
        &format!("st-{et}-{name}"),
        json!({"entity_type": et, "field_name": name, "type": ty, "cardinality": card, "settings": settings}),
        json!({}),
    )
}

fn field(et: &str, bundle: &str, name: &str, label: &str, ty: &str, targets: &[&str]) -> Value {
    let tb: serde_json::Map<String, Value> =
        targets.iter().map(|t| (t.to_string(), json!(t))).collect();
    res(
        "field_config--field_config",
        &format!("fc-{et}-{bundle}-{name}"),
        json!({"entity_type": et, "bundle": bundle, "field_name": name, "label": label, "field_type": ty,
               "required": false, "settings": {"handler_settings": {"target_bundles": tb}}}),
        json!({}),
    )
}

fn fixture(extra_articles: usize) -> Fx {
    let mut c: HashMap<String, Vec<Value>> = HashMap::new();
    let mut files = HashMap::new();
    // Configuration.
    c.insert(
        CONFIG[1].into(),
        vec![
            storage("node", "body", "text_with_summary", 1, json!({})),
            storage("node", "field_sections", "entity_reference_revisions", -1, json!({"target_type": "paragraph"})),
            storage("node", "field_tags", "entity_reference", -1, json!({"target_type": "taxonomy_term"})),
            storage("node", "field_image", "image", 1, json!({"target_type": "file"})),
            storage("node", "field_related", "entity_reference", 1, json!({"target_type": "node"})),
            storage("node", "field_event_date", "datetime", 1, json!({"datetime_type": "date"})),
            storage("node", "field_fee", "decimal", 1, json!({"scale": 2})),
            storage("node", "field_location", "address", 1, json!({})),
            storage(
                "node",
                "field_category",
                "list_string",
                1,
                json!({"allowed_values": [{"value": "news", "label": "News"}, {"value": "notice", "label": "Notice"}]}),
            ),
            storage("node", "field_featured", "boolean", 1, json!({})),
            storage("node", "field_contact", "email", 1, json!({})),
            storage("node", "field_media", "entity_reference", 1, json!({"target_type": "media"})),
            storage("node", "field_more", "link", 1, json!({})),
            storage("paragraph", "field_text", "text_long", 1, json!({})),
            storage("paragraph", "field_heading", "string", 1, json!({})),
            storage("paragraph", "field_link", "link", 1, json!({})),
            storage("paragraph", "field_image", "image", 1, json!({"target_type": "file"})),
            storage("media", "field_media_image", "image", 1, json!({"target_type": "file"})),
            storage("media", "field_media_oembed_video", "string", 1, json!({})),
        ],
    );
    c.insert(
        CONFIG[0].into(),
        vec![
            field("node", "page", "body", "Body", "text_with_summary", &[]),
            field(
                "node",
                "page",
                "field_sections",
                "Sections",
                "entity_reference_revisions",
                &["text_block", "call_to_action"],
            ),
            field("node", "article", "body", "Body", "text_with_summary", &[]),
            field(
                "node",
                "article",
                "field_tags",
                "Tags",
                "entity_reference",
                &["tags"],
            ),
            field("node", "article", "field_image", "Image", "image", &[]),
            field(
                "node",
                "article",
                "field_related",
                "Related page",
                "entity_reference",
                &["page"],
            ),
            field(
                "node",
                "article",
                "field_event_date",
                "Event date",
                "datetime",
                &[],
            ),
            field("node", "article", "field_fee", "Fee", "decimal", &[]),
            field(
                "node",
                "article",
                "field_location",
                "Location",
                "address",
                &[],
            ),
            field(
                "node",
                "article",
                "field_category",
                "Category",
                "list_string",
                &[],
            ),
            field(
                "node",
                "article",
                "field_featured",
                "Featured",
                "boolean",
                &[],
            ),
            field("node", "article", "field_contact", "Contact", "email", &[]),
            field(
                "node",
                "article",
                "field_media",
                "Media",
                "entity_reference",
                &["image"],
            ),
            field("node", "article", "field_more", "Read more", "link", &[]),
            field(
                "paragraph",
                "text_block",
                "field_text",
                "Text",
                "text_long",
                &[],
            ),
            field(
                "paragraph",
                "call_to_action",
                "field_heading",
                "Heading",
                "string",
                &[],
            ),
            field(
                "paragraph",
                "call_to_action",
                "field_link",
                "Link",
                "link",
                &[],
            ),
            field(
                "paragraph",
                "call_to_action",
                "field_image",
                "Image",
                "image",
                &[],
            ),
            field("media", "image", "field_media_image", "Image", "image", &[]),
            field(
                "media",
                "remote_video",
                "field_media_oembed_video",
                "Video URL",
                "string",
                &[],
            ),
        ],
    );
    c.insert(
        CONFIG[2].into(),
        vec![
            res("node_type--node_type", "nt-page", json!({"drupal_internal__type": "page", "name": "Basic page", "description": "Static pages"}), json!({})),
            res("node_type--node_type", "nt-article", json!({"drupal_internal__type": "article", "name": "Article", "description": "News"}), json!({})),
        ],
    );
    c.insert(
        CONFIG[3].into(),
        vec![
            res(
                "paragraphs_type--paragraphs_type",
                "pt-1",
                json!({"drupal_internal__id": "text_block", "label": "Text block"}),
                json!({}),
            ),
            res(
                "paragraphs_type--paragraphs_type",
                "pt-2",
                json!({"drupal_internal__id": "call_to_action", "label": "Call to action"}),
                json!({}),
            ),
        ],
    );
    c.insert(
        CONFIG[4].into(),
        vec![res(
            "taxonomy_vocabulary--taxonomy_vocabulary",
            "v-1",
            json!({"drupal_internal__vid": "tags", "name": "Tags", "description": "Topics"}),
            json!({}),
        )],
    );
    c.insert(
        CONFIG[5].into(),
        vec![
            res(
                "media_type--media_type",
                "mt-1",
                json!({"drupal_internal__id": "image", "label": "Image"}),
                json!({}),
            ),
            res(
                "media_type--media_type",
                "mt-2",
                json!({"drupal_internal__id": "remote_video", "label": "Remote video"}),
                json!({}),
            ),
        ],
    );
    c.insert(
        CONFIG[6].into(),
        vec![res(
            "menu--menu",
            "menu-main",
            json!({"drupal_internal__id": "main", "label": "Main navigation"}),
            json!({}),
        )],
    );

    // Files.
    let file = |n: u128, name: &str, path: &str| {
        res(
            "file--file",
            &id(n),
            json!({"filename": name, "uri": {"value": format!("public://{path}"), "url": format!("/sites/default/files/{path}")}, "filemime": "image/png"}),
            json!({}),
        )
    };
    c.insert(
        "/jsonapi/file/file".into(),
        vec![
            file(401, "harbor.png", "harbor.png"),
            file(402, "IMG_0042.png", "IMG_0042.png"),
            file(403, "ferry.png", "ferry.png"),
            file(404, "dock.png", "inline/dock.png"),
            file(405, "cta.png", "cta.png"),
        ],
    );
    files.insert(
        "/sites/default/files/harbor.png".to_string(),
        png(10, 80, 160),
    );
    files.insert(
        "/sites/default/files/IMG_0042.png".to_string(),
        png(200, 30, 30),
    );
    files.insert(
        "/sites/default/files/ferry.png".to_string(),
        png(20, 200, 90),
    );
    files.insert(
        "/sites/default/files/inline/dock.png".to_string(),
        png(120, 120, 0),
    );
    files.insert("/sites/default/files/cta.png".to_string(), png(0, 0, 250));
    files.insert(
        "/sites/default/files/report.pdf".to_string(),
        b"%PDF-1.4\n1 0 obj << /Type /Catalog >> endobj\ntrailer << /Root 1 0 R >>\n%%EOF\n"
            .to_vec(),
    );

    // Users. Mail is only shown to a signed-in administrator (as in Drupal).
    c.insert(
        "/jsonapi/user/user".into(),
        vec![
            res("user--user", &id(500), json!({"drupal_internal__uid": 0, "name": "", "display_name": "Anonymous"}), json!({})),
            res("user--user", &id(501), json!({"drupal_internal__uid": 1, "name": "admin", "display_name": "Site Admin", "mail": "admin@harbor.example", "status": true}), json!({})),
            res("user--user", &id(502), json!({"drupal_internal__uid": 2, "name": "editor", "display_name": "Erin Editor", "mail": "erin@harbor.example", "status": true}), json!({})),
            res("user--user", &id(503), json!({"drupal_internal__uid": 3, "name": "ghost", "display_name": "Ghost", "status": false}), json!({})),
        ],
    );

    // Terms: Services > Permits > Parking; Events.
    let term = |n: u128, tid: i64, name: &str, weight: i64, parent: Option<u128>| {
        res(
            "taxonomy_term--tags",
            &id(n),
            json!({"drupal_internal__tid": tid, "name": name, "weight": weight, "path": {"alias": null}}),
            json!({"parent": {"data": [match parent { Some(p) => json!({"type": "taxonomy_term--tags", "id": id(p)}), None => json!({"type": "taxonomy_term--tags", "id": "virtual"}) }]}}),
        )
    };
    c.insert(
        "/jsonapi/taxonomy_term/tags".into(),
        // Children before parents, as a paged list can give them.
        vec![
            term(304, 4, "Parking", 0, Some(302)),
            term(302, 2, "Permits", 0, Some(301)),
            term(301, 1, "Services", 0, None),
            term(303, 3, "Events", 1, None),
        ],
    );

    // Media.
    c.insert(
        "/jsonapi/media/image".into(),
        vec![
            res(
                "media--image",
                &id(601),
                json!({"drupal_internal__mid": 1, "name": "Harbor"}),
                json!({"field_media_image": {"data": {"type": "file--file", "id": id(401), "meta": {"alt": "Harbor at dawn", "width": 64, "height": 48}}}}),
            ),
            res(
                "media--image",
                &id(602),
                json!({"drupal_internal__mid": 2, "name": "IMG_0042"}),
                json!({"field_media_image": {"data": {"type": "file--file", "id": id(402), "meta": {"alt": "IMG_0042.png"}}}}),
            ),
        ],
    );
    c.insert(
        "/jsonapi/media/remote_video".into(),
        vec![res("media--remote_video", &id(603), json!({"drupal_internal__mid": 3, "name": "Tour", "field_media_oembed_video": "https://www.youtube.com/watch?v=x"}), json!({}))],
    );

    // Paragraphs.
    c.insert(
        "/jsonapi/paragraph/text_block".into(),
        vec![res(
            "paragraph--text_block",
            &id(701),
            json!({"drupal_internal__id": 1, "parent_id": "1", "parent_type": "node", "parent_field_name": "field_sections",
                   "field_text": {"value": "<p>Our <span class=\"x\">office</span> is <b>open</b> weekdays. See <a href=\"/node/3\">the ferry news</a>.</p>", "format": "basic_html"}}),
            json!({}),
        )],
    );
    c.insert(
        "/jsonapi/paragraph/call_to_action".into(),
        vec![res(
            "paragraph--call_to_action",
            &id(702),
            json!({"drupal_internal__id": 2, "field_heading": "Apply for a permit", "field_link": {"uri": "internal:/node/3", "title": "Read the news"}}),
            json!({"field_image": {"data": {"type": "file--file", "id": id(405), "meta": {"alt": "A permit form"}}}}),
        )],
    );

    // Pages.
    let about_body = "<h1>Welcome</h1><p>We run the <a href=\"/node/2\">harbor office</a>.</p>\
        <p><img data-entity-type=\"file\" data-entity-uuid=\"FILE404\" src=\"/sites/default/files/inline/dock.png\" alt=\"The dock at low tide\"></p>\
        <table><tr><th>Day</th><td>Open</td></tr></table><iframe src=\"https://maps.example.com/embed\"></iframe>\
        <p>More <a href=\"https://port.example.org/\">elsewhere</a>.</p>"
        .replace("FILE404", &id(404));
    c.insert(
        "/jsonapi/node/page".into(),
        vec![
            res(
                "node--page",
                &id(101),
                json!({"drupal_internal__nid": 1, "title": "About us", "status": true, "created": "2020-01-02T03:04:05+00:00",
                       "changed": "2024-05-06T07:08:09+00:00", "path": {"alias": "/about-us", "pid": 1, "langcode": "en"},
                       "body": {"value": about_body, "format": "full_html", "summary": ""}}),
                json!({"uid": one("user--user", &id(501)), "revision_uid": one("user--user", &id(501)),
                       "field_sections": many(&[("paragraph--text_block", &id(701)), ("paragraph--call_to_action", &id(702))])}),
            ),
            res(
                "node--page",
                &id(102),
                json!({"drupal_internal__nid": 2, "title": "Contact", "status": false, "path": {"alias": "/Contact_Us"},
                       "created": "2019-06-01T10:00:00+00:00", "changed": "2023-11-20T10:00:00+00:00",
                       "body": {"value": "<p>Call us.</p>", "format": "basic_html"}}),
                json!({"uid": one("user--user", &id(502))}),
            ),
        ],
    );
    let article = |nid: i64, n: u128, title: &str, body: &str| {
        res(
            "node--article",
            &id(n),
            json!({"drupal_internal__nid": nid, "title": title, "status": true, "created": "2024-02-01T09:00:00+00:00",
                   "changed": "2024-02-02T09:00:00+00:00", "path": {"alias": format!("/news/{}", crate::content::path::slug(title))},
                   "body": {"value": body, "format": "basic_html", "summary": ""}}),
            json!({"uid": one("user--user", &id(502)), "field_tags": many(&[("taxonomy_term--tags", &id(303))])}),
        )
    };
    let mut articles = vec![res(
        "node--article",
        &id(103),
        json!({"drupal_internal__nid": 3, "title": "Ferry schedule changes", "status": true,
               "created": "2024-03-01T09:00:00+00:00", "changed": "2024-03-02T09:00:00+00:00",
               "path": {"alias": "/news/ferry-schedule"},
               "body": {"value": format!("<p>See <a href=\"/about-us\">about us</a>, the <a href=\"/sites/default/files/report.pdf\">report</a> \
                   and <a href=\"/taxonomy/term/2\">old topic</a>.</p><drupal-media data-entity-type=\"media\" data-entity-uuid=\"{}\" data-caption=\"The harbor\"></drupal-media>", id(601)),
                   "format": "full_html", "summary": ""},
               "field_event_date": "2026-03-01", "field_fee": "85.50", "field_category": "notice", "field_featured": true,
               "field_contact": "ferry@harbor.example", "field_location": {"country_code": "US", "locality": "Harbor"},
               "field_more": {"uri": "entity:node/1", "title": "About the harbor"}}),
        json!({"uid": one("user--user", &id(501)), "revision_uid": one("user--user", &id(502)),
               "field_tags": many(&[("taxonomy_term--tags", &id(302)), ("taxonomy_term--tags", &id(303))]),
               "field_image": {"data": {"type": "file--file", "id": id(403), "meta": {"alt": "Ferry at the dock"}}},
               "field_related": one("node--page", &id(101)),
               "field_media": one("media--image", &id(601))}),
    )];
    for i in 0..extra_articles {
        articles.push(article(
            1000 + i as i64,
            10_000 + i as u128,
            &format!("Notice {i}"),
            &format!(
                "<p>Notice number {i}. <a href=\"/node/1\">About us</a>.</p><table><tr><td>Fee</td><td>$5</td></tr></table>"
            ),
        ));
    }
    c.insert("/jsonapi/node/article".into(), articles);

    // Menu links: About; Ferry under About; Deep under Ferry; News (alias); Home; an outside link; a disabled one.
    let link = |n: u128,
                title: &str,
                uri: &str,
                weight: i64,
                parent: Option<u128>,
                enabled: bool| {
        res(
            "menu_link_content--menu_link_content",
            &id(n),
            json!({"title": title, "menu_name": "main", "link": {"uri": uri, "title": ""}, "weight": weight, "enabled": enabled,
                   "parent": parent.map(|p| format!("menu_link_content:{}", id(p)))}),
            json!({}),
        )
    };
    c.insert(
        "/jsonapi/menu_link_content/menu_link_content".into(),
        vec![
            link(801, "About", "entity:node/1", 0, None, true),
            link(802, "Ferry", "entity:node/3", 0, Some(801), true),
            link(803, "Deep", "internal:/node/2", 0, Some(802), true),
            link(804, "News", "internal:/news/ferry-schedule", 1, None, true),
            link(805, "Home", "route:<front>", -1, None, true),
            link(
                806,
                "Port authority",
                "https://port.example.org",
                5,
                None,
                true,
            ),
            link(807, "Old", "internal:/old", 6, None, false),
        ],
    );
    c.insert(
        "/jsonapi/redirect/redirect".into(),
        vec![
            res("redirect--redirect", &id(901), json!({"redirect_source": {"path": "old-about", "query": []}, "redirect_redirect": {"uri": "internal:/node/1"}, "status_code": 301}), json!({})),
            res("redirect--redirect", &id(902), json!({"redirect_source": {"path": "legacy/contact.html", "query": []}, "redirect_redirect": {"uri": "entity:node/2"}, "status_code": 302}), json!({})),
        ],
    );
    Fx {
        collections: c,
        files,
    }
}

fn all_resources(fx: &Fx) -> HashMap<String, Value> {
    fx.collections
        .values()
        .flatten()
        .map(|r| (r["id"].as_str().unwrap_or_default().to_string(), r.clone()))
        .collect()
}

/// Everything a resource points to that `?include=` brings: paragraphs (and theirs) and files.
fn gather(
    r: &Value,
    all: &HashMap<String, Value>,
    out: &mut Vec<Value>,
    seen: &mut std::collections::HashSet<String>,
) {
    let Some(rels) = r["relationships"].as_object() else {
        return;
    };
    for v in rels.values() {
        let data = match &v["data"] {
            Value::Array(a) => a.clone(),
            Value::Null => vec![],
            d => vec![d.clone()],
        };
        for d in data {
            let ty = d["type"].as_str().unwrap_or_default();
            if !(ty.starts_with("paragraph--") || ty == "file--file") {
                continue;
            }
            let i = d["id"].as_str().unwrap_or_default().to_string();
            if let Some(x) = all.get(&i)
                && seen.insert(i)
            {
                out.push(x.clone());
                gather(x, all, out, seen);
            }
        }
    }
}

async fn serve(State(st): State<Arc<MockState>>, req: Request) -> Response {
    st.requests.fetch_add(1, Ordering::Relaxed);
    let authed = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        == Some(BASIC);
    if authed {
        st.authed.fetch_add(1, Ordering::Relaxed);
    }
    let base = st.base.read().unwrap().clone();
    let path = req.uri().path().to_string();
    let q: HashMap<String, String> =
        url::form_urlencoded::parse(req.uri().query().unwrap_or("").as_bytes())
            .into_owned()
            .collect();
    let fx = st.fx.read().unwrap();
    if path == "/jsonapi" {
        let mut links = serde_json::Map::new();
        links.insert("self".into(), json!({"href": format!("{base}/jsonapi")}));
        for k in fx.collections.keys() {
            let parts: Vec<&str> = k.trim_start_matches("/jsonapi/").split('/').collect();
            links.insert(
                format!("{}--{}", parts[0], parts[1]),
                json!({"href": format!("{base}{k}")}),
            );
        }
        return (
            [(header::CONTENT_TYPE, "application/vnd.api+json")],
            json!({"data": [], "links": links}).to_string(),
        )
            .into_response();
    }
    if let Some(bytes) = fx.files.get(&path) {
        return bytes.clone().into_response();
    }
    let Some(list) = fx.collections.get(&path) else {
        return (StatusCode::NOT_FOUND, "{}").into_response();
    };
    if CONFIG.contains(&path.as_str()) && !authed {
        return (
            StatusCode::FORBIDDEN,
            json!({"errors": [{"status": "403"}]}).to_string(),
        )
            .into_response();
    }
    let offset: usize = q
        .get("page[offset]")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let limit: usize = q
        .get("page[limit]")
        .and_then(|v| v.parse().ok())
        .unwrap_or(50)
        .min(50);
    let mut items: Vec<Value> = list.iter().skip(offset).take(limit).cloned().collect();
    if !authed {
        for i in items.iter_mut() {
            if let Some(a) = i["attributes"].as_object_mut() {
                a.remove("mail");
            }
        }
    }
    let mut doc = json!({"data": items, "links": {"self": {"href": format!("{base}{path}")}}});
    if offset + limit < list.len() {
        let mut next = url::Url::parse(&format!("{base}{path}")).unwrap();
        {
            let mut qp = next.query_pairs_mut();
            for (k, v) in &q {
                if k != "page[offset]" && k != "page[limit]" {
                    qp.append_pair(k, v);
                }
            }
            qp.append_pair("page[offset]", &(offset + limit).to_string());
            qp.append_pair("page[limit]", &limit.to_string());
        }
        doc["links"]["next"] = json!({"href": next.to_string()});
    }
    if q.contains_key("include") {
        let all = all_resources(&fx);
        let mut inc = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for r in doc["data"].as_array().unwrap() {
            gather(r, &all, &mut inc, &mut seen);
        }
        doc["included"] = Value::Array(inc);
    }
    (
        [(header::CONTENT_TYPE, "application/vnd.api+json")],
        doc.to_string(),
    )
        .into_response()
}

async fn mock(extra_articles: usize) -> Mock {
    let state = Arc::new(MockState {
        fx: RwLock::new(fixture(extra_articles)),
        base: RwLock::new(String::new()),
        requests: AtomicUsize::new(0),
        authed: AtomicUsize::new(0),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    *state.base.write().unwrap() = base.clone();
    let app = Router::new().fallback(serve).with_state(state.clone());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    Mock { base, state }
}

fn admin() -> Actor {
    Actor::system(Uuid::now_v7())
}

async fn drain(db: &PgPool) {
    source::DELAY_MS.store(0, std::sync::atomic::Ordering::Relaxed);
    crate::jobs::drain(db, &handlers(crate::jobs::Handlers::new(), Some(KEY)))
        .await
        .unwrap();
}

async fn setup(db: &PgPool, extra: usize, signed_in: bool) -> (Mock, Actor) {
    seed::ensure_site(db).await.unwrap();
    let m = mock(extra).await;
    let a = admin();
    let input = SourceInput {
        url: format!("{}/jsonapi/", m.base),
        username: if signed_in {
            "admin".into()
        } else {
            String::new()
        },
        password: if signed_in {
            "secret".into()
        } else {
            String::new()
        },
        token: String::new(),
        // These tests import more than once with one sign-in.
        keep: signed_in,
    };
    let (src, run) = save_source(db, &a, Some(&SecretBox::new(&KEY)), input)
        .await
        .unwrap();
    assert_eq!(src.base_url, m.base);
    assert_eq!(run.mode, "plan");
    (m, a)
}

async fn problems_of(db: &PgPool, a: &Actor, run: Uuid) -> Vec<ProblemRow> {
    problems(db, a, run, None, 1, 1000).await.unwrap().0
}

async fn scalar_i64(db: &PgPool, sql: &str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(db).await.unwrap()
}

/// id, status, values, sections, author, credited, revisions.
type ItemRow = (Uuid, String, Value, Value, Uuid, Vec<Uuid>, i32);

async fn item(db: &PgPool, path: &str) -> ItemRow {
    sqlx::query_as(
        "SELECT i.id, i.status, r.field_values, r.sections, r.author_id, r.credited_ids, i.revision_count
           FROM content_item i JOIN content_revision r ON r.id = i.latest_revision_id WHERE i.path = $1",
    )
    .bind(path)
    .fetch_one(db)
    .await
    .unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn counts(run: &RunView) -> std::collections::BTreeMap<String, run::Counter> {
    serde_json::from_value(run.counts.clone()).unwrap()
}

#[tokio::test]
async fn plan_then_import_then_import_again() {
    let db = crate::db::test_database().await;
    let (m, a) = setup(&db, 0, true).await;
    drain(&db).await;

    // ---- The plan: what will be made, what cannot come, and nothing written. ----
    let st = status(&db, &a).await.unwrap();
    let plan = st.run.clone().unwrap();
    assert_eq!(plan.status, "done", "{}", plan.error);
    let mapping = plan.mapping().unwrap();
    assert!(mapping.config_readable);
    let article = mapping.node_type("article").unwrap();
    assert_eq!(article.label, "Article");
    assert!(!article.exists);
    let page = mapping.node_type("page").unwrap();
    assert!(page.exists, "Drupal's page joins Baseline's page");
    assert!(article.fields.iter().any(|f| f.target == "tags"));
    assert_eq!(
        mapping.section_type("text_block").unwrap().target,
        "text_block"
    );
    let c = counts(&plan);
    assert_eq!(c["nodes:article"].read, 1);
    assert_eq!(c["nodes:page"].read, 2);
    assert_eq!(c["terms:tags"].read, 4);
    assert_eq!(c["media:image"].read, 2);
    assert_eq!(c["people"].created, 2, "{c:?}");
    assert_eq!(c["menus"].read, 6);
    assert_eq!(c["redirects"].read, 2);
    let probs = problems_of(&db, &a, plan.id).await;
    let unmappable: Vec<&ProblemRow> = probs
        .iter()
        .filter(|p| p.severity == "unmappable")
        .collect();
    assert!(
        unmappable
            .iter()
            .any(|p| p.subject.starts_with("Location field on Article")
                && p.message.contains("postal address")),
        "{unmappable:?}"
    );
    assert!(
        unmappable
            .iter()
            .any(|p| p.kind == "media_type" && p.message == "“Tour” (YouTube) will be left out."),
        "{unmappable:?}"
    );
    assert!(
        probs
            .iter()
            .any(|p| p.message.contains("table becomes paragraphs")),
        "{probs:?}"
    );
    assert!(
        probs.iter().any(|p| p.message.contains("maps.example.com")),
        "{probs:?}"
    );
    assert!(
        probs.iter().any(|p| p.severity == "unmappable"
            && p.kind == "menu_off"
            && p.message.starts_with("“Old” is turned off")),
        "{probs:?}"
    );
    assert_eq!(
        scalar_i64(&db, "SELECT count(*) FROM content_item").await,
        0
    );
    assert_eq!(
        scalar_i64(
            &db,
            "SELECT count(*) FROM content_type WHERE machine_name = 'article'"
        )
        .await,
        0
    );

    // ---- The import. ----
    let run = start(&db, &a, "import").await.unwrap();
    assert!(run.total > 0, "the plan's counts give the import a total");
    drain(&db).await;
    let st = status(&db, &a).await.unwrap();
    let done = st.run.clone().unwrap();
    assert_eq!(done.status, "done", "{}", done.error);
    assert_eq!(done.mode, "import");
    let c = counts(&done);
    assert_eq!(c["nodes:article"].created, 1, "{c:?}");
    assert_eq!(c["nodes:page"].created, 2, "{c:?}");
    let probs = problems_of(&db, &a, done.id).await;
    assert!(!probs.iter().any(|p| p.severity == "error"), "{probs:?}");

    // Structure.
    let ct = crate::content::types::content_type(&mut db.acquire().await.unwrap(), "article")
        .await
        .unwrap()
        .unwrap();
    let names: Vec<&str> = ct.fields.iter().map(|f| f.name.as_str()).collect();
    for f in [
        "title",
        "tags",
        "image",
        "related",
        "event_date",
        "fee",
        "category",
        "featured",
        "contact",
        "media",
        "more",
    ] {
        assert!(names.contains(&f), "{f} in {names:?}");
    }
    assert!(!names.contains(&"location"));
    let page_ct = crate::content::types::content_type(&mut db.acquire().await.unwrap(), "page")
        .await
        .unwrap()
        .unwrap();
    assert!(
        page_ct
            .allowed_section_types
            .contains(&"text_block".to_string())
    );
    assert!(
        page_ct
            .allowed_section_types
            .contains(&"call_to_action".to_string())
    );

    // Terms keep their tree.
    let tree: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT t.name, p.name FROM term t LEFT JOIN term p ON p.id = t.parent_id
           JOIN vocabulary v ON v.id = t.vocabulary_id WHERE v.machine_name = 'tags' ORDER BY t.name",
    )
    .fetch_all(&db)
    .await
    .unwrap();
    assert_eq!(
        tree,
        vec![
            ("Events".into(), None),
            ("Parking".into(), Some("Permits".into())),
            ("Permits".into(), Some("Services".into())),
            ("Services".into(), None)
        ]
    );

    // People: invited, nobody without an email, nobody anonymous.
    let people: Vec<(String, String)> = sqlx::query_as(
        "SELECT email, status FROM person WHERE email LIKE '%harbor.example' ORDER BY email",
    )
    .fetch_all(&db)
    .await
    .unwrap();
    assert_eq!(
        people,
        vec![
            ("admin@harbor.example".into(), "invited".into()),
            ("erin@harbor.example".into(), "invited".into())
        ]
    );
    let erin: Uuid =
        sqlx::query_scalar("SELECT id FROM person WHERE email = 'erin@harbor.example'")
            .fetch_one(&db)
            .await
            .unwrap();

    // Media, with alt text; a file name as alt text is refused and noted.
    let alts: Vec<(String, String)> =
        sqlx::query_as("SELECT filename, alt_text FROM media ORDER BY filename")
            .fetch_all(&db)
            .await
            .unwrap();
    assert!(
        alts.contains(&("harbor.png".into(), "Harbor at dawn".into())),
        "{alts:?}"
    );
    assert!(
        alts.contains(&("IMG_0042.png".into(), String::new())),
        "{alts:?}"
    );
    assert!(
        alts.contains(&("dock.png".into(), "The dock at low tide".into())),
        "{alts:?}"
    );
    assert!(alts.iter().any(|(f, _)| f == "report.pdf"), "{alts:?}");
    assert!(
        probs
            .iter()
            .any(|p| p.subject == "IMG_0042.png" && p.message.contains("was not used")),
        "{probs:?}"
    );

    // The about page: published, its alias, sanitised body split at the inline image, then the
    // paragraphs as sections; the Drupal author credited, the importer too.
    let (about_id, status_, _values, sections, author, credited, _) = item(&db, "/about-us").await;
    assert_eq!(status_, "published");
    let admin_person: Uuid =
        sqlx::query_scalar("SELECT id FROM person WHERE email = 'admin@harbor.example'")
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(author, admin_person);
    assert_eq!(credited, vec![AGENT_ID]);
    let secs = sections.as_array().unwrap();
    let kinds: Vec<&str> = secs.iter().map(|s| s["type"].as_str().unwrap()).collect();
    assert_eq!(
        kinds,
        ["text", "image", "text", "text_block", "call_to_action"],
        "{sections}"
    );
    let first = secs[0]["values"]["body"].as_str().unwrap();
    assert_eq!(
        first,
        "<h2>Welcome</h2><p>We run the <a href=\"/contact-us\">harbor office</a>.</p>"
    );
    let second = secs[2]["values"]["body"].as_str().unwrap();
    assert!(
        second.contains("<p><strong>Day</strong> · Open</p>"),
        "{second}"
    );
    assert!(
        second.contains("<a href=\"https://port.example.org/\">elsewhere</a>"),
        "{second}"
    );
    assert!(!second.contains("iframe"));
    assert!(secs[1]["values"]["image"].as_str().is_some());
    assert_eq!(
        secs[3]["id"],
        json!(id(701)),
        "paragraph uuids are section ids"
    );
    assert_eq!(
        secs[3]["values"]["text"],
        json!(
            "<p>Our office is <strong>open</strong> weekdays. See <a href=\"/news/ferry-schedule\">the ferry news</a>.</p>"
        )
    );
    assert_eq!(
        secs[4]["values"]["link"],
        json!({"url": "/news/ferry-schedule", "title": "Read the news"})
    );
    assert!(secs[4]["values"]["image"].as_str().is_some());

    // Unpublished in Drupal → a draft; the alias normalised, and the old one redirects.
    let (_, contact_status, ..) = item(&db, "/contact-us").await;
    assert_eq!(contact_status, "draft");

    // The article: every kind of field.
    let (art_id, _, v, art_sections, art_author, _, _) = item(&db, "/news/ferry-schedule").await;
    assert_eq!(art_author, erin, "revision author from revision_uid");
    assert_eq!(v["title"], "Ferry schedule changes");
    assert_eq!(v["tags"].as_array().unwrap().len(), 2);
    assert_eq!(v["related"], json!(about_id.to_string()));
    assert_eq!(v["event_date"], "2026-03-01");
    assert_eq!(v["fee"], json!(85.5));
    assert_eq!(v["category"], "notice");
    assert_eq!(v["featured"], json!(true));
    assert_eq!(v["contact"], "ferry@harbor.example");
    assert_eq!(
        v["more"],
        json!({"url": "/about-us", "title": "About the harbor"})
    );
    assert!(v["image"].as_str().is_some() && v["media"].as_str().is_some());
    let body = art_sections[0]["values"]["body"].as_str().unwrap();
    assert!(
        body.contains("<a href=\"/about-us\">about us</a>"),
        "{body}"
    );
    assert!(
        body.contains("<a href=\"/media/o/"),
        "the PDF link goes to its media file: {body}"
    );
    assert!(
        body.contains("<a href=\"/taxonomy/term/2\">old topic</a>"),
        "{body}"
    );
    assert_eq!(art_sections[1]["type"], "image");
    assert_eq!(art_sections[1]["values"]["caption"], "The harbor");
    assert!(
        probs
            .iter()
            .any(|p| p.message.contains("the Permits term page")),
        "unresolved links are noted"
    );
    // Every value passed the same validation an editor's would.
    for s in art_sections.as_array().unwrap() {
        if let Some(b) = s["values"]["body"].as_str() {
            assert!(crate::content::html::check(b).is_ok(), "{b}");
        }
    }

    // Menus: page links follow pages; too-deep links move up; disabled ones stay behind.
    type LinkRow = (String, Option<String>, Option<Uuid>, Option<String>);
    let links: Vec<LinkRow> = sqlx::query_as(
        "SELECT l.label, p.label, l.item_id, l.url FROM menu_link l LEFT JOIN menu_link p ON p.id = l.parent_id
           JOIN menu m ON m.id = l.menu_id WHERE m.machine_name = 'main' ORDER BY l.label",
    )
    .fetch_all(&db)
    .await
    .unwrap();
    let get = |l: &str| {
        links
            .iter()
            .find(|x| x.0 == l)
            .cloned()
            .unwrap_or_else(|| panic!("{l} in {links:?}"))
    };
    assert_eq!(get("About").2, Some(about_id));
    assert_eq!(get("Ferry").1.as_deref(), Some("About"));
    assert_eq!(get("Ferry").2, Some(art_id));
    assert_eq!(
        get("Deep").1.as_deref(),
        Some("About"),
        "flattened to two levels"
    );
    assert_eq!(get("News").2, Some(art_id));
    assert_eq!(get("Home").3.as_deref(), Some("/"));
    assert_eq!(
        get("Port authority").3.as_deref(),
        Some("https://port.example.org/")
    );
    assert!(!links.iter().any(|l| l.0 == "Old"));

    // Redirects: from the redirect module, and for the alias that had to change.
    let redirects: Vec<(String, String, i16)> =
        sqlx::query_as("SELECT from_path, to_path, status_code FROM redirect ORDER BY from_path")
            .fetch_all(&db)
            .await
            .unwrap();
    assert!(
        redirects.contains(&("/old-about".into(), "/about-us".into(), 301)),
        "{redirects:?}"
    );
    assert!(
        redirects.contains(&("/legacy/contact.html".into(), "/contact-us".into(), 302)),
        "{redirects:?}"
    );
    assert!(
        redirects.contains(&("/contact_us".into(), "/contact-us".into(), 301)),
        "{redirects:?}"
    );

    // The audit log credits the importer.
    let by_agent = scalar_i64(
        &db,
        &format!("SELECT count(*) FROM audit_event WHERE actor_id = '{AGENT_ID}'"),
    )
    .await;
    assert!(by_agent > 20, "{by_agent}");
    let calls = scalar_i64(
        &db,
        &format!(
            "SELECT count(*) FROM agent_call WHERE agent_id = '{AGENT_ID}' AND tool = 'import.run'"
        ),
    )
    .await;
    assert_eq!(calls, 1);

    // ---- Import again: nothing changes, nothing is copied. ----
    let items_before = scalar_i64(&db, "SELECT count(*) FROM content_item").await;
    let media_before = scalar_i64(&db, "SELECT count(*) FROM media").await;
    let revs_before = scalar_i64(&db, "SELECT count(*) FROM content_revision").await;
    start(&db, &a, "import").await.unwrap();
    drain(&db).await;
    let again = status(&db, &a).await.unwrap().run.unwrap();
    assert_eq!(again.status, "done", "{}", again.error);
    let c = counts(&again);
    assert_eq!(c["nodes:article"].unchanged, 1, "{c:?}");
    assert_eq!(c["nodes:page"].unchanged, 2, "{c:?}");
    assert_eq!(c["terms:tags"].unchanged, 4, "{c:?}");
    assert_eq!(c["menus"].unchanged, 6, "{c:?}");
    assert_eq!(
        scalar_i64(&db, "SELECT count(*) FROM content_item").await,
        items_before
    );
    assert_eq!(
        scalar_i64(&db, "SELECT count(*) FROM media").await,
        media_before
    );
    assert_eq!(
        scalar_i64(&db, "SELECT count(*) FROM content_revision").await,
        revs_before
    );
    assert_eq!(scalar_i64(&db, "SELECT count(*) FROM term").await, 4);

    // ---- A change in Drupal: a new revision here, same page. ----
    m.edit("/jsonapi/node/article", &id(103), |r| {
        r["attributes"]["title"] = json!("Ferry schedule changes, again");
    });
    m.edit("/jsonapi/taxonomy_term/tags", &id(303), |r| {
        r["attributes"]["name"] = json!("Events and festivals");
    });
    start(&db, &a, "import").await.unwrap();
    drain(&db).await;
    let changed = status(&db, &a).await.unwrap().run.unwrap();
    let c = counts(&changed);
    assert_eq!(c["nodes:article"].updated, 1, "{c:?}");
    assert_eq!(c["terms:tags"].updated, 1, "{c:?}");
    let (same_id, _, v, _, _, _, revisions) = item(&db, "/news/ferry-schedule").await;
    assert_eq!(same_id, art_id);
    assert_eq!(v["title"], "Ferry schedule changes, again");
    assert_eq!(revisions, 2);
    assert_eq!(
        scalar_i64(&db, "SELECT count(*) FROM content_item").await,
        items_before
    );
    assert_eq!(
        scalar_i64(
            &db,
            "SELECT count(*) FROM term WHERE name = 'Events and festivals'"
        )
        .await,
        1
    );
    assert!(
        m.state.authed.load(Ordering::Relaxed) > 0,
        "credentials were sent"
    );
}

#[tokio::test]
async fn anonymous_plan_works_fields_out_from_content() {
    let db = crate::db::test_database().await;
    let (_m, a) = setup(&db, 0, false).await;
    drain(&db).await;
    let st = status(&db, &a).await.unwrap();
    let plan = st.run.unwrap();
    assert_eq!(plan.status, "done", "{}", plan.error);
    let mapping = plan.mapping().unwrap();
    assert!(!mapping.config_readable);
    let article = mapping.node_type("article").unwrap();
    let kinds: HashMap<&str, &schema::Conv> = article
        .fields
        .iter()
        .map(|f| (f.source.as_str(), &f.conv))
        .collect();
    assert_eq!(kinds["field_tags"], &schema::Conv::Term);
    assert_eq!(kinds["field_image"], &schema::Conv::File);
    assert_eq!(kinds["field_related"], &schema::Conv::Content);
    assert_eq!(kinds["body"], &schema::Conv::Body);
    let probs = problems_of(&db, &a, plan.id).await;
    assert!(
        probs.iter().any(|p| p.subject == "Field settings"),
        "{probs:?}"
    );
    assert!(
        probs
            .iter()
            .any(|p| p.subject == "People" && p.message.contains("no email address")),
        "{probs:?}"
    );
    let src: (String, Option<Vec<u8>>) =
        sqlx::query_as("SELECT auth_kind, secret_enc FROM import_source")
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(src, ("none".into(), None));
}

#[tokio::test]
async fn credentials_are_stored_encrypted() {
    let db = crate::db::test_database().await;
    let (m, _a) = setup(&db, 0, true).await;
    let (kind, user, enc, hint): (String, String, Vec<u8>, String) =
        sqlx::query_as("SELECT auth_kind, username, secret_enc, secret_hint FROM import_source")
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(
        (kind.as_str(), user.as_str(), hint.as_str()),
        ("basic", "admin", "cret")
    );
    assert!(!enc.windows(6).any(|w| w == b"secret"));
    assert_eq!(SecretBox::new(&KEY).decrypt(&enc).unwrap(), b"secret");
    // Without a key, a password is refused rather than stored in the clear.
    let e = save_source(
        &db,
        &admin(),
        None,
        SourceInput {
            url: "https://old.example.org".into(),
            username: "admin".into(),
            password: "pw".into(),
            token: String::new(),
            keep: true,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(e.errors[0].code, "secret_key_missing");
    // A bad address is a field error; only one run at a time.
    let e = save_source(
        &db,
        &admin(),
        None,
        SourceInput {
            url: "old.example.org".into(),
            ..SourceInput::default()
        },
    )
    .await
    .unwrap_err();
    assert_eq!(e.errors[0].path, "url");
    assert_eq!(start(&db, &admin(), "plan").await.unwrap_err().kind, "busy");
    // The same site again keeps its source (and so its map): only the sign-in changes.
    let (again, run) = save_source(
        &db,
        &admin(),
        None,
        SourceInput {
            url: m.base.clone(),
            ..SourceInput::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(again.auth_kind, "none");
    assert_eq!(run.mode, "plan");
    assert_eq!(
        scalar_i64(&db, "SELECT count(*) FROM import_source").await,
        1
    );
    assert_eq!(
        scalar_i64(
            &db,
            "SELECT count(*) FROM import_run WHERE status IN ('queued', 'running')"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn a_few_hundred_pages_import_quickly() {
    let db = crate::db::test_database().await;
    let (m, a) = setup(&db, 300, true).await;
    drain(&db).await;
    let t = std::time::Instant::now();
    start(&db, &a, "import").await.unwrap();
    drain(&db).await;
    let took = t.elapsed();
    let run = status(&db, &a).await.unwrap().run.unwrap();
    assert_eq!(run.status, "done", "{}", run.error);
    assert_eq!(counts(&run)["nodes:article"].created, 301);
    let n = scalar_i64(
        &db,
        "SELECT count(*) FROM content_item WHERE type = 'article'",
    )
    .await;
    assert_eq!(n, 301);
    // Links in every notice point at the about page's new address.
    let linked = scalar_i64(
        &db,
        "SELECT count(*) FROM content_item i JOIN content_revision r ON r.id = i.latest_revision_id
          WHERE i.type = 'article' AND r.sections::text LIKE '%href=\\\\\"/about-us\\\\\"%'",
    )
    .await;
    assert_eq!(linked, 301, "300 notices and the ferry news");
    eprintln!(
        "import of 303 pages, 4 terms, 5 files: {:.2}s, {} requests to the source",
        took.as_secs_f64(),
        m.requests()
    );
    assert!(took.as_secs() < 60, "took {took:?}");
    // Re-run: all unchanged, quickly.
    let t = std::time::Instant::now();
    start(&db, &a, "import").await.unwrap();
    drain(&db).await;
    eprintln!("re-run, nothing changed: {:.2}s", t.elapsed().as_secs_f64());
    let run = status(&db, &a).await.unwrap().run.unwrap();
    assert_eq!(counts(&run)["nodes:article"].unchanged, 301);
}

#[tokio::test]
async fn screens_show_each_state() {
    let db = crate::db::test_database().await;
    use tower::ServiceExt;
    seed::ensure_site(&db).await.unwrap();
    let admin_id = crate::auth::dev::ensure_loadtest_admin(&db).await.unwrap();
    let cfg = crate::auth::AuthConfig::new("http://localhost").unwrap();
    let cookie = crate::auth::dev::mint_session_cookie(&db, &cfg, admin_id)
        .await
        .unwrap();
    let state = crate::AppState {
        db: db.clone(),
        config: std::sync::Arc::new(crate::Config {
            bind: "127.0.0.1:0".into(),
            database_url: String::new(),
            origin: "http://localhost".into(),
            allow_unsigned_extensions: false,
        }),
        auth: crate::auth::AuthState::for_tests("http://localhost"),
    };
    let router = crate::routes::router(state);
    let get = |uri: &str| {
        let router = router.clone();
        let cookie = cookie.clone();
        let uri = uri.to_string();
        async move {
            let res = router
                .oneshot(
                    axum::http::Request::get(&uri)
                        .header(header::COOKIE, cookie)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            let status = res.status();
            let refresh = res.headers().contains_key("refresh");
            let body = axum::body::to_bytes(res.into_body(), usize::MAX)
                .await
                .unwrap();
            (status, refresh, String::from_utf8_lossy(&body).into_owned())
        }
    };
    let post = |uri: &str, form: &str| {
        let router = router.clone();
        let cookie = cookie.clone();
        let uri = uri.to_string();
        let form = form.to_string();
        async move {
            let res = router
                .oneshot(
                    axum::http::Request::post(&uri)
                        .header(header::COOKIE, cookie)
                        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                        .body(Body::from(form))
                        .unwrap(),
                )
                .await
                .unwrap();
            let status = res.status();
            let body = axum::body::to_bytes(res.into_body(), usize::MAX)
                .await
                .unwrap();
            (status, String::from_utf8_lossy(&body).into_owned())
        }
    };
    let (s, _, body) = get("/admin/content/import").await;
    assert_eq!(s, StatusCode::OK);
    assert!(body.contains("Drupal site address"));
    let (s, body) = post("/admin/content/import/source", "url=nope").await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        body.contains("err-sum") && body.contains("aria-invalid=\"true\""),
        "{body}"
    );

    let m = mock(0).await;
    let (s, _) = post("/admin/content/import/source", &format!("url={}", m.base)).await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    let (s, refresh, body) = get("/admin/content/import").await;
    assert_eq!(s, StatusCode::OK);
    assert!(refresh, "a running plan reloads itself");
    assert!(body.contains("Making a plan"), "{body}");
    assert!(
        body.contains("mark-diamond"),
        "in progress is the blue diamond, not the green circle"
    );
    assert!(body.contains("Waiting"), "every step shows from the start");
    drain(&db).await;
    let (_, refresh, body) = get("/admin/content/import").await;
    assert!(!refresh);
    assert!(
        body.contains("What will be made") && body.contains("Import now"),
        "{body}"
    );
    assert!(body.contains("Check before you import"));
    let (s, _) = post("/admin/content/import/run", "").await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    drain(&db).await;
    let (_, _, body) = get("/admin/content/import").await;
    assert!(
        body.contains("What happened") && body.contains("Import again"),
        "{body}"
    );
    assert!(
        body.contains("/admin/content?imported="),
        "lands on a filtered list"
    );
    assert!(body.contains("Open here"), "problems link to the item here");
    let day = chrono::Utc::now().date_naive();
    let (s, _, list) = get(&format!("/admin/content?imported={day}")).await;
    assert_eq!(s, StatusCode::OK);
    assert!(
        list.contains("chip-remove") && list.contains("Imported "),
        "a removable chip names and clears the filter"
    );
    let (_, _, body) = get("/admin/content/import?edit=1").await;
    assert!(body.contains("Make a plan"));
}

/// Writes the mock Drupal site to `$BASELINE_FIXTURE_OUT` (or the temp directory) as JSON, for
/// serving by hand when taking screenshots. `corgi test -p baseline dump_fixture -- --ignored`
#[test]
#[ignore]
fn dump_fixture() {
    use base64::Engine;
    let fx = fixture(40);
    let files: HashMap<&String, String> = fx
        .files
        .iter()
        .map(|(k, v)| (k, base64::engine::general_purpose::STANDARD.encode(v)))
        .collect();
    let out = std::env::var("BASELINE_FIXTURE_OUT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir().join("baseline-drupal-fixture.json"));
    std::fs::write(
        &out,
        json!({"collections": fx.collections, "files": files, "config": CONFIG}).to_string(),
    )
    .unwrap();
    eprintln!("written to {}", out.display());
}

fn authed(m: &Mock) -> usize {
    m.state.authed.load(Ordering::Relaxed)
}

async fn stored_secret(db: &PgPool) -> (bool, Option<Vec<u8>>) {
    sqlx::query_as("SELECT keep_secret, secret_enc FROM import_source")
        .fetch_one(db)
        .await
        .unwrap()
}

/// "Keep this sign-in for importing again" left off (the default): the password is used for
/// the plan it was entered for and wiped when that run ends; the next run asks for it again,
/// uses it, and wipes it again.
#[tokio::test]
async fn a_sign_in_not_kept_is_wiped_after_its_run() {
    let db = crate::db::test_database().await;
    seed::ensure_site(&db).await.unwrap();
    let m = mock(0).await;
    let a = admin();
    let key = SecretBox::new(&KEY);
    let (src, _) = save_source(
        &db,
        &a,
        Some(&key),
        SourceInput {
            url: m.base.clone(),
            username: "admin".into(),
            password: "secret".into(),
            ..SourceInput::default()
        },
    )
    .await
    .unwrap();
    assert!(
        !src.keep_secret && src.has_secret,
        "stored for the run only"
    );
    drain(&db).await;
    assert!(authed(&m) > 0, "the plan signed in");
    assert_eq!(
        stored_secret(&db).await,
        (false, None),
        "wiped when the plan ended"
    );
    let st = status(&db, &a).await.unwrap();
    assert!(st.source.as_ref().unwrap().needs_secret());
    assert_eq!(st.plan.unwrap().status, "done");

    // Importing asks for it again: refused without it, on the password field.
    let e = start(&db, &a, "import").await.unwrap_err();
    assert_eq!(e.errors[0].path, "password");
    assert!(e.errors[0].message.contains("not kept"), "{e:?}");
    let before = authed(&m);
    let run = start_signed_in(&db, &a, Some(&key), "import", "secret")
        .await
        .unwrap();
    assert!(stored_secret(&db).await.1.is_some(), "held for this run");
    drain(&db).await;
    assert!(authed(&m) > before, "the import signed in");
    assert_eq!(stored_secret(&db).await, (false, None), "wiped again");
    let run: (String,) = sqlx::query_as("SELECT status FROM import_run WHERE id = $1")
        .bind(run.id)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(run.0, "done");

    // A stopped run wipes it too.
    start_signed_in(&db, &a, Some(&key), "plan", "secret")
        .await
        .unwrap();
    assert!(stored_secret(&db).await.1.is_some());
    assert!(cancel(&db, &a).await.unwrap());
    assert_eq!(stored_secret(&db).await, (false, None), "wiped on stop");

    // Over the API: the same answer, and the sign-in in the body works.
    let app = crate::routes::router(crate::AppState {
        db: db.clone(),
        config: std::sync::Arc::new(crate::Config {
            bind: "127.0.0.1:0".into(),
            database_url: String::new(),
            origin: "http://localhost".into(),
            allow_unsigned_extensions: false,
        }),
        auth: crate::auth::AuthState::for_tests("http://localhost"),
    });
    let post = |body: &'static str| {
        axum::http::Request::builder()
            .method("POST")
            .uri("/api/v1/import/plan")
            .header(crate::content::actor::PRINCIPAL_HEADER, a.id.to_string())
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body))
            .unwrap()
    };
    use tower::ServiceExt;
    let r = app.clone().oneshot(post("{}")).await.unwrap();
    assert_eq!(r.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let _ = src;
}

/// Ticked: the sign-in stays (encrypted) for importing again with no password. Unticked later,
/// it is wiped at once, and a run asks for it again.
#[tokio::test]
async fn a_kept_sign_in_stays_until_unticked() {
    let db = crate::db::test_database().await;
    let (m, a) = setup(&db, 0, true).await;
    drain(&db).await;
    let (keep, enc) = stored_secret(&db).await;
    assert!(keep && enc.is_some(), "kept after the plan");
    let before = authed(&m);
    start(&db, &a, "import").await.unwrap();
    drain(&db).await;
    assert!(authed(&m) > before, "imported again with the kept password");
    assert!(stored_secret(&db).await.1.is_some(), "still kept");

    // The same site and username, password left empty, still ticked: the kept one is used.
    let key = SecretBox::new(&KEY);
    let (src, _) = save_source(
        &db,
        &a,
        Some(&key),
        SourceInput {
            url: m.base.clone(),
            username: "admin".into(),
            keep: true,
            ..SourceInput::default()
        },
    )
    .await
    .unwrap();
    assert!(src.keep_secret && src.has_secret && src.secret_hint == "cret");
    drain(&db).await;

    // Unticked with the password left empty: wiped now, and the password is asked for.
    let e = save_source(
        &db,
        &a,
        Some(&key),
        SourceInput {
            url: m.base.clone(),
            username: "admin".into(),
            ..SourceInput::default()
        },
    )
    .await
    .unwrap_err();
    assert_eq!(e.errors[0].path, "password");
    assert_eq!(
        stored_secret(&db).await,
        (false, None),
        "wiped when unticked"
    );
    assert_eq!(
        start(&db, &a, "import").await.unwrap_err().errors[0].path,
        "password"
    );
}
