//! P03 Invite people: one or many addresses, one role, the departments they can edit, and a
//! personal note; beside it, the email they will get. Over `auth::people::invite`.
use super::fmt;
use crate::AppState;
use crate::admin::gate::{self, SignedIn};
use crate::auth::{
    CurrentPrincipal,
    people::{self, InviteInput, RoleGrantInput},
    permissions,
};
use crate::manifest::{Auth, Body, Route, Routes};
use askama::Template;
use axum::{
    Form,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::{get, post},
};
use baseline_ui::{Choice, Crumb, Section, Shell};
use uuid::Uuid;

pub const BASE: &str = "/admin/people/invite";
const T: &[&str] = &["crates/baseline/templates/admin/people/invite.html"];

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
            path: BASE,
            auth: Auth::Admin,
            body: Some(Body {
                content_type: super::FORM,
                data: "emails=&role=",
            }),
            templates: T,
            expect_status: 400,
            kind: crate::manifest::Kind::Html,
            load_test: false, // sends email
            ..Route::POST
        },
        post(send),
    )
}

#[derive(Template)]
#[template(path = "admin/people/invite.html")]
struct InvitePage {
    shell: Shell,
    emails: String,
    roles: Vec<Choice>,
    role_help: String,
    /// Every department to tick: those known on the site, and any typed in.
    departments: Vec<(String, bool)>,
    new_department: String,
    note: String,
    /// (field id, message) for the summary at the top; an empty id has no link.
    problems: Vec<(String, String)>,
    problems_title: String,
    error_emails: String,
    error_role: String,
    send_label: String,
    from: String,
    site: String,
    preview_lead: String,
    days: i64,
}

#[derive(Default)]
pub struct InviteForm {
    emails: String,
    role: String,
    /// Ticked departments (`dep`, repeated).
    departments: Vec<String>,
    /// "Another department" (`dep_new`), for one the site doesn't know yet.
    new_department: String,
    note: String,
}

impl InviteForm {
    fn from_pairs(pairs: &[(String, String)]) -> InviteForm {
        let one = |k: &str| {
            pairs
                .iter()
                .find(|(a, _)| a == k)
                .map(|(_, v)| v.clone())
                .unwrap_or_default()
        };
        InviteForm {
            emails: one("emails"),
            role: one("role"),
            departments: pairs
                .iter()
                .filter(|(k, _)| k == "dep")
                .map(|(_, v)| v.trim().to_owned())
                .filter(|v| !v.is_empty())
                .collect(),
            new_department: one("dep_new").trim().to_owned(),
            note: one("note"),
        }
    }

    /// Ticked and typed departments, without repeats.
    fn all_departments(&self) -> Vec<String> {
        let mut out = self.departments.clone();
        for d in split_list(&self.new_department) {
            if !out.iter().any(|x| x.eq_ignore_ascii_case(&d)) {
                out.push(d);
            }
        }
        out
    }
}

/// Addresses from a pasted list: commas, semicolons, spaces or new lines between them,
/// "Name <a@b>" forms reduced to the address, duplicates dropped.
pub fn split_emails(s: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for part in s.split([',', ';', '\n', '\r', ' ', '\t']) {
        let p = part
            .trim()
            .trim_start_matches('<')
            .trim_end_matches('>')
            .trim();
        if p.is_empty() {
            continue;
        }
        let p = p.to_lowercase();
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

pub fn split_list(s: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for d in s.split([',', '\n']) {
        let d = d.trim();
        if !d.is_empty() && !out.iter().any(|x| x.eq_ignore_ascii_case(d)) {
            out.push(d.to_owned());
        }
    }
    out
}

fn looks_like_email(e: &str) -> bool {
    e.split_once('@').is_some_and(|(l, d)| {
        !l.is_empty() && d.contains('.') && !d.starts_with('.') && !d.ends_with('.')
    })
}

struct RoleOpt {
    id: Uuid,
    name: String,
    description: String,
}

async fn givable_roles(
    state: &AppState,
    me: &CurrentPrincipal,
) -> Result<Vec<RoleOpt>, sqlx::Error> {
    let rows: Vec<(Uuid, String, String, Vec<String>)> = crate::timing::db(
        sqlx::query_as("SELECT id, name, description, permissions FROM role ORDER BY name")
            .fetch_all(&state.db),
    )
    .await?;
    Ok(rows
        .into_iter()
        .filter(|(_, _, _, perms)| super::roles::can_give(me, perms))
        .map(|(id, name, description, _)| RoleOpt {
            id,
            name,
            description,
        })
        .collect())
}

pub(crate) async fn known_departments(state: &AppState) -> Vec<String> {
    crate::timing::db(
        sqlx::query_scalar(
            // The departments used on this site.
            "SELECT DISTINCT d FROM (SELECT unnest(departments) AS d FROM principal_role
                                      WHERE site_id IS NOT DISTINCT FROM COALESCE($1::uuid, site_only())
                                      UNION SELECT unnest(departments) FROM agent
                                      WHERE site_id IS NOT DISTINCT FROM COALESCE($1::uuid, site_only())) x
              ORDER BY d LIMIT 200",
        )
        .bind(crate::sites::current())
        .fetch_all(&state.db),
    )
    .await
    .unwrap_or_default()
}

/// "Priya Raman has set you up to update the Library and Parks and Recreation pages on the
/// Port Alder website, as an Author."
fn lead(from: &str, site: &str, role: &str, departments: &[String]) -> String {
    let what = if departments.is_empty() {
        "the pages".to_owned()
    } else {
        format!("the {} pages", fmt::and_list(departments))
    };
    if role.is_empty() {
        format!("{from} has invited you to the {site} website.")
    } else {
        format!(
            "{from} has set you up to update {what} on the {site} website, as {} {role}.",
            gate::article(role)
        )
    }
}

async fn render(
    state: &AppState,
    me: &CurrentPrincipal,
    f: InviteForm,
    errors: (String, String, String),
    status: StatusCode,
) -> Response {
    let roles = match givable_roles(state, me).await {
        Ok(r) => r,
        Err(e) => return gate::internal(e),
    };
    let site = gate::site(state).await;
    let selected = roles
        .iter()
        .find(|r| r.id.to_string() == f.role)
        .or_else(|| roles.iter().find(|r| r.name.eq_ignore_ascii_case("author")))
        .or_else(|| roles.iter().find(|r| r.name.eq_ignore_ascii_case("editor")))
        .or(roles.first());
    let sel_id = selected.map(|r| r.id.to_string()).unwrap_or_default();
    let deps = f.all_departments();
    // Only addresses that look like addresses count towards the button.
    let count = split_emails(&f.emails)
        .iter()
        .filter(|e| looks_like_email(e))
        .count()
        .max(1);
    let mut problems: Vec<(String, String)> = Vec::new();
    if !errors.0.is_empty() {
        problems.push(("emails".into(), errors.0.clone()));
    }
    if !errors.1.is_empty() {
        problems.push(("role".into(), errors.1.clone()));
    }
    if !errors.2.is_empty() {
        problems.push((String::new(), errors.2.clone()));
    }
    let problems_title = match problems.len() {
        0 => String::new(),
        1 => "Nothing was sent. Fix this:".to_owned(),
        n => format!("Nothing was sent. Fix these {n} problems:"),
    };
    let mut known = known_departments(state).await;
    for d in &deps {
        if !known.iter().any(|k| k.eq_ignore_ascii_case(d)) {
            known.push(d.clone());
        }
    }
    let from = if me.name.is_empty() {
        "An administrator".to_owned()
    } else {
        me.name.clone()
    };
    let page = InvitePage {
        shell: gate::shell(state, me)
            .await
            .at(Section::People, "People")
            .crumbs(vec![
                Crumb::link("People", "/admin/people"),
                Crumb::here("Invite people"),
            ]),
        roles: roles
            .iter()
            .map(|r| Choice::new(&r.id.to_string(), &r.name, "", r.id.to_string() == sel_id))
            .collect(),
        role_help: selected.map(|r| r.description.clone()).unwrap_or_default(),
        preview_lead: lead(
            &from,
            &site.name,
            selected.map(|r| r.name.as_str()).unwrap_or(""),
            &deps,
        ),
        emails: f.emails,
        departments: known
            .into_iter()
            .map(|k| {
                let on = deps.iter().any(|d| d.eq_ignore_ascii_case(&k));
                (k, on)
            })
            .collect(),
        new_department: String::new(),
        note: f.note,
        problems,
        problems_title,
        error_emails: errors.0,
        error_role: errors.1,
        send_label: if count > 1 {
            format!("Send {count} invitations")
        } else {
            "Send invitation".into()
        },
        from,
        site: site.name,
        days: state.auth.config.invitation_ttl.num_days(),
    };
    gate::render_status(status, &page)
}

async fn page(State(state): State<AppState>, SignedIn(me): SignedIn) -> Response {
    if let Err(r) = gate::require(&state, &me, permissions::PEOPLE_INVITE, "Invite people").await {
        return r;
    }
    render(
        &state,
        &me,
        InviteForm::default(),
        Default::default(),
        StatusCode::OK,
    )
    .await
}

async fn send(
    State(state): State<AppState>,
    headers: HeaderMap,
    SignedIn(me): SignedIn,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let f = InviteForm::from_pairs(&pairs);
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    if let Err(r) = gate::require(&state, &me, permissions::PEOPLE_INVITE, "Invite people").await {
        return r;
    }
    let emails = split_emails(&f.emails);
    let bad: Vec<&String> = emails.iter().filter(|e| !looks_like_email(e)).collect();
    let error_emails = if emails.is_empty() {
        "Enter at least one email address.".to_owned()
    } else if !bad.is_empty() {
        format!(
            "{} {} not an email address. Check for typos.",
            bad.iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            if bad.len() == 1 { "is" } else { "are" }
        )
    } else {
        String::new()
    };
    let role: Option<Uuid> = f.role.parse().ok();
    let error_role = match role {
        None => "Choose a role.".to_owned(),
        Some(_) if !me.can(permissions::PEOPLE_MANAGE) => {
            "Only someone who can change roles can invite with a role.".to_owned()
        }
        Some(id) => match givable_roles(&state, &me).await {
            Ok(r) if r.iter().any(|x| x.id == id) => String::new(),
            Ok(_) => "You can't give that role.".to_owned(),
            Err(e) => return gate::internal(e),
        },
    };
    if !error_emails.is_empty() || !error_role.is_empty() {
        return render(
            &state,
            &me,
            f,
            (error_emails, error_role, String::new()),
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    let roles = vec![RoleGrantInput {
        role_id: role.unwrap_or_default(),
        departments: f.all_departments(),
    }];
    let note = Some(f.note.trim().to_owned()).filter(|n| !n.is_empty());
    let mut failed: Vec<(String, String)> = Vec::new();
    let mut sent = 0;
    for email in &emails {
        let input = InviteInput {
            email: email.clone(),
            name: None,
            roles: roles.clone(),
            note: note.clone(),
        };
        match people::invite(&state, Some(&me), &input).await {
            Ok(_) => sent += 1,
            Err(e) => failed.push((email.clone(), e.message)),
        }
    }
    if failed.is_empty() {
        return gate::see_other(&format!("/admin/people?status=invited&sent={sent}"));
    }
    let mut again = f;
    again.emails = failed
        .iter()
        .map(|(e, _)| e.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let msg = format!(
        "{}{}",
        if sent > 0 {
            format!("Sent {}. ", fmt::count(sent, "invitation", "invitations"))
        } else {
            String::new()
        },
        failed
            .iter()
            .map(|(e, m)| format!("{e}: {m}"))
            .collect::<Vec<_>>()
            .join(" ")
    );
    render(
        &state,
        &me,
        again,
        (String::new(), String::new(), msg),
        StatusCode::BAD_REQUEST,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pasted_lists() {
        assert_eq!(
            split_emails("A@x.org, b@x.org\nDana <c@x.org>; a@x.org"),
            vec!["a@x.org", "b@x.org", "dana", "c@x.org"]
        );
        assert!(looks_like_email("a@x.org"));
        assert!(!looks_like_email("dana"));
        assert_eq!(
            split_list("Library, Parks, library"),
            vec!["Library", "Parks"]
        );
        assert_eq!(
            lead(
                "Priya",
                "Port Alder",
                "Author",
                &["Library".into(), "Parks".into()]
            ),
            "Priya has set you up to update the Library and Parks pages on the Port Alder website, as an Author."
        );
    }
}
