//! What the Drupal site has (discovery) and what each thing becomes here (mapping).
//!
//! Discovery reads `/jsonapi` for the resource types, then Drupal's configuration entities
//! (`field_config`, `field_storage_config`, `node_type`, …) when the account may read them.
//! When it may not (an anonymous import), each bundle's fields are worked out from the first
//! page of its content instead: what a value looks like says what kind of field it is.

use super::source::{Client, next_link};
use crate::content::schema::{
    ContentType, FieldDef, FieldKind, ListOption, NumberShow, RefTarget, SectionType,
    valid_machine_name,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};

/// A Drupal field, from configuration or worked out from content.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct SourceField {
    pub name: String,
    pub label: String,
    /// Drupal's field type: `string`, `text_with_summary`, `entity_reference`, …
    pub field_type: String,
    /// -1 is unlimited.
    pub cardinality: i64,
    pub required: bool,
    /// For references: `node`, `taxonomy_term`, `media`, `paragraph`, `user`, `file`.
    #[serde(default)]
    pub target_type: String,
    #[serde(default)]
    pub target_bundles: Vec<String>,
    #[serde(default)]
    pub allowed: Vec<(String, String)>,
    #[serde(default)]
    pub scale: Option<u8>,
    /// `date` or `datetime`.
    #[serde(default)]
    pub datetime_type: String,
}

/// A node type, paragraph type, media type or vocabulary.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Bundle {
    pub entity: String,
    pub bundle: String,
    pub label: String,
    #[serde(default)]
    pub description: String,
    /// The collection's address.
    pub href: String,
    #[serde(default)]
    pub fields: Vec<SourceField>,
}

/// Everything discovery found.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Schema {
    /// Drupal's configuration was readable (field types are exact, not worked out).
    pub config_readable: bool,
    pub nodes: Vec<Bundle>,
    pub paragraphs: Vec<Bundle>,
    pub media: Vec<Bundle>,
    pub vocabularies: Vec<Bundle>,
    /// Menu id → label.
    pub menus: BTreeMap<String, String>,
    pub users: Option<String>,
    pub menu_links: Option<String>,
    pub redirects: Option<String>,
}

/// Base fields every entity has; they are mapped by hand or have no place here.
const BASE_ATTRS: &[&str] = &[
    "drupal_internal__nid",
    "drupal_internal__vid",
    "drupal_internal__id",
    "drupal_internal__tid",
    "drupal_internal__mid",
    "drupal_internal__revision_id",
    "drupal_internal__fid",
    "langcode",
    "status",
    "title",
    "name",
    "created",
    "changed",
    "promote",
    "sticky",
    "default_langcode",
    "revision_translation_affected",
    "revision_timestamp",
    "revision_log",
    "revision_created",
    "revision_log_message",
    "revision_default",
    "path",
    "description",
    "weight",
    "parent_id",
    "parent_type",
    "parent_field_name",
    "behavior_settings",
    "content_translation_source",
    "content_translation_outdated",
    "content_translation_status",
    "content_translation_created",
    "moderation_state",
    "metatag",
    "publish_on",
    "unpublish_on",
];
const BASE_RELS: &[&str] = &[
    "node_type",
    "paragraph_type",
    "bundle",
    "vid",
    "uid",
    "revision_uid",
    "revision_user",
    "content_translation_uid",
    "parent",
    "thumbnail",
    "media_type",
];

/// `field_event_date` → `Event date`.
pub fn humanise(name: &str) -> String {
    let n = name.strip_prefix("field_").unwrap_or(name);
    let words: Vec<&str> = n.split(['_', '-']).filter(|w| !w.is_empty()).collect();
    let mut s = words.join(" ");
    if let Some(f) = s.get(..1) {
        s = f.to_uppercase() + &s[1..];
    }
    if s.is_empty() { name.to_string() } else { s }
}

/// Any Drupal id as a Baseline machine name: `main-navigation` → `main_navigation`.
pub fn machine(raw: &str) -> String {
    let mut out = String::new();
    for c in raw.trim().chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('_') {
            out.push('_');
        }
    }
    let mut out = out.trim_matches('_').to_string();
    if !out.starts_with(|c: char| c.is_ascii_lowercase()) {
        out = format!("d_{out}");
    }
    let out: String = out.chars().take(64).collect();
    out.trim_end_matches('_').to_string()
}

fn label_cap(s: &str, n: usize) -> String {
    let t = s.trim();
    if t.chars().count() <= n {
        t.to_string()
    } else {
        t.chars().take(n).collect::<String>().trim_end().to_string()
    }
}

/// Every page of a collection (for small configuration lists).
pub async fn fetch_all(client: &Client, href: &str) -> anyhow::Result<Vec<Value>> {
    let mut out = Vec::new();
    let mut next = client.resolve(href);
    let mut pages = 0;
    while let Some(u) = next {
        let doc = client.get(&u).await?;
        if let Some(a) = doc.get("data").and_then(Value::as_array) {
            out.extend(a.iter().cloned());
        }
        next = next_link(&doc).and_then(|n| client.resolve(&n));
        pages += 1;
        if pages > 200 {
            break;
        }
    }
    Ok(out)
}

fn s(v: &Value, k: &str) -> String {
    v.get(k)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn attrs(r: &Value) -> &Value {
    r.get("attributes").unwrap_or(&Value::Null)
}

/// Reads the site's resource types and fields.
pub async fn discover(client: &Client) -> anyhow::Result<Schema> {
    let index = client.get(&client.index_url()).await?;
    let links = index
        .get("links")
        .and_then(Value::as_object)
        .ok_or_else(|| anyhow::anyhow!("/jsonapi did not list any resource types"))?;
    let href = |k: &str| -> Option<String> {
        links.get(k).map(|v| {
            v.get("href")
                .and_then(Value::as_str)
                .or_else(|| v.as_str())
                .unwrap_or_default()
                .to_string()
        })
    };
    let mut schema = Schema::default();
    // Configuration, when this account may read it. A refusal just means "work it out".
    let config = |k: &'static str| {
        let h = href(k);
        async move {
            match h {
                Some(h) => fetch_all(client, &h).await.unwrap_or_default(),
                None => Vec::new(),
            }
        }
    };
    let field_configs = config("field_config--field_config").await;
    let storages = config("field_storage_config--field_storage_config").await;
    let node_types = config("node_type--node_type").await;
    let paragraph_types = config("paragraphs_type--paragraphs_type").await;
    let vocabs = config("taxonomy_vocabulary--taxonomy_vocabulary").await;
    let media_types = config("media_type--media_type").await;
    let menus = config("menu--menu").await;
    schema.config_readable = !field_configs.is_empty();

    // (entity type, field name) → storage.
    let mut storage: HashMap<(String, String), Value> = HashMap::new();
    for st in &storages {
        let a = attrs(st);
        storage.insert((s(a, "entity_type"), s(a, "field_name")), a.clone());
    }
    let mut fields: HashMap<(String, String), Vec<SourceField>> = HashMap::new();
    for fc in &field_configs {
        let a = attrs(fc);
        let (et, bundle, name) = (s(a, "entity_type"), s(a, "bundle"), s(a, "field_name"));
        let st = storage.get(&(et.clone(), name.clone()));
        let settings = a.get("settings").unwrap_or(&Value::Null);
        let st_settings = st.and_then(|s| s.get("settings")).unwrap_or(&Value::Null);
        let mut f = SourceField {
            name: name.clone(),
            label: s(a, "label"),
            field_type: s(a, "field_type"),
            cardinality: st
                .and_then(|s| s.get("cardinality"))
                .and_then(Value::as_i64)
                .unwrap_or(1),
            required: a.get("required").and_then(Value::as_bool).unwrap_or(false),
            target_type: s(st_settings, "target_type"),
            scale: st_settings
                .get("scale")
                .and_then(Value::as_u64)
                .map(|n| n.min(10) as u8),
            datetime_type: s(st_settings, "datetime_type"),
            ..SourceField::default()
        };
        if f.field_type.is_empty()
            && let Some(st) = st
        {
            f.field_type = s(st, "type");
        }
        if let Some(tb) = settings
            .get("handler_settings")
            .and_then(|h| h.get("target_bundles"))
        {
            match tb {
                Value::Object(m) => f.target_bundles = m.keys().cloned().collect(),
                Value::Array(a) => {
                    f.target_bundles = a
                        .iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect()
                }
                _ => {}
            }
            f.target_bundles.sort();
        }
        if let Some(av) = st_settings.get("allowed_values") {
            f.allowed = allowed_values(av);
        }
        if f.field_type == "image" || f.field_type == "file" {
            f.target_type = "file".into();
        }
        if f.field_type == "entity_reference_revisions" && f.target_type.is_empty() {
            f.target_type = "paragraph".into();
        }
        fields.entry((et, bundle)).or_default().push(f);
    }
    for v in fields.values_mut() {
        v.sort_by(|a, b| a.name.cmp(&b.name));
    }

    let label_of =
        |list: &[Value], key: &str, bundle: &str, label_key: &str| -> Option<(String, String)> {
            list.iter().find_map(|c| {
                let a = attrs(c);
                (s(a, key) == bundle).then(|| (s(a, label_key), s(a, "description")))
            })
        };

    let mut keys: Vec<&String> = links.keys().collect();
    keys.sort();
    for key in keys {
        let Some((et, bundle)) = key.split_once("--") else {
            continue;
        };
        let Some(h) = href(key) else { continue };
        let (label, description) = match et {
            "node" => label_of(&node_types, "drupal_internal__type", bundle, "name"),
            "paragraph" => label_of(&paragraph_types, "drupal_internal__id", bundle, "label"),
            "taxonomy_term" => label_of(&vocabs, "drupal_internal__vid", bundle, "name"),
            "media" => label_of(&media_types, "drupal_internal__id", bundle, "label"),
            _ => None,
        }
        .unwrap_or_else(|| (humanise(bundle), String::new()));
        let mut b = Bundle {
            entity: et.to_string(),
            bundle: bundle.to_string(),
            label,
            description,
            href: h.clone(),
            fields: fields
                .remove(&(et.to_string(), bundle.to_string()))
                .unwrap_or_default(),
        };
        match et {
            "node" | "paragraph" | "media" | "taxonomy_term" => {
                if b.fields.is_empty() && et != "taxonomy_term" {
                    // No readable configuration: work the fields out from a page of content.
                    if let Some(u) = client.resolve(&h) {
                        let doc = client.get(&u).await.unwrap_or(Value::Null);
                        let rows = doc
                            .get("data")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default();
                        b.fields = infer_fields(&rows);
                    }
                }
                match et {
                    "node" => schema.nodes.push(b),
                    "paragraph" => schema.paragraphs.push(b),
                    "media" => schema.media.push(b),
                    _ => schema.vocabularies.push(b),
                }
            }
            "user" if bundle == "user" => schema.users = Some(h),
            "menu_link_content" => schema.menu_links = Some(h),
            "redirect" => schema.redirects = Some(h),
            _ => {}
        }
    }
    for m in &menus {
        let a = attrs(m);
        let id = s(a, "drupal_internal__id");
        if !id.is_empty() {
            schema.menus.insert(id, s(a, "label"));
        }
    }
    Ok(schema)
}

fn allowed_values(av: &Value) -> Vec<(String, String)> {
    match av {
        Value::Array(a) => a
            .iter()
            .filter_map(|o| {
                let v = match o.get("value")? {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                let l = o
                    .get("label")
                    .and_then(Value::as_str)
                    .map(String::from)
                    .unwrap_or_else(|| v.clone());
                Some((v, l))
            })
            .collect(),
        Value::Object(m) => m
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap_or(k).to_string()))
            .collect(),
        _ => Vec::new(),
    }
}

/// Works out fields from sample resources (no configuration access).
pub fn infer_fields(rows: &[Value]) -> Vec<SourceField> {
    let mut out: BTreeMap<String, SourceField> = BTreeMap::new();
    let mut lists: HashMap<String, HashSet<String>> = HashMap::new();
    for r in rows {
        if let Some(a) = r.get("attributes").and_then(Value::as_object) {
            for (k, v) in a {
                if BASE_ATTRS.contains(&k.as_str()) || v.is_null() {
                    continue;
                }
                let (many, one) = match v {
                    Value::Array(a) if a.is_empty() => continue,
                    Value::Array(a) => (true, &a[0]),
                    v => (false, v),
                };
                let ty = infer_type(one);
                let f = out.entry(k.clone()).or_insert_with(|| SourceField {
                    name: k.clone(),
                    label: humanise(k),
                    field_type: ty.to_string(),
                    cardinality: 1,
                    ..SourceField::default()
                });
                if many {
                    f.cardinality = -1;
                }
                if f.field_type == "integer" && ty == "float" {
                    f.field_type = "float".into();
                }
                if ty == "string"
                    && let Some(s) = one.as_str()
                {
                    lists.entry(k.clone()).or_default().insert(s.to_string());
                }
            }
        }
        if let Some(rels) = r.get("relationships").and_then(Value::as_object) {
            for (k, v) in rels {
                if BASE_RELS.contains(&k.as_str()) {
                    continue;
                }
                let data = v.get("data").unwrap_or(&Value::Null);
                let (many, first) = match data {
                    Value::Array(a) if a.is_empty() => {
                        // An empty list says "many" even without a value to read the kind from.
                        if let Some(f) = out.get_mut(k) {
                            f.cardinality = -1;
                        }
                        continue;
                    }
                    Value::Array(a) => (true, &a[0]),
                    Value::Null => continue,
                    d => (false, d),
                };
                let ty = s(first, "type");
                let Some((et, bundle)) = ty.split_once("--") else {
                    continue;
                };
                if ty == "missing" || et.is_empty() {
                    continue;
                }
                let f = out.entry(k.clone()).or_insert_with(|| SourceField {
                    name: k.clone(),
                    label: humanise(k),
                    cardinality: 1,
                    ..SourceField::default()
                });
                f.target_type = et.to_string();
                f.field_type = match et {
                    "paragraph" => "entity_reference_revisions",
                    "file" => {
                        if first.get("meta").and_then(|m| m.get("alt")).is_some() {
                            "image"
                        } else {
                            "file"
                        }
                    }
                    _ => "entity_reference",
                }
                .into();
                if many {
                    f.cardinality = -1;
                }
                if !f.target_bundles.contains(&bundle.to_string()) && et != "file" {
                    f.target_bundles.push(bundle.to_string());
                    f.target_bundles.sort();
                }
            }
        }
    }
    let _ = lists;
    out.into_values().collect()
}

fn infer_type(v: &Value) -> &'static str {
    match v {
        Value::Bool(_) => "boolean",
        Value::Number(n) if n.is_i64() || n.is_u64() => "integer",
        Value::Number(_) => "float",
        Value::Object(o) if o.contains_key("uri") => "link",
        Value::Object(o) if o.contains_key("value") && o.contains_key("format") => {
            if o.contains_key("summary") {
                "text_with_summary"
            } else {
                "text_long"
            }
        }
        Value::Object(o) if o.contains_key("value") && o.contains_key("end_value") => "daterange",
        Value::Object(_) => "unknown",
        Value::String(s) if chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok() => "date_only",
        Value::String(s) if chrono::DateTime::parse_from_rfc3339(s).is_ok() => "timestamp",
        Value::String(s) if s.contains('@') && !s.contains(' ') && s.len() < 255 => "email",
        Value::String(s) if s.contains('\n') => "string_long",
        Value::String(_) => "string",
        _ => "unknown",
    }
}

// ---- Mapping --------------------------------------------------------------------------------

/// How one Drupal value becomes a Baseline value.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "as", rename_all = "snake_case")]
pub enum Conv {
    Text,
    Formatted,
    Number {
        decimals: u8,
    },
    Bool,
    Date {
        with_time: bool,
    },
    /// A daterange: the start only.
    DateStart {
        with_time: bool,
    },
    Link,
    Email,
    /// A node reference: the page's id.
    Content,
    Term,
    /// A media entity reference.
    Media,
    /// An image or file field: the file becomes media.
    File,
    List,
    /// Paragraphs: become sections, in order.
    Sections,
    /// The node body: leading Text sections (inline images become Image sections).
    Body,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FieldMap {
    pub source: String,
    pub label: String,
    pub target: String,
    pub conv: Conv,
    pub many: bool,
}

/// A node type → content type, or a paragraph type → section type.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TypeMap {
    pub bundle: String,
    pub label: String,
    pub href: String,
    /// The Baseline machine name.
    pub target: String,
    /// It already exists here (made by hand, or by an earlier import).
    pub exists: bool,
    /// Made by an earlier run of this import.
    pub ours: bool,
    pub fields: Vec<FieldMap>,
    /// Field definitions to add to (or keep on) the Baseline type.
    pub defs: Vec<FieldDef>,
    /// Section types this content type may hold (from its paragraph fields).
    #[serde(default)]
    pub allowed_sections: Vec<String>,
    /// Fields with no place here: (label, why).
    #[serde(default)]
    pub unmappable: Vec<(String, String)>,
    /// Plain notes for the plan: "Titles can now be up to 255 characters."
    #[serde(default)]
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct NamedMap {
    pub source: String,
    pub label: String,
    pub description: String,
    pub href: String,
    pub target: String,
    pub exists: bool,
    /// Media: the field holding the file. None: nothing here can take it.
    #[serde(default)]
    pub source_field: Option<String>,
    #[serde(default)]
    pub unmappable: Option<String>,
}

/// The whole mapping, stored with the run so every step reads the same one.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Mapping {
    pub config_readable: bool,
    pub types: Vec<TypeMap>,
    pub sections: Vec<TypeMap>,
    pub vocabularies: Vec<NamedMap>,
    pub media: Vec<NamedMap>,
    pub menus: Vec<NamedMap>,
    pub users: Option<String>,
    pub menu_links: Option<String>,
    pub redirects: Option<String>,
}

impl Mapping {
    pub fn node_type(&self, bundle: &str) -> Option<&TypeMap> {
        self.types.iter().find(|t| t.bundle == bundle)
    }
    pub fn section_type(&self, bundle: &str) -> Option<&TypeMap> {
        self.sections.iter().find(|t| t.bundle == bundle)
    }
    pub fn vocabulary(&self, vid: &str) -> Option<&NamedMap> {
        self.vocabularies.iter().find(|v| v.source == vid)
    }
    pub fn media_type(&self, bundle: &str) -> Option<&NamedMap> {
        self.media.iter().find(|v| v.source == bundle)
    }
}

/// What is already here, for the mapping.
#[derive(Default)]
pub struct Existing {
    pub content_types: HashMap<String, ContentType>,
    pub section_types: HashMap<String, SectionType>,
    pub vocabularies: HashSet<String>,
    pub menus: HashSet<String>,
    /// From the import map: (entity, Drupal bundle) → Baseline name, for things this source made.
    pub owned: HashMap<(String, String), String>,
}

/// Why a Drupal field has no place here, or how it converts.
fn conv_of(entity: &str, f: &SourceField) -> Result<Conv, String> {
    let t = f.field_type.as_str();
    Ok(match t {
        "string" | "string_long" | "telephone" => Conv::Text,
        "text" | "text_long" | "text_with_summary" if entity == "node" && f.name == "body" => {
            Conv::Body
        }
        "text" | "text_long" | "text_with_summary" => Conv::Formatted,
        "integer" => Conv::Number { decimals: 0 },
        "decimal" => Conv::Number {
            decimals: f.scale.unwrap_or(2),
        },
        "float" => Conv::Number { decimals: 10 },
        "boolean" => Conv::Bool,
        "datetime" => Conv::Date {
            with_time: f.datetime_type != "date",
        },
        "date_only" => Conv::Date { with_time: false },
        "timestamp" | "created" | "changed" => Conv::Date { with_time: true },
        "daterange" => Conv::DateStart {
            with_time: f.datetime_type != "date",
        },
        "link" => Conv::Link,
        "email" => Conv::Email,
        "list_string" | "list_integer" | "list_float" if !f.allowed.is_empty() => Conv::List,
        "list_string" | "list_integer" | "list_float" => Conv::Text,
        "image" | "file" => Conv::File,
        "entity_reference_revisions" => Conv::Sections,
        "entity_reference" => match f.target_type.as_str() {
            "node" => Conv::Content,
            "taxonomy_term" => Conv::Term,
            "media" => Conv::Media,
            "file" => Conv::File,
            "paragraph" => Conv::Sections,
            "user" => {
                return Err(
                    "it points to Drupal user accounts, and pages here cannot point to people"
                        .into(),
                );
            }
            other => {
                return Err(format!(
                    "it points to Drupal {} entities, which have no place here",
                    other.replace('_', " ")
                ));
            }
        },
        "comment" => return Err("Baseline has no comments".into()),
        "metatag" => {
            return Err(
                "search engine tags (Metatag) are set per page in Page settings here".into(),
            );
        }
        "path" => return Err("addresses are brought across with each page".into()),
        "address" => return Err("Baseline has no postal address field yet".into()),
        "geofield" | "geolocation" => return Err("Baseline has no map location field".into()),
        "webform" => return Err("Drupal webforms are not imported".into()),
        "video_embed_field" => {
            return Err("embedded videos are not imported; link to the video instead".into());
        }
        "unknown" | "" => return Err("its kind could not be worked out from the content".into()),
        other => return Err(format!("Baseline has no {} field", other.replace('_', " "))),
    })
}

fn kind_of(conv: &Conv, f: &SourceField, mapping_hint: &RefHint) -> Option<FieldKind> {
    Some(match conv {
        Conv::Text => FieldKind::Text {
            min_length: None,
            max_length: None,
        },
        Conv::Formatted => FieldKind::FormattedText { max_length: None },
        Conv::Number { decimals } => FieldKind::Number {
            min: None,
            max: None,
            decimals: *decimals,
            show: NumberShow::Plain,
        },
        Conv::Bool => FieldKind::Boolean,
        Conv::Date { with_time } | Conv::DateStart { with_time } => FieldKind::Date {
            with_time: *with_time,
        },
        Conv::Link => FieldKind::Link,
        Conv::Email => FieldKind::Email,
        Conv::Content => FieldKind::Reference {
            target: RefTarget::Content,
            content_types: f
                .target_bundles
                .iter()
                .filter_map(|b| mapping_hint.types.get(b).cloned())
                .collect(),
            vocabularies: Vec::new(),
        },
        Conv::Term => FieldKind::Reference {
            target: RefTarget::Term,
            content_types: Vec::new(),
            vocabularies: f
                .target_bundles
                .iter()
                .filter_map(|b| mapping_hint.vocabularies.get(b).cloned())
                .collect(),
        },
        Conv::Media | Conv::File => FieldKind::Media,
        Conv::List => FieldKind::List {
            options: f
                .allowed
                .iter()
                .map(|(v, l)| ListOption {
                    value: v.clone(),
                    label: if l.trim().is_empty() {
                        v.clone()
                    } else {
                        label_cap(l, 120)
                    },
                })
                .collect(),
        },
        Conv::Sections | Conv::Body => return None,
    })
}

/// Drupal bundle → Baseline name, for references between types.
#[derive(Default)]
struct RefHint {
    types: HashMap<String, String>,
    vocabularies: HashMap<String, String>,
}

/// Picks a field's Baseline name that fits beside `taken`: `field_fee` → `fee`, or
/// `field_fee` when `fee` is used by a field of another kind.
fn field_target(
    source: &str,
    kind: &FieldKind,
    existing: &[FieldDef],
    taken: &HashSet<String>,
) -> (String, bool) {
    let base = machine(source.strip_prefix("field_").unwrap_or(source));
    let mut cands = vec![base.clone(), machine(source), format!("{base}_drupal")];
    for n in 2..50 {
        cands.push(format!("{base}_{n}"));
    }
    for c in cands {
        if c == "title" || !valid_machine_name(&c) || taken.contains(&c) {
            continue;
        }
        match existing.iter().find(|e| e.name == c) {
            Some(e) if e.kind.name() == kind.name() => return (c, true),
            Some(_) => continue,
            None => return (c, false),
        }
    }
    (format!("{base}_x"), false)
}

fn map_fields(
    entity: &str,
    b: &Bundle,
    existing: &[FieldDef],
    hint: &RefHint,
    section_names: &HashMap<String, String>,
) -> TypeMap {
    let mut tm = TypeMap {
        bundle: b.bundle.clone(),
        label: label_cap(&b.label, 120),
        href: b.href.clone(),
        ..TypeMap::default()
    };
    let mut taken: HashSet<String> = HashSet::new();
    for f in &b.fields {
        let conv = match conv_of(entity, f) {
            Ok(c) => c,
            Err(why) => {
                if f.field_type != "path" {
                    tm.unmappable.push((f.label.clone(), why));
                }
                continue;
            }
        };
        let many = f.cardinality != 1;
        if conv == Conv::Sections {
            if entity == "paragraph" {
                tm.notes.push(format!(
                    "Paragraphs inside {} ({}) are laid out after it, one after another: sections here do not nest.",
                    b.label, f.label
                ));
            }
            let allowed: Vec<String> = if f.target_bundles.is_empty() {
                section_names.values().cloned().collect()
            } else {
                f.target_bundles
                    .iter()
                    .filter_map(|p| section_names.get(p).cloned())
                    .collect()
            };
            for a in allowed {
                if !tm.allowed_sections.contains(&a) {
                    tm.allowed_sections.push(a);
                }
            }
            tm.fields.push(FieldMap {
                source: f.name.clone(),
                label: f.label.clone(),
                target: String::new(),
                conv,
                many,
            });
            continue;
        }
        if conv == Conv::Body {
            tm.fields.push(FieldMap {
                source: f.name.clone(),
                label: f.label.clone(),
                target: String::new(),
                conv,
                many,
            });
            continue;
        }
        if let Conv::DateStart { .. } = conv {
            tm.notes.push(format!(
                "{} is a date range; only the start date is kept.",
                f.label
            ));
        }
        let Some(kind) = kind_of(&conv, f, hint) else {
            continue;
        };
        let (target, reuse) = field_target(&f.name, &kind, existing, &taken);
        taken.insert(target.clone());
        if !reuse {
            tm.defs.push(FieldDef {
                name: target.clone(),
                label: label_cap(&f.label, 120),
                kind,
                required: false,
                help: format!("From Drupal's {} field.", f.name),
                default: None,
                cardinality: match f.cardinality {
                    1 => 1,
                    n if n > 1 => n as u32,
                    _ => 0,
                },
                group: None,
            });
        }
        tm.fields.push(FieldMap {
            source: f.name.clone(),
            label: f.label.clone(),
            target,
            conv,
            many,
        });
    }
    tm
}

/// Works out the whole mapping against what is already here. Changes nothing.
pub fn map(schema: &Schema, ex: &Existing) -> Mapping {
    let mut m = Mapping {
        config_readable: schema.config_readable,
        users: schema.users.clone(),
        menu_links: schema.menu_links.clone(),
        redirects: schema.redirects.clone(),
        ..Mapping::default()
    };
    let owned = |entity: &str, bundle: &str| {
        ex.owned
            .get(&(entity.to_string(), bundle.to_string()))
            .cloned()
    };

    // Vocabularies: reuse one of the same name.
    let mut hint = RefHint::default();
    for v in &schema.vocabularies {
        let target = owned("vocabulary", &v.bundle).unwrap_or_else(|| machine(&v.bundle));
        hint.vocabularies.insert(v.bundle.clone(), target.clone());
        m.vocabularies.push(NamedMap {
            source: v.bundle.clone(),
            label: label_cap(&v.label, 80),
            description: v.description.clone(),
            href: v.href.clone(),
            exists: ex.vocabularies.contains(&target),
            target,
            ..NamedMap::default()
        });
    }
    // Content types: the same name is reused, and fields are added to it.
    for t in &schema.nodes {
        let target = owned("content_type", &t.bundle).unwrap_or_else(|| machine(&t.bundle));
        hint.types.insert(t.bundle.clone(), target);
    }
    // Section types: a name taken by a section made here gets "_drupal".
    let mut section_names: HashMap<String, String> = HashMap::new();
    for p in &schema.paragraphs {
        let name = owned("section_type", &p.bundle).unwrap_or_else(|| {
            let base = machine(&p.bundle);
            let mut cand = base.clone();
            let mut n = 1;
            while ex.section_types.contains_key(&cand) {
                n += 1;
                cand = if n == 2 {
                    format!("{base}_drupal")
                } else {
                    format!("{base}_drupal_{n}")
                };
            }
            cand
        });
        section_names.insert(p.bundle.clone(), name);
    }
    for p in &schema.paragraphs {
        let target = section_names[&p.bundle].clone();
        let existing = ex.section_types.get(&target);
        let mut tm = map_fields(
            "paragraph",
            p,
            existing.map(|s| s.fields.as_slice()).unwrap_or(&[]),
            &hint,
            &section_names,
        );
        tm.exists = existing.is_some();
        tm.ours = owned("section_type", &p.bundle).is_some();
        tm.target = target;
        m.sections.push(tm);
    }
    for t in &schema.nodes {
        let target = hint.types[&t.bundle].clone();
        let existing = ex.content_types.get(&target);
        let mut tm = map_fields(
            "node",
            t,
            existing.map(|c| c.fields.as_slice()).unwrap_or(&[]),
            &hint,
            &section_names,
        );
        tm.exists = existing.is_some();
        tm.ours = owned("content_type", &t.bundle).is_some();
        if let Some(c) = existing {
            if !tm.ours {
                tm.notes.push(format!(
                    "{} already exists here, so Drupal's {} content joins it.",
                    c.label, t.label
                ));
            }
            if let Some(FieldDef {
                kind:
                    FieldKind::Text {
                        max_length: Some(n),
                        ..
                    },
                ..
            }) = c.fields.iter().find(|f| f.name == "title")
                && *n < 255
            {
                tm.notes.push(format!(
                    "{} titles can now be up to 255 characters, as in Drupal (they were limited to {n}).",
                    c.label
                ));
            }
            for f in c.fields.iter().filter(|f| f.required && f.name != "title") {
                if !tm.fields.iter().any(|m| m.target == f.name) {
                    tm.notes.push(format!(
                        "{} needs {}, which Drupal does not have: published Drupal pages stay drafts until it is filled in.",
                        c.label, f.label
                    ));
                }
            }
        }
        tm.target = target;
        m.types.push(tm);
    }
    for b in &schema.media {
        let source_field = b
            .fields
            .iter()
            .find(|f| matches!(f.field_type.as_str(), "image" | "file"))
            .map(|f| f.name.clone());
        let unmappable = if source_field.is_none() {
            Some(match b.bundle.as_str() {
                "remote_video" => {
                    "Remote videos (YouTube, Vimeo) are not imported; link to them instead."
                        .to_string()
                }
                _ => format!("{} media hold no file Baseline can take.", b.label),
            })
        } else {
            None
        };
        m.media.push(NamedMap {
            source: b.bundle.clone(),
            label: b.label.clone(),
            href: b.href.clone(),
            source_field,
            unmappable,
            ..NamedMap::default()
        });
    }
    for (id, label) in &schema.menus {
        let target = owned("menu", id).unwrap_or_else(|| machine(id));
        m.menus.push(NamedMap {
            source: id.clone(),
            label: label_cap(if label.is_empty() { id } else { label }, 80),
            exists: ex.menus.contains(&target),
            target,
            ..NamedMap::default()
        });
    }
    m
}

/// The content type to save: what is here already plus the imported fields.
pub fn content_type(tm: &TypeMap, existing: Option<&ContentType>) -> ContentType {
    let mut ct = existing.cloned().unwrap_or_else(|| ContentType {
        machine_name: tm.target.clone(),
        label: tm.label.clone(),
        description: "Imported from Drupal.".into(),
        icon: "file-text".into(),
        fields: vec![FieldDef {
            name: "title".into(),
            label: "Title".into(),
            kind: FieldKind::Text {
                min_length: None,
                max_length: Some(255),
            },
            required: true,
            help: String::new(),
            default: None,
            cardinality: 1,
            group: None,
        }],
        default_sections: Vec::new(),
        allowed_section_types: Vec::new(),
        url_pattern: None,
    });
    for f in ct.fields.iter_mut() {
        if f.name == "title"
            && let FieldKind::Text {
                max_length: Some(n),
                ..
            } = &mut f.kind
            && *n < 255
        {
            *n = 255;
        }
    }
    for d in &tm.defs {
        if !ct.fields.iter().any(|f| f.name == d.name) {
            ct.fields.push(d.clone());
        }
    }
    for s in ["text", "image"]
        .iter()
        .map(|s| s.to_string())
        .chain(tm.allowed_sections.iter().cloned())
    {
        if !ct.allowed_section_types.contains(&s) {
            ct.allowed_section_types.push(s);
        }
    }
    ct
}

/// The section type to save.
pub fn section_type(
    tm: &TypeMap,
    existing: Option<&SectionType>,
    allowed_on: Vec<String>,
) -> SectionType {
    let mut st = existing.cloned().unwrap_or_else(|| SectionType {
        machine_name: tm.target.clone(),
        label: tm.label.clone(),
        description: "Imported from Drupal.".into(),
        icon: "square".into(),
        fields: Vec::new(),
        allowed_everywhere: false,
        allowed_on: Vec::new(),
    });
    for d in &tm.defs {
        if !st.fields.iter().any(|f| f.name == d.name) {
            st.fields.push(d.clone());
        }
    }
    for a in allowed_on {
        if !st.allowed_on.contains(&a) {
            st.allowed_on.push(a);
        }
    }
    st
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn names() {
        assert_eq!(humanise("field_event_date"), "Event date");
        assert_eq!(machine("main-navigation"), "main_navigation");
        assert_eq!(machine("2col"), "d_2col");
    }

    #[test]
    fn inference_reads_value_shapes() {
        let rows = vec![json!({
            "type": "node--event",
            "attributes": {
                "title": "x", "drupal_internal__nid": 3,
                "body": {"value": "<p>x</p>", "format": "basic_html", "summary": ""},
                "field_when": "2026-01-02T10:00:00+00:00",
                "field_day": "2026-01-02",
                "field_fee": 12.5,
                "field_free": false,
                "field_site": {"uri": "https://x.org", "title": "X"},
                "field_notes": ["a", "b"],
                "field_place": {"country_code": "US"}
            },
            "relationships": {
                "uid": {"data": {"type": "user--user", "id": "u"}},
                "field_tags": {"data": [{"type": "taxonomy_term--tags", "id": "t"}]},
                "field_image": {"data": {"type": "file--file", "id": "f", "meta": {"alt": "A"}}},
                "field_sections": {"data": [{"type": "paragraph--text", "id": "p"}]}
            }
        })];
        let f = infer_fields(&rows);
        let get = |n: &str| f.iter().find(|x| x.name == n).unwrap();
        assert_eq!(get("body").field_type, "text_with_summary");
        assert_eq!(get("field_when").field_type, "timestamp");
        assert_eq!(get("field_day").field_type, "date_only");
        assert_eq!(get("field_fee").field_type, "float");
        assert_eq!(get("field_free").field_type, "boolean");
        assert_eq!(get("field_site").field_type, "link");
        assert_eq!(get("field_notes").cardinality, -1);
        assert_eq!(get("field_place").field_type, "unknown");
        assert_eq!(get("field_tags").target_bundles, ["tags"]);
        assert_eq!(get("field_image").field_type, "image");
        assert_eq!(
            get("field_sections").field_type,
            "entity_reference_revisions"
        );
        assert!(f.iter().all(|x| x.name != "uid"));

        let schema = Schema {
            nodes: vec![Bundle {
                entity: "node".into(),
                bundle: "event".into(),
                label: "Event".into(),
                href: "/jsonapi/node/event".into(),
                fields: f,
                ..Bundle::default()
            }],
            ..Schema::default()
        };
        let m = map(&schema, &Existing::default());
        let t = &m.types[0];
        assert_eq!(t.target, "event");
        assert!(t.unmappable.iter().any(|(l, _)| l == "Place"));
        assert!(t.fields.iter().any(|f| f.conv == Conv::Body));
        assert!(t.defs.iter().any(|d| d.name == "tags"));
    }

    #[test]
    fn existing_fields_of_another_kind_keep_the_drupal_name() {
        let existing = vec![FieldDef {
            name: "summary".into(),
            label: "Summary".into(),
            kind: FieldKind::FormattedText {
                max_length: Some(300),
            },
            required: false,
            help: String::new(),
            default: None,
            cardinality: 1,
            group: None,
        }];
        let text = FieldKind::Text {
            min_length: None,
            max_length: None,
        };
        assert_eq!(
            field_target("field_summary", &text, &existing, &HashSet::new()),
            ("field_summary".into(), false)
        );
        let ft = FieldKind::FormattedText { max_length: None };
        assert_eq!(
            field_target("field_summary", &ft, &existing, &HashSet::new()),
            ("summary".into(), true)
        );
    }
}
