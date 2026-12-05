//! Tables: header cells, header scope, layout tables.

use super::{Rule, Sink, has_role};
use crate::Context;
use crate::doc::Doc;

struct TableInfo {
    idx: usize,
    /// Rows owned by this table (not nested tables), each a list of cells.
    rows: Vec<Vec<usize>>,
    has_th: bool,
    has_caption: bool,
    has_thead: bool,
    nested: bool,
    block_content: bool,
    uses_headers_attr: bool,
}

impl TableInfo {
    fn max_cols(&self) -> usize {
        self.rows.iter().map(Vec::len).max().unwrap_or(0)
    }

    fn is_layout(&self, doc: &Doc) -> bool {
        if self.has_th || self.has_caption || self.has_thead || doc.els[self.idx].has("summary") {
            return false;
        }
        self.nested || self.rows.len() <= 1 || self.max_cols() <= 1 || self.block_content
    }
}

fn tables(doc: &Doc) -> Vec<TableInfo> {
    let mut out = Vec::new();
    for &t in doc.tagged("table") {
        let e = &doc.els[t];
        if e.hidden || has_role(doc, t, &["presentation", "none"]) {
            continue;
        }
        let mut info = TableInfo {
            idx: t,
            rows: Vec::new(),
            has_th: false,
            has_caption: false,
            has_thead: false,
            nested: false,
            block_content: false,
            uses_headers_attr: false,
        };
        for d in doc.descendants(t) {
            let de = &doc.els[d];
            // Only cells that belong to this table, not a nested one.
            let owner = doc.closest(d, &["table"]);
            if de.name == "table" {
                info.nested = true;
                continue;
            }
            if owner != Some(t) {
                continue;
            }
            match de.name {
                "tr" => info.rows.push(
                    de.children
                        .iter()
                        .copied()
                        .filter(|&c| matches!(doc.els[c].name, "td" | "th"))
                        .collect(),
                ),
                "th" => info.has_th = true,
                "caption" => info.has_caption = true,
                "thead" => info.has_thead = true,
                "td" if de.has("headers") => info.uses_headers_attr = true,
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "form" | "ul" | "ol" | "nav"
                | "article" | "section" => info.block_content = true,
                _ => {}
            }
            if has_role(doc, d, &["columnheader", "rowheader"]) {
                info.has_th = true;
            }
        }
        out.push(info);
    }
    out
}

pub(crate) struct NoHeaders;
impl Rule for NoHeaders {
    fn id(&self) -> &'static str {
        "table-no-headers"
    }
    fn check(&self, doc: &Doc, _: &Context, out: &mut Sink) {
        let ts = tables(doc);
        out.examined(ts.len());
        for t in ts {
            if !t.has_th && !t.is_layout(doc) && t.rows.len() >= 2 && t.max_cols() >= 2 {
                out.at(t.idx, &[]);
            }
        }
    }
}

pub(crate) struct ThScope;
impl Rule for ThScope {
    fn id(&self) -> &'static str {
        "table-th-scope"
    }
    fn check(&self, doc: &Doc, _: &Context, out: &mut Sink) {
        for t in tables(doc) {
            if !t.has_th || t.uses_headers_attr {
                continue;
            }
            let is_th = |c: usize| doc.els[c].name == "th";
            // Headers along the top: any th in the first row beyond the first cell.
            let top = t
                .rows
                .first()
                .is_some_and(|r| r.iter().skip(1).any(|&c| is_th(c)));
            // Headers down the side: a th starting a later row.
            let side = t
                .rows
                .iter()
                .skip(1)
                .any(|r| r.first().is_some_and(|&c| is_th(c)));
            // More than one row of column headers.
            let header_rows = t
                .rows
                .iter()
                .take_while(|r| !r.is_empty() && r.iter().all(|&c| is_th(c)))
                .count();
            if !((top && side) || header_rows > 1) {
                continue;
            }
            let first_unscoped = t.rows.iter().flatten().copied().find(|&c| {
                is_th(c) && doc.els[c].attr("scope").is_none_or(|s| s.trim().is_empty())
            });
            if let Some(th) = first_unscoped {
                out.at(th, &[]);
            }
        }
    }
}

pub(crate) struct Layout;
impl Rule for Layout {
    fn id(&self) -> &'static str {
        "table-layout"
    }
    fn check(&self, doc: &Doc, _: &Context, out: &mut Sink) {
        for t in tables(doc) {
            if t.is_layout(doc) {
                out.at(t.idx, &[]);
            }
        }
    }
}
