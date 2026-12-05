//! Addresses: normalising paths, slugs and URL patterns such as `/news/{year}/{title}`.

use chrono::{DateTime, Datelike, Utc};

/// Paths the application owns. Content may not take them.
const RESERVED: &[&str] = &[
    "/api",
    "/admin",
    "/healthz",
    "/assets",
    "/static",
    "/.well-known",
];

/// Lower-cases, trims, collapses slashes, drops a trailing slash and checks the characters:
/// lower case letters, digits, hyphens and slashes (C10). Returns a message when it can't.
pub fn normalise(input: &str) -> Result<String, String> {
    let s = input.trim().to_lowercase();
    let mut out = String::with_capacity(s.len() + 1);
    for seg in s.split('/').filter(|s| !s.is_empty()) {
        if seg == "." || seg == ".." {
            return Err("An address cannot contain . or .. segments.".into());
        }
        if !seg
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        {
            return Err(format!(
                "Use lower case letters, numbers and hyphens in an address (not \"{seg}\")."
            ));
        }
        out.push('/');
        out.push_str(seg);
    }
    if out.is_empty() {
        out.push('/');
    }
    if out.len() > 255 {
        return Err("An address can be up to 255 characters.".into());
    }
    if RESERVED
        .iter()
        .any(|r| out == *r || out.starts_with(&format!("{r}/")))
    {
        return Err(format!("{out} is reserved for Baseline itself."));
    }
    Ok(out)
}

/// A redirect source may also be a legacy address (with dots or underscores, like
/// `/old/page.html`), so it is normalised more loosely.
pub fn normalise_legacy(input: &str) -> Result<String, String> {
    let s = input.trim().to_lowercase();
    let s = s.split(['?', '#']).next().unwrap_or_default();
    let mut out = String::new();
    for seg in s.split('/').filter(|s| !s.is_empty()) {
        if seg == "." || seg == ".." {
            return Err("An address cannot contain . or .. segments.".into());
        }
        if !seg
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"-._".contains(&c))
        {
            return Err(format!("\"{seg}\" has characters an address cannot use."));
        }
        out.push('/');
        out.push_str(seg);
    }
    if out.is_empty() {
        out.push('/');
    }
    Ok(out)
}

/// "Apply for a building permit" → "apply-for-a-building-permit".
pub fn slug(title: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for c in title.chars().flat_map(char::to_lowercase) {
        let c = match c {
            'à'..='å' => 'a',
            'ç' => 'c',
            'è'..='ë' => 'e',
            'ì'..='ï' => 'i',
            'ñ' => 'n',
            'ò'..='ö' | 'ø' => 'o',
            'ù'..='ü' => 'u',
            'ý' | 'ÿ' => 'y',
            c => c,
        };
        if c.is_ascii_alphanumeric() {
            if dash && !out.is_empty() {
                out.push('-');
            }
            dash = false;
            out.push(c);
        } else if c != '\'' && c != '’' {
            dash = true;
        }
    }
    out.truncate(80);
    let trimmed = out.trim_end_matches('-').len();
    out.truncate(trimmed);
    if out.is_empty() {
        out.push_str("untitled");
    }
    out
}

const TOKENS: &[&str] = &["title", "year", "month", "day", "type", "id"];

pub fn check_pattern(p: &str) -> Result<(), String> {
    if !p.starts_with('/') {
        return Err("A pattern starts with /.".into());
    }
    let mut rest = p;
    let mut has_unique = false;
    while let Some(i) = rest.find('{') {
        let end = rest[i..]
            .find('}')
            .ok_or("A { in the pattern is not closed.")?;
        let token = &rest[i + 1..i + end];
        if !TOKENS.contains(&token) {
            return Err(format!(
                "{{{token}}} is not a pattern token. Use {}.",
                TOKENS
                    .iter()
                    .map(|t| format!("{{{t}}}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        has_unique |= token == "title" || token == "id";
        rest = &rest[i + end + 1..];
    }
    if !has_unique {
        return Err("A pattern needs {title} or {id}.".into());
    }
    let sample = expand(p, "x", "page", uuid::Uuid::nil(), Utc::now());
    normalise(&sample).map(|_| ())
}

/// Fills in a pattern. The result still goes through [`normalise`].
pub fn expand(
    pattern: &str,
    title: &str,
    type_name: &str,
    id: uuid::Uuid,
    at: DateTime<Utc>,
) -> String {
    pattern
        .replace("{title}", &slug(title))
        .replace("{year}", &format!("{:04}", at.year()))
        .replace("{month}", &format!("{:02}", at.month()))
        .replace("{day}", &format!("{:02}", at.day()))
        .replace("{type}", &type_name.replace('_', "-"))
        .replace("{id}", &id.simple().to_string()[..12])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalises() {
        assert_eq!(
            normalise(" /Services//Building-Permit/ ").unwrap(),
            "/services/building-permit"
        );
        assert_eq!(normalise("services").unwrap(), "/services");
        assert_eq!(normalise("/").unwrap(), "/");
        assert!(normalise("/a b").is_err());
        assert!(normalise("/api/v1/x").is_err());
        assert!(normalise("/../etc").is_err());
        assert_eq!(
            normalise_legacy("/Old/Page.html?x=1").unwrap(),
            "/old/page.html"
        );
    }

    #[test]
    fn slugs_and_patterns() {
        assert_eq!(
            slug("Apply for a building permit"),
            "apply-for-a-building-permit"
        );
        assert_eq!(
            slug("Board of Health meeting, January 8"),
            "board-of-health-meeting-january-8"
        );
        assert_eq!(slug("Café's menu!"), "cafes-menu");
        assert_eq!(slug("!!!"), "untitled");
        assert!(check_pattern("/news/{year}/{title}").is_ok());
        assert!(check_pattern("/news/{year}").is_err());
        assert!(check_pattern("/news/{slug}").is_err());
        let at = chrono::DateTime::parse_from_rfc3339("2026-12-04T10:00:00Z")
            .unwrap()
            .to_utc();
        assert_eq!(
            expand(
                "/news/{year}/{title}",
                "Winter parking ban",
                "news",
                uuid::Uuid::nil(),
                at
            ),
            "/news/2026/winter-parking-ban"
        );
    }
}
