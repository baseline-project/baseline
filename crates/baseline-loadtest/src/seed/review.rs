//! The review queue (C14): a few items that wait for a decision the way real ones do, and two
//! that were decided this week. Runs after `sitebuild` (it uses the `meeting` type).
//!
//! The `content` seeder already puts a tenth of its items in review, but as bare rows: none was
//! ever published, and only some have a `content.submit` in the audit trail (from `activity`'s
//! random events). These have what the queue reads:
//!
//! | `id review n` | | Asked by | |
//! |---|---|---|---|
//! | 0 | Apply for a building permit | Permit Desk agent, 2 hours ago | live, words changed in two sections |
//! | 1 | Transfer station hours | a person, yesterday | live, one section changed |
//! | 2 | Board of Health, special session | Meeting clerk (agent), 24 days ago | never published |
//! | 3 | Winter parking ban | the load-test administrator, 3 days ago | live, title and summary changed |
//! | 4 | Holiday trash pickup | a person | approved and published 5 hours ago |
//! | 5 | Harbor dredging starts Monday | Meeting clerk | sent back yesterday by the load-test administrator |
//!
//! So the load test's administrator has items waiting on them, one waiting on others (the one
//! they asked for) and two decisions to look back on. Times are from the real now
//! (`cx.recent`), as in `activity`. The line that says what changed is worked out by the
//! product itself (`content::review::remember`), not written here.
use super::activity::v7;
use super::{BoxFuture, Outcome, SeedCx, Seeder};
use baseline::auth::dev::LOADTEST_ADMIN_ID;
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

pub struct Review;

/// A revision's values and sections.
type Words = (Value, Value);

struct Sample {
    type_name: &'static str,
    title: &'static str,
    path: &'static str,
    asked_by: Uuid,
    /// How long ago it was sent for review.
    asked: Duration,
    /// What visitors see, if it was published before it was sent.
    live: Option<Words>,
    /// The revision sent for review.
    sent: Words,
    /// What was decided: the audit action, the move's name, the status it led to, by whom, how
    /// long ago.
    decided: Option<(&'static str, &'static str, &'static str, Uuid, Duration)>,
}

impl Seeder for Review {
    fn name(&self) -> &'static str {
        "review"
    }

    /// The items go with `content_item` (the content seeder truncates it, and this with it).
    fn tables(&self) -> &'static [&'static str] {
        &["content_review_summary"]
    }

    fn seed<'a>(&'a self, cx: &'a SeedCx) -> BoxFuture<'a, anyhow::Result<Outcome>> {
        Box::pin(async move {
            if !cx.table_exists("content_review_summary").await? {
                return Ok(Outcome::Skipped("the review tables don't exist".into()));
            }
            let mut rng = cx.rng(self.name());
            let now = cx.recent;
            let site = cx.id("site", 0);
            let section = |n: u64, j: u64| cx.id("review_section", n * 8 + j);
            let page =
                |n: u64, title: &str, summary: &str, body: &str, steps: Option<&[&str]>| -> Words {
                    let mut sections = vec![
                        json!({"id": section(n, 0), "type": "page_head", "values": {}}),
                        json!({"id": section(n, 1), "type": "text", "values": {"body": body}}),
                    ];
                    if let Some(steps) = steps {
                        sections.push(json!({"id": section(n, 2), "type": "steps",
                        "values": {"heading": "How to apply", "steps": steps}}));
                    }
                    (
                        json!({"title": title, "summary": summary}),
                        Value::Array(sections),
                    )
                };
            let (permit_desk, clerk) = (cx.id("agent", 0), cx.id("agent", 1));
            let samples = [
                Sample {
                    type_name: "page",
                    title: "Apply for a building permit",
                    path: "/permits/apply-for-a-building-permit",
                    asked_by: permit_desk,
                    asked: Duration::hours(2),
                    live: Some(page(
                        0,
                        "Apply for a building permit",
                        "<p>Most work on a building needs a permit.</p>",
                        "<p>Most work on a building needs a permit. Apply at the Permit Desk in Town Hall, weekdays 9 to 4.</p>",
                        Some(&[
                            "Check whether your project needs a permit.",
                            "Fill in the application form.",
                            "Pay the fee at the counter.",
                            "We review most applications within 10 business days.",
                        ]),
                    )),
                    sent: page(
                        0,
                        "Apply for a building permit",
                        "<p>Most work on a building needs a permit.</p>",
                        "<p>Most work on a building needs a permit. Apply online, or at the Permit Desk in Town Hall, weekdays 9 to 4.</p>",
                        Some(&[
                            "Check whether your project needs a permit.",
                            "Fill in the application form.",
                            "Pay the fee online or at the counter.",
                            "We review most applications within 5 business days. Large projects can take longer.",
                        ]),
                    ),
                    decided: None,
                },
                Sample {
                    type_name: "page",
                    title: "Transfer station hours",
                    path: "/transfer-station/hours",
                    asked_by: cx.id("editor", 1),
                    asked: Duration::hours(27),
                    live: Some(page(
                        1,
                        "Transfer station hours",
                        "<p>When the transfer station is open.</p>",
                        "<p>The transfer station is open Tuesday to Saturday, 8 am to 4 pm.</p>",
                        None,
                    )),
                    sent: page(
                        1,
                        "Transfer station hours",
                        "<p>When the transfer station is open.</p>",
                        "<p>The transfer station is open Tuesday to Saturday, 8 am to 4 pm. From December 1 to March 31 it closes at 3 pm.</p>",
                        None,
                    ),
                    decided: None,
                },
                Sample {
                    type_name: "meeting",
                    title: "Board of Health, special session",
                    path: "/meetings/board-of-health-special-session",
                    asked_by: clerk,
                    asked: Duration::days(24),
                    live: None,
                    sent: (
                        json!({"title": "Board of Health, special session",
                               "summary": "<p>The Board of Health meets to set next year's inspection fees.</p>",
                               "meeting_date": (now + Duration::days(14)).format("%Y-%m-%d").to_string(),
                               "place": "Town Hall, room 2"}),
                        json!([]),
                    ),
                    decided: None,
                },
                Sample {
                    type_name: "page",
                    title: "Winter parking ban",
                    path: "/winter-parking-ban",
                    asked_by: LOADTEST_ADMIN_ID,
                    asked: Duration::days(3),
                    live: Some(page(
                        3,
                        "Winter parking",
                        "<p>Where you can park overnight in winter.</p>",
                        "<p>No parking on town streets from midnight to 6 am, December 1 to April 1.</p>",
                        None,
                    )),
                    sent: page(
                        3,
                        "Winter parking ban",
                        "<p>No overnight parking on town streets from December 1 to April 1.</p>",
                        "<p>No parking on town streets from midnight to 6 am, December 1 to April 1.</p>",
                        None,
                    ),
                    decided: None,
                },
                Sample {
                    type_name: "page",
                    title: "Holiday trash pickup",
                    path: "/holiday-trash-pickup",
                    asked_by: cx.id("editor", 2),
                    asked: Duration::days(2),
                    live: None,
                    sent: page(
                        4,
                        "Holiday trash pickup",
                        "<p>Pickup days in the weeks of the winter holidays.</p>",
                        "<p>There is no pickup on December 25 or January 1. Pickup is one day later for the rest of each week.</p>",
                        None,
                    ),
                    decided: Some((
                        "content.publish",
                        "Approve and publish",
                        "published",
                        cx.id("editor", 3),
                        Duration::hours(5),
                    )),
                },
                Sample {
                    type_name: "news",
                    title: "Harbor dredging starts Monday",
                    path: "/news/harbor-dredging-starts-monday",
                    asked_by: clerk,
                    asked: Duration::days(4),
                    live: None,
                    sent: page(
                        5,
                        "Harbor dredging starts Monday",
                        "<p>The inner harbor is closed to boats for two weeks.</p>",
                        "<p>Dredging of the inner harbor starts Monday. Moorings 1 to 40 must be clear by Sunday night.</p>",
                        None,
                    ),
                    decided: Some((
                        "content.return",
                        "Request changes",
                        "draft",
                        LOADTEST_ADMIN_ID,
                        Duration::hours(26),
                    )),
                },
            ];

            let mut rows = 0u64;
            let mut tx = cx.db.begin().await?;
            for (n, s) in samples.iter().enumerate() {
                let n = n as u64;
                let id = cx.id("review", n);
                let rev = |k: u64| cx.id("review_revision", n * 2 + k);
                let asked_at = now - s.asked;
                let made_at = asked_at - Duration::days(40);
                let status = s.decided.map_or("in_review", |d| d.2);
                // Revision 1 is what is live, when something is; the last is what was sent.
                let mut revisions: Vec<(Uuid, &Words, DateTime<Utc>)> = Vec::new();
                if let Some(live) = &s.live {
                    revisions.push((rev(0), live, made_at));
                }
                revisions.push((rev(1), &s.sent, asked_at - Duration::minutes(10)));
                let latest = rev(1);
                // An approved item's live revision is the one that was sent.
                let (published, published_at) = match (&s.live, s.decided) {
                    (_, Some((_, _, "published", _, ago))) => (Some(latest), Some(now - ago)),
                    (Some(_), _) => (Some(rev(0)), Some(made_at)),
                    _ => (None, None),
                };
                let changed_at = s.decided.map_or(asked_at, |d| now - d.4);
                sqlx::query(
                    "INSERT INTO content_item (id, site_id, type, status, title, path, latest_revision_id,
                         published_revision_id, published_at, revision_count, created_by, updated_by,
                         created_at, updated_at)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)",
                )
                .bind(id)
                .bind(site)
                .bind(s.type_name)
                .bind(status)
                .bind(s.title)
                .bind(s.path)
                .bind(latest)
                .bind(published)
                .bind(published_at)
                .bind(revisions.len() as i32)
                .bind(s.asked_by)
                .bind(s.decided.map_or(s.asked_by, |d| d.3))
                .bind(made_at)
                .bind(changed_at)
                .execute(&mut *tx)
                .await?;
                for (k, (rid, (values, sections), at)) in revisions.iter().enumerate() {
                    sqlx::query(
                        "INSERT INTO content_revision (id, item_id, number, title, field_values, sections, author_id, message, created_at)
                         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
                    )
                    .bind(rid)
                    .bind(id)
                    .bind(k as i32 + 1)
                    .bind(values["title"].as_str().unwrap_or(s.title))
                    .bind(values)
                    .bind(sections)
                    .bind(s.asked_by)
                    .bind(if k == 0 { "First draft" } else { "" })
                    .bind(at)
                    .execute(&mut *tx)
                    .await?;
                    rows += 1;
                }
                if let (Some(p), Some(at)) = (published, published_at) {
                    sqlx::query(
                        "INSERT INTO content_publication (revision_id, item_id, published_by, published_at) VALUES ($1, $2, $3, $4)",
                    )
                    .bind(p)
                    .bind(id)
                    .bind(s.decided.map_or(s.asked_by, |d| d.3))
                    .bind(at)
                    .execute(&mut *tx)
                    .await?;
                    rows += 1;
                }
                // The audit trail, as `items::transition` writes it: the request, then the decision.
                let before = json!({"status": "draft", "path": s.path, "revision": revisions.len(),
                                    "published_revision_id": s.live.as_ref().map(|_| rev(0)), "trashed": false});
                sqlx::query(
                    "INSERT INTO audit_event (id, at, actor_id, action, target_type, target_id, before, after, site_id)
                     VALUES ($1, $2, $3, 'content.submit', 'content_item', $4, $5, $6, $7)",
                )
                .bind(v7(asked_at, &mut rng))
                .bind(asked_at)
                .bind(s.asked_by)
                .bind(id.to_string())
                .bind(&before)
                .bind(json!({"status": "in_review", "published_revision_id": s.live.as_ref().map(|_| rev(0)),
                             "move": "Send for review", "state": "In review"}))
                .bind(site)
                .execute(&mut *tx)
                .await?;
                rows += 2;
                if let Some((action, name, to, by, ago)) = s.decided {
                    let mut was = before.clone();
                    was["status"] = json!("in_review");
                    sqlx::query(
                        "INSERT INTO audit_event (id, at, actor_id, action, target_type, target_id, before, after, site_id)
                         VALUES ($1, $2, $3, $4, 'content_item', $5, $6, $7, $8)",
                    )
                    .bind(v7(now - ago, &mut rng))
                    .bind(now - ago)
                    .bind(by)
                    .bind(action)
                    .bind(id.to_string())
                    .bind(&was)
                    .bind(json!({"status": to, "published_revision_id": published, "move": name}))
                    .bind(site)
                    .execute(&mut *tx)
                    .await?;
                    rows += 1;
                }
            }
            tx.commit().await?;

            // What changed, for the ones that wait with something live: worked out as it is when
            // an item is sent for review.
            let mut conn = cx.db.acquire().await?;
            for (n, s) in samples.iter().enumerate() {
                if s.decided.is_none() && s.live.is_some() {
                    baseline::sites::scope(
                        site,
                        baseline::content::review::remember(&mut conn, cx.id("review", n as u64)),
                    )
                    .await
                    .map_err(|p| anyhow::anyhow!("what changed in {}: {p}", s.title))?;
                    rows += 1;
                }
            }
            Ok(Outcome::Seeded(rows))
        })
    }
}
