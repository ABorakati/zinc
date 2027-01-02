//! "Copy Reference" leaves out the number of a numbered style, and nothing else.
#![cfg(not(target_arch = "wasm32"))]

use std::io::Read;
use std::path::PathBuf;

use serde_json::{Value, json};
use zn_cite_format::{CiteOutputFormat, CiteRuntimeEngine};
use zn_cite_runtime::CiteRuntime;

fn items() -> [Value; 3] {
    let creators = json!([{"creatorType": "author", "firstName": "Ada", "lastName": "Quarles"}]);
    [
        json!({"key": "AAAAAAA2", "itemType": "journalArticle", "title": "Quiet rooms", "date": "2020", "creators": creators,
            "publicationTitle": "Journal", "volume": "7", "pages": "10-12"}),
        json!({"key": "AAAAAAA3", "itemType": "book", "title": "Quiet houses", "date": "2020", "creators": creators,
            "publisher": "Press", "place": "Bonn"}),
        json!({"key": "AAAAAAA4", "itemType": "webpage", "title": "Quiet streets", "date": "2020", "creators": creators,
            "url": "https://example.org/", "accessDate": "2021-02-03"}),
    ]
}

/// What is wrong with the references of a style without their number, if anything. `Ok(false)`: the style has no numbers.
fn check(runtime: &CiteRuntime, engine: CiteRuntimeEngine, style: &str) -> Result<bool, String> {
    let letters = |text: &str| text.chars().filter(|c| c.is_alphanumeric()).collect::<String>();
    let mut numbered = false;
    for item in items() {
        let run = |numbers| {
            let item = std::slice::from_ref(&item);
            let made = runtime.format_references(engine, style, item, CiteOutputFormat::Text, numbers)?;
            // Another formatter takes over when the chosen one cannot read the style.
            anyhow::ensure!(made.engine_used == engine, "made by {:?}", made.engine_used);
            Ok(made.bibliography)
        };
        // Some styles have no reference list, or this formatter cannot read them.
        let Ok(with) = run(true) else { return Ok(false) };
        let without = run(false).map_err(|err: anyhow::Error| format!("{err:#}"))?;
        // Some styles have a mark such as "[Quar20]" instead of a number. It belongs to the reference and stays.
        if with == without && !letters(&with).starts_with(['1', '¹']) {
            continue;
        }
        numbered = true;
        let only_the_number = letters(&with).strip_prefix(['1', '¹']) == Some(&letters(&without));
        // No bracket or dot of the number is left at the start.
        let clean = without.trim_start().starts_with(|c: char| c.is_alphabetic() || matches!(c, '"' | '“' | '‘' | '«' | '„'));
        if !only_the_number || !(clean || with.trim_end().ends_with(without.trim())) {
            return Err(format!("{with:?} became {without:?}"));
        }
    }
    Ok(numbered)
}

/// Checks the styles with all formatters. Returns how many have numbers, and the names of those that went wrong.
fn check_all(styles: &[(String, String)]) -> (usize, Vec<&str>) {
    let runtime = CiteRuntime::new();
    let (mut numbered, mut wrong) = (0, Vec::new());
    for (name, style) in styles {
        for engine in [CiteRuntimeEngine::CiteprocRs, CiteRuntimeEngine::Hayagriva, CiteRuntimeEngine::CiteprocJs] {
            match check(&runtime, engine, style) {
                Ok(has_numbers) => numbered += usize::from(has_numbers),
                Err(what) => {
                    println!("{name} ({engine:?}): {what}");
                    wrong.push(name.as_str());
                }
            }
        }
    }
    wrong.dedup();
    (numbered, wrong)
}

#[test]
fn the_styles_that_come_with_zinc_lose_only_the_number() {
    let folder = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("styles");
    let styles: Vec<_> = std::fs::read_dir(folder)
        .unwrap()
        .map(|file| file.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "csl"))
        .map(|path| (path.file_stem().unwrap().to_string_lossy().into_owned(), std::fs::read_to_string(&path).unwrap()))
        .collect();
    let (numbered, wrong) = check_all(&styles);
    assert!(numbered > 0);
    assert!(wrong.is_empty(), "{wrong:?}");
}

/// The same for the whole CSL style repository, at the commit that the styles of Zinc come from. The download is kept in
/// `ZN_CSL_TEST_CACHE`, or in the folder for temporary files.
#[test]
#[ignore = "downloads the CSL style repository from GitHub"]
fn all_public_styles_lose_only_the_number() {
    let readme = include_str!("../styles/README.md");
    let commit = readme.split_once("- Commit: `").and_then(|(_, rest)| rest.split_once('`')).unwrap().0;
    let folder = std::env::var_os("ZN_CSL_TEST_CACHE").map_or_else(|| std::env::temp_dir().join("zinc-csl-styles"), PathBuf::from);
    let file = folder.join(format!("{commit}.zip"));
    if !file.exists() {
        let url = format!("https://codeload.github.com/citation-style-language/styles/zip/{commit}");
        let mut answer = ureq::get(&url).call().unwrap();
        let bytes = answer.body_mut().with_config().limit(200 << 20).read_to_vec().unwrap();
        std::fs::create_dir_all(&folder).unwrap();
        // Under its name only when it is complete.
        let part = file.with_extension("part");
        std::fs::write(&part, bytes).unwrap();
        std::fs::rename(&part, &file).unwrap();
    }
    let mut archive = zip::ZipArchive::new(std::fs::File::open(&file).unwrap()).unwrap();
    let mut styles = Vec::new();
    for at in 0..archive.len() {
        let mut entry = archive.by_index(at).unwrap();
        // "styles-<commit>/<name>.csl". The styles in the folder "dependent" only name another style.
        let name = entry.name().unwrap().into_owned();
        if let [_, name] = name.split('/').collect::<Vec<_>>()[..]
            && let Some(name) = name.strip_suffix(".csl")
        {
            let mut style = String::new();
            entry.read_to_string(&mut style).unwrap();
            styles.push((name.to_owned(), style));
        }
    }
    let (numbered, wrong) = check_all(&styles);
    println!("{} styles, {numbered} checks of a style with numbers", styles.len());
    // NIST puts the "[" before the whole reference instead of before the number, so the "[" stays. Qeios writes
    // "{r/1/ … /}", of which the "/}" stays.
    assert_eq!(wrong, ["nist-technical-publication-journal-of-research-of-nist", "qeios"]);
}
