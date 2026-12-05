//! ARIA basics: role names, aria-hidden on focusable content, duplicate ids.

use std::collections::HashSet;

use super::{Rule, Sink};
use crate::Context;
use crate::doc::Doc;

/// WAI-ARIA 1.2 roles, plus DPUB-ARIA (`doc-*`) and Graphics-ARIA (`graphics-*`).
const ROLES: &[&str] = &[
    "alert",
    "alertdialog",
    "application",
    "article",
    "banner",
    "blockquote",
    "button",
    "caption",
    "cell",
    "checkbox",
    "code",
    "columnheader",
    "combobox",
    "comment",
    "complementary",
    "contentinfo",
    "definition",
    "deletion",
    "dialog",
    "directory",
    "document",
    "emphasis",
    "feed",
    "figure",
    "form",
    "generic",
    "grid",
    "gridcell",
    "group",
    "heading",
    "img",
    "image",
    "insertion",
    "link",
    "list",
    "listbox",
    "listitem",
    "log",
    "main",
    "mark",
    "marquee",
    "math",
    "menu",
    "menubar",
    "menuitem",
    "menuitemcheckbox",
    "menuitemradio",
    "meter",
    "navigation",
    "none",
    "note",
    "option",
    "paragraph",
    "presentation",
    "progressbar",
    "radio",
    "radiogroup",
    "region",
    "row",
    "rowgroup",
    "rowheader",
    "scrollbar",
    "search",
    "searchbox",
    "separator",
    "slider",
    "spinbutton",
    "status",
    "strong",
    "subscript",
    "suggestion",
    "superscript",
    "switch",
    "tab",
    "table",
    "tablist",
    "tabpanel",
    "term",
    "textbox",
    "time",
    "timer",
    "toolbar",
    "tooltip",
    "tree",
    "treegrid",
    "treeitem",
    // DPUB-ARIA 1.1
    "doc-abstract",
    "doc-acknowledgments",
    "doc-afterword",
    "doc-appendix",
    "doc-backlink",
    "doc-biblioentry",
    "doc-bibliography",
    "doc-biblioref",
    "doc-chapter",
    "doc-colophon",
    "doc-conclusion",
    "doc-cover",
    "doc-credit",
    "doc-credits",
    "doc-dedication",
    "doc-endnote",
    "doc-endnotes",
    "doc-epigraph",
    "doc-epilogue",
    "doc-errata",
    "doc-example",
    "doc-footnote",
    "doc-foreword",
    "doc-glossary",
    "doc-glossref",
    "doc-index",
    "doc-introduction",
    "doc-noteref",
    "doc-notice",
    "doc-pagebreak",
    "doc-pagefooter",
    "doc-pageheader",
    "doc-pagelist",
    "doc-part",
    "doc-preface",
    "doc-prologue",
    "doc-pullquote",
    "doc-qna",
    "doc-subtitle",
    "doc-tip",
    "doc-toc",
    // Graphics-ARIA
    "graphics-document",
    "graphics-object",
    "graphics-symbol",
];

pub(crate) struct RoleInvalid;
impl Rule for RoleInvalid {
    fn id(&self) -> &'static str {
        "aria-role-invalid"
    }
    fn check(&self, doc: &Doc, _: &Context, out: &mut Sink) {
        let mut n = 0;
        for (i, e) in doc.els.iter().enumerate() {
            let Some(role) = e.attr("role") else { continue };
            n += 1;
            for token in role.split_ascii_whitespace() {
                let t = token.to_ascii_lowercase();
                if !ROLES.contains(&t.as_str()) {
                    out.at(i, &[("role", token.to_string())]);
                    break;
                }
            }
        }
        out.examined(n);
    }
}

/// Can `i` receive keyboard focus by tabbing?
fn focusable(doc: &Doc, i: usize) -> bool {
    let e = &doc.els[i];
    if let Some(t) = e.attr("tabindex") {
        return t.trim().parse::<i32>().is_ok_and(|v| v >= 0);
    }
    if e.has("disabled") || e.has("inert") {
        return false;
    }
    if e.attr("contenteditable")
        .is_some_and(|v| !v.trim().eq_ignore_ascii_case("false"))
    {
        return true;
    }
    match e.name {
        "a" | "area" => e.has("href"),
        "button" | "select" | "textarea" | "iframe" | "summary" => true,
        "input" => e
            .attr("type")
            .is_none_or(|t| !t.trim().eq_ignore_ascii_case("hidden")),
        "audio" | "video" => e.has("controls"),
        _ => false,
    }
}

pub(crate) struct HiddenFocusable;
impl Rule for HiddenFocusable {
    fn id(&self) -> &'static str {
        "aria-hidden-focusable"
    }
    fn check(&self, doc: &Doc, _: &Context, out: &mut Sink) {
        let mut skip_until = 0;
        for (i, e) in doc.els.iter().enumerate() {
            if i < skip_until {
                continue;
            }
            let hidden = e
                .attr("aria-hidden")
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"));
            if !hidden {
                continue;
            }
            // `hidden`/display:none content cannot be focused at all.
            let truly_hidden = e.has("hidden") || crate::doc::self_hidden_display(e.el);
            if truly_hidden {
                skip_until = e.end;
                continue;
            }
            let any = focusable(doc, i)
                || doc
                    .descendants(i)
                    .any(|d| focusable(doc, d) && !doc.els[d].has("hidden"));
            if any {
                out.at(i, &[]);
                // Report the outermost hidden element only.
                skip_until = e.end;
            }
        }
    }
}

/// Ids pointed to by labels, ARIA relationships and table headers.
fn referenced_ids<'a>(doc: &Doc<'a>) -> HashSet<&'a str> {
    let mut set = HashSet::new();
    const ATTRS: &[&str] = &[
        "for",
        "aria-labelledby",
        "aria-describedby",
        "aria-controls",
        "aria-owns",
        "aria-activedescendant",
        "aria-details",
        "aria-errormessage",
        "aria-flowto",
        "headers",
        "list",
        "form",
    ];
    for e in &doc.els {
        for a in ATTRS {
            if let Some(v) = e.attr(a) {
                set.extend(v.split_ascii_whitespace());
            }
        }
    }
    set
}

fn duplicates<'a>(doc: &Doc<'a>) -> Vec<(&'a str, Vec<usize>)> {
    let mut v: Vec<(&str, Vec<usize>)> = doc
        .ids()
        .filter(|(id, els)| els.len() > 1 && !id.trim().is_empty())
        .map(|(id, els)| (*id, els.clone()))
        .collect();
    v.sort_by_key(|(_, els)| els[0]);
    v
}

pub(crate) struct DuplicateId;
impl Rule for DuplicateId {
    fn id(&self) -> &'static str {
        "duplicate-id"
    }
    fn check(&self, doc: &Doc, _: &Context, out: &mut Sink) {
        let refs = referenced_ids(doc);
        for (id, els) in duplicates(doc) {
            if !refs.contains(id) {
                out.at(
                    els[1],
                    &[("id", id.to_string()), ("count", els.len().to_string())],
                );
            }
        }
    }
}

pub(crate) struct DuplicateIdReferenced;
impl Rule for DuplicateIdReferenced {
    fn id(&self) -> &'static str {
        "duplicate-id-referenced"
    }
    fn check(&self, doc: &Doc, _: &Context, out: &mut Sink) {
        let refs = referenced_ids(doc);
        for (id, els) in duplicates(doc) {
            if refs.contains(id) {
                out.at(
                    els[1],
                    &[("id", id.to_string()), ("count", els.len().to_string())],
                );
            }
        }
    }
}
