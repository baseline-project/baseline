//! C12 revisions and compare: who changed what, a structured word-level diff (from
//! `items::compare`, the same as `GET /api/v1/content/{id}/compare`), and restore with an X04
//! confirm (`?restore=n` draws it over the page).

use super::form::pairs;
use super::{AdminResult, Editor, fmt, render_page, see_other, shell};
use crate::AppState;
use crate::content::items;
use crate::content::types;
use askama::Template;
use axum::extract::{Path, RawQuery, State};
use axum::response::Response;
use baseline_ui::{Crumb, Section, Shell};
use chrono::Utc;
use serde_json::Value;
use uuid::Uuid;

pub struct RevRow {
    pub number: i32,
    pub href: String,
    pub who: String,
    pub agent: bool,
    pub when: String,
    pub note: String,
    pub note_strong: bool,
    pub compared: bool,
}

pub struct Piece {
    /// `same`, `del` or `ins`.
    pub op: &'static str,
    pub text: String,
}

pub struct Block {
    pub label: String,
    pub changes: String,
    pub items: Vec<Vec<Piece>>,
    /// Steps and other lists are numbered.
    pub numbered: bool,
    pub big: bool,
}

pub struct Restore {
    pub number: i32,
    pub action: String,
    pub cancel: String,
    pub latest: i32,
}

#[derive(Template)]
#[template(path = "admin/content/revisions.html")]
struct RevisionsPage {
    shell: Shell,
    sub: String,
    edit_href: String,
    rows: Vec<RevRow>,
    from: i32,
    to: i32,
    blocks: Vec<Block>,
    restore_href: String,
    restore: Option<Restore>,
    single: bool,
}

fn change_words(n: u64, changed: bool) -> String {
    if !changed {
        "No change".into()
    } else {
        fmt::count(n.max(1) as i64, "change", "changes")
    }
}

/// Word pieces, split into lines (one list entry per line).
fn pieces(words: &Value) -> Vec<Vec<Piece>> {
    let mut lines: Vec<Vec<Piece>> = vec![Vec::new()];
    for w in words.as_array().into_iter().flatten() {
        let op = match w.get("op").and_then(Value::as_str) {
            Some("insert") => "ins",
            Some("delete") => "del",
            _ => "same",
        };
        let text = w.get("text").and_then(Value::as_str).unwrap_or("");
        let mut parts = text.split('\n').peekable();
        while let Some(part) = parts.next() {
            if !part.is_empty() {
                lines.last_mut().unwrap().push(Piece {
                    op,
                    text: part.to_string(),
                });
            }
            if parts.peek().is_some() {
                lines.push(Vec::new());
            }
        }
    }
    lines.retain(|l| l.iter().any(|p| !p.text.trim().is_empty()));
    lines
}

fn plain(v: &Value) -> String {
    match v {
        Value::Null => "(empty)".into(),
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().map(plain).collect::<Vec<_>>().join(", "),
        Value::Object(o) => match (o.get("url"), o.get("title")) {
            (Some(u), Some(t)) => format!("{} ({})", plain(t), plain(u)),
            (Some(u), None) => plain(u),
            _ => v.to_string(),
        },
        other => other.to_string(),
    }
}

fn field_blocks(label_prefix: &str, fields: &Value, out: &mut Vec<Block>, big_title: bool) {
    for f in fields.as_array().into_iter().flatten() {
        let changed = f.get("changed").and_then(Value::as_bool).unwrap_or(false);
        let n = f.get("changes").and_then(Value::as_u64).unwrap_or(0);
        let label = f.get("label").and_then(Value::as_str).unwrap_or("");
        let name = f.get("name").and_then(Value::as_str).unwrap_or("");
        let items = match f.get("words") {
            Some(w) if !w.is_null() => pieces(w),
            _ if changed => vec![vec![
                Piece {
                    op: "del",
                    text: plain(f.get("before").unwrap_or(&Value::Null)),
                },
                Piece {
                    op: "same",
                    text: " ".into(),
                },
                Piece {
                    op: "ins",
                    text: plain(f.get("after").unwrap_or(&Value::Null)),
                },
            ]],
            _ => continue,
        };
        if items.is_empty() && !changed {
            continue;
        }
        out.push(Block {
            label: if label_prefix.is_empty() {
                label.to_string()
            } else {
                format!("{label_prefix} · {label}")
            },
            changes: change_words(n, changed),
            numbered: f.get("kind").and_then(Value::as_str) == Some("text") && items.len() > 1,
            big: big_title && name == "title",
            items,
        });
    }
}

pub async fn page(
    State(s): State<AppState>,
    me: Editor,
    Path(id): Path<Uuid>,
    RawQuery(q): RawQuery,
) -> AdminResult<Response> {
    let q = pairs(q.as_deref().unwrap_or(""));
    let num = |k: &str| {
        q.iter()
            .find(|(kk, _)| kk == k)
            .and_then(|(_, v)| v.parse::<i32>().ok())
    };
    let (site, revs, item) = tokio::try_join!(
        async { super::site(&s.db).await },
        async { Ok(items::revisions(&s.db, id).await?) },
        async {
            let mut c =
                s.db.acquire()
                    .await
                    .map_err(crate::content::Problem::from)?;
            Ok::<_, super::AdminError>(items::view(&mut c, id).await?)
        },
    )?;
    let latest = revs.first().map_or(1, |r| r.number);
    let to = num("to")
        .filter(|n| revs.iter().any(|r| r.number == *n))
        .unwrap_or(latest);
    let published = revs.iter().find(|r| r.is_published).map(|r| r.number);
    let default_from = match published {
        Some(p) if p != to => p,
        _ => (to - 1).max(1),
    };
    let from = num("from")
        .filter(|n| revs.iter().any(|r| r.number == *n))
        .unwrap_or(default_from);
    let single = revs.len() < 2;
    let diff = if single {
        Value::Null
    } else {
        items::compare(&s.db, id, from, to).await?
    };
    let mut ids: Vec<Uuid> = revs.iter().map(|r| r.author_id).collect();
    ids.sort();
    ids.dedup();
    let names = fmt::Names::load(&s.db, &ids).await?;
    let now = Utc::now();
    let base = format!("/admin/content/{id}/revisions");
    let rows = revs
        .iter()
        .map(|r| {
            let (note, strong) = if !r.message.is_empty() {
                (r.message.clone(), false)
            } else if r.is_published {
                ("Published".to_string(), true)
            } else if r.was_published {
                ("Was published".to_string(), false)
            } else if r.is_latest {
                ("Draft, unpublished".to_string(), false)
            } else {
                ("Draft".to_string(), false)
            };
            RevRow {
                number: r.number,
                href: format!("{base}?from={}&to={to}", r.number),
                who: names.name(r.author_id),
                agent: names.agent(r.author_id),
                when: fmt::when(r.created_at, now),
                note,
                note_strong: strong,
                compared: r.number == from || r.number == to,
            }
        })
        .collect();

    let mut blocks = Vec::new();
    field_blocks("", &diff["diff"]["fields"], &mut blocks, true);
    for sec in diff["diff"]["sections"].as_array().into_iter().flatten() {
        let label = sec
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or("Section");
        match sec.get("change").and_then(Value::as_str) {
            Some("none") => continue,
            Some("moved") => blocks.push(Block {
                label: label.to_string(),
                changes: "Moved".into(),
                items: Vec::new(),
                numbered: false,
                big: false,
            }),
            Some(c @ ("added" | "removed")) => {
                let mut inner = Vec::new();
                field_blocks("", &sec["fields"], &mut inner, false);
                blocks.push(Block {
                    label: label.to_string(),
                    changes: if c == "added" { "Added" } else { "Removed" }.into(),
                    items: inner.into_iter().flat_map(|b| b.items).collect(),
                    numbered: false,
                    big: false,
                });
            }
            _ => field_blocks(label, &sec["fields"], &mut blocks, false),
        }
    }
    // One block per section field: drop the section prefix when the section has one field.
    for b in &mut blocks {
        if let Some((sec, field)) = b.label.split_once(" · ")
            && (sec == field || field == "Text" || field == "Steps")
        {
            b.label = sec.to_string();
        }
    }

    let restore = num("restore")
        .filter(|n| *n != latest && revs.iter().any(|r| r.number == *n))
        .map(|n| Restore {
            number: n,
            action: format!("/admin/content/{id}/revisions/{n}/restore"),
            cancel: format!("{base}?from={from}&to={to}"),
            latest,
        });
    let title = if item.title.trim().is_empty() {
        "Untitled".to_string()
    } else {
        item.title.clone()
    };
    let mut c = s.db.acquire().await?;
    let type_label = types::content_type(&mut c, &item.type_name)
        .await?
        .map_or(item.type_name.clone(), |t| t.label);
    render_page(&RevisionsPage {
        shell: shell(&site, &me, Section::Content, "All content").crumbs(vec![
            Crumb::link("Content", "/admin/content"),
            Crumb::link("All content", "/admin/content"),
            Crumb::link(title.clone(), format!("/admin/content/{id}")),
            Crumb::here("Revisions"),
        ]),
        sub: format!("{title} · {type_label}"),
        edit_href: format!("/admin/content/{id}"),
        rows,
        from,
        to,
        blocks,
        restore_href: if from != latest {
            format!("{base}?from={from}&to={to}&restore={from}")
        } else {
            String::new()
        },
        restore,
        single,
    })
}

pub async fn restore(
    State(s): State<AppState>,
    me: Editor,
    Path((id, n)): Path<(Uuid, i32)>,
) -> AdminResult<Response> {
    items::restore(&s.db, me.id, id, n).await?;
    Ok(see_other(&format!("/admin/content/{id}?done=restore")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pieces_split_lines() {
        let w = json!([
            {"op": "equal", "text": "Check if you need a permit."},
            {"op": "equal", "text": "\n"},
            {"op": "delete", "text": "Mail the form."},
            {"op": "insert", "text": "Upload your plan."},
        ]);
        let lines = pieces(&w);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1][0].op, "del");
        assert_eq!(lines[1][1].op, "ins");
        assert_eq!(change_words(2, true), "2 changes");
        assert_eq!(change_words(0, false), "No change");
    }
}
