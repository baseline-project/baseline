//! Links: empty, ambiguous, duplicated, URL text, new windows, PDFs.

use std::collections::HashMap;

use super::{Rule, Sink, contains_image, links, normalize};
use crate::Context;
use crate::doc::Doc;

const AMBIGUOUS: &[&str] = &[
    "click here",
    "click",
    "here",
    "click this",
    "click this link",
    "read more",
    "more",
    "more info",
    "more information",
    "learn more",
    "find out more",
    "see more",
    "view more",
    "continue",
    "continue reading",
    "details",
    "more details",
    "link",
    "this link",
    "this",
    "this page",
    "go",
    "go here",
    "info",
    "page",
    "website",
    "click for more",
    "download",
    "view",
    "open",
];

pub(crate) fn is_ambiguous(name: &str) -> bool {
    let n = normalize(name);
    AMBIGUOUS.contains(&n.as_str())
}

pub(crate) struct Empty;
impl Rule for Empty {
    fn id(&self) -> &'static str {
        "link-empty"
    }
    fn check(&self, doc: &Doc, _: &Context, out: &mut Sink) {
        let ls = links(doc);
        out.examined(ls.len());
        for a in ls {
            // Image-only links are reported by img-link-no-text.
            if doc.accessible_name(a).is_empty() && !contains_image(doc, a) {
                out.at(a, &[]);
            }
        }
    }
}

pub(crate) struct Ambiguous;
impl Rule for Ambiguous {
    fn id(&self) -> &'static str {
        "link-ambiguous"
    }
    fn check(&self, doc: &Doc, _: &Context, out: &mut Sink) {
        for a in links(doc) {
            let name = doc.accessible_name(a);
            if is_ambiguous(&name) {
                out.at(a, &[("text", name)]);
            }
        }
    }
}

/// Normalise an href for comparison: trim, lower-case scheme and host,
/// drop a trailing slash and `index.html`.
fn norm_href(h: &str) -> String {
    let h = h.trim();
    let (base, frag) = match h.split_once('#') {
        Some((b, f)) => (b, Some(f)),
        None => (h, None),
    };
    let mut b = base.to_string();
    if let Some(rest) = b.strip_prefix("http://").or(b.strip_prefix("https://")) {
        let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
        b = format!(
            "//{}/{}",
            host.to_lowercase().trim_start_matches("www."),
            path
        );
    }
    for suffix in ["index.html", "index.htm"] {
        if let Some(s) = b.strip_suffix(suffix) {
            b = s.to_string();
        }
    }
    while b.len() > 1 && b.ends_with('/') {
        b.pop();
    }
    match frag {
        Some(f) if !f.is_empty() => format!("{b}#{f}"),
        _ => b,
    }
}

pub(crate) struct SameTextDifferentUrl;
impl Rule for SameTextDifferentUrl {
    fn id(&self) -> &'static str {
        "link-same-text-different-url"
    }
    fn check(&self, doc: &Doc, _: &Context, out: &mut Sink) {
        // text -> (first href, hrefs already reported)
        let mut seen: HashMap<String, (String, Vec<String>)> = HashMap::new();
        for a in links(doc) {
            let Some(href) = doc.els[a].attr("href") else {
                continue;
            };
            let name = doc.accessible_name(a);
            let key = normalize(&name);
            // Empty and "click here" links are already reported on their own.
            if key.is_empty() || is_ambiguous(&name) {
                continue;
            }
            let h = norm_href(href);
            match seen.get_mut(&key) {
                None => {
                    seen.insert(key, (h, Vec::new()));
                }
                Some((first, reported)) => {
                    if *first != h && !reported.contains(&h) {
                        reported.push(h);
                        out.at(a, &[("text", name)]);
                    }
                }
            }
        }
    }
}

fn looks_like_url(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() || t.contains(char::is_whitespace) {
        return false;
    }
    let l = t.to_lowercase();
    if l.starts_with("http://")
        || l.starts_with("https://")
        || l.starts_with("www.")
        || l.starts_with("ftp://")
    {
        return true;
    }
    if l.contains('@') {
        // Email addresses read fine.
        return false;
    }
    // bare domain with optional path: example.com, town.gov/permits
    let host = l.split('/').next().unwrap_or("");
    let parts: Vec<&str> = host.split('.').collect();
    parts.len() >= 2
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
        && parts.last().is_some_and(|tld| {
            (2..=6).contains(&tld.len()) && tld.chars().all(|c| c.is_ascii_alphabetic())
        })
        && !parts[..parts.len() - 1]
            .iter()
            .all(|p| p.chars().all(|c| c.is_ascii_digit()))
}

pub(crate) struct UrlText;
impl Rule for UrlText {
    fn id(&self) -> &'static str {
        "link-url-text"
    }
    fn check(&self, doc: &Doc, _: &Context, out: &mut Sink) {
        for a in links(doc) {
            if looks_like_url(&doc.accessible_name(a)) {
                out.at(a, &[]);
            }
        }
    }
}

pub(crate) struct NewWindow;
impl Rule for NewWindow {
    fn id(&self) -> &'static str {
        "link-new-window"
    }
    fn check(&self, doc: &Doc, _: &Context, out: &mut Sink) {
        for a in links(doc) {
            let e = &doc.els[a];
            let Some(target) = e.attr("target") else {
                continue;
            };
            let t = target.trim().to_ascii_lowercase();
            if t.is_empty() || matches!(t.as_str(), "_self" | "_parent" | "_top") {
                continue;
            }
            let mut said = doc.accessible_name(a);
            // Visually hidden text counts, and so do title and describedby.
            said.push(' ');
            said.push_str(&doc.text(a));
            if let Some(title) = e.attr("title") {
                said.push(' ');
                said.push_str(title);
            }
            if let Some(ids) = e.attr("aria-describedby") {
                for id in ids.split_ascii_whitespace() {
                    if let Some(&d) = doc.by_id(id).first() {
                        said.push(' ');
                        said.push_str(&doc.text(d));
                    }
                }
            }
            let s = said.to_lowercase();
            let warned = [
                "new window",
                "new tab",
                "new browser",
                "opens in",
                "opens a new",
                "external",
            ]
            .iter()
            .any(|w| s.contains(w));
            if !warned {
                out.at(a, &[]);
            }
        }
    }
}

pub(crate) fn is_pdf(href: &str) -> bool {
    let path = href.trim().split(['?', '#']).next().unwrap_or("");
    path.len() > 4 && path[path.len() - 4..].eq_ignore_ascii_case(".pdf")
}

pub(crate) struct Pdf;
impl Rule for Pdf {
    fn id(&self) -> &'static str {
        "link-pdf"
    }
    fn check(&self, doc: &Doc, _: &Context, out: &mut Sink) {
        let pdfs: Vec<usize> = links(doc)
            .into_iter()
            .filter(|&a| doc.els[a].attr("href").is_some_and(is_pdf))
            .collect();
        out.examined(pdfs.len());
        for a in pdfs {
            out.at(a, &[]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        for t in [
            "https://example.com",
            "www.town.gov",
            "town.gov/permits",
            "example.co.uk",
        ] {
            assert!(looks_like_url(t), "{t}");
        }
        for t in [
            "Pay online",
            "jane@town.gov",
            "3.5",
            "v1.2",
            "e.g.",
            "Section 4.2",
        ] {
            assert!(!looks_like_url(t), "{t}");
        }
    }

    #[test]
    fn hrefs() {
        assert_eq!(
            norm_href("https://www.Town.gov/permits/"),
            norm_href("https://town.gov/permits")
        );
        assert_ne!(norm_href("/a#x"), norm_href("/a#y"));
        assert!(is_pdf("/files/Permit.PDF?v=2"));
        assert!(!is_pdf("/pdf-guide"));
    }
}
