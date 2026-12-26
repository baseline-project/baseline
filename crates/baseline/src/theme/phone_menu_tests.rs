//! The header's menu button on phones, and what an upgrade must not change: a site whose
//! stylesheet was written before there was one keeps its header as it was, byte for byte, in
//! both builds and (`snapshot::tests`) after a snapshot import.

use super::stylesheet::css;
use sqlx::PgPool;
use uuid::Uuid;

/// A stylesheet from before the menu button. It talks about the class without having a rule
/// for it.
pub(crate) const OLDER: &str = "/* .head-menus { display: flex } */ .head-nav ul { display: flex } \
                                .head-block::before { content: \".head-menus {}\" }";
/// One that styles it.
pub(crate) const NEWER: &str =
    ".head-nav ul { display: flex } @media (width >= 48rem) { .head-menus { display: flex } }";

/// The header of [`seed_header`]'s site as Baseline drew it before the menu button, up to the
/// site's name, and after it.
pub(crate) fn before(site_name: &str) -> String {
    format!(
        "<header class=\"site-head\">
  <div class=\"wrap head-row\">
    <a class=\"site-name\" href=\"/\">{site_name}</a>
    <div class=\"head-block\"><p>Town Hall is open</p><p><a href=\"/pay\">Pay a bill</a></p></div>
    <nav class=\"head-nav\" aria-label=\"Main menu\">
      <ul>
        <li><a href=\"/harbor\">Harbor</a></li>
        <li><a href=\"/meetings\">Meetings</a></li>
      </ul>
    </nav>
    <div class=\"head-block\"><p class=\"block-title\">Call us</p><p>555 0100 or <a href=\"mailto:hall@town.example\">hall@town.example</a></p></div>
  </div>
</header>"
    )
}

/// The same header with a menu button.
pub(crate) fn with_button(site_name: &str) -> String {
    format!(
        "<header class=\"site-head\">
  <div class=\"wrap head-row\">
    <a class=\"site-name\" href=\"/\">{site_name}</a>
    <div class=\"head-block\"><p>Town Hall is open</p><p><a href=\"/pay\">Pay a bill</a></p></div>
    <button type=\"button\" class=\"menu-button\" popovertarget=\"site-menu\">Menu</button>
    <div class=\"head-menus\" id=\"site-menu\" popover>
    <nav class=\"head-nav\" aria-label=\"Main menu\">
      <ul>
        <li><a href=\"/harbor\">Harbor</a></li>
        <li><a href=\"/meetings\">Meetings</a></li>
      </ul>
    </nav>
    <button type=\"button\" class=\"menu-close\" popovertarget=\"site-menu\" popovertargetaction=\"hide\">Close</button></div>
    <div class=\"head-block\"><p class=\"block-title\">Call us</p><p>555 0100 or <a href=\"mailto:hall@town.example\">hall@town.example</a></p></div>
  </div>
</header>"
    )
}

pub(crate) fn header_of(html: &str) -> &str {
    let a = html.find("<header class=\"site-head\">").expect(html);
    let b = html[a..].find("</header>").unwrap();
    &html[a..a + b + "</header>".len()]
}

/// Text, the main menu with two links, and text again, in the default frame's header. Returns
/// the site's name.
pub(crate) async fn seed_header(db: &PgPool, site: Uuid) -> String {
    sqlx::query(
        "INSERT INTO menu_link (id, menu_id, label, url, weight)
         SELECT gen_random_uuid(), m.id, l.label, l.url, l.weight
           FROM menu m, (VALUES ('Harbor', '/harbor', 0), ('Meetings', '/meetings', 1)) AS l (label, url, weight)
          WHERE m.site_id = $1 AND m.machine_name = 'main'",
    )
    .bind(site)
    .execute(db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO frame_block (id, frame_id, region, weight, kind, heading, body)
         SELECT gen_random_uuid(), f.id, 'header', b.weight, 'text', b.heading, b.body
           FROM page_frame f, (VALUES (-1, '', '<p>Town Hall is open</p><p><a href=\"/pay\">Pay a bill</a></p>'),
                                      (9, 'Call us', '<p>555 0100 or <a href=\"mailto:hall@town.example\">hall@town.example</a></p>')) AS b (weight, heading, body)
          WHERE f.site_id = $1 AND f.is_default",
    )
    .bind(site)
    .execute(db)
    .await
    .unwrap();
    sqlx::query_scalar("SELECT name FROM site WHERE id = $1")
        .bind(site)
        .fetch_one(db)
        .await
        .unwrap()
}

/// Puts a stylesheet in the database. `read`: with what a build that knows the menu button
/// reads from it; without, as an earlier build left it.
pub(crate) async fn put_stylesheet(db: &PgPool, site: Uuid, sheet: &str, read: bool) {
    sqlx::query(
        "INSERT INTO site_stylesheet (site_id, hash, css, phone_menu) VALUES ($1, md5($2), $2, $3)
         ON CONFLICT (site_id) DO UPDATE SET hash = excluded.hash, css = excluded.css,
            phone_menu = excluded.phone_menu",
    )
    .bind(site)
    .bind(sheet)
    .bind(read.then(|| css::has_head_menus(sheet)))
    .execute(db)
    .await
    .unwrap();
}

#[cfg(feature = "manage")]
mod manage {
    use super::*;
    use crate::sites::tests::{Two, two};
    use crate::theme::stylesheet::tests::{A, api, publish, visit};
    use axum::http::StatusCode;
    use serde_json::json;

    async fn set(t: &Two, css: &str) {
        let got = api(t, "PUT", A, Some(json!({"css": css}))).await;
        assert_eq!(got.status, StatusCode::OK, "{}", got.text());
    }

    async fn kept(t: &Two) -> Option<bool> {
        sqlx::query_scalar("SELECT phone_menu FROM site_stylesheet WHERE site_id = $1")
            .bind(t.a)
            .fetch_one(&t.db)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn the_header_changes_only_for_a_stylesheet_with_a_rule_for_it() {
        let t = two().await;
        let name = seed_header(&t.db, t.a).await;
        publish(&t, A, "About", "/about").await;
        let (old, new) = (before(&name), with_button(&name));
        let each = |want: String| {
            let t = &t;
            async move {
                for path in ["/about", "/nothing-here", "/search?q=x"] {
                    let html = visit(t, A, path).await.text();
                    assert_eq!(header_of(&html), want, "{path}");
                    // The skip link is still the first thing on the page.
                    let body = &html[html.find("<body").unwrap()..];
                    assert!(body[body.find('>').unwrap() + 1..].starts_with("\n<a class=\"skip\""));
                }
            }
        };
        // No stylesheet; an older one; one with a rule for it; back again; and none.
        each(old.clone()).await;
        set(&t, OLDER).await;
        assert_eq!(kept(&t).await, Some(false));
        each(old.clone()).await;
        set(&t, NEWER).await;
        assert_eq!(kept(&t).await, Some(true));
        each(new).await;
        set(&t, OLDER).await;
        each(old.clone()).await;
        set(&t, NEWER).await;
        let got = api(&t, "DELETE", A, None).await;
        assert_eq!(got.status, StatusCode::NO_CONTENT);
        each(old).await;
    }

    /// The upgrade itself: stylesheets an earlier build kept are read once, with the
    /// migrations, and only a rule counts.
    #[tokio::test]
    async fn an_upgrade_leaves_an_older_sites_header_alone() {
        let t = two().await;
        let name = seed_header(&t.db, t.a).await;
        publish(&t, A, "About", "/about").await;
        for (sheet, want) in [(OLDER, before(&name)), (NEWER, with_button(&name))] {
            put_stylesheet(&t.db, t.a, sheet, false).await;
            sqlx::query("DELETE FROM rendered_page")
                .execute(&t.db)
                .await
                .unwrap();
            // Not read yet: as it was, whatever the stylesheet says.
            assert_eq!(kept(&t).await, None);
            assert_eq!(
                header_of(&visit(&t, A, "/about").await.text()),
                before(&name)
            );
            crate::db::migrate(&t.db).await.unwrap();
            super::super::forget_stale_pages(&t.db).await.unwrap();
            sqlx::query("DELETE FROM rendered_page")
                .execute(&t.db)
                .await
                .unwrap();
            assert_eq!(kept(&t).await, Some(sheet == NEWER));
            assert_eq!(header_of(&visit(&t, A, "/about").await.text()), want);
        }
    }

    #[tokio::test]
    async fn the_menu_box_holds_the_menus_and_the_search_box() {
        let t = two().await;
        seed_header(&t.db, t.a).await;
        set(&t, NEWER).await;
        let put = |blocks| {
            let t = &t;
            async move {
                let (s, b) = t
                    .send(
                        "PUT",
                        A,
                        "/api/v1/page-frames/default",
                        Some(json!({"regions": {"header": blocks}})),
                    )
                    .await;
                assert_eq!(s, StatusCode::OK, "{b}");
                let html = visit(t, A, "/nothing-here").await.text();
                header_of(&html).to_owned()
            }
        };
        let text = |s: &str| json!({"kind": "text", "body": format!("<p>{s}</p>")});
        let menu = json!({"kind": "menu", "menu": "main"});
        let search = json!({"kind": "search"});
        let html = put(json!([
            text("One"),
            search,
            text("Two"),
            menu,
            text("Three")
        ]))
        .await;
        let order: Vec<usize> = [
            "<p>One</p>",
            "class=\"menu-button\"",
            "class=\"head-menus\"",
            "class=\"head-search\"",
            "class=\"head-nav\"",
            "class=\"menu-close\"",
            "<p>Two</p>",
            "<p>Three</p>",
        ]
        .iter()
        .map(|x| html.find(x).unwrap_or_else(|| panic!("{x}: {html}")))
        .collect();
        assert!(order.is_sorted(), "{html}");
        assert_eq!(html.matches("popover>").count(), 1);
        // A search box alone needs no menu to open.
        let html = put(json!([text("One"), search])).await;
        assert!(
            html.contains("head-search") && !html.contains("popover"),
            "{html}"
        );
        // Nor does text alone.
        let html = put(json!([text("One")])).await;
        assert!(!html.contains("popover"), "{html}");
    }

    #[tokio::test]
    async fn it_keeps_the_current_mark_and_speaks_the_pages_language() {
        let t = two().await;
        seed_header(&t.db, t.a).await;
        set(&t, NEWER).await;
        publish(&t, A, "Harbor", "/harbor").await;
        let html = visit(&t, A, "/harbor").await.text();
        assert!(
            header_of(&html).contains("<a href=\"/harbor\" aria-current=\"page\">Harbor</a>"),
            "{html}"
        );
        for body in [
            json!({"code": "es", "live": true}),
            json!({"code": "vi", "name": "Vietnamese", "native_name": "Tiếng Việt", "live": true}),
        ] {
            let (s, b) = t.send("POST", A, "/api/v1/languages", Some(body)).await;
            assert_eq!(s, StatusCode::CREATED, "{b}");
        }
        let es = visit(&t, A, "/es/nada").await.text();
        assert!(
            es.contains("popovertarget=\"site-menu\">Menú</button>"),
            "{es}"
        );
        assert!(es.contains("popovertargetaction=\"hide\">Cerrar</button>"));
        let vi = visit(&t, A, "/vi/khong").await.text();
        assert!(vi.contains("popovertarget=\"site-menu\" lang=\"en\">Menu</button>"));
    }

    /// The inline editor and the preview draw the page visitors get.
    #[tokio::test]
    async fn the_editor_draws_the_same_header() {
        let t = two().await;
        let name = seed_header(&t.db, t.a).await;
        let id = publish(&t, A, "About", "/about").await;
        for (sheet, want) in [(OLDER, before(&name)), (NEWER, with_button(&name))] {
            set(&t, sheet).await;
            for screen in ["edit", "preview"] {
                let (s, html) = t.get(A, &format!("/admin/content/{id}/{screen}")).await;
                assert_eq!(s, StatusCode::OK);
                // The page is in an attribute, escaped.
                let html = html
                    .replace("&#60;", "<")
                    .replace("&#62;", ">")
                    .replace("&#34;", "\"")
                    .replace("&lt;", "<")
                    .replace("&gt;", ">")
                    .replace("&quot;", "\"");
                assert_eq!(header_of(&html), want, "{screen}");
            }
        }
    }
}
