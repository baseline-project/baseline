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
            allow_unsigned_extensions: false,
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
    let db = test_db().await;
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
    let db = test_db().await;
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
    let db = test_db().await;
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

/// M03 for a file that is not a picture: its Title, the words visitors read as the link to it,
/// in a kit field above the file's name. A picture's screen has none.
#[tokio::test]
async fn a_files_screen_has_its_title_and_a_pictures_does_not() {
    use crate::media::{UploadInput, upload};
    let db = test_db().await;
    seed::ensure_site(&db).await.unwrap();
    let app = router(&db);
    let me = Uuid::now_v7();
    let actor = crate::content::Actor::system(me);
    let doc = upload(
        &db,
        &actor,
        UploadInput {
            filename: "sb-agenda-0304.pdf".into(),
            bytes: axum::body::Bytes::from_static(b"%PDF-1.7\n% agenda\n"),
            ..UploadInput::default()
        },
    )
    .await
    .unwrap();
    let pic = upload(
        &db,
        &actor,
        UploadInput {
            filename: "wharf.png".into(),
            bytes: png().into(),
            alt_text: "Lobster boats tied up at the wharf".into(),
            ..UploadInput::default()
        },
    )
    .await
    .unwrap();
    let uri = format!("/admin/media/{}", doc.id);
    let title_of = |db: PgPool, id: Uuid| async move {
        sqlx::query_scalar::<_, String>("SELECT title FROM media WHERE id = $1")
            .bind(id)
            .fetch_one(&db)
            .await
            .unwrap()
    };

    // The field: its label, its hint, and what the file's links read now.
    let r = get(&app, me, &uri).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(
        r.body.contains(
            "<label class=\"lbl\" for=\"m03-title\"><span class=\"lbl-text\">Title</span><span class=\"help\" id=\"m03-title-help\">Visitors see this as the link text.</span></label>"
        ),
        "{}",
        r.body
    );
    assert!(
        r.body.contains(
            "<input class=\"inp\" id=\"m03-title\" name=\"title\" type=\"text\" value=\"Sb agenda 0304\" aria-describedby=\"m03-title-help\">"
        ),
        "{}",
        r.body
    );
    let at = |needle: &str| r.body.find(needle).unwrap_or_else(|| panic!("no {needle}"));
    assert!(
        at("id=\"m03-title\"") < at("<dt>File name</dt>"),
        "above the file's name"
    );
    // A picture's words are its alt text: no second thing to fill in.
    let r = get(&app, me, &format!("/admin/media/{}", pic.id)).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(!r.body.contains("m03-title") && r.body.contains("m03-alt"));

    // Saved with the form's other words.
    let r = form(
        &app,
        me,
        &uri,
        "title=+Select+Board+agenda%2C++March+4+&caption=For+the+March+meeting&credit=",
    )
    .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert_eq!(r.location, format!("{uri}?done=save"));
    assert_eq!(
        title_of(db.clone(), doc.id).await,
        "Select Board agenda, March 4"
    );
    let r = get(&app, me, &uri).await;
    assert!(
        r.body
            .contains("name=\"title\" type=\"text\" value=\"Select Board agenda, March 4\"")
            && r.body.contains("<title>Select Board agenda, March 4"),
        "{}",
        r.body
    );

    // Too long: the form comes back with what was typed and the problem, and nothing is saved.
    let long = "a".repeat(256);
    let r = form(&app, me, &uri, &format!("title={long}&caption=&credit=")).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        r.body
            .contains("<li><a href=\"#m03-title\">Title: Keep the title to 255 characters or fewer.</a></li>")
            && r.body.contains(&format!(
                "value=\"{long}\" aria-describedby=\"m03-title-help m03-title-error\" aria-invalid=\"true\">"
            ))
            && r.body.contains("id=\"m03-title-error\""),
        "{}",
        r.body
    );
    assert_eq!(
        title_of(db.clone(), doc.id).await,
        "Select Board agenda, March 4"
    );

    // Emptied: the link falls back to the name worked out from the file's name, and so does
    // the field.
    let r = form(&app, me, &uri, "title=&caption=&credit=").await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert_eq!(title_of(db.clone(), doc.id).await, "");
    let r = get(&app, me, &uri).await;
    assert!(r.body.contains("value=\"Sb agenda 0304\""), "{}", r.body);

    // Whoever may not change a file's alt text may read its title and not change it.
    let r = send(
        &app,
        me,
        Some("media.view"),
        Request::get(&uri),
        Body::empty(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(
        r.body
            .contains("value=\"Sb agenda 0304\" aria-describedby=\"m03-title-help\" disabled>"),
        "{}",
        r.body
    );
    let r = send(
        &app,
        me,
        Some("media.view"),
        Request::post(&uri).header(header::CONTENT_TYPE, "application/x-www-form-urlencoded"),
        Body::from("title=Mine+now&caption=&credit="),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(title_of(db.clone(), doc.id).await, "");

    // A picture's form carries no title, and saving it gives it none.
    let r = form(
        &app,
        me,
        &format!("/admin/media/{}", pic.id),
        "alt_text=Lobster+boats+tied+up+at+the+wharf&caption=&credit=&focal_x=50&focal_y=50",
    )
    .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert_eq!(title_of(db.clone(), pic.id).await, "");
}

async fn json_call(
    app: &Router,
    who: Uuid,
    method: &str,
    uri: &str,
    body: serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    let r = send(
        app,
        who,
        None,
        Request::builder()
            .method(method)
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/json"),
        Body::from(body.to_string()),
    )
    .await;
    (
        r.status,
        serde_json::from_str(&r.body).unwrap_or(serde_json::Value::Null),
    )
}

/// M05 without script: New collection, Rename and Delete in place; files in and out from M03
/// and from M01's selection bar; the library and the picker filtered by collection. Then the
/// same through the JSON API.
#[tokio::test]
async fn collections_screens_and_api() {
    let db = test_db().await;
    seed::ensure_site(&db).await.unwrap();
    let app = router(&db);
    let me = Uuid::now_v7();
    let admin = crate::content::Actor::system(me);
    let upload = |name: &'static str| {
        let db = db.clone();
        let admin = admin.clone();
        async move {
            crate::media::upload(
                &db,
                &admin,
                crate::media::UploadInput {
                    filename: name.into(),
                    bytes: png().into(),
                    alt_text: "The ferry dock at dawn".into(),
                    ..crate::media::UploadInput::default()
                },
            )
            .await
            .unwrap()
        }
    };
    let dock = upload("harbor-ferry-dock.png").await;
    let seal = upload("town-seal.png").await;

    let r = get(&app, me, "/admin/media/collections").await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(
        r.body
            .contains("Collections group files by topic or department")
    );
    let r = get(&app, me, "/admin/media/collections?new=1").await;
    assert!(r.body.contains("Create collection"));
    let r = form(&app, me, "/admin/media/collections", "name=").await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.body.contains("Give the collection a name."));
    let r = form(&app, me, "/admin/media/collections", "name=Harbor").await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert_eq!(r.location, "/admin/media/collections?done=new&name=Harbor");
    form(&app, me, "/admin/media/collections", "name=Town+Hall").await;
    let r = form(&app, me, "/admin/media/collections", "name=harbor").await;
    assert!(
        r.body
            .contains("There is already a collection called harbor.")
    );
    let r = get(&app, me, "/admin/media/collections?done=new&name=Harbor").await;
    assert!(r.body.contains("Made Harbor."));
    assert!(r.body.contains("Admins only"));
    assert!(r.body.contains("Who can add"));
    // One Actions menu per row, Delete in red.
    assert!(
        r.body
            .contains("<summary class=\"\">Actions<span class=\"sr-only\"> for Harbor</span>")
    );
    assert!(r.body.contains("class=\"menu-row danger\""));
    let harbor: Uuid = sqlx::query_scalar("SELECT id FROM media_collection WHERE name = 'Harbor'")
        .fetch_one(&db)
        .await
        .unwrap();

    // M03: add the dock to Harbor, then it lists it.
    let r = get(&app, me, &format!("/admin/media/{}", dock.id)).await;
    assert!(r.body.contains("Not in a collection."));
    assert!(
        r.body.contains(
            "<option value=\"{harbor}\""
                .replace("{harbor}", &harbor.to_string())
                .as_str()
        )
    );
    let r = form(
        &app,
        me,
        &format!("/admin/media/{}/collections", dock.id),
        &format!("add={harbor}"),
    )
    .await;
    assert_eq!(
        r.location,
        format!(
            "/admin/media/{}?done=added&name=Harbor#collections",
            dock.id
        )
    );
    let r = get(
        &app,
        me,
        &format!("/admin/media/{}?done=added&name=Harbor", dock.id),
    )
    .await;
    assert!(r.body.contains("Added to Harbor."));
    assert!(
        r.body
            .contains("Remove<span class=\"sr-only\"> from Harbor</span>")
    );

    // M01 filtered by Harbor: the dock only. The picker too.
    let r = get(&app, me, &format!("/admin/media?collection={harbor}")).await;
    assert!(r.body.contains("harbor-ferry-dock.png"));
    assert!(!r.body.contains("town-seal.png"));
    assert!(r.body.contains("All collections"));
    let r = get(
        &app,
        me,
        &format!("/admin/media/picker?return_to=%2Fadmin&field=image&collection={harbor}"),
    )
    .await;
    assert!(r.body.contains("harbor-ferry-dock.png"));
    assert!(!r.body.contains("town-seal.png"));

    // M01's selection bar: add the seal to Harbor, then take the dock out.
    let r = get(
        &app,
        me,
        &format!("/admin/media?view=list&confirm=add&ids={}", seal.id),
    )
    .await;
    assert!(r.body.contains("Add 1 file to a collection"), "{}", r.body);
    let r = form(
        &app,
        me,
        "/admin/media/collections/items",
        &format!(
            "op=add&collection={harbor}&ids={}&back=%2Fadmin%2Fmedia%3Fview%3Dlist",
            seal.id
        ),
    )
    .await;
    assert_eq!(
        r.location,
        "/admin/media?view=list&done=added&n=1&name=Harbor"
    );
    let r = get(
        &app,
        me,
        &format!(
            "/admin/media?collection={harbor}&view=list&confirm=remove&ids={}",
            dock.id
        ),
    )
    .await;
    assert!(r.body.contains("Take 1 file out of Harbor?"));
    let r = form(
        &app,
        me,
        "/admin/media/collections/items",
        &format!(
            "op=remove&collection={harbor}&ids={}&back=%2Fadmin%2Fmedia",
            dock.id
        ),
    )
    .await;
    assert_eq!(r.location, "/admin/media?done=removed&n=1&name=Harbor");
    let r = form(
        &app,
        me,
        "/admin/media/collections/items",
        "op=add&back=%2Fadmin%2Fmedia",
    )
    .await;
    assert!(
        r.location.contains("error=Choose+a+collection")
            || r.location.contains("error=Choose%20a%20collection"),
        "{}",
        r.location
    );

    // Rename and delete in place.
    let r = get(
        &app,
        me,
        &format!("/admin/media/collections?rename={harbor}"),
    )
    .await;
    assert!(r.body.contains("Save name"));
    assert!(r.body.contains("value=\"Harbor\""));
    let r = form(
        &app,
        me,
        &format!("/admin/media/collections/{harbor}"),
        "name=Town+Hall",
    )
    .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    let r = form(
        &app,
        me,
        &format!("/admin/media/collections/{harbor}"),
        "name=Harbor+and+ferries",
    )
    .await;
    assert_eq!(
        r.location,
        "/admin/media/collections?done=rename&name=Harbor+and+ferries"
    );
    let r = get(
        &app,
        me,
        &format!("/admin/media/collections?delete={harbor}"),
    )
    .await;
    assert!(r.body.contains("Delete Harbor and ferries?"));
    assert!(r.body.contains("1 item stay in the library") || r.body.contains("Its 1 item"));
    let r = form(
        &app,
        me,
        &format!("/admin/media/collections/{harbor}/delete"),
        "",
    )
    .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM media")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(left, 2, "files stay");

    // Someone who may not change it gets X03.
    let town: Uuid = sqlx::query_scalar("SELECT id FROM media_collection WHERE name = 'Town Hall'")
        .fetch_one(&db)
        .await
        .unwrap();
    let r = send(
        &app,
        Uuid::now_v7(),
        Some("media.view,media.edit"),
        Request::post(format!("/admin/media/{}/collections", seal.id))
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded"),
        Body::from(format!("add={town}")),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    // The JSON API.
    let (s, v) = json_call(
        &app,
        me,
        "POST",
        "/api/v1/media/collections",
        serde_json::json!({"name": "Logos and seals"}),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let logos = v["id"].as_str().unwrap().to_string();
    let (s, v) = json_call(
        &app,
        me,
        "POST",
        &format!("/api/v1/media/collections/{logos}/items"),
        serde_json::json!({"media_ids": [seal.id]}),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["collection"]["item_count"], 1);
    let (_, v) = json_call(
        &app,
        me,
        "GET",
        &format!("/api/v1/media?collection={logos}"),
        serde_json::Value::Null,
    )
    .await;
    assert_eq!(v["total"], 1);
    let (_, v) = json_call(
        &app,
        me,
        "GET",
        &format!("/api/v1/media/{}", seal.id),
        serde_json::Value::Null,
    )
    .await;
    assert_eq!(v["collections"][0]["name"], "Logos and seals");
    let (_, v) = json_call(
        &app,
        me,
        "GET",
        "/api/v1/media/collections",
        serde_json::Value::Null,
    )
    .await;
    assert_eq!(v["collections"].as_array().unwrap().len(), 2);
    let (s, v) = json_call(
        &app,
        me,
        "PATCH",
        &format!("/api/v1/media/collections/{logos}"),
        serde_json::json!({"name": "Seals"}),
    )
    .await;
    assert_eq!((s, v["name"].as_str()), (StatusCode::OK, Some("Seals")));
    let (s, _) = json_call(
        &app,
        me,
        "POST",
        &format!("/api/v1/media/collections/{logos}/items/remove"),
        serde_json::json!({"media_ids": [seal.id]}),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = json_call(
        &app,
        me,
        "DELETE",
        &format!("/api/v1/media/collections/{logos}"),
        serde_json::Value::Null,
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _) = json_call(
        &app,
        me,
        "GET",
        "/api/v1/media?collection=nope",
        serde_json::Value::Null,
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
}

/// A person (with a role of `role_name` on the one site) or an agent, for M05-who.
async fn principal(db: &PgPool, name: &str, role: Option<Uuid>) -> Uuid {
    let id = Uuid::now_v7();
    let kind = if role.is_some() { "person" } else { "agent" };
    sqlx::query("INSERT INTO principal (id, kind) VALUES ($1, $2)")
        .bind(id)
        .bind(kind)
        .execute(db)
        .await
        .unwrap();
    if let Some(role) = role {
        sqlx::query("INSERT INTO person (id, name, email, status) VALUES ($1, $2, $3, 'active')")
            .bind(id)
            .bind(name)
            .bind(format!("{id}@example.org"))
            .execute(db)
            .await
            .unwrap();
        sqlx::query("INSERT INTO principal_role (principal_id, role_id) VALUES ($1, $2)")
            .bind(id)
            .bind(role)
            .execute(db)
            .await
            .unwrap();
    } else {
        sqlx::query("INSERT INTO agent (id, name, policy) VALUES ($1, $2, 'suggest')")
            .bind(id)
            .bind(name)
            .execute(db)
            .await
            .unwrap();
    }
    id
}

#[tokio::test]
async fn who_can_add_works_without_script() {
    use crate::media::collections as coll;
    let db = test_db().await;
    seed::ensure_site(&db).await.unwrap();
    let app = router(&db);
    let me = Uuid::now_v7();
    let admin = crate::content::Actor::system(me);
    let harbor = coll::create(
        &db,
        &admin,
        coll::CreateInput {
            name: "Harbor".into(),
            can_add: None,
        },
    )
    .await
    .unwrap()
    .id;
    let editor = Uuid::now_v7();
    sqlx::query("INSERT INTO role (id, slug, name, permissions) VALUES ($1, 'harbor_editor', 'Editor', '{media.view,media.edit}')")
        .bind(editor)
        .execute(&db)
        .await
        .unwrap();
    let dana = principal(&db, "Dana Tanaka", Some(editor)).await;
    let permit = principal(&db, "Permit Desk agent", None).await;
    let uri = format!("/admin/media/collections/{harbor}/who");

    // From the row's Actions menu.
    let r = get(&app, me, "/admin/media/collections").await;
    assert!(r.body.contains(&uri), "{}", r.body);

    let r = get(&app, me, &uri).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("Who can add to Harbor"));
    assert!(r.body.contains(">Editors<"), "a role in the plural");
    assert!(
        !r.body.contains(">Site administrators<"),
        "administrators always can"
    );
    assert!(r.body.contains("Nobody by name yet."));

    // Add by name: one match goes straight on the list, not yet saved.
    let r = form(&app, me, &uri, &format!("role={editor}&q=dana+tan&op=add")).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("Added Dana Tanaka. Save to keep this."));
    assert!(r.body.contains(&format!(r#"name="who" value="{dana}""#)));
    assert!(
        r.body.contains(&format!(r#"value="{editor}" checked"#)),
        "ticks kept"
    );
    assert!(r.body.contains(">Editor<"), "her role under her name");
    assert_eq!(
        coll::get(&db, &admin, harbor).await.unwrap().can_add_words,
        "Admins only"
    );
    // Enter in the search box: the hidden first button is Add.
    let r = form(&app, me, &uri, &format!("who={dana}&q=permit")).await;
    assert!(r.body.contains("Agent, suggests only"), "{}", r.body);
    assert!(r.body.contains(&format!(r#"name="who" value="{permit}""#)));
    // Remove takes one off, still unsaved.
    let r = form(
        &app,
        me,
        &uri,
        &format!("who={dana}&who={permit}&remove={dana}"),
    )
    .await;
    assert!(r.body.contains("Took Dana Tanaka off the list."));
    assert!(!r.body.contains(&format!(r#"name="who" value="{dana}""#)));
    // Nobody found, and no name at all.
    let r = form(&app, me, &uri, "q=zzzz&op=add").await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.body.contains("Nobody on this site is called zzzz."));
    assert!(r.body.contains(r#"aria-invalid="true""#));
    let r = form(&app, me, &uri, "q=&op=add").await;
    assert!(r.body.contains("Type a name to search for."));
    // More than one: "Which one?", and the pick adds it while the search is unchanged.
    principal(&db, "Dana Okafor", Some(editor)).await;
    let r = form(&app, me, &uri, "q=dana&op=add").await;
    assert!(r.body.contains("Which one?"));
    let list = r.body.split("Which one?").nth(1).unwrap();
    let list = list.split("Add the one chosen").next().unwrap();
    assert!(
        list.contains(r#"type="radio""#) && !list.contains("checked"),
        "nobody chosen yet"
    );
    assert!(
        r.body.contains(r#"value="search""#),
        "the first button searches while the list shows"
    );
    assert_eq!(
        r.body.matches(r#"value="add""#).count(),
        1,
        "one button adds"
    );
    // Nobody chosen: asked again, as an error.
    let r = form(&app, me, &uri, "q=dana&asked=dana&op=add").await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.body.contains("Choose one of these first."));
    // Search with a pick left over searches again.
    let r = form(
        &app,
        me,
        &uri,
        &format!("q=dana&asked=dana&pick={dana}&op=search"),
    )
    .await;
    assert!(r.body.contains("Which one?") && !r.body.contains("Added Dana"));
    let r = form(
        &app,
        me,
        &uri,
        &format!("q=dana&asked=dana&pick={dana}&op=add"),
    )
    .await;
    assert!(r.body.contains("Added Dana Tanaka."));

    // Save.
    let r = form(
        &app,
        me,
        &uri,
        &format!("role={editor}&who={permit}&q=&op=save"),
    )
    .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(
        r.location,
        format!("/admin/media/collections?done=who&name=Harbor#c-{harbor}")
    );
    assert_eq!(
        coll::get(&db, &admin, harbor).await.unwrap().can_add_words,
        "Editors, Permit Desk agent"
    );
    let r = get(&app, me, "/admin/media/collections?done=who&name=Harbor").await;
    assert!(r.body.contains("Saved who can add to Harbor."));
    let r = get(&app, me, &uri).await;
    assert!(r.body.contains(&format!(r#"value="{editor}" checked"#)));
    assert!(r.body.contains("Permit Desk agent"));

    // It needs settings.change; a missing collection is a missing page.
    let r = send(
        &app,
        me,
        Some("media.view,media.edit"),
        Request::get(&uri),
        Body::empty(),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = send(
        &app,
        me,
        Some("media.view,media.edit,media.delete"),
        Request::get("/admin/media/collections"),
        Body::empty(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(
        !r.body.contains(&uri),
        "no Who can add without settings.change"
    );
    let r = get(
        &app,
        me,
        &format!("/admin/media/collections/{}/who", Uuid::now_v7()),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}
