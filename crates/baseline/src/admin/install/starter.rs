//! G07 "Starter site": a few published pages built from the core section
//! types, so a new site has something to edit. Written by the first admin.
use crate::content::items::{self, CreateInput, TransitionInput};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

fn text(html: &str) -> Value {
    json!({ "type": "text", "values": { "body": html } })
}

/// (type, path, values, sections) for each starter page.
fn pages(site: &str) -> Vec<Value> {
    vec![
        json!({
            "type": "page",
            "path": "/",
            "values": { "title": format!("Welcome to {site}"), "summary": "<p>News, services and how to reach us.</p>" },
            "sections": [
                { "type": "page_head", "values": {} },
                text("<p>This is your new site's home page. Edit it, or any page, by opening it and choosing a section.</p>"),
                { "type": "callout", "values": {
                    "heading": "Start here",
                    "message": "<p>Replace these sample pages with your own. Delete any you do not need.</p>",
                    "tone": "notice" } },
                { "type": "related_links", "values": {
                    "heading": "Popular",
                    "links": [ { "url": "/services", "title": "Services" }, { "url": "/contact", "title": "Contact us" } ] } }
            ]
        }),
        json!({
            "type": "page",
            "path": "/services",
            "values": { "title": "Services", "summary": "<p>What we do, and how to ask for it.</p>" },
            "sections": [
                { "type": "page_head", "values": {} },
                text("<p>Each service gets its own page. Here is how a request usually goes.</p>"),
                { "type": "steps", "values": {
                    "heading": "How to make a request",
                    "steps": ["Find the service you need.", "Fill in the form on its page.", "We reply within two working days."] } }
            ]
        }),
        json!({
            "type": "page",
            "path": "/contact",
            "values": { "title": "Contact us" },
            "sections": [
                { "type": "page_head", "values": {} },
                { "type": "contact", "values": {
                    "name": "Front desk", "email": "hello@example.org", "phone": "555-0100",
                    "hours": "Monday to Friday, 9 to 5" } }
            ]
        }),
        json!({
            "type": "news",
            "values": { "title": format!("{site} has a new website"), "summary": "<p>Find services faster, on any device.</p>" },
            "sections": [
                { "type": "page_head", "values": {} },
                text("<p>Our new site puts the things people ask for most on the home page. Tell us what you think.</p>"),
                { "type": "related_links", "values": {
                    "heading": "Related", "links": [ { "url": "/contact", "title": "Contact us" } ] } }
            ]
        }),
    ]
}

fn why(what: &str, p: &crate::content::Problem) -> anyhow::Error {
    anyhow::anyhow!("{what}: {}", serde_json::to_string(p).unwrap_or_default())
}

/// Create and publish the starter pages as `owner`.
pub async fn create(db: &PgPool, owner: Uuid, site_name: &str) -> anyhow::Result<usize> {
    // The first admin installs the starter, with every permission.
    let actor = crate::content::actor::Actor::system(owner);
    let mut n = 0;
    for page in pages(site_name) {
        let input: CreateInput = serde_json::from_value(page)?;
        let item = items::create(db, &actor, input)
            .await
            .map_err(|p| why("starter page", &p))?;
        let publish: TransitionInput = serde_json::from_value(json!({ "action": "publish" }))?;
        let (_, purge) = items::transition(db, &actor, item.id, publish)
            .await
            .map_err(|p| why("publishing a starter page", &p))?;
        purge.send();
        n += 1;
    }
    Ok(n)
}
