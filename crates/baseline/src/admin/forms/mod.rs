//! Forms under Structure: the forms list (S15), the builder (S16) and what people sent.
//! Server-rendered; nothing needs script.
//!
//! | Screen | Path | Needs |
//! |---|---|---|
//! | S15 Forms | `GET /admin/structure/forms` | either permission |
//! | S16 Form builder | `GET, POST /admin/structure/forms/{name}?q` (`new` to make one) | `forms.change` |
//! | Delete a form | `GET, POST /admin/structure/forms/{name}/delete` | `forms.change` |
//! | Answers | `GET /admin/structure/forms/{name}/answers?before` | `forms.submissions.view` |
//! | One answer | `GET /admin/structure/forms/{name}/answers/{id}`, `POST …/delete`, `GET …/files/{q}` | `forms.submissions.view` |
//! | CSV | `GET /admin/structure/forms/{name}/answers.csv`, streamed | `forms.submissions.view` |
//!
//! **The builder is one form**, like the listing builder: every question travels in it as
//! hidden fields, and the open one as visible fields. Edit, Done, Add question and Remove submit
//! the whole draft back to the same address and redraw it without saving; Save form saves.
//! Moving a question is its Position select (the accepted no-drag pattern).
//!
//! Every change goes through `crate::forms`, the same code the JSON API uses.

mod builder;
mod submissions;

use crate::AppState;
use crate::admin::gate::{self, SignedIn};
use crate::admin::structure::{PageError, PageResult};
use crate::auth::CurrentPrincipal;
use crate::content::{Actor, Problem};
use crate::forms::{self as svc, FORMS_CHANGE, FORMS_SUBMISSIONS_VIEW};
use crate::manifest::{Auth, Body, Route, Routes};
use askama::Template;
use axum::extract::{FromRequestParts, State};
use axum::http::request::Parts;
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use baseline_ui::{Crumb, Shell};
use sqlx::PgConnection;
use uuid::Uuid;

pub const BASE: &str = "/admin/structure/forms";

const PAGE: Route = Route {
    auth: Auth::Editor,
    ..Route::GET
};

/// A form post: sent once by the route check, never by the load test (it would change the
/// reference site).
const fn post(path: &'static str, data: &'static str) -> Route {
    Route {
        path,
        auth: Auth::Editor,
        body: Some(Body {
            content_type: "application/x-www-form-urlencoded",
            data,
        }),
        load_test: false,
        ..Route::POST
    }
}

const LIST: &[&str] = &[
    "crates/baseline/templates/admin/forms/list.html",
    "crates/baseline-ui/templates/kit/layout.html",
    "crates/baseline-ui/templates/kit/ui.html",
];

pub fn routes(r: Routes) -> Routes {
    let r = r.add(
        Route {
            path: BASE,
            templates: LIST,
            ..PAGE
        },
        get(list),
    );
    let r = builder::routes(r);
    submissions::routes(r)
}

// --- Who is acting --------------------------------------------------------------------------

/// The signed-in person or agent, with what they may do with forms.
pub struct Staff {
    pub name: String,
    pub actor: Actor,
    me: Option<CurrentPrincipal>,
}

impl Staff {
    pub fn can_change(&self) -> bool {
        self.actor.can(FORMS_CHANGE)
    }
    pub fn can_read(&self) -> bool {
        self.actor.can(FORMS_SUBMISSIONS_VIEW)
    }

    /// The 403 page (naming who can give access) unless they have `permission`.
    pub async fn need(&self, state: &AppState, permission: &str) -> Result<(), Response> {
        if self.actor.can(permission) {
            return Ok(());
        }
        Err(match &self.me {
            Some(me) => gate::forbidden(state, me, "Forms").await,
            None => crate::content::actor::forbidden(permission).into_response(),
        })
    }
}

/// Signed out goes to sign-in; without either forms permission is the 403 page; a post must
/// come from our own pages. In tests, content's placeholder header is accepted too.
impl FromRequestParts<AppState> for Staff {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Response> {
        if parts.method != Method::GET && parts.method != Method::HEAD {
            gate::same_origin(&parts.headers, state)?;
        }
        #[cfg(any(test, feature = "dev-principal"))]
        if let Some(actor) = crate::content::actor::dev_actor(&parts.headers) {
            return Ok(Staff {
                name: "Editor".into(),
                actor,
                me: None,
            });
        }
        let SignedIn(me) = SignedIn::from_request_parts(parts, state).await?;
        let actor = Actor::from_principal(&me);
        if !actor.can(FORMS_CHANGE) && !actor.can(FORMS_SUBMISSIONS_VIEW) {
            return Err(gate::forbidden(state, &me, "Forms").await);
        }
        Ok(Staff {
            name: me.name.clone(),
            actor,
            me: Some(me),
        })
    }
}

/// The admin shell for a Forms page, plus the site's id.
async fn shell(
    c: &mut PgConnection,
    staff: &Staff,
    crumbs: Vec<Crumb>,
) -> Result<(Shell, Uuid), Problem> {
    let mut all = vec![Crumb::link("Forms", BASE)];
    all.extend(crumbs);
    if all.len() == 1 {
        all = vec![Crumb::here("Forms")];
    }
    crate::admin::structure::shell(c, &staff.name, &staff.actor, "Forms", all).await
}

fn html(status: StatusCode, body: askama::Result<String>) -> PageResult {
    crate::admin::structure::html(status, body)
}

fn see_other(to: &str) -> Response {
    crate::admin::structure::see_other(to)
}

pub fn href(name: &str) -> String {
    format!("{BASE}/{name}")
}

fn thousands(n: i64) -> String {
    crate::admin::structure::thousands(n)
}

fn count(n: i64, one: &str, many: &str) -> String {
    crate::admin::structure::count(n, one, many)
}

// --- S15 ------------------------------------------------------------------------------------

struct Row {
    label: String,
    href: String,
    answers_href: String,
    questions: String,
    questions_n: usize,
    new: String,
    total: String,
    goes: String,
    published: bool,
}

#[derive(Template)]
#[template(path = "admin/forms/list.html")]
struct ListPage {
    shell: Shell,
    rows: Vec<Row>,
    can_change: bool,
    can_read: bool,
    total: String,
}

async fn list(State(s): State<AppState>, staff: Staff) -> PageResult {
    let mut c = s.db.acquire().await?;
    let (shell, site) = shell(&mut c, &staff, Vec::new()).await?;
    let rows = svc::list(&mut c, site).await?;
    let can_change = staff.can_change();
    let can_read = staff.can_read();
    let total = count(rows.len() as i64, "form", "forms");
    let rows = rows
        .iter()
        .map(|r| {
            let f = r.form();
            Row {
                href: if can_change {
                    href(&f.machine_name)
                } else {
                    format!("{}/answers", href(&f.machine_name))
                },
                answers_href: format!("{}/answers", href(&f.machine_name)),
                questions: count(f.questions.len() as i64, "question", "questions"),
                questions_n: f.questions.len(),
                new: thousands(r.unread_count),
                total: thousands(r.submission_count),
                goes: f.destination(),
                published: f.status == svc::Status::Published,
                label: f.label,
            }
        })
        .collect();
    html(
        StatusCode::OK,
        crate::timing::render(&ListPage {
            shell,
            rows,
            can_change,
            can_read,
            total,
        }),
    )
}

/// Problems a person can fix become form errors; anything else is passed on.
fn fixable(p: Problem) -> Result<Problem, PageError> {
    if crate::admin::structure::fixable(&p) {
        Ok(p)
    } else {
        Err(PageError(p))
    }
}

#[cfg(test)]
mod tests;
