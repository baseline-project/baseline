//! The runtime against real WebAssembly: the sample extension (examples/ext-hello) and one that
//! misbehaves on purpose (examples/ext-lab). Both are prebuilt in tests/fixtures; rebuild them
//! with scripts/build-ext-fixtures.sh.
use baseline_ext::runtime::BoxFuture;
use baseline_ext::{
    ContentRead, ExtError, Grants, Item, Limits, NoContent, Package, PageInput, RenderInput,
    Runtime,
};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// Found at run time: corgi's cache rejects build-time paths.
fn fixture(name: &str) -> Vec<u8> {
    let mut dir = std::env::var_os("CARGO_MANIFEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap());
    loop {
        for cand in [
            dir.join("tests/fixtures").join(name),
            dir.join("crates/baseline-ext/tests/fixtures").join(name),
        ] {
            if cand.is_file() {
                return std::fs::read(cand).unwrap();
            }
        }
        assert!(dir.pop(), "can't find the fixture {name}");
    }
}

fn input(section_type: &str, values: &str) -> RenderInput {
    RenderInput {
        section_type: section_type.into(),
        section_id: "0193a000-0000-7000-8000-000000000001".into(),
        values: values.into(),
        lang: "en".into(),
    }
}

const READ: Grants = Grants {
    content_read: true,
    content_write: false,
    http: false,
};
/// What hello asks for: reading pages and events, making drafts.
const HELLO: Grants = Grants {
    content_read: true,
    content_write: true,
    http: true,
};
/// What lab asks for: reading pages, and example.org.
const LAB: Grants = Grants {
    content_read: true,
    content_write: false,
    http: true,
};

#[tokio::test]
async fn hello_draws_its_greeting() {
    let pkg = Package::read(&fixture("hello.bext")).unwrap();
    assert_eq!(pkg.manifest.extension.name, "hello");
    assert_eq!(pkg.samples.len(), 2);
    let rt = Runtime::new(None).unwrap();
    let ext = rt.load(&pkg.sha256, &pkg.wasm, HELLO).unwrap();
    let out = rt
        .render(
            &ext,
            input(
                "greeting",
                r#"{"heading":"Hi <there>","message":"Welcome"}"#,
            ),
            Box::new(NoContent),
            Limits::RENDER,
        )
        .await
        .unwrap();
    assert_eq!(
        out,
        "<section aria-labelledby=\"heading\">\n<h2 id=\"heading\">Hi &lt;there&gt;</h2>\n<p>Welcome</p>\n</section>\n"
    );
    let err = rt
        .render(
            &ext,
            input("nope", "{}"),
            Box::new(NoContent),
            Limits::RENDER,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, ExtError::Guest(_)), "{err:?}");
    assert!(!err.is_trap());
}

#[tokio::test]
async fn compiled_artefacts_are_kept_and_reused() {
    let dir = std::env::temp_dir().join(format!("bl-ext-cache-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let pkg = Package::read(&fixture("hello.bext")).unwrap();
    let rt = Runtime::new(Some(dir.clone())).unwrap();
    rt.load(&pkg.sha256, &pkg.wasm, HELLO).unwrap();
    let files: Vec<_> = std::fs::read_dir(&dir).unwrap().collect();
    assert_eq!(files.len(), 1);
    let name = files[0].as_ref().unwrap().file_name();
    assert!(name.to_string_lossy().starts_with(&pkg.sha256));
    // A new process (a new runtime) loads the artefact instead of compiling: even with
    // bytes that are not the component, because the cache answers first.
    let rt2 = Runtime::new(Some(dir.clone())).unwrap();
    let ext = rt2.load(&pkg.sha256, b"\0asm\x01\0\0\0", HELLO).unwrap();
    let out = rt2
        .render(
            &ext,
            input("greeting", r#"{"heading":"Cached"}"#),
            Box::new(NoContent),
            Limits::RENDER,
        )
        .await
        .unwrap();
    assert!(out.contains("Cached"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_import_the_manifest_does_not_grant_is_refused_at_link_time() {
    let pkg = Package::read(&fixture("lab.bext")).unwrap();
    let rt = Runtime::new(None).unwrap();
    let err = rt
        .load(&pkg.sha256, &pkg.wasm, Grants::default())
        .err()
        .unwrap();
    assert!(matches!(err, ExtError::Link(_)), "{err:?}");
    assert!(err.to_string().contains("read = [...]"), "{err}");
    assert!(matches!(
        rt.load(&pkg.sha256, b"\0asm\x01\0\0\0junk", LAB)
            .err()
            .unwrap(),
        ExtError::Invalid(_)
    ));
}

async fn lab(
    section: &str,
    values: &str,
    reader: Box<dyn ContentRead>,
) -> Result<String, ExtError> {
    let pkg = Package::read(&fixture("lab.bext")).unwrap();
    let rt = Runtime::global();
    let ext = rt.load(&pkg.sha256, &pkg.wasm, LAB).unwrap();
    rt.render(&ext, input(section, values), reader, Limits::RENDER)
        .await
}

#[tokio::test]
async fn limits_stop_a_misbehaving_extension() {
    let spin = lab("spin", "{}", Box::new(NoContent)).await.unwrap_err();
    assert_eq!(
        spin,
        ExtError::Trap("It took too long and was stopped.".into())
    );
    assert!(spin.is_trap());
    let hog = lab("hog", "{}", Box::new(NoContent)).await.unwrap_err();
    assert_eq!(
        hog,
        ExtError::Trap("It used more than 32 MB of memory and was stopped.".into()),
    );
    let huge = lab("huge", "{}", Box::new(NoContent)).await.unwrap_err();
    assert_eq!(huge, ExtError::TooLarge(256));
    let refuse = lab("refuse", "{}", Box::new(NoContent)).await.unwrap_err();
    assert_eq!(refuse, ExtError::Guest("no values to draw".into()));
    // The sandbox is fresh every call: after all that, a good call works.
    let ok = lab("reader", "{}", Box::new(NoContent)).await.unwrap();
    assert_eq!(ok, "<ul></ul>");
}

/// Answers reads from a list and records them.
struct Fake {
    items: Vec<Item>,
    asked: Arc<Mutex<Vec<String>>>,
}

impl ContentRead for Fake {
    fn get(&mut self, id: String) -> BoxFuture<'_, Option<Item>> {
        self.asked.lock().unwrap().push(format!("get {id}"));
        let hit = self.items.iter().find(|i| i.id == id).cloned();
        Box::pin(async move { hit })
    }
    fn list(&mut self, type_name: String, limit: u32) -> BoxFuture<'_, Vec<Item>> {
        self.asked
            .lock()
            .unwrap()
            .push(format!("list {type_name} {limit}"));
        let items = self.items.clone();
        Box::pin(async move { items })
    }
}

#[tokio::test]
async fn content_reads_go_through_the_host() {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let item = Item {
        id: "a1".into(),
        type_name: "page".into(),
        title: "Council <minutes>".into(),
        path: "/council".into(),
        values: "{}".into(),
        published_at: "2026-12-01T00:00:00Z".into(),
    };
    let out = lab(
        "reader",
        r#"{"id":"a1"}"#,
        Box::new(Fake {
            items: vec![item],
            asked: asked.clone(),
        }),
    )
    .await
    .unwrap();
    assert_eq!(
        out,
        "<ul><li id=\"one\">Council &lt;minutes&gt;</li><li>Council &lt;minutes&gt;</li></ul>"
    );
    assert_eq!(*asked.lock().unwrap(), vec!["get a1", "list page 5"]);

    let many = lab(
        "reader",
        r#"{"many":true}"#,
        Box::new(Fake {
            items: vec![],
            asked: Arc::new(Mutex::new(Vec::new())),
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(
        many,
        ExtError::Trap("It made more than 200 content reads or writes and was stopped.".into())
    );
}

#[tokio::test]
async fn what_an_extension_draws_is_sanitised() {
    let raw = lab("nasty", "{}", Box::new(NoContent)).await.unwrap();
    assert!(raw.contains("<script>"));
    let clean = baseline_ext::sanitize::sanitize(&raw, "s-0123456789ab");
    assert_eq!(clean, "<p>Hello</p><img src=\"/media/cat.png\"><div></div>");
}

#[tokio::test]
async fn a_1_0_extension_still_runs_on_a_1_1_host() {
    let pkg = Package::read(&fixture("hello-1.0.bext")).unwrap();
    assert_eq!(pkg.manifest.extension.api, "1.0");
    let rt = Runtime::new(None).unwrap();
    let ext = rt.load(&pkg.sha256, &pkg.wasm, READ).unwrap();
    assert_eq!(ext.exports(), vec!["section"]);
    let out = rt
        .render(
            &ext,
            input("greeting", r#"{"heading":"Still here"}"#),
            Box::new(NoContent),
            Limits::RENDER,
        )
        .await
        .unwrap();
    assert!(out.contains("Still here"));
    let err = rt
        .call_tool(&ext, "x", "{}".into(), Box::new(NoContent), Limits::TOOL)
        .await
        .unwrap_err();
    assert_eq!(err, ExtError::Missing("tools"));
}

/// Records drafts, answers settings.
struct Writer {
    drafts: Arc<Mutex<Vec<(String, String, String)>>>,
    settings: String,
}

impl ContentRead for Writer {
    fn get(&mut self, _id: String) -> BoxFuture<'_, Option<Item>> {
        Box::pin(async { None })
    }
    fn list(&mut self, _t: String, _l: u32) -> BoxFuture<'_, Vec<Item>> {
        Box::pin(async { Vec::new() })
    }
    fn create_draft(
        &mut self,
        t: String,
        title: String,
        values: String,
    ) -> BoxFuture<'_, Result<String, String>> {
        self.drafts.lock().unwrap().push((t, title, values));
        Box::pin(async { Ok("new-id".to_owned()) })
    }
    fn settings(&mut self) -> BoxFuture<'_, String> {
        let s = self.settings.clone();
        Box::pin(async move { s })
    }
}

#[tokio::test]
async fn hello_1_1_tools_hooks_fields_and_settings() {
    let pkg = Package::read(&fixture("hello.bext")).unwrap();
    assert_eq!(pkg.manifest.extension.api, "1.3");
    assert_eq!(pkg.manifest.tools.len(), 5);
    let rt = Runtime::global();
    let ext = rt.load(&pkg.sha256, &pkg.wasm, HELLO).unwrap();
    assert_eq!(
        ext.exports(),
        vec!["section", "tools", "hooks", "fields", "jobs", "pages"]
    );
    let drafts = Arc::new(Mutex::new(Vec::new()));
    let host = || {
        Box::new(Writer {
            drafts: drafts.clone(),
            settings: r#"{"sign_off":"The Port Alder team"}"#.into(),
        })
    };
    // A tool that writes.
    let out = rt
        .call_tool(
            &ext,
            "draft_event",
            r#"{"title":"Budget hearing","starts":"2027-01-12"}"#.into(),
            host(),
            Limits::TOOL,
        )
        .await
        .unwrap();
    assert_eq!(out, r#"{"id":"new-id","status":"draft"}"#);
    assert_eq!(drafts.lock().unwrap()[0].0, "event");
    // Settings reach a section.
    let html = rt
        .render(
            &ext,
            input("greeting", r#"{"heading":"Hi"}"#),
            host(),
            Limits::RENDER,
        )
        .await
        .unwrap();
    assert!(html.contains("<p>The Port Alder team</p>"), "{html}");
    // The save check and the field type's checks.
    let problems = rt
        .check(&ext, "event", "Picnic TBD", "{}".into(), Limits::CHECK)
        .await
        .unwrap();
    assert_eq!(problems[0].0, "title");
    assert!(
        rt.check(&ext, "event", "Picnic", "{}".into(), Limits::CHECK)
            .await
            .unwrap()
            .is_empty()
    );
    let bad = rt
        .validate_field(
            &ext,
            "location",
            r#"{"address":"Hall","lat":1.5,"lng":null}"#.into(),
            Limits::CHECK,
        )
        .await
        .unwrap();
    assert_eq!(bad.len(), 1);
    let shown = rt
        .display_field(
            &ext,
            "location",
            r#"{"address":"Town hall","lat":48.1,"lng":-123.4}"#.into(),
            "en".into(),
            Box::new(NoContent),
            Limits::RENDER,
        )
        .await
        .unwrap();
    assert!(shown.contains("See Town hall on a map"), "{shown}");
    // After publish: a draft announcement.
    rt.after_publish(
        &ext,
        Item {
            id: "e1".into(),
            type_name: "event".into(),
            title: "Picnic".into(),
            ..Item::default()
        },
        host(),
        Limits::JOB,
    )
    .await
    .unwrap();
    assert_eq!(drafts.lock().unwrap()[1].1, "Coming up: Picnic");
}

#[tokio::test]
async fn a_1_1_extension_still_runs_on_a_1_2_host() {
    let pkg = Package::read(&fixture("hello-1.1.bext")).unwrap();
    assert_eq!(pkg.manifest.extension.api, "1.1");
    let rt = Runtime::new(None).unwrap();
    let grants = Grants::of(&pkg.manifest);
    assert!(!grants.http);
    let ext = rt.load(&pkg.sha256, &pkg.wasm, grants).unwrap();
    assert_eq!(ext.exports(), vec!["section", "tools", "hooks", "fields"]);
    let err = rt
        .run_job(&ext, "x", Box::new(NoContent), Limits::JOB)
        .await
        .unwrap_err();
    assert_eq!(err, ExtError::Missing("jobs"));
}

#[tokio::test]
async fn the_network_is_linked_only_when_hosts_are_named() {
    let pkg = Package::read(&fixture("hello.bext")).unwrap();
    let rt = Runtime::new(None).unwrap();
    let no_http = Grants {
        http: false,
        ..HELLO
    };
    let err = rt.load(&pkg.sha256, &pkg.wasm, no_http).err().unwrap();
    assert!(err.to_string().contains("http = [...]"), "{err}");
    // Without a host that answers, a job's request is refused, never sent.
    let ext = rt.load(&pkg.sha256, &pkg.wasm, HELLO).unwrap();
    let err = rt
        .run_job(&ext, "holidays", Box::new(NoContent), Limits::JOB)
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("network can't be reached"),
        "{err}"
    );
}

/// Two published events, one with a place; the store says nothing was sent.
struct Events;

impl ContentRead for Events {
    fn get(&mut self, id: String) -> BoxFuture<'_, Option<Item>> {
        Box::pin(async move { (id == "e1").then(|| event("e1", "Picnic", "2027-01-12", "")) })
    }
    fn list(&mut self, t: String, _l: u32) -> BoxFuture<'_, Vec<Item>> {
        Box::pin(async move {
            if t != "event" {
                return Vec::new();
            }
            vec![
                event("e2", "Budget hearing", "2027-01-20", "Town hall"),
                event("e1", "Picnic", "2027-01-12", ""),
            ]
        })
    }
}

fn event(id: &str, title: &str, starts: &str, place: &str) -> Item {
    Item {
        id: id.into(),
        type_name: "hello.event".into(),
        title: title.into(),
        values: serde_json::json!({"starts": starts, "place__address": place}).to_string(),
        ..Item::default()
    }
}

fn page(name: &str) -> PageInput {
    PageInput {
        page: name.into(),
        page_number: 1,
        page_size: 10,
        values: "{}".into(),
        ..PageInput::default()
    }
}

#[tokio::test]
async fn hello_hands_over_rows_and_choices_for_its_pages() {
    let pkg = Package::read(&fixture("hello.bext")).unwrap();
    assert_eq!(pkg.manifest.pages.len(), 3);
    let rt = Runtime::new(None).unwrap();
    let ext = rt.load(&pkg.sha256, &pkg.wasm, HELLO).unwrap();
    let out = rt
        .load_page(&ext, page("reminders"), Box::new(Events), Limits::PAGE)
        .await
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["total"], 2);
    // Soonest first, with the kit's marks.
    assert_eq!(v["rows"][0]["cells"]["event"]["text"], "Picnic");
    assert_eq!(v["rows"][0]["cells"]["reminder"]["mark"], "warning");
    assert_eq!(v["rows"][1]["cells"]["reminder"]["mark"], "off");
    assert_eq!(v["counts"]["reminder"]["sent"], 0);
    // A filter the host passes on.
    let sent = PageInput {
        filters: vec![("reminder".into(), "sent".into())],
        ..page("reminders")
    };
    let out = rt
        .load_page(&ext, sent, Box::new(Events), Limits::PAGE)
        .await
        .unwrap();
    assert!(out.contains("\"total\":0"), "{out}");
    // A form: the choices and a notice for the chosen event.
    let out = rt
        .load_page(&ext, page("remind"), Box::new(Events), Limits::PAGE)
        .await
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["choices"]["event"].as_array().unwrap().len(), 2);
    assert_eq!(v["values"]["event"], "e2");
    let picnic = PageInput {
        values: r#"{"event":"e1"}"#.into(),
        ..page("remind")
    };
    let out = rt
        .load_page(&ext, picnic, Box::new(Events), Limits::PAGE)
        .await
        .unwrap();
    assert!(out.contains("Picnic has no place yet"), "{out}");
    let err = rt
        .load_page(&ext, page("nosuch"), Box::new(Events), Limits::PAGE)
        .await
        .unwrap_err();
    assert!(matches!(err, ExtError::Guest(_)), "{err}");
}

#[tokio::test]
async fn a_page_that_spins_is_stopped() {
    let pkg = Package::read(&fixture("lab.bext")).unwrap();
    let rt = Runtime::new(None).unwrap();
    let ext = rt.load(&pkg.sha256, &pkg.wasm, LAB).unwrap();
    let t = std::time::Instant::now();
    let err = rt
        .load_page(&ext, page("spin"), Box::new(NoContent), Limits::PAGE)
        .await
        .unwrap_err();
    assert!(err.is_trap(), "{err}");
    assert!(
        t.elapsed() < baseline_ext::runtime::PAGE_DEADLINE,
        "{:?}",
        t.elapsed()
    );
}

#[tokio::test]
async fn a_1_2_extension_still_runs_on_a_1_3_host() {
    let pkg = Package::read(&fixture("hello-1.2.bext")).unwrap();
    assert_eq!(pkg.manifest.extension.api, "1.2");
    let rt = Runtime::new(None).unwrap();
    let ext = rt
        .load(&pkg.sha256, &pkg.wasm, Grants::of(&pkg.manifest))
        .unwrap();
    assert_eq!(
        ext.exports(),
        vec!["section", "tools", "hooks", "fields", "jobs"]
    );
    let err = rt
        .load_page(&ext, page("reminders"), Box::new(NoContent), Limits::PAGE)
        .await
        .unwrap_err();
    assert_eq!(err, ExtError::Missing("pages"));
}
