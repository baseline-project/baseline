//! The two small languages SCIM sends: list filters (`userName eq "sam@portalder.gov"`) and
//! PATCH paths (`emails[type eq "work"].value`, `members[value eq "…"]`,
//! `urn:ietf:params:scim:schemas:extension:enterprise:2.0:User:department`).
//!
//! Only what identity providers send is understood: one `eq` comparison in a filter, and an
//! attribute, an optional `[attr eq value]` and an optional sub-attribute in a path. Attribute
//! names are matched without regard to case, as RFC 7643 §2.1 says.
use super::ScimError;
use serde_json::Value;

/// `attr eq value`.
#[derive(Clone, Debug, PartialEq)]
pub struct Eq {
    /// As sent, e.g. `userName`, `emails.value`.
    pub attr: String,
    pub value: Value,
}

impl Eq {
    /// The value as text, for comparing with a column: strings as they are, the rest as JSON.
    pub fn text(&self) -> String {
        match &self.value {
            Value::String(s) => s.clone(),
            v => v.to_string(),
        }
    }

    /// Whether `item` (one element of a multi-valued attribute) matches.
    pub fn matches(&self, item: &Value) -> bool {
        let Some(got) = get_ci(item, &self.attr) else {
            return false;
        };
        match (got, &self.value) {
            // "value" and "type" compare without case for strings, except ids: exact.
            (Value::String(a), Value::String(b)) => {
                if self.attr.eq_ignore_ascii_case("value") {
                    a == b
                } else {
                    a.eq_ignore_ascii_case(b)
                }
            }
            (Value::Bool(a), Value::String(b)) => b.eq_ignore_ascii_case(&a.to_string()),
            (a, b) => a == b,
        }
    }
}

/// The one answer to a filter Baseline can't use, whatever is wrong with it.
pub fn filter_error(s: &str) -> ScimError {
    ScimError::bad(
        "invalidFilter",
        format!(
            "Baseline can only look people up by userName, externalId or id, and groups by displayName, externalId or id, each with eq. It could not use the filter {}.",
            s.trim()
        ),
    )
}

/// Parses a list filter. Only `<attr> eq <value>` is supported.
pub fn parse_filter(s: &str) -> Result<Eq, ScimError> {
    let bad = || filter_error(s);
    let s = s.trim();
    let (attr, rest) = s.split_once(char::is_whitespace).ok_or_else(bad)?;
    let rest = rest.trim_start();
    let (op, value) = rest.split_once(char::is_whitespace).ok_or_else(bad)?;
    if !op.eq_ignore_ascii_case("eq") {
        return Err(bad());
    }
    let (value, tail) = literal(value.trim_start()).ok_or_else(bad)?;
    if !tail.trim().is_empty() || attr.is_empty() || !attr_ok(attr) {
        return Err(bad());
    }
    Ok(Eq {
        attr: attr.to_owned(),
        value,
    })
}

fn attr_ok(a: &str) -> bool {
    a.bytes()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-' | b'$' | b':'))
}

/// A comparison value at the start of `s`: a JSON string, `true`, `false`, `null` or a number.
/// Returns it and the rest.
fn literal(s: &str) -> Option<(Value, &str)> {
    if s.starts_with('"') {
        let mut escaped = false;
        for (i, c) in s.char_indices().skip(1) {
            match c {
                '\\' if !escaped => escaped = true,
                '"' if !escaped => {
                    let v: Value = serde_json::from_str(&s[..=i]).ok()?;
                    return Some((v, &s[i + 1..]));
                }
                _ => escaped = false,
            }
        }
        return None;
    }
    let end = s
        .find(|c: char| c.is_whitespace() || c == ']')
        .unwrap_or(s.len());
    let word = &s[..end];
    let v = match word.to_ascii_lowercase().as_str() {
        "true" => Value::Bool(true),
        "false" => Value::Bool(false),
        "null" => Value::Null,
        _ => Value::Number(word.parse::<serde_json::Number>().ok()?),
    };
    Some((v, &s[end..]))
}

/// A PATCH path: `attr`, `attr.sub`, `attr[filter]`, `attr[filter].sub`, any of them after a
/// schema URN.
#[derive(Clone, Debug, PartialEq)]
pub struct Path {
    /// The extension schema the attribute is in (`urn:…:enterprise:2.0:User`), if any. The
    /// core schemas are dropped: their attributes sit at the top level.
    pub schema: Option<String>,
    pub attr: String,
    pub filter: Option<Eq>,
    pub sub: Option<String>,
}

pub const CORE_USER: &str = "urn:ietf:params:scim:schemas:core:2.0:User";
pub const CORE_GROUP: &str = "urn:ietf:params:scim:schemas:core:2.0:Group";
pub const ENTERPRISE: &str = "urn:ietf:params:scim:schemas:extension:enterprise:2.0:User";

pub fn parse_path(s: &str) -> Result<Path, ScimError> {
    let bad = || {
        ScimError::bad(
            "invalidPath",
            format!("Baseline could not read the path {s}."),
        )
    };
    let s = s.trim();
    if s.is_empty() {
        return Err(bad());
    }
    // A URN prefix: everything up to the last ':' before any '['.
    let head_end = s.find('[').unwrap_or(s.len());
    let (schema, rest) = if s[..4.min(s.len())].eq_ignore_ascii_case("urn:") {
        let cut = s[..head_end].rfind(':').ok_or_else(bad)?;
        let urn = &s[..cut];
        let schema = if urn.eq_ignore_ascii_case(CORE_USER) || urn.eq_ignore_ascii_case(CORE_GROUP)
        {
            None
        } else {
            Some(urn.to_owned())
        };
        (schema, &s[cut + 1..])
    } else {
        (None, s)
    };
    let (attr, filter, after) = match rest.find('[') {
        Some(open) => {
            let close = rest.rfind(']').ok_or_else(bad)?;
            if close < open {
                return Err(bad());
            }
            let f = parse_filter(&rest[open + 1..close]).map_err(|_| {
                ScimError::bad(
                    "invalidPath",
                    format!("Baseline could not read the filter in {s}."),
                )
            })?;
            (&rest[..open], Some(f), &rest[close + 1..])
        }
        None => match rest.split_once('.') {
            Some((a, _)) => (a, None, &rest[a.len()..]),
            None => (rest, None, ""),
        },
    };
    let sub = match after.strip_prefix('.') {
        Some(sub) if !sub.is_empty() && attr_ok(sub) => Some(sub.to_owned()),
        Some(_) => return Err(bad()),
        None if after.is_empty() => None,
        None => return Err(bad()),
    };
    if attr.is_empty() || !attr_ok(attr) {
        return Err(bad());
    }
    Ok(Path {
        schema,
        attr: attr.to_owned(),
        filter,
        sub,
    })
}

/// The key in `obj` that names `attr`, ignoring case.
pub fn key_ci(obj: &serde_json::Map<String, Value>, attr: &str) -> Option<String> {
    obj.keys().find(|k| k.eq_ignore_ascii_case(attr)).cloned()
}

/// `v[attr]`, ignoring case; `attr` may be `a.b`.
pub fn get_ci<'v>(v: &'v Value, attr: &str) -> Option<&'v Value> {
    let mut cur = v;
    for part in attr.split('.') {
        let o = cur.as_object()?;
        let k = key_ci(o, part)?;
        cur = o.get(&k)?;
    }
    Some(cur)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn filters() {
        let f = parse_filter(r#"userName eq "sam.lee@portalder.gov""#).unwrap();
        assert_eq!(f.attr, "userName");
        assert_eq!(f.text(), "sam.lee@portalder.gov");
        let f = parse_filter(r#"externalId  EQ  "a\"b""#).unwrap();
        assert_eq!(f.text(), "a\"b");
        let f = parse_filter("active eq true").unwrap();
        assert_eq!(f.value, json!(true));
        for bad in [
            r#"userName co "x""#,
            r#"userName eq "x" and active eq true"#,
            "userName",
            r#"userName eq "x"#,
            r#"(userName eq "x")"#,
        ] {
            assert!(parse_filter(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn paths() {
        let p = parse_path("active").unwrap();
        assert_eq!((p.schema, p.attr.as_str(), p.sub), (None, "active", None));
        let p = parse_path("name.givenName").unwrap();
        assert_eq!(p.attr, "name");
        assert_eq!(p.sub.as_deref(), Some("givenName"));
        let p = parse_path(r#"emails[type eq "work"].value"#).unwrap();
        assert_eq!(p.attr, "emails");
        assert_eq!(p.filter.as_ref().unwrap().text(), "work");
        assert_eq!(p.sub.as_deref(), Some("value"));
        let p = parse_path(r#"members[value eq "0193-abc"]"#).unwrap();
        assert_eq!(p.attr, "members");
        assert!(p.sub.is_none());
        let p = parse_path(&format!("{ENTERPRISE}:department")).unwrap();
        assert_eq!(p.schema.as_deref(), Some(ENTERPRISE));
        assert_eq!(p.attr, "department");
        let p = parse_path(&format!("{ENTERPRISE}:manager.value")).unwrap();
        assert_eq!(p.attr, "manager");
        assert_eq!(p.sub.as_deref(), Some("value"));
        let p = parse_path(&format!("{CORE_USER}:userName")).unwrap();
        assert_eq!((p.schema, p.attr.as_str()), (None, "userName"));
        assert!(parse_path("emails[type eq").is_err());
        assert!(parse_path("").is_err());
    }

    #[test]
    fn element_matching() {
        let f = parse_filter(r#"type eq "Work""#).unwrap();
        assert!(f.matches(&json!({"type": "work", "value": "a@b.c"})));
        let f = parse_filter(r#"value eq "AbC""#).unwrap();
        assert!(!f.matches(&json!({"value": "abc"})));
        assert!(f.matches(&json!({"Value": "AbC"})));
    }
}
