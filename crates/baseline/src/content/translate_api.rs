//! Languages and translations JSON API, with their operations (MCP tools).
//!
//! | Route | Operation |
//! |---|---|
//! | `GET /api/v1/languages` | `languages.list`: languages, fallbacks, what gets translated, counts |
//! | `POST /api/v1/languages` | `languages.add` |
//! | `PATCH /api/v1/languages/{code}` | `languages.update`: names, live, fallback chain, make default |
//! | `DELETE /api/v1/languages/{code}` | `languages.remove`, with every translation into it |
//! | `PATCH /api/v1/translation-settings` | `languages.settings.update`: types, fields, missing pages |
//! | `GET /api/v1/content/{id}/translations` | `translations.list` |
//! | `GET /api/v1/content/{id}/translations/{lang}` | `translations.get`: part by part |
//! | `PUT /api/v1/content/{id}/translations/{lang}` | `translations.save`: a new translation revision |
//! | `POST /api/v1/content/{id}/translations/{lang}/transitions` | `translations.transition` |
//! | `POST /api/v1/content/{id}/translations/{lang}/suggestions` | `translations.suggest` |
//! | `POST /api/v1/content/{id}/translations/{lang}/request` | `translations.request`: ask agents for one |
//! | `GET /api/v1/translation-requests` | `translations.requests`: what people asked agents to translate |
//! | `POST /api/v1/translation-suggestions/{id}/accept`, `.../dismiss` | decide on a suggestion |

use super::languages::{self, AddInput, SettingsInput, UpdateInput};
use super::translations::{self, SaveInput, SuggestInput};
use super::{Actor, Problem, items};
use crate::AppState;
use crate::manifest::{Auth, Body, Kind, Method, Route, Routes};
use crate::mcp::registry::{Effect, Op, array, boolean, obj, object, one_of, string, uuid};
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing,
};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

type ApiResult = std::result::Result<Response, Problem>;

/// `baseline-loadtest id content 0`: `/about`, translated into Spanish by the seed.
const ITEM: (&str, &str) = ("id", "1d9dc733-42e5-82ce-b02b-28714b1d0889");
const LANG: (&str, &str) = ("lang", "es");
/// Not in the reference seed: the sample answers 404.
const NO_SUGGESTION: (&str, &str) = ("id", "01938a00-0000-7000-8000-0000000000c3");

const API: Route = Route {
    auth: Auth::Editor,
    kind: Kind::Json,
    ..Route::GET
};

/// A write: sent once by the route check, never by the load test.
const fn write(method: Method, path: &'static str, data: &'static str) -> Route {
    Route {
        method,
        path,
        body: Some(Body {
            content_type: "application/json",
            data,
        }),
        load_test: false, // writes would change the reference site on every run
        ..API
    }
}

pub fn routes(r: Routes) -> Routes {
    let tr = &[ITEM, LANG][..];
    r.add(
        Route {
            path: "/api/v1/languages",
            ..API
        },
        routing::get(list_languages),
    )
    .add(
        Route {
            expect_status: 422,
            ..write(Method::Post, "/api/v1/languages", r#"{"code":""}"#)
        },
        routing::post(add_language),
    )
    .add(
        Route {
            params: &[("code", "zz")],
            expect_status: 404,
            ..write(Method::Patch, "/api/v1/languages/{code}", "{}")
        },
        routing::patch(update_language),
    )
    .add(
        Route {
            params: &[("code", "zz")],
            expect_status: 404,
            body: None,
            ..write(Method::Delete, "/api/v1/languages/{code}", "")
        },
        routing::delete(remove_language),
    )
    .add(
        Route {
            expect_status: 422,
            ..write(
                Method::Patch,
                "/api/v1/translation-settings",
                r#"{"types":["no_such_type"]}"#,
            )
        },
        routing::patch(save_settings),
    )
    .add(
        Route {
            path: "/api/v1/content/{id}/translations",
            params: &[ITEM],
            ..API
        },
        routing::get(list_translations),
    )
    .add(
        Route {
            path: "/api/v1/content/{id}/translations/{lang}",
            params: tr,
            ..API
        },
        routing::get(get_translation),
    )
    .add(
        Route {
            params: tr,
            expect_status: 422,
            ..write(
                Method::Put,
                "/api/v1/content/{id}/translations/{lang}",
                r#"{"values":{"no_such_field":"x"}}"#,
            )
        },
        routing::put(save_translation),
    )
    .add(
        Route {
            params: tr,
            expect_status: 409,
            ..write(
                Method::Post,
                "/api/v1/content/{id}/translations/{lang}/transitions",
                r#"{"action":"schedule"}"#,
            )
        },
        routing::post(transition),
    )
    .add(
        Route {
            params: tr,
            expect_status: 422,
            ..write(
                Method::Post,
                "/api/v1/content/{id}/translations/{lang}/suggestions",
                r#"{"part":"field:no_such_field","values":{}}"#,
            )
        },
        routing::post(suggest),
    )
    .add(
        Route {
            params: tr,
            expect_status: 204,
            ..write(
                Method::Post,
                "/api/v1/content/{id}/translations/{lang}/request",
                "{}",
            )
        },
        routing::post(request),
    )
    .add(
        Route {
            path: "/api/v1/translation-requests",
            ..API
        },
        routing::get(requests),
    )
    .add(
        Route {
            params: &[NO_SUGGESTION],
            expect_status: 404,
            ..write(
                Method::Post,
                "/api/v1/translation-suggestions/{id}/accept",
                "{}",
            )
        },
        routing::post(accept),
    )
    .add(
        Route {
            params: &[NO_SUGGESTION],
            expect_status: 404,
            ..write(
                Method::Post,
                "/api/v1/translation-suggestions/{id}/dismiss",
                "{}",
            )
        },
        routing::post(dismiss),
    )
}

async fn list_languages(State(s): State<AppState>, a: Actor) -> ApiResult {
    a.require(crate::auth::permissions::CONTENT_VIEW)?;
    let mut c = s.db.acquire().await?;
    let site = items::current_site(&mut c).await?;
    let langs = languages::load(&mut c, site).await?;
    let settings = languages::settings(&mut c).await;
    let counts = translations::counts(&mut c, site).await?;
    let pages = translations::translatable_pages(&mut c, site, &settings.off_types).await?;
    let list: Vec<_> = langs
        .list
        .iter()
        .map(|l| {
            json!({
                "code": l.code, "name": l.name, "native_name": l.native_name,
                "default": l.is_default, "live": l.live, "fallback": l.fallback,
                "translated_pages": if l.is_default { pages } else { counts.get(&l.code).copied().unwrap_or(0) },
            })
        })
        .collect();
    Ok(Json(json!({
        "languages": list,
        "pages": pages,
        "missing": settings.missing,
        "off_types": settings.off_types,
        "fields": settings.fields,
    }))
    .into_response())
}

async fn add_language(
    State(s): State<AppState>,
    a: Actor,
    Json(input): Json<AddInput>,
) -> ApiResult {
    let mut tx = s.db.begin().await?;
    let (l, purge) = languages::add(&mut tx, &a, input).await?;
    tx.commit().await?;
    purge.send();
    Ok((StatusCode::CREATED, Json(l)).into_response())
}

async fn update_language(
    State(s): State<AppState>,
    a: Actor,
    Path(code): Path<String>,
    Json(input): Json<UpdateInput>,
) -> ApiResult {
    let mut tx = s.db.begin().await?;
    let (l, purge) = languages::update(&mut tx, &a, &code, input).await?;
    tx.commit().await?;
    purge.send();
    Ok(Json(l).into_response())
}

async fn remove_language(
    State(s): State<AppState>,
    a: Actor,
    Path(code): Path<String>,
) -> ApiResult {
    let mut tx = s.db.begin().await?;
    let purge = languages::remove(&mut tx, &a, &code).await?;
    tx.commit().await?;
    purge.send();
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn save_settings(
    State(s): State<AppState>,
    a: Actor,
    Json(input): Json<SettingsInput>,
) -> ApiResult {
    let mut tx = s.db.begin().await?;
    let (v, purge) = languages::save_settings(&mut tx, &a, input).await?;
    tx.commit().await?;
    purge.send();
    Ok(Json(v).into_response())
}

async fn list_translations(State(s): State<AppState>, a: Actor, Path(id): Path<Uuid>) -> ApiResult {
    let mut c = s.db.acquire().await?;
    Ok(Json(json!({"items": translations::list(&mut c, &a, id).await?})).into_response())
}

async fn get_translation(
    State(s): State<AppState>,
    a: Actor,
    Path((id, lang)): Path<(Uuid, String)>,
) -> ApiResult {
    let mut c = s.db.acquire().await?;
    Ok(Json(translations::get(&mut c, &a, id, &lang).await?).into_response())
}

async fn save_translation(
    State(s): State<AppState>,
    a: Actor,
    Path((id, lang)): Path<(Uuid, String)>,
    Json(input): Json<SaveInput>,
) -> ApiResult {
    Ok(Json(translations::save(&s.db, &a, id, &lang, input).await?).into_response())
}

async fn transition(
    State(s): State<AppState>,
    a: Actor,
    Path((id, lang)): Path<(Uuid, String)>,
    Json(input): Json<items::TransitionInput>,
) -> ApiResult {
    let (v, purge) = translations::transition(&s.db, &a, id, &lang, input).await?;
    purge.send();
    Ok(Json(v).into_response())
}

async fn suggest(
    State(s): State<AppState>,
    a: Actor,
    Path((id, lang)): Path<(Uuid, String)>,
    Json(input): Json<SuggestInput>,
) -> ApiResult {
    let v = translations::suggest(&s.db, &a, id, &lang, input).await?;
    Ok((StatusCode::CREATED, Json(v)).into_response())
}

async fn request(
    State(s): State<AppState>,
    a: Actor,
    Path((id, lang)): Path<(Uuid, String)>,
) -> ApiResult {
    translations::request(&s.db, &a, id, &lang).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn requests(State(s): State<AppState>, a: Actor) -> ApiResult {
    let mut c = s.db.acquire().await?;
    Ok(Json(json!({"items": translations::requests(&mut c, &a).await?})).into_response())
}

async fn accept(State(s): State<AppState>, a: Actor, Path(id): Path<Uuid>) -> ApiResult {
    Ok(Json(translations::accept(&s.db, &a, id).await?).into_response())
}

#[derive(Default, Deserialize)]
struct DismissInput {
    #[serde(default)]
    reason: String,
}

async fn dismiss(
    State(s): State<AppState>,
    a: Actor,
    Path(id): Path<Uuid>,
    body: Option<Json<DismissInput>>,
) -> ApiResult {
    let reason = body.map(|b| b.0.reason).unwrap_or_default();
    Ok(Json(translations::dismiss(&s.db, &a, id, &reason).await?).into_response())
}

// ---------------------------------------------------------------------------------------------
// Operations

use crate::auth::permissions::{
    CONTENT_EDIT as EDIT, CONTENT_VIEW as VIEW, SETTINGS_CHANGE as SETTINGS,
};

fn item_id() -> serde_json::Value {
    uuid("The content item's id")
}
fn lang() -> serde_json::Value {
    string("The language's code, e.g. es (languages.list has them)")
}

pub const OPS: &[Op] = &[
    Op {
        name: "languages.list",
        title: "List languages",
        description: "The site's languages (one default, whose pages have no prefix; the others are at /<code>/...), each with its fallback chain and how many pages are translated, plus what gets translated: content types not translated (off_types), per-field choices, and what visitors see when a page has no translation.",
        path: "/api/v1/languages",
        permission: Some(VIEW),
        ..Op::GET
    },
    Op {
        name: "languages.add",
        title: "Add a language",
        description: "Adds a language by code (es, pt, pt-BR). Known languages get their names; give name and native_name for others. It is not live (visitors cannot reach it) until live is true.",
        path: "/api/v1/languages",
        permission: Some(SETTINGS),
        input: || {
            obj(
                json!({
                    "code": string("The language code, e.g. es"),
                    "name": string("Its name in English, e.g. Spanish"),
                    "native_name": string("Its name in itself, for the language switcher, e.g. Español"),
                    "live": boolean("Visitors can reach it"),
                    "fallback": array("Language codes to show, in order, when a page has no translation in this one (the default always ends the chain)", json!({"type": "string"})),
                }),
                &["code"],
            )
        },
        ..Op::write(Effect::Admin, "create")
    },
    Op {
        name: "languages.update",
        title: "Change a language",
        description: "Changes a language's names, whether it is live, or its fallback chain; make_default makes it the default (only a language with no translations). Send only what changes.",
        method: Method::Patch,
        path: "/api/v1/languages/{code}",
        permission: Some(SETTINGS),
        input: || {
            obj(
                json!({
                    "code": string("The language code"),
                    "name": string("Its name in English"),
                    "native_name": string("Its name in itself"),
                    "live": boolean("Visitors can reach it"),
                    "fallback": array("Language codes to show, in order, when a page has no translation in this one", json!({"type": "string"})),
                    "make_default": boolean("Make this the default language"),
                }),
                &["code"],
            )
        },
        ..Op::write(Effect::Admin, "change")
    },
    Op {
        name: "languages.remove",
        title: "Remove a language",
        description: "Removes a language and deletes every translation into it. Not the default language.",
        method: Method::Delete,
        path: "/api/v1/languages/{code}",
        permission: Some(SETTINGS),
        input: || obj(json!({"code": string("The language code")}), &["code"]),
        ..Op::write(Effect::Delete, "delete")
    },
    Op {
        name: "languages.settings.update",
        title: "Change what gets translated",
        description: "types: the content types that are translated (the rest stay in the default language). fields: per content type, field choices to set, keyed by the item field's name or <section type>.<field>; true translate, false same in every language. missing: what visitors see when a page has no translation: notice (the default page with a notice), not_found, or home (that language's home page).",
        method: Method::Patch,
        path: "/api/v1/translation-settings",
        permission: Some(SETTINGS),
        input: || {
            obj(
                json!({
                    "types": array("Content type machine names that are translated", json!({"type": "string"})),
                    "fields": object("{\"<content type>\": {\"<field or section_type.field>\": true|false}}"),
                    "missing": one_of("When a page has no translation", &["notice", "not_found", "home"]),
                }),
                &[],
            )
        },
        ..Op::write(Effect::Admin, "change")
    },
    Op {
        name: "translations.list",
        title: "List an item's translations",
        description: "One line per language an item can be translated into: whether a translation exists, its status and whether it is published.",
        path: "/api/v1/content/{id}/translations",
        permission: Some(VIEW),
        input: || obj(json!({"id": item_id()}), &["id"]),
        ..Op::GET
    },
    Op {
        name: "translations.get",
        title: "Get a translation",
        description: "The original beside the translation, part by part (`parts`: each translated item field, then each section with translated fields). Each part has its key, the original's words, the translation's, and its state: not_started, started, translated, or changed (the original changed since it was translated). Also the translation's status, moves and pending suggestions.",
        path: "/api/v1/content/{id}/translations/{lang}",
        permission: Some(VIEW),
        input: || obj(json!({"id": item_id(), "lang": lang()}), &["id", "lang"]),
        ..Op::GET
    },
    Op {
        name: "translations.save",
        title: "Save a translation",
        description: "Saves a new translation revision. values: translated item fields by name; sections: translated section fields by section id. Text with many values (steps) takes a list. Fields not sent keep their translation; empty takes it out. Visitors keep seeing the published translation until it is published. Agents that may only suggest get a suggestion per part instead.",
        method: Method::Put,
        path: "/api/v1/content/{id}/translations/{lang}",
        permission: Some(EDIT),
        input: || {
            obj(
                json!({
                    "id": item_id(),
                    "lang": lang(),
                    "values": object("Translated item fields, by name"),
                    "sections": object("Translated section fields: {\"<section id>\": {\"<field>\": \"...\"}}"),
                    "message": string("A revision note"),
                    "base_revision_id": uuid("The translation revision you started from; refused if someone saved since"),
                }),
                &["id", "lang"],
            )
        },
        ..Op::write(Effect::Draft, "change")
    },
    Op {
        name: "translations.transition",
        title: "Move a translation through the workflow",
        description: "Moves a translation through its item's workflow, as content.transition does for the original: an action (submit, return, publish, unpublish, archive, unarchive) or `to`, a state id from the translation's moves. Translations cannot be scheduled.",
        path: "/api/v1/content/{id}/translations/{lang}/transitions",
        permission: Some(crate::auth::permissions::CONTENT_PUBLISH),
        classify: Some(crate::mcp::ops_content::classify_transition),
        input: || {
            obj(
                json!({
                    "id": item_id(),
                    "lang": lang(),
                    "action": one_of("The workflow action", &["submit", "return", "publish", "unpublish", "archive", "unarchive"]),
                    "to": uuid("Or the state to move to (from the translation's moves)"),
                    "message": string("A note for the audit log"),
                }),
                &["id", "lang"],
            )
        },
        ..Op::write(Effect::Publish, "publish")
    },
    Op {
        name: "translations.suggest",
        title: "Suggest a translation",
        description: "Suggests the translation of one part (a key from translations.get: field:<name> or section:<id>). A person accepts or dismisses it on the Translate screen.",
        path: "/api/v1/content/{id}/translations/{lang}/suggestions",
        permission: Some(EDIT),
        input: || {
            obj(
                json!({
                    "id": item_id(),
                    "lang": lang(),
                    "part": string("The part's key, e.g. field:title or section:<uuid>"),
                    "values": object("The part's translated fields, e.g. {\"title\": \"...\"} or {\"steps\": [\"...\"]}"),
                    "note": string("Anything the person deciding should know"),
                }),
                &["id", "lang", "part", "values"],
            )
        },
        ..Op::write(Effect::Suggest, "suggest")
    },
    Op {
        name: "translations.request",
        title: "Ask for a translation",
        description: "Asks agents to suggest a translation of an item into a language. Agents find open requests with translations.requests.",
        path: "/api/v1/content/{id}/translations/{lang}/request",
        permission: Some(EDIT),
        input: || obj(json!({"id": item_id(), "lang": lang()}), &["id", "lang"]),
        ..Op::write(Effect::Suggest, "suggest")
    },
    Op {
        name: "translations.requests",
        title: "List translation requests",
        description: "Pages people asked agents to translate, oldest first: item id, language, title and address. Answer one with translations.get, then translations.suggest for each part (or translations.save).",
        path: "/api/v1/translation-requests",
        permission: Some(VIEW),
        ..Op::GET
    },
    Op {
        name: "translations.suggestions.accept",
        title: "Accept a suggested translation",
        description: "Saves a translation revision with the suggested words. The suggester is credited.",
        path: "/api/v1/translation-suggestions/{id}/accept",
        permission: Some(EDIT),
        input: || obj(json!({"id": uuid("The suggestion's id")}), &["id"]),
        ..Op::write(Effect::Draft, "change")
    },
    Op {
        name: "translations.suggestions.dismiss",
        title: "Dismiss a suggested translation",
        description: "Turns a suggested translation down, with an optional reason.",
        path: "/api/v1/translation-suggestions/{id}/dismiss",
        permission: Some(EDIT),
        input: || {
            obj(
                json!({"id": uuid("The suggestion's id"), "reason": string("Why")}),
                &["id"],
            )
        },
        ..Op::write(Effect::Draft, "change")
    },
];
