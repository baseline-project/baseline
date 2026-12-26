//! H01 Home: what is waiting on me, my drafts, what changed lately, and the site checks.
use crate::AppState;
use crate::admin::gate::{self, SignedIn};
use crate::checks::status;
use crate::fmt::{self, Names};
use crate::permissions;
use askama::Template;
use axum::{extract::State, response::Response};
use baseline_ui::Shell;
use chrono::{DateTime, Utc};
use uuid::Uuid;

pub struct Waiting {
    pub agent: bool,
    pub who: String,
    pub what: String,
    pub title: String,
    pub sub: String,
    pub href: String,
    pub action: &'static str,
}

pub struct Draft {
    pub title: String,
    pub href: String,
    pub type_label: String,
    /// The mark's kind and the words (`fmt::item_status`): a page may be live under the draft.
    pub status: (&'static str, String),
    pub when: String,
}

pub struct Change {
    pub agent: bool,
    pub who: String,
    pub verb: String,
    pub title: String,
    pub href: String,
    pub when: String,
}

pub struct CheckLine {
    pub count: String,
    pub name: &'static str,
    pub kind: &'static str,
    pub href: String,
    pub link_label: &'static str,
}

#[derive(Template)]
#[template(path = "admin/home/home.html")]
struct HomePage {
    shell: Shell,
    waiting: Vec<Waiting>,
    waiting_count: i64,
    drafts: Vec<Draft>,
    drafts_count: i64,
    changes: Vec<Change>,
    checks: Vec<CheckLine>,
    others_pass: bool,
    show_checks: bool,
    last_run: String,
    unread: i64,
}

type ReviewRow = (Uuid, String, String, Option<Uuid>, Option<DateTime<Utc>>);
type ApprovalRow = (Uuid, String, String, String, String, DateTime<Utc>);
/// (id, title, type, saved, live)
type DraftRow = (Uuid, String, String, DateTime<Utc>, bool);
type AuditRow = (Uuid, String, String, String, Option<String>, DateTime<Utc>);

fn verb(action: &str) -> &'static str {
    match action {
        "content.create" => "created",
        "content.save" | "content.edit" => "edited",
        "content.submit" => "sent for review",
        "content.return" => "sent back",
        "content.publish" => "published",
        "content.schedule" => "scheduled",
        crate::content::items::SCHEDULE_FAILED => "could not publish on time",
        "content.unschedule" => "unscheduled",
        "content.unpublish" => "unpublished",
        "content.archive" => "archived",
        "content.unarchive" => "brought back",
        "content.trash" => "moved to the trash",
        "content.untrash" => "restored",
        "content.restore_revision" => "restored an old version of",
        "content.accept_suggestion" => "accepted a suggested change to",
        "content.change_path" => "changed the address of",
        _ => "changed",
    }
}

pub async fn page(State(s): State<AppState>, SignedIn(me): SignedIn) -> Response {
    let can_review = me.can(permissions::CONTENT_REVIEW);
    let can_agents = me.can(permissions::AGENTS_REVIEW);
    let can_content = me.can(permissions::CONTENT_VIEW);
    let can_reports = me.can(permissions::REPORTS_VIEW);
    let db = &s.db;
    let site = crate::sites::current();
    let reviews = async {
        if !can_review {
            return Ok::<_, sqlx::Error>((Vec::new(), 0));
        }
        let rows: Vec<ReviewRow> = crate::timing::db(
            sqlx::query_as(
                "SELECT i.id, i.title, coalesce(t.label, i.type), coalesce(e.actor_id, i.updated_by),
                        coalesce(e.at, i.updated_at)
                   FROM content_item i
                   LEFT JOIN content_type t ON t.machine_name = i.type AND t.site_id = i.site_id
                   LEFT JOIN LATERAL (
                        SELECT actor_id, at FROM audit_event
                         WHERE target_type = 'content_item' AND target_id = i.id::text
                           AND action = 'content.submit'
                         ORDER BY at DESC LIMIT 1) e ON true
                  WHERE i.site_id = COALESCE($2::uuid, site_only()) AND i.status = 'in_review'
                    AND i.trashed_at IS NULL AND e.actor_id IS DISTINCT FROM $1
                  ORDER BY i.updated_at DESC, i.id DESC LIMIT 5"
            )
            .bind(me.id)
            .bind(site)
            .fetch_all(db),
        )
        .await?;
        let n: i64 = crate::timing::db(
            sqlx::query_scalar(
                "SELECT coalesce(sum(n), 0)::bigint FROM content_status_count
                  WHERE site_id = COALESCE($1::uuid, site_only()) AND bucket = 'in_review'",
            )
            .bind(site)
            .fetch_one(db),
        )
        .await?;
        Ok((rows, n))
    };
    let approvals = async {
        if !can_agents {
            return Ok::<_, sqlx::Error>((Vec::new(), 0));
        }
        let rows: Vec<ApprovalRow> = crate::timing::db(
            sqlx::query_as(
                "SELECT ap.id, a.name, ap.verb, ap.target_label, ap.summary, ap.created_at
                   FROM agent_approval ap JOIN agent a ON a.id = ap.agent_id
                  WHERE ap.status = 'pending' AND ap.site_id = COALESCE($1::uuid, site_only())
                  ORDER BY ap.created_at DESC LIMIT 5",
            )
            .bind(site)
            .fetch_all(db),
        )
        .await?;
        let n: i64 = crate::timing::db(
            sqlx::query_scalar(
                "SELECT count(*) FROM agent_approval
                  WHERE status = 'pending' AND site_id = COALESCE($1::uuid, site_only())",
            )
            .bind(site)
            .fetch_one(db),
        )
        .await?;
        Ok((rows, n))
    };
    let drafts = async {
        if !can_content {
            return Ok::<_, sqlx::Error>((Vec::new(), 0));
        }
        let rows: Vec<DraftRow> = crate::timing::db(
            sqlx::query_as(
                "SELECT i.id, i.title, coalesce(t.label, i.type), i.updated_at,
                        i.published_revision_id IS NOT NULL
                   FROM content_item i LEFT JOIN content_type t ON t.machine_name = i.type AND t.site_id = i.site_id
                  WHERE i.site_id = COALESCE($2::uuid, site_only()) AND i.created_by = $1
                    AND i.status = 'draft' AND i.trashed_at IS NULL
                  ORDER BY i.updated_at DESC, i.id DESC LIMIT 5"
            )
            .bind(me.id)
            .bind(site)
            .fetch_all(db),
        )
        .await?;
        let n: i64 = crate::timing::db(
            sqlx::query_scalar(
                "SELECT count(*) FROM content_item
                  WHERE site_id = COALESCE($2::uuid, site_only()) AND created_by = $1
                    AND status = 'draft' AND trashed_at IS NULL",
            )
            .bind(me.id)
            .bind(site)
            .fetch_one(db),
        )
        .await?;
        Ok((rows, n))
    };
    let changes = async {
        if !can_content {
            return Ok::<_, sqlx::Error>(Vec::new());
        }
        // One site: every content event is its own (and no condition keeps v1's plan).
        let one_site = !crate::sites::several(db).await?;
        // The title by the item's key: joining on `i.id::text` read every item on each load.
        let sql = format!(
            "SELECT e.actor_id, e.action, e.target_type, e.target_id,
                    CASE WHEN e.target_type = 'content_item' AND e.target_id ~* '^[0-9a-f-]{{36}}$'
                         THEN (SELECT i.title FROM content_item i WHERE i.id = e.target_id::uuid)
                    END,
                    e.at
               FROM audit_event e
              WHERE e.action LIKE 'content.%' AND e.action <> 'content.save'
                AND ($1::uuid IS NULL OR true) {}
              ORDER BY e.id DESC LIMIT 6",
            if one_site {
                ""
            } else {
                "AND e.site_id = COALESCE($1::uuid, site_only())"
            }
        );
        crate::timing::db(sqlx::query_as::<_, AuditRow>(&sql).bind(site).fetch_all(db)).await
    };
    let checks = async {
        if !can_reports {
            return Ok::<_, sqlx::Error>(Vec::new());
        }
        status::checks(db).await
    };
    let last_run = async {
        crate::timing::db(
            sqlx::query_as::<_, (String, DateTime<Utc>)>(
                "SELECT task, last_run_at FROM ops_schedule
                  WHERE task IN ('links.check', 'pdf.check', 'axe.scan') AND last_run_at > '-infinity'
                  ORDER BY last_run_at DESC LIMIT 1",
            )
            .fetch_optional(db),
        )
        .await
    };
    let unread = crate::notifications::unread(db, me.id);
    let result = tokio::try_join!(
        reviews, approvals, drafts, changes, checks, last_run, unread
    );
    let (
        (reviews, n_reviews),
        (approvals, n_approvals),
        (drafts, n_drafts),
        changes,
        checks,
        last_run,
        unread,
    ) = match result {
        Ok(v) => v,
        Err(e) => return gate::internal(e),
    };
    let mut ids: Vec<Uuid> = reviews.iter().filter_map(|r| r.3).collect();
    ids.extend(changes.iter().map(|c| c.0));
    let names = match Names::load(db, &ids).await {
        Ok(n) => n,
        Err(e) => return gate::internal(e),
    };
    let now = Utc::now();
    let untitled = |t: &str| {
        if t.trim().is_empty() {
            "Untitled".to_string()
        } else {
            t.to_string()
        }
    };
    let mut waiting: Vec<Waiting> = reviews
        .iter()
        .map(|(id, title, type_label, who, at)| Waiting {
            agent: who.is_some_and(|w| names.agent(w)),
            who: who.map_or("Someone".into(), |w| names.name(w)),
            what: "asked you to review".into(),
            title: untitled(title),
            sub: match at {
                Some(at) => format!("{type_label}, sent {}", sent(*at, now)),
                None => type_label.clone(),
            },
            href: format!("/admin/content/{id}/edit"),
            action: "Review",
        })
        .collect();
    waiting.extend(
        approvals
            .iter()
            .map(|(id, agent, verb, target, summary, at)| Waiting {
                agent: true,
                who: agent.clone(),
                what: format!("wants to {verb}"),
                title: if target.is_empty() {
                    "a change".into()
                } else {
                    target.clone()
                },
                sub: if summary.is_empty() {
                    format!("Waiting {}", sent(*at, now))
                } else {
                    format!("{summary}, waiting {}", sent(*at, now))
                },
                href: format!("/admin/people/waiting-for-approval?show={id}#req-{id}"),
                action: "See changes",
            }),
    );
    let attention: Vec<&status::Check> = checks.iter().filter(|c| c.needs_attention()).collect();
    let page = HomePage {
        shell: gate::shell(&s, &me).await,
        waiting_count: n_reviews + n_approvals,
        waiting,
        drafts_count: n_drafts,
        drafts: drafts
            .into_iter()
            .map(|(id, title, type_label, at, live)| Draft {
                status: fmt::item_status("draft", live, None, now),
                title: untitled(&title),
                href: format!("/admin/content/{id}/edit"),
                type_label,
                when: if (now - at).num_hours() < 24 {
                    format!("Saved {}", fmt::ago(at, now).to_lowercase())
                } else {
                    fmt::day(at, now)
                },
            })
            .collect(),
        changes: changes
            .into_iter()
            .map(
                |(actor, action, target_type, target_id, title, at)| Change {
                    agent: names.agent(actor),
                    // Kept under the person who scheduled it, who did nothing wrong.
                    who: if action == crate::content::items::SCHEDULE_FAILED {
                        "The scheduler".into()
                    } else {
                        names.name(actor)
                    },
                    verb: verb(&action).into(),
                    title: title
                        .map(|t| untitled(&t))
                        .unwrap_or_else(|| "a page".into()),
                    href: if target_type == "content_item" {
                        format!("/admin/content/{target_id}/edit")
                    } else {
                        String::new()
                    },
                    when: fmt::ago(at, now),
                },
            )
            .collect(),
        others_pass: attention.len() < checks.len(),
        show_checks: can_reports,
        checks: attention
            .iter()
            .map(|c| CheckLine {
                count: c.count.map(fmt::num).unwrap_or_default(),
                name: c.name,
                kind: c.kind,
                href: c.href.clone(),
                link_label: if c.count.is_some() {
                    "See list"
                } else {
                    c.link_label
                },
            })
            .collect(),
        last_run: match last_run {
            Some((task, at)) => format!(
                "Last run {} by {}",
                fmt::when(at, now)
                    .replace("Today, ", "")
                    .to_uppercase_first(),
                match task.as_str() {
                    "links.check" => "Link checker",
                    "pdf.check" => "PDF check",
                    _ => "Accessibility scan",
                }
            ),
            None => "Checks run nightly from 2:00 am.".into(),
        },
        unread,
    };
    gate::render(&page)
}

/// "9:40 AM" today, "yesterday", else "Nov 28".
fn sent(at: DateTime<Utc>, now: DateTime<Utc>) -> String {
    if fmt::is_today(at, now) {
        fmt::clock(at)
    } else if fmt::is_yesterday(at, now) {
        "yesterday".into()
    } else {
        fmt::day(at, now)
    }
}

trait UpperFirst {
    fn to_uppercase_first(&self) -> String;
}

impl UpperFirst for String {
    fn to_uppercase_first(&self) -> String {
        let mut c = self.chars();
        match c.next() {
            Some(f) => f.to_uppercase().chain(c).collect(),
            None => String::new(),
        }
    }
}
