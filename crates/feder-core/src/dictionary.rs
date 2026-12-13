//! Local vocabulary terms passed to local cleanup models (`terms` field in federfine JSON).
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{collections::BTreeSet, fs, path::Path};

pub const MAX_TERMS: usize = 500;
pub const MAX_TERM_LEN: usize = 128;

pub fn suggestions() -> Vec<String> {
    vec![
        "Feder".into(),
        "Sol".into(),
        "merge".into(),
        "Wayland".into(),
        "Tauri".into(),
    ]
}

pub fn normalize(terms: &[String]) -> Result<Vec<String>> {
    ensure!(
        terms.len() <= MAX_TERMS,
        "Dictionary supports at most {MAX_TERMS} terms."
    );
    let mut unique = BTreeSet::new();
    for raw in terms {
        let trimmed = raw.trim();
        ensure!(!trimmed.is_empty(), "Remove empty dictionary entries.");
        ensure!(
            trimmed.len() <= MAX_TERM_LEN,
            "Shorten dictionary term \"{trimmed}\" (max {MAX_TERM_LEN} bytes)."
        );
        ensure!(
            !trimmed.contains('\n') && !trimmed.contains('\r'),
            "Keep each dictionary term on a single line."
        );
        unique.insert(trimmed.to_string());
    }
    Ok(unique.into_iter().collect())
}

#[derive(Deserialize)]
struct LegacyRule {
    replacement: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum StoredDictionary {
    Terms(Vec<String>),
    Legacy(Vec<LegacyRule>),
}

pub fn load(path: &Path) -> Result<Vec<String>> {
    match fs::read(path) {
        Ok(bytes) => {
            ensure!(
                bytes.len() <= 256 * 1024,
                "dictionary file exceeds size limit"
            );
            let parsed: StoredDictionary =
                serde_json::from_slice(&bytes).context("read dictionary")?;
            let terms = match parsed {
                StoredDictionary::Terms(terms) => terms,
                StoredDictionary::Legacy(rules) => rules
                    .into_iter()
                    .map(|r| r.replacement.trim().to_string())
                    .filter(|t| !t.is_empty())
                    .collect(),
            };
            normalize(&terms)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error).context("read dictionary"),
    }
}

pub fn save(path: &Path, terms: &[String]) -> Result<()> {
    let normalized = normalize(terms)?;
    crate::settings::save_json(path, &serde_json::to_vec_pretty(&normalized)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terms_roundtrip_dedup_and_migrate_legacy_rules() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dictionary.json");

        // Missing file returns empty list.
        assert!(load(&path).unwrap().is_empty());

        // Legacy Rule format migrates automatically to unique sorted replacement terms.
        let legacy = serde_json::json!([
            { "heard": "soul", "replacement": "Sol", "examples": "GPT 6.2 Soul" },
            { "heard": "merche", "replacement": "merge", "examples": "git merche" }
        ]);
        fs::write(&path, legacy.to_string()).unwrap();
        assert_eq!(load(&path).unwrap(), vec!["Sol", "merge"]);

        // Save deduplicates, trims, and sorts.
        save(
            &path,
            &[" Wayland ".into(), "Feder".into(), "Wayland".into()],
        )
        .unwrap();
        assert_eq!(load(&path).unwrap(), vec!["Feder", "Wayland"]);

        // Empty or multiline terms are rejected.
        assert!(save(&path, &["".into()]).is_err());
        assert!(save(&path, &["foo\nbar".into()]).is_err());
    }
}
