//! T10 Settings › Backups and environments: the schedule, recent backups (download, restore
//! after typing the site's name), production and staging, and "Copy production to staging".
//! See `crate::backups`.
use super::pages::{Frame, check_origin, done_of, frame, param};
use crate::AppState;
use crate::admin::content::fmt;
use crate::admin::gate::{self, SignedIn};
use crate::admin::settings::store;
use crate::backups::{
    self, Schedule,
    api::{keep_choices, schedule_choices},
};
use askama::Template;
use axum::{
    Form,
    body::Body,
    extract::{Path, RawQuery, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use baseline_ui::{Choice, Shell};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use std::collections::HashMap;
use uuid::Uuid;

pub const PATH: &str = "/admin/settings/backups-and-environments";

/// One backup in the list.
pub struct Row {
    pub id: Uuid,
    pub when: String,
    pub size: String,
    pub kind: &'static str,
    pub word: String,
    pub restorable: bool,
}

/// Restoring one backup: its name, what was typed and what was wrong.
pub struct Confirm {
    pub id: Uuid,
    pub when: String,
    pub typed: String,
    pub error: String,
}

/// An environment as T10 shows it.
pub struct Env {
    pub host: String,
    pub line: String,
}

#[derive(Template)]
#[template(path = "admin/settings/backups.html")]
struct BackupsPage {
    shell: Shell,
    f: Frame,
    schedules: Vec<Choice>,
    keep: Vec<Choice>,
    rows: Vec<Row>,
    confirm: Option<Confirm>,
    site_name: String,
    production: Env,
    staging: Option<Env>,
    /// Show the staging address and token fields.
    edit_staging: bool,
    staging_url: String,
    errors: HashMap<&'static str, String>,
    /// "Backups of Port Alder" on an install with several sites; empty otherwise.
    of_site: String,
}

/// "Today, 2:00 am", "Yesterday, 2:00 am", "Dec 2, 2:00 am".
fn when(at: DateTime<Utc>, now: DateTime<Utc>) -> String {
    if fmt::is_yesterday(at, now) {
        format!("Yesterday, {}", fmt::clock(at))
    } else {
        fmt::when(at, now)
    }
}

fn row(b: &backups::Backup, now: DateTime<Utc>) -> Row {
    let (kind, word) = match b.status.as_str() {
        "complete" => ("passed", "Complete".to_string()),
        "failed" => (
            "failed",
            if b.error.is_empty() {
                "Failed".to_string()
            } else {
                format!("Failed: {}", b.error)
            },
        ),
        _ => ("in-review", "Running".to_string()),
    };
    Row {
        id: b.id,
        when: when(b.started_at, now),
        size: if b.bytes > 0 {
            crate::media::human_size(b.bytes)
        } else {
            "–".into()
        },
        kind,
        word,
        restorable: b.status == "complete",
    }
}

struct Inputs {
    schedule: Option<Schedule>,
    confirm: Option<Confirm>,
    edit_staging: bool,
    staging_url: Option<String>,
    errors: HashMap<&'static str, String>,
}

async fn render(s: &AppState, f: Frame, i: Inputs, status: StatusCode) -> Response {
    let saved: Schedule = store::get(&s.db).await;
    let sched = i.schedule.unwrap_or(saved);
    let site = match crate::sites::id(&s.db).await {
        Ok(site) => site,
        Err(e) => return gate::internal(e),
    };
    let got = tokio::try_join!(
        backups::list(&s.db, site, 20),
        backups::environments(&s.db, site)
    );
    let (list, envs) = match got {
        Ok(v) => v,
        Err(e) => return gate::internal(e),
    };
    let now = Utc::now();
    let site = gate::site(s).await;
    let staging = envs.iter().find(|e| e.name == "staging");
    let staging_view = staging.map(|e| {
        let line = match e.last_status.as_str() {
            "running" => "For trying changes. Copying now…".to_string(),
            "failed" => format!("For trying changes. The last copy failed: {}", e.last_error),
            _ => match e.last_copied_at {
                Some(at) => format!("For trying changes. Last copied {}.", fmt::when(at, now)),
                None => "For trying changes. Not copied yet.".to_string(),
            },
        };
        Env {
            host: gate::band_host(&e.url),
            line,
        }
    });
    let page = BackupsPage {
        of_site: super::sync::of_site(s, "Backups").await,
        shell: f.shell.clone(),
        f,
        schedules: schedule_choices(&sched.schedule),
        keep: keep_choices(sched.keep_days),
        rows: list.iter().map(|b| row(b, now)).collect(),
        confirm: i.confirm,
        site_name: site.name,
        production: Env {
            host: site.host,
            line: format!("Live site. Version {}.", crate::routes::health::VERSION),
        },
        edit_staging: i.edit_staging || staging.is_none_or(|e| !e.has_token),
        staging_url: i
            .staging_url
            .unwrap_or_else(|| staging.map(|e| e.url.clone()).unwrap_or_default()),
        staging: staging_view.filter(|_| staging.is_some_and(|e| e.has_token)),
        errors: i.errors,
    };
    gate::render_status(status, &page)
}

fn inputs() -> Inputs {
    Inputs {
        schedule: None,
        confirm: None,
        edit_staging: false,
        staging_url: None,
        errors: HashMap::new(),
    }
}

pub async fn page(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    RawQuery(q): RawQuery,
) -> Response {
    let mut f = match frame(&s, &me, "Backups and environments", "").await {
        Ok(f) => f,
        Err(r) => return r,
    };
    f.notice = match done_of(&q).as_str() {
        "saved" => "Saved.",
        "restoring" => "Restoring in the background. The site is replaced when it finishes.",
        "copying" => "Copying production to staging in the background.",
        _ => "",
    }
    .into();
    let mut i = inputs();
    i.edit_staging = param(&q, "edit") == "staging";
    if let Ok(id) = param(&q, "restore").parse::<Uuid>() {
        let b: Option<DateTime<Utc>> = sqlx::query_scalar(
            "SELECT started_at FROM backup WHERE id = $1 AND status = 'complete'
                AND site_id = COALESCE($2::uuid, site_only())",
        )
        .bind(id)
        .bind(crate::sites::current())
        .fetch_optional(&s.db)
        .await
        .unwrap_or(None);
        match b {
            Some(at) => {
                i.confirm = Some(Confirm {
                    id,
                    when: when(at, Utc::now()),
                    typed: String::new(),
                    error: String::new(),
                })
            }
            None => return gate::not_found(),
        }
    }
    render(&s, f, i, StatusCode::OK).await
}

#[derive(Deserialize, Default)]
pub struct SaveForm {
    #[serde(default)]
    schedule: String,
    #[serde(default)]
    keep_days: String,
    #[serde(default)]
    staging_url: Option<String>,
    #[serde(default)]
    staging_token: Option<String>,
}

pub async fn save(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    headers: HeaderMap,
    Form(form): Form<SaveForm>,
) -> Response {
    if let Err(r) = check_origin(&headers, &s) {
        return r;
    }
    let mut f = match frame(&s, &me, "Backups and environments", "").await {
        Ok(f) => f,
        Err(r) => return r,
    };
    let v = Schedule {
        schedule: form.schedule.clone(),
        keep_days: form.keep_days.parse().unwrap_or(0),
    };
    let mut errors = HashMap::new();
    if let Err(m) = v.check() {
        errors.insert(
            if m.starts_with("schedule") {
                "schedule"
            } else {
                "keep_days"
            },
            "Choose one of the options.".to_string(),
        );
    }
    let url = form.staging_url.clone().unwrap_or_default();
    let token = form.staging_token.clone().unwrap_or_default();
    let staging_given = !url.trim().is_empty() || !token.trim().is_empty();
    if errors.is_empty()
        && staging_given
        && let Err(m) = match crate::sites::id(&s.db).await {
            Ok(site) => {
                backups::set_environment(
                    &s.db,
                    site,
                    s.auth.config.secret_key,
                    "staging",
                    &url,
                    Some(&token),
                )
                .await
            }
            Err(e) => Err(e.to_string()),
        }
    {
        {
            errors.insert(
                if m.contains("address") {
                    "staging_url"
                } else {
                    "staging_token"
                },
                m,
            );
        }
    }
    if errors.is_empty() {
        if let Err(e) = store::put(&s.db, &v, me.id).await {
            return gate::internal(e);
        }
        return gate::see_other(&format!("{PATH}?done=saved"));
    }
    f.error = "Nothing was saved. Fix this:".into();
    f.problems = ["schedule", "keep_days", "staging_url", "staging_token"]
        .iter()
        .filter_map(|k| errors.get(k).map(|m| ((*k).to_string(), m.clone())))
        .collect();
    let mut i = inputs();
    i.schedule = Some(v);
    i.edit_staging = staging_given;
    i.staging_url = form.staging_url;
    i.errors = errors;
    render(&s, f, i, StatusCode::UNPROCESSABLE_ENTITY).await
}

#[derive(Deserialize, Default)]
pub struct RestoreForm {
    #[serde(default)]
    confirm: String,
}

pub async fn restore(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    Form(form): Form<RestoreForm>,
) -> Response {
    if let Err(r) = check_origin(&headers, &s) {
        return r;
    }
    let mut f = match frame(&s, &me, "Backups and environments", "").await {
        Ok(f) => f,
        Err(r) => return r,
    };
    let at: Option<DateTime<Utc>> = match sqlx::query_scalar(
        "SELECT started_at FROM backup WHERE id = $1 AND status = 'complete'
            AND site_id = COALESCE($2::uuid, site_only())",
    )
    .bind(id)
    .bind(crate::sites::current())
    .fetch_optional(&s.db)
    .await
    {
        Ok(v) => v,
        Err(e) => return gate::internal(e),
    };
    let Some(at) = at else {
        return gate::not_found();
    };
    match backups::api::check_restore(&s, id, &form.confirm).await {
        Ok(()) => {
            let site = match crate::sites::id(&s.db).await {
                Ok(site) => site,
                Err(e) => return gate::internal(e),
            };
            if let Err(e) = backups::start_restore(&s.db, site, id, me.id).await {
                return gate::internal(e);
            }
            crate::checks::activity::log(
                &s.db,
                crate::checks::activity::Level::Warning,
                "Backups",
                &format!(
                    "{} started restoring the backup of {}.",
                    me.name,
                    when(at, Utc::now())
                ),
            )
            .await;
            gate::see_other(&format!("{PATH}?done=restoring"))
        }
        Err(_) => {
            let name = gate::site(&s).await.name;
            let error = format!("Type the site’s name, {name}, exactly to restore.");
            f.error = "Nothing was restored. Fix this:".into();
            f.problems = vec![("confirm".into(), error.clone())];
            let mut i = inputs();
            i.confirm = Some(Confirm {
                id,
                when: when(at, Utc::now()),
                typed: form.confirm,
                error,
            });
            render(&s, f, i, StatusCode::UNPROCESSABLE_ENTITY).await
        }
    }
}

pub async fn copy(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = check_origin(&headers, &s) {
        return r;
    }
    let mut f = match frame(&s, &me, "Backups and environments", "").await {
        Ok(f) => f,
        Err(r) => return r,
    };
    let site = match crate::sites::id(&s.db).await {
        Ok(site) => site,
        Err(e) => return gate::internal(e),
    };
    let ready: Option<bool> = sqlx::query_scalar(
        "SELECT token_enc IS NOT NULL FROM environment WHERE name = 'staging' AND site_id = $1",
    )
    .bind(site)
    .fetch_optional(&s.db)
    .await
    .unwrap_or(None);
    if ready != Some(true) {
        f.error = "Add staging’s address and an API token first.".into();
        return render(&s, f, inputs(), StatusCode::UNPROCESSABLE_ENTITY).await;
    }
    if let Err(e) = backups::start_copy(&s.db, site, "staging", true).await {
        return gate::internal(e);
    }
    crate::checks::activity::log(
        &s.db,
        crate::checks::activity::Level::Info,
        "Environments",
        &format!("{} started copying production to staging.", me.name),
    )
    .await;
    gate::see_other(&format!("{PATH}?done=copying"))
}

/// A backup's `.tar.gz`, streamed from the store.
pub async fn download(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    Path(id): Path<Uuid>,
) -> Response {
    if let Err(r) = frame(&s, &me, "Backups and environments", "").await {
        return r;
    }
    let row: Option<(String, DateTime<Utc>)> = match sqlx::query_as(
        "SELECT store_key, started_at FROM backup WHERE id = $1 AND status = 'complete'
            AND site_id = COALESCE($2::uuid, site_only())",
    )
    .bind(id)
    .bind(crate::sites::current())
    .fetch_optional(&s.db)
    .await
    {
        Ok(r) => r,
        Err(e) => return gate::internal(e),
    };
    let Some((key, at)) = row else {
        return gate::not_found();
    };
    let body = match backups::store().open(&key).await {
        Ok(backups::Download::File(path)) => match tokio::fs::File::open(&path).await {
            Ok(file) => Body::from_stream(stream(file)),
            Err(_) => return gate::not_found(),
        },
        Ok(backups::Download::Bytes(b)) => Body::from(b),
        Err(e) => return gate::internal(e),
    };
    let name = format!(
        "attachment; filename=\"backup-{}.tar.gz\"",
        at.format("%Y-%m-%d-%H%M")
    );
    let mut r = body.into_response();
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/gzip"),
    );
    if let Ok(v) = HeaderValue::from_str(&name) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

/// A file as a stream of 256 KiB chunks.
fn stream(
    file: tokio::fs::File,
) -> impl futures_util::Stream<Item = std::io::Result<axum::body::Bytes>> {
    futures_util::stream::unfold(file, |mut file| async move {
        use tokio::io::AsyncReadExt;
        let mut buf = vec![0u8; 256 * 1024];
        match file.read(&mut buf).await {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok(axum::body::Bytes::from(buf)), file))
            }
            Err(e) => Some((Err(e), file)),
        }
    })
}
