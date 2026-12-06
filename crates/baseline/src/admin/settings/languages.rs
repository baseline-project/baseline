//! T02 Settings › Languages: the site's languages (one default), each one's fallback chain,
//! what gets translated (per content type, and per field on a type's own page), and what
//! visitors see when a page has no translation. Every change goes through `content::languages`,
//! as the API's does.
use super::pages::{Frame, check_origin, done_of, frame, param, saved};
use crate::AppState;
use crate::admin::content::fmt;
use crate::admin::gate::{self, SignedIn};
use crate::auth::CurrentPrincipal;
use crate::content::languages::{self, AddInput, Missing, SettingsInput, UpdateInput};
use crate::content::{Actor, Problem, translations, types};
use askama::Template;
use axum::{
    extract::{Path, RawQuery, State},
    http::{HeaderMap, StatusCode},
    response::Response,
};
use baseline_ui::{Choice, Shell};
use std::collections::{BTreeMap, HashMap};

const PAGE: &str = "Languages";
const HOME: &str = "/admin/settings/languages";

fn posted(body: &str) -> Vec<(String, String)> {
    url::form_urlencoded::parse(body.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

fn get<'a>(p: &'a [(String, String)], k: &str) -> &'a str {
    p.iter()
        .find(|(kk, _)| kk == k)
        .map_or("", |(_, v)| v.as_str())
}

/// A problem from `content::languages` as the page shows it: the field it is about, the words.
fn field_errors(p: &Problem) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for e in &p.errors {
        out.entry(e.path.clone())
            .or_insert_with(|| e.message.clone());
    }
    if out.is_empty() {
        out.insert(String::new(), p.detail.clone().unwrap_or(p.title.clone()));
    }
    out
}

// ---- The list --------------------------------------------------------------------------------

pub struct LangRow {
    pub name: String,
    pub default: bool,
    pub live: bool,
    pub translated: String,
    pub href: String,
}

pub struct TypeChoice {
    pub name: String,
    pub label: String,
    pub on: bool,
    pub fields_href: String,
}

#[derive(Template)]
#[template(path = "admin/settings/languages.html")]
struct ListPage {
    shell: Shell,
    f: Frame,
    rows: Vec<LangRow>,
    types: Vec<TypeChoice>,
    missing: Vec<(String, String, bool)>,
}

async fn list_page(
    s: &AppState,
    f: Frame,
    status: StatusCode,
    form: Option<(Vec<String>, String)>,
) -> Response {
    let mut c = match s.db.acquire().await {
        Ok(c) => c,
        Err(e) => return gate::internal(e),
    };
    let r: Result<_, Problem> = async {
        let site = crate::content::items::current_site(&mut c).await?;
        let langs = languages::load(&mut c, site).await?;
        let settings = languages::settings(&mut c).await;
        let counts = translations::counts(&mut c, site).await?;
        let pages = translations::translatable_pages(&mut c, site, &settings.off_types).await?;
        let all = types::content_types(&mut c).await?;
        Ok((langs, settings, counts, pages, all))
    }
    .await;
    let (langs, settings, counts, pages, all) = match r {
        Ok(v) => v,
        Err(p) => return gate::internal(p.title),
    };
    let default = langs.default_language().name.clone();
    let rows = langs
        .list
        .iter()
        .map(|l| {
            let n = if l.is_default {
                pages
            } else {
                counts.get(&l.code).copied().unwrap_or(0)
            };
            LangRow {
                name: l.name.clone(),
                default: l.is_default,
                live: l.live,
                translated: format!("{} of {}", fmt::num(n), fmt::count(pages, "page", "pages")),
                href: format!("{HOME}/{}", l.code),
            }
        })
        .collect();
    let (on, missing) = match form {
        Some((on, m)) => (Some(on), m),
        None => (None, settings.missing.as_str().to_owned()),
    };
    let types = all
        .into_iter()
        .map(|t| TypeChoice {
            on: on.as_ref().map_or_else(
                || settings.type_translated(&t.ty.machine_name),
                |on| on.contains(&t.ty.machine_name),
            ),
            fields_href: format!("{HOME}/types/{}", t.ty.machine_name),
            name: t.ty.machine_name,
            label: t.ty.label,
        })
        .collect();
    let missing = [
        (
            "notice",
            format!("The {default} page, with a notice at the top"),
        ),
        ("not_found", "A page not found message".to_owned()),
        ("home", "The home page of that language".to_owned()),
    ]
    .into_iter()
    .map(|(v, l)| (v.to_owned(), l, v == missing))
    .collect();
    gate::render_status(
        status,
        &ListPage {
            shell: f.shell.clone(),
            f,
            rows,
            types,
            missing,
        },
    )
}

pub async fn list(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    RawQuery(q): RawQuery,
) -> Response {
    let f = match frame(&s, &me, PAGE, &done_of(&q)).await {
        Ok(f) => f,
        Err(r) => return r,
    };
    list_page(&s, f, StatusCode::OK, None).await
}

/// "What gets translated" and "When a page has no translation", saved together.
pub async fn save(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    headers: HeaderMap,
    body: String,
) -> Response {
    if let Err(r) = check_origin(&headers, &s) {
        return r;
    }
    let mut f = match frame(&s, &me, PAGE, "").await {
        Ok(f) => f,
        Err(r) => return r,
    };
    let p = posted(&body);
    let on: Vec<String> = p
        .iter()
        .filter(|(k, _)| k == "types")
        .map(|(_, v)| v.clone())
        .collect();
    let missing = get(&p, "missing").to_owned();
    let Some(m) = Missing::parse(&missing) else {
        f.error = "Choose what visitors see when a page has no translation.".into();
        f.problems = vec![(
            "missing-notice".into(),
            "Choose what visitors see when a page has no translation.".into(),
        )];
        return list_page(&s, f, StatusCode::UNPROCESSABLE_ENTITY, Some((on, missing))).await;
    };
    let actor = Actor::from_principal(&me);
    let r = async {
        let mut tx = s.db.begin().await?;
        let (_, purge) = languages::save_settings(
            &mut tx,
            &actor,
            SettingsInput {
                missing: Some(m),
                types: Some(on.clone()),
                fields: None,
            },
        )
        .await?;
        tx.commit().await?;
        Ok::<_, Problem>(purge)
    }
    .await;
    match r {
        Ok(purge) => {
            purge.send();
            saved(HOME, "saved")
        }
        Err(p) => {
            f.error = p
                .errors
                .first()
                .map_or(p.title.clone(), |e| e.message.clone());
            f.problems = vec![("type-page".into(), f.error.clone())];
            list_page(&s, f, StatusCode::UNPROCESSABLE_ENTITY, Some((on, missing))).await
        }
    }
}

// ---- One language ------------------------------------------------------------------------------

#[derive(Template)]
#[template(path = "admin/settings/language.html")]
struct LanguagePage {
    shell: Shell,
    f: Frame,
    adding: bool,
    action: String,
    code: String,
    name: String,
    native_name: String,
    live: bool,
    is_default: bool,
    default_name: String,
    /// Languages to add (adding only).
    options: Vec<Choice>,
    /// The fallback chain's selects: (id, label, options).
    fallback: Vec<(String, String, Vec<Choice>)>,
    /// "412 translated pages" (editing a language other than the default).
    translated: String,
    can_be_default: bool,
    confirm_remove: bool,
    remove_href: String,
    remove_title: String,
    errors: HashMap<String, String>,
}

impl LanguagePage {
    fn err(&self, k: &str) -> String {
        self.errors.get(k).cloned().unwrap_or_default()
    }
}

struct LangForm {
    code: String,
    name: String,
    native_name: String,
    live: bool,
    fallback: Vec<String>,
}

#[allow(clippy::too_many_arguments)]
async fn language_page(
    s: &AppState,
    mut f: Frame,
    code: Option<&str>,
    form: Option<LangForm>,
    errors: HashMap<String, String>,
    confirm_remove: bool,
    status: StatusCode,
) -> Response {
    let mut c = match s.db.acquire().await {
        Ok(c) => c,
        Err(e) => return gate::internal(e),
    };
    let site = match crate::content::items::current_site(&mut c).await {
        Ok(s) => s,
        Err(p) => return gate::internal(p.title),
    };
    let langs = match languages::load(&mut c, site).await {
        Ok(l) => l,
        Err(p) => return gate::internal(p.title),
    };
    let existing = match code {
        Some(code) => match langs.get(code) {
            Some(l) => Some(l.clone()),
            None => return gate::not_found(),
        },
        None => None,
    };
    let counts = translations::counts(&mut c, site).await.unwrap_or_default();
    let form = form.unwrap_or_else(|| match &existing {
        Some(l) => LangForm {
            code: l.code.clone(),
            name: l.name.clone(),
            native_name: l.native_name.clone(),
            live: l.live,
            fallback: l.fallback.clone(),
        },
        None => LangForm {
            code: String::new(),
            name: String::new(),
            native_name: String::new(),
            live: false,
            fallback: Vec::new(),
        },
    });
    let adding = existing.is_none();
    f.heading = match &existing {
        Some(l) => l.name.clone(),
        None => "Add a language".into(),
    };
    let mut options = vec![Choice::new(
        "",
        "Choose a language",
        "",
        form.code.is_empty(),
    )];
    options.extend(
        languages::KNOWN
            .iter()
            .filter(|(c, _, _)| langs.get(c).is_none())
            .map(|(c, n, o)| {
                Choice::new(
                    c,
                    &if n == o {
                        (*n).to_owned()
                    } else {
                        format!("{n} ({o})")
                    },
                    "",
                    *c == form.code,
                )
            }),
    );
    let others: Vec<_> = langs
        .list
        .iter()
        .filter(|l| !l.is_default && l.code != form.code)
        .collect();
    let slots = others.len().min(3);
    let fallback = (0..slots)
        .map(|i| {
            let chosen = form.fallback.get(i).map(String::as_str).unwrap_or("");
            let none = if i == 0 {
                format!("{} only", langs.default_language().name)
            } else {
                "Nothing more".to_owned()
            };
            let mut opts = vec![Choice::new("", &none, "", chosen.is_empty())];
            opts.extend(others.iter().map(|l| {
                Choice::new(
                    &l.code,
                    &if l.live {
                        l.name.clone()
                    } else {
                        format!("{} (not live yet)", l.name)
                    },
                    "",
                    l.code == chosen,
                )
            }));
            (
                format!("fallback-{i}"),
                if i == 0 {
                    "First try".to_owned()
                } else {
                    "Then try".to_owned()
                },
                opts,
            )
        })
        .collect();
    let n = existing
        .as_ref()
        .map_or(0, |l| counts.get(&l.code).copied().unwrap_or(0));
    let page = LanguagePage {
        shell: f.shell.clone(),
        action: match &existing {
            Some(l) => format!("{HOME}/{}", l.code),
            None => format!("{HOME}/new"),
        },
        is_default: existing.as_ref().is_some_and(|l| l.is_default),
        default_name: langs.default_language().name.clone(),
        translated: fmt::count(n, "translated page", "translated pages"),
        can_be_default: existing.as_ref().is_some_and(|l| !l.is_default) && n == 0,
        remove_href: existing
            .as_ref()
            .map(|l| format!("{HOME}/{}?remove=1", l.code))
            .unwrap_or_default(),
        remove_title: format!("Remove {}?", form.name),
        adding,
        code: form.code,
        name: form.name,
        native_name: form.native_name,
        live: form.live,
        options,
        fallback,
        confirm_remove,
        errors,
        f,
    };
    gate::render_status(status, &page)
}

pub async fn new_language(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    RawQuery(q): RawQuery,
) -> Response {
    let f = match frame(&s, &me, PAGE, &done_of(&q)).await {
        Ok(f) => f,
        Err(r) => return r,
    };
    language_page(&s, f, None, None, HashMap::new(), false, StatusCode::OK).await
}

pub async fn language(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    Path(code): Path<String>,
    RawQuery(q): RawQuery,
) -> Response {
    let f = match frame(&s, &me, PAGE, &done_of(&q)).await {
        Ok(f) => f,
        Err(r) => return r,
    };
    let confirm = param(&q, "remove") == "1";
    language_page(
        &s,
        f,
        Some(&code),
        None,
        HashMap::new(),
        confirm,
        StatusCode::OK,
    )
    .await
}

fn read_form(p: &[(String, String)], code: &str) -> LangForm {
    LangForm {
        code: code.to_owned(),
        name: get(p, "name").trim().to_owned(),
        native_name: get(p, "native_name").trim().to_owned(),
        live: !get(p, "live").is_empty(),
        fallback: (0..3)
            .map(|i| get(p, &format!("fallback-{i}")).to_owned())
            .filter(|c| !c.is_empty())
            .collect(),
    }
}

async fn problem_page(
    s: &AppState,
    mut f: Frame,
    code: Option<&str>,
    form: LangForm,
    p: Problem,
) -> Response {
    let errors = field_errors(&p);
    f.error = if p.errors.is_empty() {
        p.detail.clone().unwrap_or(p.title.clone())
    } else {
        "Check the fields marked below.".into()
    };
    f.problems = p
        .errors
        .iter()
        .map(|e| {
            let id = match e.path.as_str() {
                "fallback" => "fallback-0",
                other => other,
            };
            (id.to_owned(), e.message.clone())
        })
        .collect();
    let status = if p.status == StatusCode::NOT_FOUND {
        StatusCode::NOT_FOUND
    } else {
        StatusCode::UNPROCESSABLE_ENTITY
    };
    language_page(s, f, code, Some(form), errors, false, status).await
}

pub async fn add(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    headers: HeaderMap,
    body: String,
) -> Response {
    if let Err(r) = check_origin(&headers, &s) {
        return r;
    }
    let f = match frame(&s, &me, PAGE, "").await {
        Ok(f) => f,
        Err(r) => return r,
    };
    let p = posted(&body);
    let form = read_form(&p, get(&p, "code"));
    let actor = Actor::from_principal(&me);
    let r = async {
        let mut tx = s.db.begin().await?;
        let (l, purge) = languages::add(
            &mut tx,
            &actor,
            AddInput {
                code: form.code.clone(),
                name: Some(form.name.clone()),
                native_name: Some(form.native_name.clone()),
                live: form.live,
                fallback: form.fallback.clone(),
            },
        )
        .await?;
        tx.commit().await?;
        Ok::<_, Problem>((l, purge))
    }
    .await;
    match r {
        Ok((_, purge)) => {
            purge.send();
            saved(HOME, "language-added")
        }
        Err(p) => problem_page(&s, f, None, form, p).await,
    }
}

pub async fn update(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    Path(code): Path<String>,
    headers: HeaderMap,
    body: String,
) -> Response {
    if let Err(r) = check_origin(&headers, &s) {
        return r;
    }
    let f = match frame(&s, &me, PAGE, "").await {
        Ok(f) => f,
        Err(r) => return r,
    };
    let p = posted(&body);
    let form = read_form(&p, &code);
    let make_default = get(&p, "do") == "default";
    let actor = Actor::from_principal(&me);
    let r = async {
        let mut tx = s.db.begin().await?;
        let (_, purge) = languages::update(
            &mut tx,
            &actor,
            &code,
            UpdateInput {
                name: Some(form.name.clone()),
                native_name: Some(form.native_name.clone()),
                live: Some(form.live),
                fallback: Some(form.fallback.clone()),
                make_default,
            },
        )
        .await?;
        tx.commit().await?;
        Ok::<_, Problem>(purge)
    }
    .await;
    match r {
        Ok(purge) => {
            purge.send();
            saved(
                HOME,
                if make_default {
                    "language-default"
                } else {
                    "saved"
                },
            )
        }
        Err(p) => problem_page(&s, f, Some(&code), form, p).await,
    }
}

pub async fn remove(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    Path(code): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = check_origin(&headers, &s) {
        return r;
    }
    let f = match frame(&s, &me, PAGE, "").await {
        Ok(f) => f,
        Err(r) => return r,
    };
    let actor = Actor::from_principal(&me);
    let r = async {
        let mut tx = s.db.begin().await?;
        let purge = languages::remove(&mut tx, &actor, &code).await?;
        tx.commit().await?;
        Ok::<_, Problem>(purge)
    }
    .await;
    match r {
        Ok(purge) => {
            purge.send();
            saved(HOME, "language-removed")
        }
        Err(p) if p.status == StatusCode::NOT_FOUND => gate::not_found(),
        Err(p) => {
            let mut f = f;
            f.error = p.title.clone();
            language_page(
                &s,
                f,
                Some(&code),
                None,
                HashMap::new(),
                false,
                StatusCode::CONFLICT,
            )
            .await
        }
    }
}

// ---- One content type's fields ---------------------------------------------------------------

pub struct FieldChoice {
    /// The form name: `f.<key>`.
    pub key: String,
    pub id: String,
    pub label: String,
    pub on: bool,
}

pub struct FieldGroup {
    pub title: String,
    pub fields: Vec<FieldChoice>,
}

#[derive(Template)]
#[template(path = "admin/settings/language_fields.html")]
struct FieldsPage {
    shell: Shell,
    f: Frame,
    type_name: String,
    type_on: bool,
    groups: Vec<FieldGroup>,
    /// Fields that are always the same in every language (numbers, dates, images…).
    fixed: Vec<String>,
}

async fn fields_page(s: &AppState, mut f: Frame, type_name: &str, status: StatusCode) -> Response {
    let mut c = match s.db.acquire().await {
        Ok(c) => c,
        Err(e) => return gate::internal(e),
    };
    let Ok(Some(ct)) = types::content_type(&mut c, type_name).await else {
        return gate::not_found();
    };
    let sts = match types::section_types(&mut c).await {
        Ok(v) => v,
        Err(p) => return gate::internal(p.title),
    };
    let settings = languages::settings(&mut c).await;
    f.heading = format!("{}: what gets translated", ct.label);
    let mut fixed = Vec::new();
    let mut groups = Vec::new();
    let mut page_fields = Vec::new();
    for fd in &ct.fields {
        if languages::translatable_kind(fd) {
            page_fields.push(FieldChoice {
                key: languages::field_key(None, &fd.name),
                id: format!("f-{}", fd.name),
                label: fd.label.clone(),
                on: settings.field_translated(&ct.machine_name, None, fd),
            });
        } else {
            fixed.push(fd.label.clone());
        }
    }
    if !page_fields.is_empty() {
        groups.push(FieldGroup {
            title: format!("{} fields", ct.label),
            fields: page_fields,
        });
    }
    let mut allowed: Vec<&str> = ct
        .allowed_section_types
        .iter()
        .map(String::as_str)
        .collect();
    allowed.sort_by_key(|n| sts.get(*n).map(|s| s.label.clone()).unwrap_or_default());
    for name in allowed {
        let Some(st) = sts.get(name) else { continue };
        let fields: Vec<FieldChoice> = st
            .fields
            .iter()
            .filter(|fd| languages::translatable_kind(fd))
            .map(|fd| FieldChoice {
                key: languages::field_key(Some(&st.machine_name), &fd.name),
                id: format!("f-{}-{}", st.machine_name, fd.name),
                label: fd.label.clone(),
                on: settings.field_translated(&ct.machine_name, Some(&st.machine_name), fd),
            })
            .collect();
        if !fields.is_empty() {
            groups.push(FieldGroup {
                title: format!("{} section", st.label),
                fields,
            });
        }
    }
    gate::render_status(
        status,
        &FieldsPage {
            shell: f.shell.clone(),
            type_on: settings.type_translated(&ct.machine_name),
            type_name: ct.machine_name,
            groups,
            fixed,
            f,
        },
    )
}

pub async fn type_fields(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    Path(name): Path<String>,
    RawQuery(q): RawQuery,
) -> Response {
    let f = match frame(&s, &me, PAGE, &done_of(&q)).await {
        Ok(f) => f,
        Err(r) => return r,
    };
    fields_page(&s, f, &name, StatusCode::OK).await
}

pub async fn save_type_fields(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    Path(name): Path<String>,
    headers: HeaderMap,
    body: String,
) -> Response {
    if let Err(r) = check_origin(&headers, &s) {
        return r;
    }
    let f = match frame(&s, &me, PAGE, "").await {
        Ok(f) => f,
        Err(r) => return r,
    };
    let choices: BTreeMap<String, bool> = posted(&body)
        .into_iter()
        .filter_map(|(k, v)| {
            let key = k.strip_prefix("f.")?.to_owned();
            Some((key, v == "translate"))
        })
        .collect();
    let actor = Actor::from_principal(&me);
    let r = async {
        let mut tx = s.db.begin().await?;
        let mut fields = BTreeMap::new();
        fields.insert(name.clone(), choices);
        let (_, purge) = languages::save_settings(
            &mut tx,
            &actor,
            SettingsInput {
                fields: Some(fields),
                ..Default::default()
            },
        )
        .await?;
        tx.commit().await?;
        Ok::<_, Problem>(purge)
    }
    .await;
    match r {
        Ok(purge) => {
            purge.send();
            saved(&format!("{HOME}/types/{name}"), "saved")
        }
        Err(p) if p.status == StatusCode::UNPROCESSABLE_ENTITY => {
            fields_page(&s, f, &name, StatusCode::NOT_FOUND).await
        }
        Err(p) => gate::internal(p.title),
    }
}

/// Settings › Site basics' language: the default language, added if new.
pub async fn set_default(s: &AppState, me: &CurrentPrincipal, code: &str) -> Result<(), Problem> {
    let actor = Actor::from_principal(me);
    let mut tx = s.db.begin().await?;
    let purge = languages::set_default(&mut tx, &actor, code).await?;
    tx.commit().await?;
    purge.send();
    Ok(())
}
