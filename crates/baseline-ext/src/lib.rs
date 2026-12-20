//! Baseline extensions: what runs an extension, with no knowledge of the database.
//!
//! An extension is a WebAssembly component targeting the `baseline:ext@1` world
//! (`crates/baseline-ext-sdk/wit/baseline-ext.wit`), shipped as a package with its manifest. This crate:
//!
//! - reads a package ([`package`]) and its manifest ([`manifest`]);
//! - compiles the component once and keeps the compiled artefact on disk and in memory, keyed by
//!   the package's sha256 and the engine (the precompile cache, [`runtime::Runtime::load`]);
//! - links only the host interfaces the manifest grants, so a component that imports anything
//!   else is refused at install;
//! - runs one call in a fresh sandbox with fuel, memory, output and host-call limits
//!   ([`runtime::Limits`]);
//! - sanitises what a section draws ([`sanitize`]);
//! - checks the registry's signed index and each package's publisher signature ([`registry`],
//!   [`signing`]), and compares an update's manifest with the installed one ([`diff`]).
//!
//! The server (`baseline::extensions`) stores packages, decides who may install them, gives the
//! guest its content reads and puts the output in the page store. See docs/extensions.md.
pub mod cron;
pub mod diff;
pub mod manifest;
pub mod package;
pub mod registry;
#[cfg(feature = "runtime")]
pub mod runtime;
pub mod sanitize;
pub mod signing;

pub use manifest::{Access, Manifest, ManifestError, PageDef, PermissionDef, SectionDef};
pub use package::{Package, PackageError};
#[cfg(feature = "runtime")]
pub use runtime::{
    ContentRead, ExtError, Grants, HttpRequest, HttpResponse, Item, Limits, Loaded, NoContent,
    PageInput, RenderInput, Runtime,
};

/// The extension API this host runs: `baseline:ext@1.3`.
pub const API_MAJOR: u32 = 1;
pub const API_MINOR: u32 = 3;

/// The WIT for `baseline:ext@1`, as extension authors get it.
pub const WIT: &str = include_str!("../../baseline-ext-sdk/wit/baseline-ext.wit");

/// The sha256 of `bytes`, as lower-case hex: a package's identity.
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let d = Sha256::digest(bytes);
    let mut s = String::with_capacity(64);
    for b in d {
        s.push_str(&format!("{b:02x}"));
    }
    s
}
