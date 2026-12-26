//! Validates field values and sections against the stored schema.

use super::error::{FieldError, Problem};
use super::html;
use super::schema::{ContentType, FieldDef, FieldKind, SectionType};
use super::table;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

/// A section as stored in a revision. `id` is stable across revisions, so suggestions and the
/// revision compare can follow a section as it moves.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Section {
    pub id: Uuid,
    #[serde(rename = "type")]
    pub section_type: String,
    #[serde(default)]
    pub values: Map<String, Value>,
}

/// A section as sent by a client: a new section has no id yet.
#[derive(Clone, Debug, Deserialize)]
pub struct SectionInput {
    #[serde(default)]
    pub id: Option<Uuid>,
    #[serde(rename = "type")]
    pub section_type: String,
    #[serde(default)]
    pub values: Map<String, Value>,
}

/// Fills missing values with field defaults (used for new items and new sections).
pub fn apply_defaults(fields: &[FieldDef], values: &mut Map<String, Value>) {
    for f in fields {
        if let Some(d) = &f.default
            && !d.is_null()
            && values.get(&f.name).is_none_or(Value::is_null)
        {
            values.insert(f.name.clone(), d.clone());
        }
    }
}

/// How strictly to check. A draft may be incomplete: required fields (other than an item's
/// title) are enforced only when the item is submitted, scheduled or published.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Draft,
    Complete,
}

/// Checks a set of values against field definitions. Unknown keys are errors.
pub fn check_values(
    prefix: &str,
    fields: &[FieldDef],
    values: &Map<String, Value>,
    errors: &mut Vec<FieldError>,
    mode: Mode,
) {
    for f in fields {
        let path = format!("{prefix}.{}", f.name);
        let skip_required = mode == Mode::Draft && path != "values.title";
        if skip_required && values.get(&f.name).is_none_or(is_empty) {
            continue;
        }
        check_field(&path, f, values.get(&f.name), errors);
    }
    for k in values.keys() {
        if !fields.iter().any(|f| &f.name == k) {
            errors.push(FieldError::new(
                format!("{prefix}.{k}"),
                "unknown_field",
                format!("There is no field called {k}."),
            ));
        }
    }
}

fn is_empty(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::String(s) => s.trim().is_empty(),
        Value::Array(a) => a.is_empty(),
        _ => false,
    }
}

/// Checks one field's value (which may be absent).
pub fn check_field(
    path: &str,
    def: &FieldDef,
    value: Option<&Value>,
    errors: &mut Vec<FieldError>,
) {
    let value = match value {
        Some(v) if !is_empty(v) => v,
        _ => {
            if def.required {
                errors.push(FieldError::new(
                    path,
                    "required",
                    format!("{} is required.", def.label),
                ));
            }
            return;
        }
    };
    if def.cardinality == 1 {
        check_one(path, def, value, errors);
        return;
    }
    let Some(items) = value.as_array() else {
        errors.push(FieldError::new(
            path,
            "type",
            format!("{} takes a list of values.", def.label),
        ));
        return;
    };
    if def.cardinality > 0 && items.len() > def.cardinality as usize {
        errors.push(FieldError::new(
            path,
            "cardinality",
            format!("{} takes up to {} values.", def.label, def.cardinality),
        ));
    }
    for (i, v) in items.iter().enumerate() {
        let p = format!("{path}[{i}]");
        if is_empty(v) {
            errors.push(FieldError::new(p, "required", "Remove empty entries."));
        } else {
            check_one(&p, def, v, errors);
        }
    }
}

fn check_one(path: &str, def: &FieldDef, v: &Value, errors: &mut Vec<FieldError>) {
    let mut err = |code: &'static str, msg: String| errors.push(FieldError::new(path, code, msg));
    let label = &def.label;
    match &def.kind {
        FieldKind::Text {
            min_length,
            max_length,
        } => {
            let Some(s) = v.as_str() else {
                return err("type", format!("{label} must be text."));
            };
            if s.chars().any(|c| c.is_control() && c != '\n' && c != '\t') {
                return err("type", format!("{label} contains control characters."));
            }
            let n = s.chars().count() as u32;
            if let Some(max) = max_length
                && n > *max
            {
                err(
                    "max_length",
                    format!("{label} is {n} characters; the limit is {max}."),
                );
            }
            if let Some(min) = min_length
                && n < *min
            {
                err(
                    "min_length",
                    format!("{label} needs at least {min} characters."),
                );
            }
        }
        FieldKind::FormattedText { max_length } => {
            let Some(s) = v.as_str() else {
                return err("type", format!("{label} must be formatted text (HTML)."));
            };
            match html::check(s) {
                Err(msg) => err("html", msg),
                Ok(c) => {
                    let n = c.text.trim().chars().count() as u32;
                    if let Some(max) = max_length
                        && n > *max
                    {
                        err(
                            "max_length",
                            format!("{label} is {n} characters; the limit is {max}."),
                        );
                    }
                }
            }
        }
        FieldKind::Number {
            min, max, decimals, ..
        } => {
            let Some(n) = v.as_f64().filter(|n| n.is_finite()) else {
                return err("type", format!("{label} must be a number."));
            };
            if let Some(min) = min
                && n < *min
            {
                err("min", format!("{label} must be at least {min}."));
            }
            if let Some(max) = max
                && n > *max
            {
                err("max", format!("{label} must be at most {max}."));
            }
            let scaled = n * 10f64.powi(i32::from(*decimals));
            if (scaled - scaled.round()).abs() > 1e-6 {
                err(
                    "decimals",
                    if *decimals == 0 {
                        format!("{label} must be a whole number.")
                    } else {
                        format!("{label} takes up to {decimals} decimal places.")
                    },
                );
            }
        }
        FieldKind::Boolean => {
            if !v.is_boolean() {
                err("type", format!("{label} must be true or false."));
            }
        }
        FieldKind::Date { with_time } => {
            let ok = v.as_str().is_some_and(|s| {
                if *with_time {
                    chrono::DateTime::parse_from_rfc3339(s).is_ok()
                } else {
                    chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok()
                }
            });
            if !ok {
                err(
                    "type",
                    if *with_time {
                        format!("{label} must be a date and time like 2026-12-15T08:00:00-05:00.")
                    } else {
                        format!("{label} must be a date like 2026-12-15.")
                    },
                );
            }
        }
        FieldKind::Link => {
            let url = v.get("url").and_then(Value::as_str);
            let title_ok = match v.get("title") {
                None | Some(Value::Null) => true,
                Some(Value::String(t)) => t.chars().count() <= 200,
                _ => false,
            };
            let extra = v
                .as_object()
                .is_some_and(|o| o.keys().any(|k| k != "url" && k != "title"));
            match url {
                Some(u) if html::safe_href(u) && title_ok && !extra && u.len() <= 2048 => {}
                Some(_) if !title_ok || extra => err(
                    "type",
                    format!("{label} takes a url and an optional title of up to 200 characters."),
                ),
                Some(u) => err(
                    "url",
                    format!(
                        "The address {u} must start with https://, http://, mailto:, tel:, / or #."
                    ),
                ),
                None => err(
                    "type",
                    format!("{label} must be {{\"url\": ..., \"title\": ...}}."),
                ),
            }
        }
        FieldKind::Email => {
            if !v.as_str().is_some_and(valid_email) {
                err(
                    "email",
                    format!("{label} must be an email address like name@example.org."),
                );
            }
        }
        FieldKind::Reference { .. } | FieldKind::Media => {
            if v.as_str().and_then(|s| Uuid::parse_str(s).ok()).is_none() {
                err("type", format!("{label} must be an id (a uuid)."));
            }
        }
        FieldKind::List { options } => {
            if !v
                .as_str()
                .is_some_and(|s| options.iter().any(|o| o.value == s))
            {
                let names: Vec<&str> = options.iter().map(|o| o.value.as_str()).collect();
                err(
                    "option",
                    format!("{label} must be one of: {}.", names.join(", ")),
                );
            }
        }
    }
}

pub(crate) fn valid_email(s: &str) -> bool {
    let Some((local, domain)) = s.rsplit_once('@') else {
        return false;
    };
    s.len() <= 254
        && !local.is_empty()
        && local.len() <= 64
        && !s.chars().any(|c| c.is_whitespace() || c.is_control())
        && !local.contains('@')
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && !domain.contains("..")
}

/// Drops values left behind by a deleted or replaced field (`content::fields`): keys no longer
/// in the schema whose value is exactly what `base` (the revision being edited or restored)
/// stores. A client that sends the whole item back unchanged then saves cleanly, while a key
/// it made up is still refused as `unknown_field`.
pub fn drop_orphans(
    ct: &ContentType,
    section_types: &HashMap<String, SectionType>,
    values: &mut Map<String, Value>,
    sections: &mut [SectionInput],
    base_values: &Value,
    base_sections: &Value,
) {
    let stale = |fields: &[FieldDef], k: &str, v: &Value, base: Option<&Value>| {
        !fields.iter().any(|f| f.name == k) && base.and_then(|b| b.get(k)) == Some(v)
    };
    values.retain(|k, v| !stale(&ct.fields, k, v, Some(base_values)));
    let base: Vec<Section> = serde_json::from_value(base_sections.clone()).unwrap_or_default();
    for s in sections.iter_mut() {
        let (Some(id), Some(st)) = (s.id, section_types.get(&s.section_type)) else {
            continue;
        };
        let Some(old) = base.iter().find(|b| b.id == id) else {
            continue;
        };
        let old = Value::Object(old.values.clone());
        s.values.retain(|k, v| !stale(&st.fields, k, v, Some(&old)));
    }
}

/// The validated contents of a revision.
pub struct Checked {
    pub title: String,
    pub values: Map<String, Value>,
    pub sections: Vec<Section>,
}

/// Validates a whole revision: item fields, then each section against its type and against the
/// content type's allowed sections. New sections get ids and their field defaults, and a
/// table's rows are put in the form they are kept in ([`table::tidy`]).
pub fn check_revision(
    ct: &ContentType,
    section_types: &HashMap<String, SectionType>,
    values: Map<String, Value>,
    sections: Vec<SectionInput>,
    mode: Mode,
) -> Result<Checked, Problem> {
    let mut errors = Vec::new();
    check_values("values", &ct.fields, &values, &mut errors, mode);
    let mut out = Vec::with_capacity(sections.len());
    let mut ids = HashSet::new();
    for (i, s) in sections.into_iter().enumerate() {
        let at = format!("sections[{i}]");
        let Some(st) = section_types.get(&s.section_type) else {
            // A section of an extension that is off or removed (`hello.greeting`): kept as it
            // is, drawing nothing, so it shows again when the extension is back.
            if let (true, Some(id)) = (s.section_type.contains('.'), s.id) {
                if !ids.insert(id) {
                    errors.push(FieldError::new(
                        format!("{at}.id"),
                        "duplicate",
                        "Two sections have the same id.",
                    ));
                }
                out.push(Section {
                    id,
                    section_type: s.section_type,
                    values: s.values,
                });
                continue;
            }
            errors.push(FieldError::new(
                format!("{at}.type"),
                "unknown_section_type",
                format!("There is no section type called {}.", s.section_type),
            ));
            continue;
        };
        if !ct.allowed_section_types.contains(&s.section_type) {
            errors.push(FieldError::new(
                format!("{at}.type"),
                "section_not_allowed",
                format!("{} sections cannot be added to a {}.", st.label, ct.label),
            ));
        }
        let mut values = s.values;
        if s.id.is_none() {
            apply_defaults(&st.fields, &mut values);
        }
        let table = table::is_table(&s.section_type, &st.fields);
        if table {
            table::tidy(&mut values);
        }
        let id = s.id.unwrap_or_else(Uuid::now_v7);
        if !ids.insert(id) {
            errors.push(FieldError::new(
                format!("{at}.id"),
                "duplicate",
                "Two sections have the same id.",
            ));
        }
        check_values(
            &format!("{at}.values"),
            &st.fields,
            &values,
            &mut errors,
            mode,
        );
        if table {
            table::check(&format!("{at}.values"), &values, &mut errors, mode);
        }
        out.push(Section {
            id,
            section_type: s.section_type,
            values,
        });
    }
    Problem::from_errors(errors)?;
    let title = values
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    Ok(Checked {
        title,
        values,
        sections: out,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn field(v: Value) -> FieldDef {
        serde_json::from_value(v).unwrap()
    }

    fn errs(def: &FieldDef, v: Value) -> Vec<&'static str> {
        let mut e = Vec::new();
        check_field("x", def, Some(&v), &mut e);
        e.into_iter().map(|e| e.code).collect()
    }

    #[test]
    fn kinds() {
        let text = field(
            json!({"name": "t", "label": "T", "kind": "text", "max_length": 5, "required": true}),
        );
        assert!(errs(&text, json!("abc")).is_empty());
        assert_eq!(errs(&text, json!("abcdef")), ["max_length"]);
        assert_eq!(errs(&text, json!("  ")), ["required"]);
        assert_eq!(errs(&text, json!(3)), ["type"]);

        let num = field(
            json!({"name": "n", "label": "N", "kind": "number", "min": 0, "max": 5000, "decimals": 2}),
        );
        assert!(errs(&num, json!(85.25)).is_empty());
        assert_eq!(errs(&num, json!(85.255)), ["decimals"]);
        assert_eq!(errs(&num, json!(-1)), ["min"]);
        assert_eq!(errs(&num, json!("85")), ["type"]);

        let date = field(json!({"name": "d", "label": "D", "kind": "date"}));
        assert!(errs(&date, json!("2026-12-15")).is_empty());
        assert_eq!(errs(&date, json!("2026-13-15")), ["type"]);
        let dt = field(json!({"name": "d", "label": "D", "kind": "date", "with_time": true}));
        assert!(errs(&dt, json!("2026-12-15T08:00:00-05:00")).is_empty());

        let link = field(json!({"name": "l", "label": "L", "kind": "link"}));
        assert!(errs(&link, json!({"url": "/permits", "title": "Permits"})).is_empty());
        assert_eq!(errs(&link, json!({"url": "javascript:alert(1)"})), ["url"]);
        assert_eq!(errs(&link, json!("/permits")), ["type"]);

        let email = field(json!({"name": "e", "label": "E", "kind": "email"}));
        assert!(errs(&email, json!("permits@portalder.gov")).is_empty());
        assert_eq!(errs(&email, json!("nope")), ["email"]);

        let r = field(json!({"name": "r", "label": "R", "kind": "reference", "target": "term"}));
        assert!(errs(&r, json!(Uuid::now_v7().to_string())).is_empty());
        assert_eq!(errs(&r, json!("x")), ["type"]);

        let list = field(json!({"name": "c", "label": "C", "kind": "list",
            "options": [{"value": "a", "label": "A"}]}));
        assert!(errs(&list, json!("a")).is_empty());
        assert_eq!(errs(&list, json!("b")), ["option"]);

        let many = field(json!({"name": "m", "label": "M", "kind": "text", "cardinality": 2}));
        assert!(errs(&many, json!(["a", "b"])).is_empty());
        assert_eq!(errs(&many, json!(["a", "b", "c"])), ["cardinality"]);
        assert_eq!(errs(&many, json!("a")), ["type"]);

        let ft =
            field(json!({"name": "f", "label": "F", "kind": "formatted_text", "max_length": 3}));
        assert!(errs(&ft, json!("<p>abc</p>")).is_empty());
        assert_eq!(errs(&ft, json!("<p>abcd</p>")), ["max_length"]);
        assert_eq!(errs(&ft, json!("<script></script>")), ["html"]);
    }
}
