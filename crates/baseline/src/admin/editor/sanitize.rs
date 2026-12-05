//! Turns whatever a browser's `contenteditable` produced into formatted text: the strict
//! subset in `content::html` (`p h2 h3 h4 ul ol li blockquote strong em a br`).
//!
//! The editor already serialises to the subset; this is the server's own pass, so nothing a
//! client sends can get past it. Unknown wrappers (`span`, `font`, `div` around blocks) are
//! unwrapped, `b`/`i` become `strong`/`em`, `h1` becomes `h2` and `h5`/`h6` become `h4`, loose
//! text is wrapped in paragraphs, links keep only a safe `href`, and scripts, styles and
//! comments go. Tracked changes the editor draws (`del`/`ins` with `data-bl-track`) are not
//! content: removed words stay (they are still the text), suggested words go.

use crate::content::html;
use scraper::{ElementRef, Html, Node};

/// Elements whose content is dropped with them.
const DROP: &[&str] = &[
    "script", "style", "template", "head", "title", "meta", "link", "noscript", "iframe", "object",
    "embed", "svg", "math", "img", "video", "audio", "canvas", "input", "button", "select",
    "textarea", "ins", "bl-ui",
];

const BLOCK: &[&str] = &[
    "p",
    "div",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "ul",
    "ol",
    "li",
    "blockquote",
    "section",
    "article",
    "header",
    "footer",
    "main",
    "aside",
    "nav",
    "figure",
    "figcaption",
    "table",
    "thead",
    "tbody",
    "tfoot",
    "tr",
    "td",
    "th",
    "pre",
    "hr",
    "address",
    "dl",
    "dt",
    "dd",
    "details",
    "summary",
    "form",
    "fieldset",
];

#[derive(Clone, Copy, PartialEq)]
enum Ctx {
    Top,
    Quote,
    Li,
}

/// Formatted text from browser HTML. Always passes [`html::check`].
pub fn formatted(input: &str) -> String {
    let frag = Html::parse_fragment(input);
    let mut out = String::with_capacity(input.len());
    blocks(frag.root_element(), Ctx::Top, &mut out);
    match html::check(&out) {
        Ok(_) => out,
        // Should not happen; if it does, keep the words.
        Err(e) => {
            tracing::warn!(error = %e, "editor: sanitised text did not check; keeping plain text");
            plain_paragraphs(&frag.root_element().text().collect::<String>())
        }
    }
}

/// Plain text from browser HTML (for one-line text fields): the visible words, one line.
pub fn plain(input: &str) -> String {
    if !input.contains('<') && !input.contains('&') {
        return collapse(input);
    }
    let frag = Html::parse_fragment(input);
    let mut s = String::new();
    plain_walk(frag.root_element(), &mut s);
    collapse(&s)
}

fn plain_walk(el: ElementRef, s: &mut String) {
    for child in el.children() {
        match child.value() {
            Node::Text(t) => s.push_str(t),
            Node::Element(e) => {
                if DROP.contains(&e.name()) {
                    continue;
                }
                if e.name() == "br" {
                    s.push(' ');
                }
                if let Some(c) = ElementRef::wrap(child) {
                    plain_walk(c, s);
                }
            }
            _ => {}
        }
    }
}

fn collapse(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn plain_paragraphs(s: &str) -> String {
    s.split("\n\n")
        .map(collapse)
        .filter(|p| !p.is_empty())
        .map(|p| format!("<p>{}</p>", esc(&p)))
        .collect()
}

fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            _ => o.push(c),
        }
    }
    o
}

fn is_block(name: &str) -> bool {
    BLOCK.contains(&name)
}

fn contains_block(el: ElementRef) -> bool {
    el.descendants().skip(1).any(|n| {
        n.value()
            .as_element()
            .is_some_and(|e| is_block(e.name()) && !DROP.contains(&e.name()))
    })
}

/// Whether an inline run has something visible (not just spaces and line breaks).
fn visible(inline: &str) -> bool {
    let mut in_tag = false;
    for c in inline.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            c if !in_tag && !c.is_whitespace() => return true,
            _ => {}
        }
    }
    false
}

/// Trims spaces and `<br>`s from both ends of an inline run.
fn trim_run(s: &str) -> &str {
    let mut s = s.trim();
    loop {
        let t = s
            .strip_prefix("<br>")
            .or_else(|| s.strip_suffix("<br>"))
            .map(str::trim);
        match t {
            Some(t) => s = t,
            None => return s,
        }
    }
}

fn flush(inline: &mut String, ctx: Ctx, out: &mut String) {
    if visible(inline) {
        let run = trim_run(inline);
        if ctx == Ctx::Li {
            out.push_str(run);
        } else {
            out.push_str("<p>");
            out.push_str(run);
            out.push_str("</p>");
        }
    }
    inline.clear();
}

/// The children of `el` as block content for `ctx`.
fn blocks(el: ElementRef, ctx: Ctx, out: &mut String) {
    let mut inline = String::new();
    for child in el.children() {
        match child.value() {
            Node::Text(t) => inline.push_str(&esc(t)),
            Node::Element(e) => {
                let name = e.name();
                if DROP.contains(&name) {
                    continue;
                }
                let Some(c) = ElementRef::wrap(child) else {
                    continue;
                };
                if is_block(name) {
                    flush(&mut inline, ctx, out);
                    block(c, name, ctx, out);
                } else if contains_block(c) {
                    // An inline wrapper around blocks (`<span><p>…</p></span>`): unwrap it.
                    flush(&mut inline, ctx, out);
                    blocks(c, ctx, out);
                } else {
                    inline_el(c, &mut inline, false);
                }
            }
            _ => {}
        }
    }
    flush(&mut inline, ctx, out);
}

fn block(el: ElementRef, name: &str, ctx: Ctx, out: &mut String) {
    match name {
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" if !contains_block(el) => {
            let tag = match name {
                "h1" | "h2" => "h2",
                "h3" => "h3",
                _ => "h4",
            };
            let mut inner = String::new();
            inlines(el, &mut inner, false);
            if visible(&inner) {
                out.push_str(&format!("<{tag}>{}</{tag}>", trim_run(&inner)));
            }
        }
        "ul" | "ol" => list(el, name, out),
        "li" => {
            // A list item outside a list.
            let mut items = String::new();
            item(el, &mut items);
            if !items.is_empty() {
                out.push_str("<ul>");
                out.push_str(&items);
                out.push_str("</ul>");
            }
        }
        "blockquote" if ctx == Ctx::Top => {
            let mut inner = String::new();
            blocks(el, Ctx::Quote, &mut inner);
            if !inner.is_empty() {
                out.push_str("<blockquote>");
                out.push_str(&inner);
                out.push_str("</blockquote>");
            }
        }
        "hr" => {}
        _ if contains_block(el) => blocks(el, ctx, out),
        _ => {
            // A paragraph (or a div, cell or caption holding only inline content).
            let mut inner = String::new();
            inlines(el, &mut inner, false);
            if visible(&inner) {
                let run = trim_run(&inner);
                if ctx == Ctx::Li && out.is_empty() {
                    out.push_str(run);
                } else {
                    out.push_str("<p>");
                    out.push_str(run);
                    out.push_str("</p>");
                }
            }
        }
    }
}

fn list(el: ElementRef, tag: &str, out: &mut String) {
    let mut items = String::new();
    let mut loose = String::new();
    for child in el.children() {
        match child.value() {
            Node::Element(e) if e.name() == "li" => {
                if let Some(c) = ElementRef::wrap(child) {
                    if visible(&loose) {
                        items.push_str(&format!("<li>{}</li>", trim_run(&loose)));
                    }
                    loose.clear();
                    item(c, &mut items);
                }
            }
            Node::Element(e) if !DROP.contains(&e.name()) => {
                if let Some(c) = ElementRef::wrap(child) {
                    if e.name() == "ul" || e.name() == "ol" {
                        // A list directly in a list: nest it in an item.
                        let mut nested = String::new();
                        list(c, e.name(), &mut nested);
                        items.push_str(&format!("<li>{nested}</li>"));
                    } else {
                        inline_el(c, &mut loose, false);
                    }
                }
            }
            Node::Text(t) => loose.push_str(&esc(t)),
            _ => {}
        }
    }
    if visible(&loose) {
        items.push_str(&format!("<li>{}</li>", trim_run(&loose)));
    }
    if !items.is_empty() {
        out.push_str(&format!("<{tag}>{items}</{tag}>"));
    }
}

fn item(el: ElementRef, items: &mut String) {
    let mut inner = String::new();
    blocks(el, Ctx::Li, &mut inner);
    if visible(&inner) {
        items.push_str(&format!("<li>{inner}</li>"));
    }
}

fn inlines(el: ElementRef, out: &mut String, in_a: bool) {
    for child in el.children() {
        match child.value() {
            Node::Text(t) => out.push_str(&esc(t)),
            Node::Element(e) if !DROP.contains(&e.name()) => {
                if let Some(c) = ElementRef::wrap(child) {
                    inline_el(c, out, in_a);
                }
            }
            _ => {}
        }
    }
}

fn inline_el(el: ElementRef, out: &mut String, in_a: bool) {
    let name = el.value().name();
    if DROP.contains(&name) {
        return;
    }
    let wrap = |tag: &str, out: &mut String, in_a: bool| {
        let mut inner = String::new();
        inlines(el, &mut inner, in_a);
        if visible(&inner) {
            out.push_str(&format!("<{tag}>{inner}</{tag}>"));
        } else {
            out.push_str(&inner);
        }
    };
    match name {
        "br" => out.push_str("<br>"),
        "strong" | "b" => wrap("strong", out, in_a),
        "em" | "i" => wrap("em", out, in_a),
        "a" => {
            let href = el.value().attr("href").unwrap_or("").trim();
            if in_a || !html::safe_href(href) {
                inlines(el, out, in_a);
                return;
            }
            let mut inner = String::new();
            inlines(el, &mut inner, true);
            if visible(&inner) {
                let href = href
                    .replace('&', "&amp;")
                    .replace('"', "&quot;")
                    .replace('<', "&lt;");
                out.push_str(&format!("<a href=\"{href}\">{inner}</a>"));
            } else {
                out.push_str(&inner);
            }
        }
        // span, font, u, code, mark, del (a tracked removal is still the text), and anything
        // else inline: keep the words, drop the element.
        _ => inlines(el, out, in_a),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_subset() {
        for s in [
            "<p>Hello <strong>there</strong> &amp; <em>welcome</em>.</p>",
            "<h2>Fees</h2><ul><li>One</li><li><a href=\"/permits\">Two</a></li></ul>",
            "<blockquote><p>Quoted<br>line</p></blockquote>",
            "<p><a href=\"https://a.b/?x=1&amp;y=2\">x</a></p>",
        ] {
            assert_eq!(formatted(s), s);
        }
    }

    #[test]
    fn cleans_browser_html() {
        assert_eq!(
            formatted("Loose <b>bold</b><div>Second <i>line</i></div><div><br></div>"),
            "<p>Loose <strong>bold</strong></p><p>Second <em>line</em></p>"
        );
        assert_eq!(
            formatted(
                "<p style=\"color:red\" class=\"x\" onclick=\"y\">A <span style=\"font-weight:700\">b</span></p>"
            ),
            "<p>A b</p>"
        );
        assert_eq!(
            formatted("<h1>Big</h1><h6>small</h6>"),
            "<h2>Big</h2><h4>small</h4>"
        );
        assert_eq!(
            formatted("<p><a href=\"javascript:alert(1)\">x</a><script>alert(1)</script></p>"),
            "<p>x</p>"
        );
        assert_eq!(
            formatted("<ul>loose<li>a</li></ul>"),
            "<ul><li>loose</li><li>a</li></ul>"
        );
        assert_eq!(formatted("<li>orphan</li>"), "<ul><li>orphan</li></ul>");
        assert_eq!(
            formatted(
                "<p>within <del data-bl-track=\"\">30 days</del> <ins data-bl-track=\"\">21 days</ins>.</p>"
            ),
            "<p>within 30 days .</p>"
        );
        assert_eq!(formatted("<!-- c --><p>x</p>"), "<p>x</p>");
        assert_eq!(formatted("<p>a < b & c</p>"), "<p>a &lt; b &amp; c</p>");
        assert_eq!(formatted(""), "");
        assert_eq!(formatted("<p><br></p>"), "");
        for s in [
            "<table><tr><td>cell</td></tr></table>",
            "<p><a href=\"/a\"><a href=\"/b\">x</a></a></p>",
            "<blockquote>q<blockquote>deep</blockquote></blockquote>",
            "<ol><li><p>para</p><ul><li>n</li></ul></li></ol>",
            "<strong><p>x</p></strong>",
        ] {
            assert!(
                html::check(&formatted(s)).is_ok(),
                "{s} -> {}",
                formatted(s)
            );
        }
    }

    #[test]
    fn plain_text() {
        assert_eq!(plain("  How <b>to</b>\n apply&amp;go "), "How to apply&go");
        assert_eq!(plain("one<br>two"), "one two");
    }
}
