//! Export, import and backup MCP tools (`export_items`, `import_items`, `backup_library`).
//!
//! Pure-Rust and `wasm32-unknown-unknown` compatible: direct filesystem reads and writes
//! are gated behind `#[cfg(not(target_arch = "wasm32"))]`.

use serde_json::{Map, Value, json};

use zn_base::error::{CoreError, CoreResult};
use zn_base::traits::SqlBackend;
use zn_db::db::libraries::USER_LIBRARY;
use zn_ops::import::{
    ImportDuplicatePolicy, ImportTextRequest, import_text_into_library, preview_import_text,
};
use zn_zport::export_full::{
    ExportFormatOptions, ExportScope, GatheredExport, format_gathered_export, gather_full_export,
    slice_gathered, validate_scope_library,
};

use crate::mcp::tools::{
    McpOptions, ToolDef, ToolResult, effective_base_dir, opt_bool, opt_enum, opt_library, opt_str,
    write_hints,
};

/// Maximum characters returned inline by `export_items` when `outputPath` is omitted.
const MAX_EXPORT_CHARS: usize = 100_000;
/// Maximum input size (bytes) accepted by `import_items` for either `content` or `filePath`.
const MAX_IMPORT_BYTES: usize = 20 * 1024 * 1024;
/// Maximum number of created item keys returned inline by `import_items`.
const MAX_RETURNED_CREATED_KEYS: usize = 100;

/// File extensions allowed for `import_items.filePath`.
const ALLOWED_IMPORT_EXTENSIONS: &[&str] = &[
    ".bib", ".bibtex", ".ris", ".json", ".enw", ".xml", ".nbib", ".rdf", ".mods", ".csv", ".txt",
];

#[derive(Debug, Clone, Copy)]
struct ExportFormatSpec {
    arg_name: &'static str,
    core_name: &'static str,
    ext: &'static str,
}

const EXPORT_FORMATS: &[ExportFormatSpec] = &[
    ExportFormatSpec {
        arg_name: "bibtex",
        core_name: "bibtex",
        ext: ".bib",
    },
    ExportFormatSpec {
        arg_name: "biblatex",
        core_name: "biblatex",
        ext: ".bib",
    },
    ExportFormatSpec {
        arg_name: "better-bibtex",
        core_name: "betterbibtex",
        ext: ".bib",
    },
    ExportFormatSpec {
        arg_name: "better-biblatex",
        core_name: "betterbiblatex",
        ext: ".bib",
    },
    ExportFormatSpec {
        arg_name: "ris",
        core_name: "ris",
        ext: ".ris",
    },
    ExportFormatSpec {
        arg_name: "csljson",
        core_name: "csljson",
        ext: ".json",
    },
    ExportFormatSpec {
        arg_name: "better-csljson",
        core_name: "bettercsljson",
        ext: ".json",
    },
    ExportFormatSpec {
        arg_name: "csv",
        core_name: "csv",
        ext: ".csv",
    },
    ExportFormatSpec {
        arg_name: "mods",
        core_name: "mods",
        ext: ".xml",
    },
    ExportFormatSpec {
        arg_name: "rdf",
        core_name: "rdf",
        ext: ".rdf",
    },
];

fn lookup_export_format(name: &str) -> CoreResult<ExportFormatSpec> {
    EXPORT_FORMATS
        .iter()
        .copied()
        .find(|spec| spec.arg_name == name)
        .ok_or_else(|| {
            let allowed: Vec<&str> = EXPORT_FORMATS.iter().map(|s| s.arg_name).collect();
            CoreError::InvalidInput(format!("format must be one of: {}", allowed.join(", ")))
        })
}

/// Definitions of `export_items` and `import_items`.
pub fn tool_defs() -> Vec<ToolDef> {
    let format_names: Vec<&str> = EXPORT_FORMATS.iter().map(|s| s.arg_name).collect();
    vec![
        ToolDef {
            name: "export_items".into(),
            title: Some("Export items".into()),
            description: concat!(
                "Export library items in a bibliographic format (BibTeX, BibLaTeX, Better BibTeX, Better BibLaTeX, ",
                "RIS, CSL JSON, Better CSL JSON, CSV, MODS, or Zotero RDF). ",
                "Pass exactly one of itemKeys, collectionKey, or wholeLibrary: true. ",
                "Without outputPath, returns text capped at 100,000 characters cut between entries. ",
                "With outputPath, writes a new file with the matching extension and never overwrites an existing file. ",
                "Relative paths are allowed only over stdio."
            )
            .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "format": {
                        "type": "string",
                        "enum": format_names,
                        "description": "Export format"
                    },
                    "itemKeys": {
                        "type": "array",
                        "items": { "type": "string", "minLength": 1 },
                        "minItems": 1,
                        "description": "Item keys to export (mutually exclusive with collectionKey and wholeLibrary)"
                    },
                    "collectionKey": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Collection key to export (mutually exclusive with itemKeys and wholeLibrary)"
                    },
                    "includeSubcollections": {
                        "type": "boolean",
                        "description": "Include items in subcollections when using collectionKey (default true)"
                    },
                    "wholeLibrary": {
                        "type": "boolean",
                        "description": "Set true to export the entire library (mutually exclusive with itemKeys and collectionKey)"
                    },
                    "library": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Library id from list_libraries; omit for My Library"
                    },
                    "includeNotes": {
                        "type": "boolean",
                        "description": "Include child notes in the export (default true)"
                    },
                    "ascii": {
                        "type": "boolean",
                        "description": "Write non-ASCII characters as LaTeX commands for Better BibTeX or Better BibLaTeX"
                    },
                    "outputPath": {
                        "type": "string",
                        "minLength": 1,
                        "description": "New output file path with matching extension; never overwrites an existing file; relative only over stdio"
                    }
                },
                "required": ["format"]
            }),
            output_schema: None,
            annotations: write_hints(false, false),
        },
        ToolDef {
            name: "import_items".into(),
            title: Some("Import items".into()),
            description: concat!(
                "Import bibliographic records (BibTeX, BibLaTeX, RIS, CSL JSON, EndNote XML/ENW, PubMed MEDLINE, ",
                "MODS, Zotero RDF, or CSV) from inline content or a local file path. ",
                "Pass exactly one of content or filePath; format is detected automatically when omitted. ",
                "Use dryRun: true to preview counts, the first 20 titles, duplicates, and warnings without writing. ",
                "File attachments named in inline text or over HTTP are never copied or linked; over stdio with filePath, ",
                "only files inside the imported file's folder are allowed."
            )
            .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "content": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Bibliographic text to import (mutually exclusive with filePath; max 20 MB)"
                    },
                    "filePath": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Path to a bibliography file (.bib, .bibtex, .ris, .json, .enw, .xml, .nbib, .rdf, .mods, .csv, .txt; max 20 MB; relative only over stdio)"
                    },
                    "format": {
                        "type": "string",
                        "description": "Optional format override (bibtex, biblatex, ris, csljson, better-csljson, endnote-xml, enw, pubmed-nbib, rdf, mods, csv)"
                    },
                    "collectionKey": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Existing collection key to file imported items into"
                    },
                    "newCollectionName": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Name of a new collection to create for imported items"
                    },
                    "library": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Target library id from list_libraries; omit for My Library"
                    },
                    "duplicatePolicy": {
                        "type": "string",
                        "enum": ["skip", "import"],
                        "description": "Skip duplicates by DOI/ISBN (default) or import them anyway"
                    },
                    "dryRun": {
                        "type": "boolean",
                        "description": "Preview what would be imported without changing the library (default false)"
                    }
                }
            }),
            output_schema: None,
            annotations: write_hints(false, false),
        },
        ToolDef {
            name: "backup_library".into(),
            title: Some("Back up the library".into()),
            description: concat!(
                "Write the whole library, with its group libraries, into one file, also while Zinc is open. ",
                "PDFs and other attached files are not in it. ",
                "An earlier backup at outputPath is replaced once the new one is complete, and stays untouched if nothing changed; ",
                "any other file is never replaced. ",
                "With asTextFiles it is a folder of small text files, and only those that changed are written; this needs excludeCacheData. ",
                "Relative paths are allowed only over stdio."
            )
            .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "outputPath": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Backup file, ending with .sqlite, or the folder for asTextFiles. Outside the folder of the library; relative only over stdio"
                    },
                    "excludeCacheData": {
                        "type": "boolean",
                        "description": "Leave out the search index and the text extracted from PDFs. Zinc rebuilds them after a restore (default false)"
                    },
                    "asTextFiles": {
                        "type": "boolean",
                        "description": "Write many small text files into the folder outputPath. Only with excludeCacheData, because cache data cannot be written this way. For backup programs that store only what changed (default false)"
                    }
                },
                "required": ["outputPath"]
            }),
            output_schema: None,
            annotations: write_hints(true, true),
        },
        ToolDef {
            name: "join_backup_files".into(),
            title: Some("Join the files of a backup".into()),
            description: concat!(
                "Make one library file from a backup that backup_library wrote with asTextFiles. ",
                "The checksum of every file is compared first. The library that Zinc uses does not change. ",
                "Only an earlier backup at outputPath is replaced, never another file. ",
                "Relative paths are allowed only over stdio."
            )
            .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "backupFolder": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Folder with the text files; relative only over stdio"
                    },
                    "outputPath": {
                        "type": "string",
                        "minLength": 1,
                        "description": "New library file, ending with .sqlite, outside the folder of the library; relative only over stdio"
                    }
                },
                "required": ["backupFolder", "outputPath"]
            }),
            output_schema: None,
            annotations: write_hints(true, true),
        },
    ]
}

/// Dispatch `export_items`, `import_items`, `backup_library` or `join_backup_files`. Returns `None` for any other tool name.
pub fn call(
    db: &dyn SqlBackend,
    name: &str,
    args: &Map<String, Value>,
    opts: &McpOptions<'_>,
) -> Option<CoreResult<ToolResult>> {
    match name {
        "export_items" => Some(dispatch_export_items(db, args, opts)),
        "import_items" => Some(dispatch_import_items(db, args, opts)),
        "backup_library" => Some(dispatch_backup_library(db, args, opts)),
        "join_backup_files" => Some(dispatch_join_backup_files(args, opts)),
        _ => None,
    }
}

// -------------------------------------------------------------- backup_library

fn dispatch_backup_library(
    db: &dyn SqlBackend,
    obj: &Map<String, Value>,
    opts: &McpOptions<'_>,
) -> CoreResult<ToolResult> {
    let raw = opt_str(obj, "outputPath")?
        .ok_or_else(|| CoreError::InvalidInput("outputPath must be a non-empty string".into()))?;
    let exclude_cache_data = opt_bool(obj, "excludeCacheData")?.unwrap_or(false);
    let as_text_files = opt_bool(obj, "asTextFiles")?.unwrap_or(false);
    if as_text_files && !exclude_cache_data {
        return Err(CoreError::InvalidInput(
            concat!(
                "a backup as text files cannot hold cache data, which is the search index and the text extracted from PDFs. ",
                "Zinc makes both again after a restore. To make the backup without them, add --exclude-cache-data ",
                "(excludeCacheData in MCP). Nothing was written"
            )
            .into(),
        ));
    }
    let path = validate_and_resolve_output_path(raw, if as_text_files { "" } else { ".sqlite" }, opts)?;

    #[cfg(not(target_arch = "wasm32"))]
    {
        use zn_db::library_backup::{Content, write_backup, write_backup_as_text_files};
        let library = db
            .query_rows("SELECT file FROM pragma_database_list WHERE name = 'main'", &[])?
            .first()
            .and_then(|row| row.get_str("file"))
            .filter(|file| !file.is_empty())
            .ok_or_else(|| CoreError::InvalidInput("this library is not saved in a file".into()))?
            .to_owned();
        if as_text_files {
            let written = write_backup_as_text_files(&library, std::path::Path::new(&path))?;
            return Ok(ToolResult::json_value(&json!({
                "outputPath": path,
                "bytes": written.bytes,
                "files": written.files,
                "changedFiles": written.changed,
                "changed": written.changed > 0
            })));
        }
        let content = if exclude_cache_data { Content::WithoutCacheData } else { Content::Everything };
        let written = write_backup(&library, std::path::Path::new(&path), content)?;
        Ok(ToolResult::json_value(&json!({
            "outputPath": path,
            "bytes": written.bytes,
            "changed": written.changed
        })))
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (db, exclude_cache_data, as_text_files, path);
        Err(CoreError::InvalidInput("backups are unavailable in the browser edition".into()))
    }
}

fn dispatch_join_backup_files(obj: &Map<String, Value>, opts: &McpOptions<'_>) -> CoreResult<ToolResult> {
    let path = |name: &str| {
        opt_str(obj, name)?.ok_or_else(|| CoreError::InvalidInput(format!("{name} must be a non-empty string")))
    };
    let folder = path("backupFolder")?.trim();
    validate_path_common(folder, "backupFolder")?;
    let out = validate_and_resolve_output_path(path("outputPath")?, ".sqlite", opts)?;
    #[cfg(not(target_arch = "wasm32"))]
    {
        let folder = absolute_path(folder, "backupFolder", opts)?;
        let bytes = zn_db::library_backup::library_from_text_files(
            std::path::Path::new(&folder),
            std::path::Path::new(&out),
        )?;
        Ok(ToolResult::json_value(&json!({ "outputPath": out, "bytes": bytes })))
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = out;
        Err(CoreError::InvalidInput("backups are unavailable in the browser edition".into()))
    }
}

// ---------------------------------------------------------------- export_items

fn parse_export_scope(obj: &Map<String, Value>, library: Option<i64>) -> CoreResult<ExportScope> {
    let item_keys = match obj.get("itemKeys") {
        None | Some(Value::Null) => None,
        Some(Value::Array(arr)) => {
            if arr.is_empty() {
                return Err(CoreError::InvalidInput(
                    "itemKeys must be a non-empty array".into(),
                ));
            }
            let mut out = Vec::with_capacity(arr.len());
            for v in arr {
                match v {
                    Value::String(s) if !s.trim().is_empty() => out.push(s.clone()),
                    _ => {
                        return Err(CoreError::InvalidInput(
                            "itemKeys entries must be non-empty strings".into(),
                        ));
                    }
                }
            }
            Some(out)
        }
        Some(_) => {
            return Err(CoreError::InvalidInput(
                "itemKeys must be an array of non-empty strings".into(),
            ));
        }
    };

    let collection_key = match obj.get("collectionKey") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.clone()),
        Some(Value::String(_)) => {
            return Err(CoreError::InvalidInput(
                "collectionKey must be a non-empty string".into(),
            ));
        }
        Some(_) => {
            return Err(CoreError::InvalidInput(
                "collectionKey must be a string".into(),
            ));
        }
    };

    let include_subcollections = opt_bool(obj, "includeSubcollections")?.unwrap_or(true);
    let whole_library = opt_bool(obj, "wholeLibrary")?.unwrap_or(false);

    let chosen = usize::from(item_keys.is_some())
        + usize::from(collection_key.is_some())
        + usize::from(whole_library);
    if chosen != 1 {
        return Err(CoreError::InvalidInput(
            "specify exactly one of itemKeys, collectionKey, or wholeLibrary: true".into(),
        ));
    }

    if let Some(keys) = item_keys {
        Ok(ExportScope::Selected(keys))
    } else if let Some(key) = collection_key {
        Ok(ExportScope::Collection {
            key,
            include_subcollections,
        })
    } else {
        Ok(ExportScope::Library(library.unwrap_or(USER_LIBRARY)))
    }
}

fn dispatch_export_items(
    db: &dyn SqlBackend,
    obj: &Map<String, Value>,
    opts: &McpOptions<'_>,
) -> CoreResult<ToolResult> {
    let format_raw = opt_str(obj, "format")?
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CoreError::InvalidInput("format must be a non-empty string".into()))?;
    let spec = lookup_export_format(format_raw)?;
    let library = opt_library(db, obj)?;
    let scope = parse_export_scope(obj, library)?;
    validate_scope_library(db, &scope, library)?;

    let include_notes = opt_bool(obj, "includeNotes")?.unwrap_or(true);
    let ascii = opt_bool(obj, "ascii")?;
    let output_path = match obj.get("outputPath") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.as_str()),
        Some(Value::String(_)) => {
            return Err(CoreError::InvalidInput(
                "outputPath must be a non-empty string".into(),
            ));
        }
        Some(_) => {
            return Err(CoreError::InvalidInput(
                "outputPath must be a string".into(),
            ));
        }
    };

    let base_dir = effective_base_dir(opts);
    let gathered = gather_full_export(
        db,
        base_dir.as_deref(),
        spec.core_name,
        &scope,
        include_notes,
    )
    .map_err(CoreError::InvalidInput)?;

    let fmt_opts = ExportFormatOptions {
        include_notes,
        include_files: false,
        ascii,
    };

    if let Some(raw_out) = output_path {
        if gathered.items.is_empty() {
            return Err(CoreError::InvalidInput("no items to export".into()));
        }
        let resolved = validate_and_resolve_new_export_path(raw_out, spec.ext, opts)?;
        let content = format_gathered_export(db, spec.core_name, &gathered, &fmt_opts)
            .map_err(CoreError::InvalidInput)?;
        write_new_export_file(&resolved, content.as_bytes())?;
        return Ok(ToolResult::json_value(&json!({
            "format": spec.arg_name,
            "outputPath": resolved,
            "count": gathered.items.len(),
        })));
    }

    let total = gathered.items.len();
    if total == 0 {
        return Ok(ToolResult::json_value(&json!({
            "format": spec.arg_name,
            "text": "",
            "truncated": false,
            "returned": 0,
            "total": 0,
        })));
    }

    let (text, returned, truncated) =
        truncate_export_between_entries(db, spec.core_name, &gathered, &fmt_opts)?;
    let mut payload = json!({
        "format": spec.arg_name,
        "text": text,
        "truncated": truncated,
        "returned": returned,
        "total": total,
    });
    if truncated
        && returned == 0
        && let Some(map) = payload.as_object_mut()
    {
        map.insert(
            "note".into(),
            Value::String(
                "The first entry exceeds 100,000 characters; pass outputPath to write the full export or set includeNotes: false.".into(),
            ),
        );
    }
    Ok(ToolResult::json_value(&payload))
}

fn truncate_export_between_entries(
    db: &dyn SqlBackend,
    core_format: &str,
    gathered: &GatheredExport,
    fmt_opts: &ExportFormatOptions,
) -> CoreResult<(String, usize, bool)> {
    let total = gathered.items.len();
    let full = format_gathered_export(db, core_format, gathered, fmt_opts)
        .map_err(CoreError::InvalidInput)?;
    let full_chars = full.chars().count();
    if full_chars <= MAX_EXPORT_CHARS {
        return Ok((full, total, false));
    }

    let mut lo = 0usize;
    let mut hi = total.saturating_sub(1);
    let mut best_k = 0usize;
    let mut best_text = String::new();

    // Probe a proportional estimate first so large libraries converge in fewer passes.
    let est =
        ((total as f64 * MAX_EXPORT_CHARS as f64) / full_chars.max(1) as f64).floor() as usize;
    if est > 0 && est < hi {
        let slice = slice_gathered(gathered, est);
        let candidate = format_gathered_export(db, core_format, &slice, fmt_opts)
            .map_err(CoreError::InvalidInput)?;
        if candidate.chars().count() <= MAX_EXPORT_CHARS {
            best_k = est;
            best_text = candidate;
            lo = est;
        } else {
            hi = est - 1;
        }
    }

    while lo < hi {
        let mid = lo + (hi - lo + 1) / 2;
        let slice = slice_gathered(gathered, mid);
        let candidate = format_gathered_export(db, core_format, &slice, fmt_opts)
            .map_err(CoreError::InvalidInput)?;
        if candidate.chars().count() <= MAX_EXPORT_CHARS {
            best_k = mid;
            best_text = candidate;
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }

    Ok((best_text, best_k, true))
}

fn validate_path_common(trimmed: &str, field: &str) -> CoreResult<()> {
    if trimmed.is_empty() {
        return Err(CoreError::InvalidInput(format!(
            "{field} must be a non-empty path"
        )));
    }
    if trimmed.chars().any(|c| (c as u32) <= 0x1f || c == '\x7f') {
        return Err(CoreError::InvalidInput(format!(
            "invalid {field} (control character)"
        )));
    }
    if trimmed.starts_with("\\\\") || trimmed.starts_with("//") {
        return Err(CoreError::InvalidInput(
            "network and device paths are not allowed".into(),
        ));
    }
    if trimmed.split(['/', '\\']).any(|seg| seg == "..") {
        return Err(CoreError::InvalidInput(format!(
            "{field} must not contain \"..\" segments"
        )));
    }
    Ok(())
}

fn is_abs_path(s: &str) -> bool {
    s.starts_with('/') || {
        let b = s.as_bytes();
        b.len() >= 3
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && (b[2] == b'\\' || b[2] == b'/')
    }
}

fn has_unexpected_colon(path: &str) -> bool {
    let mut chars = path.chars();
    match (chars.next(), chars.next()) {
        (Some(d), Some(':')) if d.is_ascii_alphabetic() => chars.any(|c| c == ':'),
        _ => path.contains(':'),
    }
}

fn validate_and_resolve_new_export_path(
    raw: &str,
    expected_ext: &str,
    opts: &McpOptions<'_>,
) -> CoreResult<String> {
    let resolved = validate_and_resolve_output_path(raw, expected_ext, opts)?;
    #[cfg(not(target_arch = "wasm32"))]
    if std::fs::symlink_metadata(&resolved).is_ok() {
        return Err(CoreError::InvalidInput(format!(
            "output file already exists and will not be overwritten: {resolved}"
        )));
    }
    Ok(resolved)
}

/// A relative path starts from the current folder, and is allowed only over stdio.
#[cfg(not(target_arch = "wasm32"))]
fn absolute_path(trimmed: &str, field: &str, opts: &McpOptions<'_>) -> CoreResult<String> {
    if is_abs_path(trimmed) {
        return Ok(trimmed.to_owned());
    }
    if !opts.allow_relative_output_paths {
        return Err(CoreError::InvalidInput(format!(
            "{field} must be an absolute file path (relative paths are not allowed over HTTP)"
        )));
    }
    if trimmed.contains(':') {
        return Err(CoreError::InvalidInput(format!("invalid {field} (unexpected ':')")));
    }
    let cwd = std::env::current_dir().map_err(|e| CoreError::Io(format!("cannot read current directory: {e}")))?;
    Ok(cwd.join(trimmed).to_string_lossy().into_owned())
}

fn validate_and_resolve_output_path(
    raw: &str,
    expected_ext: &str,
    opts: &McpOptions<'_>,
) -> CoreResult<String> {
    let trimmed = raw.trim();
    validate_path_common(trimmed, "outputPath")?;
    if !trimmed.to_ascii_lowercase().ends_with(expected_ext) {
        return Err(CoreError::InvalidInput(format!(
            "outputPath must end with {expected_ext}: {trimmed}"
        )));
    }

    #[cfg(not(target_arch = "wasm32"))]
    {
        let abs_str = absolute_path(trimmed, "outputPath", opts)?;

        zn_base::util::safe_path::check_output_path_rules(&abs_str)
            .map_err(CoreError::InvalidInput)?;

        let p = std::path::Path::new(&abs_str);
        let file_name = p
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| CoreError::InvalidInput("outputPath must include a file name".into()))?;
        let parent = p
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
            .ok_or_else(|| {
                CoreError::InvalidInput("outputPath must have a parent directory".into())
            })?;
        let (canon_parent, canon_parent_str) =
            zn_base::util::safe_path::canonicalize_parent_dir(parent)
                .map_err(CoreError::InvalidInput)?;

        let resolved = canon_parent.join(file_name);
        let resolved_str = resolved.to_string_lossy().into_owned();
        zn_base::util::safe_path::check_output_path_rules(&resolved_str)
            .map_err(CoreError::InvalidInput)?;

        if let Some(resolver) = opts.forbidden_output_dirs {
            for dir in resolver() {
                if dir.trim().is_empty() {
                    continue;
                }
                if zn_base::util::safe_path::is_path_inside(&resolved_str, &dir)
                    || zn_base::util::safe_path::is_path_inside(&canon_parent_str, &dir)
                {
                    return Err(CoreError::InvalidInput(
                        "outputPath cannot be inside Zinc's library, storage, or Zotero data folder".into(),
                    ));
                }
                if let Ok(canon_dir) = std::fs::canonicalize(&dir) {
                    let cd_str = canon_dir.to_string_lossy();
                    if let Some(stripped) =
                        zn_base::util::safe_path::strip_windows_verbatim(&cd_str)
                        && (zn_base::util::safe_path::is_path_inside(&resolved_str, stripped)
                            || zn_base::util::safe_path::is_path_inside(
                                &canon_parent_str,
                                stripped,
                            ))
                    {
                        return Err(CoreError::InvalidInput(
                            "outputPath cannot be inside Zinc's library, storage, or Zotero data folder".into(),
                        ));
                    }
                }
            }
        }

        Ok(resolved_str)
    }

    #[cfg(target_arch = "wasm32")]
    {
        let _ = opts;
        zn_base::util::safe_path::check_output_path_rules(trimmed)
            .map_err(CoreError::InvalidInput)?;
        Err(CoreError::InvalidInput(
            "writing files is unavailable in the browser edition".into(),
        ))
    }
}

fn write_new_export_file(path: &str, bytes: &[u8]) -> CoreResult<()> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        use std::io::Write as _;
        let pb = std::path::Path::new(path);
        zn_pdf_annot::reserve_new_file(pb)?;
        let write_res = (|| -> CoreResult<()> {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(pb)
                .map_err(|e| CoreError::Io(format!("failed to open output file {path}: {e}")))?;
            file.write_all(bytes)
                .map_err(|e| CoreError::Io(format!("failed to write output file {path}: {e}")))?;
            file.sync_all()
                .map_err(|e| CoreError::Io(format!("failed to sync output file {path}: {e}")))?;
            Ok(())
        })();
        if let Err(e) = write_res {
            let _ = std::fs::remove_file(pb);
            return Err(e);
        }
        Ok(())
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (path, bytes);
        Err(CoreError::InvalidInput(
            "writing export files is unavailable in the browser edition".into(),
        ))
    }
}

// ---------------------------------------------------------------- import_items

fn has_allowed_import_extension(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    ALLOWED_IMPORT_EXTENSIONS
        .iter()
        .any(|ext| lower.ends_with(ext))
}

fn is_attachment_skip_warning(msg: &str) -> bool {
    msg.contains("attachment ")
        && (msg.contains(" skipped") || msg.contains("attachment not found"))
}

fn read_import_file(
    raw: &str,
    opts: &McpOptions<'_>,
) -> CoreResult<(String, Option<std::path::PathBuf>)> {
    let trimmed = raw.trim();
    validate_path_common(trimmed, "filePath")?;
    if has_unexpected_colon(trimmed) {
        return Err(CoreError::InvalidInput(
            "invalid filePath (hidden streams and unexpected ':' are not allowed)".into(),
        ));
    }
    if !has_allowed_import_extension(trimmed) {
        return Err(CoreError::InvalidInput(format!(
            "unsupported file type for filePath; expected one of: {}",
            ALLOWED_IMPORT_EXTENSIONS.join(", ")
        )));
    }

    #[cfg(not(target_arch = "wasm32"))]
    {
        use std::io::Read as _;
        let path = if is_abs_path(trimmed) {
            std::path::PathBuf::from(trimmed)
        } else {
            if !opts.allow_relative_output_paths {
                return Err(CoreError::InvalidInput(
                    "filePath must be an absolute file path (relative paths are not allowed over HTTP)".into(),
                ));
            }
            let cwd = std::env::current_dir()
                .map_err(|e| CoreError::Io(format!("cannot read current directory: {e}")))?;
            cwd.join(trimmed)
        };

        let link_meta = std::fs::symlink_metadata(&path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                CoreError::http(404, format!("import file not found: {}", path.display()))
            } else {
                CoreError::Io(format!(
                    "cannot inspect import file {}: {e}",
                    path.display()
                ))
            }
        })?;
        if link_meta.file_type().is_symlink() {
            return Err(CoreError::InvalidInput(
                "filePath must be an ordinary file, not a symbolic link".into(),
            ));
        }
        if !link_meta.file_type().is_file() {
            return Err(CoreError::InvalidInput(
                "filePath must be an ordinary file".into(),
            ));
        }
        if link_meta.len() > MAX_IMPORT_BYTES as u64 {
            return Err(CoreError::InvalidInput(
                "import file exceeds the 20 MB limit".into(),
            ));
        }

        let file = std::fs::File::open(&path).map_err(|e| {
            CoreError::Io(format!(
                "failed to open import file {}: {e}",
                path.display()
            ))
        })?;
        let opened_meta = file.metadata().map_err(|e| {
            CoreError::Io(format!(
                "cannot inspect import file {}: {e}",
                path.display()
            ))
        })?;
        if !opened_meta.file_type().is_file() {
            return Err(CoreError::InvalidInput(
                "filePath must be an ordinary file".into(),
            ));
        }
        if opened_meta.len() > MAX_IMPORT_BYTES as u64 {
            return Err(CoreError::InvalidInput(
                "import file exceeds the 20 MB limit".into(),
            ));
        }

        let mut buf = Vec::new();
        file.take((MAX_IMPORT_BYTES as u64) + 1)
            .read_to_end(&mut buf)
            .map_err(|e| {
                CoreError::Io(format!(
                    "failed to read import file {}: {e}",
                    path.display()
                ))
            })?;
        if buf.len() > MAX_IMPORT_BYTES {
            return Err(CoreError::InvalidInput(
                "import file exceeds the 20 MB limit".into(),
            ));
        }
        let text = String::from_utf8(buf)
            .map_err(|_| CoreError::InvalidInput("import file must be valid UTF-8 text".into()))?;

        // Only stdio imports may copy attachment files, and only from the imported file's folder.
        let base_path = if opts.allow_relative_output_paths {
            let parent = path
                .parent()
                .filter(|d| !d.as_os_str().is_empty())
                .unwrap_or_else(|| std::path::Path::new("."));
            let canon = std::fs::canonicalize(parent).map_err(|e| {
                CoreError::Io(format!(
                    "cannot resolve import folder {}: {e}",
                    parent.display()
                ))
            })?;
            let raw_parent = canon.to_string_lossy();
            let stripped = zn_base::util::safe_path::strip_windows_verbatim(&raw_parent)
                .ok_or_else(|| CoreError::InvalidInput("network paths are not allowed".into()))?;
            Some(std::path::PathBuf::from(stripped))
        } else {
            None
        };

        Ok((text, base_path))
    }

    #[cfg(target_arch = "wasm32")]
    {
        let _ = opts;
        Err(CoreError::InvalidInput(
            "reading import files is unavailable in the browser edition".into(),
        ))
    }
}

fn dispatch_import_items(
    db: &dyn SqlBackend,
    obj: &Map<String, Value>,
    opts: &McpOptions<'_>,
) -> CoreResult<ToolResult> {
    let content = match obj.get("content") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.as_str()),
        Some(Value::String(_)) => {
            return Err(CoreError::InvalidInput(
                "content must be a non-empty string".into(),
            ));
        }
        Some(_) => {
            return Err(CoreError::InvalidInput("content must be a string".into()));
        }
    };
    let file_path = match obj.get("filePath") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.as_str()),
        Some(Value::String(_)) => {
            return Err(CoreError::InvalidInput(
                "filePath must be a non-empty string".into(),
            ));
        }
        Some(_) => {
            return Err(CoreError::InvalidInput("filePath must be a string".into()));
        }
    };
    if content.is_some() == file_path.is_some() {
        return Err(CoreError::InvalidInput(
            "specify exactly one of content or filePath".into(),
        ));
    }

    let format = opt_str(obj, "format")?
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let collection_key = match obj.get("collectionKey") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.clone()),
        Some(Value::String(_)) => {
            return Err(CoreError::InvalidInput(
                "collectionKey must be a non-empty string".into(),
            ));
        }
        Some(_) => {
            return Err(CoreError::InvalidInput(
                "collectionKey must be a string".into(),
            ));
        }
    };
    let new_collection_name = match obj.get("newCollectionName") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.clone()),
        Some(Value::String(_)) => {
            return Err(CoreError::InvalidInput(
                "newCollectionName must be a non-empty string".into(),
            ));
        }
        Some(_) => {
            return Err(CoreError::InvalidInput(
                "newCollectionName must be a string".into(),
            ));
        }
    };
    if collection_key.is_some() && new_collection_name.is_some() {
        return Err(CoreError::InvalidInput(
            "specify at most one of collectionKey or newCollectionName".into(),
        ));
    }

    let library = opt_library(db, obj)?;
    let duplicate_policy = match opt_enum(obj, "duplicatePolicy", &["skip", "import"])? {
        Some("import") => ImportDuplicatePolicy::Import,
        _ => ImportDuplicatePolicy::Skip,
    };
    let dry_run = opt_bool(obj, "dryRun")?.unwrap_or(false);

    let (text, base_path) = if let Some(inline) = content {
        if inline.len() > MAX_IMPORT_BYTES {
            return Err(CoreError::InvalidInput(
                "content exceeds the 20 MB limit".into(),
            ));
        }
        // Inline content may come from untrusted sources: never copy or link local files.
        (inline.to_owned(), None)
    } else if let Some(path) = file_path {
        read_import_file(path, opts)?
    } else {
        return Err(CoreError::InvalidInput(
            "specify exactly one of content or filePath".into(),
        ));
    };

    let request = ImportTextRequest {
        text,
        format,
        base_path,
        collection_key,
        library,
        collection_name: new_collection_name,
        auto_tag: true,
        auto_attach_pdfs: false,
        duplicate_policy,
    };

    if dry_run {
        let preview = preview_import_text(db, &request)?;
        let would_skip = if duplicate_policy == ImportDuplicatePolicy::Skip {
            preview.duplicates.len()
        } else {
            0
        };
        let would_create = preview.total.saturating_sub(would_skip);
        return Ok(ToolResult::json_value(&json!({
            "dryRun": true,
            "format": preview.format,
            "total": preview.total,
            "wouldCreate": would_create,
            "wouldSkipDuplicates": would_skip,
            "notes": preview.notes,
            "attachments": preview.attachments,
            "titles": preview.titles,
            "duplicates": preview.duplicates,
            "warnings": preview.errors,
        })));
    }

    let res = import_text_into_library(db, request)?;
    let created_keys_truncated = res.item_keys.len() > MAX_RETURNED_CREATED_KEYS;
    let created_keys: Vec<&str> = res
        .item_keys
        .iter()
        .take(MAX_RETURNED_CREATED_KEYS)
        .map(String::as_str)
        .collect();
    let skipped_attachments: Vec<&str> = res
        .errors
        .iter()
        .filter(|e| is_attachment_skip_warning(e))
        .map(String::as_str)
        .collect();

    Ok(ToolResult::json_value(&json!({
        "format": res.format,
        "created": res.created,
        "skipped": res.skipped,
        "collections": res.collections,
        "attachments": res.attachments,
        "notes": res.notes,
        "collectionKey": res.collection_key,
        "createdKeys": created_keys,
        "createdKeysTruncated": created_keys_truncated,
        "duplicates": res.duplicates,
        "skippedAttachments": skipped_attachments,
        "warnings": res.errors,
    })))
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};
    use zn_db::db::collections::{CreateCollectionOptions, create_collection};
    use zn_db::db::items::{CreateItemOptions, create_item};
    use zn_db::db::rusqlite_backend::RusqliteBackend;

    fn call(
        db: &dyn SqlBackend,
        name: &str,
        args: &Value,
        opts: &McpOptions<'_>,
    ) -> Option<ToolResult> {
        Some(crate::mcp::tools::call_builtin_tool(db, name, args, opts))
    }

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "zn-mcp-library-io-{label}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn seed_item(
        db: &RusqliteBackend,
        title: &str,
        author_last: &str,
        year: &str,
        doi: Option<&str>,
        library: Option<i64>,
    ) -> String {
        let mut data = Map::new();
        data.insert("itemType".into(), json!("journalArticle"));
        data.insert("title".into(), json!(title));
        data.insert("date".into(), json!(year));
        data.insert(
            "creators".into(),
            json!([{"creatorType": "author", "firstName": "Ada", "lastName": author_last}]),
        );
        if let Some(d) = doi {
            data.insert("DOI".into(), json!(d));
        }
        let detail = create_item(db, &data, library, CreateItemOptions::default()).unwrap();
        detail.data["key"].as_str().unwrap().to_owned()
    }

    fn seed_note(db: &RusqliteBackend, parent_key: &str, html: &str) {
        let mut data = Map::new();
        data.insert("itemType".into(), json!("note"));
        data.insert("parentItem".into(), json!(parent_key));
        data.insert("note".into(), json!(html));
        create_item(db, &data, None, CreateItemOptions::default()).unwrap();
    }

    fn parse_ok_json(res: ToolResult) -> Value {
        assert_ne!(
            res.is_error,
            Some(true),
            "unexpected error: {:?}",
            res.content
        );
        serde_json::from_str(&res.content[0].text).unwrap()
    }

    #[test]
    fn tool_defs_and_call_dispatch() {
        let defs = tool_defs();
        assert_eq!(defs.len(), 4);
        let names: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, vec!["export_items", "import_items", "backup_library", "join_backup_files"]);
        for d in &defs {
            assert!(!d.annotations.read_only_hint);
            assert_eq!(d.annotations.destructive_hint, ["backup_library", "join_backup_files"].contains(&d.name.as_str()));
            assert!(!d.annotations.open_world_hint);
        }
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        assert!(
            call(&db, "export_items", &json!("bad"), &McpOptions::default())
                .unwrap()
                .is_error
                .unwrap_or(false)
        );
    }

    #[test]
    fn a_library_is_backed_up_and_the_backup_replaced() {
        let dir = temp_dir("backup");
        std::fs::create_dir_all(dir.join("library")).unwrap();
        let library = dir.join("library/library.sqlite").to_string_lossy().into_owned();
        let db = RusqliteBackend::open_library(&library).unwrap();
        let key = seed_item(&db, "Cold atoms", "Lovelace", "2026", None, None);
        let forbidden = || vec![dir.join("library").to_string_lossy().into_owned()];
        let opts = McpOptions { forbidden_output_dirs: Some(&forbidden), ..Default::default() };
        let back_up = |path: &std::path::Path, exclude: bool| {
            let args = json!({ "outputPath": path.to_string_lossy(), "excludeCacheData": exclude });
            call(&db, "backup_library", &args, &opts).unwrap()
        };
        let out = dir.join("backup.sqlite");

        let first = parse_ok_json(back_up(&out, false));
        assert_eq!(first["changed"], true);
        assert_eq!(first["bytes"], std::fs::metadata(&out).unwrap().len());
        assert_eq!(parse_ok_json(back_up(&out, false))["changed"], false);
        let without = parse_ok_json(back_up(&out, true));
        assert_eq!(without["changed"], true);
        assert!(without["bytes"].as_u64() < first["bytes"].as_u64());
        {
            let copy = RusqliteBackend::open_library(&out.to_string_lossy()).unwrap();
            let rows = copy.query_rows("SELECT key FROM items", &[]).unwrap();
            assert_eq!(rows[0].get_str("key"), Some(key.as_str()));
        }

        std::fs::write(dir.join("other.sqlite"), "mine").unwrap();
        for refused in ["other.sqlite", "library/backup.sqlite", "library/library.sqlite", "backup.db"] {
            assert_eq!(back_up(&dir.join(refused), true).is_error, Some(true), "{refused}");
        }
        assert_eq!(std::fs::read(dir.join("other.sqlite")).unwrap(), b"mine");
        assert_eq!(back_up(std::path::Path::new("backup.sqlite"), true).is_error, Some(true), "relative over HTTP");
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_library_is_backed_up_as_text_files_and_joined_again() {
        let dir = temp_dir("backup-text");
        std::fs::create_dir_all(dir.join("library")).unwrap();
        let library = dir.join("library/library.sqlite").to_string_lossy().into_owned();
        let db = RusqliteBackend::open_library(&library).unwrap();
        let key = seed_item(&db, "Cold atoms", "Lovelace", "2026", None, None);
        let forbidden = || vec![dir.join("library").to_string_lossy().into_owned()];
        let opts = McpOptions { forbidden_output_dirs: Some(&forbidden), ..Default::default() };
        let run = |tool: &str, args: Value| call(&db, tool, &args, &opts).unwrap();
        let at = |name: &str| dir.join(name).to_string_lossy().into_owned();

        // Who leaves out the cache data has to say so.
        for args in [json!({ "asTextFiles": true }), json!({ "asTextFiles": true, "excludeCacheData": false })] {
            let mut args = args;
            args["outputPath"] = at("text").into();
            let refused = run("backup_library", args);
            assert_eq!(refused.is_error, Some(true));
            assert!(format!("{refused:?}").contains("add --exclude-cache-data"), "{refused:?}");
            assert!(!dir.join("text").exists());
        }
        let back_up = || run("backup_library", json!({ "outputPath": at("text"), "asTextFiles": true, "excludeCacheData": true }));
        let first = parse_ok_json(back_up());
        assert_eq!((&first["changed"], &first["changedFiles"]), (&json!(true), &first["files"]));
        let again = parse_ok_json(back_up());
        assert_eq!((&again["changed"], &again["changedFiles"], &again["files"]), (&json!(false), &json!(0), &first["files"]));

        let join = |folder: &str, out: &str| run("join_backup_files", json!({ "backupFolder": folder, "outputPath": out }));
        let joined = parse_ok_json(join(&at("text"), &at("joined.sqlite")));
        assert_eq!(joined["bytes"], std::fs::metadata(at("joined.sqlite")).unwrap().len());
        {
            let copy = RusqliteBackend::open_library(&at("joined.sqlite")).unwrap();
            assert_eq!(copy.query_rows("SELECT key FROM items", &[]).unwrap()[0].get_str("key"), Some(key.as_str()));
        }
        for (folder, out) in [
            (at("library"), at("new.sqlite")),
            ("text".to_owned(), at("new.sqlite")),
            (at("text"), at("new.txt")),
            (at("text"), at("library/new.sqlite")),
        ] {
            assert_eq!(join(&folder, &out).is_error, Some(true), "{folder} {out}");
        }
        for folder in ["library/text", "library"] {
            let refused = run("backup_library", json!({ "outputPath": at(folder), "asTextFiles": true, "excludeCacheData": true }));
            assert_eq!(refused.is_error, Some(true), "{folder}");
        }
        assert!(!dir.join("new.sqlite").exists() && !dir.join("library/text").exists());
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn export_matches_shared_app_export_for_all_formats() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let k1 = seed_item(
            &db,
            "Machine Perfusion Study",
            "Patel",
            "2024",
            Some("10.1000/perf.1"),
            None,
        );
        seed_note(&db, &k1, "<p>Key clinical note.</p>");

        for spec in EXPORT_FORMATS {
            let res = call(
                &db,
                "export_items",
                &json!({
                    "format": spec.arg_name,
                    "itemKeys": [&k1],
                    "includeNotes": true
                }),
                &McpOptions::default(),
            )
            .unwrap();
            let body = parse_ok_json(res);
            assert_eq!(body["format"], spec.arg_name);
            assert_eq!(body["truncated"], false);
            assert_eq!(body["returned"], 1);
            assert_eq!(body["total"], 1);

            let scope = ExportScope::Selected(vec![k1.clone()]);
            let gathered = gather_full_export(&db, None, spec.core_name, &scope, true).unwrap();
            let expected = format_gathered_export(
                &db,
                spec.core_name,
                &gathered,
                &ExportFormatOptions {
                    include_notes: true,
                    include_files: false,
                    ascii: None,
                },
            )
            .unwrap();
            assert_eq!(
                body["text"].as_str().unwrap(),
                expected,
                "mismatch for format {}",
                spec.arg_name
            );
        }
    }

    #[test]
    fn export_scopes_and_subcollections() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let parent = create_collection(
            &db,
            "Parent",
            None,
            None,
            CreateCollectionOptions::default(),
        )
        .unwrap();
        let child = create_collection(
            &db,
            "Child",
            Some(&parent.key),
            None,
            CreateCollectionOptions::default(),
        )
        .unwrap();
        let k_top = seed_item(&db, "Top Paper", "Alpha", "2023", None, None);
        let k_sub = seed_item(&db, "Sub Paper", "Beta", "2024", None, None);
        zn_db::db::collections::add_items_to_collection(&db, &parent.key, &[k_top.clone()])
            .unwrap();
        zn_db::db::collections::add_items_to_collection(&db, &child.key, &[k_sub.clone()]).unwrap();

        let direct = parse_ok_json(
            call(
                &db,
                "export_items",
                &json!({
                    "format": "ris",
                    "collectionKey": parent.key,
                    "includeSubcollections": false
                }),
                &McpOptions::default(),
            )
            .unwrap(),
        );
        assert_eq!(direct["total"], 1);
        assert!(direct["text"].as_str().unwrap().contains("Top Paper"));
        assert!(!direct["text"].as_str().unwrap().contains("Sub Paper"));

        let subtree = parse_ok_json(
            call(
                &db,
                "export_items",
                &json!({
                    "format": "ris",
                    "collectionKey": parent.key,
                    "includeSubcollections": true
                }),
                &McpOptions::default(),
            )
            .unwrap(),
        );
        assert_eq!(subtree["total"], 2);
        assert!(subtree["text"].as_str().unwrap().contains("Top Paper"));
        assert!(subtree["text"].as_str().unwrap().contains("Sub Paper"));

        let whole = parse_ok_json(
            call(
                &db,
                "export_items",
                &json!({
                    "format": "ris",
                    "wholeLibrary": true
                }),
                &McpOptions::default(),
            )
            .unwrap(),
        );
        assert_eq!(whole["total"], 2);

        // Zero or multiple scopes refused.
        assert_eq!(
            call(
                &db,
                "export_items",
                &json!({"format": "ris"}),
                &McpOptions::default()
            )
            .unwrap()
            .is_error,
            Some(true)
        );
        assert_eq!(
            call(
                &db,
                "export_items",
                &json!({"format": "ris", "wholeLibrary": false}),
                &McpOptions::default(),
            )
            .unwrap()
            .is_error,
            Some(true)
        );
        assert_eq!(
            call(
                &db,
                "export_items",
                &json!({"format": "ris", "itemKeys": [&k_top], "wholeLibrary": true}),
                &McpOptions::default(),
            )
            .unwrap()
            .is_error,
            Some(true)
        );
        // Wrong library refused.
        db.execute(
            "INSERT INTO libraries(id, type, group_id, name, editable, files_editable) VALUES(2, 'group', 999, 'Group', 0, 0)",
            &[],
        )
        .unwrap();
        assert_eq!(
            call(
                &db,
                "export_items",
                &json!({"format": "ris", "itemKeys": [&k_top], "library": 2}),
                &McpOptions::default(),
            )
            .unwrap()
            .is_error,
            Some(true)
        );
    }

    #[test]
    fn export_truncates_between_entries_with_non_ascii() {
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let pad = "日本語テスト📚".repeat(3000);
        for i in 0..8 {
            let k = seed_item(
                &db,
                &format!("Study {i} 論文"),
                "Author",
                "2025",
                None,
                None,
            );
            seed_note(&db, &k, &format!("<p>{pad}</p>"));
        }

        let res = parse_ok_json(
            call(
                &db,
                "export_items",
                &json!({
                    "format": "csljson",
                    "wholeLibrary": true,
                    "includeNotes": true
                }),
                &McpOptions::default(),
            )
            .unwrap(),
        );
        // Also test BibTeX where notes inflate each entry past 100k collectively.
        assert_eq!(res["total"], 8);
        let bib = parse_ok_json(
            call(
                &db,
                "export_items",
                &json!({
                    "format": "bibtex",
                    "wholeLibrary": true,
                    "includeNotes": true
                }),
                &McpOptions::default(),
            )
            .unwrap(),
        );
        assert_eq!(bib["truncated"], true);
        let text = bib["text"].as_str().unwrap();
        let returned = bib["returned"].as_u64().unwrap() as usize;
        assert!(returned > 0 && returned < 8);
        assert!(text.chars().count() <= MAX_EXPORT_CHARS);
        assert_eq!(text.matches("@article{").count(), returned);
        assert!(text.trim_end().ends_with('}'));

        let ris = parse_ok_json(
            call(
                &db,
                "export_items",
                &json!({
                    "format": "ris",
                    "wholeLibrary": true,
                    "includeNotes": true
                }),
                &McpOptions::default(),
            )
            .unwrap(),
        );
        assert_eq!(ris["truncated"], true);
        let ris_text = ris["text"].as_str().unwrap();
        let ris_ret = ris["returned"].as_u64().unwrap() as usize;
        assert!(ris_ret > 0 && ris_ret < 8);
        assert!(ris_text.chars().count() <= MAX_EXPORT_CHARS);
        assert_eq!(ris_text.matches("ER  -").count(), ris_ret);
    }

    #[test]
    fn export_output_path_rules_and_no_overwrite() {
        let dir = temp_dir("export-paths");
        let existing = dir.join("existing.bib");
        let sentinel = b"DO NOT OVERWRITE";
        std::fs::write(&existing, sentinel).unwrap();

        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let k1 = seed_item(&db, "Export Path Test", "Ada", "2026", None, None);

        let http_opts = McpOptions {
            allow_relative_output_paths: false,
            ..Default::default()
        };
        let stdio_opts = McpOptions {
            allow_relative_output_paths: true,
            ..Default::default()
        };

        // Existing file unchanged.
        let err = call(
            &db,
            "export_items",
            &json!({
                "format": "bibtex",
                "itemKeys": [&k1],
                "outputPath": existing.to_string_lossy()
            }),
            &http_opts,
        )
        .unwrap();
        assert_eq!(err.is_error, Some(true));
        assert_eq!(std::fs::read(&existing).unwrap(), sentinel);

        // Wrong extension refused.
        let bad_ext = dir.join("wrong.ris");
        assert_eq!(
            call(
                &db,
                "export_items",
                &json!({
                    "format": "bibtex",
                    "itemKeys": [&k1],
                    "outputPath": bad_ext.to_string_lossy()
                }),
                &http_opts,
            )
            .unwrap()
            .is_error,
            Some(true)
        );
        assert!(!bad_ext.exists());

        // Relative path refused over HTTP.
        assert_eq!(
            call(
                &db,
                "export_items",
                &json!({
                    "format": "bibtex",
                    "itemKeys": [&k1],
                    "outputPath": "rel-export.bib"
                }),
                &http_opts,
            )
            .unwrap()
            .is_error,
            Some(true)
        );

        // Traversal, network, and ADS stream refused.
        for bad in [
            dir.join("sub")
                .join("..")
                .join("esc.bib")
                .to_string_lossy()
                .into_owned(),
            r"\\server\share\out.bib".to_owned(),
            format!("{}:stream.bib", dir.join("a.bib").to_string_lossy()),
        ] {
            assert_eq!(
                call(
                    &db,
                    "export_items",
                    &json!({
                        "format": "bibtex",
                        "itemKeys": [&k1],
                        "outputPath": bad
                    }),
                    &stdio_opts,
                )
                .unwrap()
                .is_error,
                Some(true),
                "expected refusal for {bad}"
            );
        }

        // Valid new file succeeds.
        let target = dir.join("refs.bib");
        let ok = parse_ok_json(
            call(
                &db,
                "export_items",
                &json!({
                    "format": "bibtex",
                    "itemKeys": [&k1],
                    "outputPath": target.to_string_lossy()
                }),
                &http_opts,
            )
            .unwrap(),
        );
        assert_eq!(ok["count"], 1);
        assert!(
            std::fs::read_to_string(&target)
                .unwrap()
                .contains("Export Path Test")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn import_dry_run_leaves_database_byte_for_byte_unchanged() {
        let dir = temp_dir("import-dry-run");
        let db_path = dir.join("library.sqlite");
        let db_str = db_path.to_string_lossy().into_owned();
        let db = RusqliteBackend::open_library(&db_str).unwrap();
        seed_item(
            &db,
            "Existing Paper",
            "Smith",
            "2020",
            Some("10.1000/dup"),
            None,
        );
        drop(db);

        let before_bytes = std::fs::read(&db_path).unwrap();
        let db = RusqliteBackend::open_library(&db_str).unwrap();
        let before_changes: i64 = db
            .query_rows("SELECT count(*) AS n FROM change_log", &[])
            .unwrap()[0]
            .get_i64("n")
            .unwrap();
        let before_items: i64 = db
            .query_rows("SELECT count(*) AS n FROM items", &[])
            .unwrap()[0]
            .get_i64("n")
            .unwrap();

        let bib = "@article{dup, title={Existing Paper}, author={Smith}, year={2020}, doi={10.1000/dup}}\n\
                   @article{new1, title={Brand New Study}, author={Jones}, year={2025}, doi={10.1000/new1}}\n";
        let preview = parse_ok_json(
            call(
                &db,
                "import_items",
                &json!({
                    "content": bib,
                    "dryRun": true
                }),
                &McpOptions::default(),
            )
            .unwrap(),
        );
        assert_eq!(preview["dryRun"], true);
        assert_eq!(preview["total"], 2);
        assert_eq!(preview["wouldCreate"], 1);
        assert_eq!(preview["wouldSkipDuplicates"], 1);
        assert_eq!(preview["duplicates"].as_array().unwrap().len(), 1);
        assert_eq!(preview["titles"].as_array().unwrap().len(), 2);

        let after_changes: i64 = db
            .query_rows("SELECT count(*) AS n FROM change_log", &[])
            .unwrap()[0]
            .get_i64("n")
            .unwrap();
        let after_items: i64 = db
            .query_rows("SELECT count(*) AS n FROM items", &[])
            .unwrap()[0]
            .get_i64("n")
            .unwrap();
        assert_eq!(before_changes, after_changes);
        assert_eq!(before_items, after_items);
        drop(db);

        let after_bytes = std::fs::read(&db_path).unwrap();
        assert_eq!(before_bytes, after_bytes);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn import_refuses_read_only_group_and_bad_inputs_without_writing() {
        let dir = temp_dir("import-refusals");
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        db.execute(
            "INSERT INTO libraries(id, type, group_id, name, editable, files_editable) VALUES(2, 'group', 999, 'Read Only', 0, 0)",
            &[],
        )
        .unwrap();
        let ro_col = create_collection(
            &db,
            "RO Col",
            None,
            Some(2),
            CreateCollectionOptions::default(),
        );
        assert!(ro_col.is_err());

        let bib = "@article{a, title={Refused}, author={Ada}, year={2024}}\n";
        // Read-only group refused.
        assert_eq!(
            call(
                &db,
                "import_items",
                &json!({"content": bib, "library": 2}),
                &McpOptions::default(),
            )
            .unwrap()
            .is_error,
            Some(true)
        );
        // Neither content nor filePath, or both.
        assert_eq!(
            call(&db, "import_items", &json!({}), &McpOptions::default())
                .unwrap()
                .is_error,
            Some(true)
        );
        let valid_file = dir.join("refs.bib");
        std::fs::write(&valid_file, bib).unwrap();
        assert_eq!(
            call(
                &db,
                "import_items",
                &json!({"content": bib, "filePath": valid_file.to_string_lossy()}),
                &McpOptions::default(),
            )
            .unwrap()
            .is_error,
            Some(true)
        );
        // Both collectionKey and newCollectionName.
        assert_eq!(
            call(
                &db,
                "import_items",
                &json!({"content": bib, "collectionKey": "ABCD1234", "newCollectionName": "X"}),
                &McpOptions::default(),
            )
            .unwrap()
            .is_error,
            Some(true)
        );
        // Bad extension, network path, ADS stream, directory.
        let bad_ext = dir.join("script.exe");
        std::fs::write(&bad_ext, bib).unwrap();
        for bad in [
            bad_ext.to_string_lossy().into_owned(),
            dir.to_string_lossy().into_owned(),
            r"\\server\share\refs.bib".to_owned(),
            format!("{}:hidden.bib", valid_file.to_string_lossy()),
        ] {
            assert_eq!(
                call(
                    &db,
                    "import_items",
                    &json!({"filePath": bad}),
                    &McpOptions {
                        allow_relative_output_paths: true,
                        ..Default::default()
                    },
                )
                .unwrap()
                .is_error,
                Some(true),
                "expected refusal for {bad}"
            );
        }
        // Relative filePath refused over HTTP.
        assert_eq!(
            call(
                &db,
                "import_items",
                &json!({"filePath": "refs.bib"}),
                &McpOptions {
                    allow_relative_output_paths: false,
                    ..Default::default()
                },
            )
            .unwrap()
            .is_error,
            Some(true)
        );

        let count: i64 = db
            .query_rows("SELECT count(*) AS n FROM items", &[])
            .unwrap()[0]
            .get_i64("n")
            .unwrap();
        assert_eq!(count, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn import_never_copies_or_links_outside_files() {
        let dir = temp_dir("import-attach-sandbox");
        let import_dir = dir.join("import");
        let secret_dir = dir.join("secret");
        std::fs::create_dir_all(&import_dir).unwrap();
        std::fs::create_dir_all(&secret_dir).unwrap();
        let secret_file = secret_dir.join("outside.pdf");
        std::fs::write(&secret_file, b"%PDF-1.4\nsecret\n").unwrap();
        let inside_file = import_dir.join("inside.pdf");
        std::fs::write(&inside_file, b"%PDF-1.4\ninside\n").unwrap();

        let bib_outside = format!(
            "@article{{a, title={{Outside Test}}, author={{Ada}}, year={{2024}}, file={{{}}}}}\n",
            secret_file.to_string_lossy().replace('\\', "/")
        );
        let bib_path = import_dir.join("outside.bib");
        std::fs::write(&bib_path, &bib_outside).unwrap();

        let db = RusqliteBackend::open_library(":memory:").unwrap();

        // 1. Inline content naming an outside file: skipped.
        let r1 = parse_ok_json(
            call(
                &db,
                "import_items",
                &json!({"content": bib_outside, "duplicatePolicy": "import"}),
                &McpOptions {
                    allow_relative_output_paths: true,
                    ..Default::default()
                },
            )
            .unwrap(),
        );
        assert_eq!(r1["created"], 1);
        assert_eq!(r1["attachments"], 0);
        assert!(!r1["skippedAttachments"].as_array().unwrap().is_empty());

        // 2. HTTP filePath naming an inside file: skipped (no attachments copied over HTTP).
        let bib_inside =
            "@article{b, title={Inside Test}, author={Ada}, year={2024}, file={inside.pdf}}\n";
        let bib_inside_path = import_dir.join("inside.bib");
        std::fs::write(&bib_inside_path, bib_inside).unwrap();
        let r2 = parse_ok_json(
            call(
                &db,
                "import_items",
                &json!({"filePath": bib_inside_path.to_string_lossy(), "duplicatePolicy": "import"}),
                &McpOptions {
                    allow_relative_output_paths: false,
                    ..Default::default()
                },
            )
            .unwrap(),
        );
        assert_eq!(r2["created"], 1);
        assert_eq!(r2["attachments"], 0);
        assert!(!r2["skippedAttachments"].as_array().unwrap().is_empty());

        // 3. stdio filePath naming an outside file: skipped.
        let r3 = parse_ok_json(
            call(
                &db,
                "import_items",
                &json!({"filePath": bib_path.to_string_lossy(), "duplicatePolicy": "import"}),
                &McpOptions {
                    allow_relative_output_paths: true,
                    ..Default::default()
                },
            )
            .unwrap(),
        );
        assert_eq!(r3["created"], 1);
        assert_eq!(r3["attachments"], 0);
        assert!(!r3["skippedAttachments"].as_array().unwrap().is_empty());

        // 4. Verify zero attachment rows were created from any of those three calls.
        let att_count: i64 = db
            .query_rows("SELECT count(*) AS n FROM attachments", &[])
            .unwrap()[0]
            .get_i64("n")
            .unwrap();
        assert_eq!(att_count, 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn round_trip_export_then_import() {
        let src = RusqliteBackend::open_library(":memory:").unwrap();
        let k = seed_item(
            &src,
            "Round Trip Paper",
            "Hopper",
            "2023",
            Some("10.1000/rt.1"),
            None,
        );

        for fmt in ["bibtex", "ris", "csljson", "rdf", "mods"] {
            let exported = parse_ok_json(
                call(
                    &src,
                    "export_items",
                    &json!({"format": fmt, "itemKeys": [&k]}),
                    &McpOptions::default(),
                )
                .unwrap(),
            );
            let text = exported["text"].as_str().unwrap();

            let dst = RusqliteBackend::open_library(":memory:").unwrap();
            let imported = parse_ok_json(
                call(
                    &dst,
                    "import_items",
                    &json!({"content": text, "newCollectionName": format!("RT-{fmt}")}),
                    &McpOptions::default(),
                )
                .unwrap(),
            );
            assert_eq!(imported["created"], 1, "round trip failed for {fmt}");
            assert_eq!(imported["collections"], 1, "collection missing for {fmt}");
        }
    }
}
