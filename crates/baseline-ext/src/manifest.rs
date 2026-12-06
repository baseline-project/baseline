//! `extension.toml`: what an extension is, what it adds and what it may reach.
//!
//! ```toml
//! [extension]
//! name = "hello"                 # namespace for everything it adds: hello.greeting
//! title = "Hello"
//! description = "A friendly greeting section."
//! version = "1.0.0"
//! api = "1.0"                    # the baseline:ext version it targets
//! publisher = "Baseline project"
//! licence = "MIT"
//! icon = "hand"                  # a Lucide icon name
//!
//! [[section]]
//! name = "greeting"
//! label = "Greeting"
//! description = "A heading and a short welcome."
//! icon = "hand"
//! [[section.field]]              # the edit form, in Baseline's field kinds
//! name = "heading"
//! label = "Heading"
//! kind = "text"
//! required = true
//!
//! [access]
//! read = ["page"]                # content types it may read; "*" for any
//! ```
//!
//! Unknown keys are refused: a manifest that asks for something this Baseline cannot do (writing
//! content, sending data off the site) fails at install instead of half-working.
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub extension: Meta,
    #[serde(default, rename = "section")]
    pub sections: Vec<SectionDef>,
    #[serde(default)]
    pub access: Access,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Meta {
    pub name: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    pub version: String,
    pub api: String,
    #[serde(default)]
    pub publisher: String,
    #[serde(default)]
    pub licence: String,
    #[serde(default = "puzzle")]
    pub icon: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SectionDef {
    pub name: String,
    pub label: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "puzzle")]
    pub icon: String,
    /// Field definitions, in Baseline's own shape (`content::schema::FieldDef`). The server
    /// checks them; this crate only carries them.
    #[serde(default, rename = "field")]
    pub fields: Vec<serde_json::Value>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Access {
    /// Content types it may read (`content-read`); `"*"` for any.
    #[serde(default)]
    pub read: Vec<String>,
    /// Content types it may change. Not in API 1.0: must be empty.
    #[serde(default)]
    pub write: Vec<String>,
    /// Hosts it may send data to. Not in API 1.0: must be empty.
    #[serde(default)]
    pub http: Vec<String>,
    #[serde(default)]
    pub http_purpose: String,
}

fn puzzle() -> String {
    "puzzle".into()
}

/// Why a manifest was refused, in words for the person installing it.
#[derive(Debug, thiserror::Error, PartialEq)]
#[error("{0}")]
pub struct ManifestError(pub String);

fn err<T>(s: impl Into<String>) -> Result<T, ManifestError> {
    Err(ManifestError(s.into()))
}

fn machine(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.starts_with(|c: char| c.is_ascii_lowercase())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn icon_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 40
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// `1.4.2` or `1.4.2-beta.1`.
fn semver(s: &str) -> bool {
    let (core, pre) = match s.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (s, None),
    };
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 9 && p.bytes().all(|b| b.is_ascii_digit()))
        && pre.is_none_or(|p| {
            !p.is_empty()
                && p.len() <= 40
                && p.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        })
        && s.len() <= 64
}

impl Manifest {
    /// Parses and checks `extension.toml`.
    pub fn parse(text: &str) -> Result<Manifest, ManifestError> {
        let m: Manifest = toml::from_str(text)
            .map_err(|e| ManifestError(format!("extension.toml: {}", e.message())))?;
        m.check()?;
        Ok(m)
    }

    /// The `api` version as (major, minor).
    pub fn api_version(&self) -> Option<(u32, u32)> {
        let mut it = self.extension.api.trim().split('.');
        let major = it.next()?.parse().ok()?;
        let minor = match it.next() {
            Some(m) => m.parse().ok()?,
            None => 0,
        };
        if it.next().is_some() {
            return None;
        }
        Some((major, minor))
    }

    /// The machine name of one of its section types as the site knows it: `hello.greeting`.
    pub fn section_type(&self, section: &str) -> String {
        format!("{}.{section}", self.extension.name)
    }

    pub fn check(&self) -> Result<(), ManifestError> {
        let e = &self.extension;
        if !machine(&e.name, 32) {
            return err(
                "The extension's name must be lower-case letters, digits and _, starting with a letter, at most 32 characters (like meetings).",
            );
        }
        if e.title.trim().is_empty() || e.title.chars().count() > 80 {
            return err("The extension needs a title of at most 80 characters.");
        }
        if e.description.chars().count() > 300 {
            return err("The description is longer than 300 characters.");
        }
        if !semver(&e.version) {
            return err(format!("The version {:?} is not like 1.4.2.", e.version));
        }
        match self.api_version() {
            None => return err(format!("api {:?} is not like 1.0.", e.api)),
            Some((major, minor)) if major != crate::API_MAJOR || minor > crate::API_MINOR => {
                return err(format!(
                    "This extension needs the Baseline extension API {major}.{minor}; this Baseline runs {}.{}.",
                    crate::API_MAJOR,
                    crate::API_MINOR
                ));
            }
            Some(_) => {}
        }
        if e.publisher.chars().count() > 120 || e.licence.chars().count() > 80 {
            return err("The publisher or licence is too long.");
        }
        if !icon_name(&e.icon) {
            return err("icon must be a Lucide icon name, like calendar-check.");
        }
        if self.sections.is_empty() {
            return err("The extension adds nothing this Baseline can use: add a [[section]].");
        }
        if self.sections.len() > 32 {
            return err("An extension can add at most 32 section types.");
        }
        let mut seen = std::collections::HashSet::new();
        for s in &self.sections {
            if !machine(&s.name, 63 - e.name.len().min(62)) {
                return err(format!(
                    "The section name {:?} must be lower-case letters, digits and _, starting with a letter.",
                    s.name
                ));
            }
            if !seen.insert(s.name.as_str()) {
                return err(format!("Two sections are called {}.", s.name));
            }
            if s.label.trim().is_empty() || s.label.chars().count() > 120 {
                return err(format!(
                    "The section {} needs a label of at most 120 characters.",
                    s.name
                ));
            }
            if s.description.chars().count() > 300 || !icon_name(&s.icon) {
                return err(format!(
                    "The section {} has a description over 300 characters or an icon that is not a Lucide name.",
                    s.name
                ));
            }
            if s.fields.len() > 40 {
                return err(format!("The section {} has more than 40 fields.", s.name));
            }
        }
        for t in &self.access.read {
            if t != "*" && !machine(t, 64) {
                return err(format!(
                    "read lists {t:?}, which is not a content type's machine name."
                ));
            }
        }
        if !self.access.write.is_empty() {
            return err(
                "This extension asks to change content (write), which needs a newer Baseline.",
            );
        }
        if !self.access.http.is_empty() || !self.access.http_purpose.is_empty() {
            return err(
                "This extension asks to send data off the site (http), which needs a newer Baseline.",
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OK: &str = r#"
[extension]
name = "hello"
title = "Hello"
version = "1.0.0"
api = "1.0"

[[section]]
name = "greeting"
label = "Greeting"
[[section.field]]
name = "heading"
label = "Heading"
kind = "text"
required = true

[access]
read = ["page"]
"#;

    #[test]
    fn a_good_manifest_parses() {
        let m = Manifest::parse(OK).unwrap();
        assert_eq!(m.extension.icon, "puzzle");
        assert_eq!(m.section_type("greeting"), "hello.greeting");
        assert_eq!(m.sections[0].fields[0]["kind"], "text");
        assert_eq!(m.sections[0].fields[0]["required"], true);
        assert_eq!(m.api_version(), Some((1, 0)));
    }

    #[test]
    fn what_this_baseline_cannot_do_is_refused() {
        let write = OK.replace("read = [\"page\"]", "write = [\"page\"]");
        assert!(
            Manifest::parse(&write)
                .unwrap_err()
                .0
                .contains("change content")
        );
        let http = OK.replace("read = [\"page\"]", "http = [\"example.org\"]");
        assert!(
            Manifest::parse(&http)
                .unwrap_err()
                .0
                .contains("off the site")
        );
        let api = OK.replace("api = \"1.0\"", "api = \"1.3\"");
        assert!(Manifest::parse(&api).unwrap_err().0.contains("API 1.3"));
        let api2 = OK.replace("api = \"1.0\"", "api = \"2.0\"");
        assert!(Manifest::parse(&api2).is_err());
        let unknown = format!("{OK}\n[adds]\ntools = [\"x\"]\n");
        assert!(
            Manifest::parse(&unknown)
                .unwrap_err()
                .0
                .contains("unknown field")
        );
    }

    #[test]
    fn names_and_versions_are_checked() {
        for bad in ["Hello", "1hello", "hel-lo", ""] {
            let t = OK.replace("name = \"hello\"", &format!("name = \"{bad}\""));
            assert!(Manifest::parse(&t).is_err(), "{bad}");
        }
        for (v, ok) in [
            ("1.0.0", true),
            ("1.0.0-beta.1", true),
            ("1.0", false),
            ("x.y.z", false),
        ] {
            let t = OK.replace("version = \"1.0.0\"", &format!("version = \"{v}\""));
            assert_eq!(Manifest::parse(&t).is_ok(), ok, "{v}");
        }
        let dup = format!("{OK}\n[[section]]\nname = \"greeting\"\nlabel = \"Again\"\n");
        // [[section]] after [access] still appends to the array.
        assert!(
            Manifest::parse(&dup)
                .unwrap_err()
                .0
                .contains("Two sections")
        );
    }
}
