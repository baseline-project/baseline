//! Formatted text as editors type it: the stored HTML subset ([`super::html`]) written as
//! plain, readable text, so nobody editing a page sees tags.
//!
//! | Stored | Typed |
//! |---|---|
//! | paragraphs | text, a blank line between paragraphs (a line break is a new line) |
//! | `<h2>` `<h3>` `<h4>` | `## `, `### `, `#### ` at the start of the line |
//! | `<ul><li>` | `- ` at the start of each line; two spaces more per nesting level |
//! | `<ol><li>` | `1. `, `2. ` … |
//! | `<blockquote>` | `> ` at the start of every line |
//! | `<strong>`, `<em>` | `**bold**`, `_italic_` |
//! | `<a href>` | `[the words](/the-address)` |
//!
//! A backslash keeps a character literal (`\*`, `\_`, `\[`, `\#` …). [`to_text`] escapes
//! whatever would otherwise read as markup, and [`to_html`] (run on save, server-side) turns
//! the text back into the subset, so the two round-trip.

use super::html::{decode_entities, escape, safe_href};

// --- HTML → text ---------------------------------------------------------------------------

#[derive(Debug)]
enum Node {
    El {
        name: String,
        href: String,
        kids: Vec<Node>,
    },
    Text(String),
    Br,
}

/// Parses stored HTML into a tree. Input has passed `html::check`; anything odd is tolerated
/// (unknown closes are ignored, open elements are closed at the end).
fn parse(input: &str) -> Vec<Node> {
    let mut stack: Vec<(String, String, Vec<Node>)> = vec![(String::new(), String::new(), vec![])];
    let mut rest = input;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix('<') {
            let Some(end) = after.find('>') else {
                push_text(&mut stack, rest);
                break;
            };
            let tag = after[..end].trim();
            rest = &after[end + 1..];
            if let Some(name) = tag.strip_prefix('/') {
                let name = name.trim();
                if let Some(pos) = stack.iter().rposition(|(n, _, _)| n == name)
                    && pos > 0
                {
                    while stack.len() > pos {
                        close(&mut stack);
                    }
                }
                continue;
            }
            let tag = tag.trim_end_matches('/').trim();
            let (name, attrs) = tag
                .split_once(|c: char| c.is_ascii_whitespace())
                .unwrap_or((tag, ""));
            if name == "br" {
                stack.last_mut().expect("root").2.push(Node::Br);
                continue;
            }
            let href = attrs
                .trim()
                .strip_prefix("href=\"")
                .and_then(|v| v.strip_suffix('"'))
                .map(|v| decode_entities(v).unwrap_or_else(|_| v.to_string()))
                .unwrap_or_default();
            stack.push((name.to_string(), href, vec![]));
        } else {
            let next = rest.find('<').unwrap_or(rest.len());
            push_text(&mut stack, &rest[..next]);
            rest = &rest[next..];
        }
    }
    while stack.len() > 1 {
        close(&mut stack);
    }
    stack.pop().map(|(_, _, k)| k).unwrap_or_default()
}

fn push_text(stack: &mut [(String, String, Vec<Node>)], raw: &str) {
    let t = decode_entities(raw).unwrap_or_else(|_| raw.to_string());
    let t = t.replace(['\r', '\n', '\t'], " ");
    if !t.is_empty() {
        stack.last_mut().expect("root").2.push(Node::Text(t));
    }
}

fn close(stack: &mut Vec<(String, String, Vec<Node>)>) {
    let (name, href, kids) = stack.pop().expect("open element");
    stack
        .last_mut()
        .expect("root")
        .2
        .push(Node::El { name, href, kids });
}

/// Stored formatted text (the HTML subset) as the text an editor sees and types.
pub fn to_text(html: &str) -> String {
    let nodes = parse(html.trim());
    blocks_text(&nodes).join("\n\n")
}

fn blocks_text(nodes: &[Node]) -> Vec<String> {
    let mut out = Vec::new();
    let mut loose = Vec::new(); // inline content outside a block (not valid, but tolerated)
    for n in nodes {
        match n {
            Node::El { name, kids, .. } if is_block(name) => {
                if !loose.is_empty() {
                    out.push(lines_text(&std::mem::take(&mut loose), ""));
                }
                out.push(match name.as_str() {
                    "p" => lines_text(kids, ""),
                    "h2" => lines_text(kids, "## "),
                    "h3" => lines_text(kids, "### "),
                    "h4" => lines_text(kids, "#### "),
                    "ul" | "ol" => list_text(name == "ol", kids, 0).join("\n"),
                    _ => blocks_text(kids)
                        .join("\n\n")
                        .lines()
                        .map(|l| {
                            if l.is_empty() {
                                ">".into()
                            } else {
                                format!("> {l}")
                            }
                        })
                        .collect::<Vec<_>>()
                        .join("\n"),
                });
            }
            Node::Text(t) if t.trim().is_empty() && loose.is_empty() => {}
            other => loose.push(other),
        }
    }
    if !loose.is_empty() {
        out.push(lines_text(&loose, ""));
    }
    out.retain(|b| !b.trim().is_empty());
    out
}

fn is_block(name: &str) -> bool {
    matches!(
        name,
        "p" | "h2" | "h3" | "h4" | "ul" | "ol" | "blockquote" | "li"
    )
}

/// A text block: inline content, `<br>` as a new line, the first line prefixed.
fn lines_text<N: std::borrow::Borrow<Node>>(kids: &[N], prefix: &str) -> String {
    let mut s = String::new();
    for k in kids {
        inline_text(k.borrow(), &mut s);
    }
    let lines: Vec<String> = s.trim().split('\n').map(escape_line_start).collect();
    format!("{prefix}{}", lines.join("\n"))
}

fn list_text(ordered: bool, items: &[Node], depth: usize) -> Vec<String> {
    let indent = "  ".repeat(depth);
    let mut out = Vec::new();
    let mut n = 0;
    for item in items {
        let Node::El { name, kids, .. } = item else {
            continue;
        };
        if name != "li" {
            continue;
        }
        n += 1;
        let marker = if ordered {
            format!("{n}. ")
        } else {
            "- ".into()
        };
        // The item's own words (paragraphs inside an item become lines), then nested lists.
        let mut words = String::new();
        let mut nested = Vec::new();
        for k in kids {
            match k {
                Node::El { name, kids, .. } if name == "ul" || name == "ol" => {
                    nested.extend(list_text(name == "ol", kids, depth + 1));
                }
                Node::El { name, kids, .. } if is_block(name) => {
                    if !words.trim().is_empty() {
                        words.push('\n');
                    }
                    for k in kids {
                        inline_text(k, &mut words);
                    }
                }
                other => inline_text(other, &mut words),
            }
        }
        let cont = format!("{indent}  ");
        let lines: Vec<String> = words
            .trim()
            .split('\n')
            .map(|l| escape_line_start(l.trim_start()))
            .collect();
        out.push(format!(
            "{indent}{marker}{}",
            lines.join(&format!("\n{cont}"))
        ));
        out.extend(nested);
    }
    out
}

fn inline_text(n: &Node, out: &mut String) {
    match n {
        Node::Text(t) => out.push_str(&escape_inline(t)),
        Node::Br => out.push('\n'),
        Node::El { name, href, kids } => {
            let (open, close) = match name.as_str() {
                "strong" => ("**".to_string(), "**".to_string()),
                "em" => ("_".into(), "_".into()),
                "a" => ("[".into(), format!("]({})", escape_href(href))),
                _ => (String::new(), String::new()),
            };
            out.push_str(&open);
            for k in kids {
                inline_text(k, out);
            }
            out.push_str(&close);
        }
    }
}

fn escape_inline(t: &str) -> String {
    let mut out = String::with_capacity(t.len());
    for c in t.chars() {
        if matches!(c, '\\' | '*' | '_' | '[' | ']') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn escape_href(h: &str) -> String {
    h.replace('\\', "\\\\")
        .replace(')', "\\)")
        .replace(' ', "%20")
}

/// A line that would read as a heading, list item or quote gets a backslash.
fn escape_line_start(line: &str) -> String {
    if line.starts_with('#') || line.starts_with('>') || line.starts_with("- ") || line == "-" {
        return format!("\\{line}");
    }
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0 && line[digits..].starts_with(". ") {
        return format!("{}\\{}", &line[..digits], &line[digits..]);
    }
    line.to_string()
}

// --- text → HTML ---------------------------------------------------------------------------

/// What an editor typed, as the stored HTML subset. Run on save.
pub fn to_html(text: &str) -> String {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = text.lines().map(|l| l.trim_end()).collect();
    blocks_html(&lines, true)
}

fn blocks_html(lines: &[&str], allow_quote: bool) -> String {
    let mut out = String::new();
    let mut block: Vec<&str> = Vec::new();
    for l in lines.iter().chain(std::iter::once(&"")) {
        if l.trim().is_empty() {
            if !block.is_empty() {
                out.push_str(&block_html(&block, allow_quote));
                block.clear();
            }
        } else {
            block.push(l);
        }
    }
    out
}

fn block_html(lines: &[&str], allow_quote: bool) -> String {
    let first = lines[0].trim_start();
    if allow_quote && lines.iter().all(|l| l.trim_start().starts_with('>')) {
        let inner: Vec<&str> = lines
            .iter()
            .map(|l| {
                let l = &l.trim_start()[1..];
                l.strip_prefix(' ').unwrap_or(l)
            })
            .collect();
        let body = blocks_html(&inner, false);
        return if body.is_empty() {
            String::new()
        } else {
            format!("<blockquote>{body}</blockquote>")
        };
    }
    if marker(first).is_none() {
        // A heading or list typed straight after a line of text starts its own block.
        if let Some(k) = (1..lines.len()).find(|&k| {
            let l = lines[k].trim_start();
            heading(l).is_some() || marker(l).is_some()
        }) {
            return block_html(&lines[..k], allow_quote) + &block_html(&lines[k..], allow_quote);
        }
    }
    if let Some((level, rest)) = heading(first) {
        let mut ls = vec![rest];
        ls.extend(lines[1..].iter().map(|l| l.trim()));
        return format!("<h{level}>{}</h{level}>", inline_lines(&ls));
    }
    if marker(first).is_some() {
        return list_html(lines);
    }
    let ls: Vec<&str> = lines.iter().map(|l| l.trim()).collect();
    format!("<p>{}</p>", inline_lines(&ls))
}

fn heading(line: &str) -> Option<(u8, &str)> {
    let hashes = line.bytes().take_while(|b| *b == b'#').count();
    let rest = line[hashes..].strip_prefix(' ')?.trim();
    if rest.is_empty() {
        return None;
    }
    match hashes {
        1 | 2 => Some((2, rest)),
        3 => Some((3, rest)),
        4..=6 => Some((4, rest)),
        _ => None,
    }
}

/// `- x` → (false, "x"); `12. x` → (true, "x").
fn marker(line: &str) -> Option<(bool, &str)> {
    if let Some(rest) = line.strip_prefix("- ").or(line.strip_prefix("* ")) {
        return Some((false, rest.trim()));
    }
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0
        && digits < 10
        && let Some(rest) = line[digits..].strip_prefix(". ")
    {
        return Some((true, rest.trim()));
    }
    None
}

struct List {
    indent: usize,
    ordered: bool,
    items: Vec<String>, // each item's HTML, without the closing </li>
}

impl List {
    fn finish(self) -> String {
        let tag = if self.ordered { "ol" } else { "ul" };
        let items: String = self
            .items
            .into_iter()
            .map(|i| format!("<li>{i}</li>"))
            .collect();
        format!("<{tag}>{items}</{tag}>")
    }
}

fn list_html(lines: &[&str]) -> String {
    let mut out = String::new();
    let mut stack: Vec<List> = Vec::new();
    let mut cont: Vec<String> = Vec::new(); // continuation lines of the last item

    fn flush_cont(stack: &mut [List], cont: &mut Vec<String>) {
        if cont.is_empty() {
            return;
        }
        if let Some(item) = stack.last_mut().and_then(|l| l.items.last_mut()) {
            let refs: Vec<&str> = cont.iter().map(String::as_str).collect();
            item.push_str("<br>");
            item.push_str(&inline_lines(&refs));
        }
        cont.clear();
    }
    fn pop(stack: &mut Vec<List>, out: &mut String) {
        let done = stack.pop().expect("open list").finish();
        match stack.last_mut().and_then(|l| l.items.last_mut()) {
            Some(parent) => parent.push_str(&done),
            None => out.push_str(&done),
        }
    }

    for line in lines {
        let indent = line.len() - line.trim_start().len();
        let body = line.trim_start();
        let Some((ordered, words)) = marker(body) else {
            cont.push(body.to_string());
            continue;
        };
        flush_cont(&mut stack, &mut cont);
        while stack.last().is_some_and(|l| l.indent > indent) {
            pop(&mut stack, &mut out);
        }
        // Deeper than an open list: nest. Same depth, other kind: a new list beside it.
        let nest = match stack.last() {
            None => true,
            Some(l) if indent > l.indent => true,
            Some(l) if l.ordered != ordered => {
                pop(&mut stack, &mut out);
                true
            }
            Some(_) => false,
        };
        if nest {
            stack.push(List {
                indent,
                ordered,
                items: Vec::new(),
            });
        }
        stack
            .last_mut()
            .expect("open list")
            .items
            .push(inline(words));
    }
    flush_cont(&mut stack, &mut cont);
    while !stack.is_empty() {
        pop(&mut stack, &mut out);
    }
    out
}

fn inline_lines(lines: &[&str]) -> String {
    lines
        .iter()
        .map(|l| inline(l))
        .collect::<Vec<_>>()
        .join("<br>")
}

/// One line's inline markup: `**strong**`, `_em_`, `[words](href)`, backslash escapes.
fn inline(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    inline_chars(&chars, true)
}

fn inline_chars(c: &[char], links: bool) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < c.len() {
        match c[i] {
            '\\' if i + 1 < c.len() && c[i + 1].is_ascii_punctuation() => {
                out.push_str(&escape(&c[i + 1].to_string()));
                i += 2;
            }
            '*' if c.get(i + 1) == Some(&'*') => {
                if let Some(end) = find(c, i + 2, &['*', '*']).filter(|e| *e > i + 2) {
                    out.push_str("<strong>");
                    out.push_str(&inline_chars(&c[i + 2..end], links));
                    out.push_str("</strong>");
                    i = end + 2;
                } else {
                    out.push_str("**");
                    i += 2;
                }
            }
            '_' => {
                if let Some(end) = find(c, i + 1, &['_']).filter(|e| *e > i + 1) {
                    out.push_str("<em>");
                    out.push_str(&inline_chars(&c[i + 1..end], links));
                    out.push_str("</em>");
                    i = end + 1;
                } else {
                    out.push('_');
                    i += 1;
                }
            }
            '[' if links => match link(c, i) {
                Some((words, href, end)) => {
                    out.push_str(&format!("<a href=\"{}\">", escape(&href)));
                    out.push_str(&inline_chars(words, false));
                    out.push_str("</a>");
                    i = end;
                }
                None => {
                    out.push('[');
                    i += 1;
                }
            },
            ch => {
                out.push_str(&escape(&ch.to_string()));
                i += 1;
            }
        }
    }
    out
}

/// The index of the next unescaped `pat` at or after `from`.
fn find(c: &[char], from: usize, pat: &[char]) -> Option<usize> {
    let mut i = from;
    while i + pat.len() <= c.len() {
        if c[i] == '\\' {
            i += 2;
            continue;
        }
        if c[i..i + pat.len()] == *pat {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// `[words](href)` at `at`: the words, the (unescaped) href, and the index after `)`.
fn link(c: &[char], at: usize) -> Option<(&[char], String, usize)> {
    let close = find(c, at + 1, &[']'])?;
    if c.get(close + 1) != Some(&'(') || close == at + 1 {
        return None;
    }
    let end = find(c, close + 2, &[')'])?;
    let mut href = String::new();
    let mut i = close + 2;
    while i < end {
        if c[i] == '\\' && i + 1 < end {
            i += 1;
        }
        href.push(c[i]);
        i += 1;
    }
    let href = href.trim().to_string();
    safe_href(&href).then_some((&c[at + 1..close], href, end + 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::content::html::check;

    /// Stored HTML (in the form the editor produces) → text → the same HTML.
    #[test]
    fn html_round_trips() {
        let cases = [
            "<p>Most work needs a permit.</p><h4>Fees</h4><p>Fees depend on the size. <a href=\"/services/permit-fees\">Click here</a> for the table.</p>",
            "<p>One &amp; two</p><p>Three<br>four</p>",
            "<h2>Fees</h2><ul><li>One</li><li><a href=\"/permits\">Two</a></li></ul>",
            "<h3>Steps</h3><ol><li>First</li><li>Second <strong>now</strong></li></ol>",
            "<ul><li>a<ul><li>b<ol><li>c</li></ol></li></ul></li><li>d</li></ul>",
            "<ul><li>first line<br>second line</li></ul>",
            "<blockquote><p>Quoted<br>line</p><p>Second para</p></blockquote>",
            "<blockquote><ul><li>x</li></ul></blockquote>",
            "<p><strong>Bold <em>and italic</em></strong> and <em>it <strong>b</strong></em></p>",
            "<p>Literal *stars*, _under_scores_, [brackets] and back\\slash</p>",
            "<p># not a heading</p><p>- not a list</p><p>1. not a list</p><p>&gt; not a quote</p>",
            "<p>a<br># b<br>- c</p>",
            "<p><a href=\"mailto:x@example.org\">Mail</a> <a href=\"https://a.b/?x=1&amp;y=(2)\">x</a></p>",
            "<p>&lt;p&gt;tags typed as text&lt;/p&gt; &quot;quoted&quot; &#39;s</p>",
            "<ul><li>a</li></ul><ol><li>b</li></ol>",
            "",
        ];
        for html in cases {
            assert!(check(html).is_ok(), "fixture must be valid: {html}");
            let text = to_text(html);
            if !html.contains("&lt;") {
                assert!(!text.contains('<'), "{text}");
            }
            let back = to_html(&text);
            assert_eq!(back, html, "\n text: {text:?}");
            assert!(check(&back).is_ok());
        }
    }

    /// What editors type → HTML → the same text.
    #[test]
    fn text_round_trips() {
        let cases = [
            "Most work needs a permit.\n\n#### Fees\n\nFees depend on the size. [Click here](/services/permit-fees) for the table.",
            "## Before you start\n\n- Your site plan\n- Contractor details\n  - Licence number\n\n1. Apply\n2. Pay",
            "> A quote\n> on two lines\n>\n> and a second paragraph",
            "**Bold** and _italic_ and \\*literal\\*",
            "\\## not a heading",
        ];
        for text in cases {
            let html = to_html(text);
            assert!(check(&html).is_ok(), "{html}: {:?}", check(&html));
            assert_eq!(to_text(&html), text, "\n html: {html}");
        }
    }

    #[test]
    fn typing() {
        assert_eq!(
            to_html("First\r\n\r\nSecond <3"),
            "<p>First</p><p>Second &lt;3</p>"
        );
        assert_eq!(to_html("## Fees"), "<h2>Fees</h2>");
        assert_eq!(to_html("# Fees"), "<h2>Fees</h2>");
        assert_eq!(to_html("* a\n* b"), "<ul><li>a</li><li>b</li></ul>");
        assert_eq!(to_html("3. a\n7. b"), "<ol><li>a</li><li>b</li></ol>");
        // Unsafe or unfinished markup stays text.
        assert_eq!(
            to_html("[x](javascript:alert(1))"),
            "<p>[x](javascript:alert(1))</p>"
        );
        assert_eq!(to_html("a ** b _ c [d"), "<p>a ** b _ c [d</p>");
        assert_eq!(to_html("   \n\n  "), "");
        // A raw tag is text, never markup.
        assert_eq!(
            to_html("<script>x</script>"),
            "<p>&lt;script&gt;x&lt;/script&gt;</p>"
        );
        assert_eq!(to_text("<p>A</p>\n<p>B</p>"), "A\n\nB");
        assert_eq!(
            to_html("Bring:\n- a plan\n- a fee"),
            "<p>Bring:</p><ul><li>a plan</li><li>a fee</li></ul>"
        );
    }
}
