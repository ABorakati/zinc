//! Whether other AI apps (Claude Code, Cursor and the like) may use the library: the "Other AI apps"
//! switch in Settings > AI, kept in `<settings_dir>/ai.json`.
//!
//! Every place that serves these apps (the window, the background service and each
//! `zinc-gpui --mcp-stdio`) reads the file when an app asks for something, so a change counts at
//! once in all of them and needs no message between the programs.
//!
//! The switch is newer than the connections it controls. No file, or no `otherApps` in it, therefore
//! means "allowed": somebody who connected an app before must not lose it. Only a first start on a
//! computer without any trace of Zinc writes "off" ([`first_start`]).

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use zn_base::util::library_location::settings_dir;
use zn_base::util::platform_dirs::DirInput;

use crate::zotero_compat::write_file_atomic;

/// Filename inside Zinc's settings directory.
pub const AI_SETTINGS_FILE: &str = "ai.json";

/// What another AI app is told while the switch is off.
pub const OTHER_APPS_OFF: &str = "Zinc does not let other AI apps use the library now. \
     To allow it, turn on Settings > AI > Other AI apps in Zinc.";

/// Files that Zinc, or an earlier version of it, leaves in its settings folder.
const TRACES: &[&str] = &[
    "prefs.json",
    "prefs.json.bad",
    "read-state.json",
    "ui-state.json",
    "library.json",
    "cite-settings.json",
    "zotero-compat.json",
    crate::local_auth::API_TOKEN_FILE,
];

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct AiSettings {
    #[serde(skip_serializing_if = "Option::is_none")]
    other_apps: Option<bool>,
    /// `other_apps` is what a first start chose, not the person.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    first_start: bool,
    /// Settings of a later version, kept when this one saves.
    #[serde(flatten)]
    rest: Map<String, Value>,
}

/// Path to `ai.json` in Zinc's settings folder.
pub fn settings_file_path() -> PathBuf {
    PathBuf::from(settings_dir(&DirInput::default())).join(AI_SETTINGS_FILE)
}

/// `None` for a file that is there but cannot be read.
fn load(file: &Path) -> Option<AiSettings> {
    match std::fs::read(file) {
        Ok(bytes) => serde_json::from_slice(&bytes).ok(),
        Err(err) if err.kind() == ErrorKind::NotFound => Some(AiSettings::default()),
        Err(_) => None,
    }
}

fn save(file: &Path, settings: &AiSettings) -> anyhow::Result<()> {
    write_file_atomic(file, &serde_json::to_vec_pretty(settings)?)
}

/// May other AI apps use the library, according to `file`? A file that cannot be read may hold a
/// "no", so it counts as one.
pub fn allowed_in(file: &Path) -> bool {
    load(file).is_some_and(|settings| settings.other_apps.unwrap_or(true))
}

/// May other AI apps use the library now?
pub fn allowed() -> bool {
    allowed_in(&settings_file_path())
}

/// The person used the switch.
pub fn set_allowed_in(file: &Path, allowed: bool) -> anyhow::Result<()> {
    let mut settings = load(file).unwrap_or_default();
    settings.other_apps = Some(allowed);
    settings.first_start = false;
    save(file, &settings)
}

/// The person used the switch.
pub fn set_allowed(allowed: bool) -> anyhow::Result<()> {
    set_allowed_in(&settings_file_path(), allowed)
}

/// Is there anything of Zinc in one of these settings folders? A folder that cannot be looked into
/// counts as used: in doubt nobody loses a connection.
pub fn has_traces(settings_dirs: &[PathBuf]) -> bool {
    settings_dirs.iter().any(|dir| {
        TRACES.iter().any(|name| match dir.join(name).symlink_metadata() {
            Ok(_) => true,
            Err(err) => !matches!(err.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory),
        })
    })
}

/// Zinc's window starts: turns the switch off when Zinc was never used on this computer. Does
/// nothing once there is a decision, so `used_before` is asked only until then.
pub fn first_start(file: &Path, used_before: impl FnOnce() -> bool) -> anyhow::Result<()> {
    let Some(mut settings) = load(file) else {
        return Ok(());
    };
    if settings.other_apps.is_some() || used_before() {
        return Ok(());
    }
    settings.other_apps = Some(false);
    settings.first_start = true;
    save(file, &settings)
}

/// The first-run page has its library. `existing`: the person opened a library they already had, so
/// they used Zinc before and only the traces of it were gone; what the first start chose is undone.
/// A choice the person made with the switch stays.
pub fn first_library(file: &Path, existing: bool) -> anyhow::Result<()> {
    let Some(mut settings) = load(file).filter(|settings| settings.first_start) else {
        return Ok(());
    };
    settings.first_start = false;
    if existing {
        settings.other_apps = None;
    }
    save(file, &settings)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("zn_ai_apps_{label}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_first_start_turns_other_ai_apps_off_only_without_any_trace_of_zinc() {
        let dir = temp_dir("first_start");
        let file = dir.join(AI_SETTINGS_FILE);
        assert!(!has_traces(std::slice::from_ref(&dir)));
        assert!(!has_traces(&[dir.join("missing")]));
        for trace in TRACES {
            std::fs::write(dir.join(trace), "{}").unwrap();
            assert!(has_traces(std::slice::from_ref(&dir)), "{trace}");
            std::fs::remove_file(dir.join(trace)).unwrap();
        }

        first_start(&file, || true).unwrap();
        assert!(allowed_in(&file) && !file.exists(), "nothing changes for somebody who used Zinc");
        first_start(&file, || false).unwrap();
        assert!(!allowed_in(&file), "a new user starts with it off");
        first_start(&file, || panic!("already decided")).unwrap();
        assert!(!allowed_in(&file));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn opening_an_existing_library_on_the_first_run_page_allows_them_again() {
        let dir = temp_dir("first_library");
        let file = dir.join(AI_SETTINGS_FILE);

        first_start(&file, || false).unwrap();
        first_library(&file, true).unwrap();
        assert!(allowed_in(&file));

        std::fs::remove_file(&file).unwrap();
        first_start(&file, || false).unwrap();
        first_library(&file, false).unwrap();
        first_library(&file, true).unwrap();
        assert!(!allowed_in(&file), "a new user who later opens their library again");

        std::fs::remove_file(&file).unwrap();
        first_start(&file, || false).unwrap();
        set_allowed_in(&file, false).unwrap();
        first_library(&file, true).unwrap();
        assert!(!allowed_in(&file), "the person's own choice stays");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_choice_is_kept_and_a_damaged_file_does_not_allow_anything() {
        let dir = temp_dir("choice");
        let file = dir.join(AI_SETTINGS_FILE);
        std::fs::write(&file, r#"{"later": [1]}"#).unwrap();
        assert!(allowed_in(&file));
        set_allowed_in(&file, false).unwrap();
        assert!(!allowed_in(&file));
        set_allowed_in(&file, true).unwrap();
        assert!(allowed_in(&file));
        let saved: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(saved, serde_json::json!({"later": [1], "otherApps": true}));

        std::fs::write(&file, r#"{"otherApps": fal"#).unwrap();
        assert!(!allowed_in(&file));
        first_start(&file, || true).unwrap();
        assert!(!allowed_in(&file));
        set_allowed_in(&file, true).unwrap();
        assert!(allowed_in(&file), "the switch repairs it");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
