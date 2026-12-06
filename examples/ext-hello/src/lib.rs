// SPDX-License-Identifier: MIT OR Apache-2.0
//! Hello: a sample Baseline extension.
//!
//! - `hello.greeting` draws a heading and a short welcome from the section's own values, and
//!   the site's sign-off setting under it.
//! - `hello.newest` reads content (`read = [...]` in extension.toml) and links to the newest
//!   pages. Baseline records the read, so the page is drawn again when a page is published.
//! - `hello.event` is a content type (declared in extension.toml) with a `location` field: its
//!   own field type, checked and drawn here. Saves are checked (`check`); publishing one makes a
//!   draft announcement page (`after_publish`).
//! - Two tools for agents: `count_events` and `draft_event`.
//! - A nightly job (`holidays`) asks date.nager.at for the next public holidays (`http`) and keeps
//!   them in the extension's store (`kv`); the `hello.holidays` section shows them. Writing the
//!   key draws the pages that show them again.
//!
//! Build it with `./build.sh` (see docs/extensions.md).
use baseline_ext_sdk::{
    Fields, Hooks, Item, Problem, RenderInput, SaveInput, Section, Tools, content, esc, http, kv,
    settings,
};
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
                // The site's setting: reading it makes the page depend on it.
                let s: Value = serde_json::from_str(&settings::get()).unwrap_or(Value::Null);
                if let Some(sign_off) = s["sign_off"].as_str().filter(|t| !t.trim().is_empty()) {
                    out.push_str(&format!("<p>{}</p>\n", esc(sign_off.trim())));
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
            "holidays" => {
                let mut out = String::from("<section aria-labelledby=\"heading\">\n");
                out.push_str(&heading(&text("heading")));
                // Reading the key makes the page depend on it.
                let days: Vec<Value> = kv::get("holidays")
                    .and_then(|v| serde_json::from_str(&v).ok())
                    .unwrap_or_default();
                if days.is_empty() {
                    out.push_str("<p>No holidays fetched yet.</p>\n");
                } else {
                    out.push_str("<ul>\n");
                    for d in days {
                        let date = d["date"].as_str().unwrap_or("");
                        out.push_str(&format!(
                            "<li><time datetime=\"{}\">{}</time>: {}</li>\n",
                            esc(date),
                            esc(date),
                            esc(d["name"].as_str().unwrap_or(""))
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

impl Tools for Hello {
    fn call(name: String, args: String) -> Result<String, String> {
        let a: Value = serde_json::from_str(&args).map_err(|e| e.to_string())?;
        match name.as_str() {
            "count_events" => {
                let events = content::list("event", 50);
                let list: Vec<Value> = events
                    .iter()
                    .map(|e| {
                        let v: Value = serde_json::from_str(&e.values).unwrap_or(Value::Null);
                        serde_json::json!({"title": e.title, "path": e.path,
                                           "address": v["place__address"]})
                    })
                    .collect();
                Ok(serde_json::json!({"published": list.len(), "events": list}).to_string())
            }
            "draft_event" => {
                let title = a["title"].as_str().unwrap_or("").trim();
                let starts = a["starts"].as_str().unwrap_or("").trim();
                if title.is_empty() || starts.len() != 10 {
                    return Err("Send a title and starts as YYYY-MM-DD.".into());
                }
                let values = serde_json::json!({"starts": starts}).to_string();
                let id = content::create_draft("event", title, &values)?;
                Ok(serde_json::json!({"id": id, "status": "draft"}).to_string())
            }
            other => Err(format!("Hello has no tool called {other}.")),
        }
    }
}

impl Hooks for Hello {
    fn check(input: SaveInput) -> Vec<Problem> {
        let mut out = Vec::new();
        if input.type_name == "event" && input.title.to_uppercase().contains("TBD") {
            out.push(Problem {
                field: "title".into(),
                message: "Give the event its real name; TBD is not one.".into(),
            });
        }
        out
    }

    fn after_publish(item: Item) -> Result<(), String> {
        if item.type_name.ends_with("event") {
            // Idempotent: Baseline hands back the draft that already has this title.
            let values = serde_json::json!({}).to_string();
            content::create_draft("page", &format!("Coming up: {}", item.title), &values)?;
        }
        Ok(())
    }
}

impl Fields for Hello {
    fn validate(field_type: String, value: String) -> Vec<String> {
        let v: Value = serde_json::from_str(&value).unwrap_or(Value::Null);
        let mut out = Vec::new();
        if field_type == "location" && v["lat"].is_null() != v["lng"].is_null() {
            out.push("Give both the latitude and the longitude, or neither.".into());
        }
        out
    }

    fn display(field_type: String, value: String, _lang: String) -> Result<String, String> {
        if field_type != "location" {
            return Err(format!("no field type called {field_type}"));
        }
        let v: Value = serde_json::from_str(&value).map_err(|e| e.to_string())?;
        let address = v["address"].as_str().unwrap_or("").trim();
        let mut out = String::new();
        if !address.is_empty() {
            out.push_str(&format!("<span>{}</span>", esc(address)));
        }
        if let (Some(lat), Some(lng)) = (v["lat"].as_f64(), v["lng"].as_f64()) {
            let place = if address.is_empty() {
                "this place"
            } else {
                address
            };
            out.push_str(&format!(
                " <a href=\"https://www.openstreetmap.org/?mlat={lat}&amp;mlon={lng}\">See {} on a map</a>",
                esc(place)
            ));
        }
        Ok(out)
    }
}

impl baseline_ext_sdk::Jobs for Hello {
    fn run(name: String) -> Result<String, String> {
        if name != "holidays" {
            return Err(format!("Hello has no job called {name}."));
        }
        let s: Value = serde_json::from_str(&settings::get()).unwrap_or(Value::Null);
        let country = s["country"].as_str().unwrap_or("US").trim().to_uppercase();
        if country.len() != 2 || !country.bytes().all(|b| b.is_ascii_uppercase()) {
            return Err(format!("{country:?} is not a two-letter country code."));
        }
        let source = s["source"]
            .as_str()
            .unwrap_or("https://date.nager.at")
            .trim_end_matches('/');
        let res = http::get(&format!("{source}/api/v3/NextPublicHolidays/{country}"))?;
        if res.status != 200 {
            return Err(format!("date.nager.at answered {}.", res.status));
        }
        let all: Vec<Value> = serde_json::from_slice(&res.body).map_err(|e| e.to_string())?;
        let keep: Vec<Value> = all
            .iter()
            .take(10)
            .map(|d| serde_json::json!({"date": d["date"], "name": d["name"]}))
            .collect();
        kv::set("holidays", &Value::Array(keep.clone()).to_string())?;
        Ok(format!(
            "Kept the next {} public holidays for {country}.",
            keep.len()
        ))
    }
}

baseline_ext_sdk::export!(Hello);
