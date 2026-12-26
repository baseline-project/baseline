//! Reading form posts and query strings, and turning editor form fields into item values.
//!
//! Field names in the edit form:
//!
//! | Name | What |
//! |---|---|
//! | `v.<field>` | an item field |
//! | `s.<i>.id`, `s.<i>.type` | section `i`, in order |
//! | `s.<i>.<field>` | a section field |
//! | `….<field>.url`, `….<field>.title` | a link (`….<field>.<k>.url` when there can be several) |
//!
//! Fields that hold several values (steps, emails) are one textarea, one value per line.

use crate::content::schema::{FieldDef, FieldKind, RefTarget};
use crate::content::{steps, table};
use serde_json::{Map, Value, json};

/// `application/x-www-form-urlencoded` pairs, in order, repeats kept.
pub fn pairs(input: &str) -> Vec<(String, String)> {
    input
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (decode(k), decode(v))
        })
        .collect()
}

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => {
                let hex = std::str::from_utf8(&b[i + 1..i + 3])
                    .ok()
                    .and_then(|h| u8::from_str_radix(h, 16).ok());
                match hex {
                    Some(v) => {
                        out.push(v);
                        i += 2;
                    }
                    None => out.push(b'%'),
                }
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Lookups over posted pairs.
pub struct Posted(pub Vec<(String, String)>);

impl Posted {
    pub fn parse(body: &str) -> Self {
        Posted(pairs(body))
    }
    pub fn get(&self, k: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(kk, _)| kk == k)
            .map(|(_, v)| v.as_str())
    }
    pub fn str(&self, k: &str) -> &str {
        self.get(k).unwrap_or("")
    }
    pub fn all(&self, k: &str) -> impl Iterator<Item = &str> {
        self.0
            .iter()
            .filter(move |(kk, _)| kk == k)
            .map(|(_, v)| v.as_str())
    }
    pub fn has(&self, k: &str) -> bool {
        self.get(k).is_some()
    }
}

fn one_value(kind: &FieldKind, raw: &str) -> Option<Value> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    Some(match kind {
        FieldKind::FormattedText { .. } => Value::String(crate::content::plain::to_html(raw)),
        FieldKind::Number { decimals, .. } => match t.parse::<f64>() {
            Ok(n) if *decimals == 0 && n.fract() == 0.0 && n.abs() < 9e15 => json!(n as i64),
            Ok(n) => json!(n),
            // Kept as text, so validation names the problem beside the field.
            Err(_) => Value::String(t.to_string()),
        },
        FieldKind::Date { with_time: true } if t.len() == 16 => {
            Value::String(format!("{t}:00Z")) // TODO(sites): the site's time zone
        }
        // A one-line field typed in a wrapping box (the title): line breaks become spaces.
        FieldKind::Text { max_length, .. } if max_length.is_some_and(|m| m <= 200) => {
            Value::String(t.split_whitespace().collect::<Vec<_>>().join(" "))
        }
        _ => Value::String(t.to_string()),
    })
}

/// Reads one field's value from the post, under `prefix` (`v.` or `s.3.`).
pub fn read_field(p: &Posted, prefix: &str, f: &FieldDef) -> Option<Value> {
    let name = format!("{prefix}{}", f.name);
    match &f.kind {
        FieldKind::Boolean => Some(Value::Bool(p.all(&name).any(|v| v == "on" || v == "true"))),
        FieldKind::Link if f.cardinality == 1 => link(p, &name),
        FieldKind::Link => {
            let links: Vec<Value> = (0..200)
                .map_while(|k| {
                    let at = format!("{name}.{k}");
                    p.has(&format!("{at}.url")).then(|| link(p, &at))
                })
                .flatten()
                .collect();
            (!links.is_empty()).then_some(Value::Array(links))
        }
        // Terms are checkboxes (or radios): one value per box, each an id.
        FieldKind::Reference {
            target: RefTarget::Term,
            ..
        } => {
            let ids: Vec<Value> = p
                .all(&name)
                .flat_map(str::lines)
                .filter_map(|l| one_value(&f.kind, l))
                .collect();
            if f.cardinality == 1 {
                ids.into_iter().next()
            } else {
                (!ids.is_empty()).then_some(Value::Array(ids))
            }
        }
        kind if f.cardinality != 1 => {
            let raw = p.str(&name);
            let items: Vec<Value> = raw.lines().filter_map(|l| one_value(kind, l)).collect();
            (!items.is_empty()).then_some(Value::Array(items))
        }
        kind => one_value(kind, p.str(&name)),
    }
}

fn link(p: &Posted, at: &str) -> Option<Value> {
    let url = p.str(&format!("{at}.url")).trim();
    if url.is_empty() {
        return None;
    }
    let title = p.str(&format!("{at}.title")).trim();
    let mut v = Map::new();
    v.insert("url".into(), json!(url));
    if !title.is_empty() {
        v.insert("title".into(), json!(title));
    }
    Some(Value::Object(v))
}

/// Reads a section's fields, as [`read_values`] does; a table's rows as they were typed or
/// pasted, since a line can start with the tab after an empty cell, and steps with the lines
/// under a step's title kept with it.
pub fn read_section(
    p: &Posted,
    prefix: &str,
    section_type: &str,
    defs: &[FieldDef],
) -> Map<String, Value> {
    let mut out = read_values(p, prefix, defs);
    if table::is_table(section_type, defs) {
        let rows: Vec<Value> = p
            .str(&format!("{prefix}{}", table::ROWS))
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| Value::String(l.to_owned()))
            .collect();
        if rows.is_empty() {
            out.remove(table::ROWS);
        } else {
            out.insert(table::ROWS.to_owned(), Value::Array(rows));
            table::tidy(&mut out);
        }
    }
    if steps::is_steps(section_type, defs) {
        let all = steps::from_box(p.str(&format!("{prefix}{}", steps::FIELD)));
        if all.is_empty() {
            out.remove(steps::FIELD);
        } else {
            out.insert(steps::FIELD.to_owned(), json!(all));
        }
    }
    out
}

/// Reads every field in `defs` under `prefix`; empty fields are left out.
pub fn read_values(p: &Posted, prefix: &str, defs: &[FieldDef]) -> Map<String, Value> {
    defs.iter()
        .filter_map(|f| read_field(p, prefix, f).map(|v| (f.name.clone(), v)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn def(v: Value) -> FieldDef {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn decodes() {
        assert_eq!(
            pairs("a=1&b=x+y%2Fz&a=2&c"),
            vec![
                ("a".into(), "1".into()),
                ("b".into(), "x y/z".into()),
                ("a".into(), "2".into()),
                ("c".into(), "".into())
            ]
        );
        assert_eq!(decode("%C3%A9%"), "é%");
        assert_eq!(decode("100%25"), "100%");
    }

    #[test]
    fn reads_fields() {
        let p = Posted::parse(
            "v.title=Hello&v.n=12&v.steps=One%0D%0A%0D%0ATwo&v.body=First%0D%0A%0D%0ASecond+%3C3\
             &v.links.0.url=%2Fa&v.links.0.title=A&v.links.1.url=&v.ok=on",
        );
        let defs: Vec<FieldDef> = vec![
            def(json!({"name": "title", "label": "T", "kind": "text"})),
            def(json!({"name": "n", "label": "N", "kind": "number"})),
            def(json!({"name": "steps", "label": "S", "kind": "text", "cardinality": 0})),
            def(json!({"name": "body", "label": "B", "kind": "formatted_text"})),
            def(json!({"name": "links", "label": "L", "kind": "link", "cardinality": 0})),
            def(json!({"name": "ok", "label": "O", "kind": "boolean"})),
            def(json!({"name": "gone", "label": "G", "kind": "text"})),
        ];
        let v = read_values(&p, "v.", &defs);
        assert_eq!(v["title"], json!("Hello"));
        assert_eq!(v["n"], json!(12));
        assert_eq!(v["steps"], json!(["One", "Two"]));
        assert_eq!(v["body"], json!("<p>First</p><p>Second &lt;3</p>"));
        assert_eq!(v["links"], json!([{"url": "/a", "title": "A"}]));
        assert_eq!(v["ok"], json!(true));
        assert!(!v.contains_key("gone"));
    }

    #[test]
    fn reads_a_tables_rows_as_pasted() {
        let p = Posted::parse(
            "s.0.rows=%09Resident%09Visitor%0D%0ALaunch%09%245%09%2410%0D%0A%0D%0A&s.1.rows=+a+%7C+b+",
        );
        let defs = vec![def(
            json!({"name": "rows", "label": "R", "kind": "text", "cardinality": 0}),
        )];
        assert_eq!(
            read_section(&p, "s.0.", "table", &defs)["rows"],
            json!(["| Resident | Visitor", "Launch | $5 | $10"]),
            "the empty corner is kept"
        );
        assert_eq!(
            read_section(&p, "s.1.", "hours", &defs)["rows"],
            json!(["a | b"]),
            "another type's lines are its own"
        );
        assert!(read_section(&p, "s.2.", "table", &defs).is_empty());
    }

    #[test]
    fn reads_term_checkboxes() {
        let p = Posted::parse("v.topics=a1&v.topics=b2&v.dept=c3");
        let defs: Vec<FieldDef> = vec![
            def(
                json!({"name": "topics", "label": "T", "kind": "reference", "target": "term", "cardinality": 0}),
            ),
            def(json!({"name": "dept", "label": "D", "kind": "reference", "target": "term"})),
            def(
                json!({"name": "none", "label": "N", "kind": "reference", "target": "term", "cardinality": 0}),
            ),
        ];
        let v = read_values(&p, "v.", &defs);
        assert_eq!(v["topics"], json!(["a1", "b2"]));
        assert_eq!(v["dept"], json!("c3"));
        assert!(!v.contains_key("none"), "no box ticked: no terms");
    }
}
