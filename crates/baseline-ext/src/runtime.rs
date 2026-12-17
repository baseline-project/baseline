//! Running extensions: one engine, a precompile cache, and a fresh sandbox for every call.
//!
//! - **Compile once.** [`Runtime::load`] compiles a package's component with Cranelift (a few
//!   milliseconds) and writes the artefact to the cache folder, named by the package's sha256 and
//!   the engine's compatibility hash; a later process loads it in about 0.1 ms. Loaded
//!   components are kept in memory by (sha256, grants).
//! - **Link what is granted.** The linker gets `content-read` only when the manifest grants
//!   reading. A component that imports anything the linker lacks fails to link, at install.
//! - **A fresh store per call.** Nothing carries over between calls, sites or pages. Each call
//!   gets [`Limits`]: fuel (instructions), linear memory, output bytes and host calls. Running
//!   past any of them traps and the call fails; it never hangs the server.
//!
//! The cache folder is `BASELINE_EXT_CACHE` (default: `baseline-ext-cache` in the system's
//! temporary folder). Artefacts in it are loaded as trusted machine code, so it must be writable
//! only by the server.
use crate::API_MAJOR;
use std::collections::HashMap;
use std::future::Future;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, LazyLock, Mutex};
use wasmtime::component::{Component, Linker};
use wasmtime::{Config, Engine, Store, StoreLimits, StoreLimitsBuilder, Trap};

mod bindings {
    wasmtime::component::bindgen!({
        world: "extension",
        path: "../baseline-ext-sdk/wit",
        imports: { default: async | trappable },
        exports: { default: async },
    });
}

use bindings::baseline::ext::{content_read, content_write, http, kv, settings, types};
use bindings::exports::baseline::ext::{fields, hooks, jobs, pages, section, tools};

/// What one call may use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Roughly, WebAssembly instructions.
    pub fuel: u64,
    /// Linear memory, in bytes.
    pub memory: usize,
    /// The largest result, in bytes.
    pub output: usize,
    /// Calls into the host (content reads).
    pub host_calls: u32,
}

impl Limits {
    /// Drawing a section: a render takes about 25,000 fuel, so this is thousands of times more
    /// than a normal one needs, and still a few tens of milliseconds at most.
    pub const RENDER: Limits = Limits {
        fuel: 200_000_000,
        memory: 32 << 20,
        output: 256 << 10,
        host_calls: 200,
    };

    /// Checking a save (hooks and field types): a few milliseconds, no I/O.
    pub const CHECK: Limits = Limits {
        fuel: 5_000_000,
        memory: 16 << 20,
        output: 64 << 10,
        host_calls: 0,
    };

    /// A tool: up to about two seconds.
    pub const TOOL: Limits = Limits {
        fuel: 4_000_000_000,
        memory: 64 << 20,
        output: 1 << 20,
        host_calls: 500,
    };

    /// Loading an admin page's data while a person waits (API 1.3): a fraction of a second.
    /// The server also stops waiting after [`PAGE_DEADLINE`].
    pub const PAGE: Limits = Limits {
        fuel: 500_000_000,
        memory: 32 << 20,
        output: 512 << 10,
        host_calls: 200,
    };

    /// A background job (after publish): up to about thirty seconds.
    pub const JOB: Limits = Limits {
        fuel: 60_000_000_000,
        memory: 64 << 20,
        output: 1 << 20,
        host_calls: 2_000,
    };
}

/// How long a person waits for an extension's page data before "This page could not be shown".
pub const PAGE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(2);

/// What an admin page asks the extension for (`baseline:ext/pages.page-input`, API 1.3).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PageInput {
    pub page: String,
    pub id: String,
    pub filters: Vec<(String, String)>,
    pub page_number: u32,
    pub page_size: u32,
    /// A JSON object.
    pub values: String,
}

/// A content item as the host hands it to the guest (`baseline:ext/types.item`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Item {
    pub id: String,
    pub type_name: String,
    pub title: String,
    pub path: String,
    /// Field values, as a JSON object.
    pub values: String,
    pub published_at: String,
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// An outbound request (`baseline:ext/http`, API 1.2).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HttpRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// Its response.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// The host's side of the imports: the server answers from the site's published content,
/// makes drafts where a call may write, and records what was read.
pub trait ContentRead: Send {
    fn get(&mut self, id: String) -> BoxFuture<'_, Option<Item>>;
    fn list(&mut self, type_name: String, limit: u32) -> BoxFuture<'_, Vec<Item>>;
    /// `content-write.create-draft`. Refused unless the call may write.
    fn create_draft(
        &mut self,
        _type_name: String,
        _title: String,
        _values: String,
    ) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async { Err("Nothing can be written here.".to_owned()) })
    }
    /// `settings.get`: the extension's settings on this site, a JSON object.
    fn settings(&mut self) -> BoxFuture<'_, String> {
        Box::pin(async { "{}".to_owned() })
    }
    /// `http.fetch` (API 1.2). Refused unless the call may reach the network.
    fn fetch(&mut self, _req: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, String>> {
        Box::pin(async {
            Err("The network can't be reached here: only tools, hooks and jobs may.".to_owned())
        })
    }
    /// `kv.get` (API 1.2).
    fn kv_get(&mut self, _key: String) -> BoxFuture<'_, Option<String>> {
        Box::pin(async { None })
    }
    /// `kv.set`. Refused unless the call may write.
    fn kv_set(&mut self, _key: String, _value: String) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async {
            Err("Nothing can be stored here: only tools, hooks and jobs may.".to_owned())
        })
    }
    /// `kv.delete`. Refused unless the call may write.
    fn kv_delete(&mut self, _key: String) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async {
            Err("Nothing can be stored here: only tools, hooks and jobs may.".to_owned())
        })
    }
    /// `kv.keys`.
    fn kv_keys(&mut self, _prefix: String) -> BoxFuture<'_, Vec<String>> {
        Box::pin(async { Vec::new() })
    }
}

/// Reads nothing: for calls with no content (install-time sample checks).
pub struct NoContent;

impl ContentRead for NoContent {
    fn get(&mut self, _id: String) -> BoxFuture<'_, Option<Item>> {
        Box::pin(async { None })
    }
    fn list(&mut self, _t: String, _l: u32) -> BoxFuture<'_, Vec<Item>> {
        Box::pin(async { Vec::new() })
    }
}

/// Host interfaces the manifest grants.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Grants {
    pub content_read: bool,
    pub content_write: bool,
    /// `http = [...]` (API 1.2).
    pub http: bool,
}

impl Grants {
    /// What a manifest's `[access]` grants.
    pub fn of(m: &crate::Manifest) -> Grants {
        Grants {
            content_read: !m.access.read.is_empty(),
            content_write: !m.access.write.is_empty(),
            http: !m.access.http.is_empty(),
        }
    }
}

/// What a section asks to draw.
#[derive(Clone, Debug, Default)]
pub struct RenderInput {
    pub section_type: String,
    pub section_id: String,
    pub values: String,
    pub lang: String,
}

/// Why a call failed.
#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum ExtError {
    /// The component could not be compiled or is not a `baseline:ext@1` extension.
    #[error("{0}")]
    Invalid(String),
    /// It imports something its manifest does not grant.
    #[error("{0}")]
    Link(String),
    /// It ran past a limit or crashed.
    #[error("{0}")]
    Trap(String),
    /// It returned an error of its own.
    #[error("The extension refused: {0}")]
    Guest(String),
    /// It doesn't export what was asked for (a 1.0 extension has no tools, hooks or fields).
    #[error("This extension has no {0}.")]
    Missing(&'static str),
    /// Its output was larger than allowed.
    #[error("The extension drew more than {0} KB.")]
    TooLarge(usize),
}

impl ExtError {
    /// Counts towards turning the extension off (a crash or a limit, not its own refusal).
    pub fn is_trap(&self) -> bool {
        matches!(self, ExtError::Trap(_) | ExtError::TooLarge(_))
    }
}

struct Ctx {
    limits: StoreLimits,
    reader: Box<dyn ContentRead>,
    calls: u32,
    max_calls: u32,
}

impl Ctx {
    fn count(&mut self) -> wasmtime::Result<()> {
        self.calls += 1;
        if self.calls > self.max_calls {
            return Err(wasmtime::format_err!(
                "made more than {} content reads",
                self.max_calls
            ));
        }
        Ok(())
    }
}

impl From<Item> for types::Item {
    fn from(i: Item) -> Self {
        types::Item {
            id: i.id,
            type_name: i.type_name,
            title: i.title,
            path: i.path,
            values: i.values,
            published_at: i.published_at,
        }
    }
}

impl types::Host for Ctx {}

impl content_write::Host for Ctx {
    async fn create_draft(
        &mut self,
        type_name: String,
        title: String,
        values: String,
    ) -> wasmtime::Result<Result<String, String>> {
        self.count()?;
        Ok(self.reader.create_draft(type_name, title, values).await)
    }
}

impl http::Host for Ctx {
    async fn fetch(
        &mut self,
        req: http::Request,
    ) -> wasmtime::Result<Result<http::Response, String>> {
        self.count()?;
        let out = self
            .reader
            .fetch(HttpRequest {
                method: req.method,
                url: req.url,
                headers: req.headers,
                body: req.body,
            })
            .await;
        Ok(out.map(|r| http::Response {
            status: r.status,
            headers: r.headers,
            body: r.body,
        }))
    }
}

impl kv::Host for Ctx {
    async fn get(&mut self, key: String) -> wasmtime::Result<Option<String>> {
        self.count()?;
        Ok(self.reader.kv_get(key).await)
    }
    async fn set(&mut self, key: String, value: String) -> wasmtime::Result<Result<(), String>> {
        self.count()?;
        Ok(self.reader.kv_set(key, value).await)
    }
    async fn delete(&mut self, key: String) -> wasmtime::Result<Result<(), String>> {
        self.count()?;
        Ok(self.reader.kv_delete(key).await)
    }
    async fn keys(&mut self, prefix: String) -> wasmtime::Result<Vec<String>> {
        self.count()?;
        Ok(self.reader.kv_keys(prefix).await)
    }
}

impl settings::Host for Ctx {
    async fn get(&mut self) -> wasmtime::Result<String> {
        Ok(self.reader.settings().await)
    }
}

impl content_read::Host for Ctx {
    async fn get(&mut self, id: String) -> wasmtime::Result<Option<types::Item>> {
        self.count()?;
        Ok(self.reader.get(id).await.map(Into::into))
    }

    async fn list(&mut self, type_name: String, limit: u32) -> wasmtime::Result<Vec<types::Item>> {
        self.count()?;
        let items = self.reader.list(type_name, limit.min(50)).await;
        Ok(items.into_iter().take(50).map(Into::into).collect())
    }
}

/// A compiled, linked extension, ready to instantiate.
pub struct Loaded {
    pub sha256: String,
    pub grants: Grants,
    pre: wasmtime::component::InstancePre<Ctx>,
    section: Option<section::GuestIndices>,
    tools: Option<tools::GuestIndices>,
    hooks: Option<hooks::GuestIndices>,
    fields: Option<fields::GuestIndices>,
    jobs: Option<jobs::GuestIndices>,
    pages: Option<pages::GuestIndices>,
}

impl Loaded {
    /// What the component exports, of `section`, `tools`, `hooks` and `fields`.
    pub fn exports(&self) -> Vec<&'static str> {
        let mut v = Vec::new();
        if self.section.is_some() {
            v.push("section");
        }
        if self.tools.is_some() {
            v.push("tools");
        }
        if self.hooks.is_some() {
            v.push("hooks");
        }
        if self.fields.is_some() {
            v.push("fields");
        }
        if self.jobs.is_some() {
            v.push("jobs");
        }
        if self.pages.is_some() {
            v.push("pages");
        }
        v
    }
}

/// The engine and its caches. One per process ([`Runtime::global`]).
pub struct Runtime {
    engine: Engine,
    cache_dir: Option<PathBuf>,
    loaded: Mutex<HashMap<(String, Grants), Arc<Loaded>>>,
}

static GLOBAL: LazyLock<Runtime> = LazyLock::new(|| {
    let dir = std::env::var_os("BASELINE_EXT_CACHE")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("baseline-ext-cache"));
    Runtime::new(Some(dir)).expect("the WebAssembly engine starts")
});

impl Runtime {
    /// A runtime that keeps compiled artefacts in `cache_dir` (or only in memory).
    pub fn new(cache_dir: Option<PathBuf>) -> Result<Runtime, ExtError> {
        let mut c = Config::new();
        c.wasm_component_model(true);
        c.consume_fuel(true);
        let engine = Engine::new(&c).map_err(|e| ExtError::Invalid(e.to_string()))?;
        Ok(Runtime {
            engine,
            cache_dir,
            loaded: Mutex::new(HashMap::new()),
        })
    }

    /// The process's runtime.
    pub fn global() -> &'static Runtime {
        &GLOBAL
    }

    fn compat(&self) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.engine.precompile_compatibility_hash().hash(&mut h);
        API_MAJOR.hash(&mut h);
        h.finish()
    }

    /// Already loaded in this process.
    pub fn cached(&self, sha256: &str, grants: Grants) -> Option<Arc<Loaded>> {
        self.loaded
            .lock()
            .ok()?
            .get(&(sha256.to_owned(), grants))
            .cloned()
    }

    /// Compiles (or loads from the precompile cache) and links a package's component.
    /// `wasm` may be a component or a core module carrying its component type.
    pub fn load(&self, sha256: &str, wasm: &[u8], grants: Grants) -> Result<Arc<Loaded>, ExtError> {
        if let Some(l) = self.cached(sha256, grants) {
            return Ok(l);
        }
        let component = self.compile(sha256, wasm)?;
        let mut linker: Linker<Ctx> = Linker::new(&self.engine);
        settings::add_to_linker::<Ctx, wasmtime::component::HasSelf<Ctx>>(&mut linker, |c| c)
            .map_err(|e| ExtError::Invalid(e.to_string()))?;
        kv::add_to_linker::<Ctx, wasmtime::component::HasSelf<Ctx>>(&mut linker, |c| c)
            .map_err(|e| ExtError::Invalid(e.to_string()))?;
        if grants.http {
            http::add_to_linker::<Ctx, wasmtime::component::HasSelf<Ctx>>(&mut linker, |c| c)
                .map_err(|e| ExtError::Invalid(e.to_string()))?;
        }
        if grants.content_write {
            content_write::add_to_linker::<Ctx, wasmtime::component::HasSelf<Ctx>>(
                &mut linker,
                |c| c,
            )
            .map_err(|e| ExtError::Invalid(e.to_string()))?;
        }
        if grants.content_read {
            types::add_to_linker::<Ctx, wasmtime::component::HasSelf<Ctx>>(&mut linker, |c| c)
                .map_err(|e| ExtError::Invalid(e.to_string()))?;
            content_read::add_to_linker::<Ctx, wasmtime::component::HasSelf<Ctx>>(
                &mut linker,
                |c| c,
            )
            .map_err(|e| ExtError::Invalid(e.to_string()))?;
        }
        let pre = linker.instantiate_pre(&component).map_err(|e| {
            let msg = format!("{e:#}");
            if msg.contains("content-read") {
                ExtError::Link(
                    "It reads content, but its manifest does not ask to: add read = [...] under [access].".into(),
                )
            } else if msg.contains("baseline:ext/http") {
                ExtError::Link(
                    "It reaches the network, but its manifest names no hosts: add http = [...] under [access].".into(),
                )
            } else if msg.contains("content-write") {
                ExtError::Link(
                    "It makes content, but its manifest does not ask to: add write = [...] under [access].".into(),
                )
            } else {
                ExtError::Link(format!(
                    "It asks for something this Baseline does not offer ({}).",
                    first_line(&msg)
                ))
            }
        })?;
        let section = section::GuestIndices::new(&pre).ok();
        let tools = tools::GuestIndices::new(&pre).ok();
        let hooks = hooks::GuestIndices::new(&pre).ok();
        let fields = fields::GuestIndices::new(&pre).ok();
        let jobs = jobs::GuestIndices::new(&pre).ok();
        let pages = pages::GuestIndices::new(&pre).ok();
        if section.is_none()
            && tools.is_none()
            && hooks.is_none()
            && fields.is_none()
            && jobs.is_none()
            && pages.is_none()
        {
            return Err(ExtError::Invalid(
                "It is not a Baseline extension: it exports none of baseline:ext@1's interfaces."
                    .into(),
            ));
        }
        let loaded = Arc::new(Loaded {
            sha256: sha256.to_owned(),
            grants,
            pre,
            section,
            tools,
            hooks,
            fields,
            jobs,
            pages,
        });
        if let Ok(mut m) = self.loaded.lock() {
            m.insert((sha256.to_owned(), grants), loaded.clone());
        }
        Ok(loaded)
    }

    /// Forgets loaded components (after a package is removed).
    pub fn forget(&self, sha256: &str) {
        if let Ok(mut m) = self.loaded.lock() {
            m.retain(|(s, _), _| s != sha256);
        }
    }

    fn compile(&self, sha256: &str, wasm: &[u8]) -> Result<Component, ExtError> {
        let sha_ok = sha256.len() == 64 && sha256.bytes().all(|b| b.is_ascii_hexdigit());
        let path = self
            .cache_dir
            .as_ref()
            .filter(|_| sha_ok)
            .map(|d| d.join(format!("{sha256}-{:016x}.cwasm", self.compat())));
        if let Some(p) = &path
            && p.is_file()
        {
            // SAFETY: the cache folder holds only artefacts this server wrote with this engine
            // configuration (the file name carries its compatibility hash), and it must be
            // writable only by the server (see the module docs).
            match unsafe { Component::deserialize_file(&self.engine, p) } {
                Ok(c) => return Ok(c),
                Err(e) => {
                    tracing::warn!(error = %e, path = %p.display(), "extensions: cached artefact unreadable; compiling again")
                }
            }
        }
        let bytes = componentize(wasm)?;
        let component = Component::new(&self.engine, &bytes).map_err(|e| {
            ExtError::Invalid(format!(
                "The component does not compile: {}",
                first_line(&format!("{e:#}"))
            ))
        })?;
        if let Some(p) = &path
            && let Ok(art) = component.serialize()
        {
            let write = || -> std::io::Result<()> {
                if let Some(dir) = p.parent() {
                    std::fs::create_dir_all(dir)?;
                }
                let tmp = p.with_extension(format!("tmp{}", std::process::id()));
                std::fs::write(&tmp, &art)?;
                std::fs::rename(&tmp, p)
            };
            if let Err(e) = write() {
                tracing::warn!(error = %e, "extensions: could not keep the compiled artefact");
            }
        }
        Ok(component)
    }

    /// A fresh sandbox with `limits`, instantiated.
    async fn start(
        &self,
        loaded: &Loaded,
        reader: Box<dyn ContentRead>,
        limits: &Limits,
    ) -> Result<(Store<Ctx>, wasmtime::component::Instance), ExtError> {
        let mut store = Store::new(
            &self.engine,
            Ctx {
                limits: StoreLimitsBuilder::new()
                    .memory_size(limits.memory)
                    .instances(8)
                    .tables(16)
                    // A table is the host's memory, outside `memory_size`: without a limit a
                    // guest could grow one to billions of entries.
                    .table_elements(100_000)
                    .memories(4)
                    .trap_on_grow_failure(true)
                    .build(),
                reader,
                calls: 0,
                max_calls: limits.host_calls,
            },
        );
        store.limiter(|c| &mut c.limits);
        store
            .set_fuel(limits.fuel)
            .map_err(|e| ExtError::Invalid(e.to_string()))?;
        let inst = loaded
            .pre
            .instantiate_async(&mut store)
            .await
            .map_err(|e| trap(&e, limits))?;
        Ok((store, inst))
    }

    /// Draws one section in a fresh sandbox.
    pub async fn render(
        &self,
        loaded: &Loaded,
        input: RenderInput,
        reader: Box<dyn ContentRead>,
        limits: Limits,
    ) -> Result<String, ExtError> {
        let idx = loaded
            .section
            .as_ref()
            .ok_or(ExtError::Missing("sections"))?;
        let (mut store, inst) = self.start(loaded, reader, &limits).await?;
        let g = idx.load(&mut store, &inst).map_err(|e| trap(&e, &limits))?;
        let input = section::RenderInput {
            section_type: input.section_type,
            section_id: input.section_id,
            values: input.values,
            lang: input.lang,
        };
        let out = g
            .call_render(&mut store, &input)
            .await
            .map_err(|e| trap(&e, &limits))?;
        sized(out, &limits)
    }

    /// Runs a tool: `args` and the result are JSON.
    pub async fn call_tool(
        &self,
        loaded: &Loaded,
        name: &str,
        args: String,
        host: Box<dyn ContentRead>,
        limits: Limits,
    ) -> Result<String, ExtError> {
        let idx = loaded.tools.as_ref().ok_or(ExtError::Missing("tools"))?;
        let (mut store, inst) = self.start(loaded, host, &limits).await?;
        let g = idx.load(&mut store, &inst).map_err(|e| trap(&e, &limits))?;
        let out = g
            .call_call(&mut store, name, &args)
            .await
            .map_err(|e| trap(&e, &limits))?;
        sized(out, &limits)
    }

    /// Checks a save of one of its content types: (field, message) per problem.
    pub async fn check(
        &self,
        loaded: &Loaded,
        type_name: &str,
        title: &str,
        values: String,
        limits: Limits,
    ) -> Result<Vec<(String, String)>, ExtError> {
        let idx = loaded.hooks.as_ref().ok_or(ExtError::Missing("hooks"))?;
        let (mut store, inst) = self.start(loaded, Box::new(NoContent), &limits).await?;
        let g = idx.load(&mut store, &inst).map_err(|e| trap(&e, &limits))?;
        let input = hooks::SaveInput {
            type_name: type_name.to_owned(),
            title: title.to_owned(),
            values,
        };
        let out = g
            .call_check(&mut store, &input)
            .await
            .map_err(|e| trap(&e, &limits))?;
        Ok(out
            .into_iter()
            .take(20)
            .map(|p| (p.field, p.message.chars().take(300).collect()))
            .collect())
    }

    /// The after-publish hook for a published item.
    pub async fn after_publish(
        &self,
        loaded: &Loaded,
        item: Item,
        host: Box<dyn ContentRead>,
        limits: Limits,
    ) -> Result<(), ExtError> {
        let idx = loaded.hooks.as_ref().ok_or(ExtError::Missing("hooks"))?;
        let (mut store, inst) = self.start(loaded, host, &limits).await?;
        let g = idx.load(&mut store, &inst).map_err(|e| trap(&e, &limits))?;
        g.call_after_publish(&mut store, &item.into())
            .await
            .map_err(|e| trap(&e, &limits))?
            .map_err(|why| ExtError::Guest(why.chars().take(300).collect()))
    }

    /// A field type's own checks on a value (a JSON object of its parts).
    pub async fn validate_field(
        &self,
        loaded: &Loaded,
        field_type: &str,
        value: String,
        limits: Limits,
    ) -> Result<Vec<String>, ExtError> {
        let idx = loaded
            .fields
            .as_ref()
            .ok_or(ExtError::Missing("field types"))?;
        let (mut store, inst) = self.start(loaded, Box::new(NoContent), &limits).await?;
        let g = idx.load(&mut store, &inst).map_err(|e| trap(&e, &limits))?;
        let out = g
            .call_validate(&mut store, field_type, &value)
            .await
            .map_err(|e| trap(&e, &limits))?;
        Ok(out.into_iter().take(10).collect())
    }

    /// A field type's value as visitors see it (HTML, to be sanitised).
    pub async fn display_field(
        &self,
        loaded: &Loaded,
        field_type: &str,
        value: String,
        lang: String,
        host: Box<dyn ContentRead>,
        limits: Limits,
    ) -> Result<String, ExtError> {
        let idx = loaded
            .fields
            .as_ref()
            .ok_or(ExtError::Missing("field types"))?;
        let (mut store, inst) = self.start(loaded, host, &limits).await?;
        let g = idx.load(&mut store, &inst).map_err(|e| trap(&e, &limits))?;
        let out = g
            .call_display(&mut store, field_type, &value, &lang)
            .await
            .map_err(|e| trap(&e, &limits))?;
        sized(out, &limits)
    }
}

impl Runtime {
    /// Runs a scheduled job (API 1.2): a short note for the extension's page, or why it failed.
    pub async fn run_job(
        &self,
        loaded: &Loaded,
        name: &str,
        host: Box<dyn ContentRead>,
        limits: Limits,
    ) -> Result<String, ExtError> {
        let idx = loaded.jobs.as_ref().ok_or(ExtError::Missing("jobs"))?;
        let (mut store, inst) = self.start(loaded, host, &limits).await?;
        let g = idx.load(&mut store, &inst).map_err(|e| trap(&e, &limits))?;
        let out = g
            .call_run(&mut store, name)
            .await
            .map_err(|e| trap(&e, &limits))?;
        sized(out, &limits)
    }
}

impl Runtime {
    /// Loads an admin page's data (API 1.3): JSON for the host to draw, or why not.
    pub async fn load_page(
        &self,
        loaded: &Loaded,
        input: PageInput,
        host: Box<dyn ContentRead>,
        limits: Limits,
    ) -> Result<String, ExtError> {
        let idx = loaded.pages.as_ref().ok_or(ExtError::Missing("pages"))?;
        let (mut store, inst) = self.start(loaded, host, &limits).await?;
        let g = idx.load(&mut store, &inst).map_err(|e| trap(&e, &limits))?;
        let input = pages::PageInput {
            page: input.page,
            id: input.id,
            filters: input.filters,
            page_number: input.page_number,
            page_size: input.page_size,
            values: input.values,
        };
        let out = g
            .call_load(&mut store, &input)
            .await
            .map_err(|e| trap(&e, &limits))?;
        sized(out, &limits)
    }
}

fn sized(out: Result<String, String>, limits: &Limits) -> Result<String, ExtError> {
    match out {
        Ok(s) if s.len() > limits.output => Err(ExtError::TooLarge(limits.output >> 10)),
        Ok(s) => Ok(s),
        Err(why) => Err(ExtError::Guest(why.chars().take(300).collect())),
    }
}

fn first_line(s: &str) -> &str {
    s.lines().find(|l| !l.trim().is_empty()).unwrap_or(s).trim()
}

fn trap(e: &wasmtime::Error, limits: &Limits) -> ExtError {
    let all = format!("{e:#}");
    let words = match e.downcast_ref::<Trap>() {
        Some(Trap::OutOfFuel) => "It took too long and was stopped.".to_owned(),
        _ if all.contains("growing memory") || all.contains("memory minimum size") => format!(
            "It used more than {} MB of memory and was stopped.",
            limits.memory >> 20
        ),
        _ if all.contains("content reads") => format!(
            "It made more than {} content reads or writes and was stopped.",
            limits.host_calls
        ),
        Some(t) => format!("It stopped with an error ({t})."),
        None => format!("It stopped with an error ({}).", first_line(&all)),
    };
    ExtError::Trap(words)
}

/// A component as it is, or a core module (from `cargo build --target wasm32-unknown-unknown`
/// with wit-bindgen) turned into one.
pub fn componentize(wasm: &[u8]) -> Result<Vec<u8>, ExtError> {
    if !wasm.starts_with(b"\0asm") || wasm.len() < 8 {
        return Err(ExtError::Invalid("It is not WebAssembly.".into()));
    }
    // Core modules are version 1; components have layer 1 in the upper half.
    if wasm[4..8] != [1, 0, 0, 0] {
        return Ok(wasm.to_vec());
    }
    wit_component::ComponentEncoder::default()
        .module(wasm)
        .and_then(|e| e.validate(true).encode())
        .map_err(|e| {
            ExtError::Invalid(format!(
                "It is a WebAssembly module without a usable baseline:ext component type ({}).",
                first_line(&format!("{e:#}"))
            ))
        })
}
