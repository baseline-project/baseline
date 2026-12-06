// SPDX-License-Identifier: MIT OR Apache-2.0
//! Hello: a sample Baseline extension with two section types.
//!
//! - `hello.greeting` draws a heading and a short welcome from the section's own values.
//! - `hello.newest` reads content (`read = ["page"]` in extension.toml) and links to the newest
//!   pages. Baseline records the read, so the page is drawn again when a page is published.
//!
//! Build it with `./build.sh` (see docs/extensions.md).
use baseline_ext_sdk::{RenderInput, Section, content, esc};
use serde_json::Value;

struct Hello;

/// The section's heading, with an id the host prefixes with the section's own.
fn heading(text: &str) -> String {
    format!("<h2 id=\"heading\">{}</h2>\n", esc(text))
}

impl Section for Hello {
    fn render(input: RenderInput) -> Result<String, String> {
        let v: Value = serde_json::from_str(&input.values).map_err(|e| e.to_string())?;
        let text = |k: &str| {
            v.get(k)
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_owned()
        };
        match input.section_type.as_str() {
            "greeting" => {
                let mut out = String::from("<section aria-labelledby=\"heading\">\n");
                out.push_str(&heading(&text("heading")));
                let message = text("message");
                if !message.is_empty() {
                    out.push_str(&format!("<p>{}</p>\n", esc(&message)));
                }
                out.push_str("</section>\n");
                Ok(out)
            }
            "newest" => {
                // Number fields arrive as JSON numbers, possibly with a fraction (3.0).
                let count = v
                    .get("count")
                    .and_then(Value::as_f64)
                    .map_or(3, |n| n as u64)
                    .clamp(1, 10);
                let pages = content::list("page", count as u32);
                let mut out = String::from("<section aria-labelledby=\"heading\">\n");
                out.push_str(&heading(&text("heading")));
                if pages.is_empty() {
                    out.push_str("<p>Nothing new yet.</p>\n");
                } else {
                    out.push_str("<ul>\n");
                    for p in pages {
                        out.push_str(&format!(
                            "<li><a href=\"{}\">{}</a></li>\n",
                            esc(&p.path),
                            esc(&p.title)
                        ));
                    }
                    out.push_str("</ul>\n");
                }
                out.push_str("</section>\n");
                Ok(out)
            }
            other => Err(format!("Hello has no section called {other}.")),
        }
    }
}

baseline_ext_sdk::export!(Hello);
