//! Translated labels for the bibliographic schema (item types, fields and
//! creator types).
//!
//! The translations in `locales/*.json` are Zinc's own work, published under
//! the crate's MIT OR Apache-2.0 licence. Each file is embedded in the binary
//! as raw text but is only parsed the first time that locale is asked for, so
//! the default `en-US` path (served straight from [`crate::schema::get_schema`])
//! never parses a single extra byte.
//!
//! Locale tags are matched loosely: case and `_`/`-` do not matter, POSIX
//! suffixes such as `.UTF-8` are ignored, a regional variant falls back to its
//! language (`fr-CA` → `fr`, `pt-PT` → `pt-BR`), Chinese scripts map to their
//! usual regions (`zh-Hans` → `zh-CN`, `zh-Hant` → `zh-TW`), and anything
//! unknown falls back to `en-US`. A label missing from a translation also
//! falls back to the `en-US` label.

use std::collections::HashMap;
use std::sync::OnceLock;

use serde::Deserialize;

use crate::schema::{ZoteroSchema, get_schema};

/// The locale the embedded `schema.json` is written in, and the final fallback.
pub const DEFAULT_LOCALE: &str = "en-US";

macro_rules! locale_packs {
    ($($tag:literal),+ $(,)?) => {
        [$(($tag, include_str!(concat!("../locales/", $tag, ".json")))),+]
    };
}

/// Translation packs: `(tag, raw JSON)`. Parsed lazily, one locale at a time.
const PACKS: [(&str, &str); PACK_COUNT] = locale_packs!(
    "en-GB", "de", "fr", "es", "it", "pt-BR", "nl", "sv", "pl", "ru", "tr", "ar", "he", "ja",
    "zh-CN", "zh-TW", "ko",
);
const PACK_COUNT: usize = 17;

/// Every supported locale, `en-US` first, then the packs in `PACKS` order.
static SUPPORTED: [&str; PACK_COUNT + 1] = [
    DEFAULT_LOCALE,
    "en-GB",
    "de",
    "fr",
    "es",
    "it",
    "pt-BR",
    "nl",
    "sv",
    "pl",
    "ru",
    "tr",
    "ar",
    "he",
    "ja",
    "zh-CN",
    "zh-TW",
    "ko",
];

/// English regions that conventionally use British spelling.
const BRITISH_ENGLISH_REGIONS: &[&str] = &[
    "gb", "uk", "ie", "au", "nz", "za", "in", "mt", "cy", "gi", "im", "je", "gg",
];

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LocaleTable {
    item_types: HashMap<String, String>,
    fields: HashMap<String, String>,
    creator_types: HashMap<String, String>,
}

static TABLES: [OnceLock<LocaleTable>; PACK_COUNT] = [const { OnceLock::new() }; PACK_COUNT];

/// Returns the parsed translation pack at `index`, parsing it on first use.
fn table(index: usize) -> &'static LocaleTable {
    #[cfg(test)]
    probe::TABLE_ACCESSES.with(|c| c.set(c.get() + 1));
    TABLES[index].get_or_init(|| {
        // A broken pack degrades to English labels instead of crashing the UI;
        // the unit tests below guarantee every shipped pack parses.
        serde_json::from_str(PACKS[index].1).unwrap_or_default()
    })
}

/// English item type and creator type labels, indexed from the already cached
/// `en-US` schema (field labels live in `ZoteroSchema::field_labels`).
struct EnglishLabels {
    item_types: HashMap<&'static str, &'static str>,
    creator_types: HashMap<&'static str, &'static str>,
}

fn english() -> &'static EnglishLabels {
    static ENGLISH: OnceLock<EnglishLabels> = OnceLock::new();
    ENGLISH.get_or_init(|| {
        let schema = get_schema();
        let mut item_types = HashMap::with_capacity(schema.item_types.len());
        let mut creator_types = HashMap::new();
        for t in &schema.item_types {
            item_types.insert(t.item_type.as_str(), t.label.as_str());
            for c in &t.creator_types {
                creator_types.insert(c.creator_type.as_str(), c.label.as_str());
            }
        }
        EnglishLabels {
            item_types,
            creator_types,
        }
    })
}

/// Last-resort label for a key no locale knows: `fooBar` → `Foo Bar`.
fn humanize(key: &str) -> String {
    let mut out = String::with_capacity(key.len() + 4);
    let mut prev_lower = false;
    for (i, ch) in key.chars().enumerate() {
        if i == 0 {
            out.extend(ch.to_uppercase());
        } else {
            if ch.is_uppercase() && prev_lower {
                out.push(' ');
            }
            out.push(ch);
        }
        prev_lower = ch.is_lowercase() || ch.is_ascii_digit();
    }
    out
}

/// All locales with schema labels, `en-US` first.
pub fn supported_locales() -> &'static [&'static str] {
    &SUPPORTED
}

/// Maps any BCP-47 or POSIX locale tag to the best supported locale.
///
/// Never fails: unknown or empty tags resolve to [`DEFAULT_LOCALE`].
pub fn resolve_locale(tag: &str) -> &'static str {
    match pack_index(tag) {
        Some(i) => PACKS[i].0,
        None => DEFAULT_LOCALE,
    }
}

/// Whether the resolved locale is written right to left (Arabic, Hebrew).
pub fn is_rtl(locale: &str) -> bool {
    matches!(resolve_locale(locale), "ar" | "he")
}

/// Index into `PACKS` for `tag`, or `None` when it resolves to `en-US`.
fn pack_index(tag: &str) -> Option<usize> {
    // Drop POSIX charset and modifier suffixes (`fr_FR.UTF-8@euro`).
    let tag = tag.split(['.', '@']).next().unwrap_or("").trim();
    if tag.is_empty() {
        return None;
    }
    let norm = tag.replace('_', "-").to_ascii_lowercase();
    let find = |want: &str| PACKS.iter().position(|(t, _)| t.eq_ignore_ascii_case(want));

    if let Some(i) = find(&norm) {
        return Some(i);
    }

    let mut subtags = norm.split('-').filter(|s| !s.is_empty());
    let language = match subtags.next()? {
        "iw" => "he", // legacy ISO 639 code for Hebrew
        other => other,
    };
    let rest: Vec<&str> = subtags.collect();
    let script = rest
        .iter()
        .copied()
        .find(|s| s.len() == 4 && s.bytes().all(|b| b.is_ascii_alphabetic()));
    let region = rest.iter().copied().find(|s| {
        (s.len() == 2 && s.bytes().all(|b| b.is_ascii_alphabetic()))
            || (s.len() == 3 && s.bytes().all(|b| b.is_ascii_digit()))
    });

    let target = match language {
        "zh" => match (script, region) {
            (Some("hant"), _) => "zh-TW",
            (Some("hans"), _) => "zh-CN",
            (_, Some("tw" | "hk" | "mo")) => "zh-TW",
            _ => "zh-CN",
        },
        "en" => match region {
            Some(r) if BRITISH_ENGLISH_REGIONS.contains(&r) => "en-GB",
            _ => return None,
        },
        "pt" => "pt-BR",
        other => other,
    };

    find(target).or_else(|| {
        PACKS
            .iter()
            .position(|(t, _)| t.split('-').next().is_some_and(|l| l.eq_ignore_ascii_case(target)))
    })
}

/// Label of an item type (`journalArticle` → "Journal Article") in `locale`.
pub fn item_type_label(locale: &str, item_type: &str) -> String {
    if let Some(label) = pack_index(locale).and_then(|i| table(i).item_types.get(item_type)) {
        return label.clone();
    }
    english()
        .item_types
        .get(item_type)
        .map(|s| (*s).to_owned())
        .unwrap_or_else(|| humanize(item_type))
}

/// Label of a field (`publicationTitle` → "Publication") in `locale`.
pub fn field_label(locale: &str, field: &str) -> String {
    if let Some(label) = pack_index(locale).and_then(|i| table(i).fields.get(field)) {
        return label.clone();
    }
    get_schema()
        .field_labels
        .get(field)
        .cloned()
        .unwrap_or_else(|| humanize(field))
}

/// Label of a creator type (`bookAuthor` → "Book Author") in `locale`.
pub fn creator_type_label(locale: &str, creator_type: &str) -> String {
    if let Some(label) = pack_index(locale).and_then(|i| table(i).creator_types.get(creator_type))
    {
        return label.clone();
    }
    english()
        .creator_types
        .get(creator_type)
        .map(|s| (*s).to_owned())
        .unwrap_or_else(|| humanize(creator_type))
}

/// The full schema with every label in `locale`.
///
/// Structure (item types, field order, base fields, primary creator types) is
/// identical to [`get_schema`]; only the labels change. `en-US` and unknown
/// locales return a copy of the cached English schema without any parsing.
pub fn get_schema_for_locale(locale: &str) -> ZoteroSchema {
    let base = get_schema();
    let Some(index) = pack_index(locale) else {
        return base.clone();
    };
    let t = table(index);
    let mut schema = base.clone();
    for it in &mut schema.item_types {
        if let Some(l) = t.item_types.get(&it.item_type) {
            it.label.clone_from(l);
        }
        for f in &mut it.fields {
            if let Some(l) = t.fields.get(&f.field) {
                f.label.clone_from(l);
            }
        }
        for c in &mut it.creator_types {
            if let Some(l) = t.creator_types.get(&c.creator_type) {
                c.label.clone_from(l);
            }
        }
    }
    for (field, label) in &mut schema.field_labels {
        if let Some(l) = t.fields.get(field) {
            label.clone_from(l);
        }
    }
    schema
}

#[cfg(test)]
mod probe {
    use std::cell::Cell;

    thread_local! {
        /// How many times this thread touched a translation pack.
        pub static TABLE_ACCESSES: Cell<usize> = const { Cell::new(0) };
    }

    pub fn accesses() -> usize {
        TABLE_ACCESSES.with(Cell::get)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use serde_json::Value;

    use super::*;

    const RAW_SCHEMA_JSON: &str = include_str!("../schema/schema.json");
    const SECTIONS: [&str; 3] = ["itemTypes", "fields", "creatorTypes"];

    fn english_locale() -> Value {
        let raw: Value = serde_json::from_str(RAW_SCHEMA_JSON).expect("schema.json parses");
        raw["locales"]["en-US"].clone()
    }

    fn keys(v: &Value) -> BTreeSet<String> {
        v.as_object()
            .expect("object section")
            .keys()
            .cloned()
            .collect()
    }

    fn parse_pack(tag: &str, json: &str) -> LocaleTable {
        serde_json::from_str(json).unwrap_or_else(|e| panic!("locales/{tag}.json: {e}"))
    }

    #[test]
    fn supported_list_matches_embedded_packs() {
        let supported = supported_locales();
        assert_eq!(supported.len(), PACK_COUNT + 1);
        assert_eq!(supported[0], DEFAULT_LOCALE);
        let pack_tags: Vec<&str> = PACKS.iter().map(|(t, _)| *t).collect();
        assert_eq!(&supported[1..], pack_tags.as_slice());
        let unique: BTreeSet<&str> = supported.iter().copied().collect();
        assert_eq!(unique.len(), supported.len(), "duplicate locale tag");
        for tag in supported {
            assert_eq!(resolve_locale(tag), *tag, "{tag} must resolve to itself");
        }
    }

    #[test]
    fn every_pack_covers_exactly_the_english_keys_with_non_empty_labels() {
        let en = english_locale();
        let want: Vec<BTreeSet<String>> = SECTIONS.iter().map(|s| keys(&en[s])).collect();
        assert_eq!(
            want.iter().map(BTreeSet::len).collect::<Vec<_>>(),
            [40, 126, 37],
            "schema.json key counts changed"
        );
        for (tag, json) in PACKS {
            // Typed parse: rejects unknown top-level sections.
            let table = parse_pack(tag, json);
            let raw: Value = serde_json::from_str(json).expect("pack is JSON");
            for (section, want) in SECTIONS.iter().zip(&want) {
                let got = keys(&raw[section]);
                let missing: Vec<_> = want.difference(&got).collect();
                let unknown: Vec<_> = got.difference(want).collect();
                assert!(missing.is_empty(), "{tag} {section}: missing {missing:?}");
                assert!(unknown.is_empty(), "{tag} {section}: unknown keys {unknown:?}");
            }
            for map in [&table.item_types, &table.fields, &table.creator_types] {
                for (k, v) in map {
                    assert!(!v.trim().is_empty(), "{tag}: empty label for {k}");
                    assert_eq!(v.trim(), v, "{tag}: stray whitespace in label for {k}");
                }
            }
        }
    }

    #[test]
    fn non_english_packs_are_actually_translated() {
        let en = english_locale();
        for (tag, json) in PACKS.iter().filter(|(t, _)| !t.starts_with("en")) {
            let table = parse_pack(tag, json);
            let total = table.item_types.len() + table.creator_types.len();
            let same = table
                .item_types
                .iter()
                .filter(|(k, v)| en["itemTypes"][k.as_str()].as_str() == Some(v.as_str()))
                .count()
                + table
                    .creator_types
                    .iter()
                    .filter(|(k, v)| en["creatorTypes"][k.as_str()].as_str() == Some(v.as_str()))
                    .count();
            assert!(
                same * 5 < total,
                "{tag}: {same}/{total} item/creator labels are identical to English"
            );
        }
    }

    #[test]
    fn non_latin_packs_use_their_script() {
        let in_range = |c: char, ranges: &[(u32, u32)]| {
            ranges.iter().any(|&(lo, hi)| (lo..=hi).contains(&(c as u32)))
        };
        let scripts: [(&str, &[(u32, u32)]); 7] = [
            ("ar", &[(0x0600, 0x06FF)]),
            ("he", &[(0x0590, 0x05FF)]),
            ("ru", &[(0x0400, 0x04FF)]),
            ("ja", &[(0x3040, 0x30FF), (0x4E00, 0x9FFF)]),
            ("zh-CN", &[(0x4E00, 0x9FFF)]),
            ("zh-TW", &[(0x4E00, 0x9FFF)]),
            ("ko", &[(0xAC00, 0xD7AF)]),
        ];
        // Loanwords that idiomatically stay in Latin letters in that locale.
        let latin_ok = [("zh-TW", "podcast")];
        for (tag, ranges) in scripts {
            let i = PACKS.iter().position(|(t, _)| *t == tag).expect("pack exists");
            let table = parse_pack(tag, PACKS[i].1);
            for (k, v) in &table.item_types {
                if latin_ok.contains(&(tag, k.as_str())) {
                    continue;
                }
                assert!(
                    v.chars().any(|c| in_range(c, ranges)),
                    "{tag}: itemType {k} label {v:?} is not in the expected script"
                );
            }
        }
    }

    #[test]
    fn bcp47_normalisation_and_fallbacks() {
        let cases = [
            ("en-US", "en-US"),
            ("en", "en-US"),
            ("EN_us", "en-US"),
            ("en-CA", "en-US"),
            ("en-GB", "en-GB"),
            ("en_gb", "en-GB"),
            ("en-AU", "en-GB"),
            ("en-IE", "en-GB"),
            ("fr", "fr"),
            ("fr_FR", "fr"),
            ("fr-CA", "fr"),
            ("fr_FR.UTF-8", "fr"),
            ("de-AT", "de"),
            ("de_CH.utf8@euro", "de"),
            ("es-419", "es"),
            ("es-MX", "es"),
            ("pt", "pt-BR"),
            ("pt-PT", "pt-BR"),
            ("pt_br", "pt-BR"),
            ("zh", "zh-CN"),
            ("zh-Hans", "zh-CN"),
            ("zh-Hans-CN", "zh-CN"),
            ("zh_CN", "zh-CN"),
            ("zh-SG", "zh-CN"),
            ("zh-Hant", "zh-TW"),
            ("zh-Hant-HK", "zh-TW"),
            ("zh-HK", "zh-TW"),
            ("zh_TW", "zh-TW"),
            ("ar-SA", "ar"),
            ("ar_EG", "ar"),
            ("he-IL", "he"),
            ("iw", "he"),
            ("ja-JP", "ja"),
            ("ko-KR", "ko"),
            ("ru-RU", "ru"),
            ("pl-PL", "pl"),
            ("tr-TR", "tr"),
            ("sv-FI", "sv"),
            ("nl-BE", "nl"),
            ("it-CH", "it"),
            ("xx-YY", "en-US"),
            ("nb-NO", "en-US"),
            ("C", "en-US"),
            ("", "en-US"),
            ("   ", "en-US"),
            ("-", "en-US"),
        ];
        for (tag, want) in cases {
            assert_eq!(resolve_locale(tag), want, "resolve_locale({tag:?})");
        }
        assert!(is_rtl("ar-SA") && is_rtl("he") && is_rtl("iw-IL"));
        assert!(!is_rtl("en-US") && !is_rtl("fr") && !is_rtl("xx"));
    }

    #[test]
    fn labels_come_from_the_resolved_pack() {
        let fr = parse_pack("fr", PACKS[2].1);
        assert_eq!(PACKS[2].0, "fr");
        assert_eq!(
            item_type_label("fr-CA", "journalArticle"),
            fr.item_types["journalArticle"]
        );
        assert_eq!(field_label("fr_FR", "publicationTitle"), fr.fields["publicationTitle"]);
        assert_eq!(creator_type_label("fr", "bookAuthor"), fr.creator_types["bookAuthor"]);
        // Every key the pack knows is served verbatim, including keys missing
        // from `get_schema()` such as `annotation` and `dateAdded`.
        for (i, (tag, json)) in PACKS.iter().enumerate() {
            let t = parse_pack(tag, json);
            for (k, v) in &t.item_types {
                assert_eq!(&item_type_label(tag, k), v);
            }
            for (k, v) in &t.fields {
                assert_eq!(&field_label(tag, k), v);
            }
            for (k, v) in &t.creator_types {
                assert_eq!(&creator_type_label(tag, k), v);
            }
            assert!(TABLES[i].get().is_some());
        }
    }

    #[test]
    fn english_and_missing_keys_fall_back_gracefully() {
        assert_eq!(item_type_label("en-US", "journalArticle"), "Journal Article");
        assert_eq!(item_type_label("xx-YY", "computerProgram"), "Software");
        assert_eq!(field_label("en", "publicationTitle"), "Publication");
        assert_eq!(field_label("tlh", "numPages"), "# of Pages");
        assert_eq!(creator_type_label("en-US", "bookAuthor"), "Book Author");
        assert_eq!(creator_type_label("", "attorneyAgent"), "Attorney / Agent");
        // Unknown keys: English is missing too, so the key is humanised.
        assert_eq!(item_type_label("de", "audioBook"), "Audio Book");
        assert_eq!(field_label("ja", "fooBar"), "Foo Bar");
        assert_eq!(creator_type_label("ar", "x"), "X");
        assert_eq!(humanize("DOI"), "DOI");
        assert_eq!(humanize("annotation"), "Annotation");
        assert_eq!(humanize(""), "");
    }

    #[test]
    fn localized_schema_keeps_structure_and_swaps_every_label() {
        let en = get_schema();
        let en_json = serde_json::to_value(en).expect("serialise");
        assert_eq!(
            serde_json::to_value(get_schema_for_locale("en-US")).expect("serialise"),
            en_json
        );
        assert_eq!(
            serde_json::to_value(get_schema_for_locale("xx-YY")).expect("serialise"),
            en_json
        );

        for (tag, json) in PACKS {
            let t = parse_pack(tag, json);
            let s = get_schema_for_locale(tag);
            assert_eq!(s.version, en.version);
            assert_eq!(s.item_types.len(), en.item_types.len());
            for (a, b) in s.item_types.iter().zip(&en.item_types) {
                assert_eq!(a.item_type, b.item_type);
                assert_eq!(a.label, t.item_types[&a.item_type], "{tag} {}", a.item_type);
                assert_eq!(a.fields.len(), b.fields.len());
                for (fa, fb) in a.fields.iter().zip(&b.fields) {
                    assert_eq!(fa.field, fb.field);
                    assert_eq!(fa.base_field, fb.base_field);
                    assert_eq!(fa.label, t.fields[&fa.field]);
                }
                assert_eq!(a.creator_types.len(), b.creator_types.len());
                for (ca, cb) in a.creator_types.iter().zip(&b.creator_types) {
                    assert_eq!(ca.creator_type, cb.creator_type);
                    assert_eq!(ca.primary, cb.primary);
                    assert_eq!(ca.label, t.creator_types[&ca.creator_type]);
                }
            }
            assert_eq!(s.field_labels.len(), en.field_labels.len());
            for (k, v) in &s.field_labels {
                assert_eq!(v, &t.fields[k], "{tag} field_labels[{k}]");
            }
        }
        // The cached English schema itself is never relabelled.
        assert_eq!(serde_json::to_value(get_schema()).expect("serialise"), en_json);
    }

    #[test]
    fn en_us_path_never_touches_a_translation_pack() {
        let before = probe::accesses();
        let _ = get_schema();
        let _ = get_schema_for_locale("en-US");
        let _ = get_schema_for_locale("en");
        let _ = get_schema_for_locale("xx-YY");
        for tag in ["en-US", "en_US.UTF-8", "en-CA", "xx-YY", ""] {
            assert_eq!(resolve_locale(tag), DEFAULT_LOCALE);
            let _ = item_type_label(tag, "book");
            let _ = field_label(tag, "title");
            let _ = creator_type_label(tag, "author");
        }
        assert_eq!(
            probe::accesses(),
            before,
            "the en-US path must not load any translation pack"
        );

        // Resolution alone never parses anything either; only label lookups do.
        let _ = resolve_locale("de-AT");
        assert_eq!(probe::accesses(), before);
        let _ = item_type_label("de-AT", "book");
        assert_eq!(probe::accesses(), before + 1);
    }
}
