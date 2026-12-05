//! Media screens through the router, as a browser without script would use them.

use crate::content::seed;
use crate::media::tests::test_db;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

fn router(db: &PgPool) -> Router {
    crate::routes::router(crate::AppState {
        db: db.clone(),
        config: std::sync::Arc::new(crate::Config {
            bind: "127.0.0.1:0".into(),
            database_url: String::new(),
            origin: "http://localhost".into(),
        }),
        auth: crate::auth::AuthState::for_tests("http://localhost"),
    })
}

struct Res {
    status: StatusCode,
    location: String,
    body: String,
}

async fn send(
    app: &Router,
    who: Uuid,
    perms: Option<&str>,
    req: axum::http::request::Builder,
    body: Body,
) -> Res {
    let mut req = req.header(crate::content::actor::PRINCIPAL_HEADER, who.to_string());
    if let Some(p) = perms {
        req = req.header(crate::content::actor::PERMISSIONS_HEADER, p);
    }
    let res = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
    let status = res.status();
    let location = res
        .headers()
        .get(header::LOCATION)
        .map(|v| v.to_str().unwrap().to_string())
        .unwrap_or_default();
    let b = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    Res {
        status,
        location,
        body: String::from_utf8_lossy(&b).into_owned(),
    }
}

async fn get(app: &Router, who: Uuid, uri: &str) -> Res {
    send(app, who, None, Request::get(uri), Body::empty()).await
}

async fn form(app: &Router, who: Uuid, uri: &str, data: &str) -> Res {
    send(
        app,
        who,
        None,
        Request::post(uri).header(header::CONTENT_TYPE, "application/x-www-form-urlencoded"),
        Body::from(data.to_string()),
    )
    .await
}

fn png() -> Vec<u8> {
    let img = image::RgbImage::from_fn(40, 30, |x, y| image::Rgb([x as u8 * 6, y as u8 * 8, 60]));
    let mut buf = std::io::Cursor::new(Vec::new());
    img.write_to(&mut buf, image::ImageFormat::Png).unwrap();
    buf.into_inner()
}

fn multipart(files: &[(&str, &[u8])]) -> (String, Vec<u8>) {
    let b = "XbaselineX";
    let mut out = Vec::new();
    for (name, bytes) in files {
        out.extend_from_slice(
            format!("--{b}\r\nContent-Disposition: form-data; name=\"files\"; filename=\"{name}\"\r\nContent-Type: application/octet-stream\r\n\r\n").as_bytes(),
        );
        out.extend_from_slice(bytes);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(format!("--{b}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={b}"), out)
}

#[tokio::test]
async fn upload_queue_alt_text_and_library() {
    let Some(db) = test_db().await else { return };
    seed::ensure_site(&db).await.unwrap();
    let app = router(&db);
    let me = Uuid::now_v7();
    let r = get(&app, me, "/admin/media").await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(
        r.body
            .contains("Photos, documents and files for your pages go here."),
        "X02"
    );

    let batch = Uuid::now_v7();
    let (ct, body) = multipart(&[("harbor.png", &png()), ("notes.txt", b"just text")]);
    let r = send(
        &app,
        me,
        None,
        Request::post(format!("/admin/media/upload?batch={batch}"))
            .header(header::CONTENT_TYPE, ct),
        Body::from(body),
    )
    .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(r.location, format!("/admin/media/upload?batch={batch}"));

    let r = get(&app, me, &r.location).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("Queue · 2 files"), "{}", r.body);
    assert!(r.body.contains("Not a file we accept"));
    // Remove takes the refused file off the queue.
    let refused: Uuid =
        sqlx::query_scalar("SELECT id FROM media_upload WHERE batch = $1 AND media_id IS NULL")
            .bind(batch)
            .fetch_one(&db)
            .await
            .unwrap();
    let r = form(
        &app,
        me,
        &format!("/admin/media/upload/remove?batch={batch}&row={refused}"),
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    let r = get(&app, me, &r.location).await;
    assert!(r.body.contains("Queue · 1 file"), "{}", r.body);
    assert!(
        r.body
            .contains("formaction=\"/admin/media/upload/remove?batch=")
    );
    let id: Uuid = sqlx::query_scalar("SELECT id FROM media WHERE upload_batch = $1")
        .bind(batch)
        .fetch_one(&db)
        .await
        .unwrap();
    assert!(r.body.contains(&format!("name=\"alt.{id}\"")));

    // Filler alt text is refused at finish, with the message beside the field.
    let r = form(
        &app,
        me,
        "/admin/media/upload/finish",
        &format!("batch={batch}&alt.{id}=image"),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.body.contains("aria-invalid=\"true\""));
    let r = form(
        &app,
        me,
        "/admin/media/upload/finish",
        &format!("batch={batch}&alt.{id}=Ferry+tied+up+at+the+dock"),
    )
    .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(r.location, "/admin/media?done=upload&n=1");

    let r = get(&app, me, "/admin/media?done=upload&n=1").await;
    assert!(r.body.contains("Added 1 file."));
    assert!(r.body.contains("harbor.png"));
    let r = get(&app, me, "/admin/media?view=list&use=unused").await;
    assert!(r.body.contains("<table class=\"tbl\""));

    // M03: save a focal point and caption; a bad focal point is a 422 with the form again.
    let r = form(
        &app,
        me,
        &format!("/admin/media/{id}"),
        "alt_text=Ferry+tied+up&caption=At+dawn&focal_x=20&focal_y=80",
    )
    .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    let r = get(&app, me, &format!("/admin/media/{id}?done=save")).await;
    assert!(r.body.contains("20% across, 80% down"));
    assert!(r.body.contains("At dawn"));
    let r = form(
        &app,
        me,
        &format!("/admin/media/{id}"),
        "alt_text=x&focal_x=140",
    )
    .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    for page in ["replace", "delete"] {
        let r = get(&app, me, &format!("/admin/media/{id}/{page}")).await;
        assert_eq!(r.status, StatusCode::OK, "{page}");
        assert!(r.body.contains("role=\"dialog\""));
    }
    let r = form(&app, me, &format!("/admin/media/{id}/delete"), "").await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert!(r.location.starts_with("/admin/media?done=delete"));
}

#[tokio::test]
async fn picker_fills_a_content_field() {
    let Some(db) = test_db().await else { return };
    seed::ensure_site(&db).await.unwrap();
    let app = router(&db);
    let me = Uuid::now_v7();
    let actor = crate::content::Actor::system(me);
    let m = crate::media::upload(
        &db,
        &actor,
        crate::media::UploadInput {
            filename: "pier.png".into(),
            bytes: png().into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let item = crate::content::items::create(
        &db,
        &actor,
        serde_json::from_value(serde_json::json!({
            "type": "news", "values": {"title": "Pier", "summary": "<p>Open.</p>"}
        }))
        .unwrap(),
    )
    .await
    .unwrap();
    let edit = format!("/admin/content/{}", item.id);
    let r = get(&app, me, &edit).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(
        r.body.contains("/admin/media/picker?field=v.lead_image"),
        "C09 links to the picker"
    );

    let back = crate::admin::gate::enc(&edit);
    let r = get(
        &app,
        me,
        &format!(
            "/admin/media/picker?field=v.lead_image&return_to={back}&selected={}",
            m.id
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("Alt text for pier.png"));
    // An image needs alt text before it can be used.
    let post = |alt: &str| {
        format!(
            "selected={}&field=v.lead_image&return_to={back}&alt_text={alt}",
            m.id
        )
    };
    let r = form(&app, me, "/admin/media/picker", &post("")).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    let r = form(
        &app,
        me,
        "/admin/media/picker",
        &post("The+pier+at+low+tide"),
    )
    .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(
        r.location,
        format!("{edit}?pick=v.lead_image&media={}", m.id)
    );
    let r = get(&app, me, &r.location).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(
        r.body.contains(&format!("value=\"{}\"", m.id)),
        "the field is filled"
    );
    assert!(r.body.contains("File chosen. Save to keep it."));
}

#[tokio::test]
async fn permissions_and_forms_from_elsewhere() {
    let Some(db) = test_db().await else { return };
    seed::ensure_site(&db).await.unwrap();
    let app = router(&db);
    let me = Uuid::now_v7();
    let r = send(
        &app,
        me,
        Some("content.view"),
        Request::get("/admin/media"),
        Body::empty(),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = send(
        &app,
        me,
        Some("media.view"),
        Request::get("/admin/media/upload"),
        Body::empty(),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "upload needs media.upload");
    let r = send(
        &app,
        me,
        None,
        Request::post("/admin/media/picker")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(header::ORIGIN, "https://evil.example"),
        Body::from("selected=x"),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "cross-site form");
    let r = get(&app, me, &format!("/admin/media/{}", Uuid::now_v7())).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}
