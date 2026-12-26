//! What visitors' search shows: each result's type and date, one type at a time with how many
//! there are, and the files on published pages; and that nothing of a draft is in any of it.
use crate::listings::calendar_tests::{App, same_words, town};
use serde_json::json;
use uuid::Uuid;

impl App {
    /// The index job's turn.
    async fn index(&self) -> i64 {
        crate::search::sync(&self.db).await.unwrap()
    }

    /// The search page.
    async fn finds(&self, query: &str) -> String {
        let r = self.page(&format!("/search?{query}")).await;
        assert_eq!(r.status, 200, "{}", r.body);
        r.body
    }

    /// A PDF in the library.
    async fn pdf(&self, filename: &str, title: &str) -> Uuid {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO media (id, site_id, kind, filename, mime, ext, size, sha256, uploaded_by, title)
             SELECT $1, id, 'document', $2, 'application/pdf', 'pdf', 180000, repeat('ab', 32), $1, $3
               FROM site",
        )
        .bind(id)
        .bind(filename)
        .bind(title)
        .execute(&self.db)
        .await
        .unwrap();
        id
    }

    /// The type links: words, number, and which is chosen.
    fn types(html: &str) -> Vec<(String, String, bool)> {
        let nav = html
            .split("<nav class=\"search-types\"")
            .nth(1)
            .and_then(|n| n.split("</nav>").next())
            .unwrap_or("");
        nav.split("<li><a ")
            .skip(1)
            .map(|l| {
                let (tag, rest) = l.split_once('>').unwrap();
                let (words, rest) = rest.split_once(" <span class=\"n\">").unwrap();
                (
                    words.to_owned(),
                    rest.split('<').next().unwrap().to_owned(),
                    tag.contains("aria-current=\"true\""),
                )
            })
            .collect()
    }
}

fn results(html: &str) -> Vec<(String, String)> {
    html.split("<li><p class=\"result-type\">")
        .skip(1)
        .map(|r| {
            let (kind, rest) = r.split_once("</p>").unwrap();
            let title = rest
                .split_once("<a ")
                .and_then(|(_, a)| a.split_once('>'))
                .unwrap()
                .1;
            (kind.to_owned(), title.split('<').next().unwrap().to_owned())
        })
        .collect()
}

fn pairs(l: &[(&str, &str)]) -> Vec<(String, String)> {
    l.iter()
        .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()))
        .collect()
}

async fn harbor() -> App {
    let a = town().await;
    // Notices keep the day they were posted.
    a.ok(
        "POST",
        "/api/v1/content-types",
        json!({
        "machine_name": "notice", "label": "Notice", "url_pattern": "/notices/{title}",
        "fields": [{"name": "title", "label": "Title", "kind": "text", "required": true},
                   {"name": "summary", "label": "Summary", "kind": "formatted_text"},
                   {"name": "posted", "label": "Posted", "kind": "date"},
                   {"name": "document", "label": "Document", "kind": "media"}]}),
    )
    .await;
    a.publish(
        "page",
        "/moorings",
        json!({"title": "Apply for a mooring permit",
        "summary": "<p>Check eligibility &amp; fees.</p>"}),
        json!([]),
    )
    .await;
    a.publish(
        "meeting",
        "/meetings/harbor-7",
        json!({"title": "Harbor Committee", "meeting_date": "2027-01-07",
        "time": "5:30 p.m.", "summary": "<p>Mooring applications are on the agenda.</p>"}),
        json!([]),
    )
    .await;
    a
}

#[tokio::test]
async fn results_say_what_they_are_and_when() {
    let a = harbor().await;
    let list = a
        .pdf("mooring-list.pdf", "Mooring application checklist")
        .await;
    a.publish(
        "notice",
        "/notices/due",
        json!({"title": "2027 mooring applications due March 15",
        "posted": "2027-01-02", "document": list}),
        json!([]),
    )
    .await;
    a.index().await;
    let html = a.finds("q=mooring").await;
    assert!(
        html.contains("<p class=\"site-search-count\" role=\"status\">4 results for “mooring”</p>"),
        "{html}"
    );
    let mut found = results(&html);
    found.sort();
    assert_eq!(
        found,
        pairs(&[
            (
                "Document · PDF, 180\u{a0}KB",
                "Mooring application checklist"
            ),
            ("Meeting", "Harbor Committee"),
            ("Notice", "2027 mooring applications due March 15"),
            ("Page", "Apply for a mooring permit"),
        ])
    );
    // The markup of docs/theme.md.
    assert!(html.contains("<li><p class=\"result-type\">Meeting</p>\n<a href=\"/meetings/harbor-7\">Harbor Committee</a>\n<p class=\"result-date\"><time datetime=\"2027-01-07\">January 7, 2027</time></p>\n<p>Mooring applications are on the agenda.</p></li>"), "{html}");
    assert!(html.contains("<li><p class=\"result-type\">Page</p>\n<a href=\"/moorings\">Apply for a mooring permit</a>\n<p>Check eligibility &amp; fees.</p></li>"), "no date: none said");
    assert!(html.contains(&format!("<p class=\"result-type\">Document · PDF, 180\u{a0}KB</p>\n<a class=\"file\" href=\"/media/o/ab/{}.pdf\" data-media-id=\"{list}\">", "ab".repeat(32))));

    // One type at a time; the numbers stay those of the whole search.
    let all = |chosen: usize| -> Vec<(String, String, bool)> {
        [
            ("All", "4"),
            ("Documents", "1"),
            ("Meetings", "1"),
            ("Notices", "1"),
            ("Pages", "1"),
        ]
        .iter()
        .enumerate()
        .map(|(i, (t, n))| ((*t).to_owned(), (*n).to_owned(), i == chosen))
        .collect()
    };
    assert_eq!(App::types(&html), all(0));
    for (n, (key, title)) in [
        ("document", "Mooring application checklist"),
        ("meeting", "Harbor Committee"),
        ("notice", "2027 mooring applications due March 15"),
        ("page", "Apply for a mooring permit"),
    ]
    .into_iter()
    .enumerate()
    {
        let html = a.finds(&format!("q=mooring&type={key}")).await;
        assert_eq!(App::types(&html), all(n + 1), "{key}");
        let r = results(&html);
        assert_eq!((r.len(), r[0].1.as_str()), (1, title));
        assert!(html.contains("1 result for “mooring”"));
    }
    // A type the site has, with nothing found, says so and leads back.
    let html = a.finds("q=mooring&type=news").await;
    assert!(html.contains("Nothing found for “mooring”") && results(&html).is_empty());
    assert!(html.contains("<a href=\"?q=mooring&amp;type=news\" aria-current=\"true\">News <span class=\"n\">0</span></a>"), "{html}");
    assert!(html.contains("<a href=\"?q=mooring\">All <span class=\"n\">4</span></a>"));
    // One it does not have narrows nothing.
    assert_eq!(results(&a.finds("q=mooring&type=nonsense").await).len(), 4);
    // One type of result: nothing to choose.
    let html = a.finds("q=eligibility").await;
    assert_eq!(results(&html).len(), 1);
    assert!(!html.contains("search-types"));
}

/// A file is found by the title pages show it under, and only while a page visitors can find
/// shows it.
#[tokio::test]
async fn a_file_is_found_by_its_title_while_a_published_page_shows_it() {
    let a = harbor().await;
    let shown = a.pdf("quillwort-final-v3.pdf", "Mooring checklist").await;
    let untitled = a.pdf("zebrafinch-fees.pdf", "").await;
    let draft_only = a.pdf("a.pdf", "Mooring secrets").await;
    a.pdf("b.pdf", "Mooring orphan").await;
    let notice = a
        .publish(
            "notice",
            "/notices/a",
            json!({"title": "Season opens", "document": shown}),
            json!([]),
        )
        .await;
    a.publish(
        "notice",
        "/notices/b",
        json!({"title": "Fees", "document": untitled}),
        json!([]),
    )
    .await;
    let over = a
        .publish("notice", "/notices/c", json!({"title": "Rules"}), json!([]))
        .await;
    a.save(&over, json!({"title": "Rules", "document": draft_only}))
        .await;
    a.index().await;
    let docs = async |q: &str| -> Vec<String> {
        results(&a.finds(&format!("q={q}&type=document")).await)
            .into_iter()
            .map(|(_, t)| t.split(" (").next().unwrap().to_owned())
            .collect()
    };
    assert_eq!(docs("mooring").await, ["Mooring checklist"]);
    // Never by the name it was uploaded under, unless that is what its link reads.
    assert!(docs("quillwort").await.is_empty());
    assert_eq!(docs("zebrafinch").await, ["Zebrafinch fees"]);
    let html = a.finds("q=mooring").await;
    assert!(
        !html.contains("secrets") && !html.contains("orphan"),
        "{html}"
    );
    // A draft that shows it, published: it is found.
    a.act(&over, "publish").await;
    a.index().await;
    let mut both = docs("mooring").await;
    both.sort();
    assert_eq!(both, ["Mooring checklist", "Mooring secrets"]);
    // The page comes off the site: its file is gone at once, before any job has run.
    a.act(&notice, "unpublish").await;
    assert_eq!(docs("mooring").await, ["Mooring secrets"]);
    // Shown only by pages of a type the search leaves out (Settings, Search): left out too.
    let mut s: crate::settings::store::SearchSettings = crate::settings::store::get(&a.db).await;
    s.types = Some(vec!["page".into(), "meeting".into()]);
    crate::settings::store::put(&a.db, &s, Uuid::nil())
        .await
        .unwrap();
    a.index().await;
    assert!(docs("mooring").await.is_empty());
}

/// A draft's words, title and date are in no result, number or suggestion.
#[tokio::test]
async fn nothing_of_a_draft_is_in_results_dates_or_numbers() {
    let a = harbor().await;
    let id = a
        .publish(
            "notice",
            "/notices/a",
            json!({"title": "Mooring season", "posted": "2027-01-02"}),
            json!([]),
        )
        .await;
    a.draft(
        "notice",
        "/notices/never",
        json!({"title": "Mooring fee doubles", "posted": "2027-05-05"}),
        json!([]),
    )
    .await;
    a.save(
        &id,
        json!({"title": "Mooring xylophone", "posted": "2027-06-06"}),
    )
    .await;
    let gone = a
        .publish(
            "notice",
            "/notices/gone",
            json!({"title": "Mooring ban", "posted": "2027-04-04"}),
            json!([]),
        )
        .await;
    a.index().await;
    // Off the site since the index was made: not counted either.
    a.act(&gone, "unpublish").await;
    let html = a.finds("q=mooring").await;
    assert_eq!(
        App::types(&html),
        [
            ("All", "3", true),
            ("Meetings", "1", false),
            ("Notices", "1", false),
            ("Pages", "1", false)
        ]
        .map(|(a, b, c)| (a.to_owned(), b.to_owned(), c)),
        "{html}"
    );
    let html = a.finds("q=mooring&type=notice").await;
    assert_eq!(results(&html), pairs(&[("Notice", "Mooring season")]));
    assert!(html.contains("<time datetime=\"2027-01-02\">January 2, 2027</time>"));
    for q in ["xylophone", "doubles", "ban"] {
        for t in ["", "&type=notice"] {
            let html = a.finds(&format!("q={q}{t}")).await;
            assert!(html.contains("Nothing found for"), "{q}{t}: {html}");
            assert!(!html.contains("Mooring"), "{q}{t}");
        }
    }
}

/// A typo is corrected for one type as for all, and its results can be paged.
#[tokio::test]
async fn a_corrected_search_is_narrowed_and_paged_like_any_other() {
    let a = harbor().await;
    for n in 0..24 {
        a.publish(
            "notice",
            &format!("/notices/{n}"),
            json!({"title": format!("Lighthouse tour {n}")}),
            json!([]),
        )
        .await;
    }
    a.publish(
        "page",
        "/light",
        json!({"title": "Lighthouse history"}),
        json!([]),
    )
    .await;
    a.index().await;
    let html = a.finds("q=lighthuose").await;
    assert!(html.contains("25 results for “lighthuose”"), "{html}");
    assert_eq!(results(&html).len(), 20);
    assert!(html.contains("<a href=\"?q=lighthuose&amp;page=2\" rel=\"next\">Next page</a>"));
    assert_eq!(results(&a.finds("q=lighthuose&page=2").await).len(), 5);
    let html = a.finds("q=lighthuose&type=page").await;
    assert_eq!(results(&html), pairs(&[("Page", "Lighthouse history")]));
    assert_eq!(
        App::types(&html)
            .iter()
            .map(|t| t.1.as_str())
            .collect::<Vec<_>>(),
        ["25", "24", "1"]
    );
}

/// Two results with one title say their day to a screen reader, and the time when they are on
/// one day.
#[tokio::test]
async fn results_with_one_title_are_told_apart() {
    let a = harbor().await;
    for (n, date, time) in [
        (1, "2027-02-04", "9 a.m."),
        (2, "2027-02-04", "5 p.m."),
        (3, "2026-02-04", ""),
    ] {
        a.publish(
            "meeting",
            &format!("/meetings/h{n}"),
            json!({"title": "Harbor Committee", "meeting_date": date, "time": time}),
            json!([]),
        )
        .await;
    }
    a.index().await;
    let html = a.finds("q=harbor").await;
    assert_eq!(same_words(&html), Vec::<String>::new(), "{html}");
    for part in [
        "Harbor Committee<span class=\"sr-only\">, February 4, 2027, 9\u{a0}a.m.</span></a>",
        "Harbor Committee<span class=\"sr-only\">, February 4, 2027, 5\u{a0}p.m.</span></a>",
        "Harbor Committee<span class=\"sr-only\">, February 4, 2026</span></a>",
        "Harbor Committee<span class=\"sr-only\">, January 7, 2027</span></a>",
    ] {
        assert!(html.contains(part), "{part}\n{html}");
    }
}

/// Nothing found: ways to ask again, and the site's `popular` menu when it has one. The words
/// are in the site's language. The log counts a search once, however it is narrowed.
#[tokio::test]
async fn a_search_that_finds_nothing_helps() {
    let a = harbor().await;
    a.index().await;
    let html = a.finds("q=zzqxy").await;
    assert!(
        html.contains(
            "<div class=\"search-help\">\n<h2>Search tips</h2>\n<ul>\n<li>Check the spelling.</li>"
        ),
        "{html}"
    );
    assert!(!html.contains("related-links"));
    a.ok(
        "POST",
        "/api/v1/menus",
        json!({"label": "Popular services", "machine_name": "popular"}),
    )
    .await;
    let html = a.finds("q=zzqxy").await;
    assert!(
        !html.contains("related-links"),
        "an empty menu draws nothing"
    );
    a.ok(
        "POST",
        "/api/v1/menus/popular/links",
        json!({"label": "Moorings", "url": "/moorings"}),
    )
    .await;
    let html = a.finds("q=zzqxy").await;
    assert!(html.contains("<nav class=\"related-links popular\" aria-labelledby=\"popular-h\">\n<h2 id=\"popular-h\">Popular services</h2>\n<ul>\n<li><a href=\"/moorings\">Moorings</a></li>\n</ul>\n</nav>\n</div>"), "{html}");
    let html = a.finds("q=mooring").await;
    assert!(!html.contains("search-help") && !html.contains("popular"));

    a.finds("q=mooring&type=meeting").await;
    a.finds("q=mooring&type=news").await;
    a.finds("q=mooring&page=2").await;
    crate::search::terms::flush(&a.db).await.unwrap();
    let log: Vec<(String, i64, i64)> = sqlx::query_as(
        "SELECT term, searches::bigint, empty::bigint FROM search_term_day ORDER BY term",
    )
    .fetch_all(&a.db)
    .await
    .unwrap();
    assert_eq!(
        log,
        [("mooring".to_owned(), 1, 0), ("zzqxy".to_owned(), 3, 3)]
    );
}

#[tokio::test]
async fn the_page_is_in_the_sites_language() {
    let a = harbor().await;
    let r = a
        .call(
            "POST",
            "/api/v1/languages",
            json!({"code": "es", "live": true}),
        )
        .await;
    assert!(r.status.is_success(), "{}", r.body);
    a.ok(
        "PATCH",
        "/api/v1/languages/es",
        json!({"make_default": true}),
    )
    .await;
    a.index().await;
    let html = a.finds("q=mooring").await;
    for part in [
        "<h1>Búsqueda</h1>",
        ">Buscar en este sitio</label>",
        "2 resultados para “mooring”",
        ">Mostrar</p>",
        ">Todo <span class=\"n\">2</span>",
        ">7 de enero de 2027</time>",
        ">Meeting <span",
    ] {
        assert!(html.contains(part), "{part}\n{html}");
    }
    let html = a.finds("q=zzqxy").await;
    assert!(
        html.contains("No se encontró nada para “zzqxy”") && html.contains("Revise la ortografía.")
    );
}

/// A word on more pages than are read to count them: past 200 a number says "200+", and a type
/// with a few of them among thousands still has its own.
#[tokio::test]
async fn a_word_on_thousands_of_pages_still_counts_the_rare_type() {
    let a = harbor().await;
    crate::content::seed::seed_items(&a.db, 6000, &[Uuid::nil()], "many")
        .await
        .unwrap();
    a.index().await;
    sqlx::query(
        "UPDATE search_published SET body = body || ' mooring' WHERE type IN ('page', 'news')",
    )
    .execute(&a.db)
    .await
    .unwrap();
    for n in 0..3 {
        a.publish(
            "notice",
            &format!("/notices/{n}"),
            json!({"title": format!("Mooring notice {n}")}),
            json!([]),
        )
        .await;
    }
    a.index().await;
    let of = |html: &str| -> Vec<(String, String)> {
        App::types(html)
            .into_iter()
            .map(|(w, n, _)| (w, n))
            .collect()
    };
    let all = pairs(&[
        ("All", "200+"),
        ("Meetings", "1"),
        ("News", "200+"),
        ("Notices", "3"),
        ("Pages", "200+"),
    ]);
    let html = a.finds("q=mooring").await;
    assert_eq!(of(&html), all);
    assert!(
        html.contains("More than 200 results for “mooring”"),
        "{html}"
    );
    let html = a.finds("q=mooring&type=notice").await;
    assert_eq!(of(&html), all);
    assert_eq!(results(&html).len(), 3);
    assert!(html.contains("3 results for “mooring”"));
    // The last page of what can be paged is full, and leads no further.
    let html = a.finds("q=mooring&type=page&page=10").await;
    assert_eq!(results(&html).len(), 20);
    assert!(!html.contains("rel=\"next\""));
}

/// "Newest first": by date, the ones with none last, and offered only where a result has one.
/// The order holds past the few hundred matches that are read to rank them.
#[tokio::test]
async fn results_can_be_sorted_by_date() {
    let a = harbor().await;
    for (n, day) in [(1, "2026-03-01"), (2, "2027-01-20"), (3, "2025-12-31")] {
        a.publish(
            "notice",
            &format!("/notices/{n}"),
            json!({"title": format!("Mooring notice {n}"), "posted": day}),
            json!([]),
        )
        .await;
    }
    a.index().await;
    let order = |html: &str| -> Vec<String> { results(html).into_iter().map(|(_, t)| t).collect() };
    let best = a.finds("q=mooring").await;
    assert!(best.contains("<li><a href=\"?q=mooring\" aria-current=\"true\">Best match</a></li>\n<li><a href=\"?q=mooring&amp;sort=newest\">Newest first</a></li>"), "{best}");
    let newest = a.finds("q=mooring&sort=newest").await;
    assert_eq!(
        order(&newest),
        [
            "Mooring notice 2",
            "Harbor Committee",
            "Mooring notice 1",
            "Mooring notice 3",
            "Apply for a mooring permit"
        ]
    );
    assert_eq!(App::types(&newest).len(), 4, "the same types and numbers");
    // The type keeps the order, and the order the type.
    assert!(newest.contains("<a href=\"?q=mooring&amp;type=notice&amp;sort=newest\">Notices"));
    let notices = a.finds("q=mooring&type=notice&sort=newest").await;
    assert_eq!(
        order(&notices),
        ["Mooring notice 2", "Mooring notice 1", "Mooring notice 3"]
    );
    assert!(notices.contains("<a href=\"?q=mooring&amp;type=notice\">Best match</a>"));
    // No result with a date: no order to choose. An order that is not one is the best match.
    assert!(!a.finds("q=eligibility").await.contains("search-sort"));
    assert_eq!(order(&a.finds("q=mooring&sort=oldest").await), order(&best));
    // A draft's date does not move it.
    let id: String =
        sqlx::query_scalar("SELECT id::text FROM content_item WHERE path = '/notices/3'")
            .fetch_one(&a.db)
            .await
            .unwrap();
    a.save(
        &id,
        json!({"title": "Mooring notice 3", "posted": "2028-01-01"}),
    )
    .await;
    a.index().await;
    assert_eq!(
        order(&a.finds("q=mooring&sort=newest").await),
        order(&newest)
    );

    // On thousands of pages: the newest of all, found or not among the first ones read.
    crate::content::seed::seed_items(&a.db, 6000, &[Uuid::nil()], "many")
        .await
        .unwrap();
    a.index().await;
    sqlx::query(
        "UPDATE search_published SET body = body || ' mooring' WHERE type IN ('page', 'news')",
    )
    .execute(&a.db)
    .await
    .unwrap();
    let html = a.finds("q=mooring&sort=newest").await;
    assert_eq!(order(&html)[..4], order(&newest)[..4]);
    assert_eq!(results(&html).len(), 20, "then those without a date");
    assert!(html.contains("More than 200 results"));
    assert_eq!(
        order(&a.finds("q=mooring&type=notice&sort=newest").await),
        order(&notices)
    );
    let last = a.finds("q=mooring&sort=newest&page=11").await;
    assert_eq!(results(&last).len(), 4, "{last}");
}

/// Pasted text can hold characters nobody sees. A word is found with one of them in it or beside
/// it, in a title or in the text, and so is a search that has one.
#[tokio::test]
async fn a_word_with_a_character_nobody_sees_is_found() {
    let a = town().await;
    for (n, c) in ["\u{2060}", "\u{200b}", "\u{feff}", "\u{ad}"]
        .iter()
        .enumerate()
    {
        a.publish(
            "page",
            &format!("/inside-{n}"),
            json!({"title": format!("Break{c}water {n}")}),
            json!([{"type": "text", "values": {"body": format!("<p>The light{c}house and {c}pilots{c}.</p>")}}]),
        )
        .await;
    }
    a.index().await;
    for word in [
        "breakwater",
        "lighthouse",
        "pilots",
        "pilot",
        "light\u{2060}house",
        "\u{feff}breakwater\u{200b}",
    ] {
        let html = a.finds(&format!("q={word}")).await;
        assert_eq!(results(&html).len(), 4, "{word:?}: {html}");
    }
}

/// A release before the type was kept beside the words writes a page without it. The next index
/// run puts it there, and nothing else has to change for that.
#[tokio::test]
async fn a_page_indexed_without_its_type_gets_it() {
    let a = town().await;
    a.publish(
        "page",
        "/ferry",
        json!({"title": "Ferry times", "summary": "<p>Boats leave hourly.</p>"}),
        json!([]),
    )
    .await;
    a.index().await;
    let kinds = async || -> Vec<String> {
        sqlx::query_scalar("SELECT type FROM search_published")
            .fetch_all(&a.db)
            .await
            .unwrap()
    };
    assert_eq!(kinds().await, ["page"]);
    // As release db90193 writes it.
    sqlx::raw_sql(
        "CREATE TEMP TABLE was AS SELECT * FROM search_published;
         DELETE FROM search_published;
         INSERT INTO search_published (item_id, site_id, revision_id, title, body)
         SELECT item_id, site_id, revision_id, title, body FROM was;",
    )
    .execute(&a.db)
    .await
    .unwrap();
    assert_eq!(a.index().await, 1);
    assert_eq!(kinds().await, ["page"]);
    assert_eq!(results(&a.finds("q=ferry&type=page").await).len(), 1);
    assert_eq!(a.index().await, 0, "and then there is nothing to do");
}

/// A NUL character, which no text in the database can hold, is left out of what is asked.
#[tokio::test]
async fn a_nul_in_a_search_is_left_out() {
    let a = town().await;
    a.publish("page", "/ferry", json!({"title": "Ferry times"}), json!([]))
        .await;
    a.index().await;
    for q in [
        "q=%00",
        "q=x&type=%00",
        "q=fer%00ry",
        "q=ferry&type=pa%00ge",
        "q=ferry&sort=%00",
        "q=ferry&type=page&sort=newest%00",
    ] {
        let html = a.finds(q).await;
        assert_eq!(
            results(&html).len(),
            usize::from(q.contains("fer")),
            "{q}: {html}"
        );
    }
    // The other addresses that are read for something to draw.
    a.calendar("/calendar", "meetings").await;
    for (path, status) in [
        ("/calendar?month=%00", 200),
        ("/calendar?month=2027-01%00", 200),
        ("/calendar?type=%00", 200),
        ("/calendar?type=a%00", 200),
        ("/calendar?page=%00", 200),
        ("/calendar/calendar.ics%00", 404),
        ("/calendar/%00.ics", 404),
        ("/%00.ics", 404),
        ("/calendar/calendar-%00.ics", 404),
        ("/%00", 404),
    ] {
        assert_eq!(a.page(path).await.status, status, "{path}");
    }
}
