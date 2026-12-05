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

/// A fresh database for one test, uniquely named. Not `#[sqlx::test]`: that names its database
/// after the test's path alone, so the same test running in another checkout against the same
/// Postgres server drops it mid-run. Databases left by earlier runs are dropped after 10 minutes.
pub(crate) async fn test_db() -> Option<PgPool> {
    use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
    use std::str::FromStr;
    let url = std::env::var("DATABASE_URL").ok()?;
    let opts = PgConnectOptions::from_str(&url).ok()?;
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(opts.clone())
        .await
        .ok()?;
    let now = chrono::Utc::now().timestamp();
    let stale: Vec<String> =
        sqlx::query_scalar("SELECT datname FROM pg_database WHERE datname LIKE 'bl_media_test_%'")
            .fetch_all(&admin)
            .await
            .unwrap_or_default();
    for name in stale {
        let born: i64 = name
            .split('_')
            .nth(3)
            .and_then(|t| t.parse().ok())
            .unwrap_or(0);
        if now - born > 600 {
            let _ = sqlx::query(&format!("DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"))
                .execute(&admin)
                .await;
        }
    }
    let name = format!(
        "bl_media_test_{now}_{}",
        &Uuid::now_v7().simple().to_string()[20..]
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
    crate::db::migrate(&db).await.unwrap();
    Some(db)
}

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
    let Some(db) = test_db().await else { return };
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
    let Some(db) = test_db().await else { return };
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
    let Some(db) = test_db().await else { return };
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
    let Some(db) = test_db().await else { return };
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
    let Some(db) = test_db().await else { return };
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
    let Some(db) = test_db().await else { return };
    seed::ensure_site(&db).await.unwrap();
    let state = crate::AppState {
        db: db.clone(),
        config: std::sync::Arc::new(crate::Config {
            bind: "127.0.0.1:0".into(),
            database_url: String::new(),
            origin: "http://localhost".into(),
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
