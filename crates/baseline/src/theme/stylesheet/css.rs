//! Reads a stylesheet just far enough to say what it could make a browser fetch.
//!
//! A site's stylesheet may not reach outside its own bundle: the public site makes no request
//! to another site, and a stylesheet must not start one. The page's Content-Security-Policy
//! would stop another site's stylesheet or font, but it lets images come from any https
//! address (a media CDN, pictures in imported pages), so this check is what keeps a
//! `background` from calling out. Three things in CSS fetch something:
//!
//! - `@import`, another stylesheet: refused.
//! - `url(…)`: only a `data:` URI, or one of the bundle's own fonts as `fonts/<name>`.
//! - `image-set(…)`, `image(…)` and `src(…)`: they take an address as a bare string, or from
//!   a custom property, where no check here could see it: refused.
//!
//! It reads tokens the way CSS Syntax Level 3 does for the ones that matter (comments, strings,
//! names with their escapes, `url(`), so `@\69mport` and `\75rl(` are seen for what they are. It
//! is not a CSS parser and does not judge whether the rules are any good. Where a browser
//! would carry on after a mistake (a quote left open at the end of its line, a broken `url(`)
//! this refuses instead, so what was checked is what the browser reads.
//!
//! A comment may mark fonts to load early: `/* preload: fonts/Name.woff2 */`.
//!
//! It also says whether a rule names the class [`HEAD_MENUS`] in its selector, which is how a
//! stylesheet asks for the header's menu button ([`Found::head_menus`]).

use std::fmt;

/// At most this many fonts can be marked to load early.
pub const PRELOAD_MAX: usize = 2;

/// The class of the box the header's menus sit in when a site has a menu button.
pub const HEAD_MENUS: &str = "head-menus";

/// No more than this many problems are listed; the rest are counted.
const LISTED: usize = 8;

/// What a stylesheet that passed asks of its bundle.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Found {
    /// The bundle's fonts it uses, by file name, in the order it first names them.
    pub fonts: Vec<String>,
    /// The fonts it marks to load early, by file name.
    pub preload: Vec<String>,
    /// A rule's selector names the class [`HEAD_MENUS`]. A comment, a string or a value that
    /// does so is not a rule.
    pub head_menus: bool,
}

/// Why a stylesheet is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// The line it is on (1 for the first); 0 when it is about the whole stylesheet.
    pub line: usize,
    /// A stable code: `import`, `url`, `font_missing`, `function`, `syntax`, `preload`.
    pub code: &'static str,
    pub message: String,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.line == 0 {
            f.write_str(&self.message)
        } else {
            write!(f, "Line {}: {}", self.line, self.message)
        }
    }
}

/// A font's name as a bundle keeps it: letters, digits, dots, hyphens and underscores, ending
/// in `.woff2`, 64 characters at most. Nothing in it means anything in an address.
pub fn font_name_ok(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".woff2") else {
        return false;
    };
    !stem.is_empty()
        && name.len() <= 64
        && stem.starts_with(|c: char| c.is_ascii_alphanumeric())
        && stem
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

/// Whether a stylesheet that is already kept has a rule for the class [`HEAD_MENUS`].
pub fn has_head_menus(css: &str) -> bool {
    let mut s = scan(css, &[]);
    s.run();
    s.found.head_menus
}

fn scan<'a>(css: &str, fonts: &'a [String]) -> Scan<'a> {
    Scan {
        // As the browser reads it: one kind of line break.
        c: css
            .replace("\r\n", "\n")
            .replace(['\r', '\u{c}'], "\n")
            .chars()
            .collect(),
        i: 0,
        line: 1,
        fonts,
        found: Found::default(),
        refused: Vec::new(),
        more: 0,
        in_import: false,
        after_dot: false,
        named_here: false,
        at_rule: String::new(),
    }
}

/// Checks `css` against the bundle's fonts (their file names).
pub fn check(css: &str, fonts: &[String]) -> Result<Found, Vec<Refusal>> {
    let mut s = scan(css, fonts);
    s.run();
    if s.found.preload.len() > PRELOAD_MAX {
        let n = s.found.preload.len();
        s.refuse(
            0,
            "preload",
            format!("The stylesheet marks {n} fonts to load early. Mark two at most."),
        );
    }
    if s.refused.is_empty() {
        return Ok(s.found);
    }
    if s.more > 0 {
        let n = s.more;
        s.refused.push(Refusal {
            line: 0,
            code: "more",
            message: format!(
                "And {n} more like {}. Fix those too.",
                if n == 1 { "this" } else { "these" }
            ),
        });
    }
    Err(s.refused)
}

struct Scan<'a> {
    c: Vec<char>,
    i: usize,
    line: usize,
    fonts: &'a [String],
    found: Found,
    refused: Vec<Refusal>,
    /// Problems past [`LISTED`].
    more: usize,
    /// Inside an `@import` already refused: the address it names is not listed again.
    in_import: bool,
    /// The last thing read was a `.`: a name right after it is a class.
    after_dot: bool,
    /// The class [`HEAD_MENUS`] was named since the last `;`, `{` or `}`: in a selector, if a
    /// `{` comes next.
    named_here: bool,
    /// The at-rule being read, up to its `{` or `;`.
    at_rule: String,
}

fn is_space(c: char) -> bool {
    matches!(c, '\n' | '\t' | ' ')
}

/// A code point that can start a name: a letter, `_`, or anything outside ASCII.
fn starts_name(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || !c.is_ascii()
}

fn in_name(c: char) -> bool {
    starts_name(c) || c.is_ascii_digit() || c == '-'
}

/// `\` and what follows it are an escape (anything but a line break may follow).
fn escape(a: Option<char>, b: Option<char>) -> bool {
    a == Some('\\') && b != Some('\n')
}

/// Whether three code points would start a name ("would start an ident sequence").
fn name_ahead(a: Option<char>, b: Option<char>, c: Option<char>) -> bool {
    match a {
        Some('-') => b.is_some_and(|b| starts_name(b) || b == '-') || escape(b, c),
        Some('\\') => escape(a, b),
        Some(x) => starts_name(x),
        None => false,
    }
}

/// An address as a message shows it: short, on one line.
fn shown(address: &str) -> String {
    let one: String = address
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let one = one.trim();
    if one.chars().count() > 60 {
        format!("{}…", one.chars().take(60).collect::<String>())
    } else {
        one.to_owned()
    }
}

impl Scan<'_> {
    fn peek(&self, ahead: usize) -> Option<char> {
        self.c.get(self.i + ahead).copied()
    }

    fn next(&mut self) -> Option<char> {
        let c = self.peek(0)?;
        self.i += 1;
        if c == '\n' {
            self.line += 1;
        }
        Some(c)
    }

    fn refuse(&mut self, line: usize, code: &'static str, message: String) {
        if self.refused.len() >= LISTED {
            self.more += 1;
        } else {
            self.refused.push(Refusal {
                line,
                code,
                message,
            });
        }
    }

    fn skip_space(&mut self) {
        while self.peek(0).is_some_and(is_space) {
            self.next();
        }
    }

    /// The code point an escape stands for. The `\` is already read.
    fn escaped(&mut self) -> char {
        let Some(c) = self.next() else {
            return char::REPLACEMENT_CHARACTER;
        };
        if !c.is_ascii_hexdigit() {
            return c;
        }
        let mut hex = String::from(c);
        while hex.len() < 6 && self.peek(0).is_some_and(|c| c.is_ascii_hexdigit()) {
            hex.extend(self.next());
        }
        // One space after the digits belongs to the escape.
        if self.peek(0).is_some_and(is_space) {
            self.next();
        }
        u32::from_str_radix(&hex, 16)
            .ok()
            .filter(|n| *n != 0)
            .and_then(char::from_u32)
            .unwrap_or(char::REPLACEMENT_CHARACTER)
    }

    /// A name, with its escapes read ("consume an ident sequence").
    fn name(&mut self) -> String {
        let mut out = String::new();
        loop {
            match self.peek(0) {
                Some(c) if in_name(c) => {
                    out.push(c);
                    self.next();
                }
                Some('\\') if escape(self.peek(0), self.peek(1)) => {
                    self.next();
                    out.push(self.escaped());
                }
                _ => return out,
            }
        }
    }

    /// A quoted string's text. The opening quote is already read. `None` when it is not
    /// closed on its line (refused here).
    fn string(&mut self, quote: char) -> Option<String> {
        let line = self.line;
        let mut out = String::new();
        loop {
            match self.next() {
                Some(c) if c == quote => return Some(out),
                Some('\\') => match self.peek(0) {
                    // A line break after `\` continues the string on the next line.
                    Some('\n') => {
                        self.next();
                    }
                    None => {}
                    Some(_) => out.push(self.escaped()),
                },
                Some('\n') | None => {
                    self.refuse(
                        line,
                        "syntax",
                        "a quote is not closed before the end of its line.".into(),
                    );
                    return None;
                }
                Some(c) => out.push(c),
            }
        }
    }

    /// `/* … */`. The `/*` is still ahead. `false` when it is never closed (refused here).
    fn comment(&mut self) -> bool {
        let line = self.line;
        self.next();
        self.next();
        let start = self.i;
        loop {
            if self.peek(0) == Some('*') && self.peek(1) == Some('/') {
                let text: String = self.c[start..self.i].iter().collect();
                self.next();
                self.next();
                self.preload_note(line, &text);
                return true;
            }
            if self.next().is_none() {
                self.refuse(
                    line,
                    "syntax",
                    "this comment is never closed with */.".into(),
                );
                return false;
            }
        }
    }

    /// `preload: fonts/A.woff2 fonts/B.woff2` in a comment marks fonts to load early.
    fn preload_note(&mut self, line: usize, comment: &str) {
        let text = comment.trim();
        let Some(rest) = text
            .get(..8)
            .filter(|p| p.eq_ignore_ascii_case("preload:"))
            .map(|_| &text[8..])
        else {
            return;
        };
        for word in rest.split(|c: char| c.is_whitespace() || c == ',') {
            if word.is_empty() {
                continue;
            }
            let name = word.strip_prefix("./").unwrap_or(word);
            let name = name.strip_prefix("fonts/").unwrap_or(name);
            if !self.fonts.iter().any(|f| f == name) {
                self.refuse(
                    line,
                    "preload",
                    format!(
                        "the preload note names {}, which is not one of the fonts uploaded.",
                        shown(word)
                    ),
                );
            } else if !self.found.preload.iter().any(|f| f == name) {
                self.found.preload.push(name.to_owned());
            }
        }
    }

    /// What follows `url(`: a quoted address or a bare one, then `)`. `false` when it is not
    /// written as a browser would accept (refused here).
    fn url(&mut self, line: usize) -> bool {
        self.skip_space();
        let address = match self.peek(0) {
            Some(q @ ('"' | '\'')) => {
                self.next();
                let Some(text) = self.string(q) else {
                    return false;
                };
                self.skip_space();
                if self.next() != Some(')') {
                    self.broken_url(line);
                    return false;
                }
                text
            }
            _ => {
                let mut out = String::new();
                loop {
                    match self.next() {
                        Some(')') => break,
                        Some(c) if is_space(c) => {
                            self.skip_space();
                            if self.next() != Some(')') {
                                self.broken_url(line);
                                return false;
                            }
                            break;
                        }
                        Some('\\') if self.peek(0) != Some('\n') => out.push(self.escaped()),
                        // Quotes, brackets and control characters cannot be in a bare address.
                        None | Some('"' | '\'' | '(' | '\\') => {
                            self.broken_url(line);
                            return false;
                        }
                        Some(c) if c.is_control() => {
                            self.broken_url(line);
                            return false;
                        }
                        Some(c) => out.push(c),
                    }
                }
                out
            }
        };
        self.address(line, &address);
        true
    }

    fn broken_url(&mut self, line: usize) {
        self.refuse(
            line,
            "syntax",
            "the address in url() is not written the way browsers read it. Put it in quotes, \
             like url(\"fonts/Name.woff2\")."
                .into(),
        );
    }

    /// One address the stylesheet would fetch: a `data:` URI or one of the bundle's fonts.
    fn address(&mut self, line: usize, address: &str) {
        if self.in_import {
            return;
        }
        let a = address.trim_matches(|c: char| c <= ' ');
        if a.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("data:")) {
            return;
        }
        let rel = a.strip_prefix("./").unwrap_or(a);
        match rel.strip_prefix("fonts/") {
            Some(name) if self.fonts.iter().any(|f| f == name) => {
                if !self.found.fonts.iter().any(|f| f == name) {
                    self.found.fonts.push(name.to_owned());
                }
            }
            Some(name) if font_name_ok(name) => self.refuse(
                line,
                "font_missing",
                format!(
                    "url({}) names a font that is not uploaded. Upload {name} with the \
                     stylesheet.",
                    shown(a)
                ),
            ),
            _ => self.refuse(
                line,
                "url",
                format!(
                    "url({}) is not accepted. Use a font uploaded with the stylesheet, like \
                     url(\"fonts/Name.woff2\"), or a data: URI.",
                    shown(a)
                ),
            ),
        }
    }

    fn run(&mut self) {
        while let Some(c) = self.peek(0) {
            let line = self.line;
            let after_dot = std::mem::take(&mut self.after_dot);
            if c == '/' && self.peek(1) == Some('*') {
                if !self.comment() {
                    return;
                }
            } else if c == '"' || c == '\'' {
                self.next();
                if self.string(c).is_none() {
                    return;
                }
            } else if c == '@' && name_ahead(self.peek(1), self.peek(2), self.peek(3)) {
                self.next();
                self.at_rule = self.name().to_ascii_lowercase();
                if self.at_rule == "import" {
                    self.refuse(
                        line,
                        "import",
                        "@import is not accepted. Put every rule in this one stylesheet.".into(),
                    );
                    self.in_import = true;
                }
            } else if name_ahead(self.peek(0), self.peek(1), self.peek(2)) {
                let name = self.name();
                if self.peek(0) != Some('(') {
                    self.named_here |= after_dot && name == HEAD_MENUS;
                    continue;
                }
                let name = name.to_ascii_lowercase();
                // By how the name ends, so nothing run together in front of it hides it.
                if name.ends_with("url") {
                    self.next();
                    if !self.url(line) {
                        return;
                    }
                } else if name.ends_with("image-set")
                    || name.ends_with("image")
                    || name.ends_with("src")
                {
                    self.refuse(
                        line,
                        "function",
                        format!(
                            "{name}() is not accepted, because it can load files from other \
                             sites. Use url() with a data: URI."
                        ),
                    );
                }
            } else {
                // Where a rule ends, so does an `@import`.
                if matches!(c, ';' | '{' | '}') {
                    self.in_import = false;
                    // What came before a `{` was a selector, or an at-rule's own words:
                    // `@scope (.head-menus)` styles it, `@supports selector(.head-menus)`
                    // only asks.
                    if c == '{'
                        && self.named_here
                        && (self.at_rule.is_empty() || self.at_rule == "scope")
                    {
                        self.found.head_menus = true;
                    }
                    self.named_here = false;
                    self.at_rule.clear();
                }
                self.after_dot = c == '.';
                self.next();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fonts(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    /// The codes a stylesheet is refused with (with no fonts uploaded).
    fn codes(css: &str) -> Vec<&'static str> {
        match check(css, &[]) {
            Ok(_) => Vec::new(),
            Err(r) => r.iter().map(|r| r.code).collect(),
        }
    }

    #[test]
    fn an_ordinary_stylesheet_passes() {
        let css = r#"
/* Cabot Cove */
@charset "utf-8";
@font-face { font-family: "Archivo"; src: url("fonts/Archivo-Variable.woff2") format("woff2"); font-weight: 100 900; font-display: swap; unicode-range: U+0000-00FF, U+0131; }
@font-face { font-family: Mono; src: url(./fonts/mono.woff2) format('woff2') }
:root { --ink: #0f2350; --gap: clamp(1rem, 2vw + .5rem, 2rem) }
body { font: 1.125rem/1.6 Archivo, system-ui, sans-serif; color: var(--ink) }
.site-head a[aria-current="page"]::after { content: "\201C here\201D"; }
.callout-warning { background: linear-gradient(#fff, #fffbe6), url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg'/%3E") no-repeat }
@media (min-width: 48rem) { .page.has-side { display: grid; grid-template-columns: minmax(0, 1fr) 18rem } }
.w-1\/2 { width: 50% }
"#;
        let found = check(css, &fonts(&["Archivo-Variable.woff2", "mono.woff2"])).unwrap();
        assert_eq!(found.fonts, ["Archivo-Variable.woff2", "mono.woff2"]);
        assert!(found.preload.is_empty());
        assert_eq!(check("", &[]).unwrap(), Found::default());
    }

    #[test]
    fn a_rule_for_the_headers_menus_is_a_selector_with_their_class() {
        for yes in [
            ".head-menus{display:flex}",
            ".site-head .head-menus > ul, a { margin: 0 }",
            "@media (width >= 48rem) { .head-menus { display: flex } }",
            "@layer site { @media print { div.head-menus:popover-open {} } }",
            ".site-head { color: red; & .head-menus { padding: 0 } }",
            ".site-head { .head-menus { padding: 0 } }",
            "a{color:red}.head-menus{}",
            ".head\\-menus{}",
            ".h\\65 ad-menus {}",
            "/* the menu */ .head-menus /* here */ {}",
            "@scope (.head-menus) { :scope { margin: 0 } }",
            "nav:not(.x, .head-menus) {}",
        ] {
            assert!(has_head_menus(yes), "{yes}");
            assert!(check(yes, &[]).unwrap().head_menus, "{yes}");
        }
        for no in [
            "",
            "/* .head-menus { display: flex } */ body { margin: 0 }",
            "a::after { content: \".head-menus {}\" }",
            "[title=\".head-menus\"] { color: red }",
            ".head-menus-old { margin: 0 }",
            ".Head-Menus { margin: 0 }",
            ".x-head-menus { margin: 0 }",
            "#head-menus { margin: 0 }",
            "head-menus { margin: 0 }",
            ". head-menus { margin: 0 }",
            "a { --x: .head-menus; } b { color: red }",
            "a { --x: .head-menus } b { color: red }",
            "@supports selector(.head-menus) { b { color: red } }",
            ".site-head .head-nav { display: flex }",
            ".head-menus",
            // An address is read whole: what is in it is not a rule.
            "a { background: url(data:text/css,.head-menus{}) }",
        ] {
            assert!(!has_head_menus(no), "{no}");
        }
    }

    #[test]
    fn import_is_refused_however_it_is_written() {
        for css in [
            "@import url(\"https://fonts.example/css2?family=Inter\");",
            "@import 'more.css';",
            "@IMPORT \"more.css\";",
            // Escapes spell the same word to a browser.
            "@\\69mport 'more.css';",
            "@\\0049 MPORT 'more.css';",
            "@im\\port 'more.css';",
            "a{color:red}\n@import 'late.css';",
            "@import \"fonts/a.css\" layer(base);",
        ] {
            assert!(codes(css).contains(&"import"), "{css}: {:?}", codes(css));
        }
        // Inside a comment or a string it is only words.
        assert!(codes("/* no @import here */ a::after{content:\"@import\"}").is_empty());
        // Other at-rules are not it.
        assert!(codes("@important { }  @media print { a { color: #000 } }").is_empty());
        // Said once: the address an @import names is part of it.
        assert_eq!(
            codes(
                "@import url(https://fonts.example/a.css);\na{background:url(https://x.example/p.gif)}"
            ),
            ["import", "url"]
        );
        let r = check("a{}\n\n@import 'x.css';", &[]).unwrap_err();
        assert_eq!(r[0].line, 3);
        assert_eq!(
            r[0].to_string(),
            "Line 3: @import is not accepted. Put every rule in this one stylesheet."
        );
    }

    #[test]
    fn addresses_stay_inside_the_bundle() {
        for css in [
            "a{background:url(https://tracker.example/p.gif)}",
            "a{background:url(\"https://tracker.example/p.gif\")}",
            "a{background:URL( 'http://tracker.example/p.gif' )}",
            "a{background:url(//tracker.example/p.gif)}",
            "a{background:url(/media/o/ab/abcdef.jpg)}",
            "a{background:url(img/bg.png)}",
            "a{background:url(../fonts/a.woff2)}",
            "a{background:url(fonts/../../x.woff2)}",
            "a{background:url(fonts/a.woff2?v=2)}",
            "a{background:url(fonts/sub/a.woff2)}",
            "a{clip-path:url(#clip)}",
            "a{background:url()}",
            // Escapes: a browser reads these as url( too.
            "a{background:\\75rl(https://tracker.example/p.gif)}",
            "a{background:u\\72 l(https://tracker.example/p.gif)}",
            "a{background:url(https\\3a //tracker.example/p.gif)}",
            "a{background:url(\\68ttps://tracker.example/p.gif)}",
            // In a custom property, to be used with var().
            ":root{--bg:url(https://tracker.example/p.gif)} a{background:var(--bg)}",
            // Not data: once the browser has stripped the tab.
            "a{background:url(\"da\\9 ta:text/plain,x\")}",
            // Run together with what comes before it.
            "a{background:1.url(https://tracker.example/p.gif)}",
            "a{background:50%url(https://tracker.example/p.gif)}",
            "@font-face{unicode-range:U+abcurl(https://tracker.example/p.gif)}",
            "@namespace url(http://www.w3.org/1999/xhtml);",
        ] {
            assert_eq!(codes(css), ["url"], "{css}");
        }
        // The same checks pass for the bundle's own fonts and for data: URIs.
        let have = fonts(&["a.woff2"]);
        for css in [
            "@font-face{src:url(fonts/a.woff2)}",
            "@font-face{src:url( \"fonts/a.woff2\" )}",
            "@font-face{src:url('./fonts/a.woff2') format('woff2')}",
            "@font-face{src:url(fonts/a\\2e woff2)}",
            "@font-face{src:URL(fonts/a.woff2)}",
            "a{background:url(data:image/png;base64,iVBORw0KGgo=)}",
            "a{background:url(\"DATA:image/gif;base64,R0lGODlhAQABAAAAACw=\")}",
            "a{background:url( 'data:image/svg+xml;utf8,<svg xmlns=\"http://www.w3.org/2000/svg\"/>' )}",
        ] {
            assert!(check(css, &have).is_ok(), "{css}: {:?}", check(css, &have));
        }
        // A font the stylesheet names but the bundle does not have.
        let r = check("@font-face{src:url(fonts/b.woff2)}", &have).unwrap_err();
        assert_eq!(r[0].code, "font_missing");
        assert_eq!(
            r[0].to_string(),
            "Line 1: url(fonts/b.woff2) names a font that is not uploaded. Upload b.woff2 with the stylesheet."
        );
        // File names are matched as written.
        assert_eq!(
            codes("@font-face{src:url(fonts/A.woff2)}"),
            ["font_missing"]
        );
        let r = check("\n\na{background:url(https://tracker.example/p.gif)}", &[]).unwrap_err();
        assert_eq!(
            r[0].to_string(),
            "Line 3: url(https://tracker.example/p.gif) is not accepted. Use a font uploaded with the stylesheet, like url(\"fonts/Name.woff2\"), or a data: URI."
        );
    }

    #[test]
    fn functions_that_take_an_address_as_a_string_are_refused() {
        for css in [
            "a{background:image-set(\"https://tracker.example/p.png\" 1x)}",
            "a{background:-webkit-image-set(url(data:,) 1x)}",
            "a{background:IMAGE-SET(var(--u) 1x)}",
            "a{background:image(\"https://tracker.example/p.png\")}",
            "@font-face{src:src(\"https://tracker.example/f.woff2\")}",
            "a{background:\\69mage-set(\"https://tracker.example/p.png\" 1x)}",
        ] {
            assert_eq!(codes(css), ["function"], "{css}");
        }
        // The words alone are fine: a property, a descriptor, a class.
        assert!(
            codes(".image{background-image:none} @font-face{src:local(\"Arial\")} .src{}")
                .is_empty()
        );
        let r = check("a{background:image-set('x.png' 1x)}", &[]).unwrap_err();
        assert_eq!(
            r[0].to_string(),
            "Line 1: image-set() is not accepted, because it can load files from other sites. Use url() with a data: URI."
        );
    }

    #[test]
    fn what_a_browser_would_guess_at_is_refused() {
        // A quote left open: the browser ends the string at the line break and reads on.
        let r = check(
            "a{content:\"abc\n}\nb{background:url(https://tracker.example/p.gif)}/*\"*/",
            &[],
        )
        .unwrap_err();
        assert_eq!((r[0].line, r[0].code), (1, "syntax"));
        assert_eq!(
            r[0].to_string(),
            "Line 1: a quote is not closed before the end of its line."
        );
        // A line break after a backslash carries a string on.
        assert!(codes("a{content:\"abc\\\ndef\"}").is_empty());
        assert!(codes("a{content:\"abc\\\r\ndef\"}").is_empty());
        for css in [
            "a{background:url(fonts/a.woff2",
            "a{background:url(\"fonts/a.woff2\" x)}",
            "a{background:url(a b)}",
            "a{background:url(a\"b)}",
            "a{background:url(var(--x))}",
            "a{content:'abc",
            "a{} /* never closed",
        ] {
            assert_eq!(codes(css), ["syntax"], "{css}");
        }
        // Words in a string or a comment are only words.
        assert!(
            codes("a::before{content:\"url(https://x.example/)\"} /* url(https://x.example/) */")
                .is_empty()
        );
        // A comment does not end a url( it sits in: it is part of a bare address.
        assert_eq!(
            codes("a{background:url(/* */https://x.example/)}"),
            ["syntax"]
        );
    }

    #[test]
    fn every_problem_is_listed_with_its_line() {
        let css = "@import 'a.css';\na{background:url(https://x.example/1.png)}\nb{background:url(https://x.example/2.png)}";
        let r = check(css, &[]).unwrap_err();
        assert_eq!(
            r.iter().map(|r| (r.line, r.code)).collect::<Vec<_>>(),
            [(1, "import"), (2, "url"), (3, "url")]
        );
        // A long list is cut short, and says so.
        let many: String = (0..20)
            .map(|i| format!("a{{background:url(https://x.example/{i}.png)}}\n"))
            .collect();
        let r = check(&many, &[]).unwrap_err();
        assert_eq!(r.len(), LISTED + 1);
        assert_eq!(
            r[LISTED].to_string(),
            "And 12 more like these. Fix those too."
        );
        // An address is shown short.
        let long = format!("a{{background:url(https://x.example/{})}}", "p".repeat(200));
        let r = check(&long, &[]).unwrap_err();
        assert!(r[0].message.chars().count() < 220, "{}", r[0].message);
    }

    #[test]
    fn a_comment_marks_fonts_to_load_early() {
        let have = fonts(&["a.woff2", "b.woff2", "c.woff2"]);
        let css = "/* preload: fonts/a.woff2 */\n/* Preload: fonts/b.woff2, fonts/a.woff2 */\n@font-face{src:url(fonts/a.woff2)}";
        let found = check(css, &have).unwrap();
        assert_eq!(found.preload, ["a.woff2", "b.woff2"]);
        assert_eq!(found.fonts, ["a.woff2"]);
        // Other comments are comments.
        assert!(
            check("/* preloading is nice */", &have)
                .unwrap()
                .preload
                .is_empty()
        );
        let r = check("/* preload: fonts/z.woff2 */", &have).unwrap_err();
        assert_eq!(
            r[0].to_string(),
            "Line 1: the preload note names fonts/z.woff2, which is not one of the fonts uploaded."
        );
        let r = check(
            "/* preload: fonts/a.woff2 fonts/b.woff2 fonts/c.woff2 */",
            &have,
        )
        .unwrap_err();
        assert_eq!(
            r[0].to_string(),
            "The stylesheet marks 3 fonts to load early. Mark two at most."
        );
    }

    #[test]
    fn font_names() {
        for ok in [
            "Archivo-Variable.woff2",
            "a.woff2",
            "DM_Mono.500.woff2",
            "0.woff2",
        ] {
            assert!(font_name_ok(ok), "{ok}");
        }
        let long = format!("{}.woff2", "a".repeat(59));
        for bad in [
            "",
            ".woff2",
            "a.woff",
            "a.WOFF2",
            "a b.woff2",
            "../a.woff2",
            "fonts/a.woff2",
            "-a.woff2",
            ".a.woff2",
            "a.woff2 ",
            "é.woff2",
            long.as_str(),
        ] {
            assert!(!font_name_ok(bad), "{bad}");
        }
        assert!(font_name_ok(&format!("{}.woff2", "a".repeat(58))));
    }
}
