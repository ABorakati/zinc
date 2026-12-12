//! Replacements: have the voice say a word or phrase differently ("et al." as "and
//! colleagues", "SARS-CoV-2" as "sars cov two"), in every document or one.
//!
//! Rules apply to the written text before mathematics and chemistry are spelled, in list
//! order, and the replacement text is spoken as typed.

use regex::Regex;
use serde::{Deserialize, Serialize};

/// One replacement rule, as kept in settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Replacement {
    /// What to look for: exact text, or a regular expression when `regex` is set.
    pub find: String,
    /// What the voice says instead (may be empty to skip the text).
    #[serde(default)]
    pub say: String,
    #[serde(default)]
    pub regex: bool,
    #[serde(default)]
    pub match_case: bool,
    /// Match exact text only as a whole word.
    #[serde(default = "default_true")]
    pub whole_word: bool,
}

fn default_true() -> bool {
    true
}

impl Replacement {
    /// An exact-text, whole-word, case-insensitive rule.
    pub fn exact(find: impl Into<String>, say: impl Into<String>) -> Self {
        Self {
            find: find.into(),
            say: say.into(),
            regex: false,
            match_case: false,
            whole_word: true,
        }
    }

    /// Compile the rule, or explain why it cannot be used.
    pub fn compile(&self) -> Result<CompiledReplacement, String> {
        if self.find.trim().is_empty() {
            return Err("The text to find is empty.".into());
        }
        let mut pattern = if self.regex {
            self.find.clone()
        } else {
            regex::escape(&self.find)
        };
        if !self.regex && self.whole_word {
            let starts_word = self.find.chars().next().is_some_and(char::is_alphanumeric);
            let ends_word = self.find.chars().last().is_some_and(char::is_alphanumeric);
            if starts_word {
                pattern = format!(r"\b{pattern}");
            }
            if ends_word {
                pattern = format!(r"{pattern}\b");
            }
        }
        if !self.match_case {
            pattern = format!("(?i){pattern}");
        }
        let re = regex::RegexBuilder::new(&pattern)
            .size_limit(1 << 20)
            .build()
            .map_err(|e| format!("Not a valid pattern: {e}"))?;
        if re.is_match("") {
            return Err("The pattern matches empty text.".into());
        }
        Ok(CompiledReplacement {
            re,
            say: self.say.clone(),
            expand: self.regex,
        })
    }
}

/// A rule ready to run.
#[derive(Debug, Clone)]
pub struct CompiledReplacement {
    re: Regex,
    say: String,
    /// Expand `$1` group references in `say` (regular-expression rules only).
    expand: bool,
}

/// A match of a rule in a text: the byte range and the words to say instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Hit {
    pub start: usize,
    pub end: usize,
    pub say: String,
}

impl CompiledReplacement {
    pub(crate) fn hits(&self, text: &str) -> Vec<Hit> {
        self.re
            .captures_iter(text)
            .filter_map(|caps| {
                let m = caps.get(0)?;
                let say = if self.expand {
                    let mut s = String::new();
                    caps.expand(&self.say, &mut s);
                    s
                } else {
                    self.say.clone()
                };
                Some(Hit {
                    start: m.start(),
                    end: m.end(),
                    say,
                })
            })
            .collect()
    }
}

/// Compile a list of rules, skipping the ones that do not compile.
pub fn compile_all(rules: &[Replacement]) -> Vec<CompiledReplacement> {
    rules.iter().filter_map(|r| r.compile().ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_rules_match_whole_words_without_case() {
        let r = Replacement::exact("et al.", "and colleagues").compile().unwrap();
        let hits = r.hits("Smith et al. showed; ET AL. too; petal.");
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].say, "and colleagues");
        let w = Replacement::exact("CI", "confidence interval").compile().unwrap();
        assert_eq!(w.hits("95% CI, CIRCLE").len(), 1);
    }

    #[test]
    fn regex_rules_expand_groups() {
        let r = Replacement {
            find: r"Fig\. (\d+)".into(),
            say: "Figure $1".into(),
            regex: true,
            match_case: true,
            whole_word: false,
        };
        let c = r.compile().unwrap();
        assert_eq!(c.hits("see Fig. 3 here")[0].say, "Figure 3");
    }

    #[test]
    fn bad_rules_are_reported() {
        assert!(Replacement::exact("", "x").compile().is_err());
        let bad = Replacement {
            find: "(".into(),
            say: String::new(),
            regex: true,
            match_case: false,
            whole_word: false,
        };
        assert!(bad.compile().is_err());
        let empty = Replacement {
            find: "a*".into(),
            say: String::new(),
            regex: true,
            match_case: false,
            whole_word: false,
        };
        assert!(empty.compile().is_err());
    }
}
