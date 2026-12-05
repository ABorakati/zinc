// Parity tests for core/test/import/resolve-files.test.ts ("resolveAttachmentFile" group).
// Included at the end of `mod tests` in resolve_files.rs, so `TempDir`, `put` and `Path` are in scope.

const PARITY_LONG_NAME: &str = "Smith et al. - 2021 - A study of surgical outcomes in elderly patients.pdf";

struct ParityFixture {
    _tmp: TempDir,
    storage: String,
    base: String,
    index: FileIndex,
}

fn parity_fixture() -> ParityFixture {
    let tmp = TempDir::new();
    let storage = tmp.0.join("Zotero").join("storage");
    let base = tmp.0.join("Library");
    let other = tmp.0.join("Mendeley");
    put(&storage.join("AAAAAAAA").join("canon.pdf"), b"%PDF-1.4");
    put(&base.join("Sub").join(PARITY_LONG_NAME), b"%PDF-1.4");
    put(
        &other.join("Kleeff et al").join("BJC").join("kleeff2016.pdf"),
        b"%PDF-kleeff",
    );
    let storage_s = storage.to_string_lossy().into_owned();
    let base_s = base.to_string_lossy().into_owned();
    let index = build_file_index(
        &[
            base_s.clone(),
            storage_s.clone(),
            other.to_string_lossy().into_owned(),
        ],
        None,
        None,
    );
    ParityFixture {
        _tmp: tmp,
        storage: storage_s,
        base: base_s,
        index,
    }
}

#[test]
fn parity_resolve_canonical_attachments_path() {
    let fx = parity_fixture();
    let m = resolve_attachment_file(
        &FileSpec {
            key: "LINK0001".into(),
            filename: Some("x".into()),
            ..Default::default()
        },
        Some(&format!("attachments:Sub/{PARITY_LONG_NAME}")),
        &fx.storage,
        Some(&fx.base),
        true,
        Some(&fx.index),
    )
    .expect("canonical attachments: path resolves");
    assert_eq!(m.how, MatchHow::Canonical);
    assert!(m.path.replace('\\', "/").ends_with(&format!("Sub/{PARITY_LONG_NAME}")));
}

#[test]
fn parity_resolve_linked_file_moved_out_of_base() {
    let fx = parity_fixture();
    let m = resolve_attachment_file(
        &FileSpec {
            key: "LINK0002".into(),
            filename: Some(PARITY_LONG_NAME.into()),
            ..Default::default()
        },
        Some(&format!("attachments:Gone/{PARITY_LONG_NAME}")),
        &fx.storage,
        Some(&fx.base),
        true,
        Some(&fx.index),
    )
    .expect("moved linked file is found by name");
    assert_eq!(m.how, MatchHow::Exact);
    assert!(m.path.replace('\\', "/").ends_with(&format!("Sub/{PARITY_LONG_NAME}")));
}

#[test]
fn parity_resolve_nothing_found_is_none() {
    let fx = parity_fixture();
    assert!(
        resolve_attachment_file(
            &FileSpec {
                key: "NONE0000".into(),
                filename: Some("nope.pdf".into()),
                ..Default::default()
            },
            Some("storage:nope.pdf"),
            &fx.storage,
            Some(&fx.base),
            true,
            Some(&fx.index),
        )
        .is_none()
    );
}
