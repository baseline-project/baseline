//! Snapshots against a real Postgres: what leaves the management side, the publish log, and the
//! public side's refusals, deltas, rollback on failure, drift and blue/green.

use super::format::{self, Manifest, Opened};
use super::import::{self, Options};
use super::live::{self, Target};
use super::tables::{self, Side};
use super::{Error, Kind};
use crate::media::store::{LocalStore, Store};
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use baseline_ext::signing::SecretKey;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::path::{Path, PathBuf};
use tower::ServiceExt;
use uuid::Uuid;

fn key() -> SecretKey {
    SecretKey::from_seed([7; 32])
}

fn other_key() -> SecretKey {
    SecretKey::from_seed([8; 32])
}

// ---- The management side ----------------------------------------------------------------------

struct Manage {
    router: Router,
    db: PgPool,
    editor: Uuid,
    site: Uuid,
    store: LocalStore,
    dir: PathBuf,
    n: std::sync::atomic::AtomicUsize,
}

async fn manage() -> Manage {
    let db = crate::db::test_database().await;
    let site = crate::content::seed::ensure_site(&db).await.unwrap();
    let dir = std::env::temp_dir().join(format!("bl-snapshot-{}", Uuid::now_v7().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    let m = Manage {
        router: crate::routes::router(crate::sites::tests::state(db.clone())),
        db,
        editor: Uuid::now_v7(),
        site,
        store: LocalStore::new(dir.join("manage-media")),
        dir,
        n: Default::default(),
    };
    m.publish(
        "Port Alder harbour",
        "/",
        "<p>Welcome to the harbour town.</p>",
    )
    .await;
    m
}

impl Manage {
    async fn api(&self, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        let mut req = Request::builder().method(method).uri(uri).header(
            crate::content::actor::PRINCIPAL_HEADER,
            self.editor.to_string(),
        );
        let body = match body {
            Some(b) => {
                req = req.header("content-type", "application/json");
                Body::from(b.to_string())
            }
            None => Body::empty(),
        };
        let res = self
            .router
            .clone()
            .oneshot(req.body(body).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn ok(&self, method: &str, uri: &str, body: Option<Value>) -> Value {
        let (s, v) = self.api(method, uri, body).await;
        assert!(s.is_success(), "{method} {uri}: {s} {v:#}");
        v
    }

    async fn draft(&self, title: &str, path: &str, body: &str) -> String {
        let v = self
            .ok(
                "POST",
                "/api/v1/content",
                Some(
                    json!({"type": "page", "path": path, "values": {"title": title},
                            "sections": [{"type": "text", "values": {"body": body}}]}),
                ),
            )
            .await;
        v["id"].as_str().unwrap().to_owned()
    }

    async fn act(&self, id: &str, action: &str) {
        self.ok(
            "POST",
            &format!("/api/v1/content/{id}/transitions"),
            Some(json!({"action": action})),
        )
        .await;
    }

    async fn publish(&self, title: &str, path: &str, body: &str) -> String {
        let id = self.draft(title, path, body).await;
        self.act(&id, "publish").await;
        id
    }

    /// A new draft revision of a live page.
    async fn edit(&self, id: &str, title: &str, body: &str) {
        self.ok(
            "PUT",
            &format!("/api/v1/content/{id}/draft"),
            Some(
                json!({"values": {"title": title}, "message": "SECRET-REVISION-MESSAGE",
                        "sections": [{"type": "text", "values": {"body": body}}]}),
            ),
        )
        .await;
    }

    async fn seq(&self) -> i64 {
        sqlx::query_scalar("SELECT coalesce(max(seq), 0) FROM publish_sequence WHERE site_id = $1")
            .bind(self.site)
            .fetch_one(&self.db)
            .await
            .unwrap()
    }

    async fn log_since(&self, seq: i64) -> Vec<(String, String, String)> {
        sqlx::query_as(
            "SELECT kind, ref, action FROM publish_log WHERE site_id = $1 AND seq > $2 ORDER BY seq",
        )
        .bind(self.site)
        .bind(seq)
        .fetch_all(&self.db)
        .await
        .unwrap()
    }

    async fn export(&self, since: Option<i64>, key: &SecretKey) -> (PathBuf, Manifest) {
        let n = self.n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let out = self.dir.join(format!("{n}.bls"));
        let e = super::export::export(&self.db, self.site, since, &out, key, &self.store)
            .await
            .unwrap();
        assert!(e.missing_files.is_empty(), "{:?}", e.missing_files);
        (out, e.manifest)
    }

    async fn projection(&self) -> tables::Projection {
        let mut tx = self.db.begin().await.unwrap();
        let p = tables::project(&mut tx, self.site, Side::Manage)
            .await
            .unwrap();
        tx.rollback().await.unwrap();
        p
    }

    /// A picture in the library, its file in the store.
    async fn picture(&self, bytes: &[u8]) -> Uuid {
        let sha = tables::hex(&<sha2::Sha256 as sha2::Digest>::digest(bytes));
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO media (id, site_id, kind, filename, mime, ext, size, sha256, width, height,
                                alt_text, uploaded_by)
             VALUES ($1, $2, 'image', 'harbour.png', 'image/png', 'png', $3, $4, 10, 10,
                     'The harbour at dawn', $5)",
        )
        .bind(id)
        .bind(self.site)
        .bind(bytes.len() as i64)
        .bind(&sha)
        .bind(self.editor)
        .execute(&self.db)
        .await
        .unwrap();
        self.store
            .put(
                &crate::media::keys::original(&sha, "png"),
                bytes.to_vec().into(),
                "image/png",
            )
            .await
            .unwrap();
        id
    }

    /// A PDF in the library under `filename`, as an upload leaves it (its title worked out
    /// from that name), its file in the store.
    async fn document(&self, filename: &str, bytes: &[u8]) -> (Uuid, String) {
        let sha = tables::hex(&<sha2::Sha256 as sha2::Digest>::digest(bytes));
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO media (id, site_id, kind, filename, mime, ext, size, sha256, uploaded_by,
                                title)
             VALUES ($1, $2, 'document', $3, 'application/pdf', 'pdf', $4, $5, $6, $7)",
        )
        .bind(id)
        .bind(self.site)
        .bind(filename)
        .bind(bytes.len() as i64)
        .bind(&sha)
        .bind(self.editor)
        .bind(crate::media::title_from_filename(filename))
        .execute(&self.db)
        .await
        .unwrap();
        let key = crate::media::keys::original(&sha, "pdf");
        self.store
            .put(&key, bytes.to_vec().into(), "application/pdf")
            .await
            .unwrap();
        (id, key)
    }

    /// A visitor's request to the management side's own site.
    async fn page(&self, path: &str) -> (StatusCode, String) {
        let res = self
            .router
            .clone()
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }
}

// ---- The public side --------------------------------------------------------------------------

struct Public {
    target: Target,
    store: LocalStore,
}

async fn public() -> Public {
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set to run these tests");
    let admin = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await
        .unwrap();
    // Named as `db::test_database` names its own, so its sweep drops them too.
    let stamp = format!(
        "bl_test_{}_{}",
        chrono::Utc::now().timestamp(),
        Uuid::now_v7().simple()
    );
    let names = [format!("{stamp}_a"), format!("{stamp}_b")];
    for n in &names {
        sqlx::query(&format!("CREATE DATABASE \"{n}\""))
            .execute(&admin)
            .await
            .unwrap();
    }
    admin.close().await;
    let dir = std::env::temp_dir().join(format!("bl-public-{}", Uuid::now_v7().simple()));
    Public {
        target: Target {
            url,
            databases: names,
            state_dir: dir.join("state"),
            read_role: None,
        },
        store: LocalStore::new(dir.join("media")),
    }
}

/// What a refused import must leave exactly as it was.
#[derive(Debug, PartialEq)]
struct Fingerprint {
    live: Option<live::Live>,
    held: Option<(Uuid, i64, String)>,
    checksum: Option<String>,
    rows: Option<i64>,
}

impl Public {
    async fn import(&self, file: &Path) -> Result<import::Imported, Error> {
        let opts = Options {
            warm: true,
            ..Default::default()
        };
        self.import_with(file, &key(), &opts).await
    }

    async fn import_with(
        &self,
        file: &Path,
        key: &SecretKey,
        opts: &Options,
    ) -> Result<import::Imported, Error> {
        import::import(file, &key.public(), &self.target, &self.store, opts).await
    }

    async fn db(&self) -> PgPool {
        let l = live::read(&self.target.state_dir)
            .unwrap()
            .expect("a live database");
        import::connect(&self.target.url_for(&l.live).unwrap())
            .await
            .unwrap()
    }

    async fn projection(&self, site: Uuid) -> tables::Projection {
        let db = self.db().await;
        let mut tx = db.begin().await.unwrap();
        let p = tables::project(&mut tx, site, Side::Public).await.unwrap();
        tx.rollback().await.unwrap();
        db.close().await;
        p
    }

    async fn fingerprint(&self, site: Uuid) -> Fingerprint {
        let live = live::read(&self.target.state_dir).unwrap();
        if live.is_none() {
            return Fingerprint {
                live,
                held: None,
                checksum: None,
                rows: None,
            };
        }
        let db = self.db().await;
        let held = import::state(&db)
            .await
            .unwrap()
            .map(|h| (h.site, h.sequence, h.checksum));
        let rows: i64 = sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM content_item) + (SELECT count(*) FROM content_revision)
                  + (SELECT count(*) FROM search_published) + (SELECT count(*) FROM menu_link)
                  + (SELECT count(*) FROM redirect) + (SELECT count(*) FROM snapshot_row)",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        db.close().await;
        Fingerprint {
            live,
            held,
            checksum: Some(self.projection(site).await.checksum()),
            rows: Some(rows),
        }
    }

    /// A visitor's request to the live database, through the whole router.
    async fn page(&self, path: &str) -> (StatusCode, String) {
        let db = self.db().await;
        let router = crate::routes::router(crate::sites::tests::state(db.clone()));
        let res = router
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        db.close().await;
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    async fn search(&self, site: Uuid, q: &str) -> Vec<String> {
        let db = self.db().await;
        let cq = crate::search::ContentQuery {
            q,
            type_name: None,
            published_only: true,
            limit: 20,
            offset: 0,
        };
        let hits = crate::sites::scope(site, crate::search::content(&db, &cq))
            .await
            .unwrap()
            .0
            .into_iter()
            .map(|h| h.path)
            .collect();
        db.close().await;
        hits
    }

    async fn feeds(&self, site: Uuid) -> (String, String) {
        let db = self.db().await;
        let mut c = db.acquire().await.unwrap();
        let out = (
            super::feeds::sitemap(&mut c, site).await.unwrap(),
            super::feeds::rss(&mut c, site).await.unwrap(),
        );
        drop(c);
        db.close().await;
        out
    }
}

/// The public database holds exactly what the management site publishes, row by row.
async fn assert_same(m: &Manage, p: &Public) {
    let want = m.projection().await.hashes();
    let got = p.projection(m.site).await.hashes();
    let missing: Vec<_> = want.keys().filter(|k| !got.contains_key(*k)).collect();
    let extra: Vec<_> = got.keys().filter(|k| !want.contains_key(*k)).collect();
    let changed: Vec<_> = want
        .iter()
        .filter(|(k, h)| got.get(*k).is_some_and(|g| g != *h))
        .map(|(k, _)| k)
        .collect();
    assert!(
        missing.is_empty() && extra.is_empty() && changed.is_empty(),
        "missing {missing:?}\nextra {extra:?}\nchanged {changed:?}"
    );
    assert_eq!(tables::checksum_of(&want), tables::checksum_of(&got));
}

// ---- What leaves the management side ----------------------------------------------------------

#[tokio::test]
async fn a_snapshot_holds_published_content_and_no_secrets() {
    let m = manage().await;
    let db = &m.db;
    // Everything that must never leave: people, sign-in, tokens, drafts, the audit log,
    // notifications, extension secrets, and the settings only the management side reads.
    let session = crate::auth::dev::loadtest_cookie(db, "http://localhost")
        .await
        .unwrap();
    let agent_token = crate::agents::dev::loadtest_token(db).await.unwrap();
    let scim_token = crate::scim::dev::loadtest_token(db).await.unwrap();
    let person = Uuid::now_v7();
    sqlx::raw_sql(&format!(
        "INSERT INTO principal (id, kind) VALUES ('{person}', 'person');
         INSERT INTO person (id, name, email, status, password_hash, sso_subject, sso_groups,
                             last_sign_in_method, emergency_access, install_admin)
              VALUES ('{person}', 'Harriet Vane', 'harriet.vane@example.org', 'active',
                      '$argon2id$v=19$m=19456,t=2,p=1$SECRETPWHASHSALT$SECRETPWHASHVALUE',
                      'SSO-SECRET-SUBJECT', '{{SSO-SECRET-GROUP}}', 'password', true, true);
         INSERT INTO totp (person_id, secret_enc) VALUES ('{person}', 'TOTP-SECRET-BYTES'::bytea);
         INSERT INTO passkey (id, person_id, credential_id, name, passkey)
              VALUES (gen_random_uuid(), '{person}', 'PASSKEY-CRED'::bytea, 'PASSKEY-SECRET-NAME',
                      '{{\"k\": \"PASSKEY-SECRET-JSON\"}}');
         INSERT INTO recovery_code (id, person_id, code_hash)
              VALUES (gen_random_uuid(), '{person}', 'RECOVERY-SECRET'::bytea);
         INSERT INTO notification (id, principal_id, kind, title, href, action, source_key, site_id)
              VALUES (gen_random_uuid(), '{person}', 'mention', 'NOTIFY-SECRET-TITLE', '/admin',
                      'view', 'x', '{site}');
         INSERT INTO audit_event (id, actor_id, action, target_type, target_id, after, site_id)
              VALUES (gen_random_uuid(), '{person}', 'AUDIT-SECRET-ACTION', 'item', 'x',
                      '{{\"secret\": \"AUDIT-SECRET-AFTER\"}}', '{site}');
         INSERT INTO extension (site_id, name, title, version, api, manifest, package, package_sha256,
                                settings)
              VALUES ('{site}', 'secretext', 'Secret extension', '1.0.0', '1', '{{}}', '\\x00', repeat('0', 64),
                      '{{\"api_key\": \"EXT-SECRET-SETTING\"}}');
         INSERT INTO extension_kv (site_id, extension, key, value)
              VALUES ('{site}', 'secretext', 'token', 'EXT-SECRET-KV');
         INSERT INTO site_setting (key, value, site_id)
              VALUES ('mcp', '{{\"default_policy\": \"MCP-SECRET-SETTING\"}}', '{site}')
         ON CONFLICT (site_id, key) WHERE site_id IS NOT NULL DO UPDATE SET value = excluded.value;",
        site = m.site
    ))
    .execute(db)
    .await
    .unwrap();
    // A draft that was never published, and a live page with a newer draft.
    m.draft(
        "Unpublished draft ZQXJ",
        "/never",
        "<p>NEVER-PUBLISHED-WORDS</p>",
    )
    .await;
    let live = m
        .publish("Ferry times", "/ferry", "<p>The ferry leaves at noon.</p>")
        .await;
    m.edit(&live, "Ferry DRAFT-TITLE-ZQXJ", "<p>NEWER-DRAFT-WORDS</p>")
        .await;
    // Harriet wrote the live page: her byline goes, nothing else of hers. A person who wrote
    // only a draft is not named at all.
    let draft_author = Uuid::now_v7();
    sqlx::raw_sql(&format!(
        "UPDATE content_item SET created_by = '{person}' WHERE id = '{live}';
         INSERT INTO principal (id, kind) VALUES ('{draft_author}', 'person');
         INSERT INTO person (id, name, email, status)
              VALUES ('{draft_author}', 'Draft Only Author', 'draft.only@example.org', 'active');
         UPDATE content_item SET created_by = '{draft_author}' WHERE path = '/never';"
    ))
    .execute(db)
    .await
    .unwrap();
    // The index the management side keeps has the draft's words.
    crate::sites::scope(m.site, crate::search::index::sync(db))
        .await
        .unwrap();
    let hashes: Vec<String> = sqlx::query_scalar(
        "SELECT encode(token_hash, 'hex') FROM auth_session
         UNION ALL SELECT encode(token_hash, 'hex') FROM agent_token
         UNION ALL SELECT encode(token_hash, 'hex') FROM scim_token
         UNION ALL SELECT encode(key, 'hex') FROM form_secret",
    )
    .fetch_all(db)
    .await
    .unwrap();
    assert!(hashes.len() >= 3);
    // Every value of every person row but Harriet's id and name, and every agent's name.
    let person_values: Vec<String> = sqlx::query_scalar(
        "SELECT v FROM person p, jsonb_each_text(to_jsonb(p) - 'id' - 'created_at' - 'updated_at') e(k, v)
          WHERE v IS NOT NULL AND length(v) > 5 AND k NOT IN ('status', 'last_sign_in_method')
            AND NOT (p.id = $1 AND k = 'name')
         UNION SELECT name FROM agent",
    )
    .bind(person)
    .fetch_all(db)
    .await
    .unwrap();
    assert!(person_values.contains(&"harriet.vane@example.org".to_owned()));
    assert!(person_values.contains(&"Draft Only Author".to_owned()));

    let (file, manifest) = m.export(None, &key()).await;
    let opened = Opened::open(&file).unwrap();
    let mm = opened.verify(&key().public()).unwrap();
    assert_eq!(mm, manifest);
    opened.check_parts(&mm).unwrap();
    let mut text = String::new();
    let mut tables_seen = std::collections::BTreeSet::new();
    for part in [format::SITE_PART, format::ITEMS_PART] {
        for r in format::decode_rows(&opened.read(&mm, part).unwrap()).unwrap() {
            tables_seen.insert(r.table);
            text.push_str(&r.key);
            text.push('\t');
            text.push_str(&r.json);
            text.push('\n');
        }
    }
    let raw = String::from_utf8_lossy(&std::fs::read(&file).unwrap()).into_owned();
    // The table list is the allowed one, and none of the forbidden are in it.
    let allowed: std::collections::BTreeSet<&str> = tables::TABLES.iter().map(|t| t.name).collect();
    assert!(tables_seen.is_subset(&allowed), "{tables_seen:?}");
    for forbidden in [
        "person",
        "principal",
        "auth_session",
        "passkey",
        "totp",
        "recovery_code",
        "agent",
        "agent_token",
        "oauth_grant",
        "scim_token",
        "form",
        "form_secret",
        "form_submission",
        "invitation",
        "access_reset",
        "audit_event",
        "agent_call",
        "notification",
        "extension",
        "extension_kv",
        "editor_working_copy",
        "content_suggestion",
        "backup",
        "job",
        // The editors' search index: the latest revision of every item, drafts included.
        "search_doc",
    ] {
        assert!(
            !allowed.contains(forbidden),
            "{forbidden} is in the table list"
        );
        assert!(!tables_seen.contains(forbidden));
    }
    let mut secrets: Vec<String> = [
        "SECRETPWHASHVALUE",
        "harriet.vane@example.org",
        "SSO-SECRET-SUBJECT",
        "SSO-SECRET-GROUP",
        "TOTP-SECRET-BYTES",
        "PASSKEY-SECRET-NAME",
        "PASSKEY-SECRET-JSON",
        "RECOVERY-SECRET",
        "NOTIFY-SECRET-TITLE",
        "AUDIT-SECRET-ACTION",
        "AUDIT-SECRET-AFTER",
        "EXT-SECRET-SETTING",
        "EXT-SECRET-KV",
        "MCP-SECRET-SETTING",
        "NEVER-PUBLISHED-WORDS",
        "Unpublished draft ZQXJ",
        "NEWER-DRAFT-WORDS",
        "DRAFT-TITLE-ZQXJ",
        "SECRET-REVISION-MESSAGE",
        session.split_once('=').map_or(session.as_str(), |(_, v)| v),
        &agent_token,
        &scim_token,
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    secrets.extend(hashes);
    secrets.extend(person_values);
    for s in &secrets {
        assert!(!text.contains(s.as_str()), "{s} is in the snapshot's rows");
        assert!(!raw.contains(s.as_str()), "{s} is in the snapshot's bytes");
    }
    // The byline: exactly id, name and site, for the one credited person.
    let bylines: Vec<Value> = format::decode_rows(&opened.read(&mm, format::SITE_PART).unwrap())
        .unwrap()
        .into_iter()
        .filter(|r| r.table == "public_person")
        .map(|r| serde_json::from_str(&r.json).unwrap())
        .collect();
    assert_eq!(
        bylines,
        [json!({"id": person, "name": "Harriet Vane", "site_id": m.site})]
    );
    // And what is published is there.
    assert!(text.contains("The ferry leaves at noon."));
    assert!(text.contains("\"Ferry times\""));
    assert!(text.contains("Welcome to the harbour town."));
}

#[tokio::test]
async fn keys_are_made_and_read_back() {
    let dir = std::env::temp_dir().join(format!("bl-keys-{}", Uuid::now_v7().simple()));
    let (secret, public, pk) = format::keygen(&dir).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&secret).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let sk = format::read_secret(&secret).unwrap();
    assert_eq!(sk.public(), pk);
    assert_eq!(format::read_public(public.to_str().unwrap()).unwrap(), pk);
    assert_eq!(format::read_public(&pk.to_text()).unwrap(), pk);
    assert!(format::keygen(&dir).is_err(), "never overwrites a key");
}

// ---- The publish log --------------------------------------------------------------------------

#[tokio::test]
async fn every_way_content_goes_public_or_comes_off_bumps_the_sequence() {
    let m = manage().await;
    let db = &m.db;

    /// Runs one change and checks what it logged: `Some((kind, action))`, or nothing.
    macro_rules! expect {
        ($what:expr, $want:expr, $change:expr) => {{
            let before = m.seq().await;
            $change;
            let log = m.log_since(before).await;
            let want: Option<(&str, &str)> = $want;
            match want {
                Some((kind, action)) => {
                    assert!(m.seq().await > before, "{}: no bump", $what);
                    assert!(
                        log.iter().any(|(k, _, a)| k == kind && a == action),
                        "{}: {log:?}",
                        $what
                    );
                }
                None => assert_eq!(m.seq().await, before, "{}: {log:?}", $what),
            }
        }};
    }

    let id: String;
    expect!("a new draft", None, {
        id = m.draft("About", "/about", "<p>About us.</p>").await;
    });
    expect!(
        "publish",
        Some(("item", "publish")),
        m.act(&id, "publish").await
    );
    expect!(
        "a draft over a live page",
        None,
        m.edit(&id, "About the town", "<p>New words.</p>").await
    );
    expect!(
        "publishing that draft",
        Some(("item", "publish")),
        m.act(&id, "publish").await
    );
    expect!(
        "an address change",
        Some(("item", "change")),
        m.ok(
            "PUT",
            &format!("/api/v1/content/{id}/path"),
            Some(json!({"path": "/about-us"}))
        )
        .await
    );
    expect!(
        "the search title (page settings)",
        Some(("item", "change")),
        m.ok(
            "PATCH",
            &format!("/api/v1/content/{id}/settings"),
            Some(json!({"search_title": "About Port Alder"}))
        )
        .await
    );
    expect!(
        "unpublish",
        Some(("item", "unpublish")),
        m.act(&id, "unpublish").await
    );
    m.act(&id, "publish").await;
    expect!(
        "archive",
        Some(("item", "unpublish")),
        m.act(&id, "archive").await
    );

    // Scheduled publishing, by the scheduler.
    let sched = m.draft("Later", "/later", "<p>Soon.</p>").await;
    expect!(
        "scheduling",
        None,
        m.ok(
            "POST",
            &format!("/api/v1/content/{sched}/transitions"),
            Some(json!({"action": "schedule",
                        "publish_at": (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339()}))
        )
        .await
    );
    sqlx::query("UPDATE content_item SET publish_at = now() - interval '1 second' WHERE id = $1")
        .bind(Uuid::parse_str(&sched).unwrap())
        .execute(db)
        .await
        .unwrap();
    expect!(
        "the scheduler",
        Some(("item", "publish")),
        crate::content::items::run_due(db).await.unwrap()
    );
    // "Unpublish on", by its job.
    sqlx::query("UPDATE content_item SET unpublish_at = now() - interval '1 second' WHERE id = $1")
        .bind(Uuid::parse_str(&sched).unwrap())
        .execute(db)
        .await
        .unwrap();
    expect!(
        "unpublish on",
        Some(("item", "unpublish")),
        assert!(
            crate::content::page::unpublish_due(db, Uuid::parse_str(&sched).unwrap())
                .await
                .unwrap()
        )
    );

    // A workflow move named by its state, not an action.
    let wf = m.draft("Moved", "/moved", "<p>By state.</p>").await;
    let published_state: Uuid = sqlx::query_scalar(
        "SELECT s.id FROM workflow_state s JOIN content_type ct ON ct.workflow_id = s.workflow_id
          WHERE ct.site_id = $1 AND ct.machine_name = 'page' AND s.shape = 'published'
          ORDER BY s.position LIMIT 1",
    )
    .bind(m.site)
    .fetch_one(db)
    .await
    .unwrap();
    expect!(
        "a workflow move",
        Some(("item", "publish")),
        m.ok(
            "POST",
            &format!("/api/v1/content/{wf}/transitions"),
            Some(json!({"to": published_state}))
        )
        .await
    );

    // The trash and deleting for good.
    let gone = m.publish("Gone", "/gone", "<p>Bye.</p>").await;
    expect!(
        "the trash",
        Some(("item", "unpublish")),
        m.ok("POST", &format!("/api/v1/content/{gone}/trash"), None)
            .await
    );
    expect!(
        "deleting for good",
        Some(("item", "delete")),
        m.api("DELETE", &format!("/api/v1/content/{gone}"), None)
            .await
    );

    // Translations.
    expect!(
        "a language",
        Some(("site_language", "change")),
        m.ok(
            "POST",
            "/api/v1/languages",
            Some(json!({"code": "es", "live": true}))
        )
        .await
    );
    let t = m.publish("Harbour", "/harbour", "<p>Boats.</p>").await;
    let base = format!("/api/v1/content/{t}/translations/es");
    expect!(
        "a translation draft",
        None,
        m.ok(
            "PUT",
            &base,
            Some(json!({"values": {"title": "Puerto"}, "sections": {}}))
        )
        .await
    );
    expect!(
        "publishing a translation",
        Some(("translation", "publish")),
        m.ok(
            "POST",
            &format!("{base}/transitions"),
            Some(json!({"action": "publish"}))
        )
        .await
    );
    expect!(
        "unpublishing a translation",
        Some(("translation", "unpublish")),
        m.ok(
            "POST",
            &format!("{base}/transitions"),
            Some(json!({"action": "unpublish"}))
        )
        .await
    );

    // Menus, taxonomy, redirects.
    let link = m.ok(
        "POST",
        "/api/v1/menus/main/links",
        Some(json!({"label": "Harbour", "item_id": t})),
    );
    let link_id: String;
    expect!("a menu link", Some(("menu_link", "change")), {
        link_id = link.await["id"].as_str().unwrap().to_owned();
    });
    expect!(
        "removing a menu link",
        Some(("menu_link", "delete")),
        m.api("DELETE", &format!("/api/v1/menu-links/{link_id}"), None)
            .await
    );
    expect!(
        "a vocabulary",
        Some(("vocabulary", "change")),
        m.ok(
            "POST",
            "/api/v1/vocabularies",
            Some(json!({"label": "Topics"}))
        )
        .await
    );
    expect!(
        "a term",
        Some(("term", "change")),
        m.ok(
            "POST",
            "/api/v1/vocabularies/topics/terms",
            Some(json!({"name": "Boats"}))
        )
        .await
    );
    let r = m.ok(
        "POST",
        "/api/v1/redirects",
        Some(json!({"from_path": "/old-harbour", "to_path": "/harbour"})),
    );
    let redirect: String;
    expect!("a redirect", Some(("redirect", "change")), {
        redirect = r.await["id"].as_str().unwrap().to_owned();
    });
    expect!(
        "a redirect's hit",
        None,
        sqlx::query("UPDATE redirect SET hits = hits + 1, last_hit_at = now()")
            .execute(db)
            .await
            .unwrap()
    );
    expect!(
        "removing a redirect",
        Some(("redirect", "delete")),
        m.api("DELETE", &format!("/api/v1/redirects/{redirect}"), None)
            .await
    );

    // Settings public pages read, and one they do not.
    use crate::admin::settings::store;
    expect!(
        "site basics",
        Some(("site_setting", "change")),
        crate::sites::scope(m.site, async {
            let mut b: store::Basics = store::get(db).await;
            b.language = "en-GB".into();
            store::put(db, &b, m.editor).await.unwrap()
        })
        .await
    );
    expect!(
        "MCP settings",
        None,
        crate::sites::scope(m.site, async {
            let mut s: store::Mcp = store::get(db).await;
            s.rate_limit = 7;
            store::put(db, &s, m.editor).await.unwrap()
        })
        .await
    );

    // Everything else a public page reads.
    let pic = m.picture(b"not really a png").await;
    for (what, kind, sql) in [
        ("the site's name", "site", "UPDATE site SET name = 'Port Alder Town' WHERE id = $1"),
        ("the alert bar", "site_alert",
         "INSERT INTO site_alert (site_id, message, severity) VALUES ($1, 'Storm warning', 'urgent')"),
        ("the stylesheet", "site_stylesheet",
         "INSERT INTO site_stylesheet (site_id, hash, css) VALUES ($1, repeat('a', 32), 'body{}')"),
        ("the page frame", "page_frame", "UPDATE page_frame SET label = 'Main frame' WHERE site_id = $1"),
        ("a frame block", "frame_block",
         "UPDATE frame_block SET weight = 3 WHERE frame_id IN (SELECT id FROM page_frame WHERE site_id = $1)"),
        ("a listing", "listing",
         "INSERT INTO listing (id, site_id, machine_name, label) VALUES (gen_random_uuid(), $1, 'news', 'News')"),
        ("a content type", "content_type",
         "UPDATE content_type SET label = 'Basic page' WHERE site_id = $1 AND machine_name = 'page'"),
        ("a section type", "section_type",
         "UPDATE section_type SET label = label || '.' WHERE machine_name = 'text' AND $1::uuid IS NOT NULL"),
        ("an image size", "media_image_size",
         "INSERT INTO media_image_size (name, width) SELECT 'wide', 2400 WHERE $1::uuid IS NOT NULL"),
        ("a synonym", "search_synonym",
         "INSERT INTO search_synonym (id, term, also, site_id) VALUES (gen_random_uuid(), 'port', 'harbour', $1)"),
        ("a pinned result", "search_pin",
         "INSERT INTO search_pin (id, term, item_id)
          SELECT gen_random_uuid(), 'boats', id FROM content_item WHERE site_id = $1 AND path = '/harbour'"),
        ("a domain", "site_domain",
         "INSERT INTO site_domain (host, site_id) VALUES ('www.portalder.gov', $1)"),
    ] {
        expect!(
            what,
            Some((kind, "change")),
            sqlx::query(sql).bind(m.site).execute(db).await.unwrap()
        );
    }
    expect!(
        "a picture's alt text",
        Some(("media", "change")),
        sqlx::query("UPDATE media SET alt_text = 'Boats in the harbour' WHERE id = $1")
            .bind(pic)
            .execute(db)
            .await
            .unwrap()
    );
    expect!(
        "a picture's usage count",
        None,
        sqlx::query("UPDATE media SET usage_count = usage_count + 1 WHERE id = $1")
            .bind(pic)
            .execute(db)
            .await
            .unwrap()
    );
    // An export takes a number of its own.
    expect!(
        "an export",
        Some(("snapshot", "snapshot")),
        m.export(None, &key()).await
    );
}

// ---- Full snapshots: refused, with the live data untouched --------------------------------------

#[tokio::test]
async fn full_snapshots_are_refused_when_forged_tampered_or_old() {
    let m = manage().await;
    m.publish("Ferry times", "/ferry", "<p>The ferry leaves at noon.</p>")
        .await;
    let p = public().await;
    let (f1, m1) = m.export(None, &key()).await;
    m.publish("Tides", "/tides", "<p>High water at six.</p>")
        .await;
    let (f2, m2) = m.export(None, &key()).await;
    assert!(m2.sequence > m1.sequence);
    let i = p.import(&f2).await.unwrap();
    assert_eq!((i.kind, i.sequence), (Kind::Full, m2.sequence));
    assert_same(&m, &p).await;
    let before = p.fingerprint(m.site).await;
    assert!(before.live.is_some());

    // A bad signature: one character of it changed.
    let bad_sig = m.dir.join("bad-sig.bls");
    let mut bytes = std::fs::read(&f2).unwrap();
    let sig_at = {
        let first = bytes.iter().position(|b| *b == b'\n').unwrap() + 1;
        let second = first + bytes[first..].iter().position(|b| *b == b'\n').unwrap() + 1;
        let len: usize = std::str::from_utf8(&bytes[first..second - 1])
            .unwrap()
            .parse()
            .unwrap();
        second + len + 1 + 3
    };
    bytes[sig_at] = if bytes[sig_at] == b'A' { b'B' } else { b'A' };
    std::fs::write(&bad_sig, &bytes).unwrap();
    // The manifest changed under its signature (a newer sequence claimed).
    let forged = m.dir.join("forged.bls");
    let text = std::fs::read(&f2).unwrap();
    let needle = format!("\"sequence\":{}", m2.sequence);
    let at = text
        .windows(needle.len())
        .position(|w| w == needle.as_bytes())
        .unwrap();
    let mut forged_bytes = text.clone();
    let last = at + needle.len() - 1;
    forged_bytes[last] = if forged_bytes[last] == b'9' {
        b'8'
    } else {
        b'9'
    };
    std::fs::write(&forged, &forged_bytes).unwrap();
    // A tampered part: the last byte of the body.
    let tampered = m.dir.join("tampered.bls");
    let mut t = std::fs::read(&f2).unwrap();
    let n = t.len() - 1;
    t[n] ^= 0x01;
    std::fs::write(&tampered, &t).unwrap();
    // Signed by a key this box does not trust.
    let (wrong, _) = m.export(None, &other_key()).await;

    for (what, file, k) in [
        ("bad signature", &bad_sig, key()),
        ("forged manifest", &forged, key()),
        ("wrong key", &wrong, key()),
        ("tampered part", &tampered, key()),
        ("replayed", &f2, key()),
        ("older", &f1, key()),
    ] {
        let e = p
            .import_with(file, &k, &Options::default())
            .await
            .expect_err(what);
        match what {
            "bad signature" | "forged manifest" | "wrong key" => {
                assert!(matches!(e, Error::Signature(_)), "{what}: {e}")
            }
            "tampered part" => assert!(matches!(e, Error::Tampered(_)), "{what}: {e}"),
            _ => assert!(matches!(e, Error::Replay { .. }), "{what}: {e}"),
        }
        assert_eq!(
            p.fingerprint(m.site).await,
            before,
            "{what} changed the live site"
        );
    }
    // The wrong key names both keys.
    let e = p.import(&wrong).await.unwrap_err().to_string();
    assert!(
        e.contains(&key().public().id()) && e.contains(&other_key().public().id()),
        "{e}"
    );
}

// ---- Deltas ---------------------------------------------------------------------------------

#[tokio::test]
async fn deltas_are_refused_out_of_order_on_an_empty_site_replayed_or_tampered() {
    let m = manage().await;
    let p = public().await;
    let (full, _) = m.export(None, &key()).await;
    let base = m.seq().await;
    m.publish("Tides", "/tides", "<p>High water at six.</p>")
        .await;
    let (d1, md1) = m.export(Some(base), &key()).await;
    m.publish("Ferry", "/ferry", "<p>Noon.</p>").await;
    let (d2, md2) = m.export(Some(md1.sequence), &key()).await;
    assert_eq!(md1.kind, Kind::Delta);
    assert_eq!(md2.base, Some(md1.sequence));

    // On a site with nothing yet.
    let e = p.import(&d1).await.unwrap_err();
    assert!(matches!(e, Error::NeedsFull(_)), "{e}");
    assert!(e.to_string().contains("needs a full snapshot"));
    assert!(live::read(&p.target.state_dir).unwrap().is_none());

    p.import(&full).await.unwrap();
    let before = p.fingerprint(m.site).await;
    // The second before the first.
    let e = p.import(&d2).await.unwrap_err();
    assert!(matches!(e, Error::NeedsFull(_)), "{e}");
    assert_eq!(p.fingerprint(m.site).await, before);
    // Tampered.
    let tampered = m.dir.join("d1-tampered.bls");
    let mut t = std::fs::read(&d1).unwrap();
    let n = t.len() - 2;
    t[n] ^= 0x40;
    std::fs::write(&tampered, &t).unwrap();
    let e = p.import(&tampered).await.unwrap_err();
    assert!(matches!(e, Error::Tampered(_)), "{e}");
    assert_eq!(p.fingerprint(m.site).await, before);

    // In order, they go in.
    p.import(&d1).await.unwrap();
    let after_d1 = p.fingerprint(m.site).await;
    // Replayed.
    let e = p.import(&d1).await.unwrap_err();
    assert!(matches!(e, Error::Replay { .. }), "{e}");
    assert_eq!(p.fingerprint(m.site).await, after_d1);
    let i = p.import(&d2).await.unwrap();
    assert_eq!((i.kind, i.sequence), (Kind::Delta, md2.sequence));
    assert_same(&m, &p).await;
    // A delta is applied in place: the same database stays live.
    assert_eq!(
        live::read(&p.target.state_dir).unwrap().unwrap().live,
        before.live.unwrap().live
    );
}

#[tokio::test]
async fn a_listing_shows_its_authors_by_name_on_the_public_side() {
    let m = manage().await;
    let p = public().await;
    let harriet = Uuid::now_v7();
    sqlx::raw_sql(&format!(
        "INSERT INTO principal (id, kind) VALUES ('{harriet}', 'person');
         INSERT INTO person (id, name, email, status)
              VALUES ('{harriet}', 'Harriet Vane', 'harriet.vane@example.org', 'active');
         INSERT INTO listing (id, site_id, machine_name, label, content_type, fields)
              VALUES (gen_random_uuid(), '{}', 'latest', 'Latest', 'page', '[\"title\", \"author\"]');",
        m.site
    ))
    .execute(&m.db)
    .await
    .unwrap();
    let story = m.publish("Ferry times", "/ferry", "<p>Noon.</p>").await;
    sqlx::query("UPDATE content_item SET created_by = $1 WHERE id = $2")
        .bind(harriet)
        .bind(Uuid::parse_str(&story).unwrap())
        .execute(&m.db)
        .await
        .unwrap();
    let news = m.draft("News", "/news", "<p>The latest.</p>").await;
    m.ok(
        "PUT",
        &format!("/api/v1/content/{news}/draft"),
        Some(json!({"values": {"title": "News"},
                    "sections": [{"type": "listing", "values": {"listing": "latest"}}]})),
    )
    .await;
    m.act(&news, "publish").await;
    p.import(&m.export(None, &key()).await.0).await.unwrap();
    assert_same(&m, &p).await;
    let (s, body) = p.page("/news").await;
    assert_eq!(s, StatusCode::OK);
    assert!(body.contains("Harriet Vane"), "{body}");
    assert!(!body.contains("harriet.vane@example.org"));
    // The public database holds her name and nothing else about her.
    let db = p.db().await;
    let people: i64 = sqlx::query_scalar("SELECT count(*) FROM person")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(people, 0);
    let names: Vec<String> = sqlx::query_scalar("SELECT name FROM public_person")
        .fetch_all(&db)
        .await
        .unwrap();
    assert_eq!(names, ["Harriet Vane"]);
    db.close().await;
}

#[tokio::test]
async fn a_removal_leaves_pages_search_and_the_feeds() {
    let m = manage().await;
    let p = public().await;
    let keep = m
        .publish("Ferry times", "/ferry", "<p>Boats leave at noon.</p>")
        .await;
    let drop_ = m
        .publish(
            "Quillwort meadow walk",
            "/meadow",
            "<p>Zygomorphic flowers.</p>",
        )
        .await;
    let trash = m
        .publish("Tidepool guide", "/tidepools", "<p>Anemones.</p>")
        .await;
    let delete = m
        .publish("Lighthouse tours", "/lighthouse", "<p>Lamp room.</p>")
        .await;
    // A newer draft of a live page: its words are in the editors' index, and stay there.
    m.edit(&keep, "Ferry zebrafinch notice", "<p>Xylophone desk.</p>")
        .await;
    crate::sites::scope(m.site, crate::search::index::sync(&m.db))
        .await
        .unwrap();
    p.import(&m.export(None, &key()).await.0).await.unwrap();
    let base = m.seq().await;
    for path in ["/meadow", "/tidepools", "/lighthouse", "/ferry"] {
        assert_eq!(p.page(path).await.0, StatusCode::OK, "{path}");
    }
    assert_eq!(p.search(m.site, "quillwort").await, ["/meadow"]);
    // A typo is corrected on the public side too: its title words are ones visitors may be
    // offered.
    assert_eq!(p.search(m.site, "quillwurt").await, ["/meadow"]);
    // The published page is found by its published words, and by nothing of the draft.
    assert_eq!(p.search(m.site, "boats").await, ["/ferry"]);
    for q in ["zebrafinch", "zebrafinsh", "xylophone"] {
        assert!(p.search(m.site, q).await.is_empty(), "{q}");
    }
    let (map, rss) = p.feeds(m.site).await;
    assert!(map.contains("https://portalder.gov/meadow</loc>") && rss.contains("Quillwort"));

    m.act(&drop_, "unpublish").await;
    m.ok("POST", &format!("/api/v1/content/{trash}/trash"), None)
        .await;
    m.ok("POST", &format!("/api/v1/content/{delete}/trash"), None)
        .await;
    let (s, _) = m
        .api("DELETE", &format!("/api/v1/content/{delete}"), None)
        .await;
    assert!(s.is_success());
    let (d, md) = m.export(Some(base), &key()).await;
    let opened = Opened::open(&d).unwrap();
    let removals = format::decode_ids(&opened.read(&md, format::REMOVALS_PART).unwrap()).unwrap();
    assert_eq!(removals.len(), 3);
    let i = p.import(&d).await.unwrap();
    assert_eq!(i.removed, 3);
    assert_same(&m, &p).await;

    for path in ["/meadow", "/tidepools", "/lighthouse"] {
        let (s, body) = p.page(path).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{path}: {body}");
    }
    assert_eq!(p.page("/ferry").await.0, StatusCode::OK);
    for q in ["quillwort", "anemones", "lighthouse"] {
        assert!(p.search(m.site, q).await.is_empty(), "{q}");
    }
    assert_eq!(p.search(m.site, "ferry").await, ["/ferry"]);
    let (map, rss) = p.feeds(m.site).await;
    for gone in ["/meadow", "/tidepools", "/lighthouse"] {
        assert!(
            !map.contains(gone) && !rss.contains(gone),
            "{gone}\n{map}\n{rss}"
        );
    }
    assert!(map.contains("https://portalder.gov/ferry</loc>"));
    assert!(rss.contains("Ferry times"));
    let _ = keep;
}

#[tokio::test]
async fn a_failure_halfway_through_a_delta_changes_nothing() {
    let m = manage().await;
    let p = public().await;
    let a = m.publish("Ferry times", "/ferry", "<p>Noon.</p>").await;
    p.import(&m.export(None, &key()).await.0).await.unwrap();
    let base = m.seq().await;
    m.edit(&a, "Ferry times (winter)", "<p>One o'clock.</p>")
        .await;
    m.act(&a, "publish").await;
    m.publish("Tides", "/tides", "<p>Six.</p>").await;
    m.ok(
        "POST",
        "/api/v1/redirects",
        Some(json!({"from_path": "/boats", "to_path": "/ferry"})),
    )
    .await;
    let (d, _) = m.export(Some(base), &key()).await;
    let before = p.fingerprint(m.site).await;
    for at in ["items", "checksum"] {
        let e = p
            .import_with(
                &d,
                &key(),
                &Options {
                    warm: true,
                    fail_at: Some(at),
                },
            )
            .await
            .unwrap_err();
        assert!(
            matches!(e, Error::Injected(_) | Error::Checksum { .. }),
            "{at}: {e}"
        );
        assert_eq!(p.fingerprint(m.site).await, before, "{at}");
    }
    assert_eq!(p.page("/tides").await.0, StatusCode::NOT_FOUND);
    // The same delta, whole, goes in.
    p.import(&d).await.unwrap();
    assert_same(&m, &p).await;
    assert_eq!(p.page("/tides").await.0, StatusCode::OK);
}

#[tokio::test]
async fn drift_is_found_and_a_delta_onto_drift_is_refused() {
    let m = manage().await;
    let p = public().await;
    let a = m.publish("Ferry times", "/ferry", "<p>Noon.</p>").await;
    p.import(&m.export(None, &key()).await.0).await.unwrap();
    let db = p.db().await;
    let d = import::verify(&db).await.unwrap();
    assert!(d.is_clean(), "{d:?}");

    // Someone writes to the public database behind the import's back.
    sqlx::query("UPDATE content_item SET search_title = 'Hacked' WHERE id = $1")
        .bind(Uuid::parse_str(&a).unwrap())
        .execute(&db)
        .await
        .unwrap();
    sqlx::query("DELETE FROM menu WHERE machine_name = 'footer'")
        .execute(&db)
        .await
        .unwrap();
    let d = import::verify(&db).await.unwrap();
    assert!(!d.is_clean());
    assert_ne!(d.actual, d.expected);
    assert!(d.changed.contains(&format!("content_item {a}")), "{d:?}");
    assert!(d.missing.iter().any(|r| r.starts_with("menu ")), "{d:?}");

    // A delta that does not touch the drifted rows is refused: its checksum is the whole site's.
    let base = m.seq().await;
    m.publish("Tides", "/tides", "<p>Six.</p>").await;
    let (delta, _) = m.export(Some(base), &key()).await;
    let before = p.fingerprint(m.site).await;
    let e = p.import(&delta).await.unwrap_err();
    assert!(matches!(e, Error::Checksum { .. }), "{e}");
    assert_eq!(p.fingerprint(m.site).await, before);
    db.close().await;

    // A full snapshot repairs it.
    p.import(&m.export(None, &key()).await.0).await.unwrap();
    let db = p.db().await;
    assert!(import::verify(&db).await.unwrap().is_clean());
    db.close().await;
    assert_same(&m, &p).await;
}

/// The header is drawn on the public side as on the management side: unchanged for a stylesheet
/// from before the menu button, in stored pages and drawn ones, and with one for a stylesheet
/// that has a rule for it, in a delta too.
#[tokio::test]
async fn the_header_follows_the_stylesheet_on_the_public_side() {
    use crate::theme::phone_menu_tests::{
        NEWER, OLDER, before, header_of, put_stylesheet, seed_header, with_button,
    };
    let m = manage().await;
    let p = public().await;
    let name = seed_header(&m.db, m.site).await;
    m.publish("About", "/about", "<p>A harbour town.</p>").await;
    // As an earlier build kept it, then the upgrade.
    put_stylesheet(&m.db, m.site, OLDER, false).await;
    crate::db::migrate(&m.db).await.unwrap();
    let mut since = None;
    for (sheet, want) in [
        (OLDER, before(&name)),
        (NEWER, with_button(&name)),
        (OLDER, before(&name)),
    ] {
        put_stylesheet(&m.db, m.site, sheet, true).await;
        let (file, manifest) = m.export(since, &key()).await;
        since = Some(manifest.sequence);
        p.import(&file).await.unwrap();
        assert_same(&m, &p).await;
        for path in ["/about", "/nothing-here"] {
            let (_, html) = p.page(path).await;
            assert_eq!(header_of(&html), want, "{path}");
        }
        let db = p.db().await;
        let stored: String =
            sqlx::query_scalar("SELECT html FROM rendered_page WHERE path = '/about'")
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(header_of(&stored), want, "the page the import kept");
        db.close().await;
    }
}

/// Nothing draws a public box's stored pages again at midnight, so an alert there names its
/// day from the start.
#[tokio::test]
async fn an_alert_names_its_day_on_the_public_side() {
    let m = manage().await;
    let p = public().await;
    let start = chrono::Utc::now() - chrono::Duration::seconds(5);
    m.ok(
        "PUT",
        "/api/v1/alert",
        Some(json!({"message": "Harbour Street is closed.", "starts_at": start})),
    )
    .await;
    let (_, html) = m.page("/").await;
    let time = |html: &str| {
        let (_, r) = html.split_once("<span class=\"alert-time\">").expect(html);
        r.split("</span>").next().unwrap().to_owned()
    };
    // (Unless midnight came between the two.)
    if start.date_naive() == chrono::Utc::now().date_naive() {
        assert!(!time(&html).contains(','), "{}", time(&html));
    }
    let (file, _) = m.export(None, &key()).await;
    p.import(&file).await.unwrap();
    let db = p.db().await;
    let stored: String = sqlx::query_scalar("SELECT html FROM rendered_page WHERE path = '/'")
        .fetch_one(&db)
        .await
        .unwrap();
    db.close().await;
    let named = format!("Posted {}, ", start.format("%B\u{a0}%-d"));
    assert!(time(&stored).starts_with(&named), "{}", time(&stored));
}

#[tokio::test]
async fn full_delta_delta_full_ends_where_the_management_site_is() {
    let m = manage().await;
    let p = public().await;
    let db = &m.db;
    // A site with a bit of everything.
    let pic = m.picture(b"\x89PNG harbour picture bytes").await;
    let a = m
        .publish("About Port Alder", "/about", "<p>A harbour town.</p>")
        .await;
    let b = m.publish("Ferry times", "/ferry", "<p>Noon.</p>").await;
    let c = m.publish("Tides", "/tides", "<p>Six.</p>").await;
    m.ok(
        "PATCH",
        &format!("/api/v1/content/{a}/settings"),
        Some(json!({"share_image": pic})),
    )
    .await;
    m.ok(
        "POST",
        "/api/v1/menus/main/links",
        Some(json!({"label": "About", "item_id": a})),
    )
    .await;
    m.ok(
        "POST",
        "/api/v1/menus/main/links",
        Some(json!({"label": "Tides", "item_id": c})),
    )
    .await;
    m.ok(
        "POST",
        "/api/v1/vocabularies",
        Some(json!({"label": "Topics"})),
    )
    .await;
    m.ok(
        "POST",
        "/api/v1/vocabularies/topics/terms",
        Some(json!({"name": "Boats"})),
    )
    .await;
    m.ok(
        "POST",
        "/api/v1/redirects",
        Some(json!({"from_path": "/boats", "to_path": "/ferry"})),
    )
    .await;
    m.ok(
        "POST",
        "/api/v1/languages",
        Some(json!({"code": "es", "live": true})),
    )
    .await;
    let tr = format!("/api/v1/content/{a}/translations/es");
    m.ok(
        "PUT",
        &tr,
        Some(json!({"values": {"title": "Sobre Port Alder"}, "sections": {}})),
    )
    .await;
    m.ok(
        "POST",
        &format!("{tr}/transitions"),
        Some(json!({"action": "publish"})),
    )
    .await;
    // A draft that stays a draft, and a live page's newer draft.
    m.draft("Not yet", "/not-yet", "<p>Draft.</p>").await;
    m.edit(&b, "Ferry times DRAFT", "<p>Draft words.</p>").await;

    let (full, mf) = m.export(None, &key()).await;
    let i = p.import(&full).await.unwrap();
    assert_eq!(i.kind, Kind::Full);
    assert!(i.pages >= 4, "pages drawn: {}", i.pages);
    assert_same(&m, &p).await;
    let first_db = live::read(&p.target.state_dir).unwrap().unwrap().live;
    let pic_key: String = {
        let (sha, ext): (String, String) =
            sqlx::query_as("SELECT sha256, ext FROM media WHERE id = $1")
                .bind(pic)
                .fetch_one(db)
                .await
                .unwrap();
        crate::media::keys::original(&sha, &ext)
    };
    assert!(p.store.exists(&pic_key).await.unwrap());
    assert_eq!(p.page("/about").await.0, StatusCode::OK);
    assert!(p.page("/es/about").await.1.contains("Sobre Port Alder"));
    assert_eq!(p.page("/not-yet").await.0, StatusCode::NOT_FOUND);
    assert!(!p.page("/ferry").await.1.contains("DRAFT"));

    // Delta 1: edits, removals, new pages, menus, terms, settings.
    m.act(&b, "publish").await; // the draft goes live
    m.act(&c, "unpublish").await;
    let d = m.publish("Docks", "/docks", "<p>Pier two.</p>").await;
    m.ok(
        "POST",
        "/api/v1/menus/main/links",
        Some(json!({"label": "Docks", "item_id": d})),
    )
    .await;
    m.ok(
        "POST",
        "/api/v1/vocabularies/topics/terms",
        Some(json!({"name": "Weather"})),
    )
    .await;
    crate::sites::scope(m.site, async {
        use crate::admin::settings::store;
        let mut s: store::Cache = store::get(db).await;
        s.ttl_secs = 60;
        store::put(db, &s, m.editor).await.unwrap();
    })
    .await;
    let (d1, md1) = m.export(Some(mf.sequence), &key()).await;
    p.import(&d1).await.unwrap();
    assert_same(&m, &p).await;
    assert!(p.page("/ferry").await.1.contains("DRAFT"));
    assert_eq!(p.page("/tides").await.0, StatusCode::NOT_FOUND);
    assert_eq!(p.page("/docks").await.0, StatusCode::OK);

    // Delta 2: an address change, a translation off, the picture no longer used.
    m.ok(
        "PUT",
        &format!("/api/v1/content/{d}/path"),
        Some(json!({"path": "/harbour/docks"})),
    )
    .await;
    m.ok(
        "POST",
        &format!("{tr}/transitions"),
        Some(json!({"action": "unpublish"})),
    )
    .await;
    m.ok(
        "PATCH",
        &format!("/api/v1/content/{a}/settings"),
        Some(json!({"share_image": null})),
    )
    .await;
    let (d2, md2) = m.export(Some(md1.sequence), &key()).await;
    p.import(&d2).await.unwrap();
    assert_same(&m, &p).await;
    assert_eq!(p.page("/harbour/docks").await.0, StatusCode::OK);
    assert_ne!(p.page("/docks").await.0, StatusCode::OK);
    // The picture is gone from the public store; the management side still has it.
    assert!(!p.store.exists(&pic_key).await.unwrap());
    assert!(m.store.exists(&pic_key).await.unwrap());

    // A full one again: into the other database, which goes live.
    m.publish("Weather", "/weather", "<p>Fog.</p>").await;
    let (full2, mf2) = m.export(None, &key()).await;
    assert!(mf2.sequence > md2.sequence);
    p.import(&full2).await.unwrap();
    assert_same(&m, &p).await;
    let l = live::read(&p.target.state_dir).unwrap().unwrap();
    assert_ne!(l.live, first_db);
    assert_eq!(l.previous.as_deref(), Some(first_db.as_str()));
    assert_eq!(l.sequence, mf2.sequence);
    let db2 = p.db().await;
    assert!(import::verify(&db2).await.unwrap().is_clean());
    db2.close().await;

    // Rollback: the previous database, as delta 2 left it.
    let back = import::rollback(&p.target).await.unwrap();
    assert_eq!(back.live, first_db);
    assert_eq!(back.sequence, md2.sequence);
    assert_eq!(p.page("/weather").await.0, StatusCode::NOT_FOUND);
    // The serving process follows live.json.
    let url = live::serving_url("postgres://reader@db/whatever", &p.target.state_dir).unwrap();
    assert_eq!(url, format!("postgres://reader@db/{first_db}"));
}

// ---- Red-team fixes: the standby in use, media files, the serving role -------------------------

/// RT-PUB-1, RT-PUB-2, RT-PUB-3, RT-PUB-13: a full import never empties a database still being
/// read; files only a replaced snapshot used leave the store; a refused import takes its files
/// back out; and the serving role must pass the audit before a database goes live.
#[tokio::test]
async fn full_imports_respect_readers_files_and_the_serving_role() {
    let m = manage().await;
    let mut p = public().await;
    p.target.read_role = Some("baseline_public".into());
    let pic = m.picture(b"\x89PNG first picture").await;
    let a = m.publish("About", "/about", "<p>Hello.</p>").await;
    m.ok(
        "PATCH",
        &format!("/api/v1/content/{a}/settings"),
        Some(json!({"share_image": pic})),
    )
    .await;
    let pic_key: String = {
        let (sha, ext): (String, String) =
            sqlx::query_as("SELECT sha256, ext FROM media WHERE id = $1")
                .bind(pic)
                .fetch_one(&m.db)
                .await
                .unwrap();
        crate::media::keys::original(&sha, &ext)
    };
    let (f1, m1) = m.export(None, &key()).await;
    // The name it was uploaded under stays behind (RT-PUB-12).
    let site_part = Opened::open(&f1)
        .unwrap()
        .read(&m1, format::SITE_PART)
        .unwrap();
    let rows = format::decode_rows(&site_part).unwrap();
    let media_row = rows.iter().find(|r| r.table == "media").unwrap();
    assert!(
        !media_row.json.contains("harbour.png"),
        "{}",
        media_row.json
    );
    assert!(media_row.json.contains(&format!("\"{pic}.png\"")));

    // The role file has not been run: the import refuses to make the database live.
    let e = p.import(&f1).await.unwrap_err();
    assert!(e.to_string().contains("can do more than read"), "{e}");
    assert!(live::read(&p.target.state_dir).unwrap().is_none());
    // And the files it put in the store are taken out again.
    assert!(!p.store.exists(&pic_key).await.unwrap());

    let admin = import::connect(&p.target.url).await.unwrap();
    let me: String = sqlx::query_scalar("SELECT current_user::text")
        .fetch_one(&admin)
        .await
        .unwrap();
    admin.close().await;
    for name in &p.target.databases {
        let db = import::connect(&p.target.url_for(name).unwrap())
            .await
            .unwrap();
        super::roles::run_role_script(&db, name, &me).await;
        db.close().await;
    }
    let first = p.import(&f1).await.unwrap().database;
    assert!(p.store.exists(&pic_key).await.unwrap());

    // The picture is no longer used.
    m.ok(
        "PATCH",
        &format!("/api/v1/content/{a}/settings"),
        Some(json!({"share_image": null})),
    )
    .await;
    let (f2, _) = m.export(None, &key()).await;
    // A reader still on the standby (a server not yet moved): refused, nothing changed.
    let standby = p
        .target
        .databases
        .iter()
        .find(|d| **d != first)
        .unwrap()
        .clone();
    let reader = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(
            <sqlx::postgres::PgConnectOptions as std::str::FromStr>::from_str(
                &p.target.url_for(&standby).unwrap(),
            )
            .unwrap()
            .application_name("baseline-public"),
        )
        .await
        .unwrap();
    sqlx::query("SELECT 1").execute(&reader).await.unwrap();
    let before = p.fingerprint(m.site).await;
    let e = p.import(&f2).await.unwrap_err();
    assert!(e.to_string().contains("still in use"), "{e}");
    assert_eq!(p.fingerprint(m.site).await, before);
    reader.close().await;

    p.import(&f2).await.unwrap();
    // The previous database still uses the picture: kept for a rollback.
    assert!(p.store.exists(&pic_key).await.unwrap());
    m.publish("Tides", "/tides", "<p>Six.</p>").await;
    let (f3, _) = m.export(None, &key()).await;
    p.import(&f3).await.unwrap();
    // Neither the live nor the previous database uses it now.
    assert!(!p.store.exists(&pic_key).await.unwrap());
    assert_same(&m, &p).await;
}

/// A file that is not a picture, in a field of a page, is a link by the file's title: the
/// public side draws the same link, holds the file, and follows a new title. No file's upload
/// name crosses (RT-PUB-12), and a title crosses only for a file that is not a picture and
/// that a row sent names by its id: a picture's, and that of a file pages only link to in
/// their text, stay behind.
#[tokio::test]
async fn a_file_in_a_field_crosses_with_its_title_and_draws_the_same_link() {
    let m = manage().await;
    let p = public().await;
    m.ok(
        "POST",
        "/api/v1/content-types",
        Some(json!({"machine_name": "meeting", "label": "Meeting",
            "default_sections": [{"type": "page_head"}, {"type": "text"}],
            "fields": [
                {"name": "title", "label": "Title", "kind": "text", "required": true},
                {"name": "agenda", "label": "Agenda", "kind": "media"},
                {"name": "minutes", "label": "Minutes", "kind": "media"},
                {"name": "photo", "label": "Photo", "kind": "media"}]})),
    )
    .await;
    let mut bytes = b"%PDF-1.7\n% the agenda\n".to_vec();
    bytes.resize(240_000, b' ');
    let (agenda, agenda_key) = m.document("sb-agenda-SECRETNAME-v7.pdf", &bytes).await;
    m.ok(
        "PATCH",
        &format!("/api/v1/media/{agenda}"),
        Some(json!({"title": "Select Board agenda, March 4"})),
    )
    .await;
    // Its title emptied: its link reads as the name worked out from its file name.
    let (minutes, minutes_key) = m
        .document("minutes-february.pdf", b"%PDF-1.7\n% the minutes\n")
        .await;
    m.ok(
        "PATCH",
        &format!("/api/v1/media/{minutes}"),
        Some(json!({"title": ""})),
    )
    .await;
    // Only linked to in a page's text, by its address.
    let (budget, budget_key) = m
        .document("budget-INTERNAL-draft-3.pdf", b"%PDF-1.7\n% the budget\n")
        .await;
    m.ok(
        "PATCH",
        &format!("/api/v1/media/{budget}"),
        Some(json!({"title": "Budget WORKINGTITLE"})),
    )
    .await;
    let pic = m.picture(b"\x89PNG the town hall").await;
    let meeting = m
        .ok(
            "POST",
            "/api/v1/content",
            Some(json!({"type": "meeting", "path": "/meetings/select-board",
                "values": {"title": "Select Board", "agenda": agenda, "minutes": minutes, "photo": pic},
                "sections": [{"type": "page_head", "values": {}}, {"type": "text", "values": {
                    "body": format!("<p>Read <a href=\"/media/{budget_key}\">the budget</a>.</p>")}}]})),
        )
        .await;
    m.act(meeting["id"].as_str().unwrap(), "publish").await;

    let (f1, m1) = m.export(None, &key()).await;
    let site_part = |file: &Path, manifest: &Manifest| -> (Vec<tables::Row>, String) {
        let part = Opened::open(file)
            .unwrap()
            .read(manifest, format::SITE_PART)
            .unwrap();
        (
            format::decode_rows(&part).unwrap(),
            String::from_utf8_lossy(&part).into_owned(),
        )
    };
    let (rows, text) = site_part(&f1, &m1);
    let sent = |rows: &[tables::Row], id: Uuid, field: &str| -> String {
        let row = rows
            .iter()
            .find(|r| r.table == "media" && r.key == id.to_string())
            .unwrap_or_else(|| panic!("no media row for {id}"));
        serde_json::from_str::<Value>(&row.json).unwrap()[field]
            .as_str()
            .unwrap()
            .to_owned()
    };
    // Every file goes by its id; none by the name it was uploaded under.
    assert_eq!(sent(&rows, agenda, "filename"), format!("{agenda}.pdf"));
    assert_eq!(sent(&rows, minutes, "filename"), format!("{minutes}.pdf"));
    assert_eq!(sent(&rows, budget, "filename"), format!("{budget}.pdf"));
    assert_eq!(sent(&rows, pic, "filename"), format!("{pic}.png"));
    // The words visitors read are sent for the files a row names by id, and for no other.
    assert_eq!(sent(&rows, agenda, "title"), "Select Board agenda, March 4");
    assert_eq!(sent(&rows, minutes, "title"), "Minutes february");
    assert_eq!(sent(&rows, budget, "title"), "");
    assert_eq!(sent(&rows, pic, "title"), "");
    for kept_back in [
        "SECRETNAME",
        "minutes-february",
        "INTERNAL",
        "WORKINGTITLE",
        "harbour.png",
    ] {
        assert!(
            !text.contains(kept_back),
            "{kept_back} left the management side"
        );
    }

    p.import(&f1).await.unwrap();
    assert_same(&m, &p).await;
    let link = format!(
        "<a class=\"file\" href=\"/media/{agenda_key}\" data-media-id=\"{agenda}\">Select Board agenda, March 4 (PDF, 240\u{a0}KB)</a>"
    );
    let (s, ours) = m.page("/meetings/select-board").await;
    assert_eq!(s, StatusCode::OK);
    let (s, theirs) = p.page("/meetings/select-board").await;
    assert_eq!(s, StatusCode::OK);
    for (side, html) in [("management", &ours), ("public", &theirs)] {
        assert!(html.contains(&link), "{side}: {html}");
        assert!(
            html.contains(&format!(
                "<a class=\"file\" href=\"/media/{minutes_key}\" data-media-id=\"{minutes}\">Minutes february (PDF, 23\u{a0}bytes)</a>"
            )),
            "{side}: {html}"
        );
    }
    // The files are in the public side's store, and its database refers to them, which is
    // what lets the public edition serve them (`media::serve::referenced`). What it holds of
    // each: its id for a name, and the title only where a page draws it.
    let db = p.db().await;
    for key in [&agenda_key, &minutes_key, &budget_key] {
        assert!(p.store.exists(key).await.unwrap(), "{key}");
        assert!(
            crate::media::serve::referenced(&db, key).await.unwrap(),
            "{key}"
        );
    }
    let held: Vec<(Uuid, String, String)> =
        sqlx::query_as("SELECT id, filename, title FROM media ORDER BY id")
            .fetch_all(&db)
            .await
            .unwrap();
    let mut want = vec![
        (
            agenda,
            format!("{agenda}.pdf"),
            "Select Board agenda, March 4".to_owned(),
        ),
        (
            minutes,
            format!("{minutes}.pdf"),
            "Minutes february".to_owned(),
        ),
        (budget, format!("{budget}.pdf"), String::new()),
        (pic, format!("{pic}.png"), String::new()),
    ];
    want.sort();
    assert_eq!(held, want);
    db.close().await;

    // A new title reaches the public side with the next delta, and its page is drawn again.
    m.ok(
        "PATCH",
        &format!("/api/v1/media/{agenda}"),
        Some(json!({"title": "Agenda for March 4"})),
    )
    .await;
    let (d, md) = m.export(Some(m1.sequence), &key()).await;
    assert_eq!(md.kind, Kind::Delta);
    p.import(&d).await.unwrap();
    assert_same(&m, &p).await;
    let (_, theirs) = p.page("/meetings/select-board").await;
    assert!(
        theirs.contains(">Agenda for March 4 (PDF, 240\u{a0}KB)</a>"),
        "{theirs}"
    );

    // Taken off the page: the file and its title leave the public side.
    let id = meeting["id"].as_str().unwrap();
    m.ok(
        "PUT",
        &format!("/api/v1/content/{id}/draft"),
        Some(
            json!({"values": {"title": "Select Board", "minutes": minutes, "photo": pic},
            "sections": [{"type": "page_head", "values": {}}, {"type": "text", "values": {
                "body": "<p>The agenda is on its way.</p>"}}]}),
        ),
    )
    .await;
    m.act(id, "publish").await;
    let (f3, m3) = m.export(None, &key()).await;
    let (_, text) = site_part(&f3, &m3);
    assert!(!text.contains("Agenda for March 4"), "{text}");
    p.import(&f3).await.unwrap();
    assert_same(&m, &p).await;
    let (_, theirs) = p.page("/meetings/select-board").await;
    assert!(
        !theirs.contains("Agenda for March 4") && theirs.contains(">Minutes february (PDF,"),
        "{theirs}"
    );
    let db = p.db().await;
    assert!(
        !crate::media::serve::referenced(&db, &agenda_key)
            .await
            .unwrap()
    );
    db.close().await;
}

/// RT-PUB-16: a page's title, which search results show, is in the checksum.
/// The files on published pages (`published_media`, which the public media list reads) are
/// right on the public side after every kind of import: a full snapshot; a delta that adds a
/// page, one that takes off a page that shared a file, and one that takes off the last page
/// showing a file; and a rollback. Each time they are what the public database's own pages
/// say, and what the management side has.
#[tokio::test]
async fn the_files_on_published_pages_are_right_after_every_import() {
    let m = manage().await;
    let p = public().await;
    m.ok(
        "POST",
        "/api/v1/content-types",
        Some(json!({"machine_name": "meeting", "label": "Meeting",
            "default_sections": [{"type": "page_head"}],
            "fields": [
                {"name": "title", "label": "Title", "kind": "text", "required": true},
                {"name": "agenda", "label": "Agenda", "kind": "media"},
                {"name": "minutes", "label": "Minutes", "kind": "media"}]})),
    )
    .await;
    let (agenda, _) = m.document("agenda.pdf", b"%PDF-1.7\n% the agenda\n").await;
    let (minutes, _) = m
        .document("minutes.pdf", b"%PDF-1.7\n% the minutes\n")
        .await;
    let (notice, _) = m.document("notice.pdf", b"%PDF-1.7\n% the notice\n").await;
    let card = m.picture(b"\x89PNG the town seal").await;
    let meeting = |path: &'static str, values: Value| {
        let m = &m;
        async move {
            let item = m
                .ok(
                    "POST",
                    "/api/v1/content",
                    Some(json!({"type": "meeting", "path": path, "values": values,
                                "sections": [{"type": "page_head", "values": {}}]})),
                )
                .await;
            let id = item["id"].as_str().unwrap().to_owned();
            m.act(&id, "publish").await;
            id
        }
    };
    let board = meeting(
        "/meetings/select-board",
        json!({"title": "Select Board", "agenda": agenda, "minutes": minutes}),
    )
    .await;
    let planning = meeting(
        "/meetings/planning-board",
        json!({"title": "Planning Board", "agenda": agenda}),
    )
    .await;
    m.ok(
        "PATCH",
        &format!("/api/v1/content/{planning}/settings"),
        Some(json!({"share_image": card})),
    )
    .await;

    let set = |ids: &[Uuid]| {
        let mut v = ids.to_vec();
        v.sort();
        v
    };
    // Kept and read from the pages, on the public side's live database and on the
    // management side: all four the same.
    let shown = |why: &'static str| {
        let (m, p) = (&m, &p);
        async move {
            let db = p.db().await;
            let (read, kept) = crate::media::on_published_pages(&db).await;
            db.close().await;
            assert_eq!(kept, read, "the public side, {why}");
            let (theirs_read, theirs) = crate::media::on_published_pages(&m.db).await;
            assert_eq!(theirs, theirs_read, "the management side, {why}");
            assert_eq!(kept, theirs, "both sides, {why}");
            kept
        }
    };

    // A full snapshot.
    let first = p.import(&m.export(None, &key()).await.0).await.unwrap();
    assert_eq!(first.kind, Kind::Full);
    assert_eq!(shown("a full import").await, set(&[agenda, minutes, card]));

    // A delta that adds a page with a file no page showed.
    meeting(
        "/meetings/harbor-board",
        json!({"title": "Harbor Board", "agenda": notice}),
    )
    .await;
    let d = p
        .import(&m.export(Some(first.sequence), &key()).await.0)
        .await
        .unwrap();
    assert_eq!(d.kind, Kind::Delta);
    assert_eq!(
        shown("a delta with a new page").await,
        set(&[agenda, minutes, notice, card])
    );

    // A delta that takes off one of two pages showing a file: the file stays for the other;
    // the sharing image only that page had goes.
    m.act(&planning, "unpublish").await;
    let d2 = p
        .import(&m.export(Some(d.sequence), &key()).await.0)
        .await
        .unwrap();
    assert_eq!(
        shown("a delta that takes one of two pages off").await,
        set(&[agenda, minutes, notice])
    );

    // A delta that takes off the last page showing a file, here two files at once.
    m.act(&board, "unpublish").await;
    let d3 = p
        .import(&m.export(Some(d2.sequence), &key()).await.0)
        .await
        .unwrap();
    assert_eq!(
        shown("a delta that takes the last page off").await,
        set(&[notice])
    );
    let public_db = p.db().await;
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM published_media")
        .fetch_one(&public_db)
        .await
        .unwrap();
    public_db.close().await;
    assert_eq!(rows, 1, "one file on one page");

    // A full snapshot into the other database, with a page live again; then back to the
    // database the deltas left, which is as they left it, and forward again.
    m.act(&board, "publish").await;
    let second = p.import(&m.export(None, &key()).await.0).await.unwrap();
    assert_eq!(second.kind, Kind::Full);
    assert_ne!(second.database, first.database);
    assert!(second.sequence > d3.sequence);
    assert_eq!(
        shown("a second full import").await,
        set(&[agenda, minutes, notice])
    );
    assert_eq!(
        import::rollback(&p.target).await.unwrap().live,
        first.database
    );
    let db = p.db().await;
    let (read, kept) = crate::media::on_published_pages(&db).await;
    db.close().await;
    assert_eq!(kept, read, "rolled back");
    assert_eq!(kept, set(&[notice]), "rolled back");
    assert_eq!(
        import::rollback(&p.target).await.unwrap().live,
        second.database
    );
    assert_eq!(
        shown("forward again").await,
        set(&[agenda, minutes, notice])
    );
}

#[tokio::test]
async fn a_title_edited_on_the_public_side_is_drift() {
    let m = manage().await;
    let p = public().await;
    let a = m.publish("Ferry times", "/ferry", "<p>Noon.</p>").await;
    p.import(&m.export(None, &key()).await.0).await.unwrap();
    let db = p.db().await;
    assert!(import::verify(&db).await.unwrap().is_clean());
    sqlx::query("UPDATE content_item SET title = 'Something else' WHERE id = $1")
        .bind(Uuid::parse_str(&a).unwrap())
        .execute(&db)
        .await
        .unwrap();
    let d = import::verify(&db).await.unwrap();
    assert!(!d.is_clean(), "{d:?}");
    assert!(d.changed.contains(&format!("content_item {a}")), "{d:?}");
    db.close().await;
}

/// `url` as `user`.
fn as_user(url: &str, user: &str, password: &str) -> String {
    let mut u = url::Url::parse(url).unwrap();
    u.set_username(user).unwrap();
    u.set_password(Some(password)).unwrap();
    u.to_string()
}

/// RT-PUB-15: set up as the docs say (an import role that owns blue and green and is not a
/// superuser, the serving role from the role file), a full import refuses to empty the database
/// a server not yet moved still reads, and lets it go on reading.
#[tokio::test]
async fn a_full_import_as_the_import_role_leaves_a_database_still_read() {
    let m = manage().await;
    let mut p = public().await;
    let admin_url = p.target.url.clone();
    let admin = import::connect(&admin_url).await.unwrap();
    let role = format!("bl_import_{}", Uuid::now_v7().simple());
    sqlx::raw_sql(&format!(
        "CREATE ROLE {role} LOGIN NOSUPERUSER PASSWORD 'import-test-only'"
    ))
    .execute(&admin)
    .await
    .unwrap();
    for name in &p.target.databases {
        sqlx::raw_sql(&format!("ALTER DATABASE \"{name}\" OWNER TO {role}"))
            .execute(&admin)
            .await
            .unwrap();
        let db = import::connect(&p.target.url_for(name).unwrap())
            .await
            .unwrap();
        super::roles::run_role_script(&db, name, &role).await;
        db.close().await;
    }
    p.target.url = as_user(&admin_url, &role, "import-test-only");
    p.target.read_role = Some("baseline_public".into());
    let reader_url = |db: &str| {
        let url = live::database_url(&admin_url, db).unwrap();
        <sqlx::postgres::PgConnectOptions as std::str::FromStr>::from_str(&as_user(
            &url,
            "baseline_public",
            "role-test-only",
        ))
        .unwrap()
        .application_name("baseline-public")
    };

    m.publish("About", "/about", "<p>Hello.</p>").await;
    let first = p
        .import(&m.export(None, &key()).await.0)
        .await
        .unwrap()
        .database;
    // The server reads the first database, and is not moved off it.
    let reader = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(reader_url(&first))
        .await
        .unwrap();
    let count = || async {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM content_item")
            .fetch_one(&reader)
            .await
            .unwrap()
    };
    let pages = count().await;
    // The import role cannot see what kind of session the reader's is: the guard must not need to.
    let im = import::connect(&p.target.url_for(&first).unwrap())
        .await
        .unwrap();
    let kinds: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT backend_type FROM pg_stat_activity WHERE usename = 'baseline_public'",
    )
    .fetch_all(&im)
    .await
    .unwrap();
    im.close().await;
    assert!(
        !kinds.is_empty() && kinds.iter().all(Option::is_none),
        "{kinds:?}"
    );

    // The next full import goes into the other database: nothing reads that.
    m.publish("Tides", "/tides", "<p>Six.</p>").await;
    let second = p
        .import(&m.export(None, &key()).await.0)
        .await
        .unwrap()
        .database;
    assert_ne!(second, first);

    // The one after would replace the first, which the server still reads: refused.
    m.publish("Ferry", "/ferry", "<p>Noon.</p>").await;
    let (f3, _) = m.export(None, &key()).await;
    let before = p.fingerprint(m.site).await;
    let e = p.import(&f3).await.unwrap_err();
    assert!(e.to_string().contains("still in use"), "{e}");
    assert_eq!(p.fingerprint(m.site).await, before);
    assert_eq!(count().await, pages);
    // And the server may still open connections to it.
    let again = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(reader_url(&first))
        .await
        .unwrap();
    again.close().await;

    // Moved off it (SIGHUP): the import goes ahead, and the server may connect to it again.
    reader.close().await;
    assert_eq!(p.import(&f3).await.unwrap().database, first);
    let after = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(reader_url(&first))
        .await
        .unwrap();
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM content_item")
        .fetch_one(&after)
        .await
        .unwrap();
    assert_eq!(n, pages + 2);
    after.close().await;

    // Two at once: the second is refused while the first holds the lock.
    let lock = import::connect(&p.target.url_for(&p.target.databases[0]).unwrap())
        .await
        .unwrap();
    let mut held = lock.acquire().await.unwrap();
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(import::LOCK_KEY)
        .execute(&mut *held)
        .await
        .unwrap();
    let e = p.import(&f3).await.unwrap_err();
    assert!(e.to_string().contains("another snapshot import"), "{e}");
    drop(held);
    lock.close().await;

    // The role owns the databases: they go first.
    for name in &p.target.databases {
        sqlx::query(&format!("DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"))
            .execute(&admin)
            .await
            .unwrap();
    }
    sqlx::raw_sql(&format!("DROP ROLE IF EXISTS {role}"))
        .execute(&admin)
        .await
        .unwrap();
    admin.close().await;
}

/// RT-PUB-18: a rollback goes only to a database that can serve, and a full import that stops
/// halfway leaves nothing to roll back to. Also: the import warns, without refusing, when the
/// serving role can reach a database besides the two.
#[tokio::test]
async fn a_rollback_goes_only_to_a_database_that_can_serve() {
    let m = manage().await;
    let mut p = public().await;
    p.target.read_role = Some("baseline_public".into());
    let admin = import::connect(&p.target.url).await.unwrap();
    let me: String = sqlx::query_scalar("SELECT current_user::text")
        .fetch_one(&admin)
        .await
        .unwrap();
    for name in &p.target.databases {
        let db = import::connect(&p.target.url_for(name).unwrap())
            .await
            .unwrap();
        super::roles::run_role_script(&db, name, &me).await;
        db.close().await;
    }
    // A database the role was given by name besides the two: a warning, not a refusal.
    let extra = format!("{}_extra", p.target.databases[0]);
    sqlx::query(&format!("CREATE DATABASE \"{extra}\""))
        .execute(&admin)
        .await
        .unwrap();
    sqlx::query(&format!(
        "GRANT CONNECT ON DATABASE \"{extra}\" TO baseline_public"
    ))
    .execute(&admin)
    .await
    .unwrap();

    m.publish("About", "/about", "<p>Hello.</p>").await;
    let first = p.import(&m.export(None, &key()).await.0).await.unwrap();
    assert!(
        first.warnings.iter().any(|w| w.contains("may connect to")),
        "{:?}",
        first.warnings
    );
    m.publish("Tides", "/tides", "<p>Six.</p>").await;
    let second = p.import(&m.export(None, &key()).await.0).await.unwrap();
    let previous = first.database.clone();
    let state = || live::read(&p.target.state_dir).unwrap().unwrap();
    assert_eq!(state().previous.as_deref(), Some(previous.as_str()));

    // A sound previous database: the rollback goes, and back again.
    assert_eq!(import::rollback(&p.target).await.unwrap().live, previous);
    assert_eq!(
        import::rollback(&p.target).await.unwrap().live,
        second.database
    );

    let prev_db = import::connect(&p.target.url_for(&previous).unwrap())
        .await
        .unwrap();
    let refused = |why: &'static str| {
        let p = &p;
        async move {
            let before = live::read(&p.target.state_dir).unwrap();
            let e = import::rollback(&p.target).await.unwrap_err().to_string();
            assert!(e.contains("cannot be served") && e.contains(why), "{e}");
            assert_eq!(live::read(&p.target.state_dir).unwrap(), before);
        }
    };
    // The serving role may not connect to it.
    sqlx::raw_sql(&format!(
        "REVOKE CONNECT ON DATABASE \"{previous}\" FROM baseline_public"
    ))
    .execute(&prev_db)
    .await
    .unwrap();
    refused("may not connect").await;
    sqlx::raw_sql(&format!(
        "GRANT CONNECT ON DATABASE \"{previous}\" TO baseline_public"
    ))
    .execute(&prev_db)
    .await
    .unwrap();
    // Half loaded: the schema, but no snapshot in it.
    sqlx::query("DELETE FROM snapshot_state")
        .execute(&prev_db)
        .await
        .unwrap();
    refused("no complete snapshot").await;
    // Emptied.
    sqlx::raw_sql("DROP SCHEMA public CASCADE; CREATE SCHEMA public;")
        .execute(&prev_db)
        .await
        .unwrap();
    refused("no complete snapshot").await;
    prev_db.close().await;

    // A full import that stops after emptying the standby: no previous database any more, so
    // nothing to roll back to; the live one is untouched. A full import recovers.
    m.publish("Ferry", "/ferry", "<p>Noon.</p>").await;
    let (f3, _) = m.export(None, &key()).await;
    let opts = Options {
        fail_at: Some("items"),
        ..Default::default()
    };
    p.import_with(&f3, &key(), &opts).await.unwrap_err();
    let l = state();
    assert_eq!(l.live, second.database);
    assert_eq!(l.previous, None);
    let e = import::rollback(&p.target).await.unwrap_err().to_string();
    assert!(e.contains("no previous database"), "{e}");
    assert_eq!(state(), l);
    let third = p.import(&f3).await.unwrap();
    assert_eq!(third.database, previous);
    assert_same(&m, &p).await;

    let _ = sqlx::query(&format!("DROP DATABASE IF EXISTS \"{extra}\" WITH (FORCE)"))
        .execute(&admin)
        .await;
    admin.close().await;
}

#[tokio::test]
async fn an_export_to_a_missing_folder_names_it() {
    let m = manage().await;
    let out = m.dir.join("no-such-folder").join("x.bls");
    let e = super::export::export(&m.db, m.site, None, &out, &key(), &m.store)
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("no-such-folder"), "{e}");
}

/// A calendar crosses: the type's date field, each item's day and the page's stored copy with
/// the moment it stops being right; and a delta in which only the type changed gives the items
/// their other day, though it carries none of them.
#[tokio::test]
async fn a_calendar_and_its_days_cross_in_every_kind_of_snapshot() {
    let m = manage().await;
    let p = public().await;
    let mut ty = json!({"machine_name": "meeting", "label": "Meeting", "url_pattern": "/meetings/{title}",
        "fields": [{"name": "title", "label": "Title", "kind": "text", "required": true},
                   {"name": "meeting_date", "label": "Meeting date", "kind": "date"},
                   {"name": "posted", "label": "Posted", "kind": "date"},
                   {"name": "time", "label": "Time", "kind": "text"}]});
    m.ok("POST", "/api/v1/content-types", Some(ty.clone()))
        .await;
    let put = async |path: &str, values: Value, sections: Value, ty: &str| {
        let v = m
            .ok(
                "POST",
                "/api/v1/content",
                Some(json!({"type": ty, "path": path, "values": values, "sections": sections})),
            )
            .await;
        let id = v["id"].as_str().unwrap().to_owned();
        m.act(&id, "publish").await;
        id
    };
    let board = put(
        "/meetings/select-board",
        json!({"title": "Select Board", "meeting_date": "2027-01-11", "posted": "2027-02-03", "time": "6 p.m."}),
        json!([]),
        "meeting",
    )
    .await;
    put(
        "/calendar",
        json!({"title": "Calendar"}),
        json!([{"type": "listing", "values": {"content_type": "meeting", "display": "calendar"}}]),
        "page",
    )
    .await;
    p.import(&m.export(None, &key()).await.0).await.unwrap();
    assert_same(&m, &p).await;
    let shows = async |month: &str, day: &str| {
        let (s, body) = p.page(&format!("/calendar?month={month}")).await;
        assert_eq!(s, StatusCode::OK);
        body.contains(&format!(
            "<time datetime=\"{day}\">{}</time><ul><li><a href=\"/meetings/select-board\">Select Board<",
            day[8..].trim_start_matches('0')
        ))
    };
    assert!(shows("2027-01", "2027-01-11").await);
    // Kept by this router, as the management side keeps it: the next import drops it.
    let file = async || p.page("/meetings/select-board.ics").await.1;
    assert!(file().await.contains("DTSTART:20270111T"));
    let db = p.db().await;
    let until: Option<bool> = sqlx::query_scalar(
        "SELECT fresh_until > now() FROM rendered_page WHERE path = '/calendar'",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(
        until,
        Some(true),
        "the import's copy says until when it is right"
    );
    db.close().await;

    // A delta with the item: its new day, not a draft's.
    let since = m.seq().await;
    for (date, publish) in [("2027-01-25", true), ("2027-01-26", false)] {
        m.ok(
            "PUT",
            &format!("/api/v1/content/{board}/draft"),
            Some(json!({"values": {"title": "Select Board", "meeting_date": date, "posted": "2027-02-03"}, "sections": []})),
        )
        .await;
        if publish {
            m.act(&board, "publish").await;
        }
    }
    p.import(&m.export(Some(since), &key()).await.0)
        .await
        .unwrap();
    assert_same(&m, &p).await;
    assert!(shows("2027-01", "2027-01-25").await);
    assert!(file().await.contains("DTSTART;VALUE=DATE:20270125"));
    assert!(!shows("2027-01", "2027-01-26").await && !shows("2027-01", "2027-01-11").await);

    // A delta with only the type: `posted` is its first date now.
    let since = m.seq().await;
    ty["fields"].as_array_mut().unwrap().swap(1, 2);
    m.ok("PUT", "/api/v1/content-types/meeting", Some(ty)).await;
    p.import(&m.export(Some(since), &key()).await.0)
        .await
        .unwrap();
    assert_same(&m, &p).await;
    assert!(shows("2027-02", "2027-02-03").await && !shows("2027-01", "2027-01-25").await);
}
