//! Regression guard: every canonical English UI message in `zn-i18n` must match the checked-in
//! `english_baseline.json` snapshot byte-for-byte (including capitals, punctuation, and `…`).
//!
//! Changing an existing English string therefore shows up explicitly in `english_baseline.json`
//! during code review instead of silently altering English users' UI.

use std::collections::BTreeMap;

use serde::Deserialize;
use zn_i18n::MSG_SPECS;

#[derive(Deserialize)]
struct BaselineFile {
    messages: BTreeMap<String, BaselineEntry>,
}

#[derive(Deserialize, Debug, PartialEq, Eq)]
#[serde(untagged)]
enum BaselineEntry {
    Plain(String),
    Plural { one: String, other: String },
}

#[test]
fn english_catalog_matches_checked_in_baseline() {
    let raw = include_str!("english_baseline.json");
    let baseline: BaselineFile =
        serde_json::from_str(raw).expect("english_baseline.json must parse as valid JSON");

    let mut actual: BTreeMap<String, BaselineEntry> = BTreeMap::new();
    for spec in MSG_SPECS {
        let entry = match spec.english_other {
            Some(other) => BaselineEntry::Plural {
                one: spec.english.to_owned(),
                other: other.to_owned(),
            },
            None => BaselineEntry::Plain(spec.english.to_owned()),
        };
        actual.insert(spec.key.to_owned(), entry);
    }

    let mut diffs = Vec::new();
    for (key, expected_val) in &baseline.messages {
        match actual.get(key) {
            None => diffs.push(format!("REMOVED key {key:?} (was {expected_val:?})")),
            Some(actual_val) if actual_val != expected_val => diffs.push(format!(
                "CHANGED key {key:?}:\n  baseline: {expected_val:?}\n  actual:   {actual_val:?}"
            )),
            _ => {}
        }
    }
    for (key, actual_val) in &actual {
        if !baseline.messages.contains_key(key) {
            diffs.push(format!("ADDED key {key:?} ({actual_val:?})"));
        }
    }

    assert!(
        diffs.is_empty(),
        "Canonical English UI catalog drifted from tests/english_baseline.json ({} difference(s)).\n\
         Restore the original English wording or update tests/english_baseline.json intentionally:\n{}",
        diffs.len(),
        diffs.join("\n")
    );
}
