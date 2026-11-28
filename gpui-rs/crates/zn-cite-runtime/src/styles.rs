//! Discovery and loading of `citeproc_commonjs.js`, CSL styles, and CSL locales.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

/// Discover `citeproc_commonjs.js` on disk.
///
/// Search order:
/// 1. `ZN_CITEPROC_JS` environment variable
/// 2. Executable-adjacent `vendor/citeproc_commonjs.js` (or `vendor/citeproc/citeproc_commonjs.js`)
/// 3. Workspace `core/node_modules/citeproc/citeproc_commonjs.js` (via CWD ancestors and `CARGO_MANIFEST_DIR`)
pub(crate) fn discover_citeproc_js() -> Option<PathBuf> {
    if let Ok(p) = env::var("ZN_CITEPROC_JS") {
        let candidate = PathBuf::from(p.trim());
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    if let Ok(exe) = env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            for rel in [
                "vendor/citeproc_commonjs.js",
                "vendor/citeproc/citeproc_commonjs.js",
            ] {
                let candidate = exe_dir.join(rel);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }

    if let Ok(cwd) = env::current_dir() {
        for ancestor in cwd.ancestors().take(6) {
            let candidate = ancestor.join("core/node_modules/citeproc/citeproc_commonjs.js");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    let manifest_rel = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../core/node_modules/citeproc/citeproc_commonjs.js");
    if manifest_rel.is_file() {
        return Some(manifest_rel);
    }

    None
}

#[derive(Debug, Clone)]
pub(crate) struct StyleRecord {
    pub id: String,
    pub title: String,
    pub xml: String,
    pub default_locale: String,
}

#[derive(Debug, Clone)]
pub(crate) struct StyleRegistry {
    styles: BTreeMap<String, StyleRecord>,
    locales: BTreeMap<String, String>,
    ordered_ids: Vec<String>,
}

const BUILTIN_STYLE_ORDER: &[&str] = &[
    "apa",
    "vancouver",
    "chicago-author-date",
    "ieee",
    "mla",
    "harvard-cite-them-right",
];

impl StyleRegistry {
    /// Load built-in minimal fallback styles, override with real CSL XML fixtures from
    /// `core/test/cite/fixtures/` and any user styles directory, and load `locales-en-US.xml`.
    pub fn load() -> Self {
        let mut styles: BTreeMap<String, StyleRecord> = BTreeMap::new();
        let mut locales: BTreeMap<String, String> = BTreeMap::new();

        // 1. Seed built-in minimal CSL 1.0.2 fallbacks so every standard style works offline.
        for &(id, title, xml) in BUILTIN_FALLBACK_STYLES {
            styles.insert(
                id.to_owned(),
                StyleRecord {
                    id: id.to_owned(),
                    title: title.to_owned(),
                    xml: xml.to_owned(),
                    default_locale: extract_default_locale(xml).unwrap_or_else(|| "en-US".to_owned()),
                },
            );
        }
        locales.insert("en-US".to_owned(), FALLBACK_LOCALE_EN_US.to_owned());

        // 2. Scan fixture directories and user style directories (later directories take priority).
        for dir in candidate_style_dirs() {
            load_styles_and_locales_from_dir(&dir, &mut styles, &mut locales);
        }

        // 3. Build stable display ordering: built-in styles first, then any extra discovered styles.
        let mut ordered_ids = Vec::with_capacity(styles.len());
        for &id in BUILTIN_STYLE_ORDER {
            if styles.contains_key(id) {
                ordered_ids.push(id.to_owned());
            }
        }
        for id in styles.keys() {
            if !ordered_ids.iter().any(|existing| existing == id) {
                ordered_ids.push(id.clone());
            }
        }

        Self {
            styles,
            locales,
            ordered_ids,
        }
    }

    pub fn available_styles(&self) -> Vec<(String, String)> {
        self.ordered_ids
            .iter()
            .filter_map(|id| self.styles.get(id))
            .map(|rec| (rec.id.clone(), rec.title.clone()))
            .collect()
    }

    /// Resolve a `style_id` (or raw XML string starting with `<`) into `(style_xml, default_locale)`.
    pub fn resolve_style(&self, style_id: &str) -> Result<(String, String)> {
        let trimmed = style_id.trim();
        if trimmed.is_empty() {
            return self.resolve_style("apa");
        }
        if trimmed.starts_with('<') {
            let loc = extract_default_locale(trimmed).unwrap_or_else(|| "en-US".to_owned());
            return Ok((trimmed.to_owned(), loc));
        }

        let normalized = trimmed
            .strip_suffix(".csl")
            .unwrap_or(trimmed)
            .to_ascii_lowercase();

        if let Some(rec) = self.styles.get(&normalized) {
            return Ok((rec.xml.clone(), rec.default_locale.clone()));
        }

        // Common aliases
        let alias = match normalized.as_str() {
            "apa7" | "apa-7" | "american-psychological-association" => Some("apa"),
            "chicago" => Some("chicago-author-date"),
            "harvard" => Some("harvard-cite-them-right"),
            "modern-language-association" => Some("mla"),
            _ => None,
        };
        if let Some(target) = alias {
            if let Some(rec) = self.styles.get(target) {
                return Ok((rec.xml.clone(), rec.default_locale.clone()));
            }
        }

        bail!("unknown CSL style '{style_id}'")
    }

    pub fn locale_xml(&self, lang: &str) -> &str {
        self.locales
            .get(lang)
            .or_else(|| self.locales.get("en-US"))
            .map(String::as_str)
            .unwrap_or(FALLBACK_LOCALE_EN_US)
    }

    pub fn all_locales_map(&self) -> std::collections::HashMap<String, String> {
        self.locales
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }
}

fn candidate_style_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();

    // Workspace fixtures first (lowest priority among disk sources, overrides built-in fallbacks).
    let manifest_fixtures =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../core/test/cite/fixtures");
    if manifest_fixtures.is_dir() {
        dirs.push(manifest_fixtures);
    }

    if let Ok(cwd) = env::current_dir() {
        for ancestor in cwd.ancestors().take(6) {
            let fixtures = ancestor.join("core/test/cite/fixtures");
            if fixtures.is_dir() && !dirs.iter().any(|d| same_dir(d, &fixtures)) {
                dirs.push(fixtures);
            }
        }
    }

    // Exe-adjacent styles/locales directories.
    if let Ok(exe) = env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            for rel in ["styles", "locales", "vendor/styles"] {
                let p = exe_dir.join(rel);
                if p.is_dir() {
                    dirs.push(p);
                }
            }
        }
    }

    // User styles directories (highest priority, can override defaults or add custom styles).
    if let Ok(profile) = env::var("USERPROFILE").or_else(|_| env::var("HOME")) {
        let home = PathBuf::from(profile);
        for rel in [".zinc/styles", ".zinc/locales", "Zotero/styles"] {
            let p = home.join(rel);
            if p.is_dir() {
                dirs.push(p);
            }
        }
    }
    if let Ok(appdata) = env::var("APPDATA") {
        let p = PathBuf::from(appdata).join("zinc/styles");
        if p.is_dir() {
            dirs.push(p);
        }
    }
    if let Ok(custom) = env::var("ZN_STYLES_DIR") {
        let p = PathBuf::from(custom.trim());
        if p.is_dir() {
            dirs.push(p);
        }
    }

    dirs
}

fn same_dir(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => a == b,
    }
}

fn load_styles_and_locales_from_dir(
    dir: &Path,
    styles: &mut BTreeMap<String, StyleRecord>,
    locales: &mut BTreeMap<String, String>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();

    for path in paths {
        if !path.is_file() {
            continue;
        }
        let Some(file_name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };

        if let Some(stem) = file_name.strip_suffix(".csl") {
            if let Ok(xml) = fs::read_to_string(&path) {
                if xml.contains("<style") {
                    let id = stem.to_ascii_lowercase();
                    let title = extract_style_title(&xml).unwrap_or_else(|| stem.to_owned());
                    let default_locale =
                        extract_default_locale(&xml).unwrap_or_else(|| "en-US".to_owned());
                    styles.insert(
                        id.clone(),
                        StyleRecord {
                            id,
                            title,
                            xml,
                            default_locale,
                        },
                    );
                }
            }
        } else if let Some(rest) = file_name.strip_prefix("locales-") {
            if let Some(lang) = rest.strip_suffix(".xml") {
                if let Ok(xml) = fs::read_to_string(&path) {
                    if xml.contains("<locale") {
                        locales.insert(lang.to_owned(), xml);
                    }
                }
            }
        }
    }
}

fn extract_style_title(xml: &str) -> Option<String> {
    let info_start = xml.find("<info")?;
    let info_slice = &xml[info_start..];
    let info_end = info_slice.find("</info>")?;
    let info = &info_slice[..info_end];
    let mut search = info;
    while let Some(pos) = search.find("<title") {
        let after = &search[pos..];
        let next_byte = after.as_bytes().get(6).copied();
        if matches!(next_byte, Some(b'>' | b' ' | b'\t' | b'\n' | b'\r')) {
            let gt = after.find('>')?;
            let content = &after[gt + 1..];
            let close = content.find("</title>")?;
            let raw = content[..close].trim();
            return if raw.is_empty() {
                None
            } else {
                Some(decode_xml_entities(raw))
            };
        }
        search = &after[6..];
    }
    None
}

fn extract_default_locale(xml: &str) -> Option<String> {
    let style_open = xml.find("<style")?;
    let rest = &xml[style_open..];
    let gt = rest.find('>')?;
    let tag = &rest[..gt];
    let key = "default-locale=\"";
    let start = tag.find(key)? + key.len();
    let end = tag[start..].find('"')?;
    let loc = tag[start..start + end].trim();
    if loc.is_empty() {
        None
    } else {
        Some(loc.to_owned())
    }
}

fn decode_xml_entities(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

// ---- Built-in minimal CSL 1.0.2 fallback styles & en-US locale --------------

const BUILTIN_FALLBACK_STYLES: &[(&str, &str, &str)] = &[
    (
        "apa",
        "American Psychological Association 7th edition",
        FALLBACK_APA_CSL,
    ),
    ("vancouver", "Vancouver", FALLBACK_VANCOUVER_CSL),
    (
        "chicago-author-date",
        "Chicago Manual of Style 17th edition (author-date)",
        FALLBACK_CHICAGO_AUTHOR_DATE_CSL,
    ),
    ("ieee", "IEEE", FALLBACK_IEEE_CSL),
    (
        "mla",
        "Modern Language Association 9th edition",
        FALLBACK_MLA_CSL,
    ),
    (
        "harvard-cite-them-right",
        "Cite Them Right 12th edition - Harvard",
        FALLBACK_HARVARD_CSL,
    ),
];

const FALLBACK_APA_CSL: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">
  <info>
    <title>American Psychological Association 7th edition</title>
    <id>http://www.zotero.org/styles/apa</id>
    <updated>2024-01-01T00:00:00+00:00</updated>
  </info>
  <macro name="author">
    <names variable="author">
      <name name-as-sort-order="all" and="symbol" initialize-with=". " delimiter=", " delimiter-precedes-last="always"/>
      <substitute>
        <names variable="editor"/>
        <text variable="title"/>
      </substitute>
    </names>
  </macro>
  <macro name="author-short">
    <names variable="author">
      <name form="short" and="symbol" delimiter=", "/>
      <substitute>
        <names variable="editor"/>
        <text variable="title"/>
      </substitute>
    </names>
  </macro>
  <macro name="issued">
    <choose>
      <if variable="issued">
        <date variable="issued">
          <date-part name="year"/>
        </date>
      </if>
      <else>
        <text term="no date" form="short"/>
      </else>
    </choose>
  </macro>
  <citation et-al-min="3" et-al-use-first="1" disambiguate-add-year-suffix="true">
    <layout prefix="(" suffix=")" delimiter="; ">
      <group delimiter=", ">
        <text macro="author-short"/>
        <text macro="issued"/>
      </group>
    </layout>
  </citation>
  <bibliography hanging-indent="true">
    <sort>
      <key macro="author"/>
      <key macro="issued"/>
    </sort>
    <layout suffix=".">
      <group delimiter=" ">
        <text macro="author"/>
        <text macro="issued" prefix="(" suffix=")."/>
        <text variable="title" suffix="."/>
        <group delimiter=", ">
          <text variable="container-title" font-style="italic"/>
          <group>
            <text variable="volume" font-style="italic"/>
            <text variable="issue" prefix="(" suffix=")"/>
          </group>
          <text variable="page"/>
        </group>
        <text variable="publisher"/>
        <text variable="DOI" prefix="https://doi.org/"/>
      </group>
    </layout>
  </bibliography>
</style>"#;

const FALLBACK_VANCOUVER_CSL: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">
  <info>
    <title>Vancouver</title>
    <id>http://www.zotero.org/styles/vancouver</id>
    <updated>2024-01-01T00:00:00+00:00</updated>
  </info>
  <macro name="author">
    <names variable="author">
      <name sort-separator=" " initialize-with="" name-as-sort-order="all" delimiter=", " delimiter-precedes-last="always"/>
      <substitute>
        <names variable="editor"/>
      </substitute>
    </names>
  </macro>
  <citation collapse="citation-number">
    <sort>
      <key variable="citation-number"/>
    </sort>
    <layout prefix="(" suffix=")" delimiter=",">
      <text variable="citation-number"/>
    </layout>
  </citation>
  <bibliography second-field-align="flush">
    <layout suffix=".">
      <text variable="citation-number" suffix=". "/>
      <group delimiter=". ">
        <text macro="author"/>
        <text variable="title"/>
        <group delimiter=" ">
          <text variable="container-title" form="short"/>
          <group delimiter=";">
            <date variable="issued">
              <date-part name="year"/>
            </date>
            <group>
              <text variable="volume"/>
              <text variable="issue" prefix="(" suffix=")"/>
              <text variable="page" prefix=":"/>
            </group>
          </group>
        </group>
        <text variable="DOI" prefix="doi:"/>
      </group>
    </layout>
  </bibliography>
</style>"#;

const FALLBACK_CHICAGO_AUTHOR_DATE_CSL: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">
  <info>
    <title>Chicago Manual of Style 17th edition (author-date)</title>
    <id>http://www.zotero.org/styles/chicago-author-date</id>
    <updated>2024-01-01T00:00:00+00:00</updated>
  </info>
  <macro name="author">
    <names variable="author">
      <name name-as-sort-order="first" and="text" sort-separator=", " delimiter=", " delimiter-precedes-last="always"/>
      <substitute>
        <names variable="editor"/>
        <text variable="title"/>
      </substitute>
    </names>
  </macro>
  <macro name="author-short">
    <names variable="author">
      <name form="short" and="text" delimiter=", "/>
      <substitute>
        <names variable="editor"/>
        <text variable="title"/>
      </substitute>
    </names>
  </macro>
  <macro name="year">
    <choose>
      <if variable="issued">
        <date variable="issued">
          <date-part name="year"/>
        </date>
      </if>
      <else>
        <text term="no date" form="short"/>
      </else>
    </choose>
  </macro>
  <citation et-al-min="4" et-al-use-first="1" disambiguate-add-year-suffix="true">
    <layout prefix="(" suffix=")" delimiter="; ">
      <group delimiter=" ">
        <text macro="author-short"/>
        <text macro="year"/>
      </group>
    </layout>
  </citation>
  <bibliography hanging-indent="true">
    <sort>
      <key macro="author"/>
      <key macro="year"/>
    </sort>
    <layout suffix=".">
      <group delimiter=". ">
        <text macro="author"/>
        <text macro="year"/>
        <text variable="title" quotes="true"/>
        <group delimiter=" ">
          <text variable="container-title" font-style="italic"/>
          <group>
            <text variable="volume"/>
            <text variable="issue" prefix=", no. "/>
          </group>
          <text variable="page" prefix=": "/>
        </group>
        <text variable="publisher"/>
        <text variable="DOI" prefix="https://doi.org/"/>
      </group>
    </layout>
  </bibliography>
</style>"#;

const FALLBACK_IEEE_CSL: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">
  <info>
    <title>IEEE</title>
    <id>http://www.zotero.org/styles/ieee</id>
    <updated>2024-01-01T00:00:00+00:00</updated>
  </info>
  <macro name="author">
    <names variable="author">
      <name initialize-with=". " delimiter=", " and="text"/>
      <substitute>
        <names variable="editor"/>
      </substitute>
    </names>
  </macro>
  <citation collapse="citation-number">
    <sort>
      <key variable="citation-number"/>
    </sort>
    <layout prefix="[" suffix="]" delimiter=", ">
      <text variable="citation-number"/>
    </layout>
  </citation>
  <bibliography second-field-align="flush">
    <layout suffix=".">
      <text variable="citation-number" prefix="[" suffix="] "/>
      <group delimiter=", ">
        <text macro="author"/>
        <text variable="title" quotes="true"/>
        <text variable="container-title" font-style="italic"/>
        <text variable="volume" prefix="vol. "/>
        <text variable="issue" prefix="no. "/>
        <text variable="page" prefix="pp. "/>
        <date variable="issued">
          <date-part name="year"/>
        </date>
        <text variable="DOI" prefix="doi: "/>
      </group>
    </layout>
  </bibliography>
</style>"#;

const FALLBACK_MLA_CSL: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">
  <info>
    <title>Modern Language Association 9th edition</title>
    <id>http://www.zotero.org/styles/mla</id>
    <updated>2024-01-01T00:00:00+00:00</updated>
  </info>
  <macro name="author">
    <names variable="author">
      <name name-as-sort-order="first" and="text" sort-separator=", " delimiter=", " delimiter-precedes-last="always"/>
      <substitute>
        <names variable="editor"/>
        <text variable="title"/>
      </substitute>
    </names>
  </macro>
  <macro name="author-short">
    <names variable="author">
      <name form="short" and="text" delimiter=", "/>
      <substitute>
        <names variable="editor"/>
        <text variable="title"/>
      </substitute>
    </names>
  </macro>
  <citation et-al-min="3" et-al-use-first="1">
    <layout prefix="(" suffix=")" delimiter="; ">
      <text macro="author-short"/>
    </layout>
  </citation>
  <bibliography hanging-indent="true">
    <sort>
      <key macro="author"/>
      <key variable="title"/>
    </sort>
    <layout suffix=".">
      <group delimiter=". ">
        <text macro="author"/>
        <text variable="title" quotes="true"/>
        <group delimiter=", ">
          <text variable="container-title" font-style="italic"/>
          <text variable="volume" prefix="vol. "/>
          <text variable="issue" prefix="no. "/>
          <date variable="issued">
            <date-part name="year"/>
          </date>
          <text variable="page" prefix="pp. "/>
        </group>
        <text variable="publisher"/>
        <text variable="DOI" prefix="https://doi.org/"/>
      </group>
    </layout>
  </bibliography>
</style>"#;

const FALLBACK_HARVARD_CSL: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">
  <info>
    <title>Cite Them Right 12th edition - Harvard</title>
    <id>http://www.zotero.org/styles/harvard-cite-them-right</id>
    <updated>2024-01-01T00:00:00+00:00</updated>
  </info>
  <macro name="author">
    <names variable="author">
      <name name-as-sort-order="all" and="text" sort-separator=", " initialize-with="." delimiter=", "/>
      <substitute>
        <names variable="editor"/>
        <text variable="title"/>
      </substitute>
    </names>
  </macro>
  <macro name="author-short">
    <names variable="author">
      <name form="short" and="text" delimiter=", "/>
      <substitute>
        <names variable="editor"/>
        <text variable="title"/>
      </substitute>
    </names>
  </macro>
  <macro name="year">
    <choose>
      <if variable="issued">
        <date variable="issued">
          <date-part name="year"/>
        </date>
      </if>
      <else>
        <text term="no date" form="short"/>
      </else>
    </choose>
  </macro>
  <citation et-al-min="4" et-al-use-first="1" disambiguate-add-year-suffix="true">
    <layout prefix="(" suffix=")" delimiter="; ">
      <group delimiter=", ">
        <text macro="author-short"/>
        <text macro="year"/>
      </group>
    </layout>
  </citation>
  <bibliography hanging-indent="true">
    <sort>
      <key macro="author"/>
      <key macro="year"/>
    </sort>
    <layout suffix=".">
      <group delimiter=" ">
        <text macro="author"/>
        <text macro="year" prefix="(" suffix=")"/>
        <text variable="title" quotes="true" suffix=","/>
        <text variable="container-title" font-style="italic" suffix=","/>
        <group>
          <text variable="volume"/>
          <text variable="issue" prefix="(" suffix=")"/>
          <text variable="page" prefix=", pp. "/>
        </group>
        <text variable="publisher"/>
        <text variable="DOI" prefix="Available at: https://doi.org/"/>
      </group>
    </layout>
  </bibliography>
</style>"#;

const FALLBACK_LOCALE_EN_US: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<locale xmlns="http://purl.org/net/xbiblio/csl" version="1.0" xml:lang="en-US">
  <style-options punctuation-in-quote="true"/>
  <date form="text">
    <date-part name="month" suffix=" "/>
    <date-part name="day" suffix=", "/>
    <date-part name="year"/>
  </date>
  <date form="numeric">
    <date-part name="month" form="numeric-leading-zeros" suffix="/"/>
    <date-part name="day" form="numeric-leading-zeros" suffix="/"/>
    <date-part name="year"/>
  </date>
  <terms>
    <term name="and">and</term>
    <term name="and" form="symbol">&amp;</term>
    <term name="et-al">et al.</term>
    <term name="ibid">ibid.</term>
    <term name="in">in</term>
    <term name="no date">no date</term>
    <term name="no date" form="short">n.d.</term>
    <term name="page" form="short">
      <single>p.</single>
      <multiple>pp.</multiple>
    </term>
    <term name="edition" form="short">ed.</term>
    <term name="editor" form="short">
      <single>ed.</single>
      <multiple>eds.</multiple>
    </term>
    <term name="open-quote">&#8220;</term>
    <term name="close-quote">&#8221;</term>
    <term name="open-inner-quote">&#8216;</term>
    <term name="close-inner-quote">&#8217;</term>
    <term name="page-range-delimiter">&#8211;</term>
    <term name="month-01">January</term>
    <term name="month-02">February</term>
    <term name="month-03">March</term>
    <term name="month-04">April</term>
    <term name="month-05">May</term>
    <term name="month-06">June</term>
    <term name="month-07">July</term>
    <term name="month-08">August</term>
    <term name="month-09">September</term>
    <term name="month-10">October</term>
    <term name="month-11">November</term>
    <term name="month-12">December</term>
    <term name="month-01" form="short">Jan.</term>
    <term name="month-02" form="short">Feb.</term>
    <term name="month-03" form="short">Mar.</term>
    <term name="month-04" form="short">Apr.</term>
    <term name="month-05" form="short">May</term>
    <term name="month-06" form="short">Jun.</term>
    <term name="month-07" form="short">Jul.</term>
    <term name="month-08" form="short">Aug.</term>
    <term name="month-09" form="short">Sep.</term>
    <term name="month-10" form="short">Oct.</term>
    <term name="month-11" form="short">Nov.</term>
    <term name="month-12" form="short">Dec.</term>
  </terms>
</locale>"#;
