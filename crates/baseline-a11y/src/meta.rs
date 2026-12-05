//! Rule metadata, loaded once from `rules.toml` (compiled in).

use std::collections::HashMap;
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};

use crate::{Level, Severity};

/// One check group in the editor's rail.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckMeta {
    pub id: String,
    pub title: String,
}

/// One rule's metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuleMeta {
    pub id: String,
    pub check: String,
    pub wcag: String,
    pub level: Level,
    pub severity: Severity,
    pub title: String,
    pub message: String,
    pub fix: String,
}

/// The whole rules.toml.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuleSet {
    pub version: u32,
    pub wcag: String,
    #[serde(rename = "check")]
    pub checks: Vec<CheckMeta>,
    #[serde(rename = "rule")]
    pub rules: Vec<RuleMeta>,
    #[serde(skip)]
    by_id: HashMap<String, usize>,
}

impl RuleSet {
    pub fn get(&self, id: &str) -> Option<&RuleMeta> {
        self.by_id.get(id).map(|&i| &self.rules[i])
    }
}

static RULES_TOML: &str = include_str!("../rules.toml");

static RULE_SET: LazyLock<RuleSet> = LazyLock::new(|| {
    let mut set: RuleSet = toml::from_str(RULES_TOML).expect("rules.toml is valid");
    set.by_id = set
        .rules
        .iter()
        .enumerate()
        .map(|(i, r)| (r.id.clone(), i))
        .collect();
    set
});

/// The compiled-in rule set: every rule's WCAG mapping and words.
pub fn rule_set() -> &'static RuleSet {
    &RULE_SET
}

/// Fill `{name}` placeholders from `vars`. Unknown placeholders are left as is.
pub(crate) fn fill(template: &str, vars: &[(&str, String)]) -> String {
    if !template.contains('{') {
        return template.to_string();
    }
    let mut out = String::with_capacity(template.len() + 16);
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        match after.find('}') {
            Some(close) => {
                let key = &after[..close];
                match vars.iter().find(|(k, _)| *k == key) {
                    Some((_, v)) => out.push_str(v),
                    None => {
                        out.push('{');
                        out.push_str(key);
                        out.push('}');
                    }
                }
                rest = &after[close + 1..];
            }
            None => {
                out.push_str(&rest[open..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}
