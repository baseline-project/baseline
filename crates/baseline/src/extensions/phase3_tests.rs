//! Phase 3 end to end: a registry the tests make and sign with keys made here (no real key is
//! used), installing from it (E03), updates with their access changes (E04), backup-then-update,
//! and Remove holding content for 30 days (E03-remove). Two sites throughout.
use super::net::{self, BoxFuture, Net, Resolve};
use super::registry::{self, Source};
use super::tests::fixture;
use crate::sites::tests::{Two, two};
use axum::http::StatusCode;
use baseline_ext::Package;
use baseline_ext::package::tar;
use baseline_ext::registry::{CoreRelease, Entry, Index, Publisher, build};
use baseline_ext::signing::SecretKey;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::path::PathBuf;
use uuid::Uuid;

const A: &str = "portalder.gov";
const B: &str = "parks.portalder.gov";

fn v(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

fn root() -> SecretKey {
    SecretKey::from_seed([11; 32])
}

fn publisher() -> SecretKey {
    SecretKey::from_seed([12; 32])
}

/// The sample package with its manifest changed by `f` (samples for sections it drops go).
fn variant(f: impl Fn(&str) -> String) -> Vec<u8> {
    let p = Package::read(&fixture("hello.bext")).unwrap();
    let text = f(&p.manifest_text);
    let m = baseline_ext::Manifest::parse(&text).unwrap();
    let samples: serde_json::Map<String, Value> = p
        .samples
        .into_iter()
        .filter(|(k, _)| m.sections.iter().any(|s| &s.name == k))
        .collect();
    let samples = serde_json::to_vec(&samples).unwrap();
    tar(&[
        ("extension.toml", text.as_bytes()),
        ("component.wasm", &p.wasm),
        ("sample.json", &samples),
        ("CHANGELOG.md", p.changelog.as_bytes()),
    ])
}

fn version(to: &str) -> impl Fn(&str) -> String {
    let to = to.to_owned();
    move |m: &str| m.replace("version = \"1.3.0\"", &format!("version = \"{to}\""))
}

/// Greet: the sample under another name, so two extensions can be listed.
fn greet(to: &str) -> Vec<u8> {
    let to = to.to_owned();
    variant(move |m| {
        version(&to)(m).replace(
            "name = \"hello\"\ntitle = \"Hello\"",
            "name = \"greet\"\ntitle = \"Greet\"",
        )
    })
}

struct Listed {
    bytes: Vec<u8>,
    security: bool,
    changes: Vec<String>,
}

fn listed(bytes: Vec<u8>) -> Listed {
    Listed {
        bytes,
        security: false,
        changes: Vec::new(),
    }
}

/// Writes a registry folder signed with `root`; returns it as a source.
fn registry_dir(pkgs: &[Listed], core: Option<CoreRelease>, signed_by: &SecretKey) -> Source {
    let dir = std::env::temp_dir().join(format!("bl-registry-{}", Uuid::now_v7()));
    std::fs::create_dir_all(dir.join("packages")).unwrap();
    let key = publisher();
    let mut entries: Vec<Entry> = Vec::new();
    for l in pkgs {
        let p = Package::read(&l.bytes).unwrap();
        let name = p.manifest.extension.name.clone();
        let url = format!("packages/{name}-{}.bext", p.manifest.extension.version);
        std::fs::write(dir.join(&url), &l.bytes).unwrap();
        let r = build::release(
            &l.bytes,
            &key,
            &url,
            &build::Listed {
                bytes: &l.bytes,
                security: l.security,
                changes: l.changes.clone(),
            },
        );
        match entries.iter_mut().find(|e| e.name == name) {
            Some(e) => e.releases.push(r),
            None => entries.push(Entry {
                name: name.clone(),
                title: p.manifest.extension.title.clone(),
                description: p.manifest.extension.description.clone(),
                icon: p.manifest.extension.icon.clone(),
                publisher: "baseline".into(),
                releases: vec![r],
            }),
        }
    }
    let ix = Index {
        format: 1,
        generated_at: "2026-12-06T10:00:00Z".into(),
        publishers: vec![Publisher {
            id: "baseline".into(),
            name: "Baseline project".into(),
            key: key.public().to_text(),
        }],
        core,
        extensions: entries,
    };
    let (bytes, sig) = build::sign(&ix, signed_by);
    std::fs::write(dir.join("index.json"), bytes).unwrap();
    std::fs::write(dir.join("index.json.sig"), sig).unwrap();
    Source {
        url: format!("file://{}/", dir.display()),
        root: root().public().to_text(),
    }
}

fn dir_of(s: &Source) -> PathBuf {
    PathBuf::from(s.url.trim_start_matches("file://"))
}

async fn refreshed(t: &Two) {
    registry::refresh(&t.db).await.unwrap().unwrap();
}

async fn install_api(t: &Two, host: &str, name: &str, body: Value) -> (StatusCode, Value) {
    let (s, b) = t
        .send(
            "POST",
            host,
            &format!("/api/v1/extensions/{name}/install"),
            Some(body),
        )
        .await;
    (s, v(&b))
}

#[tokio::test]
async fn installing_from_the_registry_checks_signatures_and_the_tick() {
    let t = two().await;
    let src = registry_dir(&[listed(fixture("hello.bext"))], None, &root());
    registry::with(Some(src.clone()), async {
        refreshed(&t).await;

        // Available lists it, with what it adds and can access.
        let (s, body) = t.get(A, "/api/v1/extensions/available").await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let all = v(&body);
        assert_eq!(all["extensions"][0]["name"], "hello");
        assert_eq!(all["extensions"][0]["publisher"], "Baseline project");
        assert!(body.contains("Makes drafts of"), "{body}");
        let (_, e01) = t.get(A, "/admin/extend/available").await;
        assert!(
            e01.contains("Available</span><span class=\"chip-count\">1</span>"),
            "{e01}"
        );
        assert!(e01.contains("href=\"/admin/extend/available/hello/install\""));
        // Its name opens its page: what it adds and can access, before the dialog.
        assert!(e01.contains("href=\"/admin/extend/available/hello\""));
        let (s, page) = t.get(A, "/admin/extend/available/hello").await;
        assert_eq!(s, StatusCode::OK);
        for want in [
            "What it adds",
            "What it can access",
            "Not installed",
            "Baseline project",
        ] {
            assert!(page.contains(want), "{want} missing");
        }

        // E03: what it adds, what it can access, and the tick box.
        let (s, e03) = t.get(A, "/admin/extend/available/hello/install").await;
        assert_eq!(s, StatusCode::OK);
        for want in [
            "Install Hello?",
            "This will add",
            "One field type: <strong>Location</strong>",
            "This can access",
            "Sends the country code in its settings to date.nager.at.",
            "I have read what this extension can access",
            "name=\"version\" value=\"1.3.0\"",
        ] {
            assert!(e03.contains(want), "{want} missing");
        }

        // The tick is checked on the server, by the form and by the API.
        let (s, page) = t
            .send_form(A, "/admin/extend/available/hello/install", "version=1.3.0")
            .await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(page.contains("Tick the box to say you have read what it can access."));
        assert!(
            page.contains("Hello was not installed. Fix this:"),
            "{page}"
        );
        assert!(page.contains("aria-invalid=\"true\""));
        let (s, body) = install_api(&t, A, "hello", json!({})).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(body["error"]["code"], "access_not_read");
        // What was read must be what is installed.
        let (s, body) = install_api(
            &t,
            A,
            "hello",
            json!({"read_access": true, "version": "1.1.0"}),
        )
        .await;
        assert_eq!(s, StatusCode::CONFLICT, "{body}");

        let (s, _) = t
            .send_form(
                A,
                "/admin/extend/available/hello/install",
                "read=1&version=1.3.0",
            )
            .await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        let (_, ext) = t.get(A, "/api/v1/extensions/hello").await;
        let ext = v(&ext);
        assert_eq!(ext["unsigned"], false);
        assert_eq!(ext["from_registry"], true);
        assert_eq!(ext["publisher"], "Baseline project");
        let (_, e02) = t.get(A, "/admin/extend/hello?done=installed").await;
        assert!(e02.contains("Hello is installed and on."));
        assert!(e02.contains("from the extension list, by"));
        assert!(!e02.contains("Unsigned"));
        // Gone from Available here, still there on B.
        let (_, avail) = t.get(A, "/api/v1/extensions/available").await;
        assert_eq!(v(&avail)["extensions"], json!([]));
        t.admin_of(t.b).await;
        let (_, avail) = t.get(B, "/api/v1/extensions/available").await;
        assert_eq!(v(&avail)["extensions"][0]["name"], "hello");

        // A package changed after it was listed is refused.
        let mut tampered = fixture("hello.bext");
        let at = tampered.len() - 2000;
        tampered[at] ^= 1;
        std::fs::write(dir_of(&src).join("packages/hello-1.3.0.bext"), &tampered).unwrap();
        let (s, body) = install_api(&t, B, "hello", json!({"read_access": true})).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(body["error"]["code"], "bad_signature");
    })
    .await;
}

#[tokio::test]
async fn an_index_not_signed_by_the_root_is_not_used() {
    let t = two().await;
    let mallory = SecretKey::from_seed([66; 32]);
    let src = registry_dir(&[listed(fixture("hello.bext"))], None, &mallory);
    registry::with(Some(src), async {
        let why = registry::refresh(&t.db).await.unwrap().unwrap_err();
        assert!(why.contains("not signed by the registry key"), "{why}");
        let (_, body) = t.get(A, "/api/v1/extensions/available").await;
        assert_eq!(v(&body)["extensions"], json!([]));
        assert!(body.contains("not signed by the registry key"), "{body}");
        let (_, e01) = t.get(A, "/admin/extend/available").await;
        assert!(e01.contains("The registry could not be checked"), "{e01}");
        let (s, body) = install_api(&t, A, "hello", json!({"read_access": true})).await;
        assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    })
    .await;
    // No registry at all: an extension's page and its install dialog are not there (404, as the
    // route manifest says), and installing says why it can't (503 with the reason, not a 500).
    registry::with(None, async {
        let (_, e04) = t.get(A, "/admin/extend/updates").await;
        assert!(e04.contains("No extension registry is set up on this server"));
        for path in [
            "/admin/extend/available/hello",
            "/admin/extend/available/hello/install",
        ] {
            let (s, _) = t.get(A, path).await;
            assert_eq!(s, StatusCode::NOT_FOUND, "{path}");
        }
        let (s, page) = t
            .send_form(A, "/admin/extend/available/hello/install", "read=1")
            .await;
        assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE, "{page}");
        assert!(
            page.contains("No extension registry is set up on this server"),
            "{page}"
        );
        assert!(!page.contains("Something broke"), "{page}");
    })
    .await;
}

/// Answers every name with one address.
struct Dns(SocketAddr);

impl Resolve for Dns {
    fn resolve<'a>(
        &'a self,
        _host: &'a str,
        _port: u16,
    ) -> BoxFuture<'a, std::io::Result<Vec<SocketAddr>>> {
        let a = self.0;
        Box::pin(async move { Ok(vec![a]) })
    }
}

#[tokio::test]
async fn the_registry_is_fetched_through_the_ssrf_guard() {
    use axum::{Router, routing::get};
    let src = registry_dir(&[listed(fixture("hello.bext"))], None, &root());
    let dir = dir_of(&src);
    let (index, sig) = (
        std::fs::read(dir.join("index.json")).unwrap(),
        std::fs::read(dir.join("index.json.sig")).unwrap(),
    );
    let ix = get(move || async move { index.clone() });
    let sg = get(move || async move { sig.clone() });
    let app = Router::new().route("/v1/index.json", ix); // manifest: exempt (stand-in registry)
    let app = app.route("/v1/index.json.sig", sg); // manifest: exempt (stand-in registry)
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let t = two().await;
    let http = Source {
        url: format!("http://registry.portalder.test:{}/v1/", server.port()),
        root: src.root.clone(),
    };
    let guard = |to: SocketAddr| Net {
        resolver: std::sync::Arc::new(Dns(to)),
        allow: vec![server],
        https_only: false,
        ..Net::default()
    };
    // Through the guard to the stand-in registry.
    net::with(
        guard(server),
        registry::with(Some(http.clone()), async {
            refreshed(&t).await;
        }),
    )
    .await;
    // A registry name that resolves to the cloud metadata service is refused.
    let meta: SocketAddr = format!("169.254.169.254:{}", server.port())
        .parse()
        .unwrap();
    let why = net::with(
        guard(meta),
        registry::with(Some(http), async {
            registry::refresh(&t.db).await.unwrap()
        }),
    )
    .await
    .unwrap_err();
    assert!(why.contains("private or reserved"), "{why}");
}

#[tokio::test]
async fn updates_show_access_changes_and_update_all_waits_for_the_tick() {
    crate::backups::site_tests::backup_dir();
    let t = two().await;
    let first = registry_dir(
        &[listed(fixture("hello.bext")), listed(greet("1.3.0"))],
        None,
        &root(),
    );
    registry::with(Some(first), async {
        refreshed(&t).await;
        for n in ["hello", "greet"] {
            let (s, body) = install_api(&t, A, n, json!({"read_access": true})).await;
            assert_eq!(s, StatusCode::OK, "{body}");
        }
    })
    .await;
    // Next: Hello asks to reach another host; Greet fixes a security problem; a new Baseline.
    let more = variant(|m| {
        version("1.4.0")(m).replace(
            "http = [\"date.nager.at\"]",
            "http = [\"date.nager.at\", \"calendar.portalder.gov\"]",
        )
        .replace(
            "http_purpose = \"Sends the country code in its settings to date.nager.at\"",
            "http_purpose = \"Sends the country code to date.nager.at and event dates to calendar.portalder.gov\"",
        )
    });
    let next = registry_dir(
        &[
            listed(fixture("hello.bext")),
            Listed {
                bytes: more,
                security: false,
                changes: vec!["Events go into the town calendar.".into()],
            },
            Listed {
                bytes: greet("1.3.1"),
                security: true,
                changes: vec!["Fixes a bug that let anyone read draft greetings.".into()],
            },
        ],
        Some(CoreRelease {
            version: "9.9.9".into(),
            security: true,
            changes: vec!["Revision lists load faster.".into()],
            url: "https://example.org/releases/9.9.9".into(),
        }),
        &root(),
    );
    registry::with(Some(next), async {
        refreshed(&t).await;
        let (s, body) = t.get(A, "/api/v1/extensions/updates").await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let rows = v(&body)["updates"].clone();
        let names: Vec<&str> = rows
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["core", "greet", "hello"]);
        assert_eq!(rows[0]["security"], true);
        assert_eq!(rows[1]["adds_access"], false);
        let hello = &rows[2];
        assert_eq!(
            (hello["from"].as_str(), hello["to"].as_str()),
            (Some("1.3.0"), Some("1.4.0"))
        );
        assert_eq!(hello["adds_access"], true);
        assert_eq!(hello["access"][0]["change"], "added");
        assert!(
            hello["access"][0]["words"]
                .as_str()
                .unwrap()
                .contains("calendar.portalder.gov")
        );

        // E04: counts, flags, the open row with its tick box, and what Update all does.
        let (_, e04) = t.get(A, "/admin/extend/updates").await;
        for want in [
            "Update all 2",
            "How to update",
            "Baseline cannot replace itself. Take a backup, then follow the release notes.",
            "Take a backup now",
            "Updates</span><span class=\"chip-count\">3</span>",
            "Baseline takes a backup of the whole site before it updates anything.",
            "Includes a security fix",
            "Asks for more access",
            "Events go into the town calendar.",
            "Access changes",
            "Everything else it can access stays the same.",
            "I have read what this update can access",
            "Update all updates Greet now. Hello waits until its box is ticked.",
            "1.3.0 to 1.4.0",
        ] {
            assert!(e04.contains(want), "{want} missing");
        }
        assert!(e04.contains("<details class=\"up-more\" open>"));

        // One update that adds access needs its tick, on the server.
        let (s, body) = t
            .send(
                "POST",
                A,
                "/api/v1/extensions/hello/update",
                Some(json!({})),
            )
            .await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        let (s, page) = t.send_form(A, "/admin/extend/updates", "only=hello").await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(page.contains("Tick the box to say you have read what this update can access."));
        assert!(page.contains("Hello was not updated. Fix this:"));
        // Baseline can't replace itself.
        let (s, body) = t
            .send("POST", A, "/api/v1/extensions/core/update", Some(json!({})))
            .await;
        assert_eq!(s, StatusCode::CONFLICT, "{body}");
        assert!(body.contains("core_self"));

        // Update all: Baseline (the backup) and Greet go; Hello waits.
        let (s, body) = t
            .send("POST", A, "/api/v1/extensions/update-all", Some(json!({})))
            .await;
        assert_eq!(s, StatusCode::ACCEPTED, "{body}");
        let started = v(&body);
        assert_eq!(started["updating"], json!(["greet"]));
        assert_eq!(started["waiting"], json!(["hello"]));
        // A second one waits for the first.
        let (s, _) = t
            .send("POST", A, "/api/v1/extensions/update-all", Some(json!({})))
            .await;
        assert_eq!(s, StatusCode::CONFLICT);
        let (_, e04) = t.get(A, "/admin/extend/updates").await;
        assert!(e04.contains("Taking a backup of the whole site, then updating Greet."));

        let id: Uuid = started["id"].as_str().unwrap().parse().unwrap();
        super::updates::run(&t.db, id).await.unwrap();
        let (status, backup): (String, String) = sqlx::query_as(
            "SELECT u.status, b.status FROM extension_update u JOIN backup b ON b.id = u.backup_id
              WHERE u.id = $1",
        )
        .bind(id)
        .fetch_one(&t.db)
        .await
        .unwrap();
        assert_eq!((status.as_str(), backup.as_str()), ("done", "complete"));
        let (_, greet) = t.get(A, "/api/v1/extensions/greet").await;
        assert_eq!(v(&greet)["version"], "1.3.1");
        let (_, hello) = t.get(A, "/api/v1/extensions/hello").await;
        assert_eq!(v(&hello)["version"], "1.3.0");
        let (_, e04) = t.get(A, "/admin/extend/updates").await;
        assert!(e04.contains("Backup made, then updated Greet."), "{e04}");

        // Ticked, Hello updates too; its new host is in what it can reach.
        let (s, form) = t
            .send_form(A, "/admin/extend/updates", "only=hello&read=hello")
            .await;
        assert_eq!(s, StatusCode::SEE_OTHER, "{form}");
        let id: Uuid =
            sqlx::query_scalar("SELECT id FROM extension_update ORDER BY started_at DESC LIMIT 1")
                .fetch_one(&t.db)
                .await
                .unwrap();
        super::updates::run(&t.db, id).await.unwrap();
        let (_, hello) = t.get(A, "/api/v1/extensions/hello").await;
        let hello = v(&hello);
        assert_eq!(hello["version"], "1.4.0");
        assert_eq!(
            hello["hosts"],
            json!(["date.nager.at", "calendar.portalder.gov"])
        );
        // B was never touched.
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM extension WHERE site_id = $1")
            .bind(t.b)
            .fetch_one(&t.db)
            .await
            .unwrap();
        assert_eq!(n, 0);
    })
    .await;
}

#[tokio::test]
async fn an_update_that_drops_a_section_in_use_is_blocked() {
    let t = two().await;
    let first = registry_dir(&[listed(fixture("hello.bext"))], None, &root());
    registry::with(Some(first), async {
        refreshed(&t).await;
        let (s, body) = install_api(&t, A, "hello", json!({"read_access": true})).await;
        assert_eq!(s, StatusCode::OK, "{body}");
    })
    .await;
    let (s, body) = t
        .send(
            "POST",
            A,
            "/api/v1/content",
            Some(
                json!({"type": "page", "path": "/hi", "values": {"title": "Hi"},
                        "sections": [{"type": "hello.greeting", "values": {"heading": "Hi"}}]}),
            ),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let without = variant(|m| {
        let at = m.find("[[section]]\nname = \"greeting\"").unwrap();
        let end = m[at..].find("[[section]]\nname = \"newest\"").unwrap() + at;
        version("2.0.0")(&format!("{}{}", &m[..at], &m[end..]))
    });
    let next = registry_dir(&[listed(without)], None, &root());
    registry::with(Some(next), async {
        refreshed(&t).await;
        let (_, body) = t.get(A, "/api/v1/extensions/updates").await;
        let row = v(&body)["updates"][0].clone();
        assert_eq!(
            row["blocked"],
            "This update removes the Greeting section, which 1 page still uses. Take it off that page first."
        );
        assert!(body.contains("Removes the Greeting section."));
        let (s, body) = t
            .send("POST", A, "/api/v1/extensions/hello/update", Some(json!({})))
            .await;
        assert_eq!(s, StatusCode::CONFLICT, "{body}");
        assert!(body.contains("\"blocked\""));
        let (_, e04) = t.get(A, "/admin/extend/updates").await;
        assert!(e04.contains("Can&#39;t update yet") || e04.contains("Can't update yet"));
        assert!(!e04.contains("value=\"hello\""), "no Update button");
    })
    .await;
}

async fn event(t: &Two, title: &str) -> (Uuid, String) {
    let (s, body) = t
        .send(
            "POST",
            A,
            "/api/v1/content",
            Some(
                json!({"type": "hello.event", "values": {"title": title, "starts": "2027-08-01"}}),
            ),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let b = v(&body);
    let id = b["id"].as_str().unwrap().to_owned();
    let (s, body) = t
        .send(
            "POST",
            A,
            &format!("/api/v1/content/{id}/transitions"),
            Some(json!({"action": "publish"})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    (
        id.parse().unwrap(),
        v(&body)["path"].as_str().unwrap_or("").to_owned(),
    )
}

#[tokio::test]
async fn remove_holds_everything_for_30_days_and_installing_again_brings_it_back() {
    let t = two().await;
    let pkg = base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        fixture("hello.bext"),
    );
    let install = || async {
        let (s, body) = t
            .send(
                "POST",
                A,
                "/api/v1/extensions",
                Some(json!({"package": pkg})),
            )
            .await;
        assert!(s.is_success(), "{body}");
    };
    install().await;
    let (id, path) = event(&t, "Picnic").await;
    let (s, _) = t.get(A, &path).await;
    assert_eq!(s, StatusCode::OK, "{path}");

    // E03-remove says what happens.
    let (_, dlg) = t.get(A, "/admin/extend/hello/remove").await;
    for want in [
        "What happens to your content",
        "1 Event comes off the site and is kept, hidden, for 30 days.",
        "The Upcoming events listing, 5 agent tools and 2 pages are removed.",
        "Install it again within 30 days and everything comes back. After that the Events are deleted for good.",
        "Turn it off instead: nothing is removed",
        "Keep it",
        "Remove Hello",
    ] {
        assert!(dlg.contains(want), "{want} missing");
    }
    let (s, _) = t.send_form(A, "/admin/extend/hello/remove", "").await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    let (_, e01) = t.get(A, "/admin/extend?done=removed").await;
    assert!(e01.contains("Install it again within 30 days to bring everything back."));
    assert!(!e01.contains("href=\"/admin/extend/hello\""));
    // Its types are out of Structure, listings and the New content picker for the hold.
    let (_, types) = t.get(A, "/api/v1/content-types").await;
    assert!(!types.contains("hello.event"), "{types}");
    let (_, structure) = t.get(A, "/admin/structure/content-types").await;
    assert!(!structure.contains("hello.event"));
    let (_, listings) = t.get(A, "/api/v1/listings").await;
    assert!(!listings.contains("hello.upcoming"), "{listings}");
    // The Available tab shows it, with when it was removed and how long it is kept.
    let (_, avail) = t.get(A, "/admin/extend/available").await;
    let today = chrono::Utc::now();
    let words = format!(
        "Removed {}. Its content is kept until {}.",
        today.format("%b %-d"),
        (today + chrono::Duration::days(30)).format("%b %-d")
    );
    assert!(avail.contains(&words), "{avail}");
    let (s, _) = t.get(A, "/api/v1/extensions/hello").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    // The event is off the site, not in the trash, and the trash doesn't empty it.
    let (s, _) = t.get(A, &path).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (_, trash) = t.get(A, "/api/v1/trash").await;
    assert!(!trash.contains("Picnic"), "{trash}");
    sqlx::query("UPDATE content_item SET trashed_at = now() - interval '40 days' WHERE id = $1")
        .bind(id)
        .execute(&t.db)
        .await
        .unwrap();
    crate::content::items::run_due(&t.db).await.unwrap();
    let held: Option<String> =
        sqlx::query_scalar("SELECT held_by_extension FROM content_item WHERE id = $1")
            .bind(id)
            .fetch_one(&t.db)
            .await
            .unwrap();
    assert_eq!(held.as_deref(), Some("hello"));

    // Installed again from the Available tab (from the package it kept): everything comes back.
    let (s, page) = t
        .send_form(A, "/admin/extend/available/hello/install", "version=1.3.0")
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{page}");
    let (s, page) = t
        .send_form(
            A,
            "/admin/extend/available/hello/install",
            "read=1&version=1.3.0",
        )
        .await;
    assert_eq!(s, StatusCode::SEE_OTHER, "{page}");
    let (_, types) = t.get(A, "/api/v1/content-types").await;
    assert!(types.contains("hello.event"));
    let (s, body) = t.get(A, "/api/v1/extensions/hello").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v(&body)["enabled"], true);
    let (s, _) = t.get(A, &format!("/api/v1/content/{id}")).await;
    assert_eq!(s, StatusCode::OK);
    let back: (Option<String>, bool) = sqlx::query_as(
        "SELECT held_by_extension, trashed_at IS NULL FROM content_item WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&t.db)
    .await
    .unwrap();
    assert_eq!(back, (None, true));

    // Removed again and left 30 days: deleted for good.
    let (s, _) = t.send("DELETE", A, "/api/v1/extensions/hello", None).await;
    assert_eq!(s, StatusCode::OK);
    super::sweep(&t.db).await.unwrap();
    let still: i64 = sqlx::query_scalar("SELECT count(*) FROM extension WHERE name = 'hello'")
        .fetch_one(&t.db)
        .await
        .unwrap();
    assert_eq!(still, 1, "kept within 30 days");
    sqlx::query(
        "UPDATE extension SET removed_at = now() - interval '31 days' WHERE removed_at IS NOT NULL",
    )
    .execute(&t.db)
    .await
    .unwrap();
    assert_eq!(super::sweep(&t.db).await.unwrap(), 1);
    for (q, want) in [
        ("SELECT count(*) FROM extension WHERE name = 'hello'", 0),
        (
            "SELECT count(*) FROM content_type WHERE machine_name = 'hello.event'",
            0,
        ),
        (
            "SELECT count(*) FROM listing WHERE machine_name = 'hello.upcoming'",
            0,
        ),
        (
            "SELECT count(*) FROM content_item WHERE title = 'Picnic'",
            0,
        ),
    ] {
        let n: i64 = sqlx::query_scalar(q).fetch_one(&t.db).await.unwrap();
        assert_eq!(n, want, "{q}");
    }
    let _ = B;
}
