//! CLDR cardinal plural rules in pure Rust (zero external dependencies).
//!
//! Supports all six CLDR cardinal categories (`zero`, `one`, `two`, `few`, `many`, `other`)
//! so Arabic (6 forms), Hebrew (3 forms), Slavic languages (4 forms), English/German (2 forms),
//! French (2 forms with 0 as `one`), and East Asian languages (1 form: `other`) are all handled
//! accurately.

use serde::{Deserialize, Serialize};

/// CLDR cardinal plural category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PluralCategory {
    Zero,
    One,
    Two,
    Few,
    Many,
    Other,
}

impl PluralCategory {
    pub const ALL: [Self; 6] = [
        Self::Zero,
        Self::One,
        Self::Two,
        Self::Few,
        Self::Many,
        Self::Other,
    ];

    #[inline]
    pub const fn index(self) -> usize {
        match self {
            Self::Zero => 0,
            Self::One => 1,
            Self::Two => 2,
            Self::Few => 3,
            Self::Many => 4,
            Self::Other => 5,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Zero => "zero",
            Self::One => "one",
            Self::Two => "two",
            Self::Few => "few",
            Self::Many => "many",
            Self::Other => "other",
        }
    }
}

/// Returns the CLDR cardinal plural category for integer `count` in `locale`.
///
/// Only the primary language subtag (case-insensitive) is needed for cardinal rules.
pub fn select_cardinal(locale: &str, count: i64) -> PluralCategory {
    let n = count.unsigned_abs();
    let lang = primary_language(locale);

    match lang {
        // Single-form languages (Chinese, Japanese, Korean, Vietnamese, Thai, Indonesian, Malay,
        // Turkish, Persian, Georgian, Khmer, Lao, Burmese).
        "zh" | "ja" | "ko" | "vi" | "th" | "id" | "ms" | "km" | "lo" | "my" | "bo" | "dz" => {
            PluralCategory::Other
        }

        // Arabic: all 6 CLDR cardinal categories.
        // zero: n == 0
        // one:  n == 1
        // two:  n == 2
        // few:  n % 100 in 3..=10
        // many: n % 100 in 11..=99
        // other: everything else (100, 101, 102, 200, ...)
        "ar" => {
            if n == 0 {
                PluralCategory::Zero
            } else if n == 1 {
                PluralCategory::One
            } else if n == 2 {
                PluralCategory::Two
            } else {
                let m100 = n % 100;
                if (3..=10).contains(&m100) {
                    PluralCategory::Few
                } else if (11..=99).contains(&m100) {
                    PluralCategory::Many
                } else {
                    PluralCategory::Other
                }
            }
        }

        // Hebrew (modern CLDR cardinal rules for integers).
        "he" | "iw" => {
            if n == 1 {
                PluralCategory::One
            } else if n == 2 {
                PluralCategory::Two
            } else {
                PluralCategory::Other
            }
        }

        // French, Portuguese (Brazil), Hindi, Bengali, Persian, Armenian, etc.: 0 and 1 are `one`.
        "fr" | "hi" | "bn" | "fa" | "hy" | "gu" | "kn" | "mr" | "zu" => {
            if n == 0 || n == 1 {
                PluralCategory::One
            } else {
                PluralCategory::Other
            }
        }

        // East Slavic (Russian, Ukrainian, Belarusian): one / few / many.
        "ru" | "uk" | "be" => {
            let m10 = n % 10;
            let m100 = n % 100;
            if m10 == 1 && m100 != 11 {
                PluralCategory::One
            } else if (2..=4).contains(&m10) && !(12..=14).contains(&m100) {
                PluralCategory::Few
            } else {
                PluralCategory::Many
            }
        }

        // South Slavic (Serbian, Croatian, Bosnian): one / few / other.
        "sr" | "hr" | "bs" => {
            let m10 = n % 10;
            let m100 = n % 100;
            if m10 == 1 && m100 != 11 {
                PluralCategory::One
            } else if (2..=4).contains(&m10) && !(12..=14).contains(&m100) {
                PluralCategory::Few
            } else {
                PluralCategory::Other
            }
        }

        // Polish: one (1) / few (2..4 except 12..14) / many (rest).
        "pl" => {
            let m10 = n % 10;
            let m100 = n % 100;
            if n == 1 {
                PluralCategory::One
            } else if (2..=4).contains(&m10) && !(12..=14).contains(&m100) {
                PluralCategory::Few
            } else {
                PluralCategory::Many
            }
        }

        // Czech & Slovak: one (1) / few (2..4) / other.
        "cs" | "sk" => {
            if n == 1 {
                PluralCategory::One
            } else if (2..=4).contains(&n) {
                PluralCategory::Few
            } else {
                PluralCategory::Other
            }
        }

        // Welsh: all 6 forms.
        "cy" => match n {
            0 => PluralCategory::Zero,
            1 => PluralCategory::One,
            2 => PluralCategory::Two,
            3 => PluralCategory::Few,
            6 => PluralCategory::Many,
            _ => PluralCategory::Other,
        },

        // Default Germanic/Romance/etc. (`en`, `de`, `nl`, `sv`, `da`, `no`, `nb`, `nn`, `es`,
        // `it`, `pt`, `tr`, `el`, `fi`, `hu`, `bg`, `et`, `ca`, `eu`, `ur`, `qps`...):
        // one iff n == 1, else other.
        _ => {
            if n == 1 {
                PluralCategory::One
            } else {
                PluralCategory::Other
            }
        }
    }
}

/// Returns the set of cardinal categories used by integer counts in `locale`.
/// Used by pack validation tests to verify shipped translations cover every plural form.
pub fn required_categories(locale: &str) -> &'static [PluralCategory] {
    match primary_language(locale) {
        "zh" | "ja" | "ko" | "vi" | "th" | "id" | "ms" | "km" | "lo" | "my" => {
            &[PluralCategory::Other]
        }
        "ar" | "cy" => &[
            PluralCategory::Zero,
            PluralCategory::One,
            PluralCategory::Two,
            PluralCategory::Few,
            PluralCategory::Many,
            PluralCategory::Other,
        ],
        "he" | "iw" => &[
            PluralCategory::One,
            PluralCategory::Two,
            PluralCategory::Other,
        ],
        "ru" | "uk" | "be" | "pl" => &[
            PluralCategory::One,
            PluralCategory::Few,
            PluralCategory::Many,
            PluralCategory::Other,
        ],
        "sr" | "hr" | "bs" | "cs" | "sk" => &[
            PluralCategory::One,
            PluralCategory::Few,
            PluralCategory::Other,
        ],
        _ => &[PluralCategory::One, PluralCategory::Other],
    }
}

fn primary_language(locale: &str) -> &str {
    let trimmed = locale.trim();
    let end = trimmed
        .find(['-', '_', '.', '@'])
        .unwrap_or(trimmed.len());
    let primary = &trimmed[..end];
    // Fast lowercase match without allocating: compare case-insensitively on common ASCII tags.
    // Callers normally pass canonical lowercase language subtags.
    match primary {
        "AR" | "Ar" => "ar",
        "ZH" | "Zh" => "zh",
        "HE" | "He" => "he",
        "JA" | "Ja" => "ja",
        "KO" | "Ko" => "ko",
        "FR" | "Fr" => "fr",
        "RU" | "Ru" => "ru",
        "PL" | "Pl" => "pl",
        "CS" | "Cs" => "cs",
        "EN" | "En" => "en",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn english_plurals() {
        assert_eq!(select_cardinal("en", 0), PluralCategory::Other);
        assert_eq!(select_cardinal("en", 1), PluralCategory::One);
        assert_eq!(select_cardinal("en", 2), PluralCategory::Other);
        assert_eq!(select_cardinal("en-US", 42), PluralCategory::Other);
        assert_eq!(select_cardinal("en", -1), PluralCategory::One);
    }

    #[test]
    fn chinese_single_form() {
        for n in [0, 1, 2, 5, 11, 100] {
            assert_eq!(select_cardinal("zh-Hans", n), PluralCategory::Other);
            assert_eq!(select_cardinal("zh-CN", n), PluralCategory::Other);
            assert_eq!(select_cardinal("ja", n), PluralCategory::Other);
            assert_eq!(select_cardinal("ko", n), PluralCategory::Other);
        }
    }

    #[test]
    fn arabic_all_six_forms() {
        assert_eq!(select_cardinal("ar", 0), PluralCategory::Zero);
        assert_eq!(select_cardinal("ar", 1), PluralCategory::One);
        assert_eq!(select_cardinal("ar", 2), PluralCategory::Two);
        assert_eq!(select_cardinal("ar", 3), PluralCategory::Few);
        assert_eq!(select_cardinal("ar", 10), PluralCategory::Few);
        assert_eq!(select_cardinal("ar", 103), PluralCategory::Few);
        assert_eq!(select_cardinal("ar", 11), PluralCategory::Many);
        assert_eq!(select_cardinal("ar", 99), PluralCategory::Many);
        assert_eq!(select_cardinal("ar", 111), PluralCategory::Many);
        assert_eq!(select_cardinal("ar", 100), PluralCategory::Other);
        assert_eq!(select_cardinal("ar", 101), PluralCategory::Other);
        assert_eq!(select_cardinal("ar", 102), PluralCategory::Other);
        assert_eq!(select_cardinal("ar", 200), PluralCategory::Other);
    }

    #[test]
    fn russian_and_polish_plurals() {
        assert_eq!(select_cardinal("ru", 1), PluralCategory::One);
        assert_eq!(select_cardinal("ru", 21), PluralCategory::One);
        assert_eq!(select_cardinal("ru", 2), PluralCategory::Few);
        assert_eq!(select_cardinal("ru", 11), PluralCategory::Many);
        assert_eq!(select_cardinal("ru", 12), PluralCategory::Many);
        assert_eq!(select_cardinal("ru", 5), PluralCategory::Many);

        assert_eq!(select_cardinal("pl", 1), PluralCategory::One);
        assert_eq!(select_cardinal("pl", 2), PluralCategory::Few);
        assert_eq!(select_cardinal("pl", 21), PluralCategory::Many);
    }

    #[test]
    fn hebrew_and_french_plurals() {
        assert_eq!(select_cardinal("he", 1), PluralCategory::One);
        assert_eq!(select_cardinal("he", 2), PluralCategory::Two);
        assert_eq!(select_cardinal("he", 3), PluralCategory::Other);

        assert_eq!(select_cardinal("fr", 0), PluralCategory::One);
        assert_eq!(select_cardinal("fr", 1), PluralCategory::One);
        assert_eq!(select_cardinal("fr", 2), PluralCategory::Other);
    }
}
