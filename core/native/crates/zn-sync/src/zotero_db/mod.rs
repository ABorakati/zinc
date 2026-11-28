pub mod date;
pub mod load;
pub mod names;
pub mod reader;
pub mod writer;

/// True when `key` is a Zotero item key (`^[A-Z0-9]{8}$`), safe to join into
/// a `storage/<key>` path.
pub(crate) fn is_safe_item_key(key: &str) -> bool {
    key.len() == 8 && key.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

/// True when a relative path has no `..` segment (either separator style) and
/// is not absolute.
pub(crate) fn is_safe_relative_path(rel: &str) -> bool {
    !rel.starts_with('/')
        && !rel.starts_with('\\')
        && !rel.split(['/', '\\']).any(|seg| seg == "..")
}

#[cfg(test)]
mod path_safety_tests {
    use super::*;

    #[test]
    fn keys_and_paths() {
        assert!(is_safe_item_key("ABCD1234"));
        assert!(!is_safe_item_key("../../x"));
        assert!(!is_safe_item_key("abcd1234"));
        assert!(!is_safe_item_key(""));
        assert!(is_safe_relative_path("a/b.pdf"));
        assert!(!is_safe_relative_path("../b.pdf"));
        assert!(!is_safe_relative_path(r"a\..\b"));
        assert!(!is_safe_relative_path("/etc/passwd"));
    }
}
