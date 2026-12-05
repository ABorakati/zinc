//! Ports of the translator-folder parts of `core/test/translate/translate.test.ts` ("translators and formats":
//! translators counted by type, a translators folder in the data dir wins over the vendored copy). The tests use
//! throw-away folders of synthetic translators, not the vendored set.
//!
//! The TypeScript status route, the export/import format lists and the updater (`update.test.ts`) have no
//! counterpart in this host: `/api/translate/*` answers 501 and no code downloads or copies translators.

use super::*;
use std::sync::atomic::{AtomicU64, Ordering};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!(
            "zn-host-translators-parity-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A translator file with a metadata header and a trivial body. `translator_type` is the JSON text of the
/// `translatorType` value.
fn translator(id: &str, label: &str, translator_type: &str) -> String {
    format!(
        "{{\n\t\"translatorID\": \"{id}\",\n\t\"label\": \"{label}\",\n\t\"translatorType\": {translator_type},\n\t\"priority\": 100\n}}\n\nfunction detectWeb() {{ return false; }}\n"
    )
}

fn type_bit(entry: &TranslatorEntry) -> i64 {
    entry.meta["translatorType"].as_i64().unwrap()
}

#[test]
fn translators_are_counted_by_type() {
    let tmp = TempDir::new("counts");
    let dir = &tmp.0;
    // import = 1, export = 2, web = 4, search = 8; a translator may have several types
    for (file, id, ty) in [
        ("Import.js", "id-import", "1"),
        ("Export.js", "id-export", "2"),
        ("Web.js", "id-web", "4"),
        ("Search.js", "id-search", "8"),
        ("WebSearch.js", "id-web-search", "12"),
        ("ImportExport.js", "id-import-export", "3"),
    ] {
        fs::write(dir.join(file), translator(id, file, ty)).unwrap();
    }
    // not translators: no label, a type that is not a number, no ID, no header, hidden, wrong extension
    fs::write(
        dir.join("NoLabel.js"),
        "{\n\t\"translatorID\": \"x1\",\n\t\"translatorType\": 4\n}\n\nfunction f() {}\n",
    )
    .unwrap();
    fs::write(
        dir.join("StringType.js"),
        translator("x2", "String type", "\"4\""),
    )
    .unwrap();
    fs::write(
        dir.join("NoId.js"),
        "{\n\t\"label\": \"No ID\",\n\t\"translatorType\": 4\n}\n\nfunction f() {}\n",
    )
    .unwrap();
    fs::write(dir.join("NoHeader.js"), "function f() {}\n").unwrap();
    fs::write(dir.join(".Hidden.js"), translator("x3", "Hidden", "4")).unwrap();
    fs::write(dir.join("notes.txt"), translator("x4", "Text", "4")).unwrap();

    let list = list_translators(dir);
    assert_eq!(list.len(), 6);
    let with_bit = |bit: i64| list.iter().filter(|e| type_bit(e) & bit != 0).count();
    assert_eq!(with_bit(4), 2, "web");
    assert_eq!(with_bit(1), 2, "import");
    assert_eq!(with_bit(2), 2, "export");
    assert_eq!(with_bit(8), 2, "search");

    // the metadata answer lists the same translators and leaves out the file names
    let meta: Vec<Value> = serde_json::from_str(&translator_metadata_in_dir(dir).unwrap()).unwrap();
    assert_eq!(meta.len(), 6);
    assert!(meta.iter().all(|m| m.get("fileName").is_none()));
    let mut ids: Vec<&str> = meta
        .iter()
        .map(|m| m["translatorID"].as_str().unwrap())
        .collect();
    ids.sort_unstable();
    assert_eq!(
        ids,
        [
            "id-export",
            "id-import",
            "id-import-export",
            "id-search",
            "id-web",
            "id-web-search"
        ]
    );
}

#[test]
fn a_translators_folder_in_the_data_dir_wins_over_the_vendored_copy() {
    let tmp = TempDir::new("data-dir");
    let library = tmp.0.join("lib");
    let data_translators = library.join("translators");
    fs::create_dir_all(&data_translators).unwrap();
    let db = library
        .join("library.sqlite")
        .to_string_lossy()
        .into_owned();

    // a folder with no translators in it is not used
    let empty = dir_for_with(Some(&db), &|_| None);
    assert!(
        !matches!(empty, Some((_, DirSource::Data))),
        "an empty translators folder must not win: {empty:?}"
    );

    for (file, id) in [
        ("Embedded Metadata.js", "id-embedded"),
        ("RDF.js", "id-rdf"),
    ] {
        fs::write(data_translators.join(file), translator(id, file, "4")).unwrap();
    }
    let (dir, source) = dir_for_with(Some(&db), &|_| None).unwrap();
    assert_eq!(source, DirSource::Data);
    assert_eq!(list_translators(&dir).len(), 2);

    // an in-memory library has no data folder
    let memory = dir_for_with(Some(":memory:"), &|_| None);
    assert!(!matches!(memory, Some((_, DirSource::Data))), "{memory:?}");
}

#[test]
fn an_environment_folder_without_translators_is_ignored() {
    let tmp = TempDir::new("env-empty");
    let library = tmp.0.join("lib");
    let data_translators = library.join("translators");
    let env_dir = tmp.0.join("env");
    fs::create_dir_all(&data_translators).unwrap();
    fs::create_dir_all(&env_dir).unwrap();
    fs::write(data_translators.join("A.js"), translator("id-a", "A", "4")).unwrap();
    let db = library
        .join("library.sqlite")
        .to_string_lossy()
        .into_owned();
    let env_str = env_dir.to_string_lossy().into_owned();
    let env = |k: &str| (k == "ZN_TRANSLATORS_DIR").then(|| env_str.clone());

    let (dir, source) = dir_for_with(Some(&db), &env).unwrap();
    assert_eq!(source, DirSource::Data);
    assert_eq!(dir, data_translators);

    // once the environment folder holds a translator, it takes over
    fs::write(env_dir.join("B.js"), translator("id-b", "B", "4")).unwrap();
    let (dir, source) = dir_for_with(Some(&db), &env).unwrap();
    assert_eq!(source, DirSource::Env);
    assert_eq!(dir, env_dir);
}
