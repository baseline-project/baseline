//! Extensions (migrations 0940–0980): the sample extension (examples/ext-hello), installed on
//! the reference site with a dozen published events and some reminders, so its pages
//! (`/admin/x/hello/reminders`, …) answer in the load test, axe and Lighthouse with rows.
//!
//! Installed the way a person would (unsigned, from its package), so its content type,
//! listing, tools, jobs and pages are all there. The package is the test fixture,
//! crates/baseline-ext/tests/fixtures/hello.bext.
use super::{BoxFuture, Outcome, SeedCx, Seeder};
use anyhow::anyhow;
use baseline::content::Actor;
use baseline::content::items::{self, CreateInput, TransitionInput};
use serde_json::{Map, Value, json};

pub struct Extensions;

const HELLO: &[u8] = include_bytes!("../../../baseline-ext/tests/fixtures/hello.bext");

/// (title, starts, place): a council's next month.
const EVENTS: &[(&str, &str, &str)] = &[
    (
        "Planning Board",
        "2027-01-09",
        "Council chambers, 200 Main St",
    ),
    ("Harbor Commission", "2027-01-11", "Harbor office"),
    (
        "City Council",
        "2027-01-15",
        "Council chambers, 200 Main St",
    ),
    ("Parks and Recreation Board", "2027-01-17", ""),
    (
        "Zoning Board of Appeals",
        "2027-01-18",
        "Council chambers, 200 Main St",
    ),
    ("Library Board", "2027-01-20", "Central library, room 2"),
    ("Arts Commission", "2027-01-22", "Arts centre"),
    (
        "Budget hearing",
        "2027-01-25",
        "Council chambers, 200 Main St",
    ),
    ("Transit Advisory Committee", "2027-01-27", ""),
    ("Sustainability Committee", "2027-01-29", "Harbor office"),
    ("Youth Council", "2027-02-01", "Central library, room 2"),
    (
        "Historic Preservation Board",
        "2027-02-03",
        "City hall annex",
    ),
];

impl Seeder for Extensions {
    fn name(&self) -> &'static str {
        "extensions"
    }

    /// Truncating `extension` cascades to its sections, tools, jobs and store.
    fn tables(&self) -> &'static [&'static str] {
        &["extension"]
    }

    fn seed<'a>(&'a self, cx: &'a SeedCx) -> BoxFuture<'a, anyhow::Result<Outcome>> {
        Box::pin(async move {
            let site = cx.id("site", 0);
            let editor = cx.id("editor", 0);
            let db = cx.db.clone();
            let n = baseline::sites::scope(site, async move {
                baseline::extensions::install(&db, true, editor, HELLO)
                    .await
                    .map_err(|e| anyhow!("install hello: {}", e.message))?;
                let actor = Actor::system(editor);
                let mut sent = Map::new();
                for (i, (title, starts, place)) in EVENTS.iter().enumerate() {
                    let mut values = Map::new();
                    values.insert("title".into(), json!(title));
                    values.insert("starts".into(), json!(starts));
                    if !place.is_empty() {
                        values.insert("place__address".into(), json!(place));
                    }
                    let v = items::create(
                        &db,
                        &actor,
                        CreateInput {
                            type_name: "hello.event".into(),
                            values,
                            sections: None,
                            path: None,
                            message: String::new(),
                        },
                    )
                    .await
                    .map_err(|p| anyhow!("event {title}: {}", p.title))?;
                    let (_, purge) = items::transition(
                        &db,
                        &actor,
                        v.id,
                        TransitionInput {
                            action: Some(baseline::content::workflow::Action::Publish),
                            ..TransitionInput::default()
                        },
                    )
                    .await
                    .map_err(|p| anyhow!("publish {title}: {}", p.title))?;
                    drop(purge);
                    if i % 4 == 0 {
                        sent.insert(v.id.to_string(), json!({"who": ["staff"], "note": ""}));
                    }
                }
                baseline::extensions::kv::set(
                    &db,
                    site,
                    "hello",
                    "reminders",
                    &Value::Object(sent).to_string(),
                )
                .await
                .map_err(|e| anyhow!("reminders: {e}"))?;
                Ok::<u64, anyhow::Error>(1 + EVENTS.len() as u64)
            })
            .await?;
            Ok(Outcome::Seeded(n))
        })
    }
}
