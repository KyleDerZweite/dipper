//! Local whole-word replacements, applied once to each new transcript.
use anyhow::{Context, Result, ensure};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, fs, path::Path, sync::LazyLock};

static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\w+").unwrap());

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub heard: String,
    pub replacement: String,
}

fn index(rules: &[Rule]) -> Result<HashMap<String, &str>> {
    ensure!(rules.len() <= 500, "Use at most 500 dictionary entries.");
    let mut words = HashMap::new();
    for (i, rule) in rules.iter().enumerate() {
        ensure!(
            rule.heard.len() <= 128
                && WORD
                    .find(&rule.heard)
                    .is_some_and(|m| m.as_str() == rule.heard),
            "Entry {} needs one word without spaces or punctuation.",
            i + 1
        );
        ensure!(
            !rule.replacement.trim().is_empty()
                && rule.replacement.len() <= 256
                && !rule.replacement.contains(char::is_control),
            "Enter a short replacement for {}.",
            rule.heard
        );
        ensure!(
            words
                .insert(rule.heard.to_lowercase(), rule.replacement.as_str())
                .is_none(),
            "Use only one replacement for {}.",
            rule.heard
        );
    }
    Ok(words)
}

pub(crate) fn load(path: &Path) -> Result<Vec<Rule>> {
    match fs::read(path) {
        Ok(data) => {
            let rules: Vec<Rule> =
                serde_json::from_slice(&data).context("Cannot read dictionary.json")?;
            index(&rules)?;
            Ok(rules)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e).context("Cannot open dictionary.json"),
    }
}

pub(crate) fn save(path: &Path, rules: &[Rule]) -> Result<()> {
    index(rules)?;
    crate::settings::save_json(path, &serde_json::to_vec_pretty(rules)?)
}

pub(crate) fn apply(rules: &[Rule], raw: &str) -> Result<Option<String>> {
    if rules.is_empty() {
        return Ok(None);
    }
    let words = index(rules)?;
    let mut output = String::new();
    let mut end = 0;
    for m in WORD.find_iter(raw) {
        if let Some(replacement) = words.get(&m.as_str().to_lowercase()) {
            output.push_str(&raw[end..m.start()]);
            output.push_str(replacement);
            end = m.end();
            ensure!(
                output.len() + raw.len() - end <= 1024 * 1024,
                "Dictionary output exceeds the transcript limit."
            );
        }
    }
    if end == 0 {
        return Ok(None);
    }
    output.push_str(&raw[end..]);
    Ok((output != raw).then_some(output))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn rule(a: &str, b: &str) -> Rule {
        Rule {
            heard: a.into(),
            replacement: b.into(),
        }
    }

    #[test]
    fn only_whole_words_change_once_and_replacements_are_literal() {
        let rules = [
            rule("merche", "merge"),
            rule("flow", "low"),
            rule("soul", "sol"),
            rule("low", "LOW"),
            rule("grüße", "$1 hello"),
        ];
        assert_eq!(
            apply(&rules, "Merche, FLOW! Soul? workflow flow_id low.\nGRÜßE")
                .unwrap()
                .unwrap(),
            "merge, low! sol? workflow flow_id LOW.\n$1 hello"
        );
        assert_eq!(apply(&rules, "overflow").unwrap(), None);
        assert!(index(&[rule("flow", "low"), rule("Flow", "other")]).is_err());
        assert!(index(&[rule("two words", "value")]).is_err());
        assert!(index(&[rule("word", " ")]).is_err());
    }
}
