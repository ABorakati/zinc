//! Rust twin of `core/test/cite/catalogue.test.ts` and the style parts of `format.test.ts`.
//!
//! The TypeScript `StyleStore` is one object (disk cache, installed flags, remove, quick mode,
//! HTTP routes). Zinc splits it into free functions in `styles.rs`, so this file tests the parts
//! they have: the repository index (`parse_zotero_styles_index`, `search_repo_styles`,
//! `fetch_or_load_repo_index`), installing (`install_csl_xml_to_dir`), the style catalogue
//! (`search_styles`) and the preview resolver (`resolve_repo_preview_xml`).
//!
//! Not ported because Zinc has no equivalent: removing a style, the Quick Copy guard, `offset` and
//! `total` pagination, the installed-first ordering, the `bundled`/`removable`/`dependent` flags,
//! the `quick` mode, the `/api/cite/styles*` routes and a style download timeout that maps to 504
//! (the HTTP agent has a fixed 30 s limit and a network is needed to reach it).
//!
//! Every test that reads the style folders first calls `sandbox()`: it points the app config
//! folder (and so the user styles folder and the index cache) at a throwaway folder.

use std::cell::RefCell;
use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::sync::LazyLock;

use serde_json::{json, Value};
use zn_cite_runtime::{
    csl_locale_xml, download_and_install_repo_style, fetch_or_load_repo_index,
    install_csl_xml_to_dir, parse_zotero_styles_index, resolve_repo_preview_xml, resolve_style_xml,
    search_repo_styles, search_styles, styles_index_cache_path, user_styles_dir, RepoStyleEntry,
};

const VANCOUVER: &str = include_str!("fixtures/vancouver.csl");

static SANDBOX: LazyLock<PathBuf> = LazyLock::new(|| {
    let dir = std::env::temp_dir().join(format!("zn-catalogue-parity-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create the sandbox folder");
    // SAFETY: every test that reads the environment calls `sandbox()` first, and `LazyLock` makes
    // them wait until this has finished, so nothing reads the environment meanwhile.
    unsafe {
        std::env::set_var("ZN_CONFIG_DIR", &dir);
        std::env::remove_var("ZN_STYLES_DIR");
        std::env::remove_var("ZN_STYLES_INDEX_PATH");
    }
    dir
});

/// The throwaway app config folder of this test program (`ZN_CONFIG_DIR`).
fn sandbox() -> &'static PathBuf {
    &SANDBOX
}

fn dependent(id: &str, parent: &str, title: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" version="1.0" class="in-text" default-locale="en-US">
  <info><title>{title}</title><id>http://www.zotero.org/styles/{id}</id>
  <link href="http://www.zotero.org/styles/{id}" rel="self"/>
  <link href="http://www.zotero.org/styles/{parent}" rel="independent-parent"/>
  <category citation-format="numeric"/><category field="medicine"/>
  <updated>2020-01-01T00:00:00+00:00</updated></info>
</style>"#
    )
}

/// `xml` with the text of the first `<tag>…</tag>` replaced.
fn replace_tag(xml: &str, tag: &str, text: &str) -> String {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open).expect("opening tag") + open.len();
    let end = start + xml[start..].find(&close).expect("closing tag");
    format!("{}{}{}", &xml[..start], text, &xml[end..])
}

fn independent(id: &str, title: &str) -> String {
    let xml = replace_tag(
        VANCOUVER,
        "id",
        &format!("http://www.zotero.org/styles/{id}"),
    );
    replace_tag(&xml, "title", title)
}

// ---------------------------------------------------------------- the repository index

fn entry(name: &str, title: &str, format: Option<&str>, fields: &[&str], dep: u8) -> Value {
    let mut categories = json!({ "fields": fields });
    if let Some(f) = format {
        categories["format"] = json!(f);
    }
    json!({
        "title": title,
        "name": name,
        "dependent": dep,
        "categories": categories,
        "updated": "2024-01-01 00:00:00"
    })
}

fn index_json() -> String {
    Value::Array(vec![
        entry("vancouver", "Vancouver", Some("numeric"), &["medicine"], 0),
        entry(
            "vancouver-dep",
            "Vancouver Dependent",
            Some("numeric"),
            &["medicine"],
            1,
        ),
        entry(
            "apa",
            "American Psychological Association 7th edition",
            Some("author-date"),
            &["psychology", "social_science"],
            0,
        ),
        entry("nature", "Nature", Some("numeric"), &["science"], 0),
        entry(
            "nature-communications",
            "Nature Communications",
            Some("numeric"),
            &["science"],
            1,
        ),
        entry(
            "the-lancet",
            "The Lancet",
            Some("numeric"),
            &["medicine"],
            0,
        ),
        entry(
            "lancet-oncology",
            "The Lancet Oncology",
            Some("numeric"),
            &["medicine"],
            1,
        ),
        entry(
            "chicago-note",
            "Chicago Manual of Style (note)",
            Some("note"),
            &["generic-base", "humanities"],
            0,
        ),
        entry(
            "cite-them-right",
            "Cite Them Right 12th edition - Harvard",
            Some("author-date"),
            &["generic-base"],
            0,
        ),
        entry("obscure", "Journal of Obscure Studies", None, &[], 0),
        entry(
            "botany-letters",
            "Botany Letters",
            Some("author-date"),
            &["botany", "biology"],
            1,
        ),
    ])
    .to_string()
}

fn index() -> Vec<RepoStyleEntry> {
    parse_zotero_styles_index(&index_json(), &HashSet::new()).expect("the index parses")
}

fn ids(entries: &[RepoStyleEntry]) -> Vec<&str> {
    entries.iter().map(|e| e.id.as_str()).collect()
}

#[test]
fn search_ranks_exact_before_prefix_and_independent_before_dependent() {
    let e = index();
    let apa = search_repo_styles(&e, "apa", None, 50);
    assert_eq!(apa[0].id, "apa");
    assert_eq!(apa[0].format, "author-date");
    assert_eq!(
        apa[0].fields,
        vec!["psychology".to_owned(), "social_science".to_owned()]
    );

    // an exact id comes before a longer id that only starts with it
    assert_eq!(
        ids(&search_repo_styles(&e, "nature", None, 50)),
        ["nature", "nature-communications"]
    );
    // a word of the title
    assert_eq!(
        search_repo_styles(&e, "oncology", None, 50)[0].id,
        "lancet-oncology"
    );
    // all words, in any order
    let harvard = search_repo_styles(&e, "harvard cite", None, 50);
    assert!(ids(&harvard).contains(&"cite-them-right"), "{harvard:?}");
    // the independent style first when both start with the query
    assert_eq!(
        ids(&search_repo_styles(&e, "vancouv", None, 50)),
        ["vancouver", "vancouver-dep"]
    );
    // no match gives an empty list
    assert!(search_repo_styles(&e, "zzzzzz", None, 50).is_empty());
}

#[test]
fn search_filters_by_format_and_by_field_and_limits() {
    let e = index();
    assert_eq!(
        ids(&search_repo_styles(&e, "", Some("note"), 50)),
        ["chicago-note"]
    );

    let medicine_hits = search_repo_styles(&e, "medicine", None, 50);
    let mut medicine = ids(&medicine_hits);
    medicine.sort_unstable();
    assert_eq!(
        medicine,
        [
            "lancet-oncology",
            "the-lancet",
            "vancouver",
            "vancouver-dep"
        ]
    );

    // query, field and format together
    let both_hits = search_repo_styles(&e, "lancet medicine", Some("numeric"), 50);
    let mut both = ids(&both_hits);
    both.sort_unstable();
    assert_eq!(both, ["lancet-oncology", "the-lancet"]);
    assert_eq!(
        ids(&search_repo_styles(&e, "botany", None, 50)),
        ["botany-letters"]
    );

    let numeric = search_repo_styles(&e, "", Some("numeric"), 50);
    assert_eq!(numeric.len(), 6);
    assert!(numeric.iter().all(|s| s.format == "numeric"));
    // "all" is no filter
    assert_eq!(search_repo_styles(&e, "", Some("all"), 50).len(), e.len());

    // the limit cuts the list, a pair of limited pages are different styles
    let page = search_repo_styles(&e, "", None, 4);
    assert_eq!(page.len(), 4);
    assert!(search_repo_styles(&e, "", None, 0).is_empty());
}

#[test]
fn empty_query_lists_independent_styles_first_then_dependent_ones_a_to_z() {
    let e = index();
    assert_eq!(
        ids(&search_repo_styles(&e, "", None, 50)),
        [
            "apa",
            "chicago-note",
            "cite-them-right",
            "obscure",
            "nature",
            "the-lancet",
            "vancouver",
            "botany-letters",
            "nature-communications",
            "lancet-oncology",
            "vancouver-dep",
        ]
    );
    // an entry with no format category is an author-date style
    assert_eq!(
        e.iter()
            .find(|s| s.id == "obscure")
            .map(|s| s.format.as_str()),
        Some("author-date")
    );
}

#[test]
fn installed_styles_are_flagged_in_the_index() {
    let installed: HashSet<String> = ["apa", "lancet-oncology"]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    let e = parse_zotero_styles_index(&index_json(), &installed).expect("the index parses");
    for s in &e {
        assert_eq!(
            s.installed,
            s.id == "apa" || s.id == "lancet-oncology",
            "{}",
            s.id
        );
    }
    // the flag survives a search
    assert!(search_repo_styles(&e, "apa", None, 5)[0].installed);
}

#[test]
fn index_entries_with_unsafe_ids_are_dropped() {
    let json = json!([
        { "name": "good-style", "title": "Good" },
        { "name": "../etc/passwd", "title": "Traversal" },
        { "name": "..", "title": "Dots" },
        { "name": ".hidden", "title": "Hidden" },
        { "name": "-leading-dash", "title": "Dash" },
        { "name": "a/b", "title": "Slash" },
        { "name": "bad id", "title": "Space" },
        { "name": "x".repeat(129), "title": "Too long" },
        { "name": "GOOD-STYLE", "title": "Duplicate of the first, other case" }
    ])
    .to_string();
    let e = parse_zotero_styles_index(&json, &HashSet::new()).expect("parses");
    assert_eq!(ids(&e), ["good-style"]);
    assert!(parse_zotero_styles_index("{\"not\": \"an array\"}", &HashSet::new()).is_err());
    assert!(parse_zotero_styles_index("not json", &HashSet::new()).is_err());
}

#[test]
fn a_fresh_cached_index_is_read_without_the_network() {
    let dir = sandbox();
    let cache = styles_index_cache_path();
    assert!(cache.starts_with(dir), "{cache:?} is outside {dir:?}");
    // an index no real Zotero server would send: if it were fetched, these entries would not come back
    let body = json!([
        entry(
            "zz-cached-one",
            "Cached Style One",
            Some("numeric"),
            &["physics"],
            0
        ),
        entry("zz-cached-two", "Cached Style Two", Some("note"), &[], 1),
        entry(
            "apa",
            "American Psychological Association 7th edition",
            Some("author-date"),
            &[],
            0
        )
    ])
    .to_string();
    fs::write(&cache, body).expect("write the cache file");

    let entries = fetch_or_load_repo_index(false).expect("the cached index loads");
    assert_eq!(ids(&entries), ["apa", "zz-cached-one", "zz-cached-two"]);
    // bundled styles count as installed
    assert!(entries[0].installed);
    assert!(!entries[1].installed);
    assert_eq!(entries[2].format, "note");
}

// ---------------------------------------------------------------- installing

#[test]
fn a_style_installed_outside_the_repository_is_searchable() {
    sandbox();
    let xml = independent("my-own-style", "My Department Style");
    let info = install_csl_xml_to_dir("my-own-style", &xml, &user_styles_dir()).expect("install");
    assert_eq!(info.id, "my-own-style");
    assert_eq!(info.title, "My Department Style");
    assert!(info.is_custom);
    assert!(info.path.as_ref().is_some_and(|p| p.is_file()));

    let found = search_styles("department", None);
    let mine = found.first().expect("the installed style is found");
    assert_eq!(mine.id, "my-own-style");
    assert_eq!(mine.title, "My Department Style");
    assert!(mine.is_custom);
    assert!(resolve_style_xml("my-own-style").is_some_and(|x| x.contains("<citation")));
}

#[test]
fn a_dependent_style_and_its_parent_are_both_installed_and_the_child_formats_through_the_parent() {
    sandbox();
    let dir = user_styles_dir();
    install_csl_xml_to_dir(
        "parent-xyz",
        &independent("parent-xyz", "Parent Xyz Style"),
        &dir,
    )
    .expect("parent");
    install_csl_xml_to_dir(
        "child-xyz",
        &dependent("child-xyz", "parent-xyz", "Child Xyz Style"),
        &dir,
    )
    .expect("child");
    let mut found: Vec<String> = search_styles("xyz", None)
        .into_iter()
        .map(|s| s.id)
        .collect();
    found.sort();
    assert_eq!(found, ["child-xyz", "parent-xyz"]);
    // the dependent style has no layout of its own: the engines get its parent's
    let xml = resolve_style_xml("child-xyz").expect("child resolves");
    assert!(
        xml.contains("<citation"),
        "the child resolves to its parent's XML"
    );
    assert!(xml.contains("Parent Xyz Style"), "it is the parent's XML");
}

#[test]
fn bad_style_ids_are_refused_without_touching_the_disk_or_the_network() {
    let dir = sandbox().join("bad-ids");
    // an id hint that is not a safe id is not used for the file name
    let info = install_csl_xml_to_dir("../etc/passwd", &independent("safe-name", "Safe"), &dir)
        .expect("install");
    assert_eq!(info.id, "safe-name");
    let path = info.path.expect("file path");
    assert_eq!(path.parent(), Some(dir.as_path()));
    assert!(!sandbox().join("etc").exists());
    // not CSL at all
    assert!(install_csl_xml_to_dir("broken", "<!DOCTYPE html><html>404</html>", &dir).is_err());

    for bad in ["../etc/passwd", "..%2Fetc", "../x", "a/b", ""] {
        let err = download_and_install_repo_style(bad).expect_err(bad);
        assert!(
            err.contains("Invalid citation style identifier"),
            "{bad}: {err}"
        );
        let called = RefCell::new(false);
        let err = resolve_repo_preview_xml(bad, &|_| {
            *called.borrow_mut() = true;
            Ok(VANCOUVER.to_owned())
        })
        .expect_err(bad);
        assert!(
            err.contains("Invalid citation style identifier"),
            "{bad}: {err}"
        );
        assert!(!*called.borrow(), "{bad}: nothing is fetched for a bad id");
    }
}

// ---------------------------------------------------------------- previewing a style that is not installed

#[test]
fn preview_of_an_independent_style_fetches_it_once_and_installs_nothing() {
    sandbox();
    let calls = RefCell::new(Vec::<String>::new());
    let xml = resolve_repo_preview_xml("zz-preview-only", &|id| {
        calls.borrow_mut().push(id.to_owned());
        Ok(independent("zz-preview-only", "Preview Only"))
    })
    .expect("preview xml");
    assert!(xml.contains("<citation") && xml.contains("Preview Only"));
    assert_eq!(*calls.borrow(), ["zz-preview-only"]);
    assert!(
        !user_styles_dir().join("zz-preview-only.csl").exists(),
        "a preview installs nothing"
    );
    // a trailing .csl is the same style
    let again = resolve_repo_preview_xml("zz-preview-only.csl", &|id| {
        assert_eq!(id, "zz-preview-only");
        Ok(independent("zz-preview-only", "Preview Only"))
    })
    .expect("preview xml with trailing .csl");
    assert_eq!(again, xml);
}

#[test]
fn preview_of_a_dependent_style_uses_the_parent_when_the_parent_is_not_installed() {
    sandbox();
    let calls = RefCell::new(Vec::<String>::new());
    let xml = resolve_repo_preview_xml("zz-dependent", &|id| {
        calls.borrow_mut().push(id.to_owned());
        match id {
            "zz-dependent" => Ok(dependent(
                "zz-dependent",
                "zz-no-such-parent",
                "Zz Dependent",
            )),
            "zz-no-such-parent" => Ok(independent("zz-no-such-parent", "Zz Parent")),
            other => Err(format!("404 {other}")),
        }
    })
    .expect("preview xml");
    assert_eq!(*calls.borrow(), ["zz-dependent", "zz-no-such-parent"]);
    assert!(
        xml.contains("<citation") && xml.contains("Zz Parent"),
        "the parent's XML formats the preview"
    );
    assert!(!user_styles_dir().join("zz-no-such-parent.csl").exists());
    assert!(!user_styles_dir().join("zz-dependent.csl").exists());

    // a parent that cannot be downloaded names both styles
    let err = resolve_repo_preview_xml("zz-dependent", &|id| match id {
        "zz-dependent" => Ok(dependent(
            "zz-dependent",
            "zz-no-such-parent",
            "Zz Dependent",
        )),
        other => Err(format!("404 {other}")),
    })
    .expect_err("missing parent");
    assert!(
        err.contains("zz-no-such-parent") && err.contains("zz-dependent"),
        "{err}"
    );
}

#[test]
fn preview_of_a_dependent_style_whose_parent_is_bundled_needs_no_second_download() {
    sandbox();
    let calls = RefCell::new(Vec::<String>::new());
    let xml = resolve_repo_preview_xml("vancouver-dep", &|id| {
        calls.borrow_mut().push(id.to_owned());
        Ok(dependent(
            "vancouver-dep",
            "vancouver",
            "Vancouver Dependent",
        ))
    })
    .expect("preview xml");
    assert_eq!(*calls.borrow(), ["vancouver-dep"]);
    // the engines find the bundled parent themselves, so the dependent style's own XML is returned
    assert!(xml.contains("Vancouver Dependent") && !xml.contains("<citation"));
}

#[test]
fn an_unknown_style_is_an_error_not_an_empty_preview() {
    sandbox();
    let err = resolve_repo_preview_xml("missing", &|id| {
        Err(format!("Could not download style '{id}': 404"))
    })
    .expect_err("unknown style");
    assert!(err.contains("404"), "{err}");
    // a download that is not CSL is refused too
    assert!(
        resolve_repo_preview_xml("html-page", &|_| Ok("<html>nope</html>".to_owned())).is_err()
    );
}

// ---------------------------------------------------------------- reading a style or a locale

#[test]
fn a_style_and_a_locale_can_be_read_and_reading_installs_nothing() {
    sandbox();
    let xml = resolve_style_xml("the-lancet").expect("a bundled style");
    assert!(xml.contains("<style xmlns=\"http://purl.org/net/xbiblio/csl\""));
    assert!(
        !user_styles_dir().join("the-lancet.csl").exists(),
        "reading a style installs nothing"
    );
    assert!(resolve_style_xml("missing-style-xyz").is_none());
    assert!(resolve_style_xml("..%2Fetc").is_none());

    let locale = csl_locale_xml("en-US");
    assert!(locale.contains("<locale"));
    // a language that has no file falls back to US English instead of failing
    assert!(csl_locale_xml("not a locale").contains("<locale"));
}

#[test]
fn searching_the_built_in_catalogue_works_offline() {
    sandbox();
    let r = search_styles("lancet", Some("numeric"));
    assert_eq!(
        r.first().map(|s| s.id.as_str()),
        Some("the-lancet"),
        "{r:?}"
    );
}
