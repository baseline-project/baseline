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
//! API 1.1 adds content types, listings, field types, tools, hooks and settings:
//!
//! ```toml
//! [[content_type]]
//! name = "event"                 # hello.event
//! label = "Event"
//! url_pattern = "/events/{title}"
//! [[content_type.field]]
//! name = "place"
//! label = "Place"
//! kind = "location"              # one of its own [[field_type]]s
//!
//! [[field_type]]                 # a group of Baseline's fields, with the extension's checks
//! name = "location"
//! label = "Location"
//! [[field_type.part]]
//! name = "address"
//! label = "Address"
//! kind = "text"
//!
//! [[listing]]
//! name = "upcoming"
//! label = "Upcoming events"
//! content_type = "event"
//!
//! [[tool]]                       # an MCP tool and POST /api/v1/x/hello/count_events
//! name = "count_events"
//! title = "Count events"
//! description = "How many events are published."
//! effect = "read"                # read, draft, publish, delete or admin
//! permission = "content.view"    # a Baseline permission; none: anyone signed in
//! [tool.input.since]             # JSON Schema properties of its arguments
//! type = "string"
//!
//! [hooks]
//! check = ["event"]              # check saves of these of its content types
//! after_publish = ["event"]      # run after these are published, in the background
//!
//! [[setting]]                    # a form on its page, in Baseline's field kinds
//! name = "greeting"
//! label = "Greeting"
//! kind = "text"
//! ```
//!
//! API 1.3 adds permissions and admin pages, drawn by Baseline from the manifest:
//!
//! ```toml
//! [[permission]]                 # ext.hello.see_reminders on People › Roles
//! name = "see_reminders"
//! label = "See event reminders"  # a plain sentence starting with a verb
//!
//! [[page]]                       # /admin/x/hello/reminders
//! name = "reminders"
//! title = "Event reminders"
//! section = "content"            # content, media, structure, people, reports or settings
//! icon = "bell"
//! permission = "see_reminders"   # one of its own, or a Baseline permission like content.view
//! kind = "list"                  # list or form
//! [[page.column]]
//! name = "event"
//! label = "Event"
//! kind = "link"                  # text, link, time, status or muted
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
    #[serde(default, rename = "content_type")]
    pub content_types: Vec<ContentTypeDef>,
    #[serde(default, rename = "listing")]
    pub listings: Vec<ListingDef>,
    #[serde(default, rename = "field_type")]
    pub field_types: Vec<FieldTypeDef>,
    #[serde(default, rename = "tool")]
    pub tools: Vec<ToolDef>,
    #[serde(default)]
    pub hooks: Hooks,
    /// The settings form, in Baseline's field shape.
    #[serde(default, rename = "setting")]
    pub settings: Vec<serde_json::Value>,
    #[serde(default, rename = "job")]
    pub jobs: Vec<JobDef>,
    /// Permissions it adds to People › Roles (API 1.3), each `ext.<name>.<permission>`.
    #[serde(default, rename = "permission")]
    pub permissions: Vec<PermissionDef>,
    /// Admin pages it adds (API 1.3), at `/admin/x/<name>/<page>`.
    #[serde(default, rename = "page")]
    pub pages: Vec<PageDef>,
}

/// A permission it adds (API 1.3): a box on every role, empty except on site administrators.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PermissionDef {
    pub name: String,
    /// A plain sentence starting with a verb: "See agenda packets".
    pub label: String,
    #[serde(default)]
    pub help: String,
}

/// An admin page it adds (API 1.3). Baseline draws all of it from this definition and its kit;
/// the extension only supplies rows (a list) or values and choices (a form).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PageDef {
    pub name: String,
    pub title: String,
    /// The main menu section it sits in: one of [`PAGE_SECTIONS`].
    pub section: String,
    #[serde(default = "puzzle")]
    pub icon: String,
    /// Who sees it: one of its own `[[permission]]`s by name, or a Baseline permission
    /// (`content.view`).
    pub permission: String,
    /// `list` or `form`.
    #[serde(default = "list_kind")]
    pub kind: String,
    /// A sub-page hangs off this page (not in the menu): Section / Page / Sub-page.
    #[serde(default)]
    pub parent: String,
    /// A list: rows per page of the pager.
    #[serde(default = "twenty")]
    pub size: u32,
    /// A list: what it says when there are no rows.
    #[serde(default)]
    pub empty: String,
    #[serde(default, rename = "column")]
    pub columns: Vec<ColumnDef>,
    #[serde(default, rename = "filter")]
    pub filters: Vec<FilterDef>,
    /// A list: each row's Actions menu.
    #[serde(default, rename = "action")]
    pub actions: Vec<ActionDef>,
    /// Buttons in the title row, each to one of its sub-pages.
    #[serde(default, rename = "button")]
    pub buttons: Vec<ButtonDef>,
    /// A form: its fields, fixed for this version.
    #[serde(default, rename = "field")]
    pub fields: Vec<PageFieldDef>,
    /// A form: the `[[tool]]` it sends what was typed to.
    #[serde(default)]
    pub tool: String,
    /// A form: the main button's words ("Build the packet"), and its icon.
    #[serde(default)]
    pub submit: String,
    #[serde(default)]
    pub submit_icon: String,
    /// A form: what the page it goes back to says once the tool has run.
    #[serde(default)]
    pub done: String,
}

impl PageDef {
    /// In the main menu (not a sub-page).
    pub fn in_menu(&self) -> bool {
        self.parent.is_empty()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ColumnDef {
    pub name: String,
    pub label: String,
    /// One of [`COLUMN_KINDS`].
    #[serde(default = "text_kind")]
    pub kind: String,
    /// A link column: the sub-page each row's link opens (with the row's id).
    #[serde(default)]
    pub page: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct FilterDef {
    pub name: String,
    pub label: String,
    /// After "All", which is always first.
    #[serde(default, rename = "option")]
    pub options: Vec<OptionDef>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct OptionDef {
    pub value: String,
    pub label: String,
    /// Small words under it in a list of tick boxes or radios.
    #[serde(default)]
    pub hint: String,
}

/// An item in each row's Actions menu: a sub-page (with the row's id) or a tool (sent the
/// row's id as `id`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ActionDef {
    pub name: String,
    pub label: String,
    #[serde(default)]
    pub icon: String,
    #[serde(default)]
    pub page: String,
    #[serde(default)]
    pub tool: String,
    /// Red, last, and asked about first.
    #[serde(default)]
    pub danger: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ButtonDef {
    pub label: String,
    #[serde(default)]
    pub icon: String,
    pub page: String,
}

/// A form field. `select`, `checkboxes` and `radios` take their options from here or, when
/// none are listed, from the extension (`choices`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PageFieldDef {
    pub name: String,
    pub label: String,
    /// One of [`FIELD_KINDS`].
    pub kind: String,
    #[serde(default)]
    pub help: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub max_length: Option<u32>,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
    #[serde(default, rename = "option")]
    pub options: Vec<OptionDef>,
}

/// Where a page may sit: every main menu section but Extend.
pub const PAGE_SECTIONS: &[&str] = &[
    "content",
    "media",
    "structure",
    "people",
    "reports",
    "settings",
];
/// List columns: plain text, a link, a time (in the site's zone), a status (mark and words),
/// or quieter text.
pub const COLUMN_KINDS: &[&str] = &["text", "link", "time", "status", "muted"];
/// Form fields, in the kit's controls.
pub const FIELD_KINDS: &[&str] = &[
    "text",
    "long_text",
    "number",
    "date",
    "select",
    "checkboxes",
    "radios",
    "switch",
    "media",
];
/// The status marks a list may use (shape, colour and words; the extension gives the words).
pub const MARKS: &[&str] = &[
    "passed",
    "working",
    "off",
    "draft",
    "in-review",
    "scheduled",
    "archived",
    "warning",
    "failed",
];
/// The most pages an extension puts in the menu; more hang off them as sub-pages.
pub const MENU_PAGES: usize = 5;

fn list_kind() -> String {
    "list".into()
}
fn text_kind() -> String {
    "text".into()
}
fn twenty() -> u32 {
    20
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ContentTypeDef {
    pub name: String,
    pub label: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "puzzle")]
    pub icon: String,
    #[serde(default)]
    pub url_pattern: Option<String>,
    #[serde(default, rename = "field")]
    pub fields: Vec<serde_json::Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ListingDef {
    pub name: String,
    pub label: String,
    /// One of its own content types, by its short name.
    pub content_type: String,
    #[serde(default = "newest")]
    pub sort: String,
    #[serde(default = "ten")]
    pub per_page: i32,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct FieldTypeDef {
    pub name: String,
    pub label: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, rename = "part")]
    pub parts: Vec<serde_json::Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ToolDef {
    pub name: String,
    pub title: String,
    pub description: String,
    #[serde(default = "read")]
    pub effect: String,
    #[serde(default)]
    pub permission: Option<String>,
    /// JSON Schema `properties` of its arguments.
    #[serde(default)]
    pub input: serde_json::Map<String, serde_json::Value>,
    #[serde(default)]
    pub required: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Hooks {
    #[serde(default)]
    pub check: Vec<String>,
    #[serde(default)]
    pub after_publish: Vec<String>,
}

fn newest() -> String {
    "newest".into()
}
fn ten() -> i32 {
    10
}
fn read() -> String {
    "read".into()
}

/// Tool effects, as the agent gate knows them.
pub const EFFECTS: &[&str] = &["read", "draft", "publish", "delete", "admin"];
/// Listing orders.
pub const SORTS: &[&str] = &["newest", "oldest", "title", "title_desc", "updated"];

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
    /// Content types it may make drafts of (`content-write`, API 1.1): its own or the site's.
    #[serde(default)]
    pub write: Vec<String>,
    /// Hosts it may send requests to (`http`, API 1.2): exact host names, like `date.nager.at`.
    #[serde(default)]
    pub http: Vec<String>,
    /// What it sends there, in a sentence for E01 and E02 ("Asks date.nager.at for public
    /// holidays; sends nothing about the site.").
    #[serde(default)]
    pub http_purpose: String,
}

/// A scheduled job (API 1.2).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct JobDef {
    pub name: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    /// Five-field cron on the site's clock, or `@hourly`, `@daily`, `@weekly` ([`crate::cron`]).
    pub schedule: String,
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
        let v11 = !self.content_types.is_empty()
            || !self.listings.is_empty()
            || !self.field_types.is_empty()
            || !self.tools.is_empty()
            || !self.hooks.check.is_empty()
            || !self.hooks.after_publish.is_empty()
            || !self.settings.is_empty()
            || !self.access.write.is_empty();
        if v11 && self.api_version().is_some_and(|(_, minor)| minor < 1) {
            return err(
                "Content types, listings, field types, tools, hooks, settings and writing need api = \"1.1\".",
            );
        }
        if self.sections.is_empty() && !v11 && self.jobs.is_empty() && self.pages.is_empty() {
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
        for t in &self.access.write {
            if !machine(t, 64) {
                return err(format!(
                    "write lists {t:?}, which is not a content type's machine name (\"*\" is not allowed for writing)."
                ));
            }
        }
        self.check_v11()?;
        self.check_v12()?;
        self.check_v13()?;
        Ok(())
    }

    /// The site's name for one of its permissions, or a Baseline permission as it is:
    /// `see_packets` → `ext.meetings.see_packets`; `content.view` stays.
    pub fn permission_key(&self, name: &str) -> String {
        if name.contains('.') {
            name.to_owned()
        } else {
            format!("ext.{}.{name}", self.extension.name)
        }
    }

    pub fn page(&self, name: &str) -> Option<&PageDef> {
        self.pages.iter().find(|p| p.name == name)
    }
}

/// A Baseline permission as a manifest may name it: `area.action`, lower case.
fn baseline_permission(s: &str) -> bool {
    !s.starts_with("ext.")
        && s.len() <= 64
        && s.split('.').count() >= 2
        && s.split('.').all(|p| machine(p, 40))
}

impl Manifest {
    fn check_v13(&self) -> Result<(), ManifestError> {
        let v13 = !self.pages.is_empty() || !self.permissions.is_empty();
        if v13 && self.api_version().is_some_and(|(_, minor)| minor < 3) {
            return err("Pages and permissions need api = \"1.3\".");
        }
        if self.permissions.len() > 20 {
            return err("An extension can add at most 20 permissions.");
        }
        let mut seen = std::collections::HashSet::new();
        for p in &self.permissions {
            if !machine(&p.name, 48) || !seen.insert(&p.name) {
                return err(format!(
                    "The permission name {:?} is not lower-case letters, digits and _, or is used twice.",
                    p.name
                ));
            }
            let label = p.label.trim();
            if label.is_empty()
                || label.chars().count() > 120
                || !label.starts_with(|c: char| c.is_uppercase())
            {
                return err(format!(
                    "The permission {} needs a label: a plain sentence starting with a verb, like \"See agenda packets\" (at most 120 characters).",
                    p.name
                ));
            }
            if p.help.chars().count() > 200 {
                return err(format!(
                    "The permission {}'s help is longer than 200 characters.",
                    p.name
                ));
            }
        }
        let own_perm = |n: &str| self.permissions.iter().any(|p| p.name == n);
        let perm_ok = |n: &str| {
            if n.contains('.') {
                baseline_permission(n)
            } else {
                own_perm(n)
            }
        };
        for t in &self.tools {
            if let Some(p) = &t.permission
                && !perm_ok(p)
            {
                return err(format!(
                    "The tool {} needs the permission {p:?}: name one of its own [[permission]]s or a Baseline permission like content.view.",
                    t.name
                ));
            }
        }
        if self.pages.len() > 20 {
            return err("An extension can add at most 20 pages.");
        }
        if self.pages.iter().filter(|p| p.in_menu()).count() > MENU_PAGES {
            return err(format!(
                "At most {MENU_PAGES} pages can be in the menu. Hang the others off one of them with parent = \"...\"."
            ));
        }
        let mut seen = std::collections::HashSet::new();
        for p in &self.pages {
            self.check_page(p, perm_ok(&p.permission), &mut seen)?;
        }
        Ok(())
    }

    fn check_page<'a>(
        &'a self,
        p: &'a PageDef,
        perm_ok: bool,
        seen: &mut std::collections::HashSet<&'a str>,
    ) -> Result<(), ManifestError> {
        let n = &p.name;
        if !machine(n, 48) || !seen.insert(n.as_str()) {
            return err(format!(
                "The page name {n:?} is not lower-case letters, digits and _, or is used twice."
            ));
        }
        let page = |what: String| ManifestError(format!("The page {n} {what}"));
        if p.title.trim().is_empty() || p.title.chars().count() > 80 {
            return Err(page("needs a title of at most 80 characters.".into()));
        }
        if !PAGE_SECTIONS.contains(&p.section.as_str()) {
            return Err(page(format!(
                "names the section {:?}: use content, media, structure, people, reports or settings (Extend is for managing extensions).",
                p.section
            )));
        }
        if !icon_name(&p.icon) {
            return Err(page("has an icon that is not a Lucide name.".into()));
        }
        if !perm_ok {
            return Err(page(format!(
                "needs the permission {:?}: name one of its own [[permission]]s or a Baseline permission like content.view.",
                p.permission
            )));
        }
        if !p.parent.is_empty() {
            match self.page(&p.parent) {
                Some(parent) if parent.in_menu() && parent.name != *n => {
                    if parent.section != p.section {
                        return Err(page(format!(
                            "hangs off {} but names another section.",
                            parent.name
                        )));
                    }
                }
                _ => {
                    return Err(page(format!(
                        "hangs off {:?}, which is not one of its pages in the menu.",
                        p.parent
                    )));
                }
            }
        }
        let sub = |name: &str| self.page(name).is_some_and(|s| s.parent == *n);
        for b in &p.buttons {
            if b.label.trim().is_empty() || !sub(&b.page) {
                return Err(page(format!(
                    "has a button to {:?}, which is not one of its sub-pages (or the button has no words).",
                    b.page
                )));
            }
            if !b.icon.is_empty() && !icon_name(&b.icon) {
                return Err(page("has a button icon that is not a Lucide name.".into()));
            }
        }
        if p.buttons.len() > 2 {
            return Err(page("has more than two buttons.".into()));
        }
        let tool = |t: &str| self.tools.iter().find(|x| x.name == t);
        match p.kind.as_str() {
            "list" => {
                if !p.fields.is_empty() || !p.tool.is_empty() || !p.submit.is_empty() {
                    return Err(page(
                        "is a list, so it has no fields, tool or submit.".into(),
                    ));
                }
                if p.columns.is_empty() || p.columns.len() > 8 {
                    return Err(page("needs 1 to 8 columns.".into()));
                }
                if !(1..=100).contains(&p.size) {
                    return Err(page("has a size outside 1 to 100.".into()));
                }
                if !matches!(p.columns[0].kind.as_str(), "text" | "link") {
                    return Err(page(
                        "must start with a text or link column: it names each row.".into(),
                    ));
                }
                let mut names = std::collections::HashSet::new();
                for c in &p.columns {
                    if !machine(&c.name, 48) || !names.insert(&c.name) {
                        return Err(page(format!(
                            "has a column name {:?} that is not usable or is used twice.",
                            c.name
                        )));
                    }
                    if c.label.trim().is_empty() || c.label.chars().count() > 60 {
                        return Err(page(format!("has a column {} with no label.", c.name)));
                    }
                    if !COLUMN_KINDS.contains(&c.kind.as_str()) {
                        return Err(page(format!(
                            "has a column {} of kind {:?}: use text, link, time, status or muted.",
                            c.name, c.kind
                        )));
                    }
                    if !c.page.is_empty() && (c.kind != "link" || !sub(&c.page)) {
                        return Err(page(format!(
                            "has a column {} that opens {:?}, which is not one of its sub-pages (only link columns open pages).",
                            c.name, c.page
                        )));
                    }
                }
                if p.filters.len() > 3 {
                    return Err(page("has more than three filters.".into()));
                }
                let mut names = std::collections::HashSet::new();
                for f in &p.filters {
                    if !machine(&f.name, 48)
                        || !names.insert(&f.name)
                        || f.label.trim().is_empty()
                        || f.options.is_empty()
                        || f.options.len() > 10
                    {
                        return Err(page(format!(
                            "has a filter {:?} without a usable name, a label, or 1 to 10 options.",
                            f.name
                        )));
                    }
                    check_options(&f.options)
                        .map_err(|w| page(format!("has a filter {}: {w}", f.name)))?;
                }
                if p.actions.len() > 6 {
                    return Err(page("has more than six actions on a row.".into()));
                }
                let mut names = std::collections::HashSet::new();
                let mut danger = false;
                for a in &p.actions {
                    if !machine(&a.name, 48) || !names.insert(&a.name) || a.label.trim().is_empty()
                    {
                        return Err(page(format!(
                            "has an action {:?} without a usable name or label.",
                            a.name
                        )));
                    }
                    if !a.icon.is_empty() && !icon_name(&a.icon) {
                        return Err(page(format!(
                            "has an action {} whose icon is not a Lucide name.",
                            a.name
                        )));
                    }
                    match (a.page.is_empty(), a.tool.is_empty()) {
                        (false, true) if sub(&a.page) && !a.danger => {}
                        (true, false) if tool(&a.tool).is_some() => {}
                        _ => {
                            return Err(page(format!(
                                "has an action {} that must name one of its sub-pages or one of its tools (a red one, a tool).",
                                a.name
                            )));
                        }
                    }
                    if danger && !a.danger {
                        return Err(page(format!(
                            "puts {} after a red action: red ones go last.",
                            a.name
                        )));
                    }
                    danger |= a.danger;
                }
            }
            "form" => {
                if !p.columns.is_empty() || !p.filters.is_empty() || !p.actions.is_empty() {
                    return Err(page(
                        "is a form, so it has no columns, filters or actions.".into(),
                    ));
                }
                let Some(t) = tool(&p.tool) else {
                    return Err(page(format!(
                        "sends to the tool {:?}, which is not one of its [[tool]]s.",
                        p.tool
                    )));
                };
                if p.fields.is_empty() || p.fields.len() > 30 {
                    return Err(page("needs 1 to 30 fields.".into()));
                }
                if p.submit.chars().count() > 40 || p.done.chars().count() > 200 {
                    return Err(page(
                        "has a submit over 40 characters or done over 200.".into(),
                    ));
                }
                if !p.submit_icon.is_empty() && !icon_name(&p.submit_icon) {
                    return Err(page("has a submit icon that is not a Lucide name.".into()));
                }
                let mut names = std::collections::HashSet::new();
                for f in &p.fields {
                    if !machine(&f.name, 48) || !names.insert(&f.name) || f.name == "id" {
                        return Err(page(format!(
                            "has a field name {:?} that is not usable, is used twice, or is id.",
                            f.name
                        )));
                    }
                    if f.label.trim().is_empty() || f.label.chars().count() > 120 {
                        return Err(page(format!(
                            "has a field {} with no label. Every field needs one.",
                            f.name
                        )));
                    }
                    if !FIELD_KINDS.contains(&f.kind.as_str()) {
                        return Err(page(format!(
                            "has a field {} of kind {:?}: use text, long_text, number, date, select, checkboxes, radios, switch or media.",
                            f.name, f.kind
                        )));
                    }
                    if !t.input.contains_key(&f.name) {
                        return Err(page(format!(
                            "has a field {} that the tool {} does not take as an input.",
                            f.name, t.name
                        )));
                    }
                    if !f.options.is_empty() {
                        if !matches!(f.kind.as_str(), "select" | "checkboxes" | "radios") {
                            return Err(page(format!(
                                "lists options for {}, which is not a select, checkboxes or radios.",
                                f.name
                            )));
                        }
                        check_options(&f.options)
                            .map_err(|w| page(format!("has a field {}: {w}", f.name)))?;
                    }
                    if f.help.chars().count() > 200 {
                        return Err(page(format!(
                            "has a field {} with help over 200 characters.",
                            f.name
                        )));
                    }
                }
            }
            other => {
                return Err(page(format!("has kind {other:?}: use list or form.")));
            }
        }
        Ok(())
    }
}

fn check_options(options: &[OptionDef]) -> Result<(), String> {
    let mut seen = std::collections::HashSet::new();
    for o in options {
        if o.value.is_empty()
            || o.value.len() > 64
            || !o
                .value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            || !seen.insert(&o.value)
        {
            return Err(format!(
                "the option value {:?} is empty, too long, not letters, digits, _ and -, or used twice.",
                o.value
            ));
        }
        if o.label.trim().is_empty() || o.label.chars().count() > 80 || o.hint.chars().count() > 120
        {
            return Err(format!(
                "the option {} needs a label of at most 80 characters.",
                o.value
            ));
        }
    }
    Ok(())
}

/// A host name as `http = [...]` takes it: lower case, with a dot, not an IP address.
fn host_name(h: &str) -> bool {
    !h.is_empty()
        && h.len() <= 253
        && h.contains('.')
        && h.parse::<std::net::IpAddr>().is_err()
        && h.split('.').all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
        && !h.ends_with(".local")
        && !h.ends_with(".internal")
        && h != "localhost"
}

impl Manifest {
    fn check_v12(&self) -> Result<(), ManifestError> {
        let v12 = !self.access.http.is_empty() || !self.jobs.is_empty();
        if v12 && self.api_version().is_some_and(|(_, minor)| minor < 2) {
            return err("The network (http) and scheduled jobs need api = \"1.2\".");
        }
        if !self.access.http_purpose.is_empty() && self.access.http.is_empty() {
            return err("http_purpose describes requests, but http names no hosts.");
        }
        if self.access.http.len() > 10 {
            return err("An extension can name at most 10 hosts.");
        }
        for h in &self.access.http {
            if !host_name(h) {
                return err(format!(
                    "http lists {h:?}: name a public host, like api.example.org (no addresses, ports or local names)."
                ));
            }
        }
        if self.access.http_purpose.chars().count() > 200 {
            return err("http_purpose is longer than 200 characters.");
        }
        let mut seen = std::collections::HashSet::new();
        for j in &self.jobs {
            if !machine(&j.name, 48) || !seen.insert(&j.name) {
                return err(format!(
                    "The job name {:?} is not usable or is used twice.",
                    j.name
                ));
            }
            if j.title.trim().is_empty() || j.title.chars().count() > 80 {
                return err(format!(
                    "The job {} needs a title of at most 80 characters.",
                    j.name
                ));
            }
            if let Err(why) = crate::cron::Schedule::parse(&j.schedule) {
                return err(format!("The job {}'s schedule: {why}", j.name));
            }
        }
        if self.jobs.len() > 10 {
            return err("An extension can have at most 10 jobs.");
        }
        Ok(())
    }

    fn check_v11(&self) -> Result<(), ManifestError> {
        let room = 63 - self.extension.name.len().min(62);
        let mut seen = std::collections::HashSet::new();
        for t in &self.content_types {
            if !machine(&t.name, room) || !seen.insert(&t.name) {
                return err(format!(
                    "The content type name {:?} is not lower-case letters, digits and _, or is used twice.",
                    t.name
                ));
            }
            if t.label.trim().is_empty() || t.label.chars().count() > 80 || !icon_name(&t.icon) {
                return err(format!(
                    "The content type {} needs a label (at most 80 characters) and a Lucide icon.",
                    t.name
                ));
            }
            if t.fields.len() > 40 {
                return err(format!(
                    "The content type {} has more than 40 fields.",
                    t.name
                ));
            }
        }
        let own = |n: &str| self.content_types.iter().any(|t| t.name == n);
        let mut seen = std::collections::HashSet::new();
        for l in &self.listings {
            if !machine(&l.name, room) || !seen.insert(&l.name) {
                return err(format!(
                    "The listing name {:?} is not usable or is used twice.",
                    l.name
                ));
            }
            if l.label.trim().is_empty() || l.label.chars().count() > 80 {
                return err(format!(
                    "The listing {} needs a label of at most 80 characters.",
                    l.name
                ));
            }
            if !own(&l.content_type) {
                return err(format!(
                    "The listing {} lists {:?}, which is not one of the extension's content types.",
                    l.name, l.content_type
                ));
            }
            if !SORTS.contains(&l.sort.as_str()) || !(1..=100).contains(&l.per_page) {
                return err(format!(
                    "The listing {} has sort {:?} (newest, oldest, title, title_desc or updated) or per_page outside 1 to 100.",
                    l.name, l.sort
                ));
            }
        }
        let mut seen = std::collections::HashSet::new();
        for f in &self.field_types {
            if !machine(&f.name, 40) || !seen.insert(&f.name) {
                return err(format!(
                    "The field type name {:?} is not usable or is used twice.",
                    f.name
                ));
            }
            if f.parts.is_empty() || f.parts.len() > 10 || f.label.trim().is_empty() {
                return err(format!(
                    "The field type {} needs a label and 1 to 10 parts.",
                    f.name
                ));
            }
        }
        let mut seen = std::collections::HashSet::new();
        for t in &self.tools {
            if !machine(&t.name, 48) || !seen.insert(&t.name) {
                return err(format!(
                    "The tool name {:?} is not usable or is used twice.",
                    t.name
                ));
            }
            if t.title.trim().is_empty() || t.description.trim().is_empty() {
                return err(format!(
                    "The tool {} needs a title and a description for agents.",
                    t.name
                ));
            }
            if !EFFECTS.contains(&t.effect.as_str()) {
                return err(format!(
                    "The tool {} has effect {:?}: use read, draft, publish, delete or admin.",
                    t.name, t.effect
                ));
            }
            for (k, v) in &t.input {
                let ty = v
                    .get("type")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("");
                if !machine(k, 64)
                    || !["string", "integer", "number", "boolean", "array", "object"].contains(&ty)
                {
                    return err(format!(
                        "The tool {}'s input {k} needs a type: string, integer, number, boolean, array or object.",
                        t.name
                    ));
                }
            }
            if let Some(r) = t.required.iter().find(|r| !t.input.contains_key(*r)) {
                return err(format!(
                    "The tool {} requires {r}, which is not one of its inputs.",
                    t.name
                ));
            }
        }
        for t in self.hooks.check.iter().chain(&self.hooks.after_publish) {
            if !own(t) {
                return err(format!(
                    "[hooks] names {t:?}, which is not one of the extension's content types."
                ));
            }
        }
        if self.settings.len() > 30 {
            return err("An extension can have at most 30 settings.");
        }
        Ok(())
    }

    /// The machine name of one of its content types as the site knows it: `hello.event`.
    pub fn content_type(&self, name: &str) -> String {
        format!("{}.{name}", self.extension.name)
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
                .contains("api = \"1.1\"")
        );
        let write11 = write.replace("api = \"1.0\"", "api = \"1.1\"");
        assert!(Manifest::parse(&write11).is_ok());
        let tool = format!(
            "{}\n[[tool]]\nname = \"t\"\ntitle = \"T\"\ndescription = \"d\"\neffect = \"explode\"\n",
            OK.replace("api = \"1.0\"", "api = \"1.1\"")
        );
        assert!(Manifest::parse(&tool).unwrap_err().0.contains("effect"));
        let http = OK.replace("read = [\"page\"]", "http = [\"example.org\"]");
        assert!(
            Manifest::parse(&http)
                .unwrap_err()
                .0
                .contains("api = \"1.2\"")
        );
        let http12 = http.replace("api = \"1.0\"", "api = \"1.2\"");
        assert!(Manifest::parse(&http12).is_ok());
        for bad in [
            "127.0.0.1",
            "localhost",
            "Example.org",
            "metadata.internal",
            "a.b:8080",
            "x",
        ] {
            let t = http12.replace("example.org", bad);
            assert!(Manifest::parse(&t).is_err(), "{bad}");
        }
        let job = format!(
            "{}\n[[job]]\nname = \"j\"\ntitle = \"J\"\nschedule = \"* * * * *\"\n",
            OK.replace("api = \"1.0\"", "api = \"1.2\"")
        );
        assert!(
            Manifest::parse(&job)
                .unwrap_err()
                .0
                .contains("five minutes")
        );
        let api = OK.replace("api = \"1.0\"", "api = \"1.4\"");
        assert!(Manifest::parse(&api).unwrap_err().0.contains("API 1.4"));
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

    const PAGES: &str = r#"
[extension]
name = "meetings"
title = "Meeting agendas"
version = "1.4.2"
api = "1.3"

[[tool]]
name = "build"
title = "Build a packet"
description = "Builds it."
effect = "draft"
permission = "build_packets"
[tool.input.meeting]
type = "string"

[[permission]]
name = "see_packets"
label = "See agenda packets"

[[permission]]
name = "build_packets"
label = "Build and send agenda packets"
help = "Emails the packet to board members."

[[page]]
name = "packets"
title = "Agenda packets"
section = "content"
icon = "calendar-check"
permission = "see_packets"
[[page.column]]
name = "meeting"
label = "Meeting"
kind = "link"
[[page.filter]]
name = "packet"
label = "Packet"
[[page.filter.option]]
value = "ready"
label = "Ready"
[[page.button]]
label = "Build a packet"
icon = "plus"
page = "build"

[[page]]
name = "build"
title = "Build a packet"
section = "content"
permission = "build_packets"
kind = "form"
parent = "packets"
tool = "build"
[[page.field]]
name = "meeting"
label = "Meeting"
kind = "select"
"#;

    #[test]
    fn pages_and_permissions_are_checked() {
        let m = Manifest::parse(PAGES).unwrap();
        assert_eq!(m.permission_key("see_packets"), "ext.meetings.see_packets");
        assert_eq!(m.permission_key("content.view"), "content.view");
        assert!(m.page("build").is_some_and(|p| !p.in_menu()));
        // Pages need API 1.3.
        let old = PAGES.replace("api = \"1.3\"", "api = \"1.2\"");
        assert!(Manifest::parse(&old).unwrap_err().0.contains("1.3"));
        let bad = |from: &str, to: &str, says: &str| {
            let t = PAGES.replacen(from, to, 1);
            assert_ne!(t, PAGES, "{from}");
            let e = Manifest::parse(&t).unwrap_err().0;
            assert!(e.contains(says), "{from} → {e}");
        };
        // Not under Extend, and a permission it has.
        bad(
            "section = \"content\"",
            "section = \"extend\"",
            "Extend is for",
        );
        bad(
            "permission = \"see_packets\"",
            "permission = \"see_all\"",
            "needs the permission",
        );
        bad(
            "permission = \"build_packets\"\n[tool.input",
            "permission = \"nope\"\n[tool.input",
            "The tool build",
        );
        // Every form field needs a label, and the tool must take it.
        bad(
            "label = \"Meeting\"\nkind = \"select\"",
            "label = \"\"\nkind = \"select\"",
            "no label",
        );
        bad(
            "name = \"meeting\"\nlabel = \"Meeting\"\nkind = \"select\"",
            "name = \"when\"\nlabel = \"Meeting\"\nkind = \"select\"",
            "does not take",
        );
        bad(
            "tool = \"build\"",
            "tool = \"nosuch\"",
            "not one of its [[tool]]s",
        );
        // A sub-page hangs off a page in the menu, and buttons go to sub-pages.
        bad("parent = \"packets\"", "parent = \"build\"", "sub-pages");
        let t = PAGES.replace(
            "[[page.button]]\nlabel = \"Build a packet\"\nicon = \"plus\"\npage = \"build\"\n",
            "",
        );
        let e = Manifest::parse(&t.replace("parent = \"packets\"", "parent = \"nosuch\""))
            .unwrap_err()
            .0;
        assert!(e.contains("hangs off"), "{e}");
        bad(
            "page = \"build\"",
            "page = \"packets\"",
            "not one of its sub-pages",
        );
        bad("kind = \"link\"", "kind = \"chart\"", "text or link column");
        bad(
            "label = \"See agenda packets\"",
            "label = \"see agenda packets\"",
            "starting with a verb",
        );
        // At most five pages in the menu; sub-pages don't count.
        let mut many = PAGES.to_owned();
        for i in 0..4 {
            many.push_str(&format!(
                "\n[[page]]\nname = \"p{i}\"\ntitle = \"P{i}\"\nsection = \"reports\"\npermission = \"content.view\"\n[[page.column]]\nname = \"n\"\nlabel = \"N\"\n"
            ));
        }
        assert!(Manifest::parse(&many).is_ok());
        many.push_str("\n[[page]]\nname = \"p9\"\ntitle = \"P9\"\nsection = \"reports\"\npermission = \"content.view\"\n[[page.column]]\nname = \"n\"\nlabel = \"N\"\n");
        assert!(Manifest::parse(&many).unwrap_err().0.contains("At most 5"));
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
