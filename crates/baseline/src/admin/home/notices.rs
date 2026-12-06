//! H03 Notifications: today's and earlier, unread marked, each with its one action. Opening
//! one (its button is a small form) marks it read and goes where it points.
use crate::AppState;
use crate::admin::content::fmt;
use crate::admin::gate::{self, SignedIn};
use crate::notifications;
use askama::Template;
use axum::{
    extract::{Path, State},
    http::HeaderMap,
    response::Response,
};
use baseline_ui::{Crumb, Shell};
use chrono::Utc;
use uuid::Uuid;

pub struct Notice {
    pub id: Uuid,
    pub icon: &'static str,
    pub title: String,
    pub body: String,
    pub when: String,
    pub unread: bool,
    pub action: String,
}

pub struct Day {
    pub label: &'static str,
    pub items: Vec<Notice>,
}

#[derive(Template)]
#[template(path = "admin/home/notifications.html")]
struct NoticesPage {
    shell: Shell,
    days: Vec<Day>,
    unread: i64,
    done: bool,
}

pub async fn page(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    axum::extract::RawQuery(q): axum::extract::RawQuery,
) -> Response {
    let (list, unread) = match tokio::try_join!(
        notifications::list(&s.db, me.id, 50),
        notifications::unread(&s.db, me.id)
    ) {
        Ok(v) => v,
        Err(e) => return gate::internal(e),
    };
    let now = Utc::now();
    let mut today = Vec::new();
    let mut earlier = Vec::new();
    for n in list {
        let is_today = fmt::is_today(n.created_at, now);
        let when = if is_today {
            fmt::clock(n.created_at)
        } else if fmt::is_yesterday(n.created_at, now) {
            "Yesterday".into()
        } else {
            fmt::day(n.created_at, now)
        };
        let item = Notice {
            id: n.id,
            icon: super::kind_icon(&n.kind),
            unread: n.read_at.is_none(),
            when: if n.read_at.is_none() {
                format!("Unread, {when}")
            } else {
                when
            },
            title: n.title,
            body: n.body,
            action: n.action,
        };
        if is_today {
            today.push(item);
        } else {
            earlier.push(item);
        }
    }
    let days = [("Today", today), ("Earlier", earlier)]
        .into_iter()
        .filter(|(_, v)| !v.is_empty())
        .map(|(label, items)| Day { label, items })
        .collect();
    gate::render(&NoticesPage {
        shell: gate::shell(&s, &me).await.crumbs(vec![
            Crumb::link("Home", "/admin"),
            Crumb::here("Notifications"),
        ]),
        days,
        unread,
        done: q.as_deref() == Some("done=read"),
    })
}

pub async fn read_all(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &s) {
        return r;
    }
    if let Err(e) = notifications::mark_read(&s.db, me.id, None).await {
        return gate::internal(e);
    }
    gate::see_other("/admin/notifications?done=read")
}

pub async fn open(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &s) {
        return r;
    }
    let href: Option<String> = match crate::timing::db(
        // Another site's notification is not found here.
        sqlx::query_scalar(&format!(
            "UPDATE notification SET read_at = coalesce(read_at, now())
              WHERE id = $3 AND principal_id = $1 AND {} RETURNING href",
            notifications::here()
        ))
        .bind(me.id)
        .bind(crate::sites::current())
        .bind(id)
        .fetch_optional(&s.db),
    )
    .await
    {
        Ok(h) => h,
        Err(e) => return gate::internal(e),
    };
    match href.and_then(|h| gate::safe_next(&h)) {
        Some(h) => gate::see_other(&h),
        None => gate::not_found(),
    }
}
