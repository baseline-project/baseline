//! Field kinds as the admin shows them (S03), a field's rules in words (S02, S06), and reading
//! a field settings form (S04) back into a [`FieldDef`].

use super::form::Form;
use crate::content::error::FieldError;
use crate::content::schema::{FieldDef, FieldKind, ListOption, NumberShow, RefTarget};
use serde_json::Value;
use std::collections::HashMap;

pub struct KindInfo {
    /// In addresses: `?kind=number`.
    pub code: &'static str,
    pub label: &'static str,
    pub icon: &'static str,
    pub example: &'static str,
    /// Extra words a search matches.
    pub words: &'static str,
}

/// Every kind an editor can add, in the frame's order.
pub const KINDS: &[KindInfo] = &[
    KindInfo {
        code: "text",
        label: "Short text",
        icon: "type",
        example: "A title or a name",
        words: "plain string line words",
    },
    KindInfo {
        code: "formatted_text",
        label: "Formatted text",
        icon: "align-left",
        example: "A paragraph with bold and links",
        words: "rich html body paragraph",
    },
    KindInfo {
        code: "number",
        label: "Number",
        icon: "hash",
        example: "A fee of 85",
        words: "integer decimal amount money price",
    },
    KindInfo {
        code: "date",
        label: "Date and time",
        icon: "calendar-clock",
        example: "Dec 15, 8:00 am",
        words: "day when time calendar",
    },
    KindInfo {
        code: "list",
        label: "Choice",
        icon: "list-checks",
        example: "Mon to Fri, or Weekends",
        words: "list options select pick",
    },
    KindInfo {
        code: "boolean",
        label: "Yes or no",
        icon: "toggle-left",
        example: "Open on holidays",
        words: "boolean checkbox true false switch",
    },
    KindInfo {
        code: "link",
        label: "Link",
        icon: "link",
        example: "A page or a website",
        words: "url address web",
    },
    KindInfo {
        code: "media",
        label: "Image or file",
        icon: "image",
        example: "A photo or a PDF form",
        words: "media picture photo document pdf upload",
    },
    KindInfo {
        code: "reference_content",
        label: "Reference to content",
        icon: "file-symlink",
        example: "A department",
        words: "relation page item entity",
    },
    KindInfo {
        code: "reference_term",
        label: "Reference to a term",
        icon: "tag",
        example: "A topic",
        words: "taxonomy category tag vocabulary",
    },
    KindInfo {
        code: "email",
        label: "Email",
        icon: "mail",
        example: "clerk@portalder.gov",
        words: "mail address contact",
    },
];

pub fn info(code: &str) -> Option<&'static KindInfo> {
    KINDS.iter().find(|k| k.code == code)
}

/// The admin's code for a stored kind.
pub fn code(k: &FieldKind) -> &'static str {
    match k {
        FieldKind::Text { .. } => "text",
        FieldKind::FormattedText { .. } => "formatted_text",
        FieldKind::Number { .. } => "number",
        FieldKind::Boolean => "boolean",
        FieldKind::Date { .. } => "date",
        FieldKind::Link => "link",
        FieldKind::Email => "email",
        FieldKind::Reference {
            target: RefTarget::Content,
            ..
        } => "reference_content",
        FieldKind::Reference {
            target: RefTarget::Term,
            ..
        } => "reference_term",
        FieldKind::Reference {
            target: RefTarget::Media,
            ..
        }
        | FieldKind::Media => "media",
        FieldKind::List { .. } => "list",
    }
}

pub fn info_of(k: &FieldKind) -> &'static KindInfo {
    info(code(k)).expect("every kind has a code")
}

/// A new kind with no rules yet.
pub fn blank(code: &str) -> Option<FieldKind> {
    Some(match code {
        "text" => FieldKind::Text {
            min_length: None,
            max_length: None,
        },
        "formatted_text" => FieldKind::FormattedText { max_length: None },
        "number" => FieldKind::Number {
            min: None,
            max: None,
            decimals: 0,
            show: NumberShow::Plain,
        },
        "date" => FieldKind::Date { with_time: false },
        "list" => FieldKind::List {
            options: Vec::new(),
        },
        "boolean" => FieldKind::Boolean,
        "link" => FieldKind::Link,
        "media" => FieldKind::Media,
        "reference_content" => FieldKind::Reference {
            target: RefTarget::Content,
            content_types: Vec::new(),
            vocabularies: Vec::new(),
        },
        "reference_term" => FieldKind::Reference {
            target: RefTarget::Term,
            content_types: Vec::new(),
            vocabularies: Vec::new(),
        },
        "email" => FieldKind::Email,
        _ => return None,
    })
}

/// Kinds matching a search: every word must appear in the label, example or extra words.
pub fn search(q: &str) -> Vec<&'static KindInfo> {
    let words: Vec<String> = q.split_whitespace().map(str::to_lowercase).collect();
    KINDS
        .iter()
        .filter(|k| {
            let hay = format!("{} {} {}", k.label, k.example, k.words).to_lowercase();
            words.iter().all(|w| hay.contains(w.as_str()))
        })
        .collect()
}

fn num(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        super::thousands(n as i64)
    } else {
        n.to_string()
    }
}

/// "Required, 80 characters", "Optional, up to 3 from Department": a field's rules in words.
/// `types` maps content type machine names to labels.
pub fn rules(f: &FieldDef, types: &HashMap<String, String>) -> String {
    let mut parts: Vec<String> = vec![if f.required { "Required" } else { "Optional" }.into()];
    match f.cardinality {
        1 => {}
        0 => parts.push("any number".into()),
        n => parts.push(format!("up to {n}")),
    }
    match &f.kind {
        FieldKind::Text {
            min_length,
            max_length,
        } => match (min_length, max_length) {
            (Some(a), Some(b)) => parts.push(format!("{a} to {b} characters")),
            (None, Some(b)) => parts.push(format!("{b} characters")),
            (Some(a), None) => parts.push(format!("at least {a} characters")),
            _ => {}
        },
        FieldKind::FormattedText {
            max_length: Some(b),
        } => parts.push(format!("{b} characters")),
        FieldKind::Number {
            min, max, decimals, ..
        } => {
            match (min, max) {
                (Some(a), Some(b)) => parts.push(format!("{} to {}", num(*a), num(*b))),
                (Some(a), None) => parts.push(format!("at least {}", num(*a))),
                (None, Some(b)) => parts.push(format!("up to {}", num(*b))),
                _ => {}
            }
            if *decimals > 0 {
                parts.push(format!(
                    "{decimals} decimal place{}",
                    if *decimals == 1 { "" } else { "s" }
                ));
            }
        }
        FieldKind::Date { with_time: true } => parts.push("with a time".into()),
        FieldKind::List { options } => {
            let mut labels: Vec<&str> = options.iter().map(|o| o.label.as_str()).collect();
            let more = labels.len().saturating_sub(3);
            labels.truncate(3);
            let mut s = labels.join(", ");
            if more > 0 {
                s.push_str(&format!(" and {more} more"));
            }
            parts.push(s);
        }
        FieldKind::Reference {
            target: RefTarget::Content,
            content_types,
            ..
        } if !content_types.is_empty() => {
            let names: Vec<&str> = content_types
                .iter()
                .map(|t| types.get(t).map_or(t.as_str(), String::as_str))
                .collect();
            parts.push(names.join(" or "));
        }
        _ => {}
    }
    // "Optional, up to 3" reads better as "Optional, up to 3 from Topics"; keep it short.
    parts.join(", ")
}

/// The sample as visitors see it on the page (numbers in their chosen form).
pub fn shown(f: &FieldDef) -> String {
    if let FieldKind::Number { decimals, show, .. } = &f.kind {
        let n = f.default.as_ref().and_then(Value::as_f64).unwrap_or(85.0);
        return show.format(n, *decimals);
    }
    sample(f)
}

/// What the "how visitors see it" preview shows for a field.
pub fn sample(f: &FieldDef) -> String {
    if let Some(d) = &f.default {
        match (&f.kind, d) {
            (FieldKind::List { options }, Value::String(v)) => {
                if let Some(o) = options.iter().find(|o| &o.value == v) {
                    return o.label.clone();
                }
            }
            (FieldKind::Boolean, Value::Bool(b)) => {
                return if *b { "Yes" } else { "No" }.into();
            }
            (FieldKind::Number { decimals, .. }, Value::Number(n)) => {
                return format!("{:.*}", *decimals as usize, n.as_f64().unwrap_or(0.0));
            }
            (_, Value::String(s)) => return s.clone(),
            (_, Value::Object(o)) => {
                if let Some(Value::String(u)) = o.get("url") {
                    return u.clone();
                }
            }
            _ => {}
        }
    }
    match &f.kind {
        FieldKind::Number { decimals, .. } => format!("{:.*}", *decimals as usize, 85.0),
        FieldKind::List { options } => options
            .first()
            .map_or_else(|| "Mon to Fri".into(), |o| o.label.clone()),
        FieldKind::Boolean => "Yes".into(),
        FieldKind::Date { with_time: true } => "December 15, 2026, 8:00 am".into(),
        FieldKind::Date { .. } => "December 15, 2026".into(),
        k => info_of(k).example.into(),
    }
}

/// The value the default input shows.
pub fn default_text(f: &FieldDef) -> String {
    match &f.default {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => if *b { "yes" } else { "no" }.into(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Object(o)) => o
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        Some(v) => v.to_string(),
    }
}

/// `value | Label` (or just `Label`) per line.
pub fn options_text(f: &FieldDef) -> String {
    match &f.kind {
        FieldKind::List { options } => options
            .iter()
            .map(|o| {
                if o.value == machine(&o.label) {
                    o.label.clone()
                } else {
                    format!("{} | {}", o.value, o.label)
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// `Good news` → `good_news`.
pub fn machine(label: &str) -> String {
    let mut out = String::new();
    for c in label.trim().chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('_') {
            out.push('_');
        }
    }
    out.trim_end_matches('_').to_owned()
}

fn opt_u32(form: &Form, key: &str, errors: &mut Vec<FieldError>) -> Option<u32> {
    let v = form.get(key).trim();
    if v.is_empty() {
        return None;
    }
    match v.parse::<u32>() {
        Ok(n) => Some(n),
        Err(_) => {
            errors.push(FieldError::new(
                key,
                "number",
                "Use a whole number, or leave it empty.",
            ));
            None
        }
    }
}

fn opt_f64(form: &Form, key: &str, errors: &mut Vec<FieldError>) -> Option<f64> {
    let v = form.get(key).trim().replace(',', "");
    if v.is_empty() {
        return None;
    }
    match v.parse::<f64>() {
        Ok(n) if n.is_finite() => Some(n),
        _ => {
            errors.push(FieldError::new(
                key,
                "number",
                "Use a number, or leave it empty.",
            ));
            None
        }
    }
}

/// Reads the S04 form into a field of kind `code` called `name`. Errors use the form's names.
pub fn from_form(form: &Form, code: &str, name: &str) -> Result<FieldDef, Vec<FieldError>> {
    let mut errors = Vec::new();
    let kind = match blank(code) {
        Some(FieldKind::Text { .. }) => FieldKind::Text {
            min_length: opt_u32(form, "min_length", &mut errors),
            max_length: opt_u32(form, "max_length", &mut errors),
        },
        Some(FieldKind::FormattedText { .. }) => FieldKind::FormattedText {
            max_length: opt_u32(form, "max_length", &mut errors),
        },
        Some(FieldKind::Number { .. }) => FieldKind::Number {
            min: opt_f64(form, "min", &mut errors),
            max: opt_f64(form, "max", &mut errors),
            decimals: form.get("decimals").parse().unwrap_or(0),
            show: NumberShow::parse(form.get("show")),
        },
        Some(FieldKind::Date { .. }) => FieldKind::Date {
            with_time: form.has("with_time"),
        },
        Some(FieldKind::List { .. }) => FieldKind::List {
            options: form
                .get("options")
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(|l| match l.split_once('|') {
                    Some((v, lab)) => ListOption {
                        value: v.trim().to_owned(),
                        label: lab.trim().to_owned(),
                    },
                    None => ListOption {
                        value: machine(l),
                        label: l.to_owned(),
                    },
                })
                .collect(),
        },
        Some(FieldKind::Reference { target, .. }) => FieldKind::Reference {
            target,
            content_types: if target == RefTarget::Content {
                form.all("content_types")
                    .into_iter()
                    .map(str::to_owned)
                    .collect()
            } else {
                Vec::new()
            },
            vocabularies: if target == RefTarget::Term {
                form.all("vocabularies")
                    .into_iter()
                    .map(str::to_owned)
                    .collect()
            } else {
                Vec::new()
            },
        },
        Some(k) => k,
        None => {
            errors.push(FieldError::new("kind", "kind", "Choose a kind of field."));
            FieldKind::Text {
                min_length: None,
                max_length: None,
            }
        }
    };
    let cardinality = match form.get("cardinality") {
        "" => 1,
        v => v.parse().unwrap_or(1),
    };
    let raw = form.get("default").trim();
    let default = if raw.is_empty() || cardinality != 1 {
        None
    } else {
        match &kind {
            FieldKind::Number { .. } => match raw.replace(',', "").parse::<f64>() {
                Ok(n) => serde_json::Number::from_f64(n).map(Value::Number),
                Err(_) => {
                    errors.push(FieldError::new(
                        "default",
                        "number",
                        "The default must be a number.",
                    ));
                    None
                }
            },
            FieldKind::Boolean => match raw {
                "yes" => Some(Value::Bool(true)),
                "no" => Some(Value::Bool(false)),
                _ => None,
            },
            FieldKind::Link => Some(serde_json::json!({ "url": raw })),
            FieldKind::Reference { .. } | FieldKind::Media => None,
            _ => Some(Value::String(raw.to_owned())),
        }
    };
    let field = FieldDef {
        name: name.to_owned(),
        label: form.get("label").trim().to_owned(),
        kind,
        required: form.has("required"),
        help: form.get("help").trim().to_owned(),
        default,
        cardinality,
        group: None,
    };
    if errors.is_empty() {
        Ok(field)
    } else {
        Err(errors)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_number_field() {
        let f = Form::parse(
            "label=Fee&help=Dollars&required=on&min=0&max=5%2C000&decimals=2&default=85&cardinality=1",
        );
        let d = from_form(&f, "number", "fee").unwrap();
        assert_eq!(d.name, "fee");
        assert!(d.required);
        assert_eq!(
            d.kind,
            FieldKind::Number {
                min: Some(0.0),
                max: Some(5000.0),
                decimals: 2,
                show: NumberShow::Plain,
            }
        );
        assert_eq!(
            rules(&d, &HashMap::new()),
            "Required, 0 to 5,000, 2 decimal places"
        );
        assert_eq!(sample(&d), "85.00");
        let money = from_form(
            &Form::parse("label=Fee&decimals=2&show=money"),
            "number",
            "fee",
        )
        .unwrap();
        assert_eq!(shown(&money), "$85.00");
        let bad = from_form(&Form::parse("label=Fee&min=lots"), "number", "fee").unwrap_err();
        assert_eq!(bad[0].path, "min");
    }

    #[test]
    fn reads_choices_and_round_trips_them() {
        let f = Form::parse("label=Tone&options=Notice%0Agood%7C+Good+news%0A%0A");
        let d = from_form(&f, "list", "tone").unwrap();
        let FieldKind::List { options } = &d.kind else {
            panic!()
        };
        assert_eq!(options[0].value, "notice");
        assert_eq!(options[1].value, "good");
        assert_eq!(options_text(&d), "Notice\ngood | Good news");
        assert_eq!(code(&d.kind), "list");
        assert!(search("money").iter().any(|k| k.code == "number"));
        assert_eq!(search("").len(), KINDS.len());
    }
}
