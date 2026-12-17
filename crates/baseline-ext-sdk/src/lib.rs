// SPDX-License-Identifier: MIT OR Apache-2.0
//! Write a Baseline extension in Rust.
//!
//! An extension implements [`Section`] (draw each of its section types) and exports it:
//!
//! ```ignore
//! use baseline_ext_sdk::{RenderInput, Section, esc};
//!
//! struct Hello;
//!
//! impl Section for Hello {
//!     fn render(input: RenderInput) -> Result<String, String> {
//!         let v: serde_json::Value = serde_json::from_str(&input.values).map_err(|e| e.to_string())?;
//!         Ok(format!("<p>{}</p>", esc(v["message"].as_str().unwrap_or(""))))
//!     }
//! }
//!
//! baseline_ext_sdk::only_sections!(Hello); // no tools, hooks or field types
//! baseline_ext_sdk::export!(Hello);
//! ```
//!
//! Build it with `cargo build --target wasm32-unknown-unknown --release` and put the `.wasm`
//! in a package as `component.wasm` (see docs/extensions.md in the Baseline repository).
//! Reading content needs `read = [...]` under `[access]` in extension.toml; then call
//! [`content::get`] and [`content::list`].

wit_bindgen::generate!({
    world: "extension",
    path: "wit",
    pub_export_macro: true,
    export_macro_name: "export",
    default_bindings_module: "baseline_ext_sdk",
});

/// A published content item, and a problem with a save.
pub use baseline::ext::types::{Item, Problem};
/// Its field types' checks and display (API 1.1).
pub use exports::baseline::ext::fields::Guest as Fields;
/// Hooks on its content types: check a save, act after a publish (API 1.1).
pub use exports::baseline::ext::hooks::{Guest as Hooks, SaveInput};
/// Its scheduled jobs (API 1.2).
pub use exports::baseline::ext::jobs::Guest as Jobs;
/// Its admin pages' data (API 1.3): rows for a list, values and choices for a form, as JSON.
pub use exports::baseline::ext::pages::{Guest as Pages, PageInput};
/// What to implement: draw one section.
pub use exports::baseline::ext::section::Guest as Section;
/// What a section asks to draw.
pub use exports::baseline::ext::section::RenderInput;
/// Tools for agents and the API (API 1.1).
pub use exports::baseline::ext::tools::Guest as Tools;

/// Reading published content (`content-read`), and making drafts (`content-write`, API 1.1, in
/// tools and the after-publish hook only). Each read is recorded by the host, so the page is
/// drawn again when what it read changes.
pub mod content {
    pub use crate::baseline::ext::content_read::{get, list};
    pub use crate::baseline::ext::content_write::create_draft;
}

/// Requests to the hosts its manifest names (API 1.2), in tools, hooks and jobs only:
/// `http::fetch(&http::Request { .. })`.
pub mod http {
    pub use crate::baseline::ext::http::{Request, Response, fetch};

    /// A GET with no headers or body.
    pub fn get(url: &str) -> Result<Response, String> {
        fetch(&Request {
            method: "GET".into(),
            url: url.into(),
            headers: Vec::new(),
            body: Vec::new(),
        })
    }
}

/// Its own key-value store on this site (API 1.2): read anywhere, written in tools, hooks and
/// jobs.
pub mod kv {
    pub use crate::baseline::ext::kv::{delete, get, keys, set};
}

/// The extension's settings on this site (API 1.1): `settings::get()` is a JSON object.
pub mod settings {
    pub use crate::baseline::ext::settings::get;
}

/// For an extension with no tools, hooks, field types, jobs or pages: implements those
/// interfaces as empty.
/// `baseline_ext_sdk::only_sections!(Hello);` before `baseline_ext_sdk::export!(Hello);`.
#[macro_export]
macro_rules! only_sections {
    ($t:ty) => {
        impl $crate::Tools for $t {
            fn call(name: String, _args: String) -> Result<String, String> {
                Err(format!("no tool called {name}"))
            }
        }
        impl $crate::Hooks for $t {
            fn check(_input: $crate::SaveInput) -> Vec<$crate::Problem> {
                Vec::new()
            }
            fn after_publish(_item: $crate::Item) -> Result<(), String> {
                Ok(())
            }
        }
        impl $crate::Fields for $t {
            fn validate(_field_type: String, _value: String) -> Vec<String> {
                Vec::new()
            }
            fn display(
                field_type: String,
                _value: String,
                _lang: String,
            ) -> Result<String, String> {
                Err(format!("no field type called {field_type}"))
            }
        }
        impl $crate::Jobs for $t {
            fn run(name: String) -> Result<String, String> {
                Err(format!("no job called {name}"))
            }
        }
        $crate::no_pages!($t);
    };
}

/// For an extension with no admin pages (API 1.3): implements `Pages` as empty.
/// `baseline_ext_sdk::no_pages!(Hello);` before `baseline_ext_sdk::export!(Hello);`.
#[macro_export]
macro_rules! no_pages {
    ($t:ty) => {
        impl $crate::Pages for $t {
            fn load(input: $crate::PageInput) -> Result<String, String> {
                Err(format!("no page called {}", input.page))
            }
        }
    };
}

/// Escapes text for HTML: `&`, `<`, `>`, `"` and `'`.
pub fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn esc_escapes() {
        assert_eq!(
            super::esc("<a href=\"x\">'&'</a>"),
            "&lt;a href=&quot;x&quot;&gt;&#39;&amp;&#39;&lt;/a&gt;"
        );
    }
}
