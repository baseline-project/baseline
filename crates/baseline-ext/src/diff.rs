//! What an update changes, from the old manifest to the new one (E04's expanded row).
//!
//! - **Access** added or removed: content it reads, content it writes, hosts it sends to. An
//!   update that adds any ([`Diff::adds_access`]) is left out of "Update all" and needs the
//!   person to tick "I have read what this update can access".
//! - **What it adds** added or removed: sections, content types, listings, field types, tools
//!   jobs, pages and permissions. One that removes a section type still on pages is blocked (the
//!   server counts).
use crate::manifest::Manifest;
use serde::Serialize;

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Diff {
    pub read_added: Vec<String>,
    pub read_removed: Vec<String>,
    pub write_added: Vec<String>,
    pub write_removed: Vec<String>,
    pub hosts_added: Vec<String>,
    pub hosts_removed: Vec<String>,
    /// Section names (without the prefix).
    pub sections_added: Vec<String>,
    pub sections_removed: Vec<String>,
    pub types_added: Vec<String>,
    pub types_removed: Vec<String>,
    pub listings_added: Vec<String>,
    pub listings_removed: Vec<String>,
    pub field_types_added: Vec<String>,
    pub field_types_removed: Vec<String>,
    pub tools_added: Vec<String>,
    pub tools_removed: Vec<String>,
    pub jobs_added: Vec<String>,
    pub jobs_removed: Vec<String>,
    /// Page names (API 1.3).
    pub pages_added: Vec<String>,
    pub pages_removed: Vec<String>,
    /// Permission names, without the `ext.<name>.` prefix (API 1.3).
    pub permissions_added: Vec<String>,
    pub permissions_removed: Vec<String>,
}

fn sets(old: &[String], new: &[String]) -> (Vec<String>, Vec<String>) {
    let added = new.iter().filter(|n| !old.contains(n)).cloned().collect();
    let removed = old.iter().filter(|o| !new.contains(o)).cloned().collect();
    (added, removed)
}

/// Content types read or written: `*` covers every one.
fn access_sets(old: &[String], new: &[String]) -> (Vec<String>, Vec<String>) {
    let star = |l: &[String]| l.iter().any(|t| t == "*");
    match (star(old), star(new)) {
        (true, true) => (Vec::new(), Vec::new()),
        (false, true) => (vec!["*".into()], Vec::new()),
        (true, false) => (Vec::new(), vec!["*".into()]),
        (false, false) => sets(old, new),
    }
}

fn names<T>(l: &[T], f: impl Fn(&T) -> &String) -> Vec<String> {
    l.iter().map(|x| f(x).clone()).collect()
}

impl Diff {
    pub fn of(old: &Manifest, new: &Manifest) -> Diff {
        let (read_added, read_removed) = access_sets(&old.access.read, &new.access.read);
        let (write_added, write_removed) = access_sets(&old.access.write, &new.access.write);
        let lower =
            |l: &[String]| -> Vec<String> { l.iter().map(|h| h.to_ascii_lowercase()).collect() };
        let (hosts_added, hosts_removed) = sets(&lower(&old.access.http), &lower(&new.access.http));
        let (sections_added, sections_removed) = sets(
            &names(&old.sections, |s| &s.name),
            &names(&new.sections, |s| &s.name),
        );
        let (types_added, types_removed) = sets(
            &names(&old.content_types, |s| &s.name),
            &names(&new.content_types, |s| &s.name),
        );
        let (listings_added, listings_removed) = sets(
            &names(&old.listings, |s| &s.name),
            &names(&new.listings, |s| &s.name),
        );
        let (field_types_added, field_types_removed) = sets(
            &names(&old.field_types, |s| &s.name),
            &names(&new.field_types, |s| &s.name),
        );
        let (tools_added, tools_removed) = sets(
            &names(&old.tools, |s| &s.name),
            &names(&new.tools, |s| &s.name),
        );
        let (jobs_added, jobs_removed) = sets(
            &names(&old.jobs, |s| &s.name),
            &names(&new.jobs, |s| &s.name),
        );
        let (pages_added, pages_removed) = sets(
            &names(&old.pages, |s| &s.name),
            &names(&new.pages, |s| &s.name),
        );
        let (permissions_added, permissions_removed) = sets(
            &names(&old.permissions, |s| &s.name),
            &names(&new.permissions, |s| &s.name),
        );
        Diff {
            pages_added,
            pages_removed,
            permissions_added,
            permissions_removed,
            read_added,
            read_removed,
            write_added,
            write_removed,
            hosts_added,
            hosts_removed,
            sections_added,
            sections_removed,
            types_added,
            types_removed,
            listings_added,
            listings_removed,
            field_types_added,
            field_types_removed,
            tools_added,
            tools_removed,
            jobs_added,
            jobs_removed,
        }
    }

    /// It can reach something it couldn't before: needs the person's tick.
    pub fn adds_access(&self) -> bool {
        !self.read_added.is_empty() || !self.write_added.is_empty() || !self.hosts_added.is_empty()
    }

    pub fn changes_access(&self) -> bool {
        self.adds_access()
            || !self.read_removed.is_empty()
            || !self.write_removed.is_empty()
            || !self.hosts_removed.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD: &str = r#"
[extension]
name = "forms2"
title = "Forms"
version = "2.3.0"
api = "1.2"
[[section]]
name = "form"
label = "Form"
[[section]]
name = "poll"
label = "Poll"
[access]
read = ["page"]
write = ["page"]
"#;

    #[test]
    fn access_and_parts_are_compared() {
        let old = Manifest::parse(OLD).unwrap();
        let new = Manifest::parse(
            &OLD.replace("2.3.0", "2.4.0")
                .replace("[[section]]\nname = \"poll\"\nlabel = \"Poll\"\n", "")
                .replace("read = [\"page\"]", "read = [\"page\", \"media\"]")
                .replace(
                    "write = [\"page\"]",
                    "write = []\nhttp = [\"scan.portalder.gov\"]",
                ),
        )
        .unwrap();
        let d = Diff::of(&old, &new);
        assert_eq!(d.read_added, vec!["media"]);
        assert_eq!(d.write_removed, vec!["page"]);
        assert_eq!(d.hosts_added, vec!["scan.portalder.gov"]);
        assert_eq!(d.sections_removed, vec!["poll"]);
        assert!(d.adds_access());
        // The other way round: writing Pages comes back, the host goes.
        let back = Diff::of(&new, &old);
        assert_eq!(back.write_added, vec!["page"]);
        assert_eq!(back.hosts_removed, vec!["scan.portalder.gov"]);
        // Only taking access away needs no tick.
        let fewer = Manifest::parse(&OLD.replace("write = [\"page\"]", "write = []")).unwrap();
        let d = Diff::of(&old, &fewer);
        assert!(!d.adds_access() && d.changes_access());
        assert_eq!(back.sections_added, vec!["poll"]);
        // Reading everything covers any one type.
        let star = Manifest::parse(&OLD.replace("read = [\"page\"]", "read = [\"*\"]")).unwrap();
        assert_eq!(Diff::of(&old, &star).read_added, vec!["*"]);
        assert_eq!(Diff::of(&star, &new).read_removed, vec!["*"]);
        assert!(Diff::of(&star, &new).read_added.is_empty());
        assert!(Diff::of(&old, &old) == Diff::default());
    }
}
