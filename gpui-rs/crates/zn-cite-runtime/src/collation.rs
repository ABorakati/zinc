//! Unicode collation for the desktop QuickJS engine.
//!
//! QuickJS has no ICU: its `String.prototype.localeCompare` compares UTF-16 code units and it has
//! no `Intl.Collator`, so citeproc-js bibliographies sorted differently from Zotero (which runs
//! citeproc-js on Firefox's ICU): "Author10" before "Author2", "Ångström" after "Zoe", and so on.
//! This module exposes an ICU4X collator (CLDR data compiled in) to QuickJS as two native
//! functions; `js/quickjs_intl_shim.js` builds `localeCompare` and a minimal `Intl.Collator` on
//! top of them. The browser edition keeps the page's own `Intl`.

use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::HashMap;

use anyhow::{Result, anyhow};
use icu_collator::options::{AlternateHandling, CaseLevel, CollatorOptions, Strength};
use icu_collator::preferences::{CollationCaseFirst, CollationNumericOrdering};
use icu_collator::{CollatorBorrowed, CollatorPreferences};
use icu_locale_core::Locale;
use rquickjs::{Ctx, Function};

/// Installs `localeCompare` / `Intl.Collator` on top of the native collator (QuickJS, and V8,
/// which is built without ICU data).
pub(crate) const QUICKJS_INTL_SHIM_JS: &str = include_str!("../js/quickjs_intl_shim.js");

/// Collators created so far on this thread; JS refers to them by index.
#[derive(Default)]
struct Registry {
    collators: Vec<CollatorBorrowed<'static>>,
    by_spec: HashMap<String, i32>,
    /// Spec keys in the order they were first requested (ids follow this order).
    order: Vec<String>,
}

thread_local! {
    static REGISTRY: RefCell<Registry> = RefCell::new(Registry::default());
}

/// Options as ECMA-402 names them, already defaulted by the JS shim.
pub(crate) struct Spec<'a> {
    pub(crate) locale: &'a str,
    /// `base`, `accent`, `case` or `variant`.
    pub(crate) sensitivity: &'a str,
    /// `true`, `false`, or empty for "as the locale says" (`-u-kn`).
    pub(crate) numeric: &'a str,
    pub(crate) ignore_punctuation: bool,
    /// `upper`, `lower`, `false`, or empty for "as the locale says" (`-u-kf`).
    pub(crate) case_first: &'a str,
}

fn build(spec: &Spec<'_>) -> Result<CollatorBorrowed<'static>> {
    let tag = if spec.locale.is_empty() {
        "en-US"
    } else {
        spec.locale
    };
    let locale = Locale::try_from_str(tag).map_err(|e| anyhow!("invalid locale {tag:?}: {e}"))?;
    let mut prefs = CollatorPreferences::from(&locale);
    match spec.numeric {
        "true" => prefs.numeric_ordering = Some(CollationNumericOrdering::True),
        "false" => prefs.numeric_ordering = Some(CollationNumericOrdering::False),
        _ => {}
    }
    match spec.case_first {
        "upper" => prefs.case_first = Some(CollationCaseFirst::Upper),
        "lower" => prefs.case_first = Some(CollationCaseFirst::Lower),
        "false" => prefs.case_first = Some(CollationCaseFirst::False),
        _ => {}
    }
    // ECMA-402 sensitivity -> UCA strength / case level, as ICU-backed engines map it.
    let mut options = CollatorOptions::default();
    let (strength, case_level) = match spec.sensitivity {
        "base" => (Strength::Primary, CaseLevel::Off),
        "accent" => (Strength::Secondary, CaseLevel::Off),
        "case" => (Strength::Primary, CaseLevel::On),
        _ => (Strength::Tertiary, CaseLevel::Off),
    };
    options.strength = Some(strength);
    options.case_level = Some(case_level);
    // `ignorePunctuation` is ICU's "alternate = shifted" (spaces and punctuation are ignorable).
    options.alternate_handling = Some(if spec.ignore_punctuation {
        AlternateHandling::Shifted
    } else {
        AlternateHandling::NonIgnorable
    });
    CollatorBorrowed::try_new(prefs, options)
        .map_err(|e| anyhow!("no collation data for {tag:?}: {e}"))
}

/// Index of the collator for `spec`, creating it on first use; `-1` for an invalid locale.
pub(crate) fn collator_id(spec: &Spec<'_>) -> i32 {
    let key = format!(
        "{}\0{}\0{}\0{}\0{}",
        spec.locale, spec.sensitivity, spec.numeric, spec.ignore_punctuation, spec.case_first
    );
    collator_id_for_key(spec, key)
}

fn collator_id_for_key(spec: &Spec<'_>, key: String) -> i32 {
    REGISTRY.with(|reg| {
        let mut reg = reg.borrow_mut();
        if let Some(&id) = reg.by_spec.get(&key) {
            return id;
        }
        let id = match build(spec) {
            Ok(collator) => {
                reg.collators.push(collator);
                (reg.collators.len() - 1) as i32
            }
            Err(err) => {
                log::debug!("collator not created: {err:#}");
                -1
            }
        };
        reg.order.push(key.clone());
        reg.by_spec.insert(key, id);
        id
    })
}

/// Spec keys of every collator requested on this thread, in id order. A V8 startup snapshot
/// keeps the ids its JavaScript saw; [`restore_keys`] recreates the same ids in a new process.
#[cfg_attr(not(feature = "v8"), allow(dead_code))]
pub(crate) fn registry_keys() -> Vec<String> {
    REGISTRY.with(|reg| reg.borrow().order.clone())
}

/// Recreate the collators named by `keys` (from [`registry_keys`]) so they get the same ids.
/// Collators this thread already has must be a prefix of `keys` (or `keys` a prefix of them);
/// otherwise the ids cannot match and `false` is returned with nothing changed.
#[cfg_attr(not(feature = "v8"), allow(dead_code))]
pub(crate) fn restore_keys(keys: &[String]) -> bool {
    let existing = registry_keys();
    let common = existing.len().min(keys.len());
    if existing[..common] != keys[..common] {
        return false;
    }
    for key in &keys[common..] {
        let parts: Vec<&str> = key.split('\0').collect();
        let [locale, sensitivity, numeric, ignore, case_first] = parts[..] else {
            return false;
        };
        let spec = Spec {
            locale,
            sensitivity,
            numeric,
            ignore_punctuation: ignore == "true",
            case_first,
        };
        collator_id_for_key(&spec, key.clone());
    }
    true
}

pub(crate) fn compare(id: i32, a: &str, b: &str) -> i32 {
    REGISTRY.with(|reg| {
        let reg = reg.borrow();
        let ordering = match usize::try_from(id).ok().and_then(|i| reg.collators.get(i)) {
            Some(collator) => collator.compare(a, b),
            None => a.encode_utf16().cmp(b.encode_utf16()),
        };
        match ordering {
            Ordering::Less => -1,
            Ordering::Equal => 0,
            Ordering::Greater => 1,
        }
    })
}

/// Define `__znCollatorNew` / `__znCollatorCompare` and run the shim, which captures and removes
/// them. Must run before citeproc-js is loaded.
pub(crate) fn install(ctx: &Ctx<'_>) -> rquickjs::Result<()> {
    let globals = ctx.globals();
    globals.set(
        "__znCollatorNew",
        Function::new(
            ctx.clone(),
            |locale: String,
             sensitivity: String,
             numeric: String,
             ignore_punctuation: bool,
             case_first: String| {
                collator_id(&Spec {
                    locale: &locale,
                    sensitivity: &sensitivity,
                    numeric: &numeric,
                    ignore_punctuation,
                    case_first: &case_first,
                })
            },
        )?,
    )?;
    globals.set(
        "__znCollatorCompare",
        Function::new(ctx.clone(), |id: i32, a: String, b: String| {
            compare(id, &a, &b)
        })?,
    )?;
    ctx.eval::<(), _>(QUICKJS_INTL_SHIM_JS)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmp(spec: &Spec<'_>, a: &str, b: &str) -> i32 {
        compare(collator_id(spec), a, b)
    }

    const CITEPROC: Spec<'static> = Spec {
        locale: "en-US",
        sensitivity: "base",
        numeric: "true",
        ignore_punctuation: true,
        case_first: "",
    };

    #[test]
    fn citeproc_options_match_icu() {
        assert_eq!(cmp(&CITEPROC, "author2", "author10"), -1);
        assert_eq!(cmp(&CITEPROC, "ångström", "zoe"), -1);
        assert_eq!(cmp(&CITEPROC, "élise", "elise"), 0);
        assert_eq!(cmp(&CITEPROC, "delacroix", "de la cruz"), -1);
        // citeproc-js probes this to pick its sort-key separator.
        assert_eq!(cmp(&CITEPROC, "[x", "x"), 0);
    }

    #[test]
    fn default_options_are_tertiary() {
        let spec = Spec {
            locale: "",
            sensitivity: "variant",
            numeric: "",
            ignore_punctuation: false,
            case_first: "",
        };
        assert_eq!(cmp(&spec, "a", "A"), -1);
        assert_eq!(cmp(&spec, "a10", "a2"), -1);
        assert_eq!(cmp(&spec, "dale|", "daleb"), -1);
        assert_eq!(cmp(&spec, "same", "same"), 0);
    }

    #[test]
    fn locale_tailoring_and_invalid_tags() {
        let sv = Spec {
            locale: "sv",
            ..CITEPROC
        };
        // Swedish sorts å after z; English treats it as a.
        assert_eq!(cmp(&sv, "å", "z"), 1);
        assert_eq!(cmp(&CITEPROC, "å", "z"), -1);
        let bad = Spec {
            locale: "not a locale!",
            ..CITEPROC
        };
        assert_eq!(collator_id(&bad), -1);
    }
}
