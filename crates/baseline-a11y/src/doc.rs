//! A flat, indexed view of the parsed HTML that rules query.
//!
//! One pass over the tree builds a list of elements in document order with
//! parent/child links, byte ranges, the enclosing `data-section`, and a
//! "hidden" flag. Rules look elements up by tag or id instead of re-walking
//! the tree, which keeps a full run to one parse plus cheap scans.

use std::cell::OnceCell;
use std::collections::HashMap;

use scraper::{ElementRef, Html, Node};

use crate::source_map::{SourceTag, scan};
use crate::{Location, Mode};

pub(crate) struct El<'a> {
    pub el: ElementRef<'a>,
    pub name: &'a str,
    pub parent: Option<usize>,
    pub children: Vec<usize>,
    pub range: Option<(usize, usize)>,
    /// Index of the nearest element (self included) with `data-section`.
    pub section: Option<usize>,
    /// Hidden from everyone (`hidden`, `display:none`) or from assistive
    /// technology (`aria-hidden="true"`), by itself or an ancestor.
    pub hidden: bool,
    /// One past the index of the last element in this subtree, so
    /// `idx + 1..end` are the descendants.
    pub end: usize,
}

impl<'a> El<'a> {
    pub fn attr(&self, name: &str) -> Option<&'a str> {
        attr(self.el.value(), name)
    }

    pub fn has(&self, name: &str) -> bool {
        attr(self.el.value(), name).is_some()
    }
}

pub(crate) struct Doc<'a> {
    pub src: &'a str,
    pub mode: Mode,
    pub els: Vec<El<'a>>,
    by_tag: HashMap<&'a str, Vec<usize>>,
    ids: HashMap<&'a str, Vec<usize>>,
    label_for: HashMap<&'a str, Vec<usize>>,
    by_node: HashMap<ego_tree::NodeId, usize>,
    /// Elements with a `role` attribute.
    roled: Vec<usize>,
    /// Accessible names, computed on first use (several rules ask for the same links).
    names: Vec<OnceCell<String>>,
}

const EMPTY: &[usize] = &[];

impl<'a> Doc<'a> {
    pub fn new(html: &'a Html, src: &'a str, mode: Mode) -> Self {
        let tags = scan(src);
        let mut doc = Doc {
            src,
            mode,
            els: Vec::with_capacity(tags.len() + 4),
            by_tag: HashMap::new(),
            ids: HashMap::new(),
            label_for: HashMap::new(),
            by_node: HashMap::with_capacity(tags.len() + 4),
            roled: Vec::new(),
            names: Vec::new(),
        };
        let mut cursor = 0usize;
        // (element, parent index)
        let mut stack: Vec<(ElementRef<'a>, Option<usize>)> = vec![(html.root_element(), None)];
        while let Some((el, parent)) = stack.pop() {
            let name = el.value().name();
            let idx = doc.els.len();
            let range = match_tag(&tags, &mut cursor, name);
            let v = el.value();
            let section = if attr(v, "data-section").is_some() {
                Some(idx)
            } else {
                parent.and_then(|p| doc.els[p].section)
            };
            let hidden = parent.is_some_and(|p| doc.els[p].hidden) || self_hidden(el);
            doc.els.push(El {
                el,
                name,
                parent,
                children: Vec::new(),
                range,
                section,
                hidden,
                end: idx + 1,
            });
            if let Some(p) = parent {
                doc.els[p].children.push(idx);
            }
            doc.by_tag.entry(name).or_default().push(idx);
            doc.by_node.insert(el.id(), idx);
            if attr(v, "role").is_some() {
                doc.roled.push(idx);
            }
            if let Some(id) = attr(v, "id") {
                doc.ids.entry(id).or_default().push(idx);
            }
            if name == "label"
                && let Some(f) = attr(v, "for")
            {
                doc.label_for.entry(f).or_default().push(idx);
            }
            if name == "template" {
                continue;
            }
            // Push children in reverse so they pop in document order.
            let start = stack.len();
            for child in el.children() {
                if let Some(c) = ElementRef::wrap(child) {
                    stack.push((c, Some(idx)));
                }
            }
            stack[start..].reverse();
        }
        doc.names = (0..doc.els.len()).map(|_| OnceCell::new()).collect();
        for i in (0..doc.els.len()).rev() {
            if let Some(&last) = doc.els[i].children.last() {
                doc.els[i].end = doc.els[last].end;
            }
        }
        doc
    }

    /// Indices of all descendants of `i`, in document order.
    pub fn descendants(&self, i: usize) -> std::ops::Range<usize> {
        i + 1..self.els[i].end
    }

    pub fn tagged(&self, name: &str) -> &[usize] {
        self.by_tag.get(name).map_or(EMPTY, |v| v.as_slice())
    }

    /// Elements with any of these tag names, in document order.
    pub fn tagged_any(&self, names: &[&str]) -> Vec<usize> {
        let mut out: Vec<usize> = names.iter().flat_map(|n| self.tagged(n)).copied().collect();
        out.sort_unstable();
        out
    }

    /// Elements whose first role token is one of `roles`.
    pub fn with_role(&self, roles: &[&str]) -> Vec<usize> {
        self.roled
            .iter()
            .copied()
            .filter(|&i| {
                self.els[i]
                    .attr("role")
                    .and_then(|r| r.split_ascii_whitespace().next())
                    .is_some_and(|r| roles.iter().any(|x| r.eq_ignore_ascii_case(x)))
            })
            .collect()
    }

    pub fn by_id(&self, id: &str) -> &[usize] {
        self.ids.get(id).map_or(EMPTY, |v| v.as_slice())
    }

    pub fn ids(&self) -> impl Iterator<Item = (&&'a str, &Vec<usize>)> {
        self.ids.iter()
    }

    pub fn labels_for(&self, id: &str) -> &[usize] {
        self.label_for.get(id).map_or(EMPTY, |v| v.as_slice())
    }

    pub fn index_of(&self, el: ElementRef<'_>) -> Option<usize> {
        self.by_node.get(&el.id()).copied()
    }

    pub fn is_document(&self) -> bool {
        self.mode == Mode::Document
    }

    pub fn ancestors(&self, i: usize) -> impl Iterator<Item = usize> + '_ {
        std::iter::successors(self.els[i].parent, move |&p| self.els[p].parent)
    }

    pub fn has_ancestor(&self, i: usize, name: &str) -> bool {
        self.ancestors(i).any(|a| self.els[a].name == name)
    }

    pub fn closest(&self, i: usize, names: &[&str]) -> Option<usize> {
        self.ancestors(i)
            .find(|&a| names.contains(&self.els[a].name))
    }

    /// Byte range of `i`, falling back to the nearest ancestor with one.
    pub fn range(&self, i: usize) -> (usize, usize) {
        std::iter::once(i)
            .chain(self.ancestors(i))
            .find_map(|a| self.els[a].range)
            .unwrap_or((0, self.src.len()))
    }

    pub fn location(&self, i: usize) -> Location {
        let (start, end) = self.range(i);
        Location {
            path: self.path(i),
            start,
            end,
            section: self.els[i]
                .section
                .and_then(|s| self.els[s].attr("data-section"))
                .map(str::to_string),
        }
    }

    /// CSS-like path. Starts at the nearest ancestor with a unique id, else
    /// at `body` (documents) or the fragment's top level.
    pub fn path(&self, i: usize) -> String {
        let mut segs: Vec<String> = Vec::new();
        let mut cur = Some(i);
        while let Some(c) = cur {
            let e = &self.els[c];
            if e.name == "html" {
                break;
            }
            if let Some(id) = e.attr("id")
                && self.by_id(id).len() == 1
                && is_simple_ident(id)
            {
                segs.push(format!("{}#{}", e.name, id));
                break;
            }
            let mut seg = e.name.to_string();
            if let Some(sec) = e.attr("data-section") {
                seg.push_str(&format!("[data-section=\"{}\"]", sec.replace('"', "\\\"")));
            } else if let Some(p) = e.parent {
                let same: Vec<usize> = self.els[p]
                    .children
                    .iter()
                    .copied()
                    .filter(|&s| self.els[s].name == e.name)
                    .collect();
                if same.len() > 1 {
                    let n = same.iter().position(|&s| s == c).unwrap_or(0) + 1;
                    seg.push_str(&format!(":nth-of-type({n})"));
                }
            }
            segs.push(seg);
            cur = e.parent;
        }
        segs.reverse();
        segs.join(" > ")
    }

    /// All text inside `i`, whitespace collapsed. Skips script/style.
    pub fn text(&self, i: usize) -> String {
        let mut out = String::new();
        collect_text(self.els[i].el, false, &mut out);
        collapse(&out)
    }

    /// Text a sighted reader sees inside `i` (skips hidden subtrees).
    pub fn visible_text(&self, i: usize) -> String {
        let mut out = String::new();
        collect_text(self.els[i].el, true, &mut out);
        collapse(&out)
    }

    /// A simplified accessible name (accname 1.2 steps that matter for
    /// server-rendered content).
    pub fn accessible_name(&self, i: usize) -> String {
        self.names[i].get_or_init(|| self.compute_name(i)).clone()
    }

    fn compute_name(&self, i: usize) -> String {
        let e = &self.els[i];
        if let Some(by) = e.attr("aria-labelledby") {
            let s: Vec<String> = by
                .split_ascii_whitespace()
                .filter_map(|id| self.by_id(id).first())
                .map(|&t| self.name_from_content(t))
                .filter(|s| !s.is_empty())
                .collect();
            if !s.is_empty() {
                return s.join(" ");
            }
        }
        if let Some(l) = e.attr("aria-label").map(str::trim)
            && !l.is_empty()
        {
            return collapse(l);
        }
        match e.name {
            "img" | "area" => {
                if let Some(alt) = e.attr("alt") {
                    return collapse(alt);
                }
            }
            "input" => {
                let ty = e.attr("type").unwrap_or("text").to_ascii_lowercase();
                match ty.as_str() {
                    "image" => {
                        if let Some(alt) = e.attr("alt") {
                            return collapse(alt);
                        }
                    }
                    "submit" | "reset" | "button" => {
                        if let Some(v) = e.attr("value") {
                            return collapse(v);
                        }
                        return match ty.as_str() {
                            "submit" => "Submit".into(),
                            "reset" => "Reset".into(),
                            _ => String::new(),
                        };
                    }
                    _ => {
                        let l = self.label_text(i);
                        if !l.is_empty() {
                            return l;
                        }
                    }
                }
            }
            "select" | "textarea" | "meter" | "progress" | "output" => {
                let l = self.label_text(i);
                if !l.is_empty() {
                    return l;
                }
            }
            "svg" => {
                if let Some(&t) = e.children.iter().find(|&&c| self.els[c].name == "title") {
                    return self.text(t);
                }
            }
            "figure" => {
                if let Some(&c) = e
                    .children
                    .iter()
                    .find(|&&c| self.els[c].name == "figcaption")
                {
                    return self.text(c);
                }
            }
            "table" => {
                if let Some(&c) = e.children.iter().find(|&&c| self.els[c].name == "caption") {
                    return self.text(c);
                }
            }
            "fieldset" => {
                if let Some(&c) = e.children.iter().find(|&&c| self.els[c].name == "legend") {
                    return self.text(c);
                }
            }
            _ => {
                if names_from_content(e.name, e.attr("role")) {
                    let s = self.name_from_content(i);
                    if !s.is_empty() {
                        return s;
                    }
                }
            }
        }
        e.attr("title").map(collapse).unwrap_or_default()
    }

    /// Text of labels pointing at `i` (by `for`, or wrapping it).
    pub fn label_text(&self, i: usize) -> String {
        let mut parts = Vec::new();
        if let Some(id) = self.els[i].attr("id") {
            for &l in self.labels_for(id) {
                parts.push(self.label_content(l, i));
            }
        }
        // A wrapping label counts unless it points (by `for`) elsewhere or
        // was already counted above.
        if let Some(l) = self.closest(i, &["label"])
            && self.els[l].attr("for").is_none()
        {
            parts.push(self.label_content(l, i));
        }
        collapse(&parts.join(" "))
    }

    /// A label's text, leaving out the control itself (e.g. a select's options).
    fn label_content(&self, label: usize, control: usize) -> String {
        let mut out = String::new();
        self.name_walk(self.els[label].el, Some(control), &mut out);
        collapse(&out)
    }

    /// Name from content: text, plus alt text of images, minus hidden parts.
    pub fn name_from_content(&self, i: usize) -> String {
        let mut out = String::new();
        self.name_walk(self.els[i].el, None, &mut out);
        collapse(&out)
    }

    fn name_walk(&self, el: ElementRef<'a>, skip: Option<usize>, out: &mut String) {
        for child in el.children() {
            match child.value() {
                Node::Text(t) => out.push_str(t),
                Node::Element(e) => {
                    let Some(c) = ElementRef::wrap(child) else {
                        continue;
                    };
                    let ci = self.index_of(c);
                    if ci.is_some() && ci == skip {
                        continue;
                    }
                    if self_hidden(c) {
                        continue;
                    }
                    let name = e.name();
                    if matches!(name, "script" | "style" | "template" | "noscript") {
                        continue;
                    }
                    if let Some(l) = attr(e, "aria-label").map(str::trim)
                        && !l.is_empty()
                    {
                        out.push(' ');
                        out.push_str(l);
                        out.push(' ');
                        continue;
                    }
                    match name {
                        "img" | "area" => {
                            if let Some(alt) = attr(e, "alt") {
                                out.push(' ');
                                out.push_str(alt);
                                out.push(' ');
                            } else if let Some(t) = attr(e, "title") {
                                out.push(' ');
                                out.push_str(t);
                                out.push(' ');
                            }
                        }
                        "input" => {
                            if let Some(v) = attr(e, "value") {
                                out.push(' ');
                                out.push_str(v);
                                out.push(' ');
                            }
                        }
                        "select" | "textarea" => {}
                        "svg" => {
                            if let Some(ci) = ci
                                && let Some(&t) = self.els[ci]
                                    .children
                                    .iter()
                                    .find(|&&c| self.els[c].name == "title")
                            {
                                out.push(' ');
                                out.push_str(&self.text(t));
                                out.push(' ');
                            }
                        }
                        _ => {
                            let block = is_block(name);
                            if block {
                                out.push(' ');
                            }
                            self.name_walk(c, skip, out);
                            if block {
                                out.push(' ');
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// The source text of `i`'s start tag (for messages and debugging).
    #[allow(dead_code)]
    pub fn start_tag(&self, i: usize) -> &'a str {
        let (s, e) = self.range(i);
        let slice = &self.src[s..e];
        match slice.find('>') {
            Some(p) => &slice[..=p],
            None => slice,
        }
    }
}

fn match_tag(tags: &[SourceTag], cursor: &mut usize, name: &str) -> Option<(usize, usize)> {
    const LOOKAHEAD: usize = 8;
    let window = tags.iter().enumerate().skip(*cursor).take(LOOKAHEAD);
    for (k, tag) in window {
        if tag.name == name {
            *cursor = k + 1;
            return Some((tag.start, tag.end));
        }
    }
    None
}

/// Attribute lookup by local name. Faster than `Element::attr`, which
/// interns the name as an atom on every call.
#[inline]
pub(crate) fn attr<'e>(el: &'e scraper::node::Element, name: &str) -> Option<&'e str> {
    el.attrs
        .iter()
        .find(|(q, _)| &*q.local == name)
        .map(|(_, v)| &**v)
}

pub(crate) fn self_hidden(el: ElementRef<'_>) -> bool {
    let v = el.value();
    if attr(v, "hidden").is_some() {
        return true;
    }
    if attr(v, "aria-hidden").is_some_and(|a| a.trim().eq_ignore_ascii_case("true")) {
        return true;
    }
    self_hidden_display(el)
}

/// Hidden by inline `display:none` or `visibility:hidden`.
pub(crate) fn self_hidden_display(el: ElementRef<'_>) -> bool {
    attr(el.value(), "style").is_some_and(|style| {
        let s = style.to_ascii_lowercase().replace([' ', '\t', '\n'], "");
        s.contains("display:none") || s.contains("visibility:hidden")
    })
}

fn collect_text(el: ElementRef<'_>, visible_only: bool, out: &mut String) {
    for child in el.children() {
        match child.value() {
            Node::Text(t) => out.push_str(t),
            Node::Element(e) => {
                if matches!(e.name(), "script" | "style" | "template" | "noscript") {
                    continue;
                }
                let Some(c) = ElementRef::wrap(child) else {
                    continue;
                };
                if visible_only && self_hidden(c) {
                    continue;
                }
                let block = is_block(e.name()) || e.name() == "br";
                if block {
                    out.push(' ');
                }
                collect_text(c, visible_only, out);
                if block {
                    out.push(' ');
                }
            }
            _ => {}
        }
    }
}

pub(crate) fn collapse(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for w in s.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(w);
    }
    out
}

fn is_simple_ident(s: &str) -> bool {
    let mut chars = s.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

pub(crate) fn is_block(name: &str) -> bool {
    matches!(
        name,
        "p" | "div"
            | "li"
            | "ul"
            | "ol"
            | "dl"
            | "dt"
            | "dd"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "section"
            | "article"
            | "aside"
            | "header"
            | "footer"
            | "nav"
            | "main"
            | "blockquote"
            | "figure"
            | "figcaption"
            | "table"
            | "tr"
            | "td"
            | "th"
            | "caption"
            | "pre"
            | "address"
            | "hr"
            | "form"
            | "fieldset"
            | "legend"
            | "details"
            | "summary"
    )
}

/// Roles and elements whose accessible name comes from their content.
fn names_from_content(tag: &str, role: Option<&str>) -> bool {
    if let Some(r) = role.and_then(|r| r.split_ascii_whitespace().next()) {
        return matches!(
            r,
            "button"
                | "cell"
                | "checkbox"
                | "columnheader"
                | "gridcell"
                | "heading"
                | "link"
                | "menuitem"
                | "menuitemcheckbox"
                | "menuitemradio"
                | "option"
                | "radio"
                | "row"
                | "rowheader"
                | "switch"
                | "tab"
                | "tooltip"
                | "treeitem"
        );
    }
    matches!(
        tag,
        "a" | "button"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "summary"
            | "td"
            | "th"
            | "option"
            | "label"
            | "legend"
            | "caption"
            | "figcaption"
            | "li"
            | "dt"
            | "dd"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_doc(src: &str, mode: Mode, f: impl FnOnce(&Doc)) {
        let html = match mode {
            Mode::Document => Html::parse_document(src),
            Mode::Fragment => Html::parse_fragment(src),
        };
        let doc = Doc::new(&html, src, mode);
        f(&doc)
    }

    #[test]
    fn ranges_and_sections() {
        let src = r#"<section data-section="steps"><h2>Hi</h2><table><tr><td>x</td></tr></table></section>"#;
        with_doc(src, Mode::Fragment, |d| {
            let h2 = d.tagged("h2")[0];
            let (s, e) = d.range(h2);
            assert_eq!(&src[s..e], "<h2>Hi</h2>");
            let loc = d.location(h2);
            assert_eq!(loc.section.as_deref(), Some("steps"));
            assert_eq!(loc.path, r#"section[data-section="steps"] > h2"#);
            // Implied tbody has no range of its own; td still matches.
            let td = d.tagged("td")[0];
            assert_eq!(&src[d.range(td).0..d.range(td).1], "<td>x</td>");
        });
    }

    #[test]
    fn document_paths() {
        let src = "<!doctype html><html lang=en><head><title>t</title></head><body><main><p>a</p><p>b <a href=x>c</a></p></main></body></html>";
        with_doc(src, Mode::Document, |d| {
            let a = d.tagged("a")[0];
            assert_eq!(d.path(a), "body > main > p:nth-of-type(2) > a");
            assert_eq!(&src[d.range(a).0..d.range(a).1], "<a href=x>c</a>");
        });
    }

    #[test]
    fn names() {
        let src = r#"<a href="/"><img src="l.png" alt="Home"></a>
            <a href="/x" aria-label="Contact us">✉</a>
            <label for="q">Search</label><input id="q">
            <label>Email <input type="email"></label>
            <a href="/y">Read <span aria-hidden="true">→</span>more</a>
            <span id="l1">Billing</span><input aria-labelledby="l1">"#;
        with_doc(src, Mode::Fragment, |d| {
            let a = d.tagged("a");
            assert_eq!(d.accessible_name(a[0]), "Home");
            assert_eq!(d.accessible_name(a[1]), "Contact us");
            assert_eq!(d.accessible_name(a[2]), "Read more");
            let inp = d.tagged("input");
            assert_eq!(d.accessible_name(inp[0]), "Search");
            assert_eq!(d.accessible_name(inp[1]), "Email");
            assert_eq!(d.accessible_name(inp[2]), "Billing");
        });
    }
}
