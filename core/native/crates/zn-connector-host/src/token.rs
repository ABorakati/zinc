//! Reader for Zinc's per-user local HTTP API access token (`<settings_dir>/api-token`).
//!
//! `zinc-host` runs as the current OS user when spawned by the browser's native messaging host
//! manifest (restricted to Zinc's extension IDs), so it can read the owner-only token file to
//! authenticate `POST /api/ui/reveal` and hand the token to the Zinc browser extension on
//! `method: "apiToken"`.

use std::path::{Path, PathBuf};

use zn_core::util::library_location::settings_dir;
use zn_core::util::platform_dirs::DirInput;

pub const API_TOKEN_FILE: &str = "api-token";
pub const API_TOKEN_ENV: &str = "ZN_API_TOKEN";
pub const API_TOKEN_FILE_ENV: &str = "ZN_API_TOKEN_FILE";

const MIN_TOKEN_LEN: usize = 32;
const MAX_TOKEN_LEN: usize = 256;

/// Returns `true` when `raw` is a syntactically valid access token.
pub fn is_valid_token(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.len() >= MIN_TOKEN_LEN
        && trimmed.len() <= MAX_TOKEN_LEN
        && trimmed.bytes().all(|b| b.is_ascii_graphic())
}

/// Resolves the path to `<settings_dir>/api-token` (or `ZN_API_TOKEN_FILE`).
pub fn api_token_path() -> PathBuf {
    if let Ok(explicit) = std::env::var(API_TOKEN_FILE_ENV) {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    PathBuf::from(settings_dir(&DirInput::default())).join(API_TOKEN_FILE)
}

/// Reads and validates the access token stored at `path`.
pub fn load_api_token_from_file(path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    let trimmed = raw.trim();
    is_valid_token(trimmed).then(|| trimmed.to_owned())
}

/// Loads the current user's Zinc local API access token from `ZN_API_TOKEN` or the token file.
pub fn load_api_token() -> Option<String> {
    if let Ok(env_val) = std::env::var(API_TOKEN_ENV) {
        let trimmed = env_val.trim();
        if is_valid_token(trimmed) {
            return Some(trimmed.to_owned());
        }
    }
    load_api_token_from_file(&api_token_path())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_valid_token_from_file_and_rejects_short_or_control_values() {
        let dir = std::env::temp_dir().join(format!(
            "zn-host-token-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("api-token");

        assert_eq!(load_api_token_from_file(&file), None);

        let valid = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        std::fs::write(&file, format!("  {valid}\n")).unwrap();
        assert_eq!(load_api_token_from_file(&file).as_deref(), Some(valid));

        std::fs::write(&file, "short").unwrap();
        assert_eq!(load_api_token_from_file(&file), None);

        std::fs::write(&file, format!("{valid}\r\nX-Injected: 1")).unwrap();
        assert_eq!(load_api_token_from_file(&file), None);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
