//! Language pack loading, strict untrusted-input validation, pre-parsed template compilation,
//! Unicode bidi argument isolation, and pseudo-locale generation.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use smallvec::SmallVec;

use crate::locale::{ENGLISH_LOCALE, is_rtl_tag, normalize_locale_tag};
use crate::messages::{MSG_SPECS, MsgId, MsgSpec, SecurityClass, msg_id_from_key};
use crate::plural::{PluralCategory, select_cardinal};
use crate::{Arg, SharedText, TextDir};

/// Hard safety limit on a single language pack's `manifest.json` size (64 KiB).
pub const MAX_MANIFEST_JSON_BYTES: usize = 64 * 1024;
/// Hard safety limit on a single language pack's JSON catalogue size (2 MiB).
pub const MAX_PACK_JSON_BYTES: usize = 2 * 1024 * 1024;
/// Hard safety limit on the number of entries in a language pack.
pub const MAX_PACK_ENTRIES: usize = 8192;
/// Hard safety limit on a single translated message string (UTF-8 bytes).
pub const MAX_MESSAGE_BYTES: usize = 1024;

/// Trust level of a language pack.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PackTrust {
    /// Built into Zinc or shipped with the official installation.
    BuiltIn,
    /// Installed by the user from an external `.znplugin` package.
    ThirdParty,
}

/// Review status of a translation pack.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReviewStatus {
    #[default]
    Reviewed,
    MachineTranslated,
    Pseudo,
}

/// Metadata describing one available UI language.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanguageInfo {
    /// Canonical BCP-47 tag (e.g. `"en"`, `"zh-Hans"`, `"ar"`, `"qps-ploc"`, `"qps-rtl"`).
    pub locale: String,
    /// Display name in the language's own script (e.g. `"English"`, `"简体中文"`, `"العربية"`).
    pub native_name: String,
    /// English name for logs, diagnostics, and tooltips.
    pub english_name: String,
    pub direction: TextDir,
    pub trust: PackTrust,
    pub review_status: ReviewStatus,
    /// Optional plugin id when loaded from an installed `.znplugin` language pack.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_id: Option<String>,
    /// Display name of the installing plugin package (used to distinguish multiple packs for the
    /// same locale in Settings > Appearance > Language).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pack_name: Option<String>,
}

impl LanguageInfo {
    /// Stable selection key persisted in `PersistedPrefs.ui_locale`.
    ///
    /// Built-in languages use their bare BCP-47 locale tag (`"en"`, `"zh-Hans"`, `"ar"`), while
    /// third-party packs include their plugin ID (`"<locale>:<plugin_id>"`) so multiple packs for
    /// the same language coexist without overwriting built-in languages or each other.
    pub fn selector(&self) -> String {
        if self.trust == PackTrust::ThirdParty {
            match self.plugin_id.as_deref() {
                Some(id) if !id.is_empty() => format!("{}:{id}", self.locale),
                _ => format!("{}:external", self.locale),
            }
        } else {
            self.locale.clone()
        }
    }
}

/// Returns `true` if `locale` is reserved for Zinc's built-in English or internal test
/// pseudo-locales and therefore may never be claimed by an external third-party language pack.
pub fn is_reserved_third_party_locale(locale: &str) -> bool {
    let tag = normalize_locale_tag(locale).unwrap_or_else(|| locale.trim().to_owned());
    tag.eq_ignore_ascii_case(ENGLISH_LOCALE)
        || tag.eq_ignore_ascii_case("qps-ploc")
        || tag.eq_ignore_ascii_case("qps-rtl")
}

/// Schema for the `language_pack` block inside a data-only `.znplugin` `manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanguagePackManifestBlock {
    pub locale: String,
    pub native_name: String,
    #[serde(default)]
    pub english_name: String,
    #[serde(default)]
    pub direction: Option<TextDir>,
    pub catalog: String,
    #[serde(default)]
    pub glossary: Option<String>,
    #[serde(default)]
    pub review_status: ReviewStatus,
}

/// On-disk JSON shape of a language pack catalogue (`ui.json`).
#[derive(Debug, Clone, Deserialize)]
pub struct PackCatalogJson {
    #[serde(default)]
    pub locale: Option<String>,
    #[serde(default)]
    pub messages: BTreeMap<String, CatalogEntryJson>,
}

/// Either a single string or a CLDR plural category map.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum CatalogEntryJson {
    Simple(String),
    Plural(BTreeMap<String, String>),
}

/// Pre-parsed template segment: no `{...}` scanning happens when drawing a frame.
#[derive(Debug, Clone)]
pub enum TemplateSegment {
    Literal(SharedText),
    Placeholder(u8),
}

/// A compiled message template ready for zero-parse rendering.
#[derive(Debug, Clone)]
pub struct CompiledTemplate {
    pub raw: SharedText,
    pub segments: SmallVec<[TemplateSegment; 4]>,
}

impl CompiledTemplate {
    pub fn from_static(text: &'static str, placeholders: &'static [&'static str]) -> Self {
        let segments = compile_segments(SharedText::Static(text), placeholders);
        Self {
            raw: SharedText::Static(text),
            segments,
        }
    }

    pub fn from_owned(text: String, placeholders: &'static [&'static str]) -> Self {
        let shared = SharedText::Owned(Arc::from(text));
        let segments = compile_segments(shared.clone(), placeholders);
        Self {
            raw: shared,
            segments,
        }
    }
}

/// One compiled slot in [`CompiledCatalog`], indexed by `MsgId as usize`.
#[derive(Debug, Clone)]
pub enum CompiledEntry {
    Fixed(SharedText),
    Template(CompiledTemplate),
    Plural([Option<CompiledTemplate>; 6]),
}

/// Immutable, pre-validated, pre-parsed catalogue active at runtime.
#[derive(Debug, Clone)]
pub struct CompiledCatalog {
    pub info: LanguageInfo,
    pub entries: Box<[CompiledEntry]>,
}

/// Diagnostic warning emitted while compiling a pack (bad individual entries degrade to English).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackWarning {
    pub key: String,
    pub reason: String,
}

/// Result of validating and compiling a language pack.
#[derive(Debug)]
pub struct PackCompileReport {
    pub catalog: CompiledCatalog,
    pub warnings: Vec<PackWarning>,
    pub translated_count: usize,
    pub fallback_count: usize,
}

/// Fatal pack-level error (oversized, invalid JSON, malformed manifest, reserved locale).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PackError {
    TooLarge { bytes: usize, max: usize },
    TooManyEntries { count: usize, max: usize },
    InvalidJson(String),
    InvalidLocaleTag(String),
    ReservedLocale(String),
}

impl std::fmt::Display for PackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLarge { bytes, max } => {
                write!(f, "language pack is too large ({bytes} bytes, max {max})")
            }
            Self::TooManyEntries { count, max } => {
                write!(f, "language pack has too many entries ({count}, max {max})")
            }
            Self::InvalidJson(msg) => write!(f, "invalid language pack JSON: {msg}"),
            Self::InvalidLocaleTag(tag) => write!(f, "invalid locale tag '{tag}'"),
            Self::ReservedLocale(tag) => {
                if tag.eq_ignore_ascii_case(ENGLISH_LOCALE) {
                    write!(
                        f,
                        "locale '{tag}' is built into Zinc and cannot be replaced by an external language pack"
                    )
                } else {
                    write!(
                        f,
                        "locale '{tag}' is reserved for internal testing and cannot be provided by an external language pack"
                    )
                }
            }
        }
    }
}

impl std::error::Error for PackError {}

/// Build the built-in canonical English catalog (zero heap allocations for fixed strings).
pub fn build_english_catalog() -> CompiledCatalog {
    let entries: Vec<CompiledEntry> = MSG_SPECS.iter().map(english_entry).collect();
    CompiledCatalog {
        info: LanguageInfo {
            locale: ENGLISH_LOCALE.to_owned(),
            native_name: "English".to_owned(),
            english_name: "English".to_owned(),
            direction: TextDir::Ltr,
            trust: PackTrust::BuiltIn,
            review_status: ReviewStatus::Reviewed,
            plugin_id: None,
            pack_name: None,
        },
        entries: entries.into_boxed_slice(),
    }
}

fn english_entry(spec: &MsgSpec) -> CompiledEntry {
    if let Some(other) = spec.english_other {
        let mut forms: [Option<CompiledTemplate>; 6] = [None, None, None, None, None, None];
        forms[PluralCategory::One.index()] =
            Some(CompiledTemplate::from_static(spec.english, spec.placeholders));
        forms[PluralCategory::Other.index()] =
            Some(CompiledTemplate::from_static(other, spec.placeholders));
        CompiledEntry::Plural(forms)
    } else if spec.placeholders.is_empty() {
        CompiledEntry::Fixed(SharedText::Static(spec.english))
    } else {
        CompiledEntry::Template(CompiledTemplate::from_static(
            spec.english,
            spec.placeholders,
        ))
    }
}

/// Build a test pseudo-locale (`qps-ploc` for lengthened LTR, `qps-rtl` for mirrored RTL).
///
/// Lengthens every string by ~40% with accented Latin characters and `[...]` brackets while
/// preserving placeholders verbatim, so truncation, clipping, and untranslated text stand out.
pub fn build_pseudo_catalog(rtl: bool) -> CompiledCatalog {
    let entries: Vec<CompiledEntry> = MSG_SPECS
        .iter()
        .map(|spec| {
            if let Some(other) = spec.english_other {
                let mut forms: [Option<CompiledTemplate>; 6] = [None, None, None, None, None, None];
                forms[PluralCategory::One.index()] = Some(CompiledTemplate::from_owned(
                    pseudolocalize(spec.english, rtl),
                    spec.placeholders,
                ));
                forms[PluralCategory::Other.index()] = Some(CompiledTemplate::from_owned(
                    pseudolocalize(other, rtl),
                    spec.placeholders,
                ));
                CompiledEntry::Plural(forms)
            } else if spec.placeholders.is_empty() {
                CompiledEntry::Fixed(SharedText::Owned(Arc::from(pseudolocalize(
                    spec.english,
                    rtl,
                ))))
            } else {
                CompiledEntry::Template(CompiledTemplate::from_owned(
                    pseudolocalize(spec.english, rtl),
                    spec.placeholders,
                ))
            }
        })
        .collect();

    let (locale, native_name, english_name, direction) = if rtl {
        (
            "qps-rtl",
            "Pseudo-RTL (Mirrored)",
            "Pseudo-RTL (Test)",
            TextDir::Rtl,
        )
    } else {
        (
            "qps-ploc",
            "Pseudo-Locale [Ëxpäñdëd]",
            "Pseudo-Locale (Test)",
            TextDir::Ltr,
        )
    };

    CompiledCatalog {
        info: LanguageInfo {
            locale: locale.to_owned(),
            native_name: native_name.to_owned(),
            english_name: english_name.to_owned(),
            direction,
            trust: PackTrust::BuiltIn,
            review_status: ReviewStatus::Pseudo,
            plugin_id: None,
            pack_name: None,
        },
        entries: entries.into_boxed_slice(),
    }
}

/// Transform an English UI string into a lengthened pseudo-locale string (`qps-ploc` or `qps-rtl`).
pub fn pseudolocalize(english: &str, rtl: bool) -> String {
    let mut out = String::with_capacity(english.len() * 2 + 8);
    if rtl {
        out.push('»');
    }
    out.push('[');
    let mut in_brace = false;
    let mut extra_units = 0usize;
    for ch in english.chars() {
        if ch == '{' {
            in_brace = true;
            out.push(ch);
            continue;
        }
        if ch == '}' {
            in_brace = false;
            out.push(ch);
            continue;
        }
        if in_brace {
            out.push(ch);
            continue;
        }
        let mapped = match ch {
            'a' => 'å',
            'e' => 'ë',
            'i' => 'ï',
            'o' => 'ø',
            'u' => 'ü',
            'A' => 'Å',
            'E' => 'Ë',
            'I' => 'Ï',
            'O' => 'Ø',
            'U' => 'Ü',
            'c' => 'ç',
            'n' => 'ñ',
            other => other,
        };
        out.push(mapped);
        if ch.is_ascii_alphabetic() {
            extra_units += 1;
        }
    }
    // ~35-40% length expansion so clipped UI surfaces are caught immediately.
    let pad = (extra_units / 3).clamp(1, 14);
    out.push(' ');
    for i in 0..pad {
        out.push(if i % 2 == 0 { '·' } else { 'õ' });
    }
    out.push(']');
    if rtl {
        out.push('«');
    }
    out
}

/// Strictly validate and compile an untrusted language pack JSON into a [`CompiledCatalog`].
///
/// Any individual message that fails validation (forbidden control/bidi chars, injected links,
/// mismatched placeholders, excessive length, or third-party override of a `SecurityClass::Critical`
/// prompt) is recorded in `warnings` and falls back cleanly to English.
pub fn validate_and_compile_pack(
    raw_json: &str,
    info: LanguageInfo,
) -> Result<PackCompileReport, PackError> {
    if raw_json.len() > MAX_PACK_JSON_BYTES {
        return Err(PackError::TooLarge {
            bytes: raw_json.len(),
            max: MAX_PACK_JSON_BYTES,
        });
    }
    let Some(norm_locale) = normalize_locale_tag(&info.locale) else {
        return Err(PackError::InvalidLocaleTag(info.locale));
    };
    if info.trust == PackTrust::ThirdParty && is_reserved_third_party_locale(&norm_locale) {
        return Err(PackError::ReservedLocale(norm_locale));
    }

    let parsed: PackCatalogJson =
        serde_json::from_str(raw_json).map_err(|e| PackError::InvalidJson(e.to_string()))?;

    if parsed.messages.len() > MAX_PACK_ENTRIES {
        return Err(PackError::TooManyEntries {
            count: parsed.messages.len(),
            max: MAX_PACK_ENTRIES,
        });
    }

    let mut entries: Vec<CompiledEntry> = MSG_SPECS.iter().map(english_entry).collect();
    let mut warnings = Vec::new();
    let mut translated_ids = HashSet::new();

    for (key, entry) in parsed.messages {
        let Some(msg_id) = msg_id_from_key(&key) else {
            warnings.push(PackWarning {
                key,
                reason: "unknown message id (ignored for version compatibility)".to_owned(),
            });
            continue;
        };
        let spec = msg_id.spec();

        // Third-party packs cannot override security-critical prompts (permissions, deletion).
        if info.trust == PackTrust::ThirdParty && spec.security == SecurityClass::Critical {
            warnings.push(PackWarning {
                key,
                reason: "third-party pack cannot override security-critical prompt".to_owned(),
            });
            continue;
        }

        match (spec.is_plural(), entry) {
            (false, CatalogEntryJson::Simple(text)) => {
                if let Err(reason) = validate_message_string(&text, spec.english, spec.placeholders)
                {
                    warnings.push(PackWarning { key, reason });
                    continue;
                }
                entries[msg_id.index()] = if spec.placeholders.is_empty() {
                    CompiledEntry::Fixed(SharedText::Owned(Arc::from(text)))
                } else {
                    CompiledEntry::Template(CompiledTemplate::from_owned(text, spec.placeholders))
                };
                translated_ids.insert(msg_id);
            }
            (false, CatalogEntryJson::Plural(_)) => {
                warnings.push(PackWarning {
                    key,
                    reason: "plural object provided for non-plural message".to_owned(),
                });
            }
            (true, CatalogEntryJson::Simple(text)) => {
                // Single-form languages (like Chinese) may supply a plain string for plural messages.
                let ref_en = spec.english_other.unwrap_or(spec.english);
                if let Err(reason) = validate_message_string(&text, ref_en, spec.placeholders) {
                    warnings.push(PackWarning { key, reason });
                    continue;
                }
                let mut forms: [Option<CompiledTemplate>; 6] = [None, None, None, None, None, None];
                forms[PluralCategory::Other.index()] =
                    Some(CompiledTemplate::from_owned(text, spec.placeholders));
                entries[msg_id.index()] = CompiledEntry::Plural(forms);
                translated_ids.insert(msg_id);
            }
            (true, CatalogEntryJson::Plural(map)) => {
                let ref_en = spec.english_other.unwrap_or(spec.english);
                let mut forms: [Option<CompiledTemplate>; 6] = [None, None, None, None, None, None];
                let mut any_valid = false;
                let mut had_error = false;
                for (cat_name, text) in map {
                    let Some(cat) = parse_plural_category(&cat_name) else {
                        warnings.push(PackWarning {
                            key: key.clone(),
                            reason: format!("unknown plural category '{cat_name}'"),
                        });
                        had_error = true;
                        continue;
                    };
                    if let Err(reason) = validate_message_string(&text, ref_en, spec.placeholders) {
                        warnings.push(PackWarning {
                            key: key.clone(),
                            reason: format!("plural form '{cat_name}': {reason}"),
                        });
                        had_error = true;
                        continue;
                    }
                    forms[cat.index()] =
                        Some(CompiledTemplate::from_owned(text, spec.placeholders));
                    any_valid = true;
                }
                if forms[PluralCategory::Other.index()].is_none() {
                    warnings.push(PackWarning {
                        key,
                        reason: "plural message missing required 'other' form".to_owned(),
                    });
                    continue;
                }
                if any_valid && !had_error {
                    entries[msg_id.index()] = CompiledEntry::Plural(forms);
                    translated_ids.insert(msg_id);
                } else if any_valid {
                    // Partial valid plural map with required 'other' still usable.
                    entries[msg_id.index()] = CompiledEntry::Plural(forms);
                    translated_ids.insert(msg_id);
                }
            }
        }
    }

    let translated_count = translated_ids.len();
    let fallback_count = MSG_SPECS.len().saturating_sub(translated_count);

    Ok(PackCompileReport {
        catalog: CompiledCatalog {
            info,
            entries: entries.into_boxed_slice(),
        },
        warnings,
        translated_count,
        fallback_count,
    })
}

fn parse_plural_category(name: &str) -> Option<PluralCategory> {
    match name {
        "zero" => Some(PluralCategory::Zero),
        "one" => Some(PluralCategory::One),
        "two" => Some(PluralCategory::Two),
        "few" => Some(PluralCategory::Few),
        "many" => Some(PluralCategory::Many),
        "other" => Some(PluralCategory::Other),
        _ => None,
    }
}

/// Extract placeholder names `{foo}` from a message string. Rejects unmatched braces.
pub fn extract_placeholders(text: &str) -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    let mut rest = text;
    while let Some(open) = rest.find(['{', '}']) {
        let ch = rest.as_bytes()[open];
        if ch == b'}' {
            return Err("unexpected closing brace '}'".to_owned());
        }
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else {
            return Err("unclosed placeholder brace '{'".to_owned());
        };
        let name = &after[..close];
        if name.is_empty()
            || name.len() > 32
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err(format!("invalid placeholder name '{{{name}}}'"));
        }
        names.push(name.to_owned());
        rest = &after[close + 1..];
    }
    Ok(names)
}

/// Validate a single translated message string against all untrusted-pack rules.
pub fn validate_message_string(
    text: &str,
    english: &str,
    expected_placeholders: &'static [&'static str],
) -> Result<(), String> {
    if text.is_empty() {
        return Err("empty translation".to_owned());
    }
    let max_len = MAX_MESSAGE_BYTES.min(english.len().saturating_mul(4).saturating_add(64));
    if text.len() > max_len {
        return Err(format!(
            "translation exceeds length limit ({} > {max_len} bytes)",
            text.len()
        ));
    }

    let en_has_newline = english.contains('\n');
    let en_has_tab = english.contains('\t');

    for ch in text.chars() {
        let u = ch as u32;
        if ch == '\n' && en_has_newline {
            continue;
        }
        if ch == '\t' && en_has_tab {
            continue;
        }
        // Reject ASCII control characters and DEL.
        if u < 0x20 || u == 0x7F || (0x80..=0x9F).contains(&u) {
            return Err(format!("forbidden control character U+{u:04X}"));
        }
        // Reject Unicode bidi overrides, embeddings, isolates, directional marks, and BOM.
        // Isolation is always inserted by Zinc itself around interpolated values.
        // Note: ZWNJ (U+200C) and ZWJ (U+200D) are permitted for legitimate script shaping.
        if matches!(
            u,
            0x061C
                | 0x200E
                | 0x200F
                | 0x202A..=0x202E
                | 0x2066..=0x2069
                | 0xFEFF
        ) {
            return Err(format!("forbidden bidi/invisible control U+{u:04X}"));
        }
    }

    // Reject injected URLs, markdown links, or HTML tags that are not in the English source.
    let lower = text.to_ascii_lowercase();
    let en_lower = english.to_ascii_lowercase();
    for forbidden in ["http://", "https://", "mailto:", "file://", "javascript:", "](", "<script", "<a ", "<img", "</iframe>"] {
        if lower.contains(forbidden) && !en_lower.contains(forbidden) {
            return Err(format!("unexpected link or markup '{forbidden}'"));
        }
    }

    // Placeholder set must match English exactly.
    let found = extract_placeholders(text)?;
    let expected_set: HashSet<&str> = expected_placeholders.iter().copied().collect();
    let found_set: HashSet<&str> = found.iter().map(String::as_str).collect();
    if found_set != expected_set {
        return Err(format!(
            "placeholder mismatch: expected {:?}, got {:?}",
            expected_placeholders, found
        ));
    }

    Ok(())
}

fn compile_segments(
    source: SharedText,
    placeholders: &'static [&'static str],
) -> SmallVec<[TemplateSegment; 4]> {
    let mut out = SmallVec::new();
    let s = source.as_str();
    if placeholders.is_empty() || !s.contains('{') {
        out.push(TemplateSegment::Literal(source));
        return out;
    }

    let mut rest = s;
    while let Some(open) = rest.find('{') {
        if open > 0 {
            out.push(TemplateSegment::Literal(SharedText::Owned(Arc::from(
                &rest[..open],
            ))));
        }
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else {
            out.push(TemplateSegment::Literal(SharedText::Owned(Arc::from(
                &rest[open..],
            ))));
            return out;
        };
        let name = &after[..close];
        if let Some(idx) = placeholders.iter().position(|&p| p == name) {
            out.push(TemplateSegment::Placeholder(idx as u8));
        } else {
            out.push(TemplateSegment::Literal(SharedText::Owned(Arc::from(
                &rest[open..open + 1 + close + 1],
            ))));
        }
        rest = &after[close + 1..];
    }
    if !rest.is_empty() {
        out.push(TemplateSegment::Literal(SharedText::Owned(Arc::from(rest))));
    }
    out
}

impl CompiledCatalog {
    /// Zero-allocation lookup for a fixed message.
    #[inline]
    pub fn get_fixed(&self, id: MsgId) -> SharedText {
        match &self.entries[id.index()] {
            CompiledEntry::Fixed(s) => s.clone(),
            CompiledEntry::Template(t) => t.raw.clone(),
            CompiledEntry::Plural(forms) => forms[PluralCategory::Other.index()]
                .as_ref()
                .or_else(|| forms[PluralCategory::One.index()].as_ref())
                .map(|t| t.raw.clone())
                .unwrap_or_else(|| SharedText::Static(id.english())),
        }
    }

    /// Format a parameterised message using pre-parsed segments.
    ///
    /// In RTL locales, interpolated text arguments are wrapped in Unicode First-Strong Isolate
    /// (`U+2068`..`U+2069`) and numbers/LTR tokens in Left-to-Right Isolate (`U+2066`..`U+2069`)
    /// so Latin titles or digits embedded in Arabic sentences never scramble.
    /// In LTR locales (like English), no invisible isolate markers are inserted, keeping strings
    /// byte-identical to plain formatting.
    pub fn format(&self, id: MsgId, args: &[(&str, Arg<'_>)]) -> String {
        let spec = id.spec();
        match &self.entries[id.index()] {
            CompiledEntry::Fixed(s) => s.as_str().to_owned(),
            CompiledEntry::Template(tpl) => self.render_template(tpl, spec.placeholders, args),
            CompiledEntry::Plural(forms) => {
                let tpl = forms[PluralCategory::Other.index()]
                    .as_ref()
                    .or_else(|| forms[PluralCategory::One.index()].as_ref());
                match tpl {
                    Some(t) => self.render_template(t, spec.placeholders, args),
                    None => spec.english.to_owned(),
                }
            }
        }
    }

    /// Format a pluralised message using CLDR cardinal plural selection for `count`.
    pub fn format_plural(&self, id: MsgId, count: i64, args: &[(&str, Arg<'_>)]) -> String {
        let spec = id.spec();
        match &self.entries[id.index()] {
            CompiledEntry::Plural(forms) => {
                let cat = select_cardinal(&self.info.locale, count);
                let tpl = forms[cat.index()]
                    .as_ref()
                    .or_else(|| forms[PluralCategory::Other.index()].as_ref())
                    .or_else(|| forms[PluralCategory::One.index()].as_ref());
                match tpl {
                    Some(t) => self.render_template(t, spec.placeholders, args),
                    None => spec.english.to_owned(),
                }
            }
            CompiledEntry::Template(tpl) => self.render_template(tpl, spec.placeholders, args),
            CompiledEntry::Fixed(s) => s.as_str().to_owned(),
        }
    }

    fn render_template(
        &self,
        tpl: &CompiledTemplate,
        placeholders: &'static [&'static str],
        args: &[(&str, Arg<'_>)],
    ) -> String {
        let isolate = self.info.direction == TextDir::Rtl;
        let mut out = String::with_capacity(tpl.raw.len() + 16);
        for seg in &tpl.segments {
            match seg {
                TemplateSegment::Literal(lit) => out.push_str(lit.as_str()),
                TemplateSegment::Placeholder(idx) => {
                    let Some(&name) = placeholders.get(*idx as usize) else {
                        continue;
                    };
                    if let Some((_, val)) = args.iter().find(|(k, _)| *k == name) {
                        match val {
                            Arg::Text(s) => {
                                if isolate && !s.is_empty() {
                                    out.push('\u{2068}'); // FSI
                                    out.push_str(s);
                                    out.push('\u{2069}'); // PDI
                                } else {
                                    out.push_str(s);
                                }
                            }
                            Arg::Ltr(s) => {
                                if isolate && !s.is_empty() {
                                    out.push('\u{2066}'); // LRI
                                    out.push_str(s);
                                    out.push('\u{2069}'); // PDI
                                } else {
                                    out.push_str(s);
                                }
                            }
                            Arg::Int(n) => {
                                let formatted =
                                    crate::format_int_for_locale(&self.info.locale, *n);
                                if isolate {
                                    out.push('\u{2066}'); // LRI
                                    out.push_str(&formatted);
                                    out.push('\u{2069}'); // PDI
                                } else {
                                    out.push_str(&formatted);
                                }
                            }
                            Arg::UInt(n) => {
                                let formatted = crate::format_uint_for_locale(
                                    &self.info.locale,
                                    *n,
                                );
                                if isolate {
                                    out.push('\u{2066}'); // LRI
                                    out.push_str(&formatted);
                                    out.push('\u{2069}'); // PDI
                                } else {
                                    out.push_str(&formatted);
                                }
                            }
                            Arg::Decimal(v, digits) => {
                                let formatted = crate::format_decimal_for_locale(
                                    &self.info.locale,
                                    *v,
                                    *digits,
                                );
                                if isolate {
                                    out.push('\u{2066}'); // LRI
                                    out.push_str(&formatted);
                                    out.push('\u{2069}'); // PDI
                                } else {
                                    out.push_str(&formatted);
                                }
                            }
                        }
                    }
                }
            }
        }
        out
    }
}

/// Resolve the direction of a pack from its manifest field or BCP-47 locale tag.
pub fn resolve_pack_direction(manifest: &LanguagePackManifestBlock) -> TextDir {
    manifest.direction.unwrap_or_else(|| {
        if is_rtl_tag(&manifest.locale) {
            TextDir::Rtl
        } else {
            TextDir::Ltr
        }
    })
}
