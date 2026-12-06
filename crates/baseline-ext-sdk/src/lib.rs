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

/// A published content item.
pub use baseline::ext::types::Item;
/// What to implement: draw one section.
pub use exports::baseline::ext::section::Guest as Section;
/// What a section asks to draw.
pub use exports::baseline::ext::section::RenderInput;

/// Reading published content (`content-read`). Each read is recorded by the host, so the page
/// is drawn again when what it read changes.
pub mod content {
    pub use crate::baseline::ext::content_read::{get, list};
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
