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

use bindings::baseline::ext::{content_read, types};
use bindings::exports::baseline::ext::section;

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

/// The host's side of `content-read`: the server answers from the site's published content
/// and records what was read.
pub trait ContentRead: Send {
    fn get(&mut self, id: String) -> BoxFuture<'_, Option<Item>>;
    fn list(&mut self, type_name: String, limit: u32) -> BoxFuture<'_, Vec<Item>>;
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
    #[error("The extension could not draw this section: {0}")]
    Guest(String),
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
    pre: bindings::ExtensionPre<Ctx>,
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
            } else {
                ExtError::Link(format!(
                    "It asks for something this Baseline does not offer ({}).",
                    first_line(&msg)
                ))
            }
        })?;
        let pre = bindings::ExtensionPre::new(pre).map_err(|e| {
            ExtError::Invalid(format!(
                "It is not a Baseline extension (baseline:ext@1): {}",
                first_line(&format!("{e:#}"))
            ))
        })?;
        let loaded = Arc::new(Loaded {
            sha256: sha256.to_owned(),
            grants,
            pre,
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

    /// Draws one section in a fresh sandbox.
    pub async fn render(
        &self,
        loaded: &Loaded,
        input: RenderInput,
        reader: Box<dyn ContentRead>,
        limits: Limits,
    ) -> Result<String, ExtError> {
        let mut store = Store::new(
            &self.engine,
            Ctx {
                limits: StoreLimitsBuilder::new()
                    .memory_size(limits.memory)
                    .instances(8)
                    .tables(16)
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
            .map_err(|e| trap(&e, &limits))?;
        let input = section::RenderInput {
            section_type: input.section_type,
            section_id: input.section_id,
            values: input.values,
            lang: input.lang,
        };
        let out = inst
            .baseline_ext_section()
            .call_render(&mut store, &input)
            .await
            .map_err(|e| trap(&e, &limits))?;
        match out {
            Ok(html) if html.len() > limits.output => Err(ExtError::TooLarge(limits.output >> 10)),
            Ok(html) => Ok(html),
            Err(why) => Err(ExtError::Guest(why.chars().take(300).collect())),
        }
    }
}

fn first_line(s: &str) -> &str {
    s.lines().find(|l| !l.trim().is_empty()).unwrap_or(s).trim()
}

fn trap(e: &wasmtime::Error, limits: &Limits) -> ExtError {
    let all = format!("{e:#}");
    let words = match e.downcast_ref::<Trap>() {
        Some(Trap::OutOfFuel) => "It took too long to draw the section and was stopped.".to_owned(),
        _ if all.contains("growing memory") || all.contains("memory minimum size") => format!(
            "It used more than {} MB of memory and was stopped.",
            limits.memory >> 20
        ),
        _ if all.contains("content reads") => format!(
            "It made more than {} content reads and was stopped.",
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
