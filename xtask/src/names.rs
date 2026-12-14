//! packaging/desktop/names.env: every user-facing name the desktop ships under, and the templates filled
//! from it (what scripts/desktop/render.sh does for the builder containers).

use anyhow::{Context, Result, bail};
use std::collections::HashMap;
use std::path::Path;

pub struct Names(HashMap<String, String>);

impl Names {
    pub fn load(root: &Path) -> Result<Self> {
        Self::load_with(root, false)
    }

    /// With `dev`, names.dev.env's values over names.env's, as a dev install has them.
    pub fn load_with(root: &Path, dev: bool) -> Result<Self> {
        let read = |name: &str| -> Result<HashMap<String, String>> {
            let path = root.join("packaging/desktop").join(name);
            let text = std::fs::read_to_string(&path)
                .with_context(|| format!("cannot read {}", path.display()))?;
            Ok(parse_env(&text))
        };
        let mut names = read("names.env")?;
        if dev {
            names.extend(read("names.dev.env")?);
        }
        Ok(Self(names))
    }

    pub fn get(&self, key: &str) -> &str {
        self.0.get(key).map(String::as_str).unwrap_or_default()
    }

    /// `template` with each @KEY@ filled from `extra`, then from these names; fails on one nothing fills.
    pub fn render(&self, template: &Path, extra: &[(&str, &str)]) -> Result<String> {
        let text = std::fs::read_to_string(template)
            .with_context(|| format!("cannot read {}", template.display()))?;
        let text = text.trim_end_matches('\n').to_string();
        let text = extra
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .chain(self.0.iter().map(|(k, v)| (k.clone(), v.clone())))
            .fold(text, |acc, (k, v)| acc.replace(&format!("@{k}@"), &v));
        if let Some(left) = placeholder(&text) {
            bail!("{} has no value for {left}", template.display());
        }
        Ok(text)
    }
}

fn placeholder(text: &str) -> Option<&str> {
    text.match_indices('@').find_map(|(i, _)| {
        let rest = &text[i + 1..];
        let end = rest.find('@')?;
        let key = &rest[..end];
        let ok = key.chars().next().is_some_and(|c| c.is_ascii_uppercase())
            && key
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
        ok.then(|| &text[i..i + end + 2])
    })
}

/// KEY=value lines; a value in double quotes loses them. Nothing is evaluated.
pub fn parse_env(text: &str) -> HashMap<String, String> {
    text.lines()
        .filter_map(|line| line.split_once('='))
        .filter(|(key, _)| {
            key.chars().next().is_some_and(|c| c.is_ascii_uppercase())
                && key
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        })
        .map(|(key, value)| {
            let value = value.trim();
            let value = value
                .strip_prefix('"')
                .and_then(|v| v.strip_suffix('"'))
                .unwrap_or(value);
            (key.to_string(), value.to_string())
        })
        .collect()
}
