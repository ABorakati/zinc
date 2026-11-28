use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Core icons guaranteed to be embedded even if referenced dynamically or via fallback.
const BASELINE_ICONS: &[&str] = &[
    "alert-circle",
    "alert-triangle",
    "align-center",
    "align-left",
    "align-right",
    "arrow-down",
    "arrow-left",
    "arrow-right",
    "arrow-up",
    "bold",
    "book-open",
    "bookmark",
    "calendar",
    "check",
    "check-circle",
    "chevron-down",
    "chevron-left",
    "chevron-right",
    "chevron-up",
    "chevrons-up-down",
    "circle-alert",
    "circle-check",
    "circle-help",
    "circle-x",
    "clock",
    "code",
    "copy",
    "database",
    "download",
    "edit",
    "external-link",
    "eye",
    "file",
    "file-plus",
    "file-text",
    "filter",
    "flask-conical",
    "folder",
    "folder-open",
    "folder-plus",
    "globe",
    "grip-vertical",
    "heading-1",
    "heading-2",
    "heading-3",
    "highlighter",
    "home",
    "image",
    "inbox",
    "info",
    "italic",
    "layers",
    "layout-dashboard",
    "layout-grid",
    "layout-list",
    "library",
    "link",
    "list",
    "list-ordered",
    "list-todo",
    "lock",
    "mail",
    "maximize-2",
    "menu",
    "microscope",
    "minimize-2",
    "minus",
    "moon",
    "more-horizontal",
    "more-vertical",
    "palette",
    "panel-bottom",
    "panel-left",
    "panel-right",
    "paperclip",
    "pencil",
    "pin",
    "plug",
    "plus",
    "printer",
    "puzzle",
    "quote",
    "redo",
    "refresh-cw",
    "rotate-ccw",
    "rotate-cw",
    "save",
    "scissors",
    "search",
    "settings",
    "share",
    "shield",
    "sliders",
    "sparkles",
    "square",
    "star",
    "sticky-note",
    "strikethrough",
    "sun",
    "table",
    "tag",
    "terminal",
    "trash-2",
    "type",
    "underline",
    "undo",
    "upload",
    "user",
    "users",
    "wrench",
    "x",
    "zap",
    "zoom-in",
    "zoom-out",
];

fn is_valid_icon_slug(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 48
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn collect_available_icons(icon_dir: &Path) -> BTreeMap<String, PathBuf> {
    let mut map = BTreeMap::new();
    let Ok(entries) = fs::read_dir(icon_dir) else {
        return map;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("svg") {
            continue;
        }
        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
            if is_valid_icon_slug(stem) {
                map.insert(stem.to_owned(), path);
            }
        }
    }
    map
}

fn scan_rust_literals(src: &str, available: &BTreeMap<String, PathBuf>, out: &mut BTreeSet<String>) {
    let bytes = src.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            let start = i + 1;
            i = start;
            let mut has_escape = false;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    has_escape = true;
                    i += 2;
                    continue;
                }
                if bytes[i] == b'"' {
                    break;
                }
                i += 1;
            }
            if !has_escape && i < bytes.len() && i > start && (i - start) <= 48 {
                if let Ok(candidate) = std::str::from_utf8(&bytes[start..i]) {
                    if is_valid_icon_slug(candidate) && available.contains_key(candidate) {
                        out.insert(candidate.to_owned());
                    }
                }
            }
        }
        i += 1;
    }
}

fn walk_rs_files(dir: &Path, available: &BTreeMap<String, PathBuf>, out: &mut BTreeSet<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk_rs_files(&path, available, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            if let Ok(content) = fs::read_to_string(&path) {
                scan_rust_literals(&content, available, out);
            }
        }
    }
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let gpui_rs_root = manifest_dir
        .parent()
        .and_then(Path::parent)
        .expect("gpui-rs root");
    let gpui_rs_icons = gpui_rs_root.join("assets").join("icons");
    let icon_dir = if gpui_rs_icons.is_dir() {
        gpui_rs_icons
    } else if let Some(repo_root) = gpui_rs_root.parent() {
        repo_root
            .join("gpui-ui")
            .join("node_modules")
            .join("lucide-static")
            .join("icons")
    } else {
        gpui_rs_icons
    };
    println!("cargo:rerun-if-changed={}", icon_dir.display());

    let available = collect_available_icons(&icon_dir);
    let mut selected = BTreeSet::new();

    for name in BASELINE_ICONS {
        if available.contains_key(*name) {
            selected.insert((*name).to_owned());
        }
    }

    let crates_dir = gpui_rs_root.join("crates");
    if let Ok(crates) = fs::read_dir(&crates_dir) {
        for crate_entry in crates.flatten() {
            let src_dir = crate_entry.path().join("src");
            if src_dir.is_dir() {
                walk_rs_files(&src_dir, &available, &mut selected);
            }
        }
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let out_file = out_dir.join("embedded_icons.rs");
    let mut file = fs::File::create(&out_file).expect("failed to create embedded_icons.rs");

    writeln!(file, "pub const EMBEDDED_SVG_ICONS: &[(&str, &str)] = &[").unwrap();
    for name in &selected {
        if let Some(svg_path) = available.get(name) {
            if let Ok(raw) = fs::read_to_string(svg_path) {
                let normalized = raw.trim().replace("currentColor", "#000");
                writeln!(file, "    ({name:?}, {normalized:?}),").unwrap();
            }
        }
    }
    writeln!(file, "];").unwrap();
}
