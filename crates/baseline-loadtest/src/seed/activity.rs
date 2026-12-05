//! What people and agents did, for the audit log (P11), agent activity (R07, P09) and the
//! approval queue (P07, P10): 100,000 audit events over 180 days (100 per item on the small
//! profile), 30,000 agent calls, three requests waiting for approval and an expired OAuth
//! request (the consent page's sample). Runs after `content`, so items have titles.
//!
//! `audit_event` and `agent_call` are append-only (their triggers refuse TRUNCATE), so on
//! `--reset` this seeder lifts the trigger for the TRUNCATE only, here, itself.
use super::{BoxFuture, Outcome, Rng, SeedCx, Seeder};
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

pub struct Activity;

/// A seeded approval request: id, agent, operation, verb, method, uri, body, args, target,
/// label, summary, note, preview.
type Approval = (
    Uuid,
    Uuid,
    &'static str,
    &'static str,
    &'static str,
    String,
    Option<Value>,
    Value,
    Option<Uuid>,
    String,
    String,
    String,
    Option<Value>,
);

/// The consent page's sample request (`/admin/agents/authorize?request=…`): expired.
pub const OAUTH_REQUEST: Uuid = Uuid::from_u128(0x01938a00_0000_7000_8000_00000000a370);

/// A UUID v7 for `at`, its random bits from `rng`: ids sort by time like real ones.
pub fn v7(at: DateTime<Utc>, rng: &mut Rng) -> Uuid {
    let ms = at.timestamp_millis().max(0) as u64;
    let r = rng.next_u64();
    let r2 = rng.next_u64();
    let mut b = [0u8; 16];
    b[..6].copy_from_slice(&ms.to_be_bytes()[2..]);
    b[6] = 0x70 | ((r >> 60) as u8 & 0x0f);
    b[7] = (r >> 52) as u8;
    b[8] = 0x80 | ((r >> 44) as u8 & 0x3f);
    b[9..16].copy_from_slice(&r2.to_be_bytes()[..7]);
    Uuid::from_bytes(b)
}

/// (action, target type, weight) for people, then for agents.
const PEOPLE_ACTIONS: &[(&str, &str, u64)] = &[
    ("content.save", "content_item", 34),
    ("auth.sign_in", "auth_session", 16),
    ("content.publish", "content_item", 10),
    ("content.create", "content_item", 8),
    ("content.submit", "content_item", 7),
    ("suggestion.accept", "content_item", 4),
    ("suggestion.dismiss", "content_item", 2),
    ("content.trash", "content_item", 2),
    ("content.unpublish", "content_item", 1),
    ("content.change_path", "content_item", 2),
    ("agent.approval.approve", "agent_approval", 3),
    ("agent.approval.decline", "agent_approval", 1),
    ("person.invite", "person", 1),
    ("person.roles", "principal", 1),
    ("role.update", "role", 1),
    ("redirect.create", "redirect", 1),
    ("auth.sign_out", "auth_session", 4),
    ("passkey.add", "passkey", 1),
    ("sso_mapping.update", "oidc_provider", 1),
];
const AGENT_ACTIONS: &[(&str, &str, u64)] = &[
    ("suggestion.create", "content_item", 40),
    ("content.save", "content_item", 25),
    ("content.create", "content_item", 15),
    ("agent.approval.request", "agent_approval", 12),
    ("content.publish", "content_item", 5),
    ("redirect.create", "redirect", 3),
];

fn pick<'a>(rng: &mut Rng, table: &'a [(&'a str, &'a str, u64)]) -> (&'a str, &'a str) {
    let total: u64 = table.iter().map(|t| t.2).sum();
    let mut x = rng.below(total);
    for (a, t, w) in table {
        if x < *w {
            return (a, t);
        }
        x -= w;
    }
    (table[0].0, table[0].1)
}

async fn clear(cx: &SeedCx, table: &str, trigger: &str) -> anyhow::Result<()> {
    // One simple-protocol batch: Postgres runs it as one transaction.
    sqlx::raw_sql(&format!(
        "ALTER TABLE {table} DISABLE TRIGGER {trigger}; TRUNCATE {table}; ALTER TABLE {table} ENABLE TRIGGER {trigger};"
    ))
    .execute(&cx.db)
    .await?;
    Ok(())
}

fn words(text: &str, op: &str) -> Value {
    json!({"op": op, "text": text})
}

impl Seeder for Activity {
    fn name(&self) -> &'static str {
        "activity"
    }

    fn tables(&self) -> &'static [&'static str] {
        &["oauth_client"]
    }

    fn seed<'a>(&'a self, cx: &'a SeedCx) -> BoxFuture<'a, anyhow::Result<Outcome>> {
        Box::pin(async move {
            if !cx.table_exists("agent_call").await? {
                return Ok(Outcome::Skipped("agent tables don't exist".into()));
            }
            if cx.reset {
                clear(cx, "audit_event", "audit_event_no_truncate").await?;
                clear(cx, "agent_call", "agent_call_no_truncate").await?;
            }
            let mut rng = cx.rng(self.name());
            let now = cx.recent;
            let n_items = cx.profile.content_items.max(2);
            let editors = cx.profile.editors.max(1);
            let agents: Vec<Uuid> = (0..4).map(|k| cx.id("agent", k)).collect();
            let item = |rng: &mut Rng| cx.id("content", rng.below(n_items));
            let mut rows = 0u64;

            // Requests waiting for approval (P10), on real items.
            let titles: Vec<(Uuid, String, String, String)> = sqlx::query_as(
                "SELECT i.id, i.title, COALESCE(t.label, i.type), i.status FROM content_item i
                   LEFT JOIN content_type t ON t.machine_name = i.type
                  WHERE i.id = ANY($1) ORDER BY i.id",
            )
            .bind(vec![
                cx.id("content", 0),
                cx.id("content", 2),
                cx.id("content", 3),
            ])
            .fetch_all(&cx.db)
            .await?;
            let find = |id: Uuid| titles.iter().find(|t| t.0 == id).cloned();
            let mut approvals: Vec<Approval> = Vec::new();
            if let Some((id, title, kind, _)) = find(cx.id("content", 0)) {
                let diff = json!({
                    "fields": [{"name": "title", "label": "Title", "kind": "text", "changed": false, "changes": 0}],
                    "sections": [{
                        "id": cx.id("section", 1), "type": "text", "label": "Text", "change": "changed",
                        "from_index": 0, "to_index": 0, "changes": 3,
                        "fields": [{
                            "name": "body", "label": "Text", "kind": "formatted", "changed": true, "changes": 3,
                            "words": [
                                words("The transfer station is open ", "equal"),
                                words("Saturdays 8 am to 4 pm", "delete"),
                                words("Saturdays 8 am to 2 pm", "insert"),
                                words(" from December 20 to January 3. It is closed on ", "equal"),
                                words("Christmas Day", "delete"),
                                words("December 24, December 25 and January 1", "insert"),
                                words(". Bulky waste pickup is ", "equal"),
                                words("by appointment", "delete"),
                                words("paused until January 5", "insert"),
                                words(".", "equal"),
                            ]
                        }]
                    }],
                    "fields_changed": 0, "sections_changed": 1
                });
                approvals.push((
                    cx.id("approval", 0), agents[0], "content.transition", "publish", "POST",
                    format!("/api/v1/content/{id}/transitions"),
                    Some(json!({"action": "publish"})),
                    json!({"id": id.to_string(), "action": "publish"}),
                    Some(id), title, format!("{kind}, 24 words changed"),
                    "Moves the holiday hours to a shorter Saturday and closes the station on three days. Pauses bulky waste pickup until January 5.".into(),
                    Some(diff),
                ));
            }
            approvals.push((
                cx.id("approval", 1), agents[1], "content.create", "create", "POST",
                "/api/v1/content".into(),
                Some(json!({"type": "news", "values": {"title": "12 Events from the 2027 meeting calendar"}})),
                json!({"type": "news", "values": {"title": "12 Events from the 2027 meeting calendar"}}),
                None, "12 Events from the 2027 meeting calendar".into(), "News, new".into(),
                "Adds the Select Board, Planning Board and Board of Health meetings, one item each, as drafts with room and time filled in.".into(),
                None,
            ));
            if let Some((id, title, kind, status)) = find(cx.id("content", 3)) {
                approvals.push((
                    cx.id("approval", 2), agents[1], "content.trash", "delete", "POST",
                    format!("/api/v1/content/{id}/trash"),
                    None,
                    json!({"id": id.to_string()}),
                    Some(id), title, format!("{kind}, {}", status.replace('_', " ")),
                    "The meeting was cancelled on the town calendar. It has no registrations and one link from the news page.".into(),
                    None,
                ));
            }
            for (k, a) in approvals.iter().enumerate() {
                sqlx::query(
                    "INSERT INTO agent_approval (id, agent_id, operation, verb, method, uri, body, args,
                                                 target_type, target_id, target_label, summary, note, preview, created_at)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'content_item', $9, $10, $11, $12, $13, $14)",
                )
                .bind(a.0)
                .bind(a.1)
                .bind(a.2)
                .bind(a.3)
                .bind(a.4)
                .bind(&a.5)
                .bind(&a.6)
                .bind(&a.7)
                .bind(a.8.map(|u| u.to_string()))
                .bind(&a.9)
                .bind(&a.10)
                .bind(&a.11)
                .bind(&a.12)
                .bind(now - Duration::minutes(12 + 40 * k as i64))
                .execute(&cx.db)
                .await?;
                rows += 1;
            }

            // Agent calls: 30,000 over 90 days, a few hundred today.
            let tools_read = [
                "content.list",
                "content.get",
                "content.revisions.list",
                "agents.me",
            ];
            let tools_write = [
                "content.draft.save",
                "content.create",
                "content.suggestions.create",
                "content.transition",
            ];
            let mut w = cx
                .copy(
                    "agent_call",
                    &[
                        "id",
                        "at",
                        "agent_id",
                        "via",
                        "tool",
                        "write",
                        "args",
                        "target_type",
                        "target_id",
                        "result",
                        "status_code",
                        "error",
                        "duration_us",
                        "approval_id",
                        "approved_by",
                    ],
                )
                .await?;
            let n_calls: u64 = if cx.profile.content_items >= 10_000 {
                30_000
            } else {
                2_000
            };
            for c in 0..n_calls {
                // Agent 2 (link checker) reads a lot; agent 3 stopped when its token ran out.
                let k = match rng.below(10) {
                    0..=2 => 0,
                    3..=4 => 1,
                    5..=8 => 2,
                    _ => 3,
                };
                let at = if c < 400 {
                    now - Duration::seconds(rng.below(16 * 3600) as i64)
                } else if k == 3 {
                    now - Duration::days(5) - Duration::seconds(rng.below(80 * 86_400) as i64)
                } else {
                    now - Duration::seconds(rng.below(90 * 86_400) as i64)
                };
                let write = k != 2 && rng.chance(0.35);
                let tool = if write {
                    *rng.pick(&tools_write)
                } else {
                    *rng.pick(&tools_read)
                };
                let target =
                    (tool != "content.list" && tool != "agents.me").then(|| item(&mut rng));
                let roll = rng.below(100);
                let (result, code, approved) = match (k, write, roll) {
                    (_, false, 0..=1) => ("error", 500, false),
                    (_, false, _) => ("done", 200, false),
                    (0, true, 0..=59) => ("suggested", 201, false),
                    (0, true, 60..=79) => ("done", 200, true),
                    (0, true, 80..=89) => ("declined", 200, false),
                    (1, true, 0..=9) => ("waiting", 202, false),
                    (1, true, 10..=14) => ("denied", 403, false),
                    (_, true, 0..=2) => ("error", 422, false),
                    _ => ("done", 200, false),
                };
                w.uuid(v7(at, &mut rng))
                    .timestamp(at)
                    .uuid(agents[k])
                    .text(if k < 2 {
                        if approved { "approval" } else { "mcp" }
                    } else {
                        "http"
                    })
                    .text(tool)
                    .bool(write);
                w.null();
                match target {
                    Some(t) => {
                        w.text("content_item").text(&t.to_string());
                    }
                    None => {
                        w.null().null();
                    }
                }
                w.text(result).int(code);
                if result == "error" {
                    w.text("The item changed since it was read.");
                } else if result == "declined" {
                    w.text("Not the wording we use.");
                } else {
                    w.null();
                }
                w.int(800 + rng.below(9_000) as i64).null();
                if approved {
                    w.uuid(cx.id("editor", 0));
                } else {
                    w.null();
                }
                w.end_row().await?;
            }
            rows += w.finish().await?;

            // Audit events: 100,000 on the reference profile.
            let n_audit: u64 = if cx.profile.content_items >= 10_000 {
                100_000
            } else {
                cx.profile.content_items * 100
            };
            let mut w = cx
                .copy(
                    "audit_event",
                    &[
                        "id",
                        "at",
                        "actor_id",
                        "action",
                        "target_type",
                        "target_id",
                        "after",
                    ],
                )
                .await?;
            for e in 0..n_audit {
                let agent = rng.chance(0.3);
                let at = if e < 300 {
                    now - Duration::seconds(rng.below(20 * 3600) as i64)
                } else {
                    now - Duration::seconds(rng.below(180 * 86_400) as i64)
                };
                let (actor, (action, ttype)) = if agent {
                    let k = *rng.pick(&[0u64, 0, 0, 1, 1, 3]);
                    (agents[k as usize], pick(&mut rng, AGENT_ACTIONS))
                } else {
                    (
                        cx.id("editor", rng.below(editors)),
                        pick(&mut rng, PEOPLE_ACTIONS),
                    )
                };
                let target = match ttype {
                    "content_item" => item(&mut rng).to_string(),
                    "agent_approval" => cx.id("approval", rng.below(3)).to_string(),
                    "person" | "principal" => cx.id("editor", rng.below(editors)).to_string(),
                    "role" => cx.id("role", rng.below(4)).to_string(),
                    _ => v7(at, &mut rng).to_string(),
                };
                let after = match action {
                    "role.update" | "person.roles" => Some(json!({"changed": "permissions"})),
                    _ => None,
                };
                w.uuid(v7(at, &mut rng))
                    .timestamp(at)
                    .uuid(actor)
                    .text(action)
                    .text(ttype)
                    .text(&target);
                match &after {
                    Some(a) => w.json(a),
                    None => w.null(),
                };
                w.end_row().await?;
            }
            rows += w.finish().await?;

            // Someone whose account was removed: their principal stays, their person row is gone,
            // so the log shows "A removed person" with the bare mark.
            let removed = cx.id("removed", 0);
            sqlx::query(
                "INSERT INTO principal (id, kind) VALUES ($1, 'person') ON CONFLICT DO NOTHING",
            )
            .bind(removed)
            .execute(&cx.db)
            .await?;
            for (k, action) in ["content.save", "content.publish"].iter().enumerate() {
                // Days ago, so Home's latest changes name real people.
                let at = now - Duration::days(3) - Duration::minutes(k as i64);
                sqlx::query(
                    "INSERT INTO audit_event (id, at, actor_id, action, target_type, target_id)
                     VALUES ($1, $2, $3, $4, 'content_item', $5)",
                )
                .bind(v7(at, &mut rng))
                .bind(at)
                .bind(removed)
                .bind(action)
                .bind(cx.id("content", 4 + k as u64).to_string())
                .execute(&cx.db)
                .await?;
            }

            // An MCP client and its expired request: the consent page's sample.
            sqlx::query(
                "INSERT INTO oauth_client (id, name, uri, redirect_uris, created_at)
                 VALUES ('blc_reference', 'Claude', 'https://claude.ai', '{http://127.0.0.1:33418/callback}', $1)
                 ON CONFLICT (id) DO NOTHING",
            )
            .bind(now - Duration::days(3))
            .execute(&cx.db)
            .await?;
            sqlx::query(
                "INSERT INTO oauth_grant (id, client_id, redirect_uri, code_challenge, scope, status, expires_at, created_at)
                 VALUES ($1, 'blc_reference', 'http://127.0.0.1:33418/callback', 'seed', 'mcp', 'pending', $2, $3)
                 ON CONFLICT (id) DO NOTHING",
            )
            .bind(OAUTH_REQUEST)
            .bind(now - Duration::hours(1))
            .bind(now - Duration::hours(2))
            .execute(&cx.db)
            .await?;
            Ok(Outcome::Seeded(rows))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v7_ids_sort_by_time() {
        let mut r = Rng::new(3);
        let t = Utc::now();
        let a = v7(t, &mut r);
        let b = v7(t + Duration::milliseconds(1), &mut r);
        assert_eq!(a.get_version_num(), 7);
        assert!(a < b);
    }
}
