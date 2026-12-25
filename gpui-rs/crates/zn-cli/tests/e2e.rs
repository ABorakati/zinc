use std::path::{Path, PathBuf};
use std::process::Command;

fn find_sibling_zinc_gpui() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("ZINC_EXE")
        && !p.trim().is_empty()
    {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Some(pb);
        }
    }
    let me = PathBuf::from(env!("CARGO_BIN_EXE_zinc-cli"));
    let name = if cfg!(windows) {
        "zinc-gpui.exe"
    } else {
        "zinc-gpui"
    };
    let sib = me.parent()?.join(name);
    sib.is_file().then_some(sib)
}

fn copy_demo_db() -> Option<(PathBuf, PathBuf)> {
    let src = Path::new("C:/dev/zinc-dev/library/papers-12000.sqlite");
    if !src.is_file() {
        return None;
    }
    let dir = std::env::temp_dir().join(format!("zn-cli-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let data = dir.join("data");
    let cfg = dir.join("cfg");
    std::fs::create_dir_all(&data).ok()?;
    std::fs::create_dir_all(&cfg).ok()?;
    let db = dir.join("library.sqlite");
    std::fs::copy(src, &db).ok()?;
    let mut perms = std::fs::metadata(&db).ok()?.permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    perms.set_readonly(false);
    std::fs::set_permissions(&db, perms).ok()?;
    Some((dir, db))
}

#[test]
fn real_binary_lists_searches_and_reports_errors() {
    let Some(zinc_exe) = find_sibling_zinc_gpui() else {
        eprintln!("skipping e2e test: zinc-gpui not built");
        return;
    };
    let Some((dir, db)) = copy_demo_db() else {
        eprintln!("skipping e2e test: sample library not present");
        return;
    };
    let cli = env!("CARGO_BIN_EXE_zinc-cli");
    let run = |args: &[&str]| {
        Command::new(cli)
            .env("ZINC_EXE", &zinc_exe)
            .env("ZN_CONFIG_DIR", dir.join("cfg"))
            .env("ZN_DATA_DIR", dir.join("data"))
            .args(args)
            .output()
            .expect("run zinc-cli")
    };
    let db_str = db.to_str().unwrap();

    let list = run(&["--library-file", db_str, "--help"]);
    assert_eq!(
        list.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&list.stderr)
    );
    let list_out = String::from_utf8(list.stdout).unwrap();
    assert!(list_out.contains("list-libraries"));
    assert!(list_out.contains("search-library"));

    let libs = run(&["--library-file", db_str, "list-libraries"]);
    assert_eq!(
        libs.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&libs.stderr)
    );
    let libs_json: serde_json::Value = serde_json::from_slice(&libs.stdout).unwrap();
    assert!(libs_json.is_array() || libs_json.is_object());

    let bad_key = run(&["--library-file", db_str, "get-item", "ZZZZ9999"]);
    assert_eq!(bad_key.status.code(), Some(1));

    let bad_tool = run(&["--library-file", db_str, "serach-library"]);
    assert_eq!(bad_tool.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&bad_tool.stderr).contains("search-library"));

    let _ = std::fs::remove_dir_all(&dir);
}
