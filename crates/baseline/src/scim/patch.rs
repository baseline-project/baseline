//! PATCH (RFC 7644 §3.5.2) on a resource held as JSON, the way Entra ID and Okta send it.
//!
//! The quirks this takes as they come:
//! - `op` in any case (`Replace`, `add`);
//! - no `path`, with an object of attributes as `value`, whose keys may themselves be paths
//!   (`{"name.givenName": "Sam"}`) or carry a schema URN;
//! - Entra's booleans as strings (`"False"`), read where the attribute is used (`super::truthy`);
//! - Entra's `remove` of `members` with the members in `value` instead of a filter in the path;
//! - `add` to `emails[type eq "work"].value` when there is no work email yet: one is made.
use super::ScimError;
use super::filter::{self, Path, key_ci};
use serde_json::{Map, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Add,
    Replace,
    Remove,
}

#[derive(Clone, Debug)]
pub struct Op {
    pub kind: Kind,
    pub path: Option<Path>,
    pub value: Option<Value>,
}

/// The operations of a PatchOp body.
pub fn parse(body: &Value) -> Result<Vec<Op>, ScimError> {
    let ops = body
        .as_object()
        .and_then(|o| key_ci(o, "Operations").and_then(|k| o.get(&k)))
        .and_then(Value::as_array)
        .ok_or_else(|| {
            ScimError::bad(
                "invalidSyntax",
                "A PATCH needs an Operations list (urn:ietf:params:scim:api:messages:2.0:PatchOp).",
            )
        })?;
    let mut out = Vec::with_capacity(ops.len());
    for o in ops {
        let get = |k: &str| {
            o.as_object()
                .and_then(|m| key_ci(m, k).and_then(|k| m.get(&k)))
        };
        let kind = match get("op")
            .and_then(Value::as_str)
            .map(str::to_ascii_lowercase)
        {
            Some(k) if k == "add" => Kind::Add,
            Some(k) if k == "replace" => Kind::Replace,
            Some(k) if k == "remove" => Kind::Remove,
            _ => {
                return Err(ScimError::bad(
                    "invalidSyntax",
                    "Each operation's op is add, replace or remove.",
                ));
            }
        };
        let path = match get("path").and_then(Value::as_str) {
            Some(p) if !p.trim().is_empty() => Some(filter::parse_path(p)?),
            _ => None,
        };
        let value = get("value").cloned();
        if kind == Kind::Remove && path.is_none() {
            return Err(ScimError::bad(
                "noTarget",
                "A remove operation needs a path.",
            ));
        }
        if kind != Kind::Remove && value.is_none() {
            return Err(ScimError::bad(
                "invalidValue",
                "An add or replace operation needs a value.",
            ));
        }
        out.push(Op { kind, path, value });
    }
    Ok(out)
}

/// Attributes a client may not set: they are the server's.
const READ_ONLY: &[&str] = &["id", "meta", "schemas"];

/// Applies `op` to `doc` (a resource object).
pub fn apply(doc: &mut Value, op: &Op) -> Result<(), ScimError> {
    match &op.path {
        Some(p) => apply_at(doc, op.kind, p, op.value.as_ref()),
        None => {
            let Some(Value::Object(attrs)) = &op.value else {
                return Err(ScimError::bad(
                    "invalidValue",
                    "Without a path, the value is an object of attributes.",
                ));
            };
            for (k, v) in attrs {
                if READ_ONLY.iter().any(|r| r.eq_ignore_ascii_case(k)) {
                    continue;
                }
                // A schema URN as the key with an object: that extension's attributes.
                if let Value::Object(ext) = v
                    && is_schema(k)
                {
                    for (ek, ev) in ext {
                        let p = filter::parse_path(&format!("{k}:{ek}"))?;
                        apply_at(doc, op.kind, &p, Some(ev))?;
                    }
                    continue;
                }
                let p = filter::parse_path(k)?;
                apply_at(doc, op.kind, &p, Some(v))?;
            }
            Ok(())
        }
    }
}

/// Whether `key` names a whole schema (`urn:…:enterprise:2.0:User`) rather than one of its
/// attributes (`urn:…:enterprise:2.0:User:department`).
fn is_schema(key: &str) -> bool {
    [filter::ENTERPRISE, filter::CORE_USER, filter::CORE_GROUP]
        .iter()
        .any(|s| s.eq_ignore_ascii_case(key))
}

fn container<'d>(doc: &'d mut Value, p: &Path, create: bool) -> Option<&'d mut Map<String, Value>> {
    let root = doc.as_object_mut()?;
    match &p.schema {
        None => Some(root),
        Some(urn) => {
            let key = key_ci(root, urn).unwrap_or_else(|| urn.clone());
            if !root.contains_key(&key) {
                if !create {
                    return None;
                }
                root.insert(key.clone(), Value::Object(Map::new()));
            }
            root.get_mut(&key)?.as_object_mut()
        }
    }
}

/// The identity of an element of a multi-valued attribute, for de-duplicating on add.
fn element_key(v: &Value) -> Value {
    v.get("value").cloned().unwrap_or_else(|| v.clone())
}

fn merge(into: &mut Value, from: &Value) {
    match (into, from) {
        (Value::Object(a), Value::Object(b)) => {
            for (k, v) in b {
                let key = key_ci(a, k).unwrap_or_else(|| k.clone());
                a.insert(key, v.clone());
            }
        }
        (a, b) => *a = b.clone(),
    }
}

fn apply_at(doc: &mut Value, kind: Kind, p: &Path, value: Option<&Value>) -> Result<(), ScimError> {
    if p.schema.is_none() && READ_ONLY.iter().any(|r| r.eq_ignore_ascii_case(&p.attr)) {
        return Err(ScimError::bad(
            "mutability",
            format!("{} is set by Baseline and cannot be changed.", p.attr),
        ));
    }
    let create = kind != Kind::Remove;
    let Some(obj) = container(doc, p, create) else {
        return Ok(()); // removing from an extension that isn't there
    };
    let key = key_ci(obj, &p.attr).unwrap_or_else(|| p.attr.clone());
    let value = value.cloned().unwrap_or(Value::Null);
    match (&p.filter, &p.sub) {
        (None, None) => match kind {
            Kind::Remove => match (obj.get_mut(&key), &value) {
                // Entra: remove members listed in value.
                (Some(Value::Array(items)), Value::Array(gone)) if !gone.is_empty() => {
                    let gone: Vec<Value> = gone.iter().map(element_key).collect();
                    items.retain(|i| !gone.contains(&element_key(i)));
                }
                _ => {
                    obj.remove(&key);
                }
            },
            Kind::Add => match (obj.get_mut(&key), value) {
                (Some(Value::Array(items)), Value::Array(more)) => {
                    for m in more {
                        if !items.iter().any(|i| element_key(i) == element_key(&m)) {
                            items.push(m);
                        }
                    }
                }
                (Some(Value::Array(items)), m @ Value::Object(_)) => {
                    if !items.iter().any(|i| element_key(i) == element_key(&m)) {
                        items.push(m);
                    }
                }
                (Some(existing @ Value::Object(_)), m @ Value::Object(_)) => merge(existing, &m),
                (_, v) => {
                    obj.insert(key, v);
                }
            },
            Kind::Replace => match (obj.get_mut(&key), value) {
                (Some(existing @ Value::Object(_)), m @ Value::Object(_)) => merge(existing, &m),
                (_, v) => {
                    obj.insert(key, v);
                }
            },
        },
        (None, Some(sub)) => {
            let entry = obj.entry(key).or_insert_with(|| Value::Object(Map::new()));
            let Some(inner) = entry.as_object_mut() else {
                return Err(ScimError::bad(
                    "invalidPath",
                    format!("{} has no sub-attributes.", p.attr),
                ));
            };
            let sk = key_ci(inner, sub).unwrap_or_else(|| sub.clone());
            if kind == Kind::Remove {
                inner.remove(&sk);
            } else {
                inner.insert(sk, value);
            }
        }
        (Some(f), sub) => {
            let entry = obj.entry(key).or_insert_with(|| Value::Array(vec![]));
            if !entry.is_array() {
                *entry = Value::Array(vec![]);
            }
            let items = entry.as_array_mut().expect("array");
            match (kind, sub) {
                (Kind::Remove, None) => items.retain(|i| !f.matches(i)),
                (Kind::Remove, Some(sub)) => {
                    for i in items.iter_mut().filter(|i| f.matches(i)) {
                        if let Some(o) = i.as_object_mut()
                            && let Some(k) = key_ci(o, sub)
                        {
                            o.remove(&k);
                        }
                    }
                }
                (_, None) => {
                    let mut hit = false;
                    for i in items.iter_mut().filter(|i| f.matches(i)) {
                        merge(i, &value);
                        hit = true;
                    }
                    if !hit {
                        let mut new = Map::new();
                        new.insert(f.attr.clone(), f.value.clone());
                        let mut new = Value::Object(new);
                        merge(&mut new, &value);
                        items.push(new);
                    }
                }
                (_, Some(sub)) => {
                    let mut hit = false;
                    for i in items.iter_mut().filter(|i| f.matches(i)) {
                        if let Some(o) = i.as_object_mut() {
                            let k = key_ci(o, sub).unwrap_or_else(|| sub.clone());
                            o.insert(k, value.clone());
                            hit = true;
                        }
                    }
                    if !hit {
                        let mut new = Map::new();
                        new.insert(f.attr.clone(), f.value.clone());
                        new.insert(sub.clone(), value);
                        items.push(Value::Object(new));
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn run(doc: Value, body: Value) -> Value {
        let mut doc = doc;
        for op in parse(&body).unwrap() {
            apply(&mut doc, &op).unwrap();
        }
        doc
    }

    #[test]
    fn entra_user_ops() {
        let doc = json!({"userName": "sam@portalder.gov", "active": true,
                          "emails": [{"type": "work", "value": "sam@portalder.gov", "primary": true}]});
        let out = run(
            doc,
            json!({"schemas": ["urn:ietf:params:scim:api:messages:2.0:PatchOp"], "Operations": [
                {"op": "Replace", "path": "active", "value": "False"},
                {"op": "Add", "path": "name.givenName", "value": "Sam"},
                {"op": "Replace", "path": "emails[type eq \"work\"].value", "value": "sam.lee@portalder.gov"},
                {"op": "Add", "path": "urn:ietf:params:scim:schemas:extension:enterprise:2.0:User:department", "value": "Parks"},
                {"op": "Add", "path": "phoneNumbers[type eq \"mobile\"].value", "value": "555-0100"},
            ]}),
        );
        assert_eq!(out["active"], json!("False"));
        assert_eq!(out["name"]["givenName"], json!("Sam"));
        assert_eq!(out["emails"][0]["value"], json!("sam.lee@portalder.gov"));
        assert_eq!(out["emails"].as_array().unwrap().len(), 1);
        assert_eq!(out[filter::ENTERPRISE]["department"], json!("Parks"));
        assert_eq!(
            out["phoneNumbers"][0],
            json!({"type": "mobile", "value": "555-0100"})
        );
    }

    #[test]
    fn okta_value_object_ops() {
        let out = run(
            json!({"userName": "a@b.org", "active": true, "name": {"givenName": "A", "familyName": "B"}}),
            json!({"Operations": [
                {"op": "replace", "value": {"active": false, "id": "ignored"}},
                {"op": "replace", "value": {"name.familyName": "Lee", "urn:ietf:params:scim:schemas:extension:enterprise:2.0:User": {"department": "Clerk"}}},
            ]}),
        );
        assert_eq!(out["active"], json!(false));
        assert_eq!(out["name"], json!({"givenName": "A", "familyName": "Lee"}));
        assert_eq!(out[filter::ENTERPRISE]["department"], json!("Clerk"));
        assert!(out.get("id").is_none());
    }

    #[test]
    fn member_ops() {
        let doc =
            json!({"displayName": "Web editors", "members": [{"value": "1"}, {"value": "2"}]});
        let out = run(
            doc.clone(),
            json!({"Operations": [
                {"op": "Add", "path": "members", "value": [{"value": "3"}, {"value": "1"}]},
                {"op": "Remove", "path": "members", "value": [{"value": "2"}]},
            ]}),
        );
        assert_eq!(out["members"], json!([{"value": "1"}, {"value": "3"}]));
        let out = run(
            doc.clone(),
            json!({"Operations": [{"op": "remove", "path": "members[value eq \"1\"]"}]}),
        );
        assert_eq!(out["members"], json!([{"value": "2"}]));
        let out = run(
            doc,
            json!({"Operations": [{"op": "remove", "path": "members"}]}),
        );
        assert!(out.get("members").is_none());
    }

    #[test]
    fn refusals() {
        assert!(parse(&json!({"Operations": [{"op": "move", "path": "a"}]})).is_err());
        assert!(parse(&json!({"Operations": [{"op": "remove"}]})).is_err());
        assert!(parse(&json!({"ops": []})).is_err());
        let mut doc = json!({});
        let ops =
            parse(&json!({"Operations": [{"op": "replace", "path": "id", "value": "x"}]})).unwrap();
        assert!(apply(&mut doc, &ops[0]).is_err());
    }
}
