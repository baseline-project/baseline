//! T09 Settings › Configuration sync: compare this site with the config folder, export to it,
//! import from it, download it as a `.tar.gz`. See `crate::configsync`.
use super::pages::{Frame, check_origin, done_of, frame, param};
use crate::AppState;
use crate::admin::gate::{self, SignedIn};
use crate::configsync::{self, Change, Diff, Field, Scope, Side};
use askama::Template;
use axum::{
    extract::{RawQuery, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use baseline_ui::Shell;

pub const PATH: &str = "/admin/settings/configuration-sync";

/// One thing that differs.
pub struct Row {
    /// The mark kind and its word.
    pub kind: &'static str,
    pub word: &'static str,
    pub label: String,
    pub side: &'static str,
    pub fields: Vec<Field>,
}

#[derive(Template)]
#[template(path = "admin/settings/sync.html")]
struct SyncPage {
    shell: Shell,
    f: Frame,
    has_files: bool,
    rows: Vec<Row>,
    summary: String,
    export_words: String,
    import_words: String,
    notes: Vec<String>,
    /// "Configuration of Port Alder" on an install with several sites; empty otherwise.
    of_site: String,
}

/// "<what> of <site>" when the install runs more than one site, so the page says which one.
pub(super) async fn of_site(s: &AppState, what: &str) -> String {
    if crate::sites::several(&s.db).await.unwrap_or(false) {
        format!("{what} of {}", gate::site(s).await.name)
    } else {
        String::new()
    }
}

fn changes(n: usize) -> String {
    if n == 1 {
        "1 change".into()
    } else {
        format!("{n} changes")
    }
}

fn row(d: &Diff) -> Row {
    let (kind, word) = match d.change {
        Change::Added => ("passed", "Added"),
        Change::Changed => ("in-review", "Changed"),
        Change::Removed => ("archived", "Removed"),
    };
    Row {
        kind,
        word,
        label: d.label.clone(),
        side: d.side_words(),
        fields: d.fields.clone(),
    }
}

async fn render(s: &AppState, f: Frame, notes: Vec<String>, status: StatusCode) -> Response {
    let mut c = match s.db.acquire().await {
        Ok(c) => c,
        Err(e) => return gate::internal(e),
    };
    let site = match crate::sites::id(&mut *c).await {
        Ok(site) => site,
        Err(e) => return gate::internal(e),
    };
    let dir = match configsync::site_dir(&mut c, site).await {
        Ok(d) => d,
        Err(e) => return gate::internal(e),
    };
    let here = match configsync::snapshot(&mut c, site).await {
        Ok(h) => h,
        Err(e) => return gate::internal(e),
    };
    drop(c);
    let files = match configsync::read_dir(&dir) {
        Ok(f) => f,
        Err(e) => {
            let mut f = f;
            f.error = format!("The config folder could not be read: {e}");
            return gate::render_status(
                StatusCode::OK,
                &SyncPage {
                    shell: f.shell.clone(),
                    f,
                    has_files: false,
                    of_site: of_site(s, "Configuration").await,
                    rows: Vec::new(),
                    summary: String::new(),
                    export_words: String::new(),
                    import_words: String::new(),
                    notes,
                },
            );
        }
    };
    let base = match configsync::base(&s.db, site).await {
        Ok(b) => b,
        Err(e) => return gate::internal(e),
    };
    let has_files = files.is_some();
    let diffs = configsync::diff(&here, &files.unwrap_or_default(), &base);
    let here_n = diffs.iter().filter(|d| d.side != Side::Files).count();
    let files_n = diffs.iter().filter(|d| d.side != Side::Here).count();
    let summary = if !has_files {
        "There are no files yet. Export to files to make them.".to_string()
    } else if diffs.is_empty() {
        "This site and the files match.".to_string()
    } else {
        format!(
            "{} here not yet in files, {} in files not yet here.",
            changes(here_n),
            changes(files_n)
        )
    };
    let export_words = if has_files {
        format!("Export writes the {} here into files.", changes(here_n))
    } else {
        "Export writes this site's configuration into files.".into()
    };
    let import_words = format!(
        "Import brings the {} in files into this site.",
        changes(files_n)
    );
    let rows = if has_files {
        diffs.iter().map(row).collect()
    } else {
        Vec::new()
    };
    gate::render_status(
        status,
        &SyncPage {
            shell: f.shell.clone(),
            f,
            has_files,
            of_site: of_site(s, "Configuration").await,
            rows,
            summary,
            export_words,
            import_words,
            notes,
        },
    )
}

pub async fn page(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    RawQuery(q): RawQuery,
) -> Response {
    let done = done_of(&q);
    let mut f = match frame(&s, &me, "Configuration sync", "").await {
        Ok(f) => f,
        Err(r) => return r,
    };
    let n: usize = param(&q, "n").parse().unwrap_or(0);
    f.notice = match done.as_str() {
        "exported" => format!(
            "Exported {} to the config folder.",
            changes(n).replace("change", "file")
        ),
        "imported" if n == 0 => "Nothing to import: the files had no changes.".into(),
        "imported" => format!("Imported {} from files.", changes(n)),
        _ => String::new(),
    };
    let notes: Vec<String> = url::form_urlencoded::parse(q.as_deref().unwrap_or("").as_bytes())
        .filter(|(k, _)| k == "note")
        .map(|(_, v)| v.into_owned())
        .take(10)
        .collect();
    render(&s, f, notes, StatusCode::OK).await
}

pub async fn export(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = check_origin(&headers, &s) {
        return r;
    }
    let mut f = match frame(&s, &me, "Configuration sync", "").await {
        Ok(f) => f,
        Err(r) => return r,
    };
    match configsync::api::write_folder(&s.db).await {
        Ok(n) => {
            crate::checks::activity::log(
                &s.db,
                crate::checks::activity::Level::Info,
                "Configuration",
                &format!("{} exported the configuration to files ({n}).", me.name),
            )
            .await;
            gate::see_other(&format!("{PATH}?done=exported&n={n}"))
        }
        Err(e) => {
            f.error = format!("Nothing was exported: {e}");
            render(&s, f, Vec::new(), StatusCode::UNPROCESSABLE_ENTITY).await
        }
    }
}

pub async fn import(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = check_origin(&headers, &s) {
        return r;
    }
    let mut f = match frame(&s, &me, "Configuration sync", "").await {
        Ok(f) => f,
        Err(r) => return r,
    };
    let dir = match configsync::api::folder_of(&s.db).await {
        Ok(d) => d,
        Err(e) => return gate::internal(e),
    };
    let files = match configsync::read_dir(&dir) {
        Ok(Some(files)) => files,
        Ok(None) => {
            f.error = "There are no files to import. Export to files first.".into();
            return render(&s, f, Vec::new(), StatusCode::UNPROCESSABLE_ENTITY).await;
        }
        Err(e) => {
            f.error = format!("Nothing was imported: {e}");
            return render(&s, f, Vec::new(), StatusCode::UNPROCESSABLE_ENTITY).await;
        }
    };
    match configsync::apply(&s.db, &files, Scope::FileChanges, me.id).await {
        Ok(a) => {
            crate::checks::activity::log(
                &s.db,
                crate::checks::activity::Level::Info,
                "Configuration",
                &format!(
                    "{} imported configuration from files: {} added, {} changed, {} removed.",
                    me.name,
                    a.added.len(),
                    a.changed.len(),
                    a.removed.len()
                ),
            )
            .await;
            let notes: String = a
                .notes
                .iter()
                .map(|n| format!("&note={}", gate::enc(n)))
                .collect();
            gate::see_other(&format!("{PATH}?done=imported&n={}{notes}", a.count()))
        }
        Err(e) => {
            f.error = match e.downcast_ref::<configsync::Refused>() {
                Some(r) => r.0.clone(),
                None => format!("Nothing was imported: {e}"),
            };
            render(&s, f, Vec::new(), StatusCode::UNPROCESSABLE_ENTITY).await
        }
    }
}

/// The configuration as a `.tar.gz`.
pub async fn download(State(s): State<AppState>, SignedIn(me): SignedIn) -> Response {
    if let Err(r) = frame(&s, &me, "Configuration sync", "").await {
        return r;
    }
    let mut c = match s.db.acquire().await {
        Ok(c) => c,
        Err(e) => return gate::internal(e),
    };
    let site = match crate::sites::id(&mut *c).await {
        Ok(site) => site,
        Err(e) => return gate::internal(e),
    };
    let bytes = match configsync::snapshot(&mut c, site)
        .await
        .map_err(anyhow::Error::from)
        .and_then(|snap| configsync::archive(&snap))
    {
        Ok(b) => b,
        Err(e) => return gate::internal(e),
    };
    let mut r = bytes.into_response();
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/gzip"),
    );
    h.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment; filename=\"config.tar.gz\""),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}
