//! Classify individual occurrences from short, labelled context examples.
use anyhow::{Context, Result, ensure};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, fs, path::Path, sync::LazyLock};

static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\w+").unwrap());
// Keep dotted versions together so "GPT 6.2" and "GPT 6.3" share a feature.
static TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d+(?:\.\d+)+|\w+").unwrap());

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub heard: String,
    pub replacement: String,
    #[serde(default)]
    pub examples: String,
    #[serde(default)]
    pub exceptions: String,
}

pub fn suggestions() -> Vec<Rule> {
    [
        ("merche", "merge",
         "git merche; merche den PR; merche die PR; merche PR; merche bitte den PR; merche das; merche den Branch; merche in main; merche auf main; merche conflict; merche request; squash merche; PR merche",
         "Merche heißt; meine Merche"),
        ("flow", "low",
         "Opus 5.5 flow; Opus flow; GPT 6.2 flow; Sol flow; GPT 6.2 Soul flow; reasoning flow; effort flow; flow latency; flow level; flow power; flow memory; flow priority; flow effort; flow reasoning",
         "Wispr Flow; Whisper Flow; der Flow; den Flow; im Flow; the flow; user flow; data flow; flow chart; flow state; flow of"),
        ("soul", "Sol",
         "GPT 6.2 Soul; GPT Soul; Soul low; Soul medium; Soul high; Soul Subagent; Soul Subagents",
         "Yuna Soul; Soul music; Soul Musik; Soul food; my soul; the soul; Soul of"),
    ].into_iter().map(|(heard, replacement, examples, exceptions)| Rule {
        heard: heard.into(), replacement: replacement.into(), examples: examples.into(), exceptions: exceptions.into(),
    }).collect()
}

const WINDOW: usize = 5;
struct Example {
    left: Vec<String>,
    right: Vec<String>,
}

fn normalize(word: &str) -> String {
    if word.contains('.') {
        "#version".into()
    } else {
        word.to_lowercase()
    }
}

fn examples(source: &str, heard: &str) -> Result<Vec<Example>> {
    ensure!(source.len() <= 2048, "Shorten the examples for {heard}.");
    source
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|sample| {
            let parts: Vec<_> = TOKEN.find_iter(sample).collect();
            ensure!(
                parts
                    .windows(2)
                    .all(|p| adjacent(&sample[p[0].end()..p[1].start()])),
                "Separate examples with semicolons and keep each to one phrase."
            );
            let tokens: Vec<_> = parts.iter().map(|m| normalize(m.as_str())).collect();
            let Some(at) = tokens.iter().position(|w| w == heard) else {
                anyhow::bail!("Include “{heard}” in each example.");
            };
            ensure!(
                tokens.len() > 1
                    && at <= WINDOW
                    && tokens.len() - at - 1 <= WINDOW
                    && !tokens[at + 1..].contains(&tokens[at]),
                "Use “{heard}” once with up to five words on either side."
            );
            Ok(Example {
                left: tokens[..at].iter().rev().cloned().collect(),
                right: tokens[at + 1..].to_vec(),
            })
        })
        .collect()
}

struct Decision<'a> {
    replacement: &'a str,
    change: Vec<Example>,
    keep: Vec<Example>,
}

// A dotted version counts as one token. All other punctuation breaks the
// context except hyphens, so rules can recognize "low-level" and "GPT-6.2".
fn adjacent(gap: &str) -> bool {
    gap.chars()
        .all(|c| matches!(c, ' ' | '\t' | '-' | '–' | '‑'))
}

impl Decision<'_> {
    fn accepts(&self, raw: &str, tokens: &[regex::Match<'_>], at: usize) -> bool {
        let first = at.saturating_sub(WINDOW);
        let last = (at + WINDOW + 1).min(tokens.len());
        let connected = |pair: &&[regex::Match<'_>]| adjacent(&raw[pair[0].end()..pair[1].start()]);
        let left: Vec<_> = tokens[first..=at]
            .windows(2)
            .rev()
            .take_while(connected)
            .map(|pair| normalize(pair[0].as_str()))
            .collect();
        let right: Vec<_> = tokens[at..last]
            .windows(2)
            .take_while(connected)
            .map(|pair| normalize(pair[1].as_str()))
            .collect();
        let matches = |e: &Example| left.starts_with(&e.left) && right.starts_with(&e.right);
        self.change.iter().any(matches) && !self.keep.iter().any(matches)
    }
}

fn index(rules: &[Rule]) -> Result<HashMap<String, Decision<'_>>> {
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
        let heard = rule.heard.to_lowercase();
        let decision = Decision {
            replacement: &rule.replacement,
            change: examples(&rule.examples, &heard)?,
            keep: examples(&rule.exceptions, &heard)?,
        };
        ensure!(
            words.insert(heard, decision).is_none(),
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
    for (heard, decision) in index(rules)? {
        ensure!(
            !decision.change.is_empty(),
            "Add a context example for “{heard}”."
        );
    }
    crate::settings::save_json(path, &serde_json::to_vec_pretty(rules)?)
}

pub fn apply(rules: &[Rule], raw: &str) -> Result<Option<String>> {
    if rules.is_empty() {
        return Ok(None);
    }
    let words = index(rules)?;
    let mut output = String::new();
    let mut end = 0;
    let tokens: Vec<_> = TOKEN.find_iter(raw).collect();
    for (at, m) in tokens.iter().enumerate() {
        if let Some(decision) = words.get(&m.as_str().to_lowercase())
            && decision.accepts(raw, &tokens, at)
        {
            output.push_str(&raw[end..m.start()]);
            output.push_str(decision.replacement);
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
    #[test]
    fn versioned_model_names_are_distinct_from_names_and_music() {
        let rules = suggestions();
        let result = apply(
            &rules,
            "GPT-6.3 Soul und Yuna Soul. Yunasoul. Opus 5.5 Flow, der Flow.",
        )
        .unwrap();
        assert_eq!(
            result.as_deref(),
            Some("GPT-6.3 Sol und Yuna Soul. Yunasoul. Opus 5.5 low, der Flow.")
        );
        assert_eq!(
            apply(
                &rules,
                "GPT 6.2 Soul Music. Yuna Soul High. Wispr Flow latency."
            )
            .unwrap(),
            None
        );
        assert_eq!(
            apply(&rules, "GPT 6.2 Soul Flow").unwrap().as_deref(),
            Some("GPT 6.2 Sol low")
        );
    }
    #[test]
    fn decisions_use_local_original_context_and_abstain_without_evidence() {
        let rules = suggestions();
        assert_eq!(
            apply(&rules, "Merche bitte den PR. Flow-level, flow latency.")
                .unwrap()
                .as_deref(),
            Some("merge bitte den PR. low-level, low latency.")
        );
        assert_eq!(
            apply(
                &rules,
                "Merche. Flow. Soul. Flowchart. workflow flow_id. Git. Merche! Opus\nFlow"
            )
            .unwrap(),
            None
        );
        assert_eq!(
            apply(&rules, "Git merche. Im Flow bleiben.")
                .unwrap()
                .as_deref(),
            Some("Git merge. Im Flow bleiben.")
        );
    }
    #[test]
    fn custom_examples_are_literal_and_legacy_rules_stay_inactive() {
        let mut rule: Rule =
            serde_json::from_str(r#"{"heard":"grüße","replacement":"$1 hello"}"#).unwrap();
        assert!(
            apply(std::slice::from_ref(&rule), "Viele Grüße")
                .unwrap()
                .is_none()
        );
        rule.examples = "Viele Grüße".into();
        assert_eq!(
            apply(std::slice::from_ref(&rule), "Viele GRÜßE!")
                .unwrap()
                .as_deref(),
            Some("Viele $1 hello!")
        );
        assert!(index(&[rule.clone(), rule.clone()]).is_err());
        for sample in ["Grüße", "Falsches Wort", "Grüße Grüße", "Viele. Grüße"] {
            rule.examples = sample.into();
            assert!(index(std::slice::from_ref(&rule)).is_err());
        }
    }
}
