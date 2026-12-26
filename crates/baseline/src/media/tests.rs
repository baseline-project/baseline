//! Media service tests against a real Postgres, each in its own database (`test_db`).

use super::*;
use crate::content::items::{self, CreateInput, SaveInput};
use crate::content::validate::SectionInput;
use crate::content::{Actor, seed};
use axum::body::Bytes;
use axum::http::StatusCode;
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use uuid::Uuid;

fn image(w: u32, h: u32, format: image::ImageFormat) -> Bytes {
    let img = image::RgbImage::from_fn(w, h, |x, y| {
        image::Rgb([(x % 256) as u8, (y % 256) as u8, 90])
    });
    let mut buf = std::io::Cursor::new(Vec::new());
    img.write_to(&mut buf, format).unwrap();
    Bytes::from(buf.into_inner())
}

fn editor() -> Actor {
    Actor::new(
        Uuid::now_v7(),
        vec![
            "content.view".into(),
            "content.edit".into(),
            "media.view".into(),
            "media.upload".into(),
            "media.edit".into(),
        ],
    )
}

pub(crate) use crate::db::test_database as test_db;

async fn upload_png(db: &PgPool, actor: &Actor, alt: &str) -> Media {
    upload(
        db,
        actor,
        UploadInput {
            filename: "harbor ferry.PNG".into(),
            bytes: image(400, 300, image::ImageFormat::Png),
            alt_text: alt.into(),
            ..UploadInput::default()
        },
    )
    .await
    .unwrap()
}

async fn handlers_drain(db: &PgPool) -> usize {
    crate::jobs::drain(db, &handlers(crate::jobs::Handlers::new()))
        .await
        .unwrap()
}

#[tokio::test]
async fn upload_sniffs_stores_and_derives() {
    let db = test_db().await;
    seed::ensure_site(&db).await.unwrap();
    let a = editor();
    let m = upload_png(&db, &a, "Ferry at the dock").await;
    assert_eq!(m.kind(), Kind::Image);
    assert_eq!((m.mime.as_str(), m.ext.as_str()), ("image/png", "png"));
    assert_eq!(m.filename, "harbor ferry.png");
    assert_eq!((m.width, m.height), (Some(400), Some(300)));
    assert!(store().exists(&m.key()).await.unwrap());
    // Until the job runs, pages get the original.
    assert!(html::picture(&m, &html::Pic::new("100vw")).starts_with("<img "));

    assert_eq!(handlers_drain(&db).await, 1);
    let m = get(&db, &a, m.id).await.unwrap();
    let ready = m.ready();
    // thumb 320 and one 400 (medium and large are both the original width), four crops.
    for name in [
        "thumb", "medium", "large", "card", "banner", "square", "social",
    ] {
        assert!(
            ready.iter().any(|d| d.name == name && d.format == "png"),
            "{name}: {ready:?}"
        );
    }
    let thumb = ready
        .iter()
        .find(|d| d.name == "thumb" && d.format == "png")
        .unwrap();
    assert_eq!((thumb.width, thumb.height), (320, 240));
    let square = ready
        .iter()
        .find(|d| d.name == "square" && d.format == "png")
        .unwrap();
    assert_eq!((square.width, square.height), (300, 300));
    for d in &ready {
        assert!(store().exists(&d.key).await.unwrap(), "{}", d.key);
    }
    let pic = html::picture(&m, &html::Pic::new("100vw"));
    assert!(pic.starts_with("<picture>"), "{pic}");
    assert!(pic.contains("320w") && pic.contains("alt=\"Ferry at the dock\""));

    // Running it again is harmless.
    derive::queue(&db, m.id).await.unwrap();
    assert_eq!(handlers_drain(&db).await, 1);
}

#[tokio::test]
async fn refuses_unknown_types_big_files_and_missing_permission() {
    let db = test_db().await;
    seed::ensure_site(&db).await.unwrap();
    let a = editor();
    let bad = upload(
        &db,
        &a,
        UploadInput {
            filename: "photo.jpg".into(),
            bytes: Bytes::from_static(
                b"<svg xmlns='http://www.w3.org/2000/svg'><script>alert(1)</script></svg>",
            ),
            ..UploadInput::default()
        },
    )
    .await
    .unwrap_err();
    assert_eq!(bad.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);

    let mut big = vec![0u8; (max_bytes() + 1) as usize];
    big[..5].copy_from_slice(b"%PDF-");
    let e = upload(
        &db,
        &a,
        UploadInput {
            filename: "budget.pdf".into(),
            bytes: Bytes::from(big),
            ..UploadInput::default()
        },
    )
    .await
    .unwrap_err();
    assert_eq!(e.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(
        e.title.starts_with("Too large: 25 MB, limit 25 MB"),
        "{}",
        e.title
    );

    let viewer = Actor::new(Uuid::now_v7(), vec!["media.view".into()]);
    let e = upload(
        &db,
        &viewer,
        UploadInput {
            filename: "x.png".into(),
            bytes: image(8, 8, image::ImageFormat::Png),
            ..UploadInput::default()
        },
    )
    .await
    .unwrap_err();
    assert_eq!(e.status, StatusCode::FORBIDDEN);
    let m = upload_png(&db, &a, "").await;
    let e = delete(&db, &a, m.id, true).await.unwrap_err();
    assert_eq!(e.status, StatusCode::FORBIDDEN, "editors cannot delete");
}

#[tokio::test]
async fn alt_text_is_required_and_checked() {
    let db = test_db().await;
    seed::ensure_site(&db).await.unwrap();
    let a = editor();
    let m = upload_png(&db, &a, "").await;
    assert!(m.missing_alt());
    let set = |alt: &str| UpdateInput {
        alt_text: Some(alt.into()),
        ..UpdateInput::default()
    };
    let e = update(&db, &a, m.id, set("")).await.unwrap_err();
    assert_eq!(e.errors[0].code, "required");
    for filler in ["image", "photo", "harbor ferry.png"] {
        let e = update(&db, &a, m.id, set(filler)).await.unwrap_err();
        assert_eq!(e.status, StatusCode::UNPROCESSABLE_ENTITY, "{filler}");
        assert_eq!(e.errors[0].path, "alt_text");
    }
    let ok = update(&db, &a, m.id, set("The ferry Wren tied up at the dock"))
        .await
        .unwrap();
    assert!(!ok.missing_alt());
    let deco = update(
        &db,
        &a,
        m.id,
        UpdateInput {
            decorative: Some(true),
            ..UpdateInput::default()
        },
    )
    .await
    .unwrap();
    assert!(deco.decorative && deco.alt_text.is_empty() && !deco.missing_alt());
    // Focal point out of range.
    let e = update(
        &db,
        &a,
        m.id,
        UpdateInput {
            focal_x: Some(1.5),
            ..UpdateInput::default()
        },
    )
    .await
    .unwrap_err();
    assert_eq!(e.errors[0].path, "focal_x");
    let counts = list(&db, &a, &ListQuery::default()).await.unwrap().counts;
    assert_eq!((counts.all, counts.image, counts.no_alt), (1, 1, 0));
}

async fn usage_of(db: &PgPool, id: Uuid) -> (i32, i64) {
    sqlx::query_as(
        "SELECT usage_count, (SELECT count(*) FROM media_usage WHERE media_id = $1) FROM media WHERE id = $1",
    )
    .bind(id)
    .fetch_one(db)
    .await
    .unwrap()
}

#[tokio::test]
async fn usage_follows_content_saves() {
    let db = test_db().await;
    seed::ensure_site(&db).await.unwrap();
    let a = editor();
    let lead = upload_png(&db, &a, "Ferry at the dock").await;
    let pic = upload_png(&db, &a, "Harbor at sunrise").await;
    let mut values = Map::new();
    values.insert("title".into(), json!("Ferry times"));
    values.insert("summary".into(), json!("<p>When the ferry runs.</p>"));
    values.insert("lead_image".into(), json!(lead.id.to_string()));
    let item = items::create(
        &db,
        &a,
        CreateInput {
            type_name: "news".into(),
            values: values.clone(),
            sections: Some(vec![SectionInput {
                id: None,
                section_type: "image".into(),
                values: serde_json::from_value(
                    json!({"image": pic.id.to_string(), "caption": "Sunrise"}),
                )
                .unwrap(),
            }]),
            path: None,
            message: String::new(),
        },
    )
    .await
    .unwrap();
    assert_eq!(usage_of(&db, lead.id).await, (1, 1));
    assert_eq!(usage_of(&db, pic.id).await, (1, 1));
    let used = usage(&db, &a, pic.id).await.unwrap();
    assert_eq!(used[0].item_id, item.id);
    assert_eq!(used[0].field, "image");
    assert!(!used[0].section.is_empty());

    // A new draft without the lead image: the draft drops it (not published, so nothing keeps it).
    values.remove("lead_image");
    let sections: Vec<SectionInput> =
        serde_json::from_value(item.latest_revision.sections.clone()).unwrap();
    items::save_draft(
        &db,
        &a,
        item.id,
        SaveInput {
            values,
            sections,
            message: String::new(),
            base_revision_id: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(usage_of(&db, lead.id).await, (0, 0));
    assert_eq!(usage_of(&db, pic.id).await, (1, 1));
    let unused = list(
        &db,
        &a,
        &ListQuery {
            usage: Some(Usage::Unused),
            ..ListQuery::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(unused.total, 1);
    assert_eq!(unused.items[0].id, lead.id);

    // The trash uses nothing.
    let trasher = Actor::system(a.id);
    let _ = items::trash(&db, &trasher, item.id).await.unwrap();
    assert_eq!(usage_of(&db, pic.id).await, (0, 0));
    let _ = items::untrash(&db, &trasher, item.id).await.unwrap();
    assert_eq!(usage_of(&db, pic.id).await, (1, 1));

    // Replacing keeps every use; another kind is refused.
    let new = replace(
        &db,
        &a,
        pic.id,
        ReplaceInput {
            filename: "harbor-2026.jpg".into(),
            bytes: image(600, 400, image::ImageFormat::Jpeg),
            keep_alt: true,
            alt_text: String::new(),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        (new.id, new.ext.as_str(), new.width),
        (pic.id, "jpg", Some(600))
    );
    assert_eq!(new.alt_text, "Harbor at sunrise");
    assert_eq!(usage_of(&db, pic.id).await, (1, 1));
    let e = replace(
        &db,
        &a,
        pic.id,
        ReplaceInput {
            filename: "x.pdf".into(),
            bytes: Bytes::from_static(b"%PDF-1.7\n"),
            keep_alt: true,
            alt_text: String::new(),
        },
    )
    .await
    .unwrap_err();
    assert_eq!(e.errors[0].code, "kind");

    // Deleting a file in use needs confirming.
    let admin = Actor::system(a.id);
    let e = delete(&db, &admin, pic.id, false).await.unwrap_err();
    assert_eq!((e.status, e.kind), (StatusCode::CONFLICT, "in_use"));
    delete(&db, &admin, pic.id, true).await.unwrap();
    let gone: i64 = sqlx::query_scalar("SELECT count(*) FROM media_usage WHERE media_id = $1")
        .bind(pic.id)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(gone, 0);
}

#[tokio::test]
async fn list_filters_and_searches() {
    let db = test_db().await;
    seed::ensure_site(&db).await.unwrap();
    let a = editor();
    upload_png(&db, &a, "Harbor at dawn").await;
    upload(
        &db,
        &a,
        UploadInput {
            filename: "fee-schedule.pdf".into(),
            bytes: Bytes::from_static(b"%PDF-1.7\n%..."),
            ..UploadInput::default()
        },
    )
    .await
    .unwrap();
    let page = list(&db, &a, &ListQuery::default()).await.unwrap();
    assert_eq!(
        (page.total, page.counts.document, page.counts.image),
        (2, 1, 1)
    );
    let docs = list(
        &db,
        &a,
        &ListQuery {
            kind: Some(Kind::Document),
            ..ListQuery::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(docs.items[0].filename, "fee-schedule.pdf");
    let q = |s: &str| ListQuery {
        q: s.into(),
        ..ListQuery::default()
    };
    assert_eq!(list(&db, &a, &q("dawn")).await.unwrap().total, 1);
    assert_eq!(list(&db, &a, &q("FEE")).await.unwrap().total, 1);
    assert_eq!(list(&db, &a, &q("100%")).await.unwrap().total, 0);
}

#[tokio::test]
async fn json_api_round_trip() {
    let db = test_db().await;
    seed::ensure_site(&db).await.unwrap();
    let state = crate::AppState {
        db: db.clone(),
        config: std::sync::Arc::new(crate::Config {
            bind: "127.0.0.1:0".into(),
            database_url: String::new(),
            origin: "http://localhost".into(),
            allow_unsigned_extensions: false,
        }),
        auth: crate::auth::AuthState::for_tests("http://localhost"),
    };
    let app = crate::routes::router(state);
    let who = Uuid::now_v7().to_string();
    let call = |method: &str, uri: &str, body: Value| {
        let req = axum::http::Request::builder()
            .method(method)
            .uri(uri)
            .header(crate::content::actor::PRINCIPAL_HEADER, &who)
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body.to_string()))
            .unwrap();
        let app = app.clone();
        async move {
            use tower::ServiceExt;
            let res = app.oneshot(req).await.unwrap();
            let s = res.status();
            let b = axum::body::to_bytes(res.into_body(), usize::MAX)
                .await
                .unwrap();
            (
                s,
                serde_json::from_slice::<Value>(&b).unwrap_or(Value::Null),
            )
        }
    };
    use base64::Engine;
    let data =
        base64::engine::general_purpose::STANDARD.encode(image(64, 48, image::ImageFormat::Jpeg));
    let (s, v) = call(
        "POST",
        "/api/v1/media",
        json!({"filename": "pier.jpg", "data": data, "alt_text": "image"}),
    )
    .await;
    assert_eq!(
        s,
        StatusCode::UNPROCESSABLE_ENTITY,
        "filler alt is refused: {v}"
    );
    let (s, v) = call(
        "POST",
        "/api/v1/media",
        json!({"filename": "pier.jpg", "data": data, "alt_text": "The pier at low tide"}),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let id = v["id"].as_str().unwrap().to_string();
    assert!(v["url"].as_str().unwrap().starts_with("/media/o/"));
    let (s, v) = call(
        "PATCH",
        &format!("/api/v1/media/{id}"),
        json!({"focal_x": 0.25, "caption": "Low tide"}),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["caption"], "Low tide");
    let (s, v) = call("GET", "/api/v1/media?kind=image", Value::Null).await;
    assert_eq!((s, v["total"].as_i64()), (StatusCode::OK, Some(1)));
    let (s, _) = call("GET", "/api/v1/media/sizes", Value::Null).await;
    assert_eq!(s, StatusCode::OK);
    let (s, v) = call("GET", &format!("/api/v1/media/{id}"), Value::Null).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["usage"], json!([]));
    // The file itself, cached for a year.
    let url = format!(
        "/media/{}",
        v["url"].as_str().unwrap().trim_start_matches("/media/")
    );
    use tower::ServiceExt;
    let res = app
        .clone()
        .oneshot(
            axum::http::Request::get(&url)
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()["content-type"], "image/jpeg");
    assert!(
        res.headers()["cache-control"]
            .to_str()
            .unwrap()
            .contains("immutable")
    );
    let (s, _) = call("DELETE", &format!("/api/v1/media/{id}"), Value::Null).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
}

// --- M05 collections ------------------------------------------------------------------------

/// A person with a role, as `principal_role` has it (for "who can add").
async fn person_with_role(db: &PgPool, role_name: &str) -> (Actor, Uuid) {
    let id = Uuid::now_v7();
    let role = Uuid::now_v7();
    sqlx::query("INSERT INTO principal (id, kind) VALUES ($1, 'person')")
        .bind(id)
        .execute(db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO person (id, name, email, status) VALUES ($1, 'Priya Raman', $2, 'active')",
    )
    .bind(id)
    .bind(format!("{id}@example.org"))
    .execute(db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO role (id, slug, name, permissions) VALUES ($1, $2, $3, '{media.view,media.edit,media.delete}')")
        .bind(role)
        .bind(format!("r{}", role.simple()))
        .bind(role_name)
        .execute(db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO principal_role (principal_id, role_id) VALUES ($1, $2)")
        .bind(id)
        .bind(role)
        .execute(db)
        .await
        .unwrap();
    let actor = Actor::new(
        id,
        vec![
            "media.view".into(),
            "media.edit".into(),
            "media.delete".into(),
        ],
    );
    (actor, role)
}

#[tokio::test]
async fn collections_group_files_and_filter_the_library() {
    use super::collections::{self as coll, CreateInput, Grant, ItemsInput, UpdateInput};
    let db = test_db().await;
    seed::ensure_site(&db).await.unwrap();
    let admin = Actor::system(Uuid::now_v7());
    let dock = upload_png(&db, &admin, "Ferry tied up at the dock").await;
    let hall = upload_png(&db, &admin, "Front steps of Town Hall").await;

    let harbor = coll::create(
        &db,
        &admin,
        CreateInput {
            name: "  Harbor ".into(),
            can_add: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(harbor.name, "Harbor");
    assert_eq!(harbor.can_add_words, "Admins only", "an admin's collection");
    let dup = coll::create(
        &db,
        &admin,
        CreateInput {
            name: "harbor".into(),
            can_add: None,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(dup.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(dup.errors[0].code, "taken");
    let empty = coll::create(&db, &admin, CreateInput::default())
        .await
        .unwrap_err();
    assert_eq!(empty.errors[0].code, "required");

    let ch = coll::add_items(
        &db,
        &admin,
        harbor.id,
        ItemsInput {
            media_ids: vec![dock.id, dock.id],
        },
    )
    .await
    .unwrap();
    assert_eq!((ch.changed, ch.collection.item_count), (1, 1));
    let again = coll::add_items(
        &db,
        &admin,
        harbor.id,
        ItemsInput {
            media_ids: vec![dock.id],
        },
    )
    .await
    .unwrap();
    assert_eq!(again.changed, 0, "already in it");
    let missing = coll::add_items(
        &db,
        &admin,
        harbor.id,
        ItemsInput {
            media_ids: vec![Uuid::now_v7()],
        },
    )
    .await
    .unwrap_err();
    assert_eq!(missing.status, StatusCode::NOT_FOUND);

    // The library, one collection's worth; its counts are the collection's.
    let in_harbor = list(
        &db,
        &admin,
        &ListQuery {
            collection: Some(harbor.id),
            ..ListQuery::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(in_harbor.total, 1);
    assert_eq!(in_harbor.items[0].id, dock.id);
    assert_eq!(in_harbor.counts.all, 1);
    let with_words = list(
        &db,
        &admin,
        &ListQuery {
            collection: Some(harbor.id),
            q: "town".into(),
            ..ListQuery::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(with_words.total, 0);
    assert_eq!(
        list(&db, &admin, &ListQuery::default())
            .await
            .unwrap()
            .total,
        2
    );
    assert_eq!(
        coll::of_media(&db, &admin, dock.id).await.unwrap()[0].name,
        "Harbor"
    );
    assert!(
        coll::of_media(&db, &admin, hall.id)
            .await
            .unwrap()
            .is_empty()
    );

    // Who can add: an editor outside the list cannot; one with the role can.
    let (priya, parks) = person_with_role(&db, "Parks staff").await;
    let no = coll::add_items(
        &db,
        &priya,
        harbor.id,
        ItemsInput {
            media_ids: vec![hall.id],
        },
    )
    .await
    .unwrap_err();
    assert_eq!(no.status, StatusCode::FORBIDDEN);
    assert!(!coll::get(&db, &priya, harbor.id).await.unwrap().you_can_add);
    let refused = coll::update(
        &db,
        &priya,
        harbor.id,
        UpdateInput {
            can_add: Some(vec![]),
            ..UpdateInput::default()
        },
    )
    .await
    .unwrap_err();
    assert_eq!(
        refused.status,
        StatusCode::FORBIDDEN,
        "access needs settings.change"
    );
    let opened = coll::update(
        &db,
        &admin,
        harbor.id,
        UpdateInput {
            can_add: Some(vec![Grant::Role {
                id: parks,
                name: String::new(),
            }]),
            ..UpdateInput::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(opened.can_add_words, "Parks staff");
    assert!(coll::get(&db, &priya, harbor.id).await.unwrap().you_can_add);
    coll::add_items(
        &db,
        &priya,
        harbor.id,
        ItemsInput {
            media_ids: vec![hall.id],
        },
    )
    .await
    .unwrap();
    let after = coll::get(&db, &admin, harbor.id).await.unwrap();
    assert_eq!(after.item_count, 2);
    assert_eq!(after.updated_by, Some(priya.id));
    assert_eq!(after.updated_by_name, "Priya Raman");

    // An editor's own collection lets them add.
    let mine = coll::create(
        &db,
        &priya,
        CreateInput {
            name: "Parks and recreation".into(),
            can_add: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(mine.can_add_words, "Priya Raman");
    assert!(mine.you_can_add);

    // Rename, take out, delete: the files stay.
    let renamed = coll::update(
        &db,
        &priya,
        harbor.id,
        UpdateInput {
            name: Some("Harbor and ferries".into()),
            ..UpdateInput::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(renamed.name, "Harbor and ferries");
    let out = coll::remove_items(
        &db,
        &priya,
        harbor.id,
        ItemsInput {
            media_ids: vec![hall.id],
        },
    )
    .await
    .unwrap();
    assert_eq!(out.collection.item_count, 1);
    coll::delete(&db, &priya, harbor.id).await.unwrap();
    assert_eq!(
        coll::get(&db, &admin, harbor.id).await.unwrap_err().status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        list(&db, &admin, &ListQuery::default())
            .await
            .unwrap()
            .total,
        2
    );
    let names: Vec<String> = coll::list(&db, &admin)
        .await
        .unwrap()
        .into_iter()
        .map(|c| c.name)
        .collect();
    assert_eq!(names, vec!["Parks and recreation"]);
    // Deleting a file takes it out of its collections.
    coll::add_items(
        &db,
        &priya,
        mine.id,
        ItemsInput {
            media_ids: vec![dock.id],
        },
    )
    .await
    .unwrap();
    delete(&db, &admin, dock.id, true).await.unwrap();
    assert_eq!(coll::get(&db, &admin, mine.id).await.unwrap().item_count, 0);
}

// --- Titles (migration 1100) ------------------------------------------------------------------

/// A file's title is changed by whoever may change its alt text (`media.edit`), and by no one
/// else; the change is in the audit trail.
#[tokio::test]
async fn a_title_needs_the_permission_alt_text_needs() {
    let db = test_db().await;
    seed::ensure_site(&db).await.unwrap();
    let a = editor();
    let m = upload(
        &db,
        &a,
        UploadInput {
            filename: "fee-schedule.pdf".into(),
            bytes: Bytes::from_static(b"%PDF-1.7\n% fees\n"),
            ..UploadInput::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        (m.title.as_str(), m.title().as_str()),
        ("Fee schedule", "Fee schedule")
    );
    let viewer = Actor::new(
        Uuid::now_v7(),
        vec![
            "media.view".into(),
            "media.upload".into(),
            "content.edit".into(),
        ],
    );
    for input in [
        UpdateInput {
            title: Some("Fees for 2027".into()),
            ..UpdateInput::default()
        },
        UpdateInput {
            alt_text: Some("A table of fees".into()),
            ..UpdateInput::default()
        },
    ] {
        let e = update(&db, &viewer, m.id, input).await.unwrap_err();
        assert_eq!(e.status, StatusCode::FORBIDDEN);
    }
    assert_eq!(get(&db, &a, m.id).await.unwrap().title, "Fee schedule");
    let after = update(
        &db,
        &a,
        m.id,
        UpdateInput {
            title: Some("Fees for 2027".into()),
            ..UpdateInput::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(after.title, "Fees for 2027");
    // Nothing else moved.
    assert_eq!(
        (after.filename.as_str(), after.sha256),
        ("fee-schedule.pdf", m.sha256)
    );
    let (before, now): (Value, Value) = sqlx::query_as(
        "SELECT before, after FROM audit_event WHERE action = 'media.update' AND target_id = $1",
    )
    .bind(m.id.to_string())
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(
        (&before["title"], &now["title"]),
        (&json!("Fee schedule"), &json!("Fees for 2027"))
    );
}

/// The name the database works out for a title is the one the code works out.
#[tokio::test]
async fn the_database_names_a_file_as_the_code_does() {
    let db = test_db().await;
    let long = format!("{}.pdf", "wharf-repair-plan_".repeat(13));
    for name in [
        "harbor-ferry-dock.pdf",
        "IMG_0042.PDF",
        "Select Board agenda, March 4.pdf",
        "fee__schedule--2027 .v2.final.pdf",
        "  spaced   out  .docx",
        "a.b.c.xlsx",
        "noending",
        "trailing.",
        ".hidden",
        "---.pdf",
        "_.pdf",
        "x.pdf",
        "élan-vital.pdf",
        "Ünïcode name.docx",
        "ß-straße.pdf",
        "ǆ-digraph.pdf",
        "i̇stanbul-rehberi.pdf",
        "日本語-の-ファイル.pdf",
        "tab\there.pdf",
        "(final) minutes [2].pdf",
        "100%-of_it.mp3",
        long.as_str(),
    ] {
        let theirs: String = sqlx::query_scalar("SELECT media_title_from_filename($1)")
            .bind(name)
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(theirs, title_from_filename(name), "{name:?}");
    }
}

/// A database from before titles, brought up to date: every file that is not a picture is
/// called what its links read until now, a picture gets no title, nothing is logged as a
/// change for visitors, and from then on a new title is.
#[tokio::test]
async fn the_update_gives_every_file_that_is_not_a_picture_its_title() {
    use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
    use std::str::FromStr;
    // A database of its own, at the schema before this update. Named as `db::test_database`
    // names its own, so its sweep drops it too.
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set to run these tests");
    let opts = PgConnectOptions::from_str(&url).unwrap();
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(opts.clone())
        .await
        .unwrap();
    let name = format!(
        "bl_test_{}_{}_t",
        chrono::Utc::now().timestamp(),
        Uuid::now_v7().simple()
    );
    sqlx::query(&format!("CREATE DATABASE \"{name}\""))
        .execute(&admin)
        .await
        .unwrap();
    admin.close().await;
    let db = PgPoolOptions::new()
        .max_connections(5)
        .connect_with(opts.database(&name))
        .await
        .unwrap();
    let mut before = sqlx::migrate!("./migrations");
    before.migrations = before
        .migrations
        .iter()
        .filter(|m| m.version < 1100)
        .cloned()
        .collect::<Vec<_>>()
        .into();
    before.run(&db).await.unwrap();
    let has_title: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM information_schema.columns
                         WHERE table_name = 'media' AND column_name = 'title')",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert!(!has_title, "the schema before this update has no title");

    let site = seed::ensure_site(&db).await.unwrap();
    let files = [
        ("document", "Select Board agenda, March 4.pdf", "pdf"),
        ("document", "fee-schedule_2027.xlsx", "xlsx"),
        ("document", "---.pdf", "pdf"),
        ("audio", "hearing-2026-12-08.mp3", "mp3"),
        ("video", "harbor_tour.mp4", "mp4"),
        ("image", "harbor-ferry-dock.jpg", "jpg"),
    ];
    for (i, (kind, filename, ext)) in files.iter().enumerate() {
        sqlx::query(
            "INSERT INTO media (id, site_id, kind, filename, mime, ext, size, sha256, uploaded_by)
             VALUES ($1, $2, $3, $4, 'application/octet-stream', $5, 1000, $6, $1)",
        )
        .bind(Uuid::now_v7())
        .bind(site)
        .bind(kind)
        .bind(filename)
        .bind(ext)
        .bind(format!("{:064x}", i + 1))
        .execute(&db)
        .await
        .unwrap();
    }
    let logged = |db: PgPool| async move {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM publish_log WHERE kind = 'media'")
            .fetch_one(&db)
            .await
            .unwrap()
    };
    assert_eq!(logged(db.clone()).await, 0);

    // The update.
    crate::db::migrate(&db).await.unwrap();
    let rows: Vec<(String, String, String)> =
        sqlx::query_as("SELECT kind, filename, title FROM media ORDER BY id")
            .fetch_all(&db)
            .await
            .unwrap();
    assert_eq!(rows.len(), files.len());
    for (kind, filename, title) in &rows {
        if kind == "image" {
            assert_eq!(title, "", "{filename}");
        } else {
            assert_eq!(title, &title_from_filename(filename), "{filename}");
        }
    }
    assert_eq!(rows[0].2, "Select Board agenda, March 4");
    assert_eq!(
        rows[2].2, "---.pdf",
        "nothing left of the name: the whole name"
    );
    // Nothing a visitor sees changed.
    assert_eq!(logged(db.clone()).await, 0);
    // From now on a new title is such a change, as a file's other words are.
    sqlx::query("UPDATE media SET title = 'Agenda for March 4' WHERE filename LIKE 'Select%'")
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(logged(db.clone()).await, 1);
    // And the column takes no more than a link's worth of words.
    let too_long = sqlx::query("UPDATE media SET title = repeat('a', 256) WHERE kind = 'audio'")
        .execute(&db)
        .await;
    assert!(too_long.is_err());
}

/// A database from before `published_media`, brought up to date with no new import or save:
/// the files its live pages show are there at once, and from then on they follow the pages.
#[tokio::test]
async fn the_update_finds_the_files_already_on_published_pages() {
    use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
    use std::str::FromStr;
    // A database of its own, at the schema before this update. Named as `db::test_database`
    // names its own, so its sweep drops it too.
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set to run these tests");
    let opts = PgConnectOptions::from_str(&url).unwrap();
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(opts.clone())
        .await
        .unwrap();
    let name = format!(
        "bl_test_{}_{}_p",
        chrono::Utc::now().timestamp(),
        Uuid::now_v7().simple()
    );
    sqlx::query(&format!("CREATE DATABASE \"{name}\""))
        .execute(&admin)
        .await
        .unwrap();
    admin.close().await;
    let db = PgPoolOptions::new()
        .max_connections(5)
        .connect_with(opts.database(&name))
        .await
        .unwrap();
    let mut before = sqlx::migrate!("./migrations");
    before.migrations = before
        .migrations
        .iter()
        .filter(|m| m.version < 1140)
        .cloned()
        .collect::<Vec<_>>()
        .into();
    before.run(&db).await.unwrap();
    let there: bool = sqlx::query_scalar("SELECT to_regclass('published_media') IS NOT NULL")
        .fetch_one(&db)
        .await
        .unwrap();
    assert!(!there, "the schema before this update has no such table");

    let site = seed::ensure_site(&db).await.unwrap();
    let files: Vec<Uuid> = (0..6).map(|_| Uuid::now_v7()).collect();
    for (i, id) in files.iter().enumerate() {
        sqlx::query(
            "INSERT INTO media (id, site_id, kind, filename, mime, ext, size, sha256, uploaded_by)
             VALUES ($1, $2, 'document', $3, 'application/pdf', 'pdf', 1000, $4, $1)",
        )
        .bind(id)
        .bind(site)
        .bind(format!("paper-{i}.pdf"))
        .bind(format!("{:064x}", i + 1))
        .execute(&db)
        .await
        .unwrap();
    }
    // Pages as they were left: live ones naming a file in a field and in a section, one with
    // a sharing image, one in the trash, and a draft.
    let page = |n: usize, values: serde_json::Value, sections: serde_json::Value, state: &str| {
        let (db, state) = (db.clone(), state.to_owned());
        async move {
            let (item, rev) = (Uuid::now_v7(), Uuid::now_v7());
            let mut tx = db.begin().await.unwrap();
            sqlx::query(
                "INSERT INTO content_item (id, site_id, type, status, title, path,
                        latest_revision_id, published_revision_id, published_at, trashed_at,
                        revision_count, created_by, updated_by)
                 VALUES ($1, $5, 'page', CASE WHEN $4 = 'draft' THEN 'draft' ELSE 'published' END,
                        'Page ' || $3, '/page-' || $3, $2,
                        CASE WHEN $4 = 'draft' THEN NULL ELSE $2 END,
                        CASE WHEN $4 = 'draft' THEN NULL ELSE now() END,
                        CASE WHEN $4 = 'trash' THEN now() END, 1, $1, $1)",
            )
            .bind(item)
            .bind(rev)
            .bind(n.to_string())
            .bind(&state)
            .bind(site)
            .execute(&mut *tx)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO content_revision (id, item_id, number, title, field_values, sections,
                                               author_id)
                 VALUES ($1, $2, 1, 'Page', $3, $4, $2)",
            )
            .bind(rev)
            .bind(item)
            .bind(values)
            .bind(sections)
            .execute(&mut *tx)
            .await
            .unwrap();
            tx.commit().await.unwrap();
            item
        }
    };
    let first = page(
        1,
        json!({"title": "t", "paper": files[0]}),
        json!([]),
        "live",
    )
    .await;
    page(
        2,
        json!({"title": "t"}),
        json!([{"type": "text", "values": {"body": format!("<p>f-{}</p>", files[1])}},
               {"type": "image", "values": {"image": files[0]}}]),
        "live",
    )
    .await;
    let sharing = page(3, json!({"title": "t"}), json!([]), "live").await;
    sqlx::query("UPDATE content_item SET share_image = $2 WHERE id = $1")
        .bind(sharing)
        .bind(files[2])
        .execute(&db)
        .await
        .unwrap();
    page(
        4,
        json!({"title": "t", "paper": files[3]}),
        json!([]),
        "trash",
    )
    .await;
    page(
        5,
        json!({"title": "t", "paper": files[4]}),
        json!([]),
        "draft",
    )
    .await;

    // The update.
    crate::db::migrate(&db).await.unwrap();
    let mut want = files[..3].to_vec();
    want.sort();
    let (read, kept) = on_published_pages(&db).await;
    assert_eq!(read, want);
    assert_eq!(kept, want, "found by the update itself");
    let pairs: i64 = sqlx::query_scalar("SELECT count(*) FROM published_media")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(pairs, 4, "the first file is on two pages");

    // From then on a page that goes takes its files off, if no other page shows them.
    sqlx::query("UPDATE content_item SET trashed_at = now() WHERE id = $1")
        .bind(first)
        .execute(&db)
        .await
        .unwrap();
    let (read, kept) = on_published_pages(&db).await;
    assert_eq!(kept, read);
    assert_eq!(kept, want, "the other page still shows the first file");
    sqlx::query("UPDATE content_item SET published_revision_id = NULL WHERE id = $1")
        .bind(sharing)
        .execute(&db)
        .await
        .unwrap();
    let (read, kept) = on_published_pages(&db).await;
    assert_eq!(kept, read);
    let mut want = files[..2].to_vec();
    want.sort();
    assert_eq!(kept, want);
}
