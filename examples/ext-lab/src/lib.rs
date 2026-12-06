// SPDX-License-Identifier: MIT OR Apache-2.0
//! Lab: an extension that misbehaves on purpose, so the runtime's limits, the sanitiser and
//! the accessibility checker can be tested against real WebAssembly. Each section type does one
//! thing. Never install it on a real site.
use baseline_ext_sdk::{RenderInput, Section, content, esc, http};
use serde_json::Value;

struct Lab;

impl Section for Lab {
    fn render(input: RenderInput) -> Result<String, String> {
        let v: Value = serde_json::from_str(&input.values).map_err(|e| e.to_string())?;
        match input.section_type.as_str() {
            "spin" => {
                let mut n: u64 = 0;
                loop {
                    n = std::hint::black_box(n.wrapping_add(1));
                }
            }
            "hog" => {
                let big = vec![1u8; 64 << 20];
                Ok(format!("<p>{}</p>", std::hint::black_box(big).len()))
            }
            "nasty" => Ok(concat!(
                "<p onclick=\"steal()\" style=\"color:red\">Hello",
                "<script>alert(1)</script></p>",
                "<img src=\"/media/cat.png\">",
                "<div class=\"evil overlay\"><iframe src=\"https://evil.example\"></iframe></div>"
            )
            .to_owned()),
            "refuse" => Err("no values to draw".into()),
            "fetch" => Ok(match http::get("https://example.org/") {
                Ok(r) => format!("<p>Fetched {}</p>", r.status),
                Err(e) => format!("<p>{}</p>", esc(&e)),
            }),
            "huge" => Ok(format!("<p>{}</p>", "x".repeat(300 << 10))),
            "reader" => {
                let many = v.get("many").and_then(Value::as_bool).unwrap_or(false);
                if many {
                    for _ in 0..300 {
                        let _ = content::get("00000000-0000-0000-0000-000000000000");
                    }
                }
                let id = v.get("id").and_then(Value::as_str).unwrap_or("");
                let mut out = String::from("<ul>");
                if let Some(item) = content::get(id) {
                    out.push_str(&format!("<li id=\"one\">{}</li>", esc(&item.title)));
                }
                for p in content::list("page", 5) {
                    out.push_str(&format!("<li>{}</li>", esc(&p.title)));
                }
                out.push_str("</ul>");
                Ok(out)
            }
            other => Err(format!("no section {other}")),
        }
    }
}

baseline_ext_sdk::only_sections!(Lab);
baseline_ext_sdk::export!(Lab);
