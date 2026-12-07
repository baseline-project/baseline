//! Media on an install with two sites: a file or collection of one site is a missing one on
//! the other, in the JSON API, the admin pages, the picker and the services.

use super::collections::{self as coll, CreateInput as CollInput, Grant};
use super::*;
use crate::content::Actor;
use crate::sites::{scope, tests::two};
use axum::http::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;

const A: &str = "portalder.gov";
const B: &str = "parks.portalder.gov";

fn png(w: u32, h: u32) -> String {
    use base64::Engine;
    let img = image::RgbImage::from_fn(w, h, |x, y| image::Rgb([x as u8, y as u8, 40]));
    let mut buf = std::io::Cursor::new(Vec::new());
    img.write_to(&mut buf, image::ImageFormat::Png).unwrap();
    base64::engine::general_purpose::STANDARD.encode(buf.into_inner())
}

async fn upload_on(t: &crate::sites::tests::Two, host: &str, alt: &str, w: u32) -> Uuid {
    let (s, body) = t
        .send(
            "POST",
            host,
            "/api/v1/media",
            Some(json!({"filename": "dock.png", "data": png(w, 30), "alt_text": alt})),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    Uuid::parse_str(v["id"].as_str().unwrap()).unwrap()
}

async fn site_of(db: &sqlx::PgPool, id: Uuid) -> Uuid {
    sqlx::query_scalar("SELECT site_id FROM media WHERE id = $1")
        .bind(id)
        .fetch_one(db)
        .await
        .unwrap()
}

async fn alt_of(db: &sqlx::PgPool, id: Uuid) -> String {
    sqlx::query_scalar("SELECT alt_text FROM media WHERE id = $1")
        .bind(id)
        .fetch_one(db)
        .await
        .unwrap()
}

#[tokio::test]
async fn files_of_another_site_are_missing() {
    let t = two().await;
    t.admin_of(t.b).await;
    let mine = upload_on(&t, A, "Ferry at the Port Alder dock", 41).await;
    let theirs = upload_on(&t, B, "Picnic shelter at Alder Park", 43).await;
    // An upload lands on the site it was sent to.
    assert_eq!(site_of(&t.db, mine).await, t.a);
    assert_eq!(site_of(&t.db, theirs).await, t.b);

    // Lists, counts and search on A hold A's file only.
    let (s, body) = t.get(A, "/api/v1/media").await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(body.contains(&mine.to_string()));
    assert!(!body.contains(&theirs.to_string()), "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["total"], json!(1), "{body}");
    let (_, body) = t.get(A, "/api/v1/media?q=Picnic").await;
    assert!(!body.contains(&theirs.to_string()), "{body}");
    let (_, body) = t.get(B, "/api/v1/media?q=Picnic").await;
    assert!(body.contains(&theirs.to_string()), "{body}");

    // By id, from A: missing, and nothing changes.
    for (method, uri, body) in [
        ("GET", format!("/api/v1/media/{theirs}"), None),
        ("GET", format!("/api/v1/media/{theirs}/usage"), None),
        (
            "PATCH",
            format!("/api/v1/media/{theirs}"),
            Some(json!({"alt_text": "Changed from the wrong site"})),
        ),
        ("POST", format!("/api/v1/media/{theirs}/derive"), None),
        (
            "PUT",
            format!("/api/v1/media/{theirs}/file"),
            Some(json!({"filename": "x.png", "data": png(20, 20), "keep_alt": true})),
        ),
        (
            "DELETE",
            format!("/api/v1/media/{theirs}?confirm=true"),
            None,
        ),
    ] {
        let (s, b) = t.send(method, A, &uri, body).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{method} {uri}: {b}");
    }
    assert_eq!(alt_of(&t.db, theirs).await, "Picnic shelter at Alder Park");
    let width: Option<i32> = sqlx::query_scalar("SELECT width FROM media WHERE id = $1")
        .bind(theirs)
        .fetch_one(&t.db)
        .await
        .unwrap();
    assert_eq!(width, Some(43), "not replaced");

    // The other way round.
    let (s, _) = t.get(B, &format!("/api/v1/media/{mine}")).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = t
        .send("DELETE", B, &format!("/api/v1/media/{mine}"), None)
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert_eq!(site_of(&t.db, mine).await, t.a);

    // The admin pages: the library, the file's page, the picker.
    let (s, body) = t.get(A, "/admin/media").await;
    assert_eq!(s, StatusCode::OK);
    assert!(!body.contains(&theirs.to_string()));
    let (s, _) = t.get(A, &format!("/admin/media/{theirs}")).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = t.get(A, &format!("/admin/media/{theirs}/delete")).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, body) = t.get(A, "/admin/media/picker?q=Picnic").await;
    assert_eq!(s, StatusCode::OK);
    assert!(!body.contains(&theirs.to_string()));
    let (_, body) = t
        .get(A, &format!("/admin/media/picker?selected={theirs}"))
        .await;
    assert!(!body.contains(&theirs.to_string()));

    // The services, outside a request: the scope decides.
    let actor = Actor::new(Uuid::now_v7(), vec!["media.view".into()]);
    let found = scope(t.a, get_many(&t.db, &actor, &[mine, theirs]))
        .await
        .unwrap();
    assert_eq!(found.iter().map(|m| m.id).collect::<Vec<_>>(), vec![mine]);
    assert!(scope(t.b, get(&t.db, &actor, mine)).await.is_err());
}

#[tokio::test]
async fn collections_of_another_site_are_missing() {
    let t = two().await;
    t.admin_of(t.b).await;
    let mine = upload_on(&t, A, "Ferry at the Port Alder dock", 41).await;
    let theirs = upload_on(&t, B, "Picnic shelter at Alder Park", 43).await;
    let (s, body) = t
        .send(
            "POST",
            B,
            "/api/v1/media/collections",
            Some(json!({"name": "Shelters"})),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let cb = serde_json::from_str::<Value>(&body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (s, _) = t
        .send(
            "POST",
            B,
            &format!("/api/v1/media/collections/{cb}/items"),
            Some(json!({"media_ids": [theirs]})),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    let (s, body) = t
        .send(
            "POST",
            A,
            "/api/v1/media/collections",
            Some(json!({"name": "Shelters"})),
        )
        .await;
    assert_eq!(
        s,
        StatusCode::CREATED,
        "the same name is free on another site: {body}"
    );
    let ca = serde_json::from_str::<Value>(&body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let (_, body) = t.get(A, "/api/v1/media/collections").await;
    assert!(body.contains(&ca) && !body.contains(&cb), "{body}");
    for (method, uri, body) in [
        ("GET", format!("/api/v1/media/collections/{cb}"), None),
        (
            "PATCH",
            format!("/api/v1/media/collections/{cb}"),
            Some(json!({"name": "Renamed"})),
        ),
        (
            "POST",
            format!("/api/v1/media/collections/{cb}/items"),
            Some(json!({"media_ids": [mine]})),
        ),
        (
            "POST",
            format!("/api/v1/media/collections/{cb}/items/remove"),
            Some(json!({"media_ids": [theirs]})),
        ),
        ("DELETE", format!("/api/v1/media/collections/{cb}"), None),
        // B's file into A's collection.
        (
            "POST",
            format!("/api/v1/media/collections/{ca}/items"),
            Some(json!({"media_ids": [theirs]})),
        ),
    ] {
        let (s, b) = t.send(method, A, &uri, body).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{method} {uri}: {b}");
    }
    let (name, items): (String, i64) = sqlx::query_as(
        "SELECT name, (SELECT count(*) FROM media_collection_item WHERE collection_id = c.id)
           FROM media_collection c WHERE id = $1::uuid",
    )
    .bind(&cb)
    .fetch_one(&t.db)
    .await
    .unwrap();
    assert_eq!((name.as_str(), items), ("Shelters", 1));
    // A file's own page lists only its own site's collections; the library filter by another
    // site's collection finds nothing.
    let (_, body) = t.get(B, &format!("/api/v1/media/{theirs}")).await;
    assert!(body.contains(&cb), "{body}");
    let (_, body) = t.get(A, &format!("/api/v1/media?collection={cb}")).await;
    assert!(!body.contains(&theirs.to_string()), "{body}");
    let (s, body) = t.get(A, "/admin/media/collections").await;
    assert_eq!(s, StatusCode::OK);
    assert!(!body.contains(&cb));
}

#[tokio::test]
async fn who_may_add_reads_roles_on_this_site() {
    let t = two().await;
    // The load-test administrator holds the administrator role on A only. As an actor without
    // every permission, only the collection's grant to that role lets them add.
    let me = Actor::new(
        crate::auth::dev::LOADTEST_ADMIN_ID,
        vec!["media.view".into(), "media.edit".into()],
    );
    let grant = vec![Grant::Role {
        id: crate::auth::people::ADMIN_ROLE_ID,
        name: String::new(),
    }];
    let owner = Actor::new(Uuid::now_v7(), vec![crate::auth::permissions::ALL.into()]);
    let on = |site| {
        let (db, owner, grant) = (t.db.clone(), owner.clone(), grant.clone());
        scope(site, async move {
            coll::create(
                &db,
                &owner,
                CollInput {
                    name: "Banners".into(),
                    can_add: Some(grant),
                },
            )
            .await
            .unwrap()
            .id
        })
    };
    let (ca, cb) = (on(t.a).await, on(t.b).await);
    let a = scope(t.a, coll::get(&t.db, &me, ca)).await.unwrap();
    assert!(a.you_can_add, "the role is held on A");
    let b = scope(t.b, coll::get(&t.db, &me, cb)).await.unwrap();
    assert!(!b.you_can_add, "a role held on A gives nothing on B");
    // And A's collection is not B's to see.
    assert!(scope(t.b, coll::get(&t.db, &me, ca)).await.is_err());
}

#[tokio::test]
async fn upload_queues_show_this_sites_files() {
    let t = two().await;
    let me = Actor::new(
        Uuid::now_v7(),
        vec!["media.view".into(), "media.upload".into()],
    );
    let batch = Uuid::now_v7();
    let m = scope(t.b, async {
        upload(
            &t.db,
            &me,
            UploadInput {
                filename: "shelter.png".into(),
                bytes: {
                    use base64::Engine;
                    base64::engine::general_purpose::STANDARD
                        .decode(png(30, 30))
                        .unwrap()
                        .into()
                },
                alt_text: "Picnic shelter at Alder Park".into(),
                batch: Some(batch),
                ..UploadInput::default()
            },
        )
        .await
        .unwrap()
    })
    .await;
    let on_b = scope(t.b, service::batch(&t.db, &me, batch)).await.unwrap();
    assert_eq!(on_b.len(), 1);
    let on_a = scope(t.a, service::batch(&t.db, &me, batch)).await.unwrap();
    assert!(on_a.is_empty(), "B's file is not in A's queue");
    // Taking the row off A's queue does not delete B's file.
    let row = on_b[0].id;
    assert!(
        scope(t.a, remove_from_batch(&t.db, &me, batch, row))
            .await
            .is_err()
    );
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM media WHERE id = $1")
        .bind(m.id)
        .fetch_one(&t.db)
        .await
        .unwrap();
    assert_eq!(left, 1);
}

/// M05-who on two sites: another site's collection is missing on its page and its form, and a
/// person or agent of another site can be neither found nor granted (404).
#[tokio::test]
async fn who_can_add_stays_on_its_site() {
    let t = two().await;
    t.admin_of(t.b).await;
    let (s, body) = t
        .send(
            "POST",
            B,
            "/api/v1/media/collections",
            Some(json!({"name": "Shelters"})),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let cb = serde_json::from_str::<Value>(&body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (_, body) = t
        .send(
            "POST",
            A,
            "/api/v1/media/collections",
            Some(json!({"name": "Harbor"})),
        )
        .await;
    let ca = serde_json::from_str::<Value>(&body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let who_b = format!("/admin/media/collections/{cb}/who");
    let (s, _) = t.get(A, &who_b).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = t.send_form(A, &who_b, "op=save").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, body) = t.get(B, &who_b).await;
    assert_eq!(s, StatusCode::OK, "{body}");

    // Ranger Rosa holds a role on B only; the Trail agent was made on B.
    let rosa = Uuid::now_v7();
    sqlx::query("INSERT INTO principal (id, kind) VALUES ($1, 'person')")
        .bind(rosa)
        .execute(&t.db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO person (id, name, email, status) VALUES ($1, 'Ranger Rosa', 'rosa@parks.example', 'active')",
    )
    .bind(rosa)
    .execute(&t.db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO principal_role (principal_id, role_id, site_id) VALUES ($1, $2, $3)")
        .bind(rosa)
        .bind(crate::auth::people::ADMIN_ROLE_ID)
        .bind(t.b)
        .execute(&t.db)
        .await
        .unwrap();
    let trail = Uuid::now_v7();
    sqlx::query("INSERT INTO principal (id, kind) VALUES ($1, 'agent')")
        .bind(trail)
        .execute(&t.db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO agent (id, name, site_id) VALUES ($1, 'Trail agent', $2)")
        .bind(trail)
        .bind(t.b)
        .execute(&t.db)
        .await
        .unwrap();

    for id in [rosa, trail] {
        let (s, body) = t
            .send(
                "PATCH",
                A,
                &format!("/api/v1/media/collections/{ca}"),
                Some(json!({"can_add": [{"kind": "principal", "id": id}]})),
            )
            .await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{body}");
        let (s, body) = t
            .send(
                "PATCH",
                B,
                &format!("/api/v1/media/collections/{cb}"),
                Some(json!({"can_add": [{"kind": "principal", "id": id}]})),
            )
            .await;
        assert_eq!(s, StatusCode::OK, "{body}");
    }
    let (_, body) = t.get(A, &format!("/api/v1/media/collections/{ca}")).await;
    assert!(body.contains("Admins only"), "{body}");

    // The search on A finds neither; on B it finds both.
    let (s, body) = t
        .send_form(
            A,
            &format!("/admin/media/collections/{ca}/who"),
            "q=Rosa&op=add",
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(!body.contains(&rosa.to_string()), "{body}");
    let (_, body) = t
        .send_form(
            A,
            &format!("/admin/media/collections/{ca}/who"),
            "q=Trail&op=add",
        )
        .await;
    assert!(!body.contains(&trail.to_string()), "{body}");
    let (s, body) = t.send_form(B, &who_b, "q=Rosa&op=add").await;
    assert_eq!(s, StatusCode::OK);
    assert!(body.contains("Ranger Rosa"), "{body}");
}

/// Dark mode: the person's Theme choice is drawn as data-theme on <html>; Match system draws none.
#[tokio::test]
async fn the_theme_choice_is_on_the_page() {
    let t = two().await;
    let me = crate::auth::dev::LOADTEST_ADMIN_ID;
    for (theme, attr) in [
        ("dark", r#"<html lang="en" data-theme="dark">"#),
        ("light", r#"<html lang="en" data-theme="light">"#),
        ("system", r#"<html lang="en">"#),
    ] {
        sqlx::query(
            "INSERT INTO account_preference (person_id, theme) VALUES ($1, $2)
             ON CONFLICT (person_id) DO UPDATE SET theme = EXCLUDED.theme",
        )
        .bind(me)
        .bind(theme)
        .execute(&t.db)
        .await
        .unwrap();
        for uri in ["/admin/media/collections", "/admin/account"] {
            let (s, body) = t.get(A, uri).await;
            assert_eq!(s, StatusCode::OK, "{uri}");
            assert!(body.contains(attr), "{theme} on {uri}");
        }
    }
}

/// M05-who lists roles from least to most access: fewest permissions that change anything first,
/// then fewest in all.
#[tokio::test]
async fn who_can_add_roles_go_least_first() {
    let t = two().await;
    let me = Actor::new(Uuid::now_v7(), vec!["media.view".into()]);
    for (slug, name, perms) in [
        ("w_big", "Builder", vec!["a.edit", "b.edit", "c.view"]),
        ("w_one", "Changer", vec!["a.edit"]),
        ("w_look", "Looker", vec!["a.view", "b.view", "c.view"]),
    ] {
        sqlx::query("INSERT INTO role (id, slug, name, permissions) VALUES ($1, $2, $3, $4)")
            .bind(Uuid::now_v7())
            .bind(slug)
            .bind(name)
            .bind(perms)
            .execute(&t.db)
            .await
            .unwrap();
    }
    let roles = scope(t.a, coll::role_choices(&t.db, &me)).await.unwrap();
    let at = |n: &str| roles.iter().position(|r| r.name == n).unwrap();
    assert!(at("Lookers") < at("Changers") && at("Changers") < at("Builders"));
    assert!(roles.iter().all(|r| r.name != "Site administrators"));
}
