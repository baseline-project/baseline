//! Content (migrations 0200–0204): items with sections and several revisions, publications,
//! pending suggestions and redirects.
//!
//! Fixed rows the route manifest uses as samples:
//! - `id content 0`: the published page `/about`, two revisions, a pending suggestion, and a
//!   contact, a table, a fold-out and a search box
//! - `id content 1`: the published home page `/`, with a listing of news
//! - `id suggestion 0`: pending, on content 0's text section
//! - `id redirect 0`: `/about-us` → `/about`
//!
//! Items and revisions point at each other, so rows are copied into unlogged staging tables
//! first and moved in one transaction (the item → revision keys are deferred to commit).
use super::{BoxFuture, Outcome, SeedCx, Seeder};
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

pub struct Content;

/// Revisions per item are 1..=MAX_REVISIONS; ids are `content_revision` n*8+k.
const MAX_REVISIONS: u64 = 4;
const STAGED: &[&str] = &[
    "content_item",
    "content_revision",
    "content_publication",
    "content_suggestion",
    "redirect",
];

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn slug(s: &str) -> String {
    s.to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

struct Item {
    id: Uuid,
    type_name: &'static str,
    status: &'static str,
    title: String,
    path: String,
    revisions: u64,
    published: Option<u64>,
    author: Uuid,
    created: DateTime<Utc>,
    updated: DateTime<Utc>,
}

impl Seeder for Content {
    fn name(&self) -> &'static str {
        "content"
    }

    /// `content_status_count` is kept by triggers, which TRUNCATE skips, so it is reset too.
    fn tables(&self) -> &'static [&'static str] {
        &[
            "content_item",
            "content_revision",
            "content_publication",
            "content_suggestion",
            "redirect",
            "rendered_page",
            "content_status_count",
        ]
    }

    fn seed<'a>(&'a self, cx: &'a SeedCx) -> BoxFuture<'a, anyhow::Result<Outcome>> {
        Box::pin(async move {
            if !cx.table_exists("content_item").await? {
                return Ok(Outcome::Skipped("content tables don't exist".into()));
            }
            let mut rng = cx.rng(self.name());
            let site = cx.id("site", 0);
            let editors = cx.profile.editors.max(1);
            let n_items = cx.profile.content_items.max(2);

            for t in STAGED {
                sqlx::raw_sql(&format!(
                    "DROP TABLE IF EXISTS seed_{t}; CREATE UNLOGGED TABLE seed_{t} (LIKE {t} INCLUDING DEFAULTS)"
                ))
                .execute(&cx.db)
                .await?;
            }

            // Items first, in memory, so revisions and redirects can refer to them.
            let mut items = Vec::with_capacity(n_items as usize);
            for n in 0..n_items {
                let type_name = if n < 2 || rng.chance(0.6) {
                    "page"
                } else {
                    "news"
                };
                let (title, path) = match n {
                    0 => ("About Port Alder".to_owned(), "/about".to_owned()),
                    1 => ("Welcome to Port Alder".to_owned(), "/".to_owned()),
                    _ => {
                        let t = rng.title(3, 8);
                        let p = if type_name == "news" {
                            format!("/news/{}/{}-{n}", 2025 + rng.below(2), slug(&t))
                        } else {
                            format!("/{}-{n}", slug(&t))
                        };
                        (t, p)
                    }
                };
                let revisions = if n == 0 {
                    2
                } else {
                    rng.range(1, MAX_REVISIONS)
                };
                let roll = rng.below(100);
                let status = match (n, roll) {
                    (0 | 1, _) => "published",
                    (_, 0..=34) => "published",
                    (_, 35..=69) => "draft",
                    (_, 70..=79) => "in_review",
                    (_, 80..=81) => "scheduled",
                    _ => "archived",
                };
                // Published items show the latest revision; some drafts have an older one live.
                let published = match status {
                    "published" => Some(revisions),
                    "draft" if revisions > 1 && rng.chance(0.4) => Some(revisions - 1),
                    _ => None,
                };
                let updated = rng.time_before(cx.epoch, 365);
                items.push(Item {
                    id: cx.id("content", n),
                    type_name,
                    status,
                    title,
                    path,
                    revisions,
                    published,
                    author: cx.id("editor", rng.below(editors)),
                    created: updated - Duration::days(rng.below(200) as i64),
                    updated,
                });
            }

            let mut wi = cx
                .copy(
                    "seed_content_item",
                    &[
                        "id",
                        "site_id",
                        "type",
                        "status",
                        "title",
                        "path",
                        "latest_revision_id",
                        "published_revision_id",
                        "scheduled_revision_id",
                        "publish_at",
                        "scheduled_by",
                        "published_at",
                        "revision_count",
                        "created_by",
                        "updated_by",
                        "created_at",
                        "updated_at",
                    ],
                )
                .await?;
            let rev_id = |n: u64, k: u64| cx.id("content_revision", n * 8 + k);
            for (n, it) in items.iter().enumerate() {
                let n = n as u64;
                let latest = rev_id(n, it.revisions);
                wi.uuid(it.id)
                    .uuid(site)
                    .text(it.type_name)
                    .text(it.status)
                    .text(&it.title)
                    .text(&it.path)
                    .uuid(latest);
                match it.published {
                    Some(k) => wi.uuid(rev_id(n, k)),
                    None => wi.null(),
                };
                if it.status == "scheduled" {
                    // Far enough ahead that the scheduler never fires during a load test.
                    wi.uuid(latest)
                        .timestamp(cx.epoch + Duration::days(3650))
                        .uuid(it.author);
                } else {
                    wi.null().null().null();
                }
                match it.published {
                    Some(_) => wi.timestamp(it.updated),
                    None => wi.null(),
                };
                wi.int(it.revisions as i64)
                    .uuid(it.author)
                    .uuid(it.author)
                    .timestamp(it.created)
                    .timestamp(it.updated);
                wi.end_row().await?;
            }
            let mut rows = wi.finish().await?;

            let mut wr = cx
                .copy(
                    "seed_content_revision",
                    &[
                        "id",
                        "item_id",
                        "number",
                        "title",
                        "field_values",
                        "sections",
                        "author_id",
                        "credited_ids",
                        "message",
                        "created_at",
                    ],
                )
                .await?;
            let mut wp = cx
                .copy(
                    "seed_content_publication",
                    &["revision_id", "item_id", "published_by", "published_at"],
                )
                .await?;
            let section = |n: u64, j: u64| cx.id("content_section", n * 16 + j);
            for (n, it) in items.iter().enumerate() {
                let n = n as u64;
                // Sections keep their ids across revisions; text changes a little each time.
                let summary = format!("<p>{}</p>", esc(&rng.sentence()));
                let mut sections =
                    vec![json!({"id": section(n, 0), "type": "page_head", "values": {}})];
                let paras: Vec<String> = (0..rng.range(1, 4)).map(|_| rng.sentence()).collect();
                let steps: Vec<String> = (0..rng.range(2, 5)).map(|_| rng.sentence()).collect();
                let with_steps = rng.chance(0.4);
                for k in 1..=it.revisions {
                    let body: String = paras
                        .iter()
                        .enumerate()
                        .map(|(i, p)| {
                            let p = if i == 0 && k > 1 {
                                format!("{p} Updated in revision {k}.")
                            } else {
                                p.clone()
                            };
                            format!("<p>{}</p>", esc(&p))
                        })
                        .collect();
                    sections.truncate(1);
                    sections.push(json!({"id": section(n, 1), "type": "text",
                                         "values": {"body": body}}));
                    if with_steps {
                        sections.push(json!({"id": section(n, 2), "type": "steps",
                            "values": {"heading": "How to apply", "steps": steps}}));
                    }
                    if n == 0 {
                        sections.push(json!({"id": section(n, 3), "type": "contact", "values": {
                            "name": "Town Clerk", "email": "clerk@portalder.gov",
                            "phone": "+1 555 0100", "hours": "Monday to Friday, 9 to 5"}}));
                        // The page the gates open has the parts that are more than text.
                        sections.extend([
                            json!({"id": section(n, 6), "type": "table", "values": {
                                "heading": "Fees", "intro": "Paid when you apply.",
                                "rows": ["Permit | Who it is for | Amount", "Deck or fence | Homeowners | $75",
                                         "Sign | Businesses | $40", "Questions | 207-555-0146 | $0"],
                                "row_headers": true, "note": "<p><a href=\"/services\">Every service</a></p>"}}),
                            json!({"id": section(n, 7), "type": "disclosure", "values": {
                                "heading": "If the office is closed",
                                "body": "<p>Leave papers in the slot by the front door.</p>"}}),
                            json!({"id": section(n, 8), "type": "search_box", "values": {
                                "heading": "Find a service", "hint": "For example: parking"}}),
                        ]);
                    }
                    if n == 1 {
                        sections.push(json!({"id": section(n, 4), "type": "listing", "values": {
                            "heading": "Latest news", "listing": "latest_news", "content_type": "news", "limit": 5}}));
                    }
                    sections.push(
                        json!({"id": section(n, 5), "type": "related_links", "values": {
                        "heading": "Related",
                        "links": [{"url": "/about", "title": "About Port Alder"}]}}),
                    );
                    let mut values: Value = if it.type_name == "news" || rng.chance(0.7) {
                        json!({"title": it.title, "summary": summary})
                    } else {
                        json!({"title": it.title})
                    };
                    // Topics (the sitebuild seeder makes the terms): by position, not by the
                    // RNG, so the rest of the site stays as it was.
                    if n % 3 != 2 {
                        let mut topics = vec![cx.id("term", n % 10)];
                        if n.is_multiple_of(4) {
                            topics.push(cx.id("term", (n * 7 + 3) % 10));
                        }
                        topics.dedup();
                        values["topics"] = json!(topics);
                    }
                    let at =
                        it.created + (it.updated - it.created) * (k as i32) / (it.revisions as i32);
                    let author = if k == it.revisions {
                        it.author
                    } else {
                        cx.id("editor", rng.below(editors))
                    };
                    wr.uuid(rev_id(n, k))
                        .uuid(it.id)
                        .int(k as i64)
                        .text(&it.title)
                        .json(&values)
                        .json(&Value::Array(sections.clone()))
                        .uuid(author)
                        .plain("{}")
                        .text(if k == 1 { "First draft" } else { "" })
                        .timestamp(at);
                    wr.end_row().await?;
                    // The live revision, and some earlier ones that were live before it.
                    let live_before = it.published.is_some_and(|p| p > k) && rng.chance(0.5);
                    if it.published == Some(k) || live_before {
                        wp.uuid(rev_id(n, k)).uuid(it.id).uuid(author).timestamp(at);
                        wp.end_row().await?;
                    }
                }
            }
            rows += wr.finish().await?;
            rows += wp.finish().await?;

            // Pending suggestions: suggestion 0 on /about's text section, then a few hundred more.
            let mut ws = cx
                .copy(
                    "seed_content_suggestion",
                    &[
                        "id",
                        "item_id",
                        "base_revision_id",
                        "section_id",
                        "proposed_values",
                        "note",
                        "suggested_by",
                        "created_at",
                    ],
                )
                .await?;
            let agent = cx.id("agent", 0);
            let n_sugg = (n_items / 40).max(1);
            for s in 0..n_sugg {
                let n = if s == 0 { 0 } else { rng.below(n_items) };
                let it = &items[n as usize];
                if it.status == "archived" {
                    continue;
                }
                ws.uuid(cx.id("suggestion", s))
                    .uuid(it.id)
                    .uuid(rev_id(n, it.revisions))
                    .uuid(section(n, 1))
                    .json(&json!({"body": format!("<p>{}</p>", esc(&rng.sentence()))}))
                    .text("Clearer wording, to match the style guide")
                    .uuid(agent)
                    .timestamp(it.updated + Duration::minutes(5));
                ws.end_row().await?;
            }
            rows += ws.finish().await?;

            // Redirects from old addresses to live pages.
            let mut wd = cx
                .copy(
                    "seed_redirect",
                    &[
                        "id",
                        "site_id",
                        "from_path",
                        "to_path",
                        "status_code",
                        "item_id",
                        "created_by",
                        "created_at",
                        "hits",
                    ],
                )
                .await?;
            let n_redirects = (n_items / 200).max(1);
            for r in 0..n_redirects {
                let n = if r == 0 {
                    0
                } else {
                    2 + rng.below(n_items - 2)
                };
                let it = &items[n as usize];
                let from = if r == 0 {
                    "/about-us".to_owned()
                } else {
                    format!("/old{}-{r}", it.path)
                };
                wd.uuid(cx.id("redirect", r))
                    .uuid(site)
                    .text(&from)
                    .text(&it.path)
                    .int(if rng.chance(0.8) { 301 } else { 302 })
                    .uuid(it.id)
                    .uuid(it.author)
                    .timestamp(it.updated)
                    .int(rng.below(2_000) as i64);
                wd.end_row().await?;
            }
            rows += wd.finish().await?;

            let mut tx = cx.db.begin().await?;
            sqlx::query("SET CONSTRAINTS ALL DEFERRED")
                .execute(&mut *tx)
                .await?;
            for t in STAGED {
                sqlx::query(&format!("INSERT INTO {t} SELECT * FROM seed_{t}"))
                    .execute(&mut *tx)
                    .await?;
            }
            tx.commit().await?;
            for t in STAGED {
                sqlx::query(&format!("DROP TABLE seed_{t}"))
                    .execute(&cx.db)
                    .await?;
            }
            Ok(Outcome::Seeded(rows))
        })
    }
}
