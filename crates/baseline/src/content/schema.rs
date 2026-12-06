//! Field, content type and section type definitions.
//!
//! The definitions are stored as JSON in `content_type.fields` and `section_type.fields`; this
//! module is the one place that says what that JSON may contain. A field looks like:
//!
//! ```json
//! {"name": "fee", "label": "Fee", "kind": "number", "required": false,
//!  "help": "The standard fee in dollars.", "cardinality": 1, "min": 0, "max": 5000, "decimals": 2}
//! ```
//!
//! Kind-specific validation rules (`max_length`, `min`, `options`, ...) sit beside `kind`.

use super::error::{FieldError, Problem};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Machine names: lower case letter first, then letters, digits and underscores, up to 64.
/// A content type's machine name: `event`, or an extension's `hello.event`.
pub fn valid_type_name(s: &str) -> bool {
    match s.split_once('.') {
        Some((ext, name)) => ext.len() <= 32 && valid_machine_name(ext) && valid_machine_name(name),
        None => valid_machine_name(s),
    }
}

pub fn valid_machine_name(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
}

fn one() -> u32 {
    1
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct FieldDef {
    pub name: String,
    pub label: String,
    #[serde(flatten)]
    pub kind: FieldKind,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub help: String,
    /// Used when an editor adds a new item or section. Validated like any value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    /// 1 = a single value; 0 = any number; n = up to n. Anything but 1 stores a JSON array.
    #[serde(default = "one")]
    pub cardinality: u32,
    /// Set on the parts of an extension's field type (`place__address`, `place__lat`, …):
    /// which field they make up, checked and drawn together (`crate::extensions`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<FieldGroup>,
}

/// The field an extension's field type makes of several parts.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct FieldGroup {
    /// The field's name (`place`); its parts are `place__<part>`.
    pub field: String,
    pub label: String,
    /// The extension's field type, `hello.location`.
    pub field_type: String,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RefTarget {
    Content,
    Term,
    Media,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ListOption {
    pub value: String,
    pub label: String,
}

/// How a number reads on the page: `85.00`, `$85.00` or `85%`.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NumberShow {
    #[default]
    Plain,
    /// Dollars, with thousands separated. TODO(sites): the site's currency.
    Money,
    Percent,
}

impl NumberShow {
    pub fn is_plain(&self) -> bool {
        *self == NumberShow::Plain
    }

    pub fn parse(s: &str) -> NumberShow {
        match s {
            "money" => NumberShow::Money,
            "percent" => NumberShow::Percent,
            _ => NumberShow::Plain,
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            NumberShow::Plain => "plain",
            NumberShow::Money => "money",
            NumberShow::Percent => "percent",
        }
    }

    /// `1284.5` with 2 decimals: `1284.50`, `$1,284.50`, `1284.50%`.
    pub fn format(&self, n: f64, decimals: u8) -> String {
        let plain = format!("{n:.prec$}", prec = usize::from(decimals));
        match self {
            NumberShow::Plain => plain,
            NumberShow::Percent => format!("{plain}%"),
            NumberShow::Money => {
                let (sign, digits) = match plain.strip_prefix('-') {
                    Some(d) => ("-", d),
                    None => ("", plain.as_str()),
                };
                let (int, frac) = digits.split_once('.').unwrap_or((digits, ""));
                let mut grouped = String::new();
                for (i, c) in int.chars().enumerate() {
                    if i > 0 && (int.len() - i).is_multiple_of(3) {
                        grouped.push(',');
                    }
                    grouped.push(c);
                }
                if frac.is_empty() {
                    format!("{sign}${grouped}")
                } else {
                    format!("{sign}${grouped}.{frac}")
                }
            }
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FieldKind {
    /// Plain text, one line or many. No markup.
    Text {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min_length: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_length: Option<u32>,
    },
    /// The constrained HTML subset in `content::html`. `max_length` counts visible characters.
    FormattedText {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_length: Option<u32>,
    },
    Number {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max: Option<f64>,
        /// Decimal places allowed; 0 means whole numbers.
        #[serde(default)]
        decimals: u8,
        /// How visitors see it (S04 "Show on the page as").
        #[serde(default, skip_serializing_if = "NumberShow::is_plain")]
        show: NumberShow,
    },
    Boolean,
    /// `YYYY-MM-DD`, or an RFC 3339 timestamp when `with_time`.
    Date {
        #[serde(default)]
        with_time: bool,
    },
    /// `{"url": "https://..." | "/path", "title": "optional link text"}`
    Link,
    Email,
    /// A uuid string. The target tables come later, so there is no foreign key yet.
    Reference {
        target: RefTarget,
        /// For content references: which content types may be chosen (empty = any).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        content_types: Vec<String>,
        /// For term references: which taxonomies the terms may come from (empty = any).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        vocabularies: Vec<String>,
    },
    /// A media uuid string (no foreign key yet).
    Media,
    /// One of the option values.
    List {
        options: Vec<ListOption>,
    },
}

impl FieldKind {
    pub fn name(&self) -> &'static str {
        match self {
            FieldKind::Text { .. } => "text",
            FieldKind::FormattedText { .. } => "formatted_text",
            FieldKind::Number { .. } => "number",
            FieldKind::Boolean => "boolean",
            FieldKind::Date { .. } => "date",
            FieldKind::Link => "link",
            FieldKind::Email => "email",
            FieldKind::Reference { .. } => "reference",
            FieldKind::Media => "media",
            FieldKind::List { .. } => "list",
        }
    }
}

/// A content type default section: what a new item starts with.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct DefaultSection {
    #[serde(rename = "type")]
    pub section_type: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub hint: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ContentType {
    pub machine_name: String,
    pub label: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_type_icon")]
    pub icon: String,
    pub fields: Vec<FieldDef>,
    #[serde(default)]
    pub default_sections: Vec<DefaultSection>,
    /// Section types an editor may add. On write, the ones that are allowed everywhere may be
    /// left out; on read, they are included.
    #[serde(default)]
    pub allowed_section_types: Vec<String>,
    #[serde(default)]
    pub url_pattern: Option<String>,
}

fn default_type_icon() -> String {
    "file-text".into()
}
fn default_section_icon() -> String {
    "square".into()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SectionType {
    pub machine_name: String,
    pub label: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_section_icon")]
    pub icon: String,
    pub fields: Vec<FieldDef>,
    /// "Every content type" (S06).
    #[serde(default)]
    pub allowed_everywhere: bool,
    /// Content types this section can be added to, when not allowed everywhere.
    #[serde(default)]
    pub allowed_on: Vec<String>,
}

/// Lucide icon names are kebab-case words.
fn valid_icon(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

/// Checks a list of field definitions; errors are reported under `prefix`.
pub fn check_fields(prefix: &str, fields: &[FieldDef], errors: &mut Vec<FieldError>) {
    let mut seen = std::collections::HashSet::new();
    for (i, f) in fields.iter().enumerate() {
        let at = format!("{prefix}[{i}]");
        if !valid_machine_name(&f.name) {
            errors.push(FieldError::new(
                format!("{at}.name"),
                "machine_name",
                "Use lower case letters, digits and underscores, starting with a letter.",
            ));
        }
        if !seen.insert(f.name.as_str()) {
            errors.push(FieldError::new(
                format!("{at}.name"),
                "duplicate",
                format!("There is already a field called {}.", f.name),
            ));
        }
        if f.label.trim().is_empty() {
            errors.push(FieldError::new(
                format!("{at}.label"),
                "required",
                "Give the field a label.",
            ));
        }
        match &f.kind {
            FieldKind::Text {
                min_length: Some(a),
                max_length: Some(b),
            } if a > b => errors.push(FieldError::new(
                &at,
                "range",
                "The minimum length is more than the maximum.",
            )),
            FieldKind::Number {
                min: Some(a),
                max: Some(b),
                ..
            } if a > b => errors.push(FieldError::new(
                &at,
                "range",
                "The minimum is more than the maximum.",
            )),
            FieldKind::Number { decimals, .. } if *decimals > 10 => errors.push(FieldError::new(
                format!("{at}.decimals"),
                "range",
                "Use 10 decimal places or fewer.",
            )),
            FieldKind::List { options } => {
                if options.is_empty() {
                    errors.push(FieldError::new(
                        format!("{at}.options"),
                        "required",
                        "A list needs at least one option.",
                    ));
                }
                let mut vals = std::collections::HashSet::new();
                for o in options {
                    if o.value.is_empty() || !vals.insert(o.value.as_str()) {
                        errors.push(FieldError::new(
                            format!("{at}.options"),
                            "duplicate",
                            "Option values must be unique and not empty.",
                        ));
                        break;
                    }
                }
            }
            _ => {}
        }
        if let Some(d) = &f.default
            && !d.is_null()
        {
            let mut errs = Vec::new();
            super::validate::check_field(&format!("{at}.default"), f, Some(d), &mut errs);
            errors.extend(errs);
        }
    }
}

impl ContentType {
    pub fn check(&self) -> Result<(), Problem> {
        let mut errors = Vec::new();
        if !valid_machine_name(&self.machine_name) {
            errors.push(FieldError::new(
                "machine_name",
                "machine_name",
                "Use lower case letters, digits and underscores, starting with a letter.",
            ));
        }
        if self.label.trim().is_empty() {
            errors.push(FieldError::new(
                "label",
                "required",
                "Give the type a name.",
            ));
        }
        if !valid_icon(&self.icon) {
            errors.push(FieldError::new(
                "icon",
                "icon",
                "Use a Lucide icon name, like file-text.",
            ));
        }
        check_fields("fields", &self.fields, &mut errors);
        // Every item has a title: lists, search and the page heading rely on it.
        match self.fields.iter().find(|f| f.name == "title") {
            Some(FieldDef {
                kind: FieldKind::Text { .. },
                required: true,
                cardinality: 1,
                group: None,
                ..
            }) => {}
            _ => errors.push(FieldError::new(
                "fields",
                "title",
                "A content type needs a required, single plain-text field named title.",
            )),
        }
        if let Some(p) = &self.url_pattern
            && let Err(msg) = super::path::check_pattern(p)
        {
            errors.push(FieldError::new("url_pattern", "pattern", msg));
        }
        Problem::from_errors(errors)
    }
}

impl SectionType {
    pub fn check(&self) -> Result<(), Problem> {
        let mut errors = Vec::new();
        if !valid_machine_name(&self.machine_name) {
            errors.push(FieldError::new(
                "machine_name",
                "machine_name",
                "Use lower case letters, digits and underscores, starting with a letter.",
            ));
        }
        if self.label.trim().is_empty() {
            errors.push(FieldError::new(
                "label",
                "required",
                "Give the section a name.",
            ));
        }
        if !valid_icon(&self.icon) {
            errors.push(FieldError::new(
                "icon",
                "icon",
                "Use a Lucide icon name, like megaphone.",
            ));
        }
        check_fields("fields", &self.fields, &mut errors);
        Problem::from_errors(errors)
    }
}

/// An existing field's kind is set when the field is made (S04: "Read-only"). Changing the
/// rules is fine; changing the kind would strand stored values.
pub fn check_kinds_unchanged(old: &[FieldDef], new: &[FieldDef]) -> Result<(), Problem> {
    let mut errors = Vec::new();
    for (i, f) in new.iter().enumerate() {
        if let Some(o) = old.iter().find(|o| o.name == f.name)
            && o.kind.name() != f.kind.name()
        {
            errors.push(FieldError::new(
                format!("fields[{i}].kind"),
                "kind_fixed",
                format!(
                    "{} is a {} field. A field's kind cannot change; add a new field instead.",
                    f.label,
                    o.kind.name()
                ),
            ));
        }
    }
    Problem::from_errors(errors)
}
