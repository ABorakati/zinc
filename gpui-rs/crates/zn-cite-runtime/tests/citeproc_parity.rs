//! Output parity between citeproc-js and citeproc-rs, measured and enforced.
//!
//! Every (style x scenario) cell formats the same document through Zinc's document-session API
//! (`CiteRuntime::session_open`, the path the Word add-in uses) once with each engine, in HTML.
//! The two outputs are reduced to a canonical form and compared:
//!
//! * `=`  identical raw HTML
//! * `~`  cosmetic: raw HTML differs (whitespace, wrapper elements, classes, entities) but the
//!        text *and* the formatting runs Word receives (italic, bold, super/subscript,
//!        small caps, underline) are the same
//! * `m`  markup-only: same text, different formatting runs (visible in Word)
//! * `X`  real difference in text
//! * `E`  an engine failed, fell back to another engine, or only one of them failed
//!
//! The two engines must give byte-identical HTML: the test fails on any cell that is not `=`
//! unless a [`KNOWN`] entry tolerates it, and a KNOWN entry is only for a bug in citeproc-js
//! (what Zotero shows) that citeproc-rs deliberately does not copy, with the reason.
//! Allowlisted cells print as `~*` / `m*` / `X*` in the report. The report is printed (use `--nocapture`)
//! and written to `$ZN_PARITY_REPORT`, default `<target>/tmp/citeproc_parity_report.md`.
//!
//! Run:
//!   cargo test --release --offline --manifest-path gpui-rs/Cargo.toml -p zn-cite-runtime \
//!     --test citeproc_parity -- --nocapture
//!
//! Environment:
//! * `ZN_PARITY_REQUIRE_JS=1` (implied when `CI` is set): fail instead of skipping when
//!   `zinc-citeproc-worker` / the citeproc-js worker is unavailable.
//! * `ZN_PARITY_STRICT=1`: also fail when a [`KNOWN`] entry no longer matches any difference
//!   (keeps the allowlist from rotting).
//!
//! Styles given by id resolve through the runtime (the bundled official CSL styles, or a
//! user-installed style of the same id); styles given as XML are fixed files from this repo.
//! Both engines always receive identical style XML and items.

use std::fmt::Write as _;

use serde_json::{Value, json};
use zn_cite_format::{CiteCluster, CiteClusterItem, CiteOutputFormat, CiteRuntimeEngine};
use zn_cite_runtime::{CiteRuntime, CiteSessionKey};

const APA_XML: &str = include_str!("fixtures/apa.csl");
const VANCOUVER_XML: &str = include_str!("fixtures/vancouver.csl");
const IEEE_XML: &str = include_str!("fixtures/ieee.csl");
const CHICAGO_NOTE_XML: &str = include_str!("fixtures/chicago-note.csl");
const OSCOLA_XML: &str = include_str!("fixtures/oscola.csl");

// ---------------------------------------------------------------------------------------------
// Known differences (the allowlist). Each entry tolerates cells up to `up_to` for the matching
// style label / scenario ("*" matches all). Add an entry only with a reason; remove it when the
// difference is fixed (set ZN_PARITY_STRICT=1 to be told).
// ---------------------------------------------------------------------------------------------

struct Known {
    style: &'static str,
    scenario: &'static str,
    up_to: Class,
    reason: &'static str,
}

const KNOWN: &[Known] = &[Known {
    style: "nature",
    scenario: "dates",
    up_to: Class::Real,
    reason: "citeproc-js bug, kept out of citeproc-rs on purpose: for a year range in a localized \
             date with affixes (Nature: `<date form=\"text\" date-parts=\"year\" prefix=\"(\" \
             suffix=\")\"/>`), citeproc-js applies the affixes to the range end a second time and \
             prints \"(2019–(2021))\". The CSL spec puts a date's affixes around the whole date, \
             which citeproc-rs does: \"(2019–2021)\". Zotero (citeproc-js) shows the bug too.",
}];

// ---------------------------------------------------------------------------------------------
// Styles
// ---------------------------------------------------------------------------------------------

enum StyleSrc {
    Id(&'static str),
    Xml(&'static str),
}

struct StyleSpec {
    label: &'static str,
    src: StyleSrc,
}

const STYLES_XML: &[StyleSpec] = &[
    // Fixed CSL files shipped in the repo (deterministic).
    StyleSpec { label: "apa-xml", src: StyleSrc::Xml(APA_XML) },
    StyleSpec { label: "vancouver-xml", src: StyleSrc::Xml(VANCOUVER_XML) },
    StyleSpec { label: "ieee-xml", src: StyleSrc::Xml(IEEE_XML) },
    StyleSpec { label: "chicago-note-xml", src: StyleSrc::Xml(CHICAGO_NOTE_XML) },
    StyleSpec { label: "oscola-xml", src: StyleSrc::Xml(OSCOLA_XML) },
];

const STYLES_AUTHOR_DATE: &[StyleSpec] = &[
    // Author-date & author-page styles by id (built-in catalogue; "apa" is the app default).
    StyleSpec { label: "apa", src: StyleSrc::Id("apa") },
    StyleSpec { label: "chicago-ad", src: StyleSrc::Id("chicago-author-date") },
    StyleSpec { label: "harvard-ctr", src: StyleSrc::Id("harvard-cite-them-right") },
    StyleSpec { label: "mla", src: StyleSrc::Id("mla") },
];

const STYLES_NUMERIC: &[StyleSpec] = &[
    // Numeric styles by id.
    StyleSpec { label: "vancouver", src: StyleSrc::Id("vancouver") },
    StyleSpec { label: "ieee", src: StyleSrc::Id("ieee") },
    StyleSpec { label: "ama", src: StyleSrc::Id("american-medical-association") },
    StyleSpec { label: "nature", src: StyleSrc::Id("nature") },
];

const STYLES_NOTES_CHICAGO: &[StyleSpec] = &[
    // Note / footnote styles by id (Chicago family).
    StyleSpec { label: "chicago-note", src: StyleSrc::Id("chicago-note-bibliography") },
    StyleSpec { label: "chicago-fullnote", src: StyleSrc::Id("chicago-notes-bibliography") },
];

const STYLES_NOTES_OTHER: &[StyleSpec] = &[
    // Note / footnote styles by id (OSCOLA, MHRA, Turabian).
    StyleSpec { label: "oscola", src: StyleSrc::Id("oscola") },
    StyleSpec { label: "mhra", src: StyleSrc::Id("modern-humanities-research-association") },
    StyleSpec { label: "turabian", src: StyleSrc::Id("turabian-fullnote-bibliography") },
    // The one built-in style with `display="block"` (author block above each entry).
    StyleSpec { label: "aaa", src: StyleSrc::Id("american-anthropological-association") },
];

fn xml_is_note(xml: &str) -> bool {
    let start = xml.find("<style").unwrap_or(0);
    let end = xml[start..].find('>').map(|e| start + e).unwrap_or(xml.len());
    xml[start..end].contains("class=\"note\"")
}

// ---------------------------------------------------------------------------------------------
// Corpus
// ---------------------------------------------------------------------------------------------

fn corpus() -> Vec<Value> {
    let num = |id: &str, fam: &str, year: i64, n: i64| {
        json!({
            "id": id, "type": "article-journal",
            "title": format!("Numbered study {id}"),
            "author": [{ "family": fam, "given": "Pat" }],
            "container-title": "Journal of Tests", "volume": n.to_string(),
            "page": format!("{}-{}", 10 * n, 10 * n + 9),
            "issued": { "date-parts": [[year]] }
        })
    };
    vec![
        json!({
            "id": "art1", "type": "article-journal",
            "title": "Recovery after surgery: a randomised trial",
            "author": [{ "family": "Smith", "given": "Jane" }, { "family": "Jones", "given": "Alan B." }],
            "container-title": "New England Journal of Medicine",
            "container-title-short": "N Engl J Med",
            "volume": "388", "issue": "5", "page": "412-424",
            "DOI": "10.1056/NEJMoa2300001",
            "issued": { "date-parts": [[2023, 2, 2]] }
        }),
        json!({
            "id": "art2", "type": "article-journal",
            "title": "Outcomes of enhanced recovery pathways",
            "author": [{ "family": "Brown", "given": "Mary" }, { "family": "Lee", "given": "Kim" },
                       { "family": "Patel", "given": "Ravi" }],
            "container-title": "Journal of Tests", "volume": "7", "issue": "2", "page": "100-110",
            "issued": { "date-parts": [[2019, 6]] }
        }),
        json!({
            "id": "art3", "type": "article-journal",
            "title": "A multicentre consortium study with many authors",
            "author": [
                { "family": "Adams", "given": "Anna" }, { "family": "Baker", "given": "Ben" },
                { "family": "Clark", "given": "Cara" }, { "family": "Davis", "given": "Dan" },
                { "family": "Evans", "given": "Eve" }, { "family": "Foster", "given": "Finn" },
                { "family": "Green", "given": "Gus" }
            ],
            "container-title": "Lancet Tests", "volume": "12", "page": "1-15",
            "issued": { "date-parts": [[2021]] }
        }),
        json!({
            "id": "book1", "type": "book", "title": "A history of the sea",
            "author": [{ "family": "Garcia", "given": "Maria" }],
            "publisher": "Test Press", "publisher-place": "London", "edition": "2",
            "issued": { "date-parts": [[2018]] }
        }),
        json!({
            "id": "book2", "type": "book", "title": "Handbook of methods",
            "editor": [{ "family": "Taylor", "given": "Chris" }],
            "publisher": "Springer", "publisher-place": "Berlin",
            "issued": { "date-parts": [[2016]] }
        }),
        json!({
            "id": "chap1", "type": "chapter", "title": "Sampling in practice",
            "author": [{ "family": "Nguyen", "given": "Linh" }],
            "editor": [{ "family": "Taylor", "given": "Chris" }],
            "container-title": "Handbook of methods", "page": "45-67",
            "publisher": "Springer", "publisher-place": "Berlin",
            "issued": { "date-parts": [[2016]] }
        }),
        json!({
            "id": "conf1", "type": "paper-conference", "title": "Fast citation formatting",
            "author": [{ "family": "Kim", "given": "Soo" }],
            "container-title": "Proceedings of the 12th Conference on Tests", "page": "1-8",
            "publisher-place": "Oslo",
            "issued": { "date-parts": [[2022]] }
        }),
        json!({
            "id": "web1", "type": "webpage", "title": "Guidance on hand hygiene",
            "container-title": "Example Health Site", "URL": "https://example.org/hygiene",
            "accessed": { "date-parts": [[2024, 3, 1]] },
            "issued": { "date-parts": [[2021, 6]] }
        }),
        json!({
            "id": "thesis1", "type": "thesis", "title": "Models of recovery",
            "author": [{ "family": "Walker", "given": "Sam" }],
            "genre": "PhD thesis", "publisher": "University of Leeds",
            "issued": { "date-parts": [[2015]] }
        }),
        // Zotero-shaped item with a single-field (institutional) creator.
        json!({
            "key": "corp1", "itemType": "report",
            "title": "Global report on infection prevention",
            "creators": [{ "creatorType": "author", "name": "World Health Organization", "fieldMode": 1 }],
            "institution": "World Health Organization", "place": "Geneva",
            "reportNumber": "WHO/2022.1", "date": "2022"
        }),
        json!({
            "id": "lit1", "type": "report", "title": "Standards for surgical practice",
            "author": [{ "literal": "Royal College of Surgeons" }],
            "publisher": "RCS", "issued": { "date-parts": [[2019]] }
        }),
        json!({
            "id": "news1", "type": "article-newspaper", "title": "Hospitals trial new pathway",
            "author": [{ "family": "Hughes", "given": "Dana" }],
            "container-title": "The Guardian", "page": "A4",
            "issued": { "date-parts": [[2020, 5, 17]] }
        }),
        json!({
            "id": "newsr1", "type": "article-newspaper", "title": "Three-day summit ends",
            "author": [{ "family": "Hughes", "given": "Dana" }],
            "container-title": "The Guardian",
            "issued": { "date-parts": [[2020, 5, 3], [2020, 5, 5]] }
        }),
        json!({
            "id": "noauth1", "type": "book", "title": "The compendium of everything",
            "publisher": "Anon Press", "issued": { "date-parts": [[2017]] }
        }),
        // Names with particles, non-Latin scripts and diacritics.
        json!({
            "id": "particle1", "type": "article-journal", "title": "Dyke construction",
            "author": [{ "family": "van der Berg", "given": "Jan" }],
            "container-title": "Journal of Tests", "volume": "3", "page": "5-9",
            "issued": { "date-parts": [[2014]] }
        }),
        json!({
            "id": "particle2", "type": "book", "title": "La vida en el mar",
            "author": [{ "family": "de la Cruz", "given": "Maria" }],
            "publisher": "Editorial Sol", "issued": { "date-parts": [[2015]] }
        }),
        json!({
            "id": "cjk1", "type": "article-journal", "title": "深度学习研究",
            "author": [{ "family": "王", "given": "小明" }],
            "container-title": "计算机学报", "volume": "43", "page": "1-20",
            "issued": { "date-parts": [[2020]] }
        }),
        json!({
            "id": "cyr1", "type": "book", "title": "Теория вероятностей",
            "author": [{ "family": "Иванов", "given": "Иван" }],
            "publisher": "Наука", "publisher-place": "Москва",
            "issued": { "date-parts": [[2012]] }
        }),
        json!({
            "id": "acc1", "type": "article-journal", "title": "Über die Wärme",
            "author": [{ "family": "Müller", "given": "Jürgen" }, { "family": "Ångström", "given": "Åsa" },
                       { "family": "O'Brien", "given": "Seán" }],
            "container-title": "Annalen der Physik", "volume": "9", "page": "1-12",
            "issued": { "date-parts": [[2011]] }
        }),
        // Characters the HTML writers escape or convert: & < >, straight quotes, Unicode
        // superscripts (each becomes <sup>) and subscripts (kept as they are), a double space.
        json!({
            "id": "chars1", "type": "article-journal",
            "title": "Uptake of CO₂ and H₂O in 2ⁿᵈ-generation crops™: yields <5% & \"field\" trials",
            "author": [{ "family": "D'Arcy", "given": "Ellen" }],
            "container-title": "Revue d'écologie  appliquée", "volume": "3", "page": "7-19",
            "issued": { "date-parts": [[2022]] }
        }),
        // Dates.
        json!({
            "id": "range1", "type": "article-journal", "title": "A multi-year cohort",
            "author": [{ "family": "Quinn", "given": "Ada" }],
            "container-title": "Journal of Tests", "volume": "1", "page": "1-2",
            "issued": { "date-parts": [[2019], [2021]] }
        }),
        json!({
            "id": "circa1", "type": "book", "title": "Old maps of the coast",
            "author": [{ "family": "Archer", "given": "Bo" }],
            "publisher": "Heritage Press",
            "issued": { "date-parts": [[1850]], "circa": true }
        }),
        json!({
            "id": "nodate1", "type": "article-journal", "title": "An undated note",
            "author": [{ "family": "Young", "given": "Eli" }],
            "container-title": "Journal of Tests", "volume": "2", "page": "3-4"
        }),
        // Disambiguation: year-suffix, add-givenname, add-names.
        json!({ "id": "ys1", "type": "article-journal", "title": "Alpha findings",
                "author": [{ "family": "Nakamura", "given": "Ken" }],
                "container-title": "Journal of Tests", "volume": "4", "page": "1-9",
                "issued": { "date-parts": [[2021]] } }),
        json!({ "id": "ys2", "type": "article-journal", "title": "Beta findings",
                "author": [{ "family": "Nakamura", "given": "Ken" }],
                "container-title": "Journal of Tests", "volume": "5", "page": "10-19",
                "issued": { "date-parts": [[2021]] } }),
        json!({ "id": "dg1", "type": "article-journal", "title": "Cohort effects",
                "author": [{ "family": "Okafor", "given": "Chidi" }],
                "container-title": "Journal of Tests", "volume": "6", "page": "1-9",
                "issued": { "date-parts": [[2018]] } }),
        json!({ "id": "dg2", "type": "article-journal", "title": "Dose effects",
                "author": [{ "family": "Okafor", "given": "Ada" }],
                "container-title": "Journal of Tests", "volume": "6", "page": "20-29",
                "issued": { "date-parts": [[2018]] } }),
        json!({ "id": "dn1", "type": "article-journal", "title": "Sampling bias",
                "author": [{ "family": "Rossi", "given": "Marco" }, { "family": "Bianchi", "given": "Luca" }],
                "container-title": "Journal of Tests", "volume": "8", "page": "1-9",
                "issued": { "date-parts": [[2017]] } }),
        json!({ "id": "dn2", "type": "article-journal", "title": "Sampling variance",
                "author": [{ "family": "Rossi", "given": "Marco" }, { "family": "Verdi", "given": "Anna" }],
                "container-title": "Journal of Tests", "volume": "8", "page": "10-19",
                "issued": { "date-parts": [[2017]] } }),
        json!({ "id": "dn3", "type": "article-journal", "title": "Sampling theory",
                "author": [{ "family": "Rossi", "given": "Marco" }, { "family": "Bianchi", "given": "Luca" },
                           { "family": "Verdi", "given": "Anna" }],
                "container-title": "Journal of Tests", "volume": "8", "page": "20-29",
                "issued": { "date-parts": [[2017]] } }),
        // Numeric collapsing.
        num("num1", "Abbott", 2001, 1),
        num("num2", "Baker", 2002, 2),
        num("num3", "Carter", 2003, 3),
        num("num4", "Dixon", 2004, 4),
        num("num5", "Evans", 2005, 5),
        num("num6", "Foster", 2006, 6),
    ]
}

// ---------------------------------------------------------------------------------------------
// Scenarios
// ---------------------------------------------------------------------------------------------

struct Scenario {
    name: &'static str,
    clusters: Vec<Vec<CiteClusterItem>>,
    /// Footnote number per cluster for note styles (default 1, 2, 3, ...).
    notes: Option<Vec<u32>>,
    /// An item edited after opening (Word "refresh after one item changes").
    edit: Option<Value>,
}

fn it(id: &str) -> CiteClusterItem {
    CiteClusterItem { id: id.to_owned(), ..Default::default() }
}

fn loc(id: &str, locator: &str, label: Option<&str>) -> CiteClusterItem {
    CiteClusterItem {
        id: id.to_owned(),
        locator: Some(locator.to_owned()),
        label: label.map(str::to_owned),
        ..Default::default()
    }
}

fn singles(ids: &[&str]) -> Vec<Vec<CiteClusterItem>> {
    ids.iter().map(|i| vec![it(i)]).collect()
}

fn multi(groups: &[&[&str]]) -> Vec<Vec<CiteClusterItem>> {
    groups.iter().map(|g| g.iter().map(|i| it(i)).collect()).collect()
}

fn scenarios() -> Vec<Scenario> {
    let plain = |name: &'static str, clusters: Vec<Vec<CiteClusterItem>>| Scenario {
        name,
        clusters,
        notes: None,
        edit: None,
    };

    let locators = vec![
        vec![loc("art1", "23", None)],
        vec![loc("art1", "23-25", Some("page"))],
        vec![loc("book1", "4", Some("chapter"))],
        vec![loc("book1", "12", Some("paragraph"))],
        vec![loc("book1", "4.2", Some("section"))],
        vec![loc("book1", "2", Some("volume"))],
        vec![loc("art2", "3", Some("figure"))],
        vec![CiteClusterItem {
            prefix: Some("see".into()),
            suffix: Some("for details".into()),
            ..it("art1")
        }],
        vec![CiteClusterItem { suppress_author: true, ..it("art1") }],
        vec![CiteClusterItem { author_only: true, ..it("art1") }],
        vec![CiteClusterItem { suppress_author: true, ..loc("art1", "7", None) }],
        vec![
            CiteClusterItem { prefix: Some("cf.".into()), ..it("art1") },
            CiteClusterItem { suffix: Some("passim".into()), ..loc("art2", "9", None) },
        ],
        vec![loc("art1", "3", None), loc("book1", "5", None)],
    ];

    // The same sequence is used for in-text styles (position is ignored) and note styles
    // (ibid., ibid. with a different locator, subsequent, first reference, multi-item notes).
    let position = vec![
        vec![it("art1")],
        vec![it("book1")],
        vec![it("art1")],
        vec![it("art1")],
        vec![loc("art1", "5", None)],
        vec![loc("art1", "5", None)],
        vec![loc("art1", "9", None)],
        vec![it("book1")],
        vec![loc("book1", "3", None)],
        vec![it("art1"), it("book1")],
        vec![it("art1"), it("book1")],
        vec![it("art2")],
        vec![it("art1")],
    ];

    let long_ids = [
        "art1", "art2", "art3", "book1", "chap1", "conf1", "thesis1", "corp1", "news1", "num1",
        "num2", "num3",
    ];
    let long_doc: Vec<Vec<CiteClusterItem>> = (0..40)
        .map(|i| {
            let mut c = vec![it(long_ids[i % long_ids.len()])];
            if i % 5 == 4 {
                c.push(it(long_ids[(i + 3) % long_ids.len()]));
            }
            if i % 7 == 3 {
                c[0].locator = Some((i + 2).to_string());
            }
            c
        })
        .collect();
    let edited = json!({
        "id": "art1", "type": "article-journal",
        "title": "Recovery after surgery: a randomised trial (updated)",
        "author": [{ "family": "Smith", "given": "Jane" }, { "family": "Jones", "given": "Alan B." },
                   { "family": "Zhao", "given": "Wei" }],
        "container-title": "New England Journal of Medicine",
        "volume": "389", "issue": "1", "page": "1-12",
        "issued": { "date-parts": [[2024, 1, 4]] }
    });

    vec![
        plain(
            "item_types",
            singles(&[
                "art1", "book1", "book2", "chap1", "conf1", "web1", "thesis1", "corp1", "lit1",
                "news1", "noauth1",
            ]),
        ),
        plain("creators", singles(&["art1", "art2", "art3", "corp1", "lit1", "noauth1", "book2"])),
        plain("name_particles", singles(&["particle1", "particle2"])),
        plain("non_latin", singles(&["cjk1", "cyr1", "acc1"])),
        plain("special_chars", singles(&["chars1", "art1", "chars1"])),
        plain(
            "dates",
            singles(&["range1", "circa1", "nodate1", "newsr1", "news1", "web1", "art1"]),
        ),
        plain("locators_affixes", locators),
        plain(
            "disambig_year_suffix",
            multi(&[&["ys1"], &["ys2"], &["ys1", "ys2"], &["ys1"]]),
        ),
        plain("disambig_givenname", multi(&[&["dg1"], &["dg2"], &["dg1", "dg2"]])),
        plain(
            "disambig_names",
            multi(&[&["dn1"], &["dn2"], &["dn3"], &["dn1", "dn2"], &["dn3", "dn1"]]),
        ),
        plain(
            "numeric_collapse",
            multi(&[
                &["num1", "num2", "num3", "num4", "num6"],
                &["num2"],
                &["num4", "num2"],
                &["num6", "num1"],
                &["num1", "num3", "num5"],
            ]),
        ),
        plain("position_sequence", position),
        Scenario {
            name: "same_footnote_two_clusters",
            clusters: singles(&["art1", "book1", "art1", "art1"]),
            notes: Some(vec![1, 2, 2, 4]),
            edit: None,
        },
        Scenario { name: "long_document_edit", clusters: long_doc, notes: None, edit: Some(edited) },
    ]
}

// ---------------------------------------------------------------------------------------------
// Running one engine
// ---------------------------------------------------------------------------------------------

struct DocOut {
    citations: Vec<String>,
    bibliography: String,
}

struct CellRun {
    open: DocOut,
    edited: Option<DocOut>,
}

fn run_engine(
    rt: &CiteRuntime,
    engine: CiteRuntimeEngine,
    style_id: &str,
    note: bool,
    sc: &Scenario,
    items: &[Value],
) -> Result<CellRun, String> {
    let clusters: Vec<CiteCluster> = sc
        .clusters
        .iter()
        .enumerate()
        .map(|(i, its)| CiteCluster {
            id: format!("k{i}"),
            items: its.clone(),
            note_index: note.then(|| {
                sc.notes.as_ref().and_then(|n| n.get(i).copied()).unwrap_or(i as u32 + 1)
            }),
            unsorted: false,
        })
        .collect();
    let tag = match engine {
        CiteRuntimeEngine::CiteprocJs => "js",
        CiteRuntimeEngine::CiteprocRs => "rs",
        CiteRuntimeEngine::Hayagriva => "hg",
    };
    let doc_id = format!("parity-{}-{tag}", sc.name);
    let key = CiteSessionKey::new(&doc_id, style_id, None, CiteOutputFormat::Html);

    let result = (|| -> Result<CellRun, String> {
        let upd = rt
            .session_open(&key, engine, items, &clusters, &[], true)
            .map_err(|e| format!("{tag} session_open: {e:#}"))?;
        if upd.engine_used != engine {
            return Err(format!("{tag}: ran on {:?} instead of {engine:?}", upd.engine_used));
        }
        let open = DocOut {
            citations: upd.citations.ok_or_else(|| format!("{tag}: no citations returned"))?,
            bibliography: upd.bibliography.unwrap_or_default(),
        };
        let edited = match &sc.edit {
            None => None,
            Some(item) => {
                let upd = rt
                    .session_update_items(&key, std::slice::from_ref(item), true)
                    .map_err(|e| format!("{tag} session_update_items: {e:#}"))?;
                if upd.engine_used != engine {
                    return Err(format!("{tag}: edit ran on {:?}", upd.engine_used));
                }
                let citations = rt
                    .session_citations(&key)
                    .map_err(|e| format!("{tag} session_citations: {e:#}"))?
                    .into_iter()
                    .map(|(_, text)| text)
                    .collect();
                let bibliography = rt
                    .session_bibliography(&key)
                    .map_err(|e| format!("{tag} session_bibliography: {e:#}"))?;
                Some(DocOut { citations, bibliography })
            }
        };
        Ok(CellRun { open, edited })
    })();
    rt.session_close(&key);
    result
}

// ---------------------------------------------------------------------------------------------
// Canonical form
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Class {
    Identical,
    Cosmetic,
    Markup,
    Real,
    Error,
}

impl Class {
    fn symbol(self) -> &'static str {
        match self {
            Class::Identical => "=",
            Class::Cosmetic => "~",
            Class::Markup => "m",
            Class::Real => "X",
            Class::Error => "E",
        }
    }
}

const F_I: u8 = 1;
const F_B: u8 = 2;
const F_SUP: u8 = 4;
const F_SUB: u8 = 8;
const F_SC: u8 = 16;
const F_U: u8 = 32;
const MARK: char = '\u{E000}';

struct Canon {
    plain: String,
    /// What Word is given: the formatting runs rendered as RTF.
    rtf: String,
}

fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(p) = rest.find('&') {
        out.push_str(&rest[..p]);
        let after = &rest[p + 1..];
        if let Some(semi) = after.find(';').filter(|&k| k <= 10) {
            let ent = &after[..semi];
            let rep: Option<char> = match ent {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some('\u{a0}'),
                _ => ent
                    .strip_prefix("#x")
                    .or_else(|| ent.strip_prefix("#X"))
                    .and_then(|h| u32::from_str_radix(h, 16).ok())
                    .or_else(|| ent.strip_prefix('#').and_then(|d| d.parse::<u32>().ok()))
                    .and_then(char::from_u32),
            };
            if let Some(c) = rep {
                out.push(c);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}

/// `(set, clear)` formatting flags an opening tag applies.
fn tag_flags(name: &str, attrs: &str) -> (u8, u8) {
    let a: String = attrs.to_ascii_lowercase().chars().filter(|c| !c.is_whitespace()).collect();
    let (mut set, mut clear) = (0u8, 0u8);
    match name {
        "i" | "em" => set |= F_I,
        "b" | "strong" => set |= F_B,
        "sup" => set |= F_SUP,
        "sub" => set |= F_SUB,
        "u" => set |= F_U,
        _ => {}
    }
    if a.contains("font-style:italic") {
        set |= F_I;
    }
    if a.contains("font-style:normal") {
        clear |= F_I;
    }
    if a.contains("font-weight:bold") {
        set |= F_B;
    }
    if a.contains("font-weight:normal") {
        clear |= F_B;
    }
    if a.contains("font-variant:small-caps") {
        set |= F_SC;
    }
    if a.contains("font-variant:normal") {
        clear |= F_SC;
    }
    if a.contains("vertical-align:super") {
        set |= F_SUP;
    }
    if a.contains("vertical-align:sub") {
        set |= F_SUB;
    }
    if a.contains("vertical-align:baseline") {
        clear |= F_SUP | F_SUB;
    }
    if a.contains("text-decoration:underline") {
        set |= F_U;
    }
    if a.contains("text-decoration:none") {
        clear |= F_U;
    }
    (set, clear)
}

fn canon(html: &str) -> Canon {
    let mut stack: Vec<u8> = vec![0];
    let mut chars: Vec<(char, u8)> = Vec::new();
    let mut text = String::new();

    fn flush(text: &mut String, flags: u8, chars: &mut Vec<(char, u8)>) {
        if text.is_empty() {
            return;
        }
        for c in decode_entities(text).chars() {
            if c.is_whitespace() {
                chars.push((' ', 0));
            } else {
                chars.push((c, flags));
            }
        }
        text.clear();
    }

    let b = html.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'<' {
            if let Some(rel) = html[i..].find('>') {
                flush(&mut text, *stack.last().unwrap_or(&0), &mut chars);
                let inner = html[i + 1..i + rel].trim();
                i += rel + 1;
                if inner.starts_with('!') || inner.starts_with('?') {
                    continue;
                }
                let closing = inner.starts_with('/');
                let body = inner.trim_start_matches('/');
                let name_end = body
                    .find(|c: char| !c.is_ascii_alphanumeric())
                    .unwrap_or(body.len());
                let name = body[..name_end].to_ascii_lowercase();
                let attrs = &body[name_end..];
                let self_close = inner.ends_with('/');
                if closing {
                    if name != "br" && stack.len() > 1 {
                        stack.pop();
                    }
                    continue;
                }
                if name == "br" {
                    chars.push((MARK, 0));
                    continue;
                }
                let al = attrs.to_ascii_lowercase();
                if name == "div" && al.contains("csl-entry") {
                    chars.push((MARK, 0));
                } else if al.contains("csl-block") {
                    chars.push((MARK, 0));
                } else if al.contains("csl-left-margin")
                    || al.contains("csl-right-inline")
                    || al.contains("csl-indent")
                {
                    chars.push((' ', 0));
                }
                if self_close || matches!(name.as_str(), "img" | "hr" | "input" | "meta" | "link") {
                    continue;
                }
                let (set, clear) = tag_flags(&name, attrs);
                let top = *stack.last().unwrap_or(&0);
                stack.push((top & !clear) | set);
                continue;
            }
        }
        // Text up to the next '<' (always at least the current character; `i` is on a char boundary).
        let next = html[i..]
            .char_indices()
            .skip(1)
            .find(|(_, c)| *c == '<')
            .map(|(r, _)| i + r)
            .unwrap_or(html.len());
        text.push_str(&html[i..next]);
        i = next;
    }
    flush(&mut text, *stack.last().unwrap_or(&0), &mut chars);

    // Collapse whitespace; boundaries swallow adjacent spaces and repeat only once.
    let mut norm: Vec<(char, u8)> = Vec::with_capacity(chars.len());
    for (c, f) in chars {
        match c {
            ' ' => {
                if !matches!(norm.last(), None | Some((' ', _)) | Some((MARK, _))) {
                    norm.push((' ', 0));
                }
            }
            MARK => {
                if matches!(norm.last(), Some((' ', _))) {
                    norm.pop();
                }
                if !matches!(norm.last(), None | Some((MARK, _))) {
                    norm.push((MARK, 0));
                }
            }
            _ => norm.push((c, f)),
        }
    }
    while matches!(norm.last(), Some((' ', _)) | Some((MARK, _))) {
        norm.pop();
    }

    let plain: String = norm.iter().map(|(c, _)| if *c == MARK { '\n' } else { *c }).collect();

    // Runs of equal formatting -> RTF.
    let mut rtf = String::new();
    let mut idx = 0;
    while idx < norm.len() {
        let f = norm[idx].1;
        let mut j = idx;
        let mut run = String::new();
        while j < norm.len() && norm[j].1 == f {
            let c = norm[j].0;
            match c {
                MARK => run.push_str("\\par "),
                '\\' => run.push_str("\\\\"),
                '{' => run.push_str("\\{"),
                '}' => run.push_str("\\}"),
                c if (c as u32) < 128 => run.push(c),
                c => {
                    let mut buf = [0u16; 2];
                    for u in c.encode_utf16(&mut buf) {
                        let _ = write!(run, "\\u{}?", *u as i16);
                    }
                }
            }
            j += 1;
        }
        if f == 0 {
            rtf.push_str(&run);
        } else {
            rtf.push('{');
            if f & F_I != 0 {
                rtf.push_str("\\i");
            }
            if f & F_B != 0 {
                rtf.push_str("\\b");
            }
            if f & F_SUP != 0 {
                rtf.push_str("\\super");
            }
            if f & F_SUB != 0 {
                rtf.push_str("\\sub");
            }
            if f & F_SC != 0 {
                rtf.push_str("\\scaps");
            }
            if f & F_U != 0 {
                rtf.push_str("\\ul");
            }
            rtf.push(' ');
            rtf.push_str(&run);
            rtf.push('}');
        }
        idx = j;
    }
    Canon { plain, rtf }
}

fn classify(js: &str, rs: &str) -> Class {
    if js == rs {
        return Class::Identical;
    }
    let (a, b) = (canon(js), canon(rs));
    if a.plain != b.plain {
        Class::Real
    } else if a.rtf != b.rtf {
        Class::Markup
    } else {
        Class::Cosmetic
    }
}

// ---------------------------------------------------------------------------------------------
// Comparison and report
// ---------------------------------------------------------------------------------------------

struct Diff {
    place: String,
    class: Class,
    js: String,
    rs: String,
    /// The raw HTML each engine returned (what a cosmetic difference is made of).
    raw: Option<(String, String)>,
}

struct Cell {
    style: &'static str,
    scenario: &'static str,
    class: Class,
    diffs: Vec<Diff>,
}

fn show(html: &str, class: Class) -> String {
    let c = canon(html);
    let t = c.plain.replace('\n', " | ");
    if class == Class::Markup { format!("{t}   [runs: {}]", c.rtf.replace('\n', " | ")) } else { t }
}

fn compare_docs(phase: &str, js: &DocOut, rs: &DocOut, diffs: &mut Vec<Diff>) {
    if js.citations.len() != rs.citations.len() {
        diffs.push(Diff {
            place: format!("{phase}: cluster count"),
            class: Class::Real,
            js: js.citations.len().to_string(),
            rs: rs.citations.len().to_string(),
            raw: None,
        });
    }
    let mut push = |place: String, class: Class, a: &str, b: &str| {
        if class != Class::Identical {
            diffs.push(Diff {
                place,
                class,
                js: show(a, class),
                rs: show(b, class),
                raw: Some((a.to_owned(), b.to_owned())),
            });
        }
    };
    for (i, (a, b)) in js.citations.iter().zip(&rs.citations).enumerate() {
        push(format!("{phase}: cluster {i}"), classify(a, b), a, b);
    }
    push(
        format!("{phase}: bibliography"),
        classify(&js.bibliography, &rs.bibliography),
        &js.bibliography,
        &rs.bibliography,
    );
}

fn compare(
    style: &'static str,
    scenario: &'static str,
    js: Result<CellRun, String>,
    rs: Result<CellRun, String>,
) -> Cell {
    let mut diffs = Vec::new();
    let class = match (js, rs) {
        (Ok(a), Ok(b)) => {
            compare_docs("open", &a.open, &b.open, &mut diffs);
            if let (Some(ea), Some(eb)) = (&a.edited, &b.edited) {
                compare_docs("after edit", ea, eb, &mut diffs);
            }
            diffs.iter().map(|d| d.class).max().unwrap_or(Class::Identical)
        }
        (ja, rb) => {
            let msg = |r: Result<CellRun, String>| r.err().unwrap_or_else(|| "ok".to_owned());
            diffs.push(Diff {
                place: "engine".to_owned(),
                class: Class::Error,
                js: msg(ja),
                rs: msg(rb),
                raw: None,
            });
            Class::Error
        }
    };
    Cell { style, scenario, class, diffs }
}

fn matches(pat: &str, v: &str) -> bool {
    pat == "*" || pat == v
}

fn allowed(c: &Cell) -> Class {
    KNOWN
        .iter()
        .filter(|k| matches(k.style, c.style) && matches(k.scenario, c.scenario))
        .map(|k| k.up_to)
        .fold(Class::Identical, |a, b| a.max(b))
}

fn report(cells: &[Cell], styles: &[&'static str], scenarios: &[&'static str]) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# citeproc-js vs citeproc-rs parity\n");
    let _ = writeln!(
        out,
        "`=` identical, `~` cosmetic (same text and Word runs), `m` markup-only, `X` real text \
         difference, `E` engine error/fallback. `*` = tolerated by a KNOWN entry.\n"
    );
    let mut counts = [0usize; 5];
    for c in cells {
        counts[c.class as usize] += 1;
    }
    let _ = writeln!(
        out,
        "Cells: {} total: {} identical, {} cosmetic, {} markup-only, {} real, {} error\n",
        cells.len(),
        counts[0],
        counts[1],
        counts[2],
        counts[3],
        counts[4]
    );
    let _ = write!(out, "| scenario |");
    for s in styles {
        let _ = write!(out, " {s} |");
    }
    let _ = writeln!(out);
    let _ = write!(out, "|---|");
    for _ in styles {
        let _ = write!(out, ":-:|");
    }
    let _ = writeln!(out);
    for sc in scenarios {
        let _ = write!(out, "| {sc} |");
        for st in styles {
            let cell = cells.iter().find(|c| c.style == *st && c.scenario == *sc);
            let sym = cell
                .map(|c| {
                    let star = if c.class > Class::Identical && c.class <= allowed(c) { "*" } else { "" };
                    format!("{}{star}", c.class.symbol())
                })
                .unwrap_or_default();
            let _ = write!(out, " {sym} |");
        }
        let _ = writeln!(out);
    }
    let _ = writeln!(out, "\n## Differences\n");
    for c in cells.iter().filter(|c| c.class > Class::Cosmetic) {
        let tol = if c.class <= allowed(c) { " (tolerated)" } else { "" };
        let _ = writeln!(out, "### {} / {} : {}{tol}\n", c.style, c.scenario, c.class.symbol());
        for d in c.diffs.iter().filter(|d| d.class > Class::Cosmetic).take(4) {
            let _ = writeln!(out, "- {} [{}]\n  - js: {}\n  - rs: {}", d.place, d.class.symbol(), d.js, d.rs);
        }
        let _ = writeln!(out);
    }
    // Same text and Word runs, different raw HTML: the first such place per cell, verbatim.
    let _ = writeln!(out, "## Cosmetic differences (raw HTML, up to 3 places per cell)\n");
    for c in cells.iter().filter(|c| c.class == Class::Cosmetic) {
        for d in c.diffs.iter().filter(|d| d.class == Class::Cosmetic).take(3) {
            if let Some((js, rs)) = &d.raw {
                let _ = writeln!(
                    out,
                    "### {} / {} : {}\n\n```text\njs: {js:?}\nrs: {rs:?}\n```\n",
                    c.style, c.scenario, d.place
                );
            }
        }
    }
    let _ = writeln!(out, "## Known differences (allowlist)\n");
    for k in KNOWN {
        let _ = writeln!(out, "- style `{}` scenario `{}` up to `{}`: {}", k.style, k.scenario, k.up_to.symbol(), k.reason);
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------------

fn run_parity_group(group: &str, styles: &[StyleSpec]) {
    let rt = CiteRuntime::new();
    if rt.js_backend_in_use().is_none() {
        let required = std::env::var_os("ZN_PARITY_REQUIRE_JS").is_some()
            || std::env::var_os("CI").is_some();
        if required {
            panic!("citeproc-js is unavailable (zinc-citeproc-worker not found); parity cannot be measured");
        }
        eprintln!("citeproc_parity: citeproc-js unavailable, skipping (set ZN_PARITY_REQUIRE_JS=1 to fail)");
        return;
    }

    let items = corpus();
    let scenarios = scenarios();
    let catalog = rt.style_catalog();
    let mut cells: Vec<Cell> = Vec::new();

    for st in styles {
        let (style_id, note) = match &st.src {
            StyleSrc::Xml(xml) => ((*xml).to_owned(), Some(xml_is_note(xml))),
            StyleSrc::Id(id) => (
                (*id).to_owned(),
                catalog.iter().find(|e| e.id == *id).map(|e| e.category == "note"),
            ),
        };
        for sc in &scenarios {
            let Some(note) = note else {
                let e = || Err(format!("style id '{}' is not in the catalogue", style_id));
                cells.push(compare(st.label, sc.name, e(), e()));
                continue;
            };
            let js = run_engine(&rt, CiteRuntimeEngine::CiteprocJs, &style_id, note, sc, &items);
            let rs = run_engine(&rt, CiteRuntimeEngine::CiteprocRs, &style_id, note, sc, &items);
            cells.push(compare(st.label, sc.name, js, rs));
        }
    }

    let style_labels: Vec<&'static str> = styles.iter().map(|s| s.label).collect();
    let scenario_names: Vec<&'static str> = scenarios.iter().map(|s| s.name).collect();
    let text = report(&cells, &style_labels, &scenario_names);
    println!("{text}");
    let path = match std::env::var("ZN_PARITY_REPORT") {
        Ok(base) => format!("{base}.{group}"),
        Err(_) => format!(
            "{}/citeproc_parity_report_{group}.md",
            env!("CARGO_TARGET_TMPDIR")
        ),
    };
    if let Err(e) = std::fs::write(&path, &text) {
        eprintln!("citeproc_parity: could not write report to {path}: {e}");
    } else {
        println!("citeproc_parity: report written to {path}");
    }

    // Gate.
    let failures: Vec<String> = cells
        .iter()
        .filter(|c| c.class > allowed(c))
        .map(|c| {
            let first = c.diffs.iter().find(|d| d.class > Class::Identical);
            format!(
                "{} / {}: {} (first: {})",
                c.style,
                c.scenario,
                c.class.symbol(),
                first.map(|d| d.place.as_str()).unwrap_or("-")
            )
        })
        .collect();

    let mut stale: Vec<String> = Vec::new();
    for k in KNOWN {
        if !styles.iter().any(|st| matches(k.style, st.label)) {
            continue;
        }
        let hit = cells.iter().any(|c| {
            matches(k.style, c.style)
                && matches(k.scenario, c.scenario)
                && c.class > Class::Identical
                && c.class <= k.up_to
        });
        if !hit {
            stale.push(format!("{} / {}: {}", k.style, k.scenario, k.reason));
        }
    }
    for s in &stale {
        eprintln!("citeproc_parity: KNOWN entry no longer matches any difference: {s}");
    }

    assert!(
        failures.is_empty(),
        "{} parity cell(s) differ beyond the KNOWN allowlist (see the report; add a KNOWN entry with \
         a reason only for differences that are understood):\n{}",
        failures.len(),
        failures.join("\n")
    );
    if std::env::var_os("ZN_PARITY_STRICT").is_some() {
        assert!(stale.is_empty(), "stale KNOWN entries:\n{}", stale.join("\n"));
    }
}

// Split into 5 balanced style groups so cargo-nextest runs all 18 styles in parallel across cores
// (~20–24 s per group on the worker) instead of serializing ~90 s on one worker process.

#[test]
fn citeproc_js_and_citeproc_rs_agree_xml_fixtures() {
    run_parity_group("xml_fixtures", STYLES_XML);
}

#[test]
fn citeproc_js_and_citeproc_rs_agree_author_date() {
    run_parity_group("author_date", STYLES_AUTHOR_DATE);
}

#[test]
fn citeproc_js_and_citeproc_rs_agree_numeric() {
    run_parity_group("numeric", STYLES_NUMERIC);
}

#[test]
fn citeproc_js_and_citeproc_rs_agree_notes_chicago() {
    run_parity_group("notes_chicago", STYLES_NOTES_CHICAGO);
}

#[test]
fn citeproc_js_and_citeproc_rs_agree_notes_other() {
    run_parity_group("notes_other", STYLES_NOTES_OTHER);
}

/// A style that declares its own `default-locale` (OSCOLA: en-GB) is formatted in that locale by
/// both engines, even when the document asks for US English, as Zotero does.
#[test]
fn style_default_locale_wins_over_the_document_locale_in_both_engines() {
    let rt = CiteRuntime::new();
    if rt.js_backend_in_use().is_none() {
        if std::env::var_os("ZN_PARITY_REQUIRE_JS").is_some() || std::env::var_os("CI").is_some() {
            panic!("citeproc-js is unavailable; the locale check cannot run");
        }
        eprintln!("citeproc_parity: citeproc-js unavailable, skipping the locale check");
        return;
    }
    // Two plain journal articles: their titles are quoted in OSCOLA notes and bibliography.
    let items: Vec<Value> = corpus().into_iter().filter(|i| i["id"] == "art1" || i["id"] == "art2").collect();
    assert_eq!(items.len(), 2);
    let clusters: Vec<CiteCluster> = items
        .iter()
        .enumerate()
        .map(|(i, item)| CiteCluster {
            id: format!("n{i}"),
            items: vec![it(item["id"].as_str().unwrap())],
            note_index: Some(i as u32 + 1),
            unsorted: false,
        })
        .collect();
    let mut out = Vec::new();
    for (tag, engine) in [("js", CiteRuntimeEngine::CiteprocJs), ("rs", CiteRuntimeEngine::CiteprocRs)] {
        let key = CiteSessionKey::new(&format!("oscola-locale-{tag}"), "oscola", Some("en-US"), CiteOutputFormat::Html);
        let upd = rt.session_open(&key, engine, &items, &clusters, &[], true).expect("session_open");
        assert_eq!(upd.engine_used, engine);
        rt.session_close(&key);
        let text = format!(
            "{}\n{}",
            canon(&upd.citations.unwrap_or_default().join("\n")).plain,
            canon(&upd.bibliography.unwrap_or_default()).plain
        );
        // en-GB quotes are single (‘…’); en-US would be double (“…”).
        assert!(text.contains('\u{2018}'), "{tag}: no en-GB single quotes in OSCOLA output:\n{text}");
        assert!(!text.contains('\u{201C}'), "{tag}: en-US double quotes in OSCOLA output:\n{text}");
        out.push(text);
    }
    assert_eq!(out[0], out[1], "citeproc-js and citeproc-rs differ for OSCOLA in en-GB");
}

/// The canonical form hides pure serialisation differences and keeps what Word shows.
#[test]
fn canonical_form_self_check() {
    let a = canon("<i>Title</i>, 3(2)&#160;pp.&nbsp;1&#8211;4");
    let b = canon("<span style=\"font-style:italic;\">Title</span>,   3(2) pp. 1\u{2013}4");
    assert_eq!(a.plain, b.plain);
    assert_eq!(a.rtf, b.rtf);

    // Different formatting is a markup-only difference; different text is a real one.
    assert_eq!(classify("<i>a</i> b", "a <i>b</i>"), Class::Markup);
    assert_eq!(classify("a b", "a c"), Class::Real);
    assert_eq!(classify("a b", "a  b"), Class::Cosmetic);
    assert_eq!(classify("x", "x"), Class::Identical);

    // Bibliography wrappers and entry boundaries.
    let js = "<div class=\"csl-bib-body\">\n  <div data-csl-entry-id=\"a\" class=\"csl-entry\"><div class=\"csl-left-margin\">1.</div><div class=\"csl-right-inline\">Smith J. <i>T</i>.</div></div>\n  <div data-csl-entry-id=\"b\" class=\"csl-entry\"><div class=\"csl-left-margin\">2.</div><div class=\"csl-right-inline\">Lee K.</div></div>\n</div>";
    let rs = "<div class=\"csl-bib-body\"><div class=\"csl-entry\">1. Smith J. <i>T</i>.</div><div class=\"csl-entry\">2. Lee K.</div></div>";
    assert_ne!(classify(js, rs), Class::Real);
    assert_ne!(classify(js, rs), Class::Markup);
    assert_eq!(canon(js).plain, "1. Smith J. T.\n2. Lee K.");

    // Nested "normal" spans reset inherited italics.
    assert_eq!(canon("<i>a<span style=\"font-style:normal\">b</span></i>").rtf, "{\\i a}b");
}
