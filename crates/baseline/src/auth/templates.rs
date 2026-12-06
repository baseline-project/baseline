//! Email templates (T07): the subject and words of the emails Baseline sends, which people with
//! `settings.change` may edit. A template is plain text with placeholders in braces
//! (`{link}`); each template lists the ones it knows, and some must be there (an invitation
//! without `{link}` cannot be accepted). An edited template is a row in `email_template`;
//! without one, Baseline's own words are used. "Reset to default" deletes the row.
//!
//! Senders call [`render`] with the values; a template that cannot be read falls back to the
//! default, so mail never stops because of an edit.
//!
//! | Method and path | Operation |
//! |---|---|
//! | `GET /api/v1/email-templates` | `email_templates.list` |
//! | `GET /api/v1/email-templates/{name}` | `email_templates.get` |
//! | `PUT /api/v1/email-templates/{name}` | `email_templates.update` |
//! | `DELETE /api/v1/email-templates/{name}` | `email_templates.reset` |
//! | `POST /api/v1/email-templates/{name}/preview` | `email_templates.preview` |

use crate::AppState;
use crate::auth::permissions::SETTINGS_CHANGE as PERMISSION;
use crate::content::error::{FieldError, Problem, Result};
use crate::content::{Actor, audit};
use crate::manifest::{Method, Route, Routes};
use crate::mcp::registry::{Effect, Op, obj, string};
use crate::taxonomy::api::{API, write};
use crate::timing;
use axum::Json;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, post, put};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgConnection;

pub const SUBJECT_MAX: usize = 200;
pub const BODY_MAX: usize = 5000;

/// One placeholder: its name, what it becomes, and whether the template needs it.
#[derive(Clone, Copy, Debug, Serialize)]
pub struct Placeholder {
    pub name: &'static str,
    pub means: &'static str,
    pub required: bool,
    /// What the preview puts in its place.
    #[serde(skip)]
    pub sample: &'static str,
}

/// A template Baseline sends.
#[derive(Clone, Copy, Debug)]
pub struct Kind {
    pub name: &'static str,
    pub label: &'static str,
    pub when: &'static str,
    pub subject: &'static str,
    pub body: &'static str,
    pub placeholders: &'static [Placeholder],
}

const SITE: Placeholder = Placeholder {
    name: "site",
    means: "The site's name",
    required: false,
    sample: "Port Alder",
};

pub const KINDS: &[Kind] = &[
    Kind {
        name: "invitation",
        label: "Invitation",
        when: "Sent when someone is invited to join.",
        subject: "{inviter} invited you to {site}",
        body: "{note}{inviter} invited you to {site}.\n\nAccept the invitation here:\n{link}\n\nThe link works once and expires on {expires}.\n",
        placeholders: &[
            Placeholder {
                name: "inviter",
                means: "Who sent the invitation",
                required: false,
                sample: "Dana Okafor",
            },
            SITE,
            Placeholder {
                name: "link",
                means: "The address that accepts the invitation",
                required: true,
                sample: "https://portalder.gov/invite/…",
            },
            Placeholder {
                name: "expires",
                means: "The day the link stops working",
                required: false,
                sample: "Dec 12, 2026",
            },
            Placeholder {
                name: "note",
                means: "The inviter's note and a blank line, when they wrote one",
                required: false,
                sample: "Welcome to the web team.\n\n",
            },
        ],
    },
    Kind {
        name: "reset",
        label: "Reset access",
        when: "Sent when someone loses a password or passkey.",
        subject: "Reset your sign-in for {site}",
        body: "Someone asked to reset the password for this email on {site}.\n\nChoose a new password here:\n{link}\n\nThe link works once, for {minutes} minutes. If it was not you, ignore this email.\n",
        placeholders: &[
            SITE,
            Placeholder {
                name: "link",
                means: "The address that sets a new password",
                required: true,
                sample: "https://portalder.gov/reset/…",
            },
            Placeholder {
                name: "minutes",
                means: "How many minutes the link works",
                required: false,
                sample: "30",
            },
        ],
    },
    Kind {
        name: "form",
        label: "Form submission",
        when: "Sent to the form's addresses for each answer.",
        subject: "New answer: {form}",
        body: "Someone sent \u{201c}{form}\u{201d}.\n\n{answers}{reading}\n",
        placeholders: &[
            Placeholder {
                name: "form",
                means: "The form's name",
                required: false,
                sample: "Report a pothole",
            },
            Placeholder {
                name: "answers",
                means: "Each question with its answer",
                required: true,
                sample: "Where is it?\nFront Street at Pier Road\n\n",
            },
            Placeholder {
                name: "reading",
                means: "Where to read the answer and its files, or that this email is the only copy",
                required: false,
                sample: "Reference PA-7F3K. Read it, and any files, here:\nhttps://portalder.gov/admin/structure/forms/report_a_pothole/answers/…",
            },
        ],
    },
];

pub fn kind(name: &str) -> Option<&'static Kind> {
    KINDS.iter().find(|k| k.name == name)
}

/// A template as stored or by default.
#[derive(Clone, Debug, Serialize)]
pub struct Template {
    pub name: &'static str,
    pub label: &'static str,
    pub when: &'static str,
    pub subject: String,
    pub body: String,
    /// Changed from Baseline's words.
    pub edited: bool,
    pub placeholders: &'static [Placeholder],
}

fn default_of(k: &'static Kind) -> Template {
    Template {
        name: k.name,
        label: k.label,
        when: k.when,
        subject: k.subject.to_owned(),
        body: k.body.to_owned(),
        edited: false,
        placeholders: k.placeholders,
    }
}

/// Templates are the install's, the same on every site: once there are several sites, only an
/// install administrator changes them (`crate::sites::may_change_shared`).
async fn shared(conn: &mut PgConnection, actor: &Actor) -> Result<()> {
    if actor.is_system()
        || !crate::sites::several(&mut *conn).await?
        || crate::sites::is_install_admin(&mut *conn, actor.id).await?
    {
        return Ok(());
    }
    Err(Problem::new(
        axum::http::StatusCode::FORBIDDEN,
        "install_admin_only",
        "This is shared by every site. Only an install administrator can change it.",
    ))
}

fn unknown(name: &str) -> Problem {
    let _ = name;
    Problem::not_found("Email template")
}

/// Every template, edited or not (no permission needed: the caller checks).
async fn all_unchecked(conn: &mut PgConnection) -> Result<Vec<Template>> {
    let rows: Vec<(String, String, String)> = timing::db(
        sqlx::query_as("SELECT name, subject, body FROM email_template").fetch_all(&mut *conn),
    )
    .await?;
    Ok(KINDS
        .iter()
        .map(|k| match rows.iter().find(|r| r.0 == k.name) {
            Some((_, subject, body)) => Template {
                subject: subject.clone(),
                body: body.clone(),
                edited: true,
                ..default_of(k)
            },
            None => default_of(k),
        })
        .collect())
}

pub async fn list(conn: &mut PgConnection, actor: &Actor) -> Result<Vec<Template>> {
    actor.require(PERMISSION)?;
    all_unchecked(conn).await
}

pub async fn get(conn: &mut PgConnection, actor: &Actor, name: &str) -> Result<Template> {
    actor.require(PERMISSION)?;
    let k = kind(name).ok_or_else(|| unknown(name))?;
    Ok(all_unchecked(conn)
        .await?
        .into_iter()
        .find(|t| t.name == k.name)
        .unwrap_or_else(|| default_of(k)))
}

/// The placeholders written in `text`, in order, or the first piece that is not one.
fn tokens(text: &str) -> std::result::Result<Vec<&str>, String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(open) = rest.find(['{', '}']) {
        if rest[open..].starts_with('}') {
            return Err("A } has no { before it.".into());
        }
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else {
            return Err("A { is not closed with }.".into());
        };
        let name = &after[..close];
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') {
            return Err(format!(
                "Write placeholders as a word in braces, like {{link}}; \u{201c}{{{name}}}\u{201d} is not one."
            ));
        }
        out.push(name);
        rest = &after[close + 1..];
    }
    Ok(out)
}

/// Checks an edit; errors are on `subject` and `body`.
pub fn check(k: &Kind, subject: &str, body: &str) -> Result<(String, String)> {
    let subject = subject.trim().to_owned();
    // Line endings as typed in a browser become plain new lines.
    let body = body.replace("\r\n", "\n").trim_end().to_owned() + "\n";
    let mut errors = Vec::new();
    let known: Vec<&str> = k.placeholders.iter().map(|p| p.name).collect();
    let list = known
        .iter()
        .map(|n| format!("{{{n}}}"))
        .collect::<Vec<_>>()
        .join(", ");
    for (field, text, max) in [
        ("subject", subject.as_str(), SUBJECT_MAX),
        ("body", body.trim(), BODY_MAX),
    ] {
        if text.is_empty() {
            errors.push(FieldError::new(
                field,
                "required",
                if field == "subject" {
                    "Write a subject."
                } else {
                    "Write the email."
                },
            ));
            continue;
        }
        if text.chars().count() > max {
            errors.push(FieldError::new(
                field,
                "too_long",
                format!("Keep it to {max} characters or fewer."),
            ));
            continue;
        }
        match tokens(text) {
            Err(m) => errors.push(FieldError::new(field, "placeholder", m)),
            Ok(found) => {
                let mut bad: Vec<&str> = found
                    .iter()
                    .copied()
                    .filter(|n| !known.contains(n))
                    .collect();
                bad.dedup();
                for b in bad {
                    errors.push(FieldError::new(
                        field,
                        "placeholder",
                        format!("This email has no {{{b}}} placeholder. Use {list}."),
                    ));
                }
            }
        }
    }
    if subject.contains('\n') {
        errors.push(FieldError::new(
            "subject",
            "one_line",
            "Keep the subject on one line.",
        ));
    }
    // Every missing required one, whatever else is wrong with the words.
    if !body.trim().is_empty()
        && let Ok(found) = tokens(&body)
    {
        for p in k.placeholders.iter().filter(|p| p.required) {
            if !found.contains(&p.name) {
                errors.push(FieldError::new(
                    "body",
                    "missing",
                    format!(
                        "Keep {{{}}} in the email: {}.",
                        p.name,
                        p.means.to_lowercase()
                    ),
                ));
            }
        }
    }
    Problem::from_errors(errors)?;
    Ok((subject, body))
}

/// Puts the values in. Unknown placeholders stay as written (a checked template has none).
pub fn fill(text: &str, values: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(text.len() + 64);
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        match after.find('}') {
            Some(close) => {
                let name = &after[..close];
                match values.iter().find(|(k, _)| *k == name) {
                    Some((_, v)) => out.push_str(v),
                    None => {
                        out.push('{');
                        out.push_str(name);
                        out.push('}');
                    }
                }
                rest = &after[close + 1..];
            }
            None => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// A subject and body with the sample values, for Preview.
pub fn preview(k: &Kind, subject: &str, body: &str) -> Result<(String, String)> {
    let (subject, body) = check(k, subject, body)?;
    let values: Vec<(&str, &str)> = k.placeholders.iter().map(|p| (p.name, p.sample)).collect();
    Ok((fill(&subject, &values), fill(&body, &values)))
}

/// Saves an edit.
pub async fn save(
    conn: &mut PgConnection,
    actor: &Actor,
    name: &str,
    subject: &str,
    body: &str,
) -> Result<Template> {
    actor.require(PERMISSION)?;
    let k = kind(name).ok_or_else(|| unknown(name))?;
    shared(conn, actor).await?;
    let (subject, body) = check(k, subject, body)?;
    let before = get(conn, actor, name).await?;
    timing::db(
        sqlx::query(
            "INSERT INTO email_template (name, subject, body, updated_by) VALUES ($1, $2, $3, $4)
             ON CONFLICT (name) DO UPDATE SET subject = excluded.subject, body = excluded.body,
                updated_by = excluded.updated_by, updated_at = now()",
        )
        .bind(k.name)
        .bind(&subject)
        .bind(&body)
        .bind(actor.id)
        .execute(&mut *conn),
    )
    .await?;
    audit::record(
        conn,
        actor.id,
        "email_template.update",
        "email_template",
        k.name,
        Some(json!({"subject": before.subject, "body": before.body})),
        Some(json!({"subject": subject, "body": body})),
    )
    .await?;
    get(conn, actor, name).await
}

/// Back to Baseline's words.
pub async fn reset(conn: &mut PgConnection, actor: &Actor, name: &str) -> Result<Template> {
    actor.require(PERMISSION)?;
    let k = kind(name).ok_or_else(|| unknown(name))?;
    shared(conn, actor).await?;
    let before = get(conn, actor, name).await?;
    if before.edited {
        timing::db(
            sqlx::query("DELETE FROM email_template WHERE name = $1")
                .bind(k.name)
                .execute(&mut *conn),
        )
        .await?;
        audit::record(
            conn,
            actor.id,
            "email_template.reset",
            "email_template",
            k.name,
            Some(json!({"subject": before.subject, "body": before.body})),
            None,
        )
        .await?;
    }
    Ok(default_of(k))
}

/// For a sender: the subject and body with `values` in. Uses the default when the stored one
/// cannot be read.
pub async fn render(db: &sqlx::PgPool, name: &str, values: &[(&str, &str)]) -> (String, String) {
    let Some(k) = kind(name) else {
        return (String::new(), String::new());
    };
    let row: Option<(String, String)> = timing::db(
        sqlx::query_as("SELECT subject, body FROM email_template WHERE name = $1")
            .bind(k.name)
            .fetch_optional(db),
    )
    .await
    .ok()
    .flatten();
    let (subject, body) = row
        .filter(|(s, b)| check(k, s, b).is_ok())
        .unwrap_or_else(|| (k.subject.to_owned(), k.body.to_owned()));
    // A value may not break the subject onto two lines.
    let subject = fill(&subject, values).replace(['\r', '\n'], " ");
    (subject, fill(&body, values))
}

// ---------------------------------------------------------------------------------------------
// JSON API

const NAME: &[(&str, &str)] = &[("name", "invitation")];

pub fn routes(r: Routes) -> Routes {
    r.add(
        Route {
            path: "/api/v1/email-templates",
            ..API
        },
        axum::routing::get(api_list),
    )
    .add(
        Route {
            path: "/api/v1/email-templates/{name}",
            params: NAME,
            ..API
        },
        axum::routing::get(api_get),
    )
    .add(
        Route {
            params: NAME,
            expect_status: 422,
            ..write(
                Method::Put,
                "/api/v1/email-templates/{name}",
                r#"{"subject":"","body":""}"#,
            )
        },
        put(api_save),
    )
    .add(
        Route {
            params: &[("name", "no_such_template")],
            expect_status: 404,
            ..write(Method::Delete, "/api/v1/email-templates/{name}", "")
        },
        delete(api_reset),
    )
    .add(
        Route {
            params: NAME,
            expect_status: 200,
            ..write(
                Method::Post,
                "/api/v1/email-templates/{name}/preview",
                r#"{"subject":"Join {site}","body":"{link}"}"#,
            )
        },
        post(api_preview),
    )
}

type ApiResult = std::result::Result<Response, Problem>;

#[derive(Deserialize)]
struct Edit {
    #[serde(default)]
    subject: String,
    #[serde(default)]
    body: String,
}

async fn api_list(State(s): State<AppState>, a: Actor) -> ApiResult {
    let mut c = s.db.acquire().await?;
    Ok(Json(json!({"items": list(&mut c, &a).await?})).into_response())
}

async fn api_get(State(s): State<AppState>, a: Actor, Path(name): Path<String>) -> ApiResult {
    let mut c = s.db.acquire().await?;
    Ok(Json(get(&mut c, &a, &name).await?).into_response())
}

async fn api_save(
    State(s): State<AppState>,
    a: Actor,
    Path(name): Path<String>,
    Json(e): Json<Edit>,
) -> ApiResult {
    let mut tx = s.db.begin().await?;
    let t = save(&mut tx, &a, &name, &e.subject, &e.body).await?;
    tx.commit().await?;
    Ok(Json(t).into_response())
}

async fn api_reset(State(s): State<AppState>, a: Actor, Path(name): Path<String>) -> ApiResult {
    let mut tx = s.db.begin().await?;
    let t = reset(&mut tx, &a, &name).await?;
    tx.commit().await?;
    Ok(Json(t).into_response())
}

async fn api_preview(
    State(_s): State<AppState>,
    a: Actor,
    Path(name): Path<String>,
    Json(e): Json<Edit>,
) -> ApiResult {
    a.require(PERMISSION)?;
    let k = kind(&name).ok_or_else(|| unknown(&name))?;
    let (subject, body) = preview(k, &e.subject, &e.body)?;
    Ok(Json(json!({"subject": subject, "body": body})).into_response())
}

fn named() -> serde_json::Value {
    string("The template: invitation, reset or form")
}

pub const OPS: &[Op] = &[
    Op {
        name: "email_templates.list",
        title: "List email templates",
        description: "The emails Baseline sends (invitation, reset, form) with their subject, words, placeholders and whether they were edited.",
        path: "/api/v1/email-templates",
        permission: Some(PERMISSION),
        ..Op::GET
    },
    Op {
        name: "email_templates.get",
        title: "Get an email template",
        description: "One email's subject and words, and the placeholders it may use ({link} and so on; some are required).",
        path: "/api/v1/email-templates/{name}",
        permission: Some(PERMISSION),
        input: || obj(json!({"name": named()}), &["name"]),
        ..Op::GET
    },
    Op {
        name: "email_templates.update",
        title: "Edit an email template",
        description: "Replaces an email's subject and words. Plain text; placeholders in braces must be ones the template lists, and required ones (like {link}) must stay. Try it with email_templates.preview first.",
        method: Method::Put,
        path: "/api/v1/email-templates/{name}",
        permission: Some(PERMISSION),
        input: || {
            obj(
                json!({
                    "name": named(),
                    "subject": string("One line, at most 200 characters"),
                    "body": string("Plain text, at most 5,000 characters"),
                }),
                &["name", "subject", "body"],
            )
        },
        people_only: false,
        ..Op::write(Effect::Admin, "change")
    },
    Op {
        name: "email_templates.reset",
        title: "Reset an email template",
        description: "Puts an email back to Baseline's own words.",
        method: Method::Delete,
        path: "/api/v1/email-templates/{name}",
        permission: Some(PERMISSION),
        input: || obj(json!({"name": named()}), &["name"]),
        ..Op::write(Effect::Admin, "change")
    },
    Op {
        name: "email_templates.preview",
        title: "Preview an email template",
        description: "Checks a subject and words without saving and returns them with sample values in place of the placeholders.",
        path: "/api/v1/email-templates/{name}/preview",
        permission: Some(PERMISSION),
        input: || {
            obj(
                json!({
                    "name": named(),
                    "subject": string("The subject to try"),
                    "body": string("The words to try"),
                }),
                &["name", "subject", "body"],
            )
        },
        ..Op {
            method: Method::Post,
            ..Op::GET
        }
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_pass_their_own_check() {
        for k in KINDS {
            check(k, k.subject, k.body).unwrap_or_else(|e| panic!("{}: {e:?}", k.name));
        }
    }

    #[test]
    fn placeholders_are_checked() {
        let k = kind("invitation").unwrap();
        let err = |s: &str, b: &str| -> Vec<(String, String)> {
            check(k, s, b)
                .unwrap_err()
                .errors
                .iter()
                .map(|e| (e.path.clone(), e.message.clone()))
                .collect()
        };
        let e = err("Join {site}", "Hello {name}\n{link}");
        assert_eq!(e[0].0, "body");
        assert!(
            e[0].1.contains("This email has no {name} placeholder"),
            "{e:?}"
        );
        // T07-error: an unknown one and a missing required one are both flagged.
        let e = err("Join {site}", "Hello {name}");
        assert_eq!(e.len(), 2, "{e:?}");
        assert!(e[1].1.starts_with("Keep {link} in the email"), "{e:?}");
        assert!(e[0].1.contains("{inviter}, {site}, {link}"), "{e:?}");
        let e = err("Join {site}", "Come and join us.");
        assert!(e[0].1.starts_with("Keep {link} in the email"), "{e:?}");
        let e = err("", "{link");
        assert_eq!(e[0].0, "subject");
        assert!(e[1].1.contains("not closed"), "{e:?}");
        assert!(check(k, "Join {site}", "Here: {link}").is_ok());
    }

    #[test]
    fn fills_values_and_previews() {
        assert_eq!(
            fill("{a} and {b} and {c}", &[("a", "1"), ("b", "2")]),
            "1 and 2 and {c}"
        );
        let k = kind("reset").unwrap();
        let (s, b) = preview(k, "Reset for {site}", "Go: {link} ({minutes} min)").unwrap();
        assert_eq!(s, "Reset for Port Alder");
        assert_eq!(b, "Go: https://portalder.gov/reset/… (30 min)\n");
    }
}
