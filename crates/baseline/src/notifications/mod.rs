//! Notifications (H03): reviews, mentions, agent requests and failed checks, stored per person
//! with read and unread.
//!
//! They are made from events, not by the code that causes them:
//!
//! - [`sweep`] (a job every 20 seconds) reads new `audit_event` rows and new `agent_approval`
//!   rows since its cursor (both have time-ordered ids) and writes one row per person who
//!   should hear about each: a submit for review goes to everyone who can review; a return or a
//!   publish goes to the author; an `@Name` in a submit note goes to that person; an agent's
//!   request goes to everyone who can review agents.
//! - Checks call [`notify_permission`] when they find something (the link checker, the PDF
//!   check, the accessibility scan).
//!
//! `source_key` is unique per person, so a sweep that runs twice writes nothing twice.
use crate::auth::permissions;
use crate::jobs::Handlers;
use serde_json::Value;
use sqlx::{PgExecutor, PgPool};
use uuid::Uuid;

pub const SWEEP_JOB: &str = "notifications.sweep";

pub fn handlers(h: Handlers) -> Handlers {
    h.on(SWEEP_JOB, |db, _| {
        Box::pin(async move {
            sweep(&db).await?;
            Ok(())
        })
    })
}

/// A notification to write.
#[derive(Clone, Debug)]
pub struct New<'a> {
    pub kind: &'a str,
    pub title: String,
    pub body: String,
    pub href: String,
    pub action: &'a str,
    pub actor: Option<Uuid>,
    pub source_key: String,
}

/// Writes `n` for each of `to` (skipping ones they already have). Returns rows written.
pub async fn notify<'e>(db: impl PgExecutor<'e>, to: &[Uuid], n: &New<'_>) -> sqlx::Result<u64> {
    if to.is_empty() {
        return Ok(0);
    }
    let ids: Vec<Uuid> = to.iter().map(|_| Uuid::now_v7()).collect();
    let r = sqlx::query(
        "INSERT INTO notification (id, principal_id, kind, title, body, href, action, actor_id, source_key, site_id)
         SELECT i, p, $3, $4, $5, $6, $7, $8, $9, $10 FROM unnest($1::uuid[], $2::uuid[]) AS u(i, p)
         ON CONFLICT (principal_id, source_key) DO NOTHING",
    )
    .bind(&ids)
    .bind(to)
    .bind(n.kind)
    .bind(&n.title)
    .bind(&n.body)
    .bind(&n.href)
    .bind(n.action)
    .bind(n.actor)
    .bind(&n.source_key)
    .bind(crate::sites::current())
    .execute(db)
    .await?;
    Ok(r.rows_affected())
}

/// Active people whose roles on this site include `permission` (or everything).
pub async fn people_with<'e>(db: impl PgExecutor<'e>, permission: &str) -> sqlx::Result<Vec<Uuid>> {
    let area = format!("{}.*", permission.split('.').next().unwrap_or(""));
    sqlx::query_scalar(
        "SELECT DISTINCT pe.id FROM person pe
           JOIN principal_role pr ON pr.principal_id = pe.id
           JOIN role r ON r.id = pr.role_id
          WHERE pe.status = 'active' AND pr.site_id = COALESCE($3, site_only())
            AND ($1 = ANY (r.permissions) OR '*' = ANY (r.permissions) OR $2 = ANY (r.permissions))",
    )
    .bind(permission)
    .bind(area)
    .bind(crate::sites::current())
    .fetch_all(db)
    .await
}

/// Notifies everyone who has `permission`.
pub async fn notify_permission(db: &PgPool, permission: &str, n: &New<'_>) -> sqlx::Result<u64> {
    let to = people_with(db, permission).await?;
    notify(db, &to, n).await
}

async fn cursor(db: &PgPool, source: &str) -> sqlx::Result<Option<Uuid>> {
    let id: Option<String> =
        sqlx::query_scalar("SELECT last_id FROM notification_cursor WHERE source = $1")
            .bind(source)
            .fetch_optional(db)
            .await?;
    Ok(id.and_then(|s| Uuid::parse_str(&s).ok()))
}

async fn set_cursor(db: &PgPool, source: &str, id: Uuid) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO notification_cursor (source, last_id, last_at) VALUES ($1, $2, now())
         ON CONFLICT (source) DO UPDATE SET last_id = excluded.last_id, last_at = now()",
    )
    .bind(source)
    .bind(id.to_string())
    .execute(db)
    .await?;
    Ok(())
}

type AuditRow = (
    Uuid,
    Uuid,
    String,
    String,
    Option<Value>,
    String,
    String,
    Uuid,
    String,
);

/// Names `@Dana`, `@Dana Okafor`: people whose name starts with the words after an `@`.
fn mentioned<'a>(text: &str, people: &'a [(Uuid, String)]) -> Vec<&'a Uuid> {
    let mut out = Vec::new();
    for (i, _) in text.match_indices('@') {
        let after = &text[i + 1..];
        let mut best: Option<(&Uuid, usize)> = None;
        for (id, name) in people {
            if name.is_empty() {
                continue;
            }
            let first = name.split_whitespace().next().unwrap_or(name);
            for candidate in [name.as_str(), first] {
                let n = candidate.len();
                if after.len() >= n
                    && after[..n].eq_ignore_ascii_case(candidate)
                    && after[n..]
                        .chars()
                        .next()
                        .is_none_or(|c| !c.is_alphanumeric())
                    && best.is_none_or(|(_, len)| n > len)
                {
                    best = Some((id, n));
                }
            }
        }
        if let Some((id, _)) = best
            && !out.contains(&id)
        {
            out.push(id);
        }
    }
    out
}

/// Reads new events and writes their notifications. Returns rows written.
pub async fn sweep(db: &PgPool) -> anyhow::Result<u64> {
    let mut written = 0;
    // First run: start from now, not from the beginning of time.
    let since = match cursor(db, "audit").await? {
        Some(c) => c,
        None => {
            let last: Option<Uuid> =
                sqlx::query_scalar("SELECT id FROM audit_event ORDER BY id DESC LIMIT 1")
                    .fetch_optional(db)
                    .await?;
            let c = last.unwrap_or(Uuid::nil());
            set_cursor(db, "audit", c).await?;
            c
        }
    };
    let rows: Vec<AuditRow> = sqlx::query_as(
        "SELECT e.id, e.actor_id, e.action, e.target_id, e.after,
                coalesce(i.title, ''), coalesce(t.label, i.type, ''), coalesce(i.created_by, e.actor_id),
                coalesce(NULLIF(pe.name, ''), pe.email, a.name, 'Someone')
           FROM audit_event e
           LEFT JOIN content_item i ON e.target_type = 'content_item' AND i.id::text = e.target_id
           LEFT JOIN content_type t ON t.machine_name = i.type AND t.site_id = i.site_id
           LEFT JOIN person pe ON pe.id = e.actor_id
           LEFT JOIN agent a ON a.id = e.actor_id
          WHERE e.id > $1 AND e.action IN ('content.submit', 'content.return', 'content.publish')
          ORDER BY e.id LIMIT 500",
    )
    .bind(since)
    .fetch_all(db)
    .await?;
    let reviewers = if rows.iter().any(|r| r.2 == "content.submit") {
        people_with(db, permissions::CONTENT_REVIEW).await?
    } else {
        Vec::new()
    };
    let people: Vec<(Uuid, String)> = if rows.iter().any(|r| {
        r.4.as_ref()
            .and_then(|a| a["message"].as_str())
            .is_some_and(|m| m.contains('@'))
    }) {
        sqlx::query_as("SELECT id, name FROM person WHERE status = 'active'")
            .fetch_all(db)
            .await?
    } else {
        Vec::new()
    };
    let mut last = None;
    for (id, actor, action, target, after, title, type_label, author, actor_name) in &rows {
        last = Some(*id);
        let title = if title.trim().is_empty() {
            "Untitled"
        } else {
            title
        };
        let note = after
            .as_ref()
            .and_then(|a| a["message"].as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let href = format!("/admin/content/{target}/edit");
        match action.as_str() {
            "content.submit" => {
                let to: Vec<Uuid> = reviewers.iter().copied().filter(|p| p != actor).collect();
                let body = if note.is_empty() {
                    format!("{type_label}.")
                } else {
                    format!("{type_label}. Their note: \"{note}\"")
                };
                written += notify(
                    db,
                    &to,
                    &New {
                        kind: "review",
                        title: format!("{actor_name} asked you to review {title}"),
                        body,
                        href: href.clone(),
                        action: "Review",
                        actor: Some(*actor),
                        source_key: format!("audit:{id}"),
                    },
                )
                .await?;
                let named: Vec<Uuid> = mentioned(&note, &people)
                    .into_iter()
                    .copied()
                    .filter(|p| p != actor)
                    .collect();
                written += notify(
                    db,
                    &named,
                    &New {
                        kind: "mention",
                        title: format!("{actor_name} mentioned you in {title}"),
                        body: format!("\"{note}\""),
                        href,
                        action: "Open page",
                        actor: Some(*actor),
                        source_key: format!("mention:{id}"),
                    },
                )
                .await?;
            }
            "content.return" | "content.publish" if author != actor => {
                let (verb, body) = if action == "content.return" {
                    (
                        "sent back",
                        if note.is_empty() {
                            format!("{type_label}. It needs changes before it can go live.")
                        } else {
                            format!("{type_label}. Their note: \"{note}\"")
                        },
                    )
                } else {
                    (
                        "published",
                        format!("{type_label}. Visitors can see it now."),
                    )
                };
                written += notify(
                    db,
                    &[*author],
                    &New {
                        kind: "review",
                        title: format!("{actor_name} {verb} {title}"),
                        body,
                        href,
                        action: "Open page",
                        actor: Some(*actor),
                        source_key: format!("audit:{id}"),
                    },
                )
                .await?;
            }
            _ => {}
        }
    }
    if let Some(l) = last {
        set_cursor(db, "audit", l).await?;
    }
    written += sweep_approvals(db).await?;
    Ok(written)
}

async fn sweep_approvals(db: &PgPool) -> anyhow::Result<u64> {
    let since = match cursor(db, "approvals").await? {
        Some(c) => c,
        None => Uuid::nil(),
    };
    let rows: Vec<(Uuid, Uuid, String, String, String, String)> = sqlx::query_as(
        "SELECT ap.id, ap.agent_id, a.name, ap.verb, ap.target_label, ap.summary
           FROM agent_approval ap JOIN agent a ON a.id = ap.agent_id
          WHERE ap.id > $1 AND ap.status = 'pending' ORDER BY ap.id LIMIT 200",
    )
    .bind(since)
    .fetch_all(db)
    .await?;
    if rows.is_empty() {
        return Ok(0);
    }
    let to = people_with(db, permissions::AGENTS_REVIEW).await?;
    let mut written = 0;
    for (id, agent, name, verb, target, summary) in &rows {
        let what = if target.is_empty() {
            "a change".to_string()
        } else {
            target.clone()
        };
        written += notify(
            db,
            &to,
            &New {
                kind: "agent",
                title: format!("{name} wants to {verb} {what}"),
                body: if summary.is_empty() {
                    "Waiting for your approval.".into()
                } else {
                    format!("{summary}. Waiting for your approval.")
                },
                href: format!("/admin/people/waiting-for-approval?show={id}#req-{id}"),
                action: "See changes",
                actor: Some(*agent),
                source_key: format!("approval:{id}"),
            },
        )
        .await?;
    }
    if let Some((id, ..)) = rows.last() {
        set_cursor(db, "approvals", *id).await?;
    }
    Ok(written)
}

/// Unread count for the band and Home.
pub async fn unread(db: &PgPool, me: Uuid) -> sqlx::Result<i64> {
    crate::timing::db(
        sqlx::query_scalar(
            "SELECT count(*) FROM notification WHERE principal_id = $1 AND read_at IS NULL",
        )
        .bind(me)
        .fetch_one(db),
    )
    .await
}

/// Marks one (or, with `None`, all) of `me`'s notifications read.
pub async fn mark_read(db: &PgPool, me: Uuid, id: Option<Uuid>) -> sqlx::Result<u64> {
    let r = crate::timing::db(
        sqlx::query(
            "UPDATE notification SET read_at = now()
              WHERE principal_id = $1 AND read_at IS NULL AND ($2::uuid IS NULL OR id = $2)",
        )
        .bind(me)
        .bind(id)
        .execute(db),
    )
    .await?;
    Ok(r.rows_affected())
}

/// One notification as the list shows it.
#[derive(Clone, Debug, sqlx::FromRow, serde::Serialize)]
pub struct Item {
    pub id: Uuid,
    pub kind: String,
    pub title: String,
    pub body: String,
    pub href: String,
    pub action: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub read_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// `me`'s newest notifications.
pub async fn list(db: &PgPool, me: Uuid, limit: i64) -> sqlx::Result<Vec<Item>> {
    crate::timing::db(
        sqlx::query_as(
            "SELECT id, kind, title, body, href, action, created_at, read_at FROM notification
              WHERE principal_id = $1 ORDER BY created_at DESC, id DESC LIMIT $2",
        )
        .bind(me)
        .bind(limit)
        .fetch_all(db),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mentions_find_the_longest_name() {
        let a = Uuid::from_u128(1);
        let b = Uuid::from_u128(2);
        let people = vec![(a, "Dana Okafor".to_string()), (b, "Dan Wu".to_string())];
        assert_eq!(mentioned("@Dana, can you confirm?", &people), vec![&a]);
        assert_eq!(
            mentioned("ask @dan wu and @Dana Okafor", &people),
            vec![&b, &a]
        );
        assert!(mentioned("email me at x@y.z", &people).is_empty());
    }
}
