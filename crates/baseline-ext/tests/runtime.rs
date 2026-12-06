//! The runtime against real WebAssembly: the sample extension (examples/ext-hello) and one that
//! misbehaves on purpose (examples/ext-lab). Both are prebuilt in tests/fixtures; rebuild them
//! with scripts/build-ext-fixtures.sh.
use baseline_ext::runtime::BoxFuture;
use baseline_ext::{
    ContentRead, ExtError, Grants, Item, Limits, NoContent, Package, RenderInput, Runtime,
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

const READ: Grants = Grants { content_read: true };

#[tokio::test]
async fn hello_draws_its_greeting() {
    let pkg = Package::read(&fixture("hello.bext")).unwrap();
    assert_eq!(pkg.manifest.extension.name, "hello");
    assert_eq!(pkg.samples.len(), 2);
    let rt = Runtime::new(None).unwrap();
    let ext = rt.load(&pkg.sha256, &pkg.wasm, READ).unwrap();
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
    rt.load(&pkg.sha256, &pkg.wasm, READ).unwrap();
    let files: Vec<_> = std::fs::read_dir(&dir).unwrap().collect();
    assert_eq!(files.len(), 1);
    let name = files[0].as_ref().unwrap().file_name();
    assert!(name.to_string_lossy().starts_with(&pkg.sha256));
    // A new process (a new runtime) loads the artefact instead of compiling: even with
    // bytes that are not the component, because the cache answers first.
    let rt2 = Runtime::new(Some(dir.clone())).unwrap();
    let ext = rt2.load(&pkg.sha256, b"\0asm\x01\0\0\0", READ).unwrap();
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
        rt.load(&pkg.sha256, b"\0asm\x01\0\0\0junk", READ)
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
    let ext = rt.load(&pkg.sha256, &pkg.wasm, READ).unwrap();
    rt.render(&ext, input(section, values), reader, Limits::RENDER)
        .await
}

#[tokio::test]
async fn limits_stop_a_misbehaving_extension() {
    let spin = lab("spin", "{}", Box::new(NoContent)).await.unwrap_err();
    assert_eq!(
        spin,
        ExtError::Trap("It took too long to draw the section and was stopped.".into())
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
        ExtError::Trap("It made more than 200 content reads and was stopped.".into())
    );
}

#[tokio::test]
async fn what_an_extension_draws_is_sanitised() {
    let raw = lab("nasty", "{}", Box::new(NoContent)).await.unwrap();
    assert!(raw.contains("<script>"));
    let clean = baseline_ext::sanitize::sanitize(&raw, "s-0123456789ab");
    assert_eq!(clean, "<p>Hello</p><img src=\"/media/cat.png\"><div></div>");
}
