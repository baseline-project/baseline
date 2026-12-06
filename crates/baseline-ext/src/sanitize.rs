//! What an extension draws is parsed and written out again through an allowlist, so a page
//! never carries an extension's scripts, styles or event handlers.
//!
//! - **Elements.** Text and structure only (see [`ELEMENTS`]). `script`, `style`, `iframe`,
//!   `object`, `embed`, `form` and the like are dropped with everything inside them; any other
//!   unknown element is dropped but its contents kept. No `h1`: that is the page title's.
//! - **Attributes.** A short list per element. No `on*`, no `style`. Links and images keep only
//!   `https:`, `http:`, `mailto:`, `tel:`, site-relative (`/…`) and in-page (`#…`) addresses;
//!   images only `https:` and site-relative ones.
//! - **Classes.** Only the theme's ([`THEME_CLASSES`]); others are removed. The host wraps the
//!   fragment in a `section-<extension>-<type>` element for styling hooks.
//! - **Ids.** Prefixed with the section's (`s-1a2b3c4d5e6f-`), and so are the references to them
//!   (`aria-labelledby`, `aria-describedby`, `for`, `headers`, `href="#…"`), so two sections on
//!   one page never clash.
use ego_tree::NodeRef;
use scraper::{Html, Node};

/// Elements kept.
pub const ELEMENTS: &[&str] = &[
    "a",
    "abbr",
    "address",
    "article",
    "aside",
    "b",
    "blockquote",
    "br",
    "caption",
    "cite",
    "code",
    "dd",
    "del",
    "details",
    "dfn",
    "div",
    "dl",
    "dt",
    "em",
    "figcaption",
    "figure",
    "footer",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hr",
    "i",
    "img",
    "ins",
    "kbd",
    "li",
    "mark",
    "nav",
    "ol",
    "p",
    "pre",
    "q",
    "s",
    "samp",
    "section",
    "small",
    "span",
    "strong",
    "sub",
    "summary",
    "sup",
    "table",
    "tbody",
    "td",
    "tfoot",
    "th",
    "thead",
    "time",
    "tr",
    "u",
    "ul",
    "var",
    "wbr",
];

/// Elements dropped with everything inside them.
const DROP: &[&str] = &[
    "script", "style", "iframe", "frame", "frameset", "object", "embed", "applet", "template",
    "noscript", "svg", "math", "form", "input", "button", "select", "textarea", "option", "link",
    "meta", "base", "title", "head", "audio", "video", "canvas", "dialog", "portal", "slot",
];

const VOID: &[&str] = &["br", "hr", "img", "wbr"];

/// The classes the default theme's section markup uses: an extension may use these and no others.
pub const THEME_CLASSES: &[&str] = &[
    "callout",
    "callout-notice",
    "callout-warning",
    "callout-good_news",
    "caption",
    "contact",
    "details",
    "image",
    "listing",
    "listing-items",
    "listing-title",
    "related-links",
    "steps",
    "summary",
    "text",
    "tone",
];

const GLOBAL_ATTRS: &[&str] = &[
    "id",
    "class",
    "lang",
    "dir",
    "title",
    "aria-label",
    "aria-labelledby",
    "aria-describedby",
    "aria-hidden",
    "aria-current",
    "role",
];

/// Roles an extension may set (landmarks and structure that sections use).
const ROLES: &[&str] = &[
    "list",
    "listitem",
    "note",
    "group",
    "region",
    "presentation",
    "none",
    "img",
];

fn element_attrs(name: &str) -> &'static [&'static str] {
    match name {
        "a" => &["href", "hreflang", "rel"],
        "img" => &["src", "alt", "width", "height", "loading", "decoding"],
        "ol" => &["start", "reversed", "type"],
        "li" => &["value"],
        "td" | "th" => &["colspan", "rowspan", "headers", "scope", "abbr"],
        "time" => &["datetime"],
        "blockquote" | "q" | "del" | "ins" => &["cite"],
        "abbr" | "dfn" => &[],
        "details" => &["open"],
        _ => &[],
    }
}

/// Sanitises `html` for the section whose ids start with `id_prefix` (e.g. `s-1a2b3c4d5e6f`).
pub fn sanitize(html: &str, id_prefix: &str) -> String {
    let doc = Html::parse_fragment(html);
    let mut out = String::with_capacity(html.len());
    let root = doc.root_element(); // <html> wrapping the fragment
    for child in root.children() {
        walk(child, id_prefix, &mut out);
    }
    out
}

fn walk(node: NodeRef<'_, Node>, prefix: &str, out: &mut String) {
    match node.value() {
        Node::Text(t) => escape_text(t, out),
        Node::Element(el) => {
            let name = el.name();
            if DROP.contains(&name) {
                return;
            }
            if !ELEMENTS.contains(&name) {
                for c in node.children() {
                    walk(c, prefix, out);
                }
                return;
            }
            out.push('<');
            out.push_str(name);
            let own = element_attrs(name);
            let mut attrs: Vec<(&str, &str)> = el.attrs().collect();
            attrs.sort_by(|a, b| a.0.cmp(b.0));
            for (k, v) in attrs {
                if let Some(v) = attr(name, k, v, own, prefix) {
                    out.push(' ');
                    out.push_str(k);
                    out.push_str("=\"");
                    escape_attr(&v, out);
                    out.push('"');
                }
            }
            out.push('>');
            if VOID.contains(&name) {
                return;
            }
            for c in node.children() {
                walk(c, prefix, out);
            }
            out.push_str("</");
            out.push_str(name);
            out.push('>');
        }
        // Comments, doctypes and processing instructions go.
        _ => {}
    }
}

fn token_ok(t: &str) -> bool {
    !t.is_empty()
        && t.len() <= 64
        && t.starts_with(|c: char| c.is_ascii_alphabetic())
        && t.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn prefixed(prefix: &str, t: &str) -> Option<String> {
    token_ok(t).then(|| format!("{prefix}-{t}"))
}

fn attr(el: &str, k: &str, v: &str, own: &[&str], prefix: &str) -> Option<String> {
    if !GLOBAL_ATTRS.contains(&k) && !own.contains(&k) {
        return None;
    }
    match k {
        "id" => prefixed(prefix, v.trim()),
        "aria-labelledby" | "aria-describedby" | "headers" => {
            let ids: Vec<String> = v
                .split_ascii_whitespace()
                .filter_map(|t| prefixed(prefix, t))
                .collect();
            (!ids.is_empty()).then(|| ids.join(" "))
        }
        "class" => {
            let kept: Vec<&str> = v
                .split_ascii_whitespace()
                .filter(|c| THEME_CLASSES.contains(c))
                .collect();
            (!kept.is_empty()).then(|| kept.join(" "))
        }
        "role" => ROLES.contains(&v.trim()).then(|| v.trim().to_owned()),
        "aria-hidden" => matches!(v, "true" | "false").then(|| v.to_owned()),
        "aria-current" => matches!(
            v,
            "page" | "step" | "location" | "date" | "time" | "true" | "false"
        )
        .then(|| v.to_owned()),
        "href" => {
            let v = v.trim();
            if let Some(frag) = v.strip_prefix('#') {
                return if frag.is_empty() {
                    Some("#".into())
                } else {
                    prefixed(prefix, frag).map(|p| format!("#{p}"))
                };
            }
            safe_url(v, true).then(|| v.to_owned())
        }
        "src" => {
            let v = v.trim();
            (el == "img" && safe_url(v, false) && !v.starts_with("http:")).then(|| v.to_owned())
        }
        "cite" => safe_url(v.trim(), false).then(|| v.trim().to_owned()),
        "rel" => {
            let kept: Vec<&str> = v
                .split_ascii_whitespace()
                .filter(|r| matches!(*r, "nofollow" | "noopener" | "noreferrer" | "external"))
                .collect();
            (!kept.is_empty()).then(|| kept.join(" "))
        }
        "width" | "height" | "colspan" | "rowspan" | "start" | "value" => {
            (!v.is_empty() && v.len() <= 6 && v.bytes().all(|b| b.is_ascii_digit()))
                .then(|| v.to_owned())
        }
        "loading" => matches!(v, "lazy" | "eager").then(|| v.to_owned()),
        "decoding" => matches!(v, "async" | "sync" | "auto").then(|| v.to_owned()),
        "dir" => matches!(v, "ltr" | "rtl" | "auto").then(|| v.to_owned()),
        "scope" => matches!(v, "row" | "col" | "rowgroup" | "colgroup").then(|| v.to_owned()),
        "type" => matches!(v, "1" | "a" | "A" | "i" | "I").then(|| v.to_owned()),
        "reversed" | "open" => Some(String::new()),
        _ => (v.len() <= 1000).then(|| v.to_owned()),
    }
}

/// An address a visitor may follow: http(s), mail, phone (links only) or this site's own.
fn safe_url(v: &str, link: bool) -> bool {
    if v.is_empty() || v.len() > 2000 || v.chars().any(|c| c.is_control()) {
        return false;
    }
    if v.starts_with("//") {
        return false;
    }
    if v.starts_with('/') {
        return true;
    }
    let lower = v.to_ascii_lowercase();
    lower.starts_with("https://")
        || lower.starts_with("http://")
        || (link && (lower.starts_with("mailto:") || lower.starts_with("tel:")))
}

fn escape_text(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c => out.push(c),
        }
    }
}

fn escape_attr(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::sanitize;

    const P: &str = "s-0123456789ab";

    #[test]
    fn scripts_styles_and_handlers_go() {
        let out = sanitize(
            r#"<p onclick="steal()" style="color:red">Hi<script>alert(1)</script></p><style>p{}</style><iframe src="https://x"></iframe><img src="x" onerror="boom()">"#,
            P,
        );
        assert_eq!(out, "<p>Hi</p><img>");
        let out = sanitize(
            r#"<a href="javascript:alert(1)">x</a><a href=" JAVASCRIPT:x">y</a>"#,
            P,
        );
        assert_eq!(out, "<a>x</a><a>y</a>");
        let out = sanitize(r#"<img src="data:image/png;base64,AAAA" alt="x">"#, P);
        assert_eq!(out, "<img alt=\"x\">");
        let out = sanitize("<svg><script>x</script></svg><math>1</math><!-- c -->ok", P);
        assert_eq!(out, "ok");
    }

    #[test]
    fn unknown_elements_keep_their_words() {
        assert_eq!(
            sanitize("<blink>Look</blink> <h1>Title</h1>", P),
            "Look Title"
        );
        assert_eq!(sanitize("<custom-el><b>x</b></custom-el>", P), "<b>x</b>");
    }

    #[test]
    fn ids_and_their_references_are_prefixed() {
        let out = sanitize(
            r##"<section aria-labelledby="h"><h2 id="h">Agenda</h2><a href="#h">Top</a><table><tr><th id="c">A</th><td headers="c bad!">1</td></tr></table></section>"##,
            P,
        );
        assert!(
            out.contains(r#"<section aria-labelledby="s-0123456789ab-h">"#),
            "{out}"
        );
        assert!(out.contains(r#"<h2 id="s-0123456789ab-h">"#));
        assert!(out.contains(r##"<a href="#s-0123456789ab-h">"##));
        assert!(out.contains(r#"headers="s-0123456789ab-c""#));
    }

    #[test]
    fn only_theme_classes_stay() {
        assert_eq!(
            sanitize(
                r#"<div class="callout evil-overlay steps">x</div><p class="nope">y</p>"#,
                P
            ),
            r#"<div class="callout steps">x</div><p>y</p>"#
        );
    }

    #[test]
    fn text_is_escaped_and_good_links_kept() {
        let out = sanitize(
            r#"<p>1 &lt; 2 &amp; "q"</p><a href="https://example.org/?a=1&amp;b=2" rel="noopener evil">e</a><a href="/about">a</a><a href="mailto:x@y.z">m</a>"#,
            P,
        );
        assert_eq!(
            out,
            r#"<p>1 &lt; 2 &amp; "q"</p><a href="https://example.org/?a=1&amp;b=2" rel="noopener">e</a><a href="/about">a</a><a href="mailto:x@y.z">m</a>"#
        );
    }
}
