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
//! - Two admin pages under Content (API 1.3): Event reminders, a list with a filter, row actions
//!   and a Send a reminder form, and Event places. Baseline draws them from extension.toml; the
//!   extension only hands over rows and choices (`Pages`). Sending goes through the
//!   `send_reminder` tool, which keeps the reminder in the store.
//! - A nightly job (`holidays`) asks date.nager.at for the next public holidays (`http`) and keeps
//!   them in the extension's store (`kv`); the `hello.holidays` section shows them. Writing the
//!   key draws the pages that show them again.
//!
//! Build it with `./build.sh` (see docs/extensions.md).
use baseline_ext_sdk::{
    Fields, Hooks, Item, PageInput, Pages, Problem, RenderInput, SaveInput, Section, Tools,
    content, esc, http, kv, settings,
};
use serde_json::{Value, json};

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
            "send_reminder" => {
                let event = a["event"].as_str().unwrap_or("").trim();
                if content::get(event).is_none() {
                    return Err("Choose one of the published events.".into());
                }
                let who: Vec<Value> = a["who"].as_array().cloned().unwrap_or_default();
                let note = a["note"].as_str().unwrap_or("").trim();
                let mut all = reminders();
                all.insert(event.to_owned(), json!({"who": who, "note": note}));
                kv::set(REMINDERS, &Value::Object(all).to_string())?;
                Ok(json!({"event": event, "sent": true}).to_string())
            }
            "mark_sent" | "forget_reminder" => {
                let id = a["id"].as_str().unwrap_or("").trim();
                if content::get(id).is_none() {
                    return Err("That event is not published.".into());
                }
                let mut all = reminders();
                if name == "mark_sent" {
                    all.insert(id.to_owned(), json!({}));
                } else {
                    all.remove(id);
                }
                kv::set(REMINDERS, &Value::Object(all).to_string())?;
                Ok(json!({"event": id}).to_string())
            }
            other => Err(format!("Hello has no tool called {other}.")),
        }
    }
}

/// An event as the pages show it.
struct Event {
    id: String,
    title: String,
    starts: String,
    place: String,
    sent: bool,
}

/// `2027-01-17` as the admin writes dates: "Jan 17, 2027".
fn written(day: &str) -> Option<String> {
    const M: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let mut p = day.split('-');
    let (y, m, d) = (
        p.next()?,
        p.next()?.parse::<usize>().ok()?,
        p.next()?.parse::<u32>().ok()?,
    );
    Some(format!("{} {d}, {y}", M.get(m.checked_sub(1)?)?))
}

/// The store's key for every reminder sent, by event id: one read for a whole page.
const REMINDERS: &str = "reminders";

fn reminders() -> serde_json::Map<String, Value> {
    kv::get(REMINDERS)
        .and_then(|r| serde_json::from_str(&r).ok())
        .unwrap_or_default()
}

fn events() -> Vec<Event> {
    let sent = reminders();
    content::list("event", 50)
        .into_iter()
        .map(|e| {
            let v: Value = serde_json::from_str(&e.values).unwrap_or(Value::Null);
            let sent = sent.contains_key(&e.id);
            Event {
                starts: v["starts"].as_str().unwrap_or("").to_owned(),
                place: v["place__address"].as_str().unwrap_or("").trim().to_owned(),
                id: e.id,
                title: e.title,
                sent,
            }
        })
        .collect()
}

impl Pages for Hello {
    fn load(input: PageInput) -> Result<String, String> {
        match input.page.as_str() {
            "reminders" => {
                let mut all = events();
                // Soonest first.
                all.sort_by(|a, b| a.starts.cmp(&b.starts).then(a.title.cmp(&b.title)));
                let sent = all.iter().filter(|e| e.sent).count();
                let want = input
                    .filters
                    .iter()
                    .find(|(k, _)| k == "reminder")
                    .map(|(_, v)| v.as_str());
                let shown: Vec<&Event> = all
                    .iter()
                    .filter(|e| match want {
                        Some("sent") => e.sent,
                        Some("not_sent") => !e.sent,
                        _ => true,
                    })
                    .collect();
                let size = input.page_size.max(1) as usize;
                let skip = (input.page_number.max(1) as usize - 1) * size;
                let rows: Vec<Value> = shown
                    .iter()
                    .skip(skip)
                    .take(size)
                    .map(|e| {
                        let reminder = if e.sent {
                            json!({"mark": "passed", "text": "Sent"})
                        } else if e.place.is_empty() {
                            json!({"mark": "warning", "text": "No place yet"})
                        } else {
                            json!({"mark": "off", "text": "Not sent"})
                        };
                        let actions = if e.sent {
                            json!(["remind", "forget"])
                        } else {
                            json!(["remind", "mark_sent"])
                        };
                        json!({
                            "id": e.id,
                            "cells": {
                                "event": {"text": e.title, "href": format!("/admin/content/{}", e.id)},
                                "starts": e.starts,
                                "reminder": reminder,
                                "place": if e.place.is_empty() { "No place".to_owned() } else { e.place.clone() },
                            },
                            "actions": actions,
                        })
                    })
                    .collect();
                Ok(json!({
                    "rows": rows,
                    "total": shown.len(),
                    "counts": {"reminder": {"": all.len(), "sent": sent, "not_sent": all.len() - sent}},
                })
                .to_string())
            }
            "places" => {
                let mut places: Vec<(String, usize)> = Vec::new();
                for e in events().into_iter().filter(|e| !e.place.is_empty()) {
                    match places.iter_mut().find(|(p, _)| *p == e.place) {
                        Some((_, n)) => *n += 1,
                        None => places.push((e.place, 1)),
                    }
                }
                places.sort();
                let size = input.page_size.max(1) as usize;
                let skip = (input.page_number.max(1) as usize - 1) * size;
                let rows: Vec<Value> = places
                    .iter()
                    .skip(skip)
                    .take(size)
                    .enumerate()
                    .map(|(i, (p, n))| {
                        json!({"id": format!("{}", skip + i), "cells": {
                            "place": p,
                            "events": if *n == 1 { "1 event".to_owned() } else { format!("{n} events") },
                        }})
                    })
                    .collect();
                Ok(json!({"rows": rows, "total": places.len()}).to_string())
            }
            "remind" => {
                let all = events();
                let typed: Value = serde_json::from_str(&input.values).unwrap_or(json!({}));
                let chosen = typed["event"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| (!input.id.is_empty()).then(|| input.id.clone()))
                    .or_else(|| all.iter().find(|e| !e.sent).map(|e| e.id.clone()))
                    .unwrap_or_default();
                let choices: Vec<Value> = all
                    .iter()
                    .map(|e| {
                        json!({"value": e.id, "label": match written(&e.starts) {
                            Some(d) => format!("{}, {d}", e.title),
                            None => e.title.clone(),
                        }})
                    })
                    .collect();
                let mut notices = Vec::new();
                if let Some(e) = all.iter().find(|e| e.id == chosen) {
                    if e.place.is_empty() {
                        notices.push(json!({
                            "mark": "warning",
                            "text": format!("{} has no place yet. The reminder says the place is to be announced.", e.title),
                            "link": {"label": "Add a place", "href": format!("/admin/content/{}", e.id)},
                        }));
                    }
                    if e.sent {
                        notices.push(json!({"mark": "passed", "text": "A reminder was already sent for this event."}));
                    }
                }
                Ok(json!({
                    "values": {"event": chosen, "who": ["signed_up", "staff"]},
                    "choices": {"event": choices},
                    "notices": notices,
                })
                .to_string())
            }
            other => Err(format!("Hello has no page called {other}.")),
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
