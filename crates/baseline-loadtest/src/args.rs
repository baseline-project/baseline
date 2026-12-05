//! A small `--key value` / `--key=value` / `--flag` parser; no dependency.
use anyhow::{Context, bail};
use std::collections::HashMap;
use std::str::FromStr;

pub struct Args {
    values: HashMap<String, String>,
    flags: Vec<String>,
}

impl Args {
    /// `flags` lists the options that take no value.
    pub fn parse(raw: impl Iterator<Item = String>, flags: &[&str]) -> anyhow::Result<Self> {
        let mut values = HashMap::new();
        let mut seen_flags = Vec::new();
        let mut raw = raw.peekable();
        while let Some(arg) = raw.next() {
            let Some(name) = arg.strip_prefix("--") else {
                bail!("unexpected argument {arg:?}");
            };
            if let Some((k, v)) = name.split_once('=') {
                values.insert(k.to_owned(), v.to_owned());
            } else if flags.contains(&name) {
                seen_flags.push(name.to_owned());
            } else {
                let v = raw
                    .next()
                    .with_context(|| format!("--{name} needs a value"))?;
                values.insert(name.to_owned(), v);
            }
        }
        Ok(Self {
            values,
            flags: seen_flags,
        })
    }

    pub fn str(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }

    /// The option, else the environment variable, else nothing.
    pub fn str_or_env(&self, name: &str, env: &str) -> Option<String> {
        self.str(name)
            .map(str::to_owned)
            .or_else(|| std::env::var(env).ok().filter(|s| !s.is_empty()))
    }

    pub fn get<T: FromStr>(&self, name: &str, default: T) -> anyhow::Result<T>
    where
        T::Err: std::fmt::Display,
    {
        match self.str(name) {
            None => Ok(default),
            Some(s) => s
                .parse()
                .map_err(|e| anyhow::anyhow!("--{name} {s:?}: {e}")),
        }
    }

    pub fn flag(&self, name: &str) -> bool {
        self.flags.iter().any(|f| f == name)
    }

    /// Errors on options this command doesn't know, so typos don't pass silently.
    pub fn only(&self, known: &[&str]) -> anyhow::Result<()> {
        for k in self.values.keys().chain(self.flags.iter()) {
            if !known.contains(&k.as_str()) {
                bail!("unknown option --{k}");
            }
        }
        Ok(())
    }
}
