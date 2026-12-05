//! Attachment paths named by an import file.
//!
//! The paths come from the file being imported, which may be from anyone, so only files inside the
//! folder the import file came from are ever read.

use zn_base::util::os_open::is_absolute;
use zn_db::files::storage::{normalize_slash_resolved, path_extname, relative_under};

fn percent_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = s.get(i + 1..i + 3)?;
            if !hex.bytes().all(|c| c.is_ascii_hexdigit()) {
                return None;
            }
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    let decoded = String::from_utf8(out).ok()?;
    if decoded.contains('\0') {
        None
    } else {
        Some(decoded)
    }
}

/// Path of a `file:` URL (`file:///C:/dir/a.pdf` -> `C:/dir/a.pdf`). A URL with a host
/// (`file://server/share/a.pdf`) gives a `//server/share/a.pdf` network path, which
/// [`attachment_refusal`] refuses.
fn file_url_to_path(url: &str) -> Option<String> {
    let rest = url.get(5..)?;
    let rest = rest.split(['?', '#']).next().unwrap_or("");
    let (host, path) = match rest.strip_prefix("//") {
        Some(after) => match after.find('/') {
            Some(i) => (&after[..i], &after[i..]),
            None => (after, ""),
        },
        None => ("", rest),
    };
    let mut path = percent_decode(path)?;
    if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
        return Some(format!("//{host}{path}"));
    }
    let b = path.as_bytes();
    if b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':' {
        path.remove(0);
    }
    if path.is_empty() {
        None
    } else {
        Some(path)
    }
}

/// A path for an attachment the import mentions: absolute, relative to the import folder, or a
/// `file:` URL.
pub fn attachment_path(raw: Option<&str>, base_path: Option<&str>) -> Option<String> {
    let p = raw.map(str::trim).unwrap_or("");
    if p.is_empty() {
        return None;
    }
    if p.get(..5).is_some_and(|s| s.eq_ignore_ascii_case("file:")) {
        return file_url_to_path(p);
    }
    if is_absolute("win32", p) || is_absolute("linux", p) {
        return Some(p.to_owned());
    }
    let base = base_path.map(str::trim).filter(|b| !b.is_empty())?;
    // a leading "./" or ".\" or "/" is dropped, as the old importer did
    let b = p.as_bytes();
    let skip_dot = usize::from(b[0] == b'.');
    let rel = if matches!(b.get(skip_dot), Some(b'/') | Some(b'\\')) {
        &p[skip_dot + 1..]
    } else {
        p
    };
    let joined = format!("{}/{}", base.trim_end_matches(['/', '\\']), rel);
    Some(normalize_slash_resolved(&joined, None))
}

/// Attachment paths come from the file being imported, which may be from anyone
/// (`file = {C:/Users/me/.ssh/id_rsa}`). Only files inside the folder the import file came from
/// (`base_path`) are copied. Absolute paths elsewhere, network and device paths, and links that
/// resolve outside the folder are refused. Returns the reason, or `None` when the file is
/// acceptable.
pub fn attachment_refusal(file: &str, base_path: Option<&str>) -> Option<String> {
    let mut chars = file.chars();
    if matches!(chars.next(), Some('/' | '\\')) && matches!(chars.next(), Some('/' | '\\')) {
        return Some("network and device paths are not imported".to_owned());
    }
    let Some(base) = base_path.map(str::trim).filter(|b| !b.is_empty()) else {
        return Some(
            "give the import folder so attachments next to the file can be found".to_owned(),
        );
    };
    if relative_under(file, base).is_none() {
        return Some("it is outside the folder the import file came from".to_owned());
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if std::path::Path::new(file).exists() {
            match (std::fs::canonicalize(file), std::fs::canonicalize(base)) {
                (Ok(real_file), Ok(real_base)) => {
                    let real_file = real_file.to_string_lossy();
                    let real_base = real_base.to_string_lossy();
                    if relative_under(&real_file, &real_base).is_none() {
                        return Some("it links to a file outside the import folder".to_owned());
                    }
                }
                _ => return Some("it could not be checked".to_owned()),
            }
        }
    }
    None
}

/// `scheme:` with a scheme of two or more characters (so `C:\dir\a.pdf` is a path, not a link),
/// other than `file:`.
pub(super) fn is_link_url(url: &str) -> bool {
    let Some((scheme, _)) = url.split_once(':') else {
        return false;
    };
    scheme.len() >= 2
        && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        && !scheme.eq_ignore_ascii_case("file")
}

/// The stored file name for an imported attachment: its title, keeping the file's extension.
pub(super) fn stored_name(title: Option<&str>, file: &str) -> Option<String> {
    let title = title.map(str::trim).filter(|t| !t.is_empty())?;
    let ext = path_extname(file);
    if ext.is_empty() || title.to_lowercase().ends_with(&ext.to_lowercase()) {
        Some(title.to_owned())
    } else {
        Some(format!("{title}{ext}"))
    }
}
