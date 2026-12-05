//! P10 People › Waiting for approval: each write an agent's policy did not let it make alone.
//! One Actions menu per request (rule 6): See changes (the stored diff, opened in place),
//! Decline (a reason is required, asked in place) and Approve (replays the request as the
//! agent, credited to both). Works without script: each choice is a link or a form.
use super::list::{target_href, wants};
use super::{BASE as AGENTS, s};
use crate::AppState;
use crate::admin::gate::{self, SignedIn};
use crate::admin::people::fmt::{self, Clock};
use crate::agents::approvals;
use crate::auth::permissions;
use crate::manifest::{Auth, Body, Kind, Route, Routes};
use crate::mcp::dispatch::Dispatch;
use askama::Template;
use axum::{
    Extension, Form,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::{get, post},
};
use baseline_ui::{ActionItem, Chip, Crumb, Section, Shell};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

pub const BASE: &str = "/admin/people/waiting-for-approval";
const T: &[&str] = &["crates/baseline/templates/admin/agents/approvals.html"];
const NONE: &[(&str, &str)] = &[("id", "01938a00-0000-7000-8000-0000000000ff")];

pub fn routes(r: Routes) -> Routes {
    r.add(
        Route {
            path: BASE,
            auth: Auth::Admin,
            templates: T,
            ..Route::GET
        },
        get(page),
    )
    .add(
        Route {
            path: "/admin/people/waiting-for-approval/{id}/approve",
            params: NONE,
            auth: Auth::Admin,
            body: Some(Body {
                content_type: super::FORM,
                data: "",
            }),
            kind: Kind::Html,
            expect_status: 404,
            load_test: false, // writes
            ..Route::POST
        },
        post(approve),
    )
    .add(
        Route {
            path: "/admin/people/waiting-for-approval/{id}/decline",
            params: NONE,
            auth: Auth::Admin,
            body: Some(Body {
                content_type: super::FORM,
                data: "reason=x",
            }),
            kind: Kind::Html,
            expect_status: 404,
            load_test: false, // writes
            ..Route::POST
        },
        post(decline),
    )
}

/// One run of the diff: unchanged text, or what was removed and what was added.
pub struct Run {
    pub same: String,
    pub removed: String,
    pub added: String,
}

pub struct DiffBlock {
    pub heading: String,
    pub runs: Vec<Run>,
    pub before: String,
    pub after: String,
}

pub struct Request {
    pub id: String,
    pub anchor: String,
    pub agent: String,
    pub row: String,
    pub agent_href: String,
    pub verb: String,
    pub target: String,
    pub target_href: String,
    pub summary: String,
    pub note: String,
    pub when: String,
    pub actions: Vec<ActionItem>,
    pub open: bool,
    pub diff: Vec<DiffBlock>,
    pub diff_note: String,
    pub declining: bool,
    pub decline_error: String,
    pub reason: String,
}

#[derive(Template)]
#[template(path = "admin/agents/approvals.html")]
struct ApprovalsPage {
    shell: Shell,
    chips: Vec<Chip>,
    requests: Vec<Request>,
    notice: String,
    error: String,
    filtered: bool,
}

#[derive(Deserialize, Default)]
struct PageQuery {
    #[serde(default)]
    verb: Option<String>,
    #[serde(default)]
    show: Option<Uuid>,
    #[serde(default)]
    decline: Option<Uuid>,
    #[serde(default)]
    done: Option<String>,
}

fn text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().map(text).collect::<Vec<_>>().join(", "),
        other => other.to_string(),
    }
}

/// The stored diff as readable runs: each stretch of changes is one struck block, then one
/// added block (C12's rule), not word by word.
fn runs(words: &[Value]) -> Vec<Run> {
    let mut out: Vec<Run> = Vec::new();
    let mut cur = Run {
        same: String::new(),
        removed: String::new(),
        added: String::new(),
    };
    for w in words {
        let t = w["text"].as_str().unwrap_or("");
        match w["op"].as_str() {
            Some("equal") => {
                if !cur.removed.is_empty() || !cur.added.is_empty() {
                    out.push(cur);
                    cur = Run {
                        same: String::new(),
                        removed: String::new(),
                        added: String::new(),
                    };
                }
                cur.same.push_str(t);
            }
            Some("delete") => cur.removed.push_str(t),
            _ => cur.added.push_str(t),
        }
    }
    if !cur.same.is_empty() || !cur.removed.is_empty() || !cur.added.is_empty() {
        out.push(cur);
    }
    // Trim the struck and added text at their edges, so the strike line sits on words only.
    for r in &mut out {
        r.removed = r.removed.trim().to_owned();
        r.added = r.added.trim().to_owned();
        if (!r.removed.is_empty() || !r.added.is_empty())
            && !r.same.is_empty()
            && !r.same.ends_with(' ')
        {
            r.same.push(' ');
        }
    }
    out
}

fn field_block(prefix: &str, f: &Value) -> Option<DiffBlock> {
    if f["changed"].as_bool() == Some(false) {
        return None;
    }
    let label = s(&f["label"]);
    let heading = if prefix.is_empty() {
        label
    } else {
        format!("{prefix}: {label}")
    };
    if let Some(words) = f["words"].as_array() {
        return Some(DiffBlock {
            heading,
            runs: runs(words),
            before: String::new(),
            after: String::new(),
        });
    }
    Some(DiffBlock {
        heading,
        runs: vec![],
        before: text(&f["before"]),
        after: text(&f["after"]),
    })
}

/// Every changed field and section field in a stored preview.
pub fn diff_blocks(preview: &Value) -> Vec<DiffBlock> {
    let mut out: Vec<DiffBlock> = preview["fields"]
        .as_array()
        .map(|a| a.iter().filter_map(|f| field_block("", f)).collect())
        .unwrap_or_default();
    for sec in preview["sections"].as_array().into_iter().flatten() {
        let label = s(&sec["label"]);
        match sec["change"].as_str() {
            Some("added") => out.push(DiffBlock {
                heading: format!("New section: {label}"),
                runs: vec![],
                before: String::new(),
                after: "Added".into(),
            }),
            Some("removed") => out.push(DiffBlock {
                heading: format!("Section removed: {label}"),
                runs: vec![],
                before: "Removed".into(),
                after: String::new(),
            }),
            Some("moved") => out.push(DiffBlock {
                heading: format!("Section moved: {label}"),
                runs: vec![],
                before: String::new(),
                after: "Moved".into(),
            }),
            _ => {}
        }
        if let Some(fields) = sec["fields"].as_array() {
            out.extend(fields.iter().filter_map(|f| field_block(&label, f)));
        }
    }
    out
}

async fn page(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    Query(q): Query<PageQuery>,
) -> Response {
    render(
        &state,
        &me,
        q,
        String::new(),
        String::new(),
        String::new(),
        StatusCode::OK,
    )
    .await
}

async fn render(
    state: &AppState,
    me: &crate::auth::CurrentPrincipal,
    q: PageQuery,
    reason: String,
    decline_error: String,
    page_error: String,
    status: StatusCode,
) -> Response {
    if let Err(r) = gate::require(
        state,
        me,
        permissions::AGENTS_REVIEW,
        "Waiting for approval",
    )
    .await
    {
        return r;
    }
    let verb = q.verb.as_deref().filter(|v| !v.is_empty());
    let (list, clock) = tokio::join!(
        approvals::list(&state.db, "pending", verb, None, 100),
        Clock::load(&state.db)
    );
    let (list, clock) = match (list, clock) {
        (Ok(l), Ok(c)) => (l, c),
        (Err(e), _) => return gate::api_problem(e),
        (_, Err(e)) => return gate::internal(e),
    };
    // The opened request's stored diff.
    let open_row = match q.show {
        Some(id) => approvals::get(&state.db, id).await.ok(),
        None => None,
    };
    let counts = &list["counts"];
    let n = |k: &str| counts[k].as_i64().unwrap_or(0);
    let href = |v: &str| {
        if v.is_empty() {
            BASE.to_owned()
        } else {
            format!("{BASE}?verb={v}")
        }
    };
    let mut chips = vec![Chip::new(
        "All",
        &fmt::num(n("all")),
        &href(""),
        verb.is_none(),
    )];
    for (v, label) in [
        ("publish", "Publish"),
        ("create", "Create"),
        ("change", "Change"),
        ("delete", "Delete"),
    ] {
        if n(v) > 0 || verb == Some(v) {
            chips.push(Chip::new(label, &fmt::num(n(v)), &href(v), verb == Some(v)));
        }
    }
    let keep = verb.map(|v| format!("verb={v}&")).unwrap_or_default();
    let requests = list["items"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|r| {
                    let id = s(&r["id"]);
                    let uid: Option<Uuid> = id.parse().ok();
                    let open = uid.is_some() && uid == q.show;
                    let declining = uid.is_some() && uid == q.decline;
                    let label = s(&r["target"]["label"]);
                    let agent = s(&r["agent"]["name"]);
                    let target = if label.is_empty() { s(&r["operation"]) } else { label };
                    let verb_s = r["verb"].as_str().unwrap_or("change");
                    let (diff, diff_note) = match (&open_row, open) {
                        (Some(row), true) => {
                            let blocks = row
                                .preview
                                .as_ref()
                                .map(diff_blocks)
                                .unwrap_or_default();
                            let note = match verb_s {
                                "publish" => "It goes live as soon as you approve.",
                                "delete" => "Approving deletes it.",
                                "create" => "Approving creates it.",
                                _ => "",
                            };
                            let note = if blocks.is_empty() {
                                format!("There is no preview of this change. The request is {} {}. {note}", row.method, row.uri)
                            } else {
                                format!("{}. {note}", row.summary)
                            };
                            (blocks, note.trim().to_owned())
                        }
                        _ => (vec![], String::new()),
                    };
                    let anchor = format!("req-{id}");
                    Request {
                        actions: vec![
                            ActionItem::link(
                                if open { "Hide changes" } else { "See changes" },
                                "eye",
                                &if open {
                                    format!("{BASE}?{keep}#{anchor}")
                                } else {
                                    format!("{BASE}?{keep}show={id}#{anchor}")
                                },
                            ),
                            ActionItem::link("Decline", "x", &format!("{BASE}?{keep}decline={id}#{anchor}")),
                            ActionItem::post("Approve", "check", &format!("{BASE}/{id}/approve")),
                        ],
                        agent_href: format!("{AGENTS}/{}", s(&r["agent"]["id"])),
                        verb: wants(verb_s),
                        target_href: target_href(&r["target"]),
                        summary: s(&r["summary"]),
                        note: s(&r["note"]),
                        when: super::time(&r["created_at"])
                            .map(|t| clock.ago(t))
                            .unwrap_or_default(),
                        open,
                        diff,
                        diff_note,
                        declining,
                        decline_error: if declining { decline_error.clone() } else { String::new() },
                        reason: if declining { reason.clone() } else { String::new() },
                        row: format!("{agent}: {target}"),
                        target,
                        agent,
                        anchor,
                        id,
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    let (notice, error) = match q.done.as_deref() {
        Some("approved") => (
            "Approved. The change is made, credited to the agent and to you.",
            "",
        ),
        Some("declined") => ("Declined. The agent and its owner can see your reason.", ""),
        Some("failed") => (
            "",
            "Approved, but the change could not be made. The page or item may have changed since the agent asked. The request is marked failed in Agent activity.",
        ),
        _ => ("", ""),
    };
    let page = ApprovalsPage {
        shell: gate::shell(state, me)
            .await
            .at(Section::People, "Waiting for approval")
            .crumbs(vec![
                Crumb::link("People", "/admin/people"),
                Crumb::here("Waiting for approval"),
            ]),
        chips,
        requests,
        notice: notice.into(),
        error: if page_error.is_empty() {
            error.into()
        } else {
            page_error
        },
        filtered: verb.is_some(),
    };
    gate::render_status(status, &page)
}

async fn approve(
    State(state): State<AppState>,
    Extension(dispatch): Extension<Dispatch>,
    headers: HeaderMap,
    SignedIn(me): SignedIn,
    Path(id): Path<Uuid>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    if let Err(r) = gate::require(
        &state,
        &me,
        permissions::AGENTS_REVIEW,
        "Waiting for approval",
    )
    .await
    {
        return r;
    }
    match approvals::approve(&state, &dispatch, &me, id).await {
        Ok(v) if v["status"] == "approved" => gate::see_other(&format!("{BASE}?done=approved")),
        Ok(_) => gate::see_other(&format!("{BASE}?done=failed")),
        Err(e) if e.status == StatusCode::NOT_FOUND || e.status.is_server_error() => {
            gate::api_problem(e)
        }
        Err(e) => {
            let status = e.status;
            render(
                &state,
                &me,
                PageQuery::default(),
                String::new(),
                String::new(),
                e.message,
                status,
            )
            .await
        }
    }
}

#[derive(Deserialize, Default)]
struct DeclineForm {
    #[serde(default)]
    reason: String,
}

async fn decline(
    State(state): State<AppState>,
    headers: HeaderMap,
    SignedIn(me): SignedIn,
    Path(id): Path<Uuid>,
    Form(f): Form<DeclineForm>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    if let Err(r) = gate::require(
        &state,
        &me,
        permissions::AGENTS_REVIEW,
        "Waiting for approval",
    )
    .await
    {
        return r;
    }
    if approvals::get(&state.db, id).await.is_err() {
        return gate::not_found();
    }
    if f.reason.trim().is_empty() {
        return render(
            &state,
            &me,
            PageQuery {
                decline: Some(id),
                ..PageQuery::default()
            },
            String::new(),
            "Say why, so the agent and its owner know.".into(),
            String::new(),
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    match approvals::decline(&state, &me, id, &f.reason).await {
        Ok(_) => gate::see_other(&format!("{BASE}?done=declined")),
        Err(e) if e.status == StatusCode::NOT_FOUND || e.status.is_server_error() => {
            gate::api_problem(e)
        }
        Err(e) => {
            let status = e.status;
            render(
                &state,
                &me,
                PageQuery {
                    decline: Some(id),
                    ..PageQuery::default()
                },
                f.reason,
                e.message,
                String::new(),
                status,
            )
            .await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn diff_runs_group_changes() {
        let w = json!([
            {"op": "equal", "text": "Open "},
            {"op": "delete", "text": "Saturdays "},
            {"op": "insert", "text": "Sundays "},
            {"op": "delete", "text": "8 am"},
            {"op": "insert", "text": "9 am"},
            {"op": "equal", "text": " to noon."}
        ]);
        let r = runs(w.as_array().unwrap());
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].same, "Open ");
        assert_eq!(r[0].removed, "Saturdays 8 am");
        assert_eq!(r[0].added, "Sundays 9 am");
        assert_eq!(r[1].same, " to noon.");
        let blocks = diff_blocks(&json!({
            "fields": [{"label": "Title", "changed": true, "words": w}],
            "sections": [{"label": "Text", "change": "changed",
                          "fields": [{"label": "Body", "changed": false}]}]
        }));
        assert_eq!(blocks.len(), 1);
    }
}
