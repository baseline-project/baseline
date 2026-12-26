//! Site building (migration 0500): taxonomies and terms, which live items carry which topic,
//! a handful of real pages for the menus to point at, menus, listings and the default page frame.
//!
//! Fixed rows the route manifest uses as samples:
//! - taxonomy `topics`; `id term 0`: "Permits and licenses" (top level, with children)
//! - menu `main`; `id menu_link 0`: "Services" (top level, with children)
//! - listing `latest_news`; frame `default`, `id frame_block 2`: its footer text block
//! - pages `/services`, `/services/permits`, `/news`, `/contact` (`id sitebuild_page 0..`)
//! - content type `meeting` with a `meeting_date` date field, 12 meetings around today
//!   (`id sitebuild_meeting 0..`, 8 of them today or later) and the listing
//!   `upcoming_meetings` ("Meeting date is today or later", soonest first)
//! - `/meetings` (`id sitebuild_page 5`): every meeting as a calendar, and as a list that
//!   visitors can narrow by board (`?type=select-board`)
//!
//! Items get topics from the content seeder (`topics` in their field values, `id term n`); this
//! seeder adds the `topics` field to Page and News and fills `content_item_term` from it.
use super::{BoxFuture, Outcome, SeedCx, Seeder};
use serde_json::{Value, json};
use sqlx::Executor;
use uuid::Uuid;

pub struct SiteBuild;

/// machine name, label, content type, filters, sort, per page, fields.
type ListingRow = (
    &'static str,
    &'static str,
    Option<&'static str>,
    Value,
    &'static str,
    i32,
    Value,
);

/// Topics, as in S08: (name, parent index).
pub const TOPICS: &[(&str, Option<usize>)] = &[
    ("Permits and licenses", None),
    ("Building", Some(0)),
    ("Business", Some(0)),
    ("Pets", Some(0)),
    ("Streets and parking", None),
    ("Snow", Some(4)),
    ("Parking", Some(4)),
    ("Trash and recycling", None),
    ("Health", None),
    ("Taxes", None),
];

const VOCABS: &[(&str, &str, &str, &[&str])] = &[
    (
        "topics",
        "Topics",
        "What a page is about, for finding it",
        &[],
    ),
    (
        "departments",
        "Departments",
        "The office that owns a page",
        &[
            "Assessor",
            "Building",
            "Clerk",
            "Finance",
            "Fire",
            "Health",
            "Human resources",
            "Library",
            "Parks",
            "Planning",
            "Police",
            "Public works",
            "Schools",
            "Water",
        ],
    ),
    (
        "audiences",
        "Audiences",
        "Who a page is for",
        &[
            "Residents",
            "Businesses",
            "Visitors",
            "Students",
            "Seniors",
            "Developers",
        ],
    ),
    (
        "neighborhoods",
        "Neighborhoods",
        "Parts of Port Alder",
        &[
            "Harbor",
            "Old Town",
            "North Shore",
            "Mill Creek",
            "Hillside",
            "Eastgate",
            "Bayview",
            "Riverside",
            "Cedar Park",
        ],
    ),
];

impl Seeder for SiteBuild {
    fn name(&self) -> &'static str {
        "sitebuild"
    }

    fn tables(&self) -> &'static [&'static str] {
        &[
            "vocabulary",
            "term",
            "content_item_term",
            "menu",
            "menu_link",
            "listing",
            "page_frame",
            "frame_block",
        ]
    }

    fn seed<'a>(&'a self, cx: &'a SeedCx) -> BoxFuture<'a, anyhow::Result<Outcome>> {
        Box::pin(async move {
            if !cx.table_exists("vocabulary").await? {
                return Ok(Outcome::Skipped("site-building tables don't exist".into()));
            }
            let site = cx.id("site", 0);
            let editor = cx.id("editor", 0);
            let mut tx = cx.db.begin().await?;
            tx.execute("SET CONSTRAINTS ALL DEFERRED").await?;
            let mut rows = 0u64;

            // The site's defaults (made by a trigger) give way to the reference ones.
            for t in [
                "frame_block",
                "page_frame",
                "menu_link",
                "menu",
                "listing",
                "term",
                "vocabulary",
            ] {
                sqlx::query(&format!("DELETE FROM {t}"))
                    .execute(&mut *tx)
                    .await?;
            }

            // Taxonomies and terms.
            let mut term_n = 0u64;
            for (vi, (machine, label, description, names)) in VOCABS.iter().enumerate() {
                let vid = cx.id("vocabulary", vi as u64);
                sqlx::query(
                    "INSERT INTO vocabulary (id, site_id, machine_name, label, description) VALUES ($1, $2, $3, $4, $5)",
                )
                .bind(vid)
                .bind(site)
                .bind(machine)
                .bind(label)
                .bind(description)
                .execute(&mut *tx)
                .await?;
                rows += 1;
                let list: Vec<(&str, Option<usize>)> = if vi == 0 {
                    TOPICS.to_vec()
                } else {
                    names.iter().map(|n| (*n, None)).collect()
                };
                let first = term_n;
                for (k, (name, parent)) in list.iter().enumerate() {
                    let weight = list[..k].iter().filter(|(_, p)| p == parent).count() as i32;
                    sqlx::query(
                        "INSERT INTO term (id, vocabulary_id, parent_id, name, weight) VALUES ($1, $2, $3, $4, $5)",
                    )
                    .bind(cx.id("term", term_n))
                    .bind(vid)
                    .bind(parent.map(|p| cx.id("term", first + p as u64)))
                    .bind(name)
                    .bind(weight)
                    .execute(&mut *tx)
                    .await?;
                    term_n += 1;
                    rows += 1;
                }
            }

            // Page and News carry topics.
            sqlx::query(
                "UPDATE content_type SET fields = fields || $1::jsonb
                  WHERE machine_name IN ('page', 'news')
                    AND NOT fields @> '[{\"name\": \"topics\"}]'",
            )
            .bind(
                json!([{"name": "topics", "label": "Topics", "kind": "reference",
                          "target": "term", "vocabularies": ["topics"], "cardinality": 3}]),
            )
            .execute(&mut *tx)
            .await?;

            // A few real pages for the menus and listings to show.
            let pages = pages(cx);
            for (k, p) in pages.iter().enumerate() {
                let id = cx.id("sitebuild_page", k as u64);
                let rev = cx.id("sitebuild_revision", k as u64);
                let at = cx.epoch - chrono::Duration::days(k as i64 + 1);
                sqlx::query(
                    "INSERT INTO content_item (id, site_id, type, status, title, path, latest_revision_id,
                         published_revision_id, published_at, revision_count, created_by, updated_by,
                         created_at, updated_at)
                     VALUES ($1, $2, 'page', 'published', $3, $4, $5, $5, $6, 1, $7, $7, $6, $6)",
                )
                .bind(id)
                .bind(site)
                .bind(p.title)
                .bind(p.path)
                .bind(rev)
                .bind(at)
                .bind(editor)
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "INSERT INTO content_revision (id, item_id, number, title, field_values, sections, author_id, message, created_at)
                     VALUES ($1, $2, 1, $3, $4, $5, $6, 'First draft', $7)",
                )
                .bind(rev)
                .bind(id)
                .bind(p.title)
                .bind(&p.values)
                .bind(&p.sections)
                .bind(editor)
                .bind(at)
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "INSERT INTO content_publication (revision_id, item_id, published_by, published_at) VALUES ($1, $2, $3, $4)",
                )
                .bind(rev)
                .bind(id)
                .bind(editor)
                .bind(at)
                .execute(&mut *tx)
                .await?;
                rows += 3;
            }

            // Meetings: a type with a date field, some past and some to come (from the real
            // today, so "today or later" always has something to show).
            sqlx::query(
                "INSERT INTO content_type (machine_name, label, description, icon, fields, site_id)
                 VALUES ('meeting', 'Meeting', 'A public meeting: when and where', 'calendar', $1, site_only())
                 ON CONFLICT (site_id, machine_name) DO UPDATE SET fields = excluded.fields",
            )
            .bind(json!([
                {"kind": "text", "name": "title", "label": "Title", "required": true, "max_length": 80},
                {"kind": "formatted_text", "name": "summary", "label": "Summary", "max_length": 300},
                {"kind": "date", "name": "meeting_date", "label": "Meeting date", "required": true},
                {"kind": "text", "name": "time", "label": "Time", "max_length": 60},
                {"kind": "text", "name": "place", "label": "Place", "max_length": 120},
                {"kind": "list", "name": "board", "label": "Board", "options": [
                    {"value": "select_board", "label": "Select Board"},
                    {"value": "planning_board", "label": "Planning Board"},
                    {"value": "board_of_health", "label": "Board of Health"},
                    {"value": "conservation_commission", "label": "Conservation Commission"}]}
            ]))
            .execute(&mut *tx)
            .await?;
            let boards = [
                ("Select Board", "Town Hall, room 2"),
                ("Planning Board", "Town Hall, room 1"),
                ("Board of Health", "Library meeting room"),
                ("Conservation Commission", "Town Hall, room 1"),
            ];
            let today = cx.recent.date_naive();
            for (k, days) in [-20i64, -13, -6, -1, 0, 1, 6, 13, 20, 27, 34, 41]
                .iter()
                .enumerate()
            {
                let (board, place) = boards[k % boards.len()];
                let day = today + chrono::Duration::days(*days);
                let title = format!("{board}, {}", day.format("%B %-d"));
                let id = cx.id("sitebuild_meeting", k as u64);
                let rev = cx.id("sitebuild_meeting_revision", k as u64);
                let at = cx.recent - chrono::Duration::days(30 - k as i64);
                let path = format!(
                    "/meetings/{}-{}",
                    board.to_lowercase().replace(' ', "-"),
                    day.format("%Y-%m-%d")
                );
                sqlx::query(
                    "INSERT INTO content_item (id, site_id, type, status, title, path, latest_revision_id,
                         published_revision_id, published_at, revision_count, created_by, updated_by,
                         created_at, updated_at)
                     VALUES ($1, $2, 'meeting', 'published', $3, $4, $5, $5, $6, 1, $7, $7, $6, $6)",
                )
                .bind(id)
                .bind(site)
                .bind(&title)
                .bind(&path)
                .bind(rev)
                .bind(at)
                .bind(editor)
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "INSERT INTO content_revision (id, item_id, number, title, field_values, sections, author_id, message, created_at)
                     VALUES ($1, $2, 1, $3, $4, '[]', $5, 'First draft', $6)",
                )
                .bind(rev)
                .bind(id)
                .bind(&title)
                .bind(json!({"title": title, "meeting_date": day.format("%Y-%m-%d").to_string(), "place": place,
                             "time": if k % 2 == 0 { "6 p.m." } else { "5:30 p.m." },
                             "board": board.to_lowercase().replace(' ', "_"),
                             "summary": format!("<p>The {board} meets in public. Agendas are posted two days before.</p>")}))
                .bind(editor)
                .bind(at)
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "INSERT INTO content_publication (revision_id, item_id, published_by, published_at) VALUES ($1, $2, $3, $4)",
                )
                .bind(rev)
                .bind(id)
                .bind(editor)
                .bind(at)
                .execute(&mut *tx)
                .await?;
                rows += 3;
            }

            // Menus.
            let page = |k: u64| cx.id("sitebuild_page", k);
            let about = cx.id("content", 0);
            let menus: &[(&str, &str, &str)] = &[
                ("main", "Main menu", "The site's main sections"),
                ("footer", "Footer", "Links at the foot of every page"),
                (
                    "quick_links",
                    "Quick links",
                    "On the home page, under the search box",
                ),
            ];
            for (k, (m, l, d)) in menus.iter().enumerate() {
                sqlx::query(
                    "INSERT INTO menu (id, site_id, machine_name, label, description, updated_at, updated_by)
                     VALUES ($1, $2, $3, $4, $5, $6, $7)",
                )
                .bind(cx.id("menu", k as u64))
                .bind(site)
                .bind(m)
                .bind(l)
                .bind(d)
                .bind(cx.epoch - chrono::Duration::days(2 + 7 * k as i64))
                .bind(cx.id("editor", k as u64))
                .execute(&mut *tx)
                .await?;
                rows += 1;
            }
            // (menu, parent link index, label, page or url)
            enum To {
                Page(Uuid),
                Url(&'static str),
            }
            let links: Vec<(u64, Option<u64>, &str, To)> = vec![
                (0, None, "Services", To::Page(page(0))),
                (0, Some(0), "Permits", To::Page(page(1))),
                (0, Some(0), "Trash and recycling", To::Page(page(4))),
                (0, None, "News", To::Page(page(2))),
                (0, None, "About", To::Page(about)),
                (0, None, "Contact", To::Page(page(3))),
                (1, None, "About Port Alder", To::Page(about)),
                (1, None, "Contact the town", To::Page(page(3))),
                (1, None, "News", To::Page(page(2))),
                (1, None, "Accessibility", To::Url("/about")),
                (2, None, "Pay a parking ticket", To::Page(page(1))),
                (2, None, "Trash pickup days", To::Page(page(4))),
                (
                    2,
                    None,
                    "Report a problem",
                    To::Url("mailto:clerk@portalder.gov"),
                ),
            ];
            for (n, (menu, parent, label, to)) in links.iter().enumerate() {
                let weight = links[..n]
                    .iter()
                    .filter(|l| l.0 == *menu && l.1 == *parent)
                    .count() as i32;
                let (item, url) = match to {
                    To::Page(id) => (Some(*id), None),
                    To::Url(u) => (None, Some(*u)),
                };
                sqlx::query(
                    "INSERT INTO menu_link (id, menu_id, parent_id, label, item_id, url, weight, seen_path, seen_live)
                     VALUES ($1, $2, $3, $4, $5, $6, $7,
                             (SELECT path FROM content_item WHERE id = $5), $5 IS NOT NULL)",
                )
                .bind(cx.id("menu_link", n as u64))
                .bind(cx.id("menu", *menu))
                .bind(parent.map(|p| cx.id("menu_link", p)))
                .bind(label)
                .bind(item)
                .bind(url)
                .bind(weight)
                .execute(&mut *tx)
                .await?;
                rows += 1;
            }

            // Listings.
            let term0 = cx.id("term", 0).to_string();
            let listings: Vec<ListingRow> = vec![
                (
                    "latest_news",
                    "Latest news",
                    Some("news"),
                    json!({}),
                    "newest",
                    10,
                    json!(["title", "published", "summary"]),
                ),
                (
                    "services_a_to_z",
                    "Services A to Z",
                    Some("page"),
                    json!({}),
                    "title",
                    20,
                    json!(["title", "summary"]),
                ),
                (
                    "permit_pages",
                    "Permit pages",
                    Some("page"),
                    json!({"rules": [{"kind": "term", "term": term0}]}),
                    "newest",
                    10,
                    json!(["title", "published", "f:topics"]),
                ),
                (
                    "news_2025",
                    "News from 2025",
                    Some("news"),
                    json!({"rules": [{"kind": "published_before", "date": "2026-01-01"}]}),
                    "oldest",
                    10,
                    json!(["title", "published"]),
                ),
                (
                    "upcoming_meetings",
                    "Upcoming meetings",
                    Some("meeting"),
                    json!({"rules": [{"kind": "date_field", "field": "meeting_date", "when": "today_or_later"}]}),
                    "f:meeting_date",
                    10,
                    json!(["title", "f:meeting_date", "f:place"]),
                ),
                (
                    "meetings",
                    "Meetings",
                    Some("meeting"),
                    json!({}),
                    "f:meeting_date:desc",
                    10,
                    json!(["title", "f:meeting_date", "f:time", "f:place"]),
                ),
                (
                    "recent_changes",
                    "Recent changes",
                    None,
                    json!({"status": "any"}),
                    "updated",
                    25,
                    json!(["title", "type", "updated", "author"]),
                ),
            ];
            for (k, (m, l, ty, filters, sort, per, fields)) in listings.iter().enumerate() {
                sqlx::query(
                    "INSERT INTO listing (id, site_id, machine_name, label, content_type, filters, sort, per_page, fields, updated_by)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
                )
                .bind(cx.id("listing", k as u64))
                .bind(site)
                .bind(m)
                .bind(l)
                .bind(ty)
                .bind(filters)
                .bind(sort)
                .bind(per)
                .bind(fields)
                .bind(editor)
                .execute(&mut *tx)
                .await?;
                rows += 1;
            }

            // The default frame: the main menu in the header, help at the side, contact and
            // two menus in the footer.
            let frame = cx.id("page_frame", 0);
            sqlx::query(
                "INSERT INTO page_frame (id, site_id, machine_name, label, is_default) VALUES ($1, $2, 'default', 'Default', true)",
            )
            .bind(frame)
            .bind(site)
            .execute(&mut *tx)
            .await?;
            let blocks: Vec<(&str, &str, &str, &str, Option<u64>)> = vec![
                ("header", "menu", "", "", Some(0)),
                (
                    "side",
                    "text",
                    "Need a hand?",
                    "<p>Call Town Hall on <a href=\"tel:+15550100\">555 0100</a>, Monday to Friday, 9 to 5.</p>",
                    None,
                ),
                (
                    "footer",
                    "text",
                    "Contact",
                    "<p>Town Hall, 1 Harbor Street, Port Alder</p><p><a href=\"mailto:clerk@portalder.gov\">clerk@portalder.gov</a></p>",
                    None,
                ),
                ("footer", "menu", "", "", Some(1)),
                ("footer", "menu", "", "", Some(2)),
            ];
            for (k, (region, kind, heading, body, menu)) in blocks.iter().enumerate() {
                let weight = blocks[..k].iter().filter(|b| b.0 == *region).count() as i32;
                sqlx::query(
                    "INSERT INTO frame_block (id, frame_id, region, weight, kind, heading, body, menu_id)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
                )
                .bind(cx.id("frame_block", k as u64))
                .bind(frame)
                .bind(region)
                .bind(weight)
                .bind(kind)
                .bind(heading)
                .bind(body)
                .bind(menu.map(|m| cx.id("menu", m)))
                .execute(&mut *tx)
                .await?;
                rows += 1;
            }
            tx.commit().await?;

            // Which live items carry which topic (the content seeder wrote the ids).
            let n = sqlx::query(
                "INSERT INTO content_item_term (term_id, item_id, type, published_at)
                 SELECT term_id, item_id, type, published_at
                   FROM content_item_term_refs(ARRAY(SELECT id FROM content_item))
                 ON CONFLICT DO NOTHING",
            )
            .execute(&cx.db)
            .await?
            .rows_affected();
            rows += n;
            sqlx::query("DELETE FROM rendered_page")
                .execute(&cx.db)
                .await?;
            Ok(Outcome::Seeded(rows))
        })
    }
}

struct Page {
    title: &'static str,
    path: &'static str,
    values: Value,
    sections: Value,
}

fn pages(cx: &SeedCx) -> Vec<Page> {
    let s = |k: u64, j: u64| cx.id("sitebuild_section", k * 16 + j);
    let t = |k: u64| cx.id("term", k).to_string();
    let head = |k: u64| json!({"id": s(k, 0), "type": "page_head", "values": {}});
    vec![
        Page {
            title: "Services",
            path: "/services",
            values: json!({"title": "Services", "summary": "<p>Everything the town does for residents and businesses, A to Z.</p>"}),
            sections: json!([head(0),
                {"id": s(0, 1), "type": "text", "values": {"body": "<p>Find a service by name below. Most can be done online.</p>"}},
                {"id": s(0, 2), "type": "listing", "values": {"heading": "Services A to Z", "listing": "services_a_to_z", "limit": 5}}]),
        },
        Page {
            title: "Permits and licences",
            path: "/services/permits",
            values: json!({"title": "Permits and licences", "topics": [t(0), t(1)],
                           "summary": "<p>Apply for a building, business or pet licence, and check on an application.</p>"}),
            sections: json!([head(1),
                {"id": s(1, 1), "type": "text", "values": {"body": "<p>Most permits take ten working days. You can apply online, by post or at Town Hall.</p><h2>Before you apply</h2><ul><li>Check your property's zoning.</li><li>Have your plans or photos ready.</li></ul>"}},
                {"id": s(1, 2), "type": "steps", "values": {"heading": "How to apply", "steps": [
                    "Create an account on the permits portal.",
                    "Fill in the application and upload your plans.",
                    "Pay the fee. We email you when a decision is made."]}},
                {"id": s(1, 3), "type": "callout", "values": {"heading": "Fees go up in January", "tone": "warning",
                    "message": "<p>New fees apply to applications received from January 1.</p>",
                    "link": {"url": "/about", "title": "Read the fee schedule"}}},
                {"id": s(1, 4), "type": "callout", "values": {"heading": "Faster decisions", "tone": "good_news",
                    "message": "<p>Simple deck and fence permits are now decided within five days.</p>"}},
                {"id": s(1, 5), "type": "contact", "values": {"name": "Building and permits office",
                    "email": "permits@portalder.gov", "phone": "+1 555 0123", "hours": "Monday to Friday, 9 to 4"}},
                {"id": s(1, 6), "type": "listing", "values": {"heading": "Pages about permits", "listing": "permit_pages", "limit": 5}},
                {"id": s(1, 7), "type": "related_links", "values": {"heading": "Related", "links": [
                    {"url": "/services", "title": "All services"}, {"url": "/contact", "title": "Contact the town"}]}}]),
        },
        Page {
            title: "News",
            path: "/news",
            values: json!({"title": "News", "summary": "<p>Announcements from the Town of Port Alder.</p>"}),
            sections: json!([head(2),
                {"id": s(2, 1), "type": "listing", "values": {"heading": "Latest news", "listing": "latest_news", "limit": 5}}]),
        },
        Page {
            title: "Contact the town",
            path: "/contact",
            values: json!({"title": "Contact the town", "summary": "<p>How to reach Town Hall and its offices.</p>"}),
            sections: json!([head(3),
                {"id": s(3, 1), "type": "contact", "values": {"name": "Town Clerk", "email": "clerk@portalder.gov",
                    "phone": "+1 555 0100", "hours": "Monday to Friday, 9 to 5"}},
                {"id": s(3, 2), "type": "text", "values": {"body": "<p>For emergencies, call 911.</p>"}}]),
        },
        Page {
            title: "Trash and recycling",
            path: "/services/trash-and-recycling",
            values: json!({"title": "Trash and recycling", "topics": [t(7)],
                           "summary": "<p>Pickup days, what goes in which bin, and the transfer station.</p>"}),
            sections: json!([head(4),
                {"id": s(4, 1), "type": "text", "values": {"body": "<p>Trash and recycling are picked up once a week. Put your bins out by 7 in the morning.</p>"}}]),
        },
        Page {
            title: "Meetings",
            path: "/meetings",
            values: json!({"title": "Meetings", "summary": "<p>When and where the town's boards meet.</p>"}),
            sections: json!([head(5),
                {"id": s(5, 1), "type": "listing", "values": {"listing": "meetings", "display": "calendar"}},
                {"id": s(5, 2), "type": "listing", "values": {"heading": "All meetings", "listing": "meetings", "filter": "board"}}]),
        },
    ]
}
