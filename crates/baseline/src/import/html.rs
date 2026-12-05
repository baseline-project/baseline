//! Drupal's formatted text (CKEditor HTML) → Baseline's formatted-text subset.
//!
//! - Kept: paragraphs, headings (h1 → h2, h5/h6 → h4), lists, quotes, bold, italic, links and
//!   line breaks. Wrappers (`div`, `span`, `section`, …) are unwrapped; loose text is put in
//!   paragraphs.
//! - Images (`<img>`, `<drupal-media>`, a `<figure>` with a caption) leave the text: each becomes
//!   a [`Piece::Image`] after the block it sat in, so the caller can make an Image section.
//! - Links go through the caller's rewriter (`/node/12` → the page's new address).
//! - Tables become one paragraph per row; scripts, forms and embedded frames are dropped. Each
//!   such change is noted in plain words for the import report.
//!
//! The result always passes [`crate::content::html::check`]; if somehow it does not, the text is
//! kept as plain paragraphs and that is noted too.

use crate::content::html;
use scraper::{ElementRef, Html, Node};
use std::collections::BTreeSet;

/// An image found in the text.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct InlineImage {
    /// `src`, as written (may be relative to the Drupal site).
    pub src: String,
    /// A `<drupal-media data-entity-uuid>` embed: the media entity.
    pub media_uuid: String,
    /// `<img data-entity-type="file" data-entity-uuid>`: the file entity.
    pub file_uuid: String,
    pub alt: String,
    pub caption: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Piece {
    Html(String),
    Image(InlineImage),
}

/// The text cut at its images, and what changed on the way.
#[derive(Debug, Default)]
pub struct Clean {
    pub pieces: Vec<Piece>,
    pub notes: BTreeSet<String>,
}

impl Clean {
    /// All the text as one fragment (images left out).
    pub fn text(&self) -> String {
        self.pieces
            .iter()
            .filter_map(|p| match p {
                Piece::Html(h) => Some(h.as_str()),
                _ => None,
            })
            .collect()
    }
    pub fn images(&self) -> impl Iterator<Item = &InlineImage> {
        self.pieces.iter().filter_map(|p| match p {
            Piece::Image(i) => Some(i),
            _ => None,
        })
    }
}

/// What to do with a link's address: `Some(new href)`, or `None` to keep only its words.
pub type Rewrite<'a> = &'a dyn Fn(&str) -> Option<String>;

enum Block {
    P(Vec<Inl>),
    H(u8, Vec<Inl>),
    List(bool, Vec<Vec<Block>>),
    Quote(Vec<Block>),
}

enum Inl {
    Text(String),
    Strong(Vec<Inl>),
    Em(Vec<Inl>),
    A(String, Vec<Inl>),
    Br,
}

const DROP: &[&str] = &[
    "script", "style", "template", "head", "title", "meta", "link", "noscript", "svg", "math",
    "canvas", "input", "button", "select", "textarea", "option", "colgroup", "col",
];
const EMBED: &[&str] = &[
    "iframe",
    "object",
    "embed",
    "video",
    "audio",
    "drupal-entity",
];

struct Walker<'a> {
    rewrite: Rewrite<'a>,
    notes: BTreeSet<String>,
    /// Images met inside the current top-level block; they go after it.
    pending: Vec<InlineImage>,
}

/// Every image and link address in the HTML, for fetching files before [`clean`].
pub fn scan(input: &str) -> (Vec<InlineImage>, Vec<String>) {
    let frag = Html::parse_fragment(input);
    let mut images = Vec::new();
    let mut links = Vec::new();
    for n in frag.root_element().descendants() {
        let Some(e) = n.value().as_element() else {
            continue;
        };
        match e.name() {
            "img" => images.push(img(e, "")),
            "drupal-media" => images.push(drupal_media(e)),
            "a" => {
                if let Some(h) = e.attr("href") {
                    links.push(h.trim().to_string());
                }
            }
            _ => {}
        }
    }
    (images, links)
}

fn img(e: &scraper::node::Element, caption: &str) -> InlineImage {
    InlineImage {
        src: e.attr("src").unwrap_or_default().trim().to_string(),
        media_uuid: e
            .attr("data-entity-uuid")
            .filter(|_| e.attr("data-entity-type") == Some("media"))
            .unwrap_or_default()
            .to_string(),
        file_uuid: e
            .attr("data-entity-uuid")
            .filter(|_| e.attr("data-entity-type") == Some("file"))
            .unwrap_or_default()
            .to_string(),
        alt: collapse(e.attr("alt").unwrap_or_default()),
        caption: collapse(e.attr("data-caption").unwrap_or(caption)),
    }
}

fn drupal_media(e: &scraper::node::Element) -> InlineImage {
    InlineImage {
        src: String::new(),
        media_uuid: e.attr("data-entity-uuid").unwrap_or_default().to_string(),
        file_uuid: String::new(),
        alt: collapse(e.attr("alt").unwrap_or_default()),
        caption: collapse(e.attr("data-caption").unwrap_or_default()),
    }
}

/// Cleans one formatted-text value.
pub fn clean(input: &str, rewrite: Rewrite) -> Clean {
    let frag = Html::parse_fragment(input);
    let mut w = Walker {
        rewrite,
        notes: BTreeSet::new(),
        pending: Vec::new(),
    };
    let mut out = Clean::default();
    let mut current: Vec<Block> = Vec::new();
    let mut inline: Vec<Inl> = Vec::new();
    let root = frag.root_element();
    // Top level: like `blocks`, but images split the text.
    for child in root.children() {
        let mut here = Vec::new();
        w.block_child(child, &mut here, &mut inline, true);
        current.extend(here);
        if !w.pending.is_empty() {
            flush_p(&mut inline, &mut current);
            emit(&mut out, &mut current, &mut w);
        }
    }
    flush_p(&mut inline, &mut current);
    emit(&mut out, &mut current, &mut w);
    out.notes = w.notes;
    // Belt and braces: never store anything the checker refuses.
    for p in out.pieces.iter_mut() {
        if let Piece::Html(h) = p
            && let Err(e) = html::check(h)
        {
            let text = Html::parse_fragment(h)
                .root_element()
                .text()
                .collect::<String>();
            *h = plain_paragraphs(&text);
            out.notes.insert(format!(
                "Some formatting was lost and the words kept as plain paragraphs ({e})."
            ));
        }
    }
    out.pieces
        .retain(|p| !matches!(p, Piece::Html(h) if h.is_empty()));
    out
}

fn emit(out: &mut Clean, current: &mut Vec<Block>, w: &mut Walker) {
    let mut s = String::new();
    for b in current.drain(..) {
        ser_block(&b, &mut s);
    }
    if !s.is_empty() {
        match out.pieces.last_mut() {
            Some(Piece::Html(h)) => h.push_str(&s),
            _ => out.pieces.push(Piece::Html(s)),
        }
    }
    for i in w.pending.drain(..) {
        out.pieces.push(Piece::Image(i));
    }
}

fn flush_p(inline: &mut Vec<Inl>, blocks: &mut Vec<Block>) {
    if visible(inline) {
        blocks.push(Block::P(std::mem::take(inline)));
    }
    inline.clear();
}

fn visible(inl: &[Inl]) -> bool {
    inl.iter().any(|i| match i {
        Inl::Text(t) => !t.trim().is_empty(),
        Inl::Strong(c) | Inl::Em(c) | Inl::A(_, c) => visible(c),
        Inl::Br => false,
    })
}

fn collapse(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Text with runs of white space made one space; control characters dropped.
fn text_run(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut space = false;
    for c in s.chars() {
        if c.is_whitespace() && c != '\u{a0}' {
            if !space {
                out.push(' ');
            }
            space = true;
        } else if !c.is_control() {
            out.push(c);
            space = false;
        }
    }
    out
}

fn is_block(name: &str) -> bool {
    matches!(
        name,
        "p" | "div"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "ul"
            | "ol"
            | "li"
            | "blockquote"
            | "section"
            | "article"
            | "header"
            | "footer"
            | "main"
            | "aside"
            | "nav"
            | "figure"
            | "figcaption"
            | "table"
            | "thead"
            | "tbody"
            | "tfoot"
            | "tr"
            | "td"
            | "th"
            | "caption"
            | "pre"
            | "hr"
            | "address"
            | "dl"
            | "dt"
            | "dd"
            | "details"
            | "summary"
            | "form"
            | "fieldset"
            | "center"
    )
}

fn has_block(el: ElementRef) -> bool {
    el.descendants().skip(1).any(|n| {
        n.value()
            .as_element()
            .is_some_and(|e| is_block(e.name()) && !DROP.contains(&e.name()))
    })
}

#[derive(Clone, Copy, PartialEq)]
enum Ctx {
    Top,
    Quote,
    Li,
}

impl Walker<'_> {
    /// One child node in block context.
    fn block_child(
        &mut self,
        child: ego_tree::NodeRef<Node>,
        out: &mut Vec<Block>,
        inline: &mut Vec<Inl>,
        top: bool,
    ) {
        let ctx = if top { Ctx::Top } else { Ctx::Li };
        match child.value() {
            Node::Text(t) => inline.push(Inl::Text(text_run(t))),
            Node::Element(e) => {
                let name = e.name();
                let Some(el) = ElementRef::wrap(child) else {
                    return;
                };
                if DROP.contains(&name) {
                    if name == "script" || name == "form" {
                        self.notes
                            .insert("A script or form in the text was left out.".into());
                    }
                    return;
                }
                if EMBED.contains(&name) {
                    let from = e
                        .attr("src")
                        .and_then(|s| url::Url::parse(s).ok())
                        .and_then(|u| u.host_str().map(str::to_string));
                    self.notes.insert(match from {
                        Some(h) => format!(
                            "An embedded frame from {h} was left out; add it back as a link."
                        ),
                        None => {
                            "An embedded video or frame was left out; add it back as a link.".into()
                        }
                    });
                    return;
                }
                match name {
                    "img" => self.pending.push(img(e, "")),
                    "drupal-media" => self.pending.push(drupal_media(e)),
                    "figure"
                        if el.descendants().any(|d| {
                            d.value()
                                .as_element()
                                .is_some_and(|x| matches!(x.name(), "img" | "drupal-media"))
                        }) =>
                    {
                        let caption = el
                            .descendants()
                            .find(|d| {
                                d.value()
                                    .as_element()
                                    .is_some_and(|x| x.name() == "figcaption")
                            })
                            .and_then(ElementRef::wrap)
                            .map(|c| collapse(&c.text().collect::<String>()))
                            .unwrap_or_default();
                        for d in el.descendants() {
                            if let Some(x) = d.value().as_element() {
                                match x.name() {
                                    "img" => {
                                        let mut i = img(x, &caption);
                                        if i.caption.is_empty() {
                                            i.caption = caption.clone();
                                        }
                                        self.pending.push(i);
                                    }
                                    "drupal-media" => {
                                        let mut i = drupal_media(x);
                                        if i.caption.is_empty() {
                                            i.caption = caption.clone();
                                        }
                                        self.pending.push(i);
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                    _ if is_block(name) => {
                        flush_p(inline, out);
                        self.block(el, name, ctx, out);
                    }
                    _ if has_block(el) => {
                        flush_p(inline, out);
                        self.blocks(el, ctx, out);
                    }
                    _ => self.inline_el(el, inline, false),
                }
            }
            _ => {}
        }
    }

    fn blocks(&mut self, el: ElementRef, ctx: Ctx, out: &mut Vec<Block>) {
        let mut inline = Vec::new();
        for child in el.children() {
            let mut here = Vec::new();
            self.block_child(child, &mut here, &mut inline, ctx != Ctx::Li);
            // Inside a quote: no quotes. Inside a list item: no quotes either.
            for b in here {
                match (ctx, b) {
                    (Ctx::Top, b) => out.push(b),
                    (_, Block::Quote(inner)) => out.extend(inner),
                    (_, b) => out.push(b),
                }
            }
        }
        flush_p(&mut inline, out);
    }

    fn block(&mut self, el: ElementRef, name: &str, ctx: Ctx, out: &mut Vec<Block>) {
        match name {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" if !has_block(el) => {
                let level = match name {
                    "h1" | "h2" => 2,
                    "h3" => 3,
                    _ => 4,
                };
                let mut inner = Vec::new();
                self.inlines(el, &mut inner, false);
                if visible(&inner) {
                    out.push(Block::H(level, inner));
                }
            }
            "ul" | "ol" => {
                let items = self.list(el);
                if !items.is_empty() {
                    out.push(Block::List(name == "ol", items));
                }
            }
            "li" => {
                let mut b = Vec::new();
                self.blocks(el, Ctx::Li, &mut b);
                if !b.is_empty() {
                    out.push(Block::List(false, vec![b]));
                }
            }
            "blockquote" => {
                let mut inner = Vec::new();
                self.blocks(el, Ctx::Quote, &mut inner);
                // Quotes hold paragraphs, headings and lists only.
                let inner: Vec<Block> = inner
                    .into_iter()
                    .filter(|b| !matches!(b, Block::Quote(_)))
                    .collect();
                if !inner.is_empty() {
                    if ctx == Ctx::Top {
                        out.push(Block::Quote(inner));
                    } else {
                        out.extend(inner);
                    }
                }
            }
            "table" => {
                self.notes.insert(
                    "A table was turned into paragraphs, one per row: Baseline has no tables yet."
                        .into(),
                );
                for row in el
                    .descendants()
                    .filter(|d| d.value().as_element().is_some_and(|x| x.name() == "tr"))
                {
                    let Some(row) = ElementRef::wrap(row) else {
                        continue;
                    };
                    let mut cells: Vec<Inl> = Vec::new();
                    for cell in row.children().filter_map(ElementRef::wrap) {
                        if !matches!(cell.value().name(), "td" | "th") {
                            continue;
                        }
                        let mut c = Vec::new();
                        self.inlines(cell, &mut c, false);
                        if visible(&c) {
                            if !cells.is_empty() {
                                cells.push(Inl::Text(" · ".into()));
                            }
                            if cell.value().name() == "th" {
                                cells.push(Inl::Strong(c));
                            } else {
                                cells.extend(c);
                            }
                        }
                    }
                    if visible(&cells) {
                        out.push(Block::P(cells));
                    }
                }
                if let Some(cap) = el
                    .children()
                    .filter_map(ElementRef::wrap)
                    .find(|c| c.value().name() == "caption")
                {
                    let mut c = Vec::new();
                    self.inlines(cap, &mut c, false);
                    if visible(&c) {
                        out.insert(out.len().saturating_sub(0), Block::P(vec![Inl::Em(c)]));
                    }
                }
            }
            "pre" => {
                let text: String = el.text().collect();
                let mut inl = Vec::new();
                for (i, line) in text.lines().enumerate() {
                    if i > 0 {
                        inl.push(Inl::Br);
                    }
                    inl.push(Inl::Text(
                        line.chars().filter(|c| !c.is_control()).collect(),
                    ));
                }
                if visible(&inl) {
                    out.push(Block::P(inl));
                }
            }
            "dt" => {
                let mut inner = Vec::new();
                self.inlines(el, &mut inner, false);
                if visible(&inner) {
                    out.push(Block::P(vec![Inl::Strong(inner)]));
                }
            }
            "hr" => {}
            _ if has_block(el) => self.blocks(el, ctx, out),
            _ => {
                let mut inner = Vec::new();
                self.inlines(el, &mut inner, false);
                if visible(&inner) {
                    out.push(Block::P(inner));
                }
            }
        }
    }

    fn list(&mut self, el: ElementRef) -> Vec<Vec<Block>> {
        let mut items = Vec::new();
        let mut loose: Vec<Inl> = Vec::new();
        for child in el.children() {
            match child.value() {
                Node::Element(e) if e.name() == "li" => {
                    if visible(&loose) {
                        items.push(vec![Block::P(std::mem::take(&mut loose))]);
                    }
                    loose.clear();
                    if let Some(c) = ElementRef::wrap(child) {
                        let mut b = Vec::new();
                        self.blocks(c, Ctx::Li, &mut b);
                        if !b.is_empty() {
                            items.push(b);
                        }
                    }
                }
                Node::Element(e) if !DROP.contains(&e.name()) => {
                    let Some(c) = ElementRef::wrap(child) else {
                        continue;
                    };
                    if matches!(e.name(), "ul" | "ol") {
                        let nested = self.list(c);
                        if !nested.is_empty() {
                            items.push(vec![Block::List(e.name() == "ol", nested)]);
                        }
                    } else if e.name() == "img" {
                        self.pending.push(img(e, ""));
                    } else {
                        self.inline_el(c, &mut loose, false);
                    }
                }
                Node::Text(t) => loose.push(Inl::Text(text_run(t))),
                _ => {}
            }
        }
        if visible(&loose) {
            items.push(vec![Block::P(loose)]);
        }
        items
    }

    fn inlines(&mut self, el: ElementRef, out: &mut Vec<Inl>, in_a: bool) {
        for child in el.children() {
            match child.value() {
                Node::Text(t) => out.push(Inl::Text(text_run(t))),
                Node::Element(_) => {
                    if let Some(c) = ElementRef::wrap(child) {
                        self.inline_el(c, out, in_a);
                    }
                }
                _ => {}
            }
        }
    }

    fn inline_el(&mut self, el: ElementRef, out: &mut Vec<Inl>, in_a: bool) {
        let name = el.value().name();
        if DROP.contains(&name) {
            return;
        }
        if EMBED.contains(&name) {
            self.notes
                .insert("An embedded video or frame was left out; add it back as a link.".into());
            return;
        }
        match name {
            "img" => self.pending.push(img(el.value(), "")),
            "drupal-media" => self.pending.push(drupal_media(el.value())),
            "br" => out.push(Inl::Br),
            "strong" | "b" => {
                let mut c = Vec::new();
                self.inlines(el, &mut c, in_a);
                out.push(Inl::Strong(c));
            }
            "em" | "i" | "cite" => {
                let mut c = Vec::new();
                self.inlines(el, &mut c, in_a);
                out.push(Inl::Em(c));
            }
            "a" if !in_a => {
                let mut c = Vec::new();
                self.inlines(el, &mut c, true);
                let href = el.value().attr("href").unwrap_or_default().trim();
                match (!href.is_empty()).then(|| (self.rewrite)(href)).flatten() {
                    Some(h) if html::safe_href(&h) && h.len() <= 2048 => out.push(Inl::A(h, c)),
                    _ => out.extend(c),
                }
            }
            // A block inside inline content: keep the words, broken by a line.
            _ if is_block(name) => {
                if !out.is_empty() {
                    out.push(Inl::Br);
                }
                self.inlines(el, out, in_a);
            }
            _ => self.inlines(el, out, in_a),
        }
    }
}

// ---- Writing the subset ------------------------------------------------------------------

fn ser_block(b: &Block, out: &mut String) {
    match b {
        Block::P(i) => ser_wrapped("p", i, out),
        Block::H(l, i) => ser_wrapped(&format!("h{l}"), i, out),
        Block::List(ordered, items) => {
            let tag = if *ordered { "ol" } else { "ul" };
            let mut inner = String::new();
            for it in items {
                let mut li = String::new();
                match it.as_slice() {
                    [Block::P(i)] => ser_inlines_trimmed(i, &mut li),
                    blocks => {
                        for b in blocks {
                            match b {
                                // Lists in an item are fine; a quote is not (flattened earlier).
                                Block::Quote(q) => q.iter().for_each(|b| ser_block(b, &mut li)),
                                b => ser_block(b, &mut li),
                            }
                        }
                    }
                }
                if !li.is_empty() {
                    inner.push_str("<li>");
                    inner.push_str(&li);
                    inner.push_str("</li>");
                }
            }
            if !inner.is_empty() {
                out.push_str(&format!("<{tag}>{inner}</{tag}>"));
            }
        }
        Block::Quote(blocks) => {
            let mut inner = String::new();
            for b in blocks {
                ser_block(b, &mut inner);
            }
            if !inner.is_empty() {
                out.push_str(&format!("<blockquote>{inner}</blockquote>"));
            }
        }
    }
}

fn ser_wrapped(tag: &str, i: &[Inl], out: &mut String) {
    let mut inner = String::new();
    ser_inlines_trimmed(i, &mut inner);
    if !inner.is_empty() {
        out.push_str(&format!("<{tag}>{inner}</{tag}>"));
    }
}

fn ser_inlines_trimmed(i: &[Inl], out: &mut String) {
    if !visible(i) {
        return;
    }
    let mut s = String::new();
    ser_inlines(i, &mut s);
    // Text that sat either side of a removed image or tag can leave two spaces.
    while s.contains("  ") {
        s = s.replace("  ", " ");
    }
    // Spaces and breaks at either end mean nothing.
    let mut t = s.trim();
    loop {
        let next = t
            .strip_prefix("<br>")
            .or_else(|| t.strip_suffix("<br>"))
            .map(str::trim);
        match next {
            Some(n) => t = n,
            None => break,
        }
    }
    out.push_str(t);
}

fn ser_inlines(i: &[Inl], out: &mut String) {
    for x in i {
        match x {
            Inl::Text(t) => out.push_str(&html::escape(t)),
            Inl::Br => out.push_str("<br>"),
            Inl::Strong(c) if visible(c) => {
                out.push_str("<strong>");
                ser_inlines(c, out);
                out.push_str("</strong>");
            }
            Inl::Em(c) if visible(c) => {
                out.push_str("<em>");
                ser_inlines(c, out);
                out.push_str("</em>");
            }
            Inl::A(h, c) if visible(c) => {
                out.push_str("<a href=\"");
                out.push_str(&html::escape(h));
                out.push_str("\">");
                ser_inlines(c, out);
                out.push_str("</a>");
            }
            _ => {}
        }
    }
}

/// Plain words as paragraphs (a blank line between them).
pub fn plain_paragraphs(s: &str) -> String {
    s.split("\n\n")
        .map(collapse)
        .filter(|p| !p.is_empty())
        .map(|p| format!("<p>{}</p>", html::escape(&p)))
        .collect()
}

/// One line of plain text: no control characters, single spaces.
pub fn plain_text(s: &str, multiline: bool) -> String {
    if multiline {
        s.lines()
            .map(|l| {
                l.chars()
                    .filter(|c| !c.is_control() || *c == '\t')
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .to_string()
    } else {
        collapse(&s.chars().filter(|c| !c.is_control()).collect::<String>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keep(h: &str) -> Option<String> {
        if h.starts_with("javascript:") {
            None
        } else if let Some(n) = h.strip_prefix("/node/") {
            Some(format!("/page-{n}"))
        } else {
            Some(h.to_string())
        }
    }

    #[test]
    fn keeps_the_subset_and_rewrites_links() {
        let c = clean(
            "<h1>Title</h1><div class=\"x\"><p style=\"color:red\">Hello <b>bold</b> <a href=\"/node/4\">there</a> \
             <a href=\"javascript:alert(1)\">bad</a></p></div><h5>Small</h5>loose <i>text</i>",
            &keep,
        );
        assert_eq!(
            c.text(),
            "<h2>Title</h2><p>Hello <strong>bold</strong> <a href=\"/page-4\">there</a> bad</p><h4>Small</h4><p>loose <em>text</em></p>"
        );
        assert!(c.notes.is_empty());
    }

    #[test]
    fn images_split_the_text() {
        let c = clean(
            "<p>Before</p><p>In <img src=\"/sites/default/files/a.png\" alt=\"A harbour\"> line</p>\
             <figure><img src=\"b.jpg\" alt=\"\"><figcaption>The dock</figcaption></figure>\
             <drupal-media data-entity-type=\"media\" data-entity-uuid=\"m-1\" data-caption=\"Ferry\"></drupal-media><p>After</p>",
            &keep,
        );
        assert_eq!(c.pieces.len(), 5, "{:?}", c.pieces);
        assert_eq!(
            c.pieces[0],
            Piece::Html("<p>Before</p><p>In line</p>".into())
        );
        match &c.pieces[1] {
            Piece::Image(i) => {
                assert_eq!(i.src, "/sites/default/files/a.png");
                assert_eq!(i.alt, "A harbour");
            }
            p => panic!("{p:?}"),
        }
        match &c.pieces[2] {
            Piece::Image(i) => assert_eq!(i.caption, "The dock"),
            p => panic!("{p:?}"),
        }
        match &c.pieces[3] {
            Piece::Image(i) => {
                assert_eq!(i.media_uuid, "m-1");
                assert_eq!(i.caption, "Ferry");
            }
            p => panic!("{p:?}"),
        }
        assert_eq!(c.pieces[4], Piece::Html("<p>After</p>".into()));
    }

    #[test]
    fn tables_embeds_and_scripts_are_noted() {
        let c = clean(
            "<table><tr><th>Fee</th><td>$85</td></tr></table><script>x()</script>\
             <iframe src=\"https://www.youtube.com/embed/x\"></iframe><blockquote><blockquote>Deep</blockquote></blockquote>\
             <ul>stray<li>One<ul><li>Two</li></ul></li></ul>",
            &keep,
        );
        assert_eq!(
            c.text(),
            "<p><strong>Fee</strong> · $85</p><blockquote><p>Deep</p></blockquote><ul><li>stray</li><li><p>One</p><ul><li>Two</li></ul></li></ul>"
        );
        assert_eq!(c.notes.len(), 3, "{:?}", c.notes);
        assert!(crate::content::html::check(&c.text()).is_ok());
    }

    #[test]
    fn odd_input_always_checks() {
        for s in [
            "<p><p>x</p></p>",
            "<a href=\"/a\"><a href=\"/b\">x</a></a>",
            "<strong><p>block in inline</p></strong>",
            "<li>orphan</li>",
            "text & more < less",
            "<p>&nbsp;</p><p>\u{1}ctl</p>",
            "<ol><li><blockquote><p>q</p></blockquote></li></ol>",
            "<span><h3>Head</h3></span>",
            "<dl><dt>Term</dt><dd>Def</dd></dl>",
            "<pre>line 1\nline 2</pre>",
        ] {
            let c = clean(s, &keep);
            assert!(
                crate::content::html::check(&c.text()).is_ok(),
                "{s} → {}",
                c.text()
            );
        }
    }
}
