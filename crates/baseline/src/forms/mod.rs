//! Forms (S15, S16): questions visitors answer on a public page, a simple Drupal Webform.
//!
//! A form is a list of [`Question`]s (short text, long text, email, phone, number, date, one
//! choice, several choices, a checkbox, a file), each optionally shown only when an earlier
//! answer equals a value ([`Rule`]). It has a confirmation message and says where answers go:
//! kept here (`form_submission`), emailed to some addresses, or both. The Form section shows
//! one on a page by machine name.
//!
//! - [`public`]: the section's markup, the one dynamic part of a public page (`POST
//!   /forms/{id}`), the confirmation, and the rate limit.
//! - [`token`]: the signed, time-stamped token that stands in for a CSRF token on cached pages.
//! - [`work`]: the jobs: email for each submission, retention, and refreshing pages with forms.
//! - [`api`], [`ops`]: the JSON API and its MCP operations.
//! - `admin::forms`: the screens (S15, S16 and the submissions).
//!
//! **Cached pages.** A page with a form is still served from the rendered store. Its form holds
//! a token signed with this install's key over the form's id and the moment the page was
//! rendered; no session is involved, so every visitor of the cached page gets the same token.
//! See [`token`] for what it proves and what it doesn't.
//!
//! **Invalidation.** A page showing a form depends on `form:<machine name>` (saving or deleting
//! the form rebuilds it) and `forms` (the nightly refresh rebuilds pages whose token is a week
//! old, so a token never nears its 30-day limit on a live page).

pub mod api;
pub mod ops;
pub mod public;
pub mod token;
pub mod work;

use crate::content::error::{FieldError, Problem, Result};
use crate::content::render::{self, Purge};
use crate::content::{Actor, audit};
use crate::taxonomy::{check_names, machine};
use crate::timing;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

pub use crate::auth::permissions::{FORMS_CHANGE, FORMS_SUBMISSIONS_VIEW};
pub use public::routes;

/// The largest file a question can accept, in MB.
pub const MAX_FILE_MB: u32 = 25;
/// The most questions one form can have.
pub const MAX_QUESTIONS: usize = 60;
/// Short answers are cut off here; long ones at [`LONG_MAX`].
pub const SHORT_MAX: usize = 500;
pub const LONG_MAX: usize = 10_000;

/// What kind of answer a question takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    ShortText,
    LongText,
    Email,
    Phone,
    Number,
    Date,
    /// One of the options (radio buttons).
    Single,
    /// Any of the options (checkboxes).
    Multiple,
    /// One checkbox: "I agree".
    Checkbox,
    /// A file, kept in the media store (never the public library).
    File,
}

impl Kind {
    pub const ALL: [Kind; 10] = [
        Kind::ShortText,
        Kind::LongText,
        Kind::Email,
        Kind::Phone,
        Kind::Number,
        Kind::Date,
        Kind::Single,
        Kind::Multiple,
        Kind::Checkbox,
        Kind::File,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Kind::ShortText => "short_text",
            Kind::LongText => "long_text",
            Kind::Email => "email",
            Kind::Phone => "phone",
            Kind::Number => "number",
            Kind::Date => "date",
            Kind::Single => "single",
            Kind::Multiple => "multiple",
            Kind::Checkbox => "checkbox",
            Kind::File => "file",
        }
    }

    pub fn parse(s: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.as_str() == s)
    }

    /// "Short text"
    pub fn label(self) -> &'static str {
        match self {
            Kind::ShortText => "Short text",
            Kind::LongText => "Long text",
            Kind::Email => "Email",
            Kind::Phone => "Phone",
            Kind::Number => "Number",
            Kind::Date => "Date",
            Kind::Single => "One choice",
            Kind::Multiple => "Several choices",
            Kind::Checkbox => "Checkbox",
            Kind::File => "File upload",
        }
    }

    pub fn has_options(self) -> bool {
        matches!(self, Kind::Single | Kind::Multiple)
    }
}

/// Show a question only when an earlier question's answer equals `equals` (for several
/// choices: includes it; for a checkbox: `yes`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    pub question: String,
    pub equals: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Question {
    /// Short and stable (`q4k2m9`): the answer's key and the input's name.
    #[serde(default)]
    pub id: String,
    pub kind: Kind,
    pub label: String,
    #[serde(default)]
    pub help: String,
    #[serde(default)]
    pub required: bool,
    /// For one choice and several choices.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    /// For a file: the largest accepted, in MB (default 10).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_mb: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_if: Option<Rule>,
}

impl Question {
    pub fn new(kind: Kind) -> Self {
        Question {
            id: new_question_id(),
            kind,
            label: String::new(),
            help: String::new(),
            required: false,
            options: if kind.has_options() {
                vec!["Yes".into(), "No".into()]
            } else {
                Vec::new()
            },
            max_mb: (kind == Kind::File).then_some(10),
            show_if: None,
        }
    }

    pub fn max_bytes(&self) -> usize {
        self.max_mb.unwrap_or(10).clamp(1, MAX_FILE_MB) as usize * 1_000_000
    }

    /// "Formatted text, required" (S16's line under each question).
    pub fn summary(&self) -> String {
        let mut s = format!(
            "{}, {}",
            self.kind.label(),
            if self.required {
                "required"
            } else {
                "optional"
            }
        );
        if self.show_if.is_some() {
            s.push_str(", shown by a rule");
        }
        s
    }
}

/// `q` and six letters or digits.
pub fn new_question_id() -> String {
    const ABC: &[u8] = b"abcdefghijkmnpqrstuvwxyz23456789";
    let mut s = String::from("q");
    for _ in 0..6 {
        s.push(ABC[rand::random_range(0..ABC.len())] as char);
    }
    s
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    #[default]
    Draft,
    Published,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Draft => "draft",
            Status::Published => "published",
        }
    }
    pub fn parse(s: &str) -> Status {
        if s == "published" {
            Status::Published
        } else {
            Status::Draft
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Form {
    #[serde(skip_deserializing)]
    pub id: Uuid,
    #[serde(default)]
    pub machine_name: String,
    pub label: String,
    #[serde(default)]
    pub status: Status,
    #[serde(default)]
    pub questions: Vec<Question>,
    /// Shown after sending.
    #[serde(default = "default_confirmation")]
    pub confirmation: String,
    #[serde(default = "default_submit")]
    pub submit_label: String,
    /// Each answer is emailed here (by a job, never in the request).
    #[serde(default)]
    pub email_to: Vec<String>,
    /// Keep answers to read under Forms.
    #[serde(default = "yes")]
    pub store: bool,
    /// Days to keep answers; `None`: as Privacy and retention says (and never longer).
    #[serde(default)]
    pub keep_days: Option<i32>,
    /// The honeypot and the "too fast" check. The signed token is always checked.
    #[serde(default = "yes")]
    pub spam_check: bool,
}

fn default_confirmation() -> String {
    "Thank you. We have your answers.".into()
}
fn default_submit() -> String {
    "Send".into()
}
fn yes() -> bool {
    true
}

impl Default for Form {
    fn default() -> Self {
        Form {
            id: Uuid::nil(),
            machine_name: String::new(),
            label: String::new(),
            status: Status::Draft,
            questions: Vec::new(),
            confirmation: default_confirmation(),
            submit_label: default_submit(),
            email_to: Vec::new(),
            store: true,
            keep_days: None,
            spam_check: true,
        }
    }
}

impl Form {
    pub fn question(&self, id: &str) -> Option<&Question> {
        self.questions.iter().find(|q| q.id == id)
    }

    pub fn has_files(&self) -> bool {
        self.questions.iter().any(|q| q.kind == Kind::File)
    }

    pub fn has_rules(&self) -> bool {
        self.questions.iter().any(|q| q.show_if.is_some())
    }

    /// "Email to Inspections, and saved here" (S15's "Where answers go").
    pub fn destination(&self) -> String {
        let to = match self.email_to.as_slice() {
            [] => String::new(),
            [one] => format!("Email to {one}"),
            [one, rest @ ..] => format!("Email to {one} and {} more", rest.len()),
        };
        match (to.is_empty(), self.store) {
            (true, true) => "Saved here only".into(),
            (true, false) => "Nowhere yet".into(),
            (false, true) => format!("{to}, and saved here"),
            (false, false) => format!("{to} only"),
        }
    }
}

/// The columns a [`Row`] reads.
pub const COLUMNS: &str = "id, machine_name, label, status, questions, confirmation, submit_label, \
     email_to, store, keep_days, spam_check, \
     (SELECT coalesce(sum(t.total), 0)::bigint FROM form_tally t WHERE t.form_id = form.id) AS submission_count, \
     (SELECT coalesce(sum(t.unread), 0)::bigint FROM form_tally t WHERE t.form_id = form.id) AS unread_count";

#[derive(sqlx::FromRow)]
pub struct Row {
    id: Uuid,
    machine_name: String,
    label: String,
    status: String,
    questions: Value,
    confirmation: String,
    submit_label: String,
    email_to: Vec<String>,
    store: bool,
    keep_days: Option<i32>,
    spam_check: bool,
    pub submission_count: i64,
    pub unread_count: i64,
}

impl Row {
    pub fn form(&self) -> Form {
        Form {
            id: self.id,
            machine_name: self.machine_name.clone(),
            label: self.label.clone(),
            status: Status::parse(&self.status),
            questions: serde_json::from_value(self.questions.clone()).unwrap_or_default(),
            confirmation: self.confirmation.clone(),
            submit_label: self.submit_label.clone(),
            email_to: self.email_to.clone(),
            store: self.store,
            keep_days: self.keep_days,
            spam_check: self.spam_check,
        }
    }
}

pub async fn find(conn: &mut PgConnection, site: Uuid, name: &str) -> Result<Option<Row>> {
    Ok(timing::db(
        sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM form WHERE site_id = $1 AND machine_name = $2"
        ))
        .bind(site)
        .bind(name)
        .fetch_optional(conn),
    )
    .await?)
}

pub async fn get(conn: &mut PgConnection, site: Uuid, name: &str) -> Result<Row> {
    find(conn, site, name)
        .await?
        .ok_or_else(|| Problem::not_found("Form"))
}

/// A form of this site by id (the request's or job's site; outside any scope, the only one).
/// Another site's form is a missing one.
pub async fn by_id(conn: &mut PgConnection, id: Uuid) -> Result<Option<Row>> {
    Ok(timing::db(
        sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM form WHERE id = $1 AND site_id = COALESCE($2::uuid, site_only())"
        ))
        .bind(id)
        .bind(crate::sites::current())
        .fetch_optional(conn),
    )
    .await?)
}

/// Every form, by name, with its counts (one query: the counts are kept by triggers).
pub async fn list(conn: &mut PgConnection, site: Uuid) -> Result<Vec<Row>> {
    Ok(timing::db(
        sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM form WHERE site_id = $1 ORDER BY lower(label), id"
        ))
        .bind(site)
        .fetch_all(conn),
    )
    .await?)
}

/// The JSON an agent or the API sees for a form.
pub fn view(r: &Row) -> Value {
    let mut v = serde_json::to_value(r.form()).unwrap_or(Value::Null);
    v["submissions"] = json!({"total": r.submission_count, "unread": r.unread_count});
    v["where_answers_go"] = json!(r.form().destination());
    v
}

/// The longest a form may keep answers: Settings › Privacy and retention (T11).
pub async fn site_keep_days(db: &sqlx::PgPool) -> i64 {
    crate::admin::settings::store::get::<crate::admin::settings::store::Privacy>(db)
        .await
        .submissions_days
        .max(1)
}

/// Is this a plausible email address? (One `@`, a dot after it, no spaces.)
pub fn plausible_email(s: &str) -> bool {
    let s = s.trim();
    let Some((user, host)) = s.split_once('@') else {
        return false;
    };
    !user.is_empty()
        && host.contains('.')
        && !host.starts_with('.')
        && !host.ends_with('.')
        && !s.contains(char::is_whitespace)
        && !host.contains('@')
        && s.len() <= 254
}

/// Checks a definition; errors use the input's paths (`questions[2].label`).
pub fn check(f: &Form) -> Result<()> {
    let mut errors = Vec::new();
    check_names(&f.label, &f.machine_name, &mut errors);
    if f.questions.len() > MAX_QUESTIONS {
        errors.push(FieldError::new(
            "questions",
            "too_many",
            format!("A form can have at most {MAX_QUESTIONS} questions."),
        ));
    }
    let mut seen: Vec<&str> = Vec::new();
    for (i, q) in f.questions.iter().enumerate() {
        let at = |k: &str| format!("questions[{i}].{k}");
        if q.id.is_empty()
            || q.id.len() > 24
            || !q.id.starts_with(|c: char| c.is_ascii_lowercase())
            || !q
                .id
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        {
            errors.push(FieldError::new(
                at("id"),
                "id",
                "A question id is lower case letters, digits and underscores.",
            ));
        } else if seen.contains(&q.id.as_str()) {
            errors.push(FieldError::new(
                at("id"),
                "exists",
                "Two questions have the same id.",
            ));
        }
        if q.label.trim().is_empty() {
            errors.push(FieldError::new(
                at("label"),
                "required",
                "Write the question.",
            ));
        } else if q.label.chars().count() > 200 {
            errors.push(FieldError::new(
                at("label"),
                "length",
                "Keep the question under 200 characters.",
            ));
        }
        if q.help.chars().count() > 500 {
            errors.push(FieldError::new(
                at("help"),
                "length",
                "Keep the help text under 500 characters.",
            ));
        }
        if q.kind.has_options() {
            let opts: Vec<&str> = q.options.iter().map(|o| o.trim()).collect();
            if opts.iter().filter(|o| !o.is_empty()).count() < 2 {
                errors.push(FieldError::new(
                    at("options"),
                    "required",
                    "Give at least two choices, one per line.",
                ));
            } else if opts.iter().enumerate().any(|(k, o)| opts[..k].contains(o)) {
                errors.push(FieldError::new(
                    at("options"),
                    "exists",
                    "Each choice must be different.",
                ));
            }
        }
        if q.kind == Kind::File && !(1..=MAX_FILE_MB).contains(&q.max_mb.unwrap_or(10)) {
            errors.push(FieldError::new(
                at("max_mb"),
                "range",
                format!("Accept files of 1 to {MAX_FILE_MB} MB."),
            ));
        }
        if let Some(r) = &q.show_if {
            match f.questions[..i].iter().find(|p| p.id == r.question) {
                None => errors.push(FieldError::new(
                    at("show_if"),
                    "unknown",
                    "A rule can only look at a question above this one.",
                )),
                Some(src) if src.kind == Kind::File => errors.push(FieldError::new(
                    at("show_if"),
                    "kind",
                    "A rule can't look at a file question.",
                )),
                Some(src) if src.kind.has_options() && !src.options.contains(&r.equals) => errors
                    .push(FieldError::new(
                        at("show_if"),
                        "unknown",
                        format!(
                            "“{}” is not one of the choices of “{}”.",
                            r.equals, src.label
                        ),
                    )),
                Some(src) if r.equals.trim().is_empty() && src.kind.has_options() => {
                    errors.push(FieldError::new(
                        at("show_if"),
                        "required",
                        "Say which answer shows this question.",
                    ))
                }
                _ => {}
            }
        }
        seen.push(&q.id);
    }
    for (i, e) in f.email_to.iter().enumerate() {
        if !plausible_email(e) {
            errors.push(FieldError::new(
                format!("email_to[{i}]"),
                "email",
                format!("“{e}” is not an email address, like name@example.org."),
            ));
        }
    }
    if f.email_to.len() > 10 {
        errors.push(FieldError::new(
            "email_to",
            "too_many",
            "Send to at most 10 addresses.",
        ));
    }
    if !f.store && f.email_to.is_empty() {
        errors.push(FieldError::new(
            "store",
            "nowhere",
            "Answers have to go somewhere: save them here, or email them.",
        ));
    }
    if !f.store && f.has_files() {
        errors.push(FieldError::new(
            "store",
            "files",
            "A form with a file question saves its answers here, so the files have somewhere to live.",
        ));
    }
    if f.confirmation.trim().is_empty() {
        errors.push(FieldError::new(
            "confirmation",
            "required",
            "Say what people see after sending.",
        ));
    } else if f.confirmation.chars().count() > 2000 {
        errors.push(FieldError::new(
            "confirmation",
            "length",
            "Keep the message under 2,000 characters.",
        ));
    }
    if f.submit_label.trim().is_empty() || f.submit_label.chars().count() > 40 {
        errors.push(FieldError::new(
            "submit_label",
            "required",
            "Name the send button in 1 to 40 characters.",
        ));
    }
    if f.keep_days.is_some_and(|d| d < 1) {
        errors.push(FieldError::new(
            "keep_days",
            "range",
            "Keep answers for at least a day.",
        ));
    }
    Problem::from_errors(errors)
}

/// Tidies what people type: trims, drops empty choices and addresses, fills missing ids.
pub fn tidy(f: &mut Form) {
    f.label = f.label.trim().to_owned();
    f.submit_label = f.submit_label.trim().to_owned();
    f.confirmation = f.confirmation.trim().to_owned();
    f.email_to = f
        .email_to
        .iter()
        .map(|e| e.trim().to_owned())
        .filter(|e| !e.is_empty())
        .collect();
    for q in &mut f.questions {
        if q.id.is_empty() {
            q.id = new_question_id();
        }
        q.label = q.label.trim().to_owned();
        q.help = q.help.trim().to_owned();
        q.options = q
            .options
            .iter()
            .map(|o| o.trim().to_owned())
            .filter(|o| !o.is_empty())
            .collect();
        if !q.kind.has_options() {
            q.options.clear();
        }
        if q.kind != Kind::File {
            q.max_mb = None;
        } else if q.max_mb.is_none() {
            q.max_mb = Some(10);
        }
        if let Some(r) = &mut q.show_if {
            r.equals = r.equals.trim().to_owned();
        }
    }
}

/// Creates (`existing = false`) or replaces a form. Pages showing it are rebuilt.
pub async fn save(
    conn: &mut PgConnection,
    site: Uuid,
    actor: &Actor,
    mut f: Form,
    existing: bool,
) -> Result<(Row, Purge)> {
    actor.require(FORMS_CHANGE)?;
    if !existing && f.machine_name.trim().is_empty() {
        f.machine_name = machine(&f.label);
    }
    tidy(&mut f);
    check(&f)?;
    let old = find(conn, site, &f.machine_name).await?;
    match (&old, existing) {
        (None, true) => return Err(Problem::not_found("Form")),
        (Some(_), false) => {
            return Err(Problem::validation(vec![FieldError::new(
                "machine_name",
                "exists",
                format!("There is already a form called {}.", f.machine_name),
            )]));
        }
        _ => {}
    }
    let questions = serde_json::to_value(&f.questions)?;
    timing::db(
        sqlx::query(
            "INSERT INTO form (id, site_id, machine_name, label, status, questions, confirmation,
                               submit_label, email_to, store, keep_days, spam_check, updated_by)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
             ON CONFLICT (site_id, machine_name) DO UPDATE SET
                label = excluded.label, status = excluded.status, questions = excluded.questions,
                confirmation = excluded.confirmation, submit_label = excluded.submit_label,
                email_to = excluded.email_to, store = excluded.store,
                keep_days = excluded.keep_days, spam_check = excluded.spam_check,
                updated_by = excluded.updated_by, updated_at = now()",
        )
        .bind(Uuid::now_v7())
        .bind(site)
        .bind(&f.machine_name)
        .bind(&f.label)
        .bind(f.status.as_str())
        .bind(questions)
        .bind(&f.confirmation)
        .bind(&f.submit_label)
        .bind(&f.email_to)
        .bind(f.store)
        .bind(f.keep_days)
        .bind(f.spam_check)
        .bind(actor.id)
        .execute(&mut *conn),
    )
    .await?;
    audit::record(
        conn,
        actor.id,
        if existing {
            "form.update"
        } else {
            "form.create"
        },
        "form",
        &f.machine_name,
        old.as_ref()
            .map(|o| serde_json::to_value(o.form()).unwrap_or(Value::Null)),
        Some(serde_json::to_value(&f)?),
    )
    .await?;
    let purge = render::invalidate(conn, Some(site), &[dep_key(&f.machine_name)]).await?;
    Ok((get(conn, site, &f.machine_name).await?, purge))
}

/// Deletes a form and everything sent with it (files too, by a job).
pub async fn delete(
    conn: &mut PgConnection,
    site: Uuid,
    actor: &Actor,
    name: &str,
) -> Result<Purge> {
    actor.require(FORMS_CHANGE)?;
    let r = get(conn, site, name).await?;
    let keys: Vec<String> = timing::db(
        sqlx::query_scalar(
            "SELECT DISTINCT unnest(file_keys) FROM form_submission WHERE form_id = $1",
        )
        .bind(r.id)
        .fetch_all(&mut *conn),
    )
    .await?;
    timing::db(
        sqlx::query("DELETE FROM form WHERE id = $1")
            .bind(r.id)
            .execute(&mut *conn),
    )
    .await?;
    work::forget_files(&mut *conn, keys).await?;
    audit::record(
        conn,
        actor.id,
        "form.delete",
        "form",
        name,
        Some(serde_json::to_value(r.form())?),
        None,
    )
    .await?;
    render::invalidate(conn, Some(site), &[dep_key(name)]).await
}

/// The dependency key of a page showing the form called `name`.
pub fn dep_key(name: &str) -> String {
    format!("form:{name}")
}

/// Every page with a form also carries this key (the nightly refresh finds them by it).
pub const ANY_FORM: &str = "forms";

// ---------------------------------------------------------------------------------------------
// Answers

/// What a visitor sent, as typed: every value for each name, and the files.
#[derive(Clone, Debug, Default)]
pub struct Entry {
    pub values: Vec<(String, String)>,
    pub files: Vec<Upload>,
}

/// One uploaded file, before it is stored.
#[derive(Clone, Debug)]
pub struct Upload {
    pub name: String,
    pub filename: String,
    pub bytes: axum::body::Bytes,
}

impl Entry {
    pub fn get(&self, name: &str) -> &str {
        self.values
            .iter()
            .find(|(k, _)| k == name)
            .map_or("", |(_, v)| v.as_str())
    }
    pub fn all(&self, name: &str) -> Vec<&str> {
        self.values
            .iter()
            .filter(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
            .collect()
    }
    pub fn file(&self, name: &str) -> Option<&Upload> {
        self.files
            .iter()
            .find(|f| f.name == name && !f.bytes.is_empty())
    }
}

/// Does the answer to `src` satisfy `rule`? (Text compares without case or outer spaces.)
fn rule_holds(src: &Question, rule: &Rule, e: &Entry) -> bool {
    match src.kind {
        Kind::Multiple => e.all(&src.id).iter().any(|v| *v == rule.equals),
        Kind::Single => e.get(&src.id) == rule.equals,
        Kind::Checkbox => {
            let on = !e.get(&src.id).is_empty();
            let want = matches!(rule.equals.to_lowercase().as_str(), "yes" | "on" | "true");
            on == want
        }
        // A typed answer: any answer when the rule names none, else that answer.
        _ if rule.equals.trim().is_empty() => !e.get(&src.id).trim().is_empty(),
        _ => e
            .get(&src.id)
            .trim()
            .eq_ignore_ascii_case(rule.equals.trim()),
    }
}

/// Which questions are shown for this entry, in order. A question whose rule looks at a hidden
/// question is hidden too.
pub fn shown(f: &Form, e: &Entry) -> Vec<bool> {
    let mut out: Vec<bool> = Vec::with_capacity(f.questions.len());
    for q in &f.questions {
        let on = match &q.show_if {
            None => true,
            Some(r) => f
                .questions
                .iter()
                .position(|p| p.id == r.question)
                .filter(|&k| k < out.len() && out[k])
                .is_some_and(|k| rule_holds(&f.questions[k], r, e)),
        };
        out.push(on);
    }
    out
}

/// A checked answer, ready to store; files are named, not stored yet.
pub struct Checked {
    pub answers: Map<String, Value>,
    /// `(question id, upload)` for each file to store.
    pub files: Vec<(String, Upload, crate::media::sniff::Sniffed)>,
}

/// "Answer “Where is it?”" style messages, by question id, in question order.
pub fn validate(f: &Form, e: &Entry) -> std::result::Result<Checked, Vec<(String, String)>> {
    let shown = shown(f, e);
    let mut errors = Vec::new();
    let mut answers = Map::new();
    let mut files = Vec::new();
    for (q, on) in f.questions.iter().zip(shown) {
        if !on {
            continue;
        }
        let name = q.label.trim_end_matches([':', '.']);
        let raw = e.get(&q.id).trim();
        let mut err = |m: String| errors.push((q.id.clone(), m));
        match q.kind {
            Kind::ShortText
            | Kind::LongText
            | Kind::Phone
            | Kind::Email
            | Kind::Number
            | Kind::Date => {
                let max = if q.kind == Kind::LongText {
                    LONG_MAX
                } else {
                    SHORT_MAX
                };
                if raw.is_empty() {
                    if q.required {
                        err(match q.kind {
                            Kind::Email => format!("Enter an email address for “{name}”"),
                            Kind::Phone => format!("Enter a phone number for “{name}”"),
                            Kind::Number => format!("Enter a number for “{name}”"),
                            Kind::Date => format!("Enter a date for “{name}”"),
                            _ => format!("Answer “{name}”"),
                        });
                    }
                    continue;
                }
                if raw.chars().count() > max {
                    err(format!(
                        "“{name}” must be {} characters or fewer",
                        crate::admin::structure::thousands(max as i64)
                    ));
                    continue;
                }
                let ok = match q.kind {
                    Kind::Email => plausible_email(raw),
                    Kind::Phone => {
                        raw.chars().filter(char::is_ascii_digit).count() >= 5
                            && raw
                                .chars()
                                .all(|c| c.is_ascii_digit() || " +-().".contains(c))
                    }
                    Kind::Number => raw
                        .replace(',', "")
                        .parse::<f64>()
                        .is_ok_and(f64::is_finite),
                    Kind::Date => chrono::NaiveDate::parse_from_str(raw, "%Y-%m-%d").is_ok(),
                    _ => true,
                };
                if !ok {
                    err(match q.kind {
                        Kind::Email => {
                            "Enter an email address in the right form, like name@example.org"
                                .to_owned()
                        }
                        Kind::Phone => format!(
                            "Enter a phone number for “{name}” using digits, spaces and + ( ) -"
                        ),
                        Kind::Number => format!("Enter “{name}” as a number, like 12 or 3.5"),
                        _ => format!("Enter “{name}” as a real date, like 2027-03-31"),
                    });
                    continue;
                }
                answers.insert(q.id.clone(), Value::String(raw.to_owned()));
            }
            Kind::Single => {
                if raw.is_empty() {
                    if q.required {
                        err(format!("Choose an answer for “{name}”"));
                    }
                } else if q.options.iter().any(|o| o == raw) {
                    answers.insert(q.id.clone(), Value::String(raw.to_owned()));
                } else {
                    err(format!("Choose one of the answers for “{name}”"));
                }
            }
            Kind::Multiple => {
                let picked: Vec<&str> =
                    e.all(&q.id).into_iter().filter(|v| !v.is_empty()).collect();
                if picked.iter().any(|v| !q.options.iter().any(|o| o == v)) {
                    err(format!("Choose from the answers for “{name}”"));
                } else if picked.is_empty() {
                    if q.required {
                        err(format!("Choose at least one answer for “{name}”"));
                    }
                } else {
                    // In the options' order, once each.
                    let v: Vec<Value> = q
                        .options
                        .iter()
                        .filter(|o| picked.contains(&o.as_str()))
                        .map(|o| Value::String(o.clone()))
                        .collect();
                    answers.insert(q.id.clone(), Value::Array(v));
                }
            }
            Kind::Checkbox => {
                if raw.is_empty() {
                    if q.required {
                        err(format!("Tick “{name}” to go on"));
                    }
                } else {
                    answers.insert(q.id.clone(), Value::String("yes".into()));
                }
            }
            Kind::File => match e.file(&q.id) {
                None => {
                    if q.required {
                        err(format!("Choose a file for “{name}”"));
                    }
                }
                Some(u) if u.bytes.len() > q.max_bytes() => err(format!(
                    "The file for “{name}” must be smaller than {} MB",
                    q.max_bytes() / 1_000_000
                )),
                Some(u) => match crate::media::sniff::sniff(&u.bytes) {
                    Some(t) => files.push((q.id.clone(), u.clone(), t)),
                    None => err(format!(
                        "The file for “{name}” must be a photo (JPEG, PNG, GIF, WebP), a PDF or an Office file"
                    )),
                },
            },
        }
    }
    if errors.is_empty() {
        Ok(Checked { answers, files })
    } else {
        Err(errors)
    }
}

/// One answer as plain text (CSV, email, the submission screen).
pub fn answer_text(q: &Question, v: Option<&Value>) -> String {
    match (q.kind, v) {
        (_, None | Some(Value::Null)) => String::new(),
        (Kind::Checkbox, Some(_)) => "Yes".into(),
        (_, Some(Value::Array(a))) => a
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("; "),
        (Kind::File, Some(o)) => {
            let name = o.get("name").and_then(Value::as_str).unwrap_or("file");
            let size = o.get("size").and_then(Value::as_i64).unwrap_or(0);
            format!("{name} ({})", crate::media::human_size(size))
        }
        (_, Some(Value::String(s))) => s.clone(),
        (_, Some(other)) => other.to_string(),
    }
}

/// A submission's reference, for the sender and for staff: the last eight hex digits of its
/// id (random in a v7 uuid), as `7F3A-2C9D`.
pub fn reference(id: Uuid) -> String {
    let h = id.simple().to_string().to_uppercase();
    format!("{}-{}", &h[24..28], &h[28..32])
}

/// The lower-case hex of something typed as a reference (`7f3a-2c9d`, `7F3A2C9D`), if it is one.
pub fn reference_hex(q: &str) -> Option<String> {
    let h: String = q.trim().chars().filter(|c| *c != '-').collect();
    (h.len() == 8 && h.chars().all(|c| c.is_ascii_hexdigit()) && q.trim().len() <= 9)
        .then(|| h.to_lowercase())
}

/// `365` → "1 year", `730` → "2 years", `90` → "90 days".
pub fn days_words(days: i64) -> String {
    match days {
        d if d % 365 == 0 && d >= 365 => {
            let y = d / 365;
            format!("{y} year{}", if y == 1 { "" } else { "s" })
        }
        180 => "6 months".into(),
        d => format!("{d} days"),
    }
}

#[cfg(test)]
mod site_tests;
#[cfg(test)]
mod tests;
