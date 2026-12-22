//! Full export: every format the old dialog offered, the notes switch, collection
//! subtrees, the single selected item, and Zotero RDF attachment files.

use std::fs;

use gpui::{AppContext as _, Entity, TestAppContext};
use zn_ui_state::backend::{ExportFullRequest, ExportScope};
use zn_ui_state::AppState;
use zn_test_fixtures::{seed_keys, EnvIsolationGuard, TempLibraryFixture};

struct Rig {
    state: Entity<AppState>,
    fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

fn rig(cx: &mut TestAppContext, label: &str) -> Rig {
    let fixture = TempLibraryFixture::seeded(label).expect("fixture");
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let app_state =
        AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false).expect("open");
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    cx.run_until_parked();
    Rig {
        state,
        fixture,
        _env: env,
    }
}

fn export(
    cx: &mut TestAppContext,
    rig: &Rig,
    format: &str,
    scope: ExportScope,
    include_notes: bool,
    include_files: bool,
    dest: &std::path::Path,
) -> String {
    let req = ExportFullRequest {
        dest_path: dest.to_path_buf(),
        format: format.to_owned(),
        scope,
        include_notes,
        include_files,
        ascii: None,
        translator_id: None,
    };
    let result = rig
        .state
        .read_with(cx, |st, _| st.export_full_to_path(&req))
        .unwrap_or_else(|error| panic!("{format}: {error}"));
    assert!(result.count > 0, "{format}: no items");
    fs::read_to_string(dest).unwrap_or_else(|error| panic!("{format}: {error}"))
}

#[gpui::test]
fn every_old_format_writes_non_empty_text_and_reimports_where_it_can(cx: &mut TestAppContext) {
    let r = rig(cx, "export-every-format");
    let out = r.fixture.dir.join("out");
    fs::create_dir_all(&out).expect("output dir");

    let formats = [
        ("bibtex", "bib"),
        ("biblatex", "bib"),
        ("betterbibtex", "bib"),
        ("betterbiblatex", "bib"),
        ("ris", "ris"),
        ("csljson", "json"),
        ("bettercsljson", "json"),
        ("bettercslyaml", "yml"),
        ("rdf", "rdf"),
        ("mods", "xml"),
        ("csv", "csv"),
    ];
    for (format, extension) in formats {
        let dest = out.join(format!("library.{extension}"));
        let text = export(
            cx,
            &r,
            format,
            ExportScope::Selected(vec![seed_keys::ITEM_LANCET.to_owned()]),
            true,
            format == "rdf",
            &dest,
        );
        assert!(!text.trim().is_empty(), "{format} wrote an empty file");

        if matches!(format, "bibtex" | "ris" | "csljson" | "rdf" | "mods") {
            let imported = zn_wasm_runtime::import_text_auto(&text)
                .unwrap_or_else(|error| panic!("{format} did not re-import: {error}"));
            assert!(!imported.is_empty(), "{format} re-imported no items");
        }
    }
}

#[gpui::test]
fn one_selected_item_exports_only_that_item(cx: &mut TestAppContext) {
    let r = rig(cx, "export-single-selection");
    let dest = r.fixture.dir.join("single.ris");
    let text = export(
        cx,
        &r,
        "ris",
        ExportScope::Selected(vec![seed_keys::ITEM_LANCET.to_owned()]),
        true,
        false,
        &dest,
    );
    assert!(text.contains("Patel"), "{text}");
    assert!(!text.contains("Smith"), "another item leaked in: {text}");
}

#[gpui::test]
fn including_notes_adds_them_to_the_export(cx: &mut TestAppContext) {
    let r = rig(cx, "export-notes");
    let without = r.fixture.dir.join("without-notes.ris");
    let with = r.fixture.dir.join("with-notes.ris");
    let scope = ExportScope::Selected(vec![seed_keys::ITEM_LANCET.to_owned()]);

    let plain = export(cx, &r, "ris", scope.clone(), false, false, &without);
    let noted = export(cx, &r, "ris", scope, true, false, &with);
    assert!(!plain.contains("Pooled sensitivity"), "{plain}");
    assert!(noted.contains("Pooled sensitivity"), "{noted}");
}

#[gpui::test]
fn collection_scope_includes_subcollections(cx: &mut TestAppContext) {
    let r = rig(cx, "export-collection-subtree");
    let dest = r.fixture.dir.join("collection.ris");
    let text = export(
        cx,
        &r,
        "ris",
        ExportScope::Collection(seed_keys::COL_CLINICAL.to_owned()),
        false,
        false,
        &dest,
    );
    assert!(text.contains("foundation models"), "{text}");
    assert!(
        text.contains("Enhanced recovery after surgery"),
        "the child collection's item is missing: {text}"
    );
    assert!(
        !text.contains("retained-mode GPU"),
        "an out-of-scope item leaked: {text}"
    );
}

#[gpui::test]
fn zotero_rdf_copies_attachment_files_into_numbered_folders(cx: &mut TestAppContext) {
    let r = rig(cx, "export-rdf-files");
    let dest = r.fixture.dir.join("rdf-out").join("library.rdf");
    let req = ExportFullRequest {
        dest_path: dest.clone(),
        format: "rdf".to_owned(),
        scope: ExportScope::Selected(vec![seed_keys::ITEM_LANCET.to_owned()]),
        include_notes: true,
        include_files: true,
        ascii: None,
        translator_id: None,
    };
    let result = r
        .state
        .read_with(cx, |st, _| st.export_full_to_path(&req))
        .expect("RDF export");
    assert_eq!(result.files, 1, "one attachment file should travel");
    assert!(result.path.is_file(), "the .rdf file was not written");
    let copied = dest
        .with_file_name("files")
        .join("1")
        .join("demo-article.pdf");
    assert!(
        copied.is_file(),
        "missing copied attachment {}",
        copied.display()
    );

    let text = fs::read_to_string(&dest).expect("read RDF");
    assert!(text.contains("files/1/demo-article.pdf"), "{text}");
}
