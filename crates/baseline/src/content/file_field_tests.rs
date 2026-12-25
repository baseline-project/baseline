//! File fields on public pages, against a real Postgres, through the API as an editor or an
//! agent uses it: a file that is not a picture is a link to it, by its title, with its type and
//! size; a picture is drawn as before; several files are a list; a file that is gone draws
//! nothing; and a page follows its files (`media:<uuid>`), a new title included.

use crate::content::actor::PRINCIPAL_HEADER;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use base64::Engine;
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

struct App {
    router: Router,
    db: PgPool,
    editor: Uuid,
}

async fn app() -> App {
    let db = crate::db::test_database().await;
    crate::content::seed::ensure_site(&db).await.unwrap();
    let a = App {
        router: crate::routes::router(crate::sites::tests::state(db.clone())),
        db,
        editor: Uuid::now_v7(),
    };
    // A meeting, with the files towns attach to one.
    a.ok(
        "POST",
        "/api/v1/content-types",
        json!({"machine_name": "meeting", "label": "Meeting", "url_pattern": "/meetings/{title}",
               "default_sections": [{"type": "page_head"}],
               "fields": [
                   {"name": "title", "label": "Title", "kind": "text", "required": true},
                   {"name": "agenda", "label": "Agenda", "kind": "media"},
                   {"name": "documents", "label": "Documents", "kind": "media", "cardinality": 0},
                   {"name": "minutes", "label": "Minutes", "kind": "reference", "target": "media"},
                   {"name": "photo", "label": "Photo", "kind": "media"},
                   {"name": "photos", "label": "Photos", "kind": "media", "cardinality": 0}]}),
    )
    .await;
    a
}

impl App {
    async fn call(&self, method: &str, uri: &str, body: Value) -> (StatusCode, Value) {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header(PRINCIPAL_HEADER, self.editor.to_string())
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let res = self.router.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn ok(&self, method: &str, uri: &str, body: Value) -> Value {
        let (s, v) = self.call(method, uri, body).await;
        assert!(s.is_success(), "{method} {uri}: {s} {v:#}");
        v
    }

    /// A file in the library, uploaded as the media API takes it.
    async fn upload(&self, filename: &str, bytes: &[u8], alt: &str) -> Value {
        self.ok(
            "POST",
            "/api/v1/media",
            json!({"filename": filename, "alt_text": alt,
                   "data": base64::engine::general_purpose::STANDARD.encode(bytes)}),
        )
        .await
    }

    /// A published meeting with these field values; its id and address.
    async fn meeting(&self, title: &str, values: Value) -> (String, String) {
        self.meeting_with(title, values, json!([{"type": "page_head", "values": {}}]))
            .await
    }

    /// [`App::meeting`], with these sections.
    async fn meeting_with(&self, title: &str, values: Value, sections: Value) -> (String, String) {
        let mut all = json!({"title": title});
        for (k, v) in values.as_object().unwrap() {
            all[k] = v.clone();
        }
        let item = self
            .ok(
                "POST",
                "/api/v1/content",
                json!({"type": "meeting", "values": all, "sections": sections}),
            )
            .await;
        let id = item["id"].as_str().unwrap().to_owned();
        self.ok(
            "POST",
            &format!("/api/v1/content/{id}/transitions"),
            json!({"action": "publish"}),
        )
        .await;
        (id, item["path"].as_str().unwrap().to_owned())
    }

    /// The page as a visitor gets it.
    async fn visit(&self, path: &str) -> String {
        let res = self
            .router
            .clone()
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK, "{path}");
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    async fn stored(&self, path: &str) -> Option<Vec<String>> {
        sqlx::query_scalar("SELECT dependencies FROM rendered_page WHERE path = $1")
            .bind(path)
            .fetch_optional(&self.db)
            .await
            .unwrap()
    }
}

/// A file the library takes as a PDF (it reads the signature), `size` bytes long.
fn pdf(words: &str, size: usize) -> Vec<u8> {
    let mut b = format!("%PDF-1.7\n% {words}\n").into_bytes();
    assert!(b.len() <= size);
    b.resize(size, b' ');
    b
}

fn png(w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbImage::from_fn(w, h, |x, y| image::Rgb([x as u8, y as u8, 90]));
    let mut buf = std::io::Cursor::new(Vec::new());
    img.write_to(&mut buf, image::ImageFormat::Png).unwrap();
    buf.into_inner()
}

/// The page's details list, where an item's own fields are drawn.
fn details(html: &str) -> &str {
    let a = html
        .find("<section class=\"details\"")
        .unwrap_or_else(|| panic!("the page has no details: {html}"));
    let b = html[a..].find("</section>").unwrap() + a;
    &html[a..b]
}

#[tokio::test]
async fn a_pdf_in_a_file_field_is_a_link_with_its_name_type_and_size() {
    let a = app().await;
    let file = a
        .upload(
            "Select Board agenda, March 4.pdf",
            &pdf("agenda", 240_000),
            "",
        )
        .await;
    let (id, url) = (file["id"].as_str().unwrap(), file["url"].as_str().unwrap());
    assert!(
        url.starts_with("/media/o/") && url.ends_with(".pdf"),
        "{url}"
    );
    let (_, path) = a.meeting("Select Board", json!({"agenda": id})).await;

    let html = a.visit(&path).await;
    let link = format!(
        "<a class=\"file\" href=\"{url}\" data-media-id=\"{id}\">Select Board agenda, March 4 (PDF, 240\u{a0}KB)</a>"
    );
    assert!(
        details(&html).contains(&format!("<dt>Agenda</dt><dd>{link}</dd>\n")),
        "{}",
        details(&html)
    );
    // It opens where the visitor is, and the browser decides whether to show or save it.
    assert!(!html.contains("target=") && !html.contains(" download"));
    // The page follows the file.
    let deps = a.stored(&path).await.unwrap();
    assert!(deps.contains(&format!("media:{id}")), "{deps:?}");
    // And the link leads to the file.
    let res = a
        .router
        .clone()
        .oneshot(Request::get(url).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()["content-type"], "application/pdf");
    assert!(!res.headers().contains_key("content-disposition"));
}

#[tokio::test]
async fn a_picture_in_a_file_field_is_drawn_as_before() {
    let a = app().await;
    let one = a
        .upload(
            "town-hall.png",
            &png(40, 30),
            "The front steps of Town Hall",
        )
        .await;
    let two = a
        .upload(
            "wharf.png",
            &png(30, 40),
            "Lobster boats tied up at the wharf",
        )
        .await;
    let (_, path) = a
        .meeting_with(
            "Open house",
            json!({"photo": one["id"], "photos": [one["id"], two["id"]]}),
            json!([
                {"type": "page_head", "values": {}},
                {"type": "image", "values": {"image": one["id"], "caption": "Doors open at six"}},
                {"type": "image", "values": {"image": two["id"]}}]),
        )
        .await;
    let html = a.visit(&path).await;
    // Byte for byte what the Image section drew before files became links: the page's first
    // picture loads at once, the next lazily.
    let figure = |m: &Value, dims: &str, alt: &str, loading: &str, caption: &str| {
        format!(
            "<figure class=\"image\" data-media-id=\"{}\"><img src=\"{}\" {dims} alt=\"{alt}\"{loading}>{caption}</figure>\n",
            m["id"].as_str().unwrap(),
            m["url"].as_str().unwrap()
        )
    };
    assert!(
        html.contains(&format!(
            "</header>\n{}{}<section class=\"details\"",
            figure(
                &one,
                "width=\"40\" height=\"30\"",
                "The front steps of Town Hall",
                " fetchpriority=\"high\"",
                "<figcaption>Doors open at six</figcaption>"
            ),
            figure(
                &two,
                "width=\"30\" height=\"40\"",
                "Lobster boats tied up at the wharf",
                " loading=\"lazy\" decoding=\"async\"",
                ""
            )
        )),
        "{html}"
    );
    let img = |m: &Value, w: u32, h: u32, alt: &str| {
        format!(
            "<img src=\"{}\" width=\"{w}\" height=\"{h}\" alt=\"{alt}\" loading=\"lazy\" decoding=\"async\">",
            m["url"].as_str().unwrap()
        )
    };
    let (one, two) = (
        img(&one, 40, 30, "The front steps of Town Hall"),
        img(&two, 30, 40, "Lobster boats tied up at the wharf"),
    );
    // And what these fields drew.
    assert_eq!(
        details(&html),
        format!(
            "<section class=\"details\" aria-label=\"Details\">\n<dl>\n\
             <dt>Photo</dt><dd>{one}</dd>\n<dt>Photos</dt><dd>{one}, {two}</dd>\n</dl>\n"
        )
    );
}

#[tokio::test]
async fn several_files_in_one_field_are_a_list_of_links() {
    let a = app().await;
    let agenda = a.upload("agenda.pdf", &pdf("agenda", 1_800), "").await;
    let budget = a
        .upload("FY27 budget & warrant.pdf", &pdf("budget", 2_400_000), "")
        .await;
    let photo = a
        .upload(
            "town-hall.png",
            &png(40, 30),
            "The front steps of Town Hall",
        )
        .await;
    let gone = Uuid::now_v7();
    let link = |m: &Value, words: &str| {
        format!(
            "<a class=\"file\" href=\"{}\" data-media-id=\"{}\">{words}</a>",
            m["url"].as_str().unwrap(),
            m["id"].as_str().unwrap()
        )
    };
    let (agenda_link, budget_link) = (
        link(&agenda, "Agenda (PDF, 2\u{a0}KB)"),
        link(&budget, "FY27 budget &amp; warrant (PDF, 2.4\u{a0}MB)"),
    );

    // Two files, and one that is not in the library: a list of the two.
    let (_, path) = a
        .meeting(
            "Town meeting",
            json!({"documents": [agenda["id"], gone, budget["id"]], "minutes": agenda["id"]}),
        )
        .await;
    let html = a.visit(&path).await;
    assert!(
        details(&html).contains(&format!(
            "<dt>Documents</dt><dd><ul class=\"files\">\n<li>{agenda_link}</li>\n<li>{budget_link}</li>\n</ul></dd>\n"
        )),
        "{}",
        details(&html)
    );
    // A reference to a file is drawn the same way.
    assert!(
        details(&html).contains(&format!("<dt>Minutes</dt><dd>{agenda_link}</dd>\n")),
        "{}",
        details(&html)
    );

    // One file in a field that takes several: the link alone.
    let (_, path) = a
        .meeting("Budget hearing", json!({"documents": [budget["id"]]}))
        .await;
    assert!(
        details(&a.visit(&path).await)
            .contains(&format!("<dt>Documents</dt><dd>{budget_link}</dd>\n"))
    );

    // A picture among the files is an item of the list.
    let (_, path) = a
        .meeting(
            "Site walk",
            json!({"documents": [photo["id"], agenda["id"]]}),
        )
        .await;
    let html = a.visit(&path).await;
    let list = details(&html);
    assert!(
        list.contains("<dd><ul class=\"files\">\n<li><img src=\"")
            && list.contains(&format!("</li>\n<li>{agenda_link}</li>\n</ul></dd>")),
        "{list}"
    );
}

#[tokio::test]
async fn a_section_type_made_on_the_site_draws_its_files() {
    let a = app().await;
    a.ok(
        "POST",
        "/api/v1/section-types",
        json!({"machine_name": "downloads", "label": "Downloads", "allowed_everywhere": true,
               "fields": [
                   {"name": "heading", "label": "Heading", "kind": "text"},
                   {"name": "form", "label": "Form", "kind": "media"},
                   {"name": "files", "label": "Files", "kind": "media", "cardinality": 0}]}),
    )
    .await;
    let form = a
        .upload("dog-licence-form.pdf", &pdf("form", 96_000), "")
        .await;
    let sheet = a.upload("fee-schedule.pdf", &pdf("fees", 12_000), "").await;
    let item = a
        .ok(
            "POST",
            "/api/v1/content",
            json!({"type": "page", "path": "/dog-licences", "values": {"title": "Dog licences"},
                   "sections": [{"type": "downloads", "values": {
                       "heading": "Forms", "form": form["id"],
                       "files": [form["id"], sheet["id"]]}}]}),
        )
        .await;
    a.ok(
        "POST",
        &format!(
            "/api/v1/content/{}/transitions",
            item["id"].as_str().unwrap()
        ),
        json!({"action": "publish"}),
    )
    .await;
    let html = a.visit("/dog-licences").await;
    let link = |m: &Value, words: &str| {
        format!(
            "<a class=\"file\" href=\"{}\" data-media-id=\"{}\">{words}</a>",
            m["url"].as_str().unwrap(),
            m["id"].as_str().unwrap()
        )
    };
    let (form_link, sheet_link) = (
        link(&form, "Dog licence form (PDF, 96\u{a0}KB)"),
        link(&sheet, "Fee schedule (PDF, 12\u{a0}KB)"),
    );
    assert!(
        html.contains(&format!(
            "<div class=\"field-form\">{form_link}</div>\n\
             <div class=\"field-files\"><ul class=\"files\">\n<li>{form_link}</li>\n<li>{sheet_link}</li>\n</ul></div>\n"
        )),
        "{html}"
    );
}

#[tokio::test]
async fn a_page_follows_its_file_when_it_is_retitled_replaced_or_deleted() {
    let a = app().await;
    let file = a.upload("agenda.pdf", &pdf("draft", 30_000), "").await;
    let id = file["id"].as_str().unwrap();
    // Uploaded, it is called by its file's name.
    assert_eq!(file["title"], "Agenda");
    let (_, path) = a.meeting("Select Board", json!({"agenda": id})).await;
    assert!(
        a.visit(&path)
            .await
            .contains(">Agenda (PDF, 30\u{a0}KB)</a>")
    );
    assert!(a.stored(&path).await.is_some());

    // A new title: the stored page is dropped, and drawn again with it.
    let changed = a
        .ok(
            "PATCH",
            &format!("/api/v1/media/{id}"),
            json!({"title": "  Select Board agenda,\n March 4 "}),
        )
        .await;
    assert_eq!(changed["title"], "Select Board agenda, March 4");
    assert_eq!(changed["filename"], "agenda.pdf");
    assert!(
        a.stored(&path).await.is_none(),
        "a new title drops the page"
    );
    assert!(
        a.visit(&path)
            .await
            .contains(">Select Board agenda, March 4 (PDF, 30\u{a0}KB)</a>")
    );

    // A new file name changes nothing visitors read.
    a.ok(
        "PATCH",
        &format!("/api/v1/media/{id}"),
        json!({"filename": "sb-2026-03-04-v2.pdf"}),
    )
    .await;
    assert!(
        a.visit(&path)
            .await
            .contains(">Select Board agenda, March 4 (PDF, 30\u{a0}KB)</a>")
    );

    // A new file under the same id: its address and its size, under the same title.
    let new = a
        .ok(
            "PUT",
            &format!("/api/v1/media/{id}/file"),
            json!({"filename": "Select Board agenda (final).pdf",
                   "data": base64::engine::general_purpose::STANDARD.encode(pdf("final", 52_000))}),
        )
        .await;
    assert_ne!(new["url"], file["url"]);
    assert_eq!(new["title"], "Select Board agenda, March 4");
    assert!(a.stored(&path).await.is_none(), "replacing drops the page");
    let html = a.visit(&path).await;
    assert!(
        html.contains(&format!(
            "<a class=\"file\" href=\"{}\" data-media-id=\"{id}\">Select Board agenda, March 4 (PDF, 52\u{a0}KB)</a>",
            new["url"].as_str().unwrap()
        )),
        "{}",
        details(&html)
    );
    assert!(!html.contains(file["url"].as_str().unwrap()));
    // A replacement does not take a title: it keeps the one the file has.
    let (s, v) = a
        .call(
            "PUT",
            &format!("/api/v1/media/{id}/file"),
            json!({"filename": "x.pdf", "title": "Another",
                   "data": base64::engine::general_purpose::STANDARD.encode(pdf("x", 1_000))}),
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert_eq!(v["errors"][0]["path"], "title", "{v}");

    // Emptied: the link reads as the name worked out from the file's name, as before titles.
    let emptied = a
        .ok(
            "PATCH",
            &format!("/api/v1/media/{id}"),
            json!({"title": " "}),
        )
        .await;
    assert_eq!(emptied["title"], "Select Board agenda (final)");
    let kept: String = sqlx::query_scalar("SELECT title FROM media WHERE id = $1::uuid")
        .bind(id)
        .fetch_one(&a.db)
        .await
        .unwrap();
    assert_eq!(kept, "");
    assert!(
        a.visit(&path)
            .await
            .contains(">Select Board agenda (final) (PDF, 52\u{a0}KB)</a>")
    );

    // Deleted: the page is drawn again without the field, and nothing points at the file.
    let (s, _) = a
        .call(
            "DELETE",
            &format!("/api/v1/media/{id}?confirm=true"),
            Value::Null,
        )
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    assert!(a.stored(&path).await.is_none(), "deleting drops the page");
    let html = a.visit(&path).await;
    assert!(
        !html.contains("class=\"file\"") && !html.contains("<dt>Agenda</dt>"),
        "{html}"
    );
    assert!(!html.contains("/media/o/"), "{html}");
    // It still follows the id, as a picture's page does.
    assert!(
        a.stored(&path)
            .await
            .unwrap()
            .contains(&format!("media:{id}"))
    );
}

/// The Image section is for pictures, but its picker can be turned to any kind of file. A file
/// that is not a picture is a link in the picture's place, and does not count as the page's
/// first picture.
#[tokio::test]
async fn a_file_in_an_image_section_is_a_link_in_the_figure() {
    let a = app().await;
    let map = a.upload("harbor-map.pdf", &pdf("map", 880_000), "").await;
    let pic = a
        .upload(
            "wharf.png",
            &png(30, 40),
            "Lobster boats tied up at the wharf",
        )
        .await;
    let (id, url) = (map["id"].as_str().unwrap(), map["url"].as_str().unwrap());
    let (_, path) = a
        .meeting_with(
            "Harbor committee",
            json!({}),
            json!([
                {"type": "page_head", "values": {}},
                {"type": "image", "values": {"image": id, "caption": "Moorings as of May"}},
                {"type": "image", "values": {"image": id}},
                {"type": "image", "values": {"image": pic["id"]}}]),
        )
        .await;
    let html = a.visit(&path).await;
    let link = format!(
        "<a class=\"file\" href=\"{url}\" data-media-id=\"{id}\">Harbor map (PDF, 880\u{a0}KB)</a>"
    );
    assert!(
        html.contains(&format!(
            "<figure class=\"image\" data-media-id=\"{id}\">{link}<figcaption>Moorings as of May</figcaption></figure>\n\
             <figure class=\"image\" data-media-id=\"{id}\">{link}</figure>\n\
             <figure class=\"image\" data-media-id=\"{}\"><img src=\"{}\" width=\"30\" height=\"40\" \
             alt=\"Lobster boats tied up at the wharf\" fetchpriority=\"high\"></figure>\n",
            pic["id"].as_str().unwrap(),
            pic["url"].as_str().unwrap()
        )),
        "{html}"
    );
    assert!(
        a.stored(&path)
            .await
            .unwrap()
            .contains(&format!("media:{id}"))
    );
}

/// A file that is not a picture gets its title when it is uploaded: the one sent, else the
/// name worked out from its file name. A picture has none, and is not given one.
#[tokio::test]
async fn a_file_gets_its_title_when_it_is_uploaded() {
    let a = app().await;
    let stored = |id: String| {
        let db = a.db.clone();
        async move {
            sqlx::query_scalar::<_, String>("SELECT title FROM media WHERE id = $1::uuid")
                .bind(id)
                .fetch_one(&db)
                .await
                .unwrap()
        }
    };
    let plain = a
        .upload("fee-schedule_2027.pdf", &pdf("fees", 9_000), "")
        .await;
    assert_eq!(plain["title"], "Fee schedule 2027");
    assert_eq!(
        stored(plain["id"].as_str().unwrap().to_owned()).await,
        "Fee schedule 2027"
    );
    let named = a
        .ok(
            "POST",
            "/api/v1/media",
            json!({"filename": "scan0042.pdf", "title": " Dog licence  form ",
                   "data": base64::engine::general_purpose::STANDARD.encode(pdf("form", 9_100))}),
        )
        .await;
    assert_eq!(named["title"], "Dog licence form");
    assert_eq!(named["filename"], "scan0042.pdf");
    let (_, path) = a
        .meeting("Licences", json!({"documents": [plain["id"], named["id"]]}))
        .await;
    let html = a.visit(&path).await;
    assert!(
        html.contains(">Fee schedule 2027 (PDF, 9\u{a0}KB)</a>")
            && html.contains(">Dog licence form (PDF, 9\u{a0}KB)</a>"),
        "{}",
        details(&html)
    );

    // A picture: no title is kept, and the API still says what it is called.
    let photo = a
        .upload(
            "town-hall.png",
            &png(40, 30),
            "The front steps of Town Hall",
        )
        .await;
    assert_eq!(photo["title"], "Town hall");
    assert_eq!(stored(photo["id"].as_str().unwrap().to_owned()).await, "");
    for (method, uri, body) in [
        (
            "POST",
            "/api/v1/media".to_owned(),
            json!({"filename": "wharf.png", "title": "The wharf",
                   "alt_text": "Lobster boats tied up at the wharf",
                   "data": base64::engine::general_purpose::STANDARD.encode(png(30, 40))}),
        ),
        (
            "PATCH",
            format!("/api/v1/media/{}", photo["id"].as_str().unwrap()),
            json!({"title": "Town Hall"}),
        ),
    ] {
        let (s, v) = a.call(method, &uri, body).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{method}: {v}");
        assert_eq!(
            (
                v["errors"][0]["path"].as_str(),
                v["errors"][0]["code"].as_str()
            ),
            (Some("title"), Some("not_for_pictures")),
            "{v}"
        );
    }
    // Too long for a link: refused, and nothing changes.
    let (s, v) = a
        .call(
            "PATCH",
            &format!("/api/v1/media/{}", plain["id"].as_str().unwrap()),
            json!({"title": "a".repeat(256)}),
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert_eq!(v["errors"][0]["code"], "too_long", "{v}");
    assert_eq!(
        stored(plain["id"].as_str().unwrap().to_owned()).await,
        "Fee schedule 2027"
    );
    a.ok(
        "PATCH",
        &format!("/api/v1/media/{}", plain["id"].as_str().unwrap()),
        json!({"title": "é".repeat(255)}),
    )
    .await;
}

/// The other way a field's value reaches a public page is a listing, and a listing cannot be
/// given a file field to show (nor a picture): there is nothing for it to draw.
#[tokio::test]
async fn a_listing_cannot_show_a_file_field() {
    let a = app().await;
    let (s, v) = a
        .call(
            "POST",
            "/api/v1/listings",
            json!({"label": "Meetings", "content_type": "meeting",
                   "fields": ["title", "f:agenda"]}),
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert_eq!(v["errors"][0]["path"], "fields[1]", "{v}");
    for field in ["f:documents", "f:minutes", "f:photo"] {
        let (s, v) = a
            .call(
                "POST",
                "/api/v1/listings",
                json!({"label": "Meetings", "content_type": "meeting", "fields": ["title", field]}),
            )
            .await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{field}: {v}");
    }
}

#[test]
fn every_kind_of_file_says_what_it_is() {
    use crate::media::{Media, html::file_link};
    let m = |filename: &str, kind: &str, ext: &str, size: i64| Media {
        id: Uuid::nil(),
        kind: kind.into(),
        filename: filename.into(),
        mime: String::new(),
        ext: ext.into(),
        size,
        sha256: "ab".repeat(32),
        width: None,
        height: None,
        alt_text: String::new(),
        decorative: false,
        caption: String::new(),
        credit: String::new(),
        title: String::new(),
        focal_x: 0.5,
        focal_y: 0.5,
        crops: json!({}),
        derivatives: json!([]),
        derive_error: String::new(),
        usage_count: 0,
        uploaded_by: Uuid::nil(),
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
    };
    let words = |m: &Media| {
        let html = file_link(m);
        let text = html.split_once('>').unwrap().1;
        text.strip_suffix("</a>").unwrap().to_owned()
    };
    assert_eq!(
        file_link(&m("fee-schedule.pdf", "document", "pdf", 312_000)),
        format!(
            "<a class=\"file\" href=\"/media/o/ab/{}.pdf\" data-media-id=\"{}\">Fee schedule (PDF, 312\u{a0}KB)</a>",
            "ab".repeat(32),
            Uuid::nil()
        )
    );
    assert_eq!(
        words(&m("permit_application.docx", "document", "docx", 48_200)),
        "Permit application (Word, 48\u{a0}KB)"
    );
    assert_eq!(
        words(&m("FY27 budget.xlsx", "document", "xlsx", 1_260_000)),
        "FY27 budget (Excel, 1.3\u{a0}MB)"
    );
    assert_eq!(
        words(&m("hearing.mp3", "audio", "mp3", 22_000_000)),
        "Hearing (MP3, 22\u{a0}MB)"
    );
    assert_eq!(
        words(&m("notice.pdf", "document", "pdf", 640)),
        "Notice (PDF, 640\u{a0}bytes)"
    );
    // Its own title, when it has one: the editor's words, not the file's name.
    let mut titled = m("sb-agenda-0304-FINAL(2).pdf", "document", "pdf", 240_000);
    titled.title = "Select Board agenda, March 4".into();
    assert_eq!(
        words(&titled),
        "Select Board agenda, March 4 (PDF, 240\u{a0}KB)"
    );
    // The number and its unit never part: the space between them does not break.
    assert!(!words(&titled).contains("240 KB"));
    // A name is the editor's words: nothing in it is markup.
    assert_eq!(
        words(&m("<b>Fees</b> & \"fines\".pdf", "document", "pdf", 2_000)),
        "&lt;b&gt;Fees&lt;/b&gt; &amp; &quot;fines&quot; (PDF, 2\u{a0}KB)"
    );
}

/// The files on published pages (`published_media`, which the public media list reads) follow
/// every way a page changes: after each step they are the files a live page names in its
/// published fields or sections, or has as its sharing image.
#[tokio::test]
async fn the_files_on_published_pages_follow_the_pages() {
    let a = app().await;
    let id_of = |v: &Value| Uuid::parse_str(v["id"].as_str().unwrap()).unwrap();
    let agenda = id_of(&a.upload("agenda.pdf", &pdf("agenda", 30_000), "").await);
    let minutes = id_of(&a.upload("minutes.pdf", &pdf("minutes", 30_000), "").await);
    let photo = id_of(
        &a.upload("hall.png", &png(40, 30), "The town hall's front door")
            .await,
    );
    let card = id_of(
        &a.upload("card.png", &png(60, 30), "The town seal on a blue card")
            .await,
    );
    let unused = id_of(&a.upload("unused.pdf", &pdf("unused", 30_000), "").await);
    // What is kept, checked against the pages themselves.
    let shown = |why: &'static str| {
        let db = a.db.clone();
        async move {
            let (read, kept) = crate::media::on_published_pages(&db).await;
            assert_eq!(kept, read, "{why}");
            kept
        }
    };
    let set = |ids: &[Uuid]| {
        let mut v = ids.to_vec();
        v.sort();
        v
    };
    assert_eq!(shown("nothing is published yet").await, set(&[]));

    // A draft shows nothing; published, the page shows what it names: in a field, in a list
    // of files, and by an id written into a section's text.
    let draft = a
        .ok(
            "POST",
            "/api/v1/content",
            json!({"type": "meeting", "values": {"title": "Select Board", "agenda": agenda},
                   "sections": [{"type": "page_head", "values": {}},
                                {"type": "text", "values": {"body":
                                    format!("<p>See <a href=\"#f-{photo}\">the photo</a>.</p>")}}]}),
        )
        .await;
    let board = draft["id"].as_str().unwrap().to_owned();
    assert_eq!(shown("a draft").await, set(&[]));
    a.ok(
        "POST",
        &format!("/api/v1/content/{board}/transitions"),
        json!({"action": "publish"}),
    )
    .await;
    assert_eq!(shown("published").await, set(&[agenda, photo]));

    // A new draft changes nothing until it is published; then the page shows the new files.
    a.ok(
        "PUT",
        &format!("/api/v1/content/{board}/draft"),
        json!({"values": {"title": "Select Board", "documents": [minutes, agenda]},
               "sections": [{"type": "page_head", "values": {}}]}),
    )
    .await;
    assert_eq!(shown("a newer draft").await, set(&[agenda, photo]));
    a.ok(
        "POST",
        &format!("/api/v1/content/{board}/transitions"),
        json!({"action": "publish"}),
    )
    .await;
    assert_eq!(shown("published again").await, set(&[agenda, minutes]));

    // A second page shows one of them too, and has a sharing image.
    let (planning, _) = a.meeting("Planning Board", json!({"agenda": agenda})).await;
    a.ok(
        "PATCH",
        &format!("/api/v1/content/{planning}/settings"),
        json!({"share_image": card}),
    )
    .await;
    assert_eq!(
        shown("a second page and its sharing image").await,
        set(&[agenda, minutes, card])
    );
    let pages_of = |file: Uuid| {
        let db = a.db.clone();
        async move {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM published_media WHERE media_id = $1")
                .bind(file)
                .fetch_one(&db)
                .await
                .unwrap()
        }
    };
    assert_eq!(pages_of(agenda).await, 2);

    // The first page comes off the site: the file it shared stays, the one only it showed goes.
    a.ok(
        "POST",
        &format!("/api/v1/content/{board}/transitions"),
        json!({"action": "unpublish"}),
    )
    .await;
    assert_eq!(shown("unpublished").await, set(&[agenda, card]));
    a.ok(
        "POST",
        &format!("/api/v1/content/{board}/transitions"),
        json!({"action": "publish"}),
    )
    .await;
    assert_eq!(shown("live again").await, set(&[agenda, minutes, card]));

    // The trash takes a page's files off, and restoring it brings them back.
    a.ok(
        "POST",
        &format!("/api/v1/content/{planning}/trash"),
        json!({}),
    )
    .await;
    assert_eq!(shown("in the trash").await, set(&[agenda, minutes]));
    a.ok(
        "POST",
        &format!("/api/v1/content/{planning}/untrash"),
        json!({}),
    )
    .await;
    assert_eq!(shown("restored").await, set(&[agenda, minutes, card]));

    // No sharing image any more.
    a.ok(
        "PATCH",
        &format!("/api/v1/content/{planning}/settings"),
        json!({"share_image": null}),
    )
    .await;
    assert_eq!(shown("no sharing image").await, set(&[agenda, minutes]));

    // A file deleted from the library is on no page, though the pages still hold its id.
    a.ok(
        "DELETE",
        &format!("/api/v1/media/{agenda}?confirm=true"),
        json!({}),
    )
    .await;
    assert_eq!(shown("a file deleted").await, set(&[minutes]));

    // A page deleted for good takes its files off.
    a.ok("POST", &format!("/api/v1/content/{board}/trash"), json!({}))
        .await;
    a.ok("DELETE", &format!("/api/v1/content/{board}"), json!({}))
        .await;
    assert_eq!(shown("a page deleted").await, set(&[]));
    assert!(
        !shown("the file no page used").await.contains(&unused),
        "never shown"
    );
}
