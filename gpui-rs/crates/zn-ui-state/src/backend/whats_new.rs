//! Embedded changelog parser and post-update "What's New" trigger logic.
//!
//! `CHANGELOG.md` is embedded at compile time and parsed lazily on first access via
//! [`OnceLock`], adding zero startup work when the modal is neither triggered nor opened.

use std::cmp::Ordering;
use std::sync::OnceLock;

use gpui::Context;

use super::AppState;
use crate::types::ActiveDialog;

/// Repository changelog embedded at compile time and parsed lazily on first use.
const CHANGELOG_MD: &str = include_str!("../../../../../CHANGELOG.md");

/// Maximum number of recent releases surfaced in the What's New modal.
pub const MAX_RECENT_RELEASES: usize = 6;

/// A picture under a bullet: `![alt](address)` on an indented line of its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseNotePicture {
    pub alt: String,
    /// The last part of the address, which names a file of [`RELEASE_PICTURES`].
    pub file: String,
}

/// One user-facing bullet inside a release notes category.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseNoteItem {
    pub title: String,
    pub body: String,
    pub pictures: Vec<ReleaseNotePicture>,
}

/// A picture built into Zinc, so that What's New needs no network. Its size is in pixels, and it is
/// taken at 200%, so it shows at half that size.
pub struct ReleasePictureFile {
    pub name: &'static str,
    pub width: u16,
    pub height: u16,
    pub webp: &'static [u8],
}

macro_rules! release_picture {
    ($name:literal, $width:literal, $height:literal) => {
        ReleasePictureFile {
            name: $name,
            width: $width,
            height: $height,
            webp: include_bytes!(concat!("../../../../assets/whats-new/", $name)),
        }
    };
}

/// The pictures of the releases in What's New. Remove those of a release that is no longer shown, but
/// keep the files: the GitHub release page shows them from the repository.
pub const RELEASE_PICTURES: &[ReleasePictureFile] = &[
    release_picture!("0.10.3-sort-results.webp", 1080, 719),
    release_picture!("0.10.3-new-tab.webp", 1080, 763),
    release_picture!("0.10.2-copy-to.webp", 1020, 745),
    release_picture!("0.10.2-customise.webp", 898, 1146),
    release_picture!("0.10.1-chat-tabs.webp", 1080, 752),
    release_picture!("0.10.1-previous-chats.webp", 716, 788),
    release_picture!("0.10.0-ai-chat.webp", 1071, 1098),
    release_picture!("0.10.0-chat-menus.webp", 1071, 1193),
    release_picture!("0.10.0-languages.webp", 1080, 756),
    release_picture!("0.9.6-ai-chat.webp", 1068, 376),
    release_picture!("0.9.6-ai-chat-chart.webp", 1068, 612),
    release_picture!("0.9.6-ai-chat-approve.webp", 1080, 334),
    release_picture!("0.9.6-two-pages.webp", 728, 500),
];

/// A categorized group of changes inside a release (e.g. "Added", "Changed", "Fixed").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseNoteGroup {
    pub heading: String,
    pub items: Vec<ReleaseNoteItem>,
}

/// Parsed release notes for a single changelog heading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseNotesEntry {
    pub version: String,
    pub date: Option<String>,
    pub groups: Vec<ReleaseNoteGroup>,
}

fn strip_markdown_links(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(open) = rest.find('[') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        if let Some(close_bracket) = after_open.find("](") {
            let label = &after_open[..close_bracket];
            let after_mid = &after_open[close_bracket + 2..];
            if let Some(close_paren) = after_mid.find(')') {
                out.push_str(label);
                rest = &after_mid[close_paren + 1..];
                continue;
            }
        }
        out.push('[');
        rest = after_open;
    }
    out.push_str(rest);
    out
}

fn clean_inline_markdown(input: &str) -> String {
    strip_markdown_links(input)
        .replace("**", "")
        .replace('`', "")
        .trim()
        .to_owned()
}

fn parse_release_header(raw: &str) -> Option<(String, Option<String>)> {
    let rest = raw.trim();
    if rest.is_empty() {
        return None;
    }
    if let Some(after_open) = rest.strip_prefix('[')
        && let Some(close) = after_open.find(']')
    {
        let version = after_open[..close].trim();
        if version.is_empty() {
            return None;
        }
        let trailing = after_open[close + 1..].trim();
        let date_str = trailing.trim_start_matches(['-', '–', '—']).trim();
        let date = (!date_str.is_empty()).then(|| date_str.to_owned());
        return Some((version.to_owned(), date));
    }
    if let Some((ver, date_part)) = rest.split_once(" - ") {
        let v = ver.trim();
        let d = date_part.trim();
        return (!v.is_empty()).then(|| (v.to_owned(), (!d.is_empty()).then(|| d.to_owned())));
    }
    Some((rest.to_owned(), None))
}

fn parse_bullet_item(raw: &str) -> ReleaseNoteItem {
    let text = raw.trim();
    if let Some(after_open) = text.strip_prefix("**")
        && let Some(end) = after_open.find("**")
    {
        let raw_title = after_open[..end].trim();
        let title = clean_inline_markdown(raw_title.trim_end_matches([':', '—', '–', '-']).trim());
        let raw_body = after_open[end + 2..]
            .trim()
            .trim_start_matches([':', '—', '–', '-'])
            .trim();
        let body = clean_inline_markdown(raw_body);
        return ReleaseNoteItem {
            title,
            body,
            pictures: Vec::new(),
        };
    }
    ReleaseNoteItem {
        title: String::new(),
        body: clean_inline_markdown(text),
        pictures: Vec::new(),
    }
}

fn parse_picture(line: &str) -> Option<ReleaseNotePicture> {
    let (alt, address) = line.strip_prefix("![")?.strip_suffix(')')?.split_once("](")?;
    let file = address.rsplit('/').next()?;
    (!file.is_empty()).then(|| ReleaseNotePicture {
        alt: alt.trim().to_owned(),
        file: file.to_owned(),
    })
}

/// Parse Keep-a-Changelog markdown into up to `max_releases` non-empty release entries.
///
/// Empty sections (such as an empty `## [Unreleased]`) are automatically skipped.
pub fn parse_changelog_releases(md: &str, max_releases: usize) -> Vec<ReleaseNotesEntry> {
    if max_releases == 0 {
        return Vec::new();
    }

    let mut releases: Vec<ReleaseNotesEntry> = Vec::new();
    let mut current_release: Option<ReleaseNotesEntry> = None;
    let mut current_group: Option<ReleaseNoteGroup> = None;

    let flush_group = |release: &mut ReleaseNotesEntry, group: &mut Option<ReleaseNoteGroup>| {
        if let Some(g) = group.take()
            && !g.items.is_empty()
        {
            release.groups.push(g);
        }
    };

    let flush_release = |releases: &mut Vec<ReleaseNotesEntry>,
                         release: &mut Option<ReleaseNotesEntry>,
                         group: &mut Option<ReleaseNoteGroup>| {
        if let Some(mut r) = release.take() {
            flush_group(&mut r, group);
            if !r.groups.is_empty() {
                releases.push(r);
            }
        } else {
            *group = None;
        }
    };

    for line in md.lines() {
        let trimmed = line.trim();

        if line.starts_with("## ") && !line.starts_with("###") {
            flush_release(&mut releases, &mut current_release, &mut current_group);
            if releases.len() >= max_releases {
                break;
            }
            if let Some((version, date)) = parse_release_header(&line[3..]) {
                current_release = Some(ReleaseNotesEntry {
                    version,
                    date,
                    groups: Vec::new(),
                });
            }
            continue;
        }

        let Some(release) = current_release.as_mut() else {
            continue;
        };

        if line.starts_with("### ") && !line.starts_with("####") {
            flush_group(release, &mut current_group);
            let heading = line[4..].trim();
            if !heading.is_empty() {
                current_group = Some(ReleaseNoteGroup {
                    heading: heading.to_owned(),
                    items: Vec::new(),
                });
            }
            continue;
        }

        let is_indented = line.starts_with(' ') || line.starts_with('\t');
        if !is_indented
            && let Some(rest) = trimmed
                .strip_prefix("- ")
                .or_else(|| trimmed.strip_prefix("* "))
        {
            let group = current_group.get_or_insert_with(|| ReleaseNoteGroup {
                heading: zn_i18n::t(zn_i18n::MsgId::StateWhatsNewHighlights).to_string(),
                items: Vec::new(),
            });
            let item = parse_bullet_item(rest);
            if !item.title.is_empty() || !item.body.is_empty() {
                group.items.push(item);
            }
            continue;
        }

        if is_indented
            && let Some(picture) = parse_picture(trimmed)
            && let Some(item) = current_group.as_mut().and_then(|g| g.items.last_mut())
        {
            item.pictures.push(picture);
            continue;
        }

        if is_indented
            && let Some(rest) = trimmed
                .strip_prefix("- ")
                .or_else(|| trimmed.strip_prefix("* "))
            && let Some(group) = current_group.as_mut()
            && let Some(last_item) = group.items.last_mut()
        {
            let sub = clean_inline_markdown(rest.trim());
            if !sub.is_empty() {
                if !last_item.body.is_empty() {
                    last_item.body.push('\n');
                }
                last_item.body.push_str("• ");
                last_item.body.push_str(&sub);
            }
        }
    }

    if releases.len() < max_releases {
        flush_release(&mut releases, &mut current_release, &mut current_group);
    }
    releases.truncate(max_releases);
    releases
}

/// Lazily parse and cache the newest [`MAX_RECENT_RELEASES`] releases from the embedded `CHANGELOG.md`, and what is not
/// released yet.
pub fn recent_release_notes() -> &'static [ReleaseNotesEntry] {
    static NOTES: OnceLock<Vec<ReleaseNotesEntry>> = OnceLock::new();
    NOTES.get_or_init(|| recent_releases(CHANGELOG_MD))
}

/// `## [Unreleased]` does not count as a release. Otherwise its first entry would push out the oldest one, whose
/// pictures are built in.
fn recent_releases(md: &str) -> Vec<ReleaseNotesEntry> {
    let mut releases = parse_changelog_releases(md, MAX_RECENT_RELEASES + 1);
    let unreleased = releases.first().is_some_and(|entry| entry.version.eq_ignore_ascii_case("unreleased"));
    releases.truncate(MAX_RECENT_RELEASES + usize::from(unreleased));
    releases
}

/// Strip leading `v`/`V`, any `+<build>` stamp, and any ` (<date>)` display suffix from a release version.
pub fn normalize_release_version(raw: &str) -> String {
    let trimmed = raw.trim();
    let without_v = trimmed.strip_prefix(['v', 'V']).unwrap_or(trimmed);
    let without_build = without_v.split('+').next().unwrap_or(without_v);
    let without_suffix = without_build
        .split_whitespace()
        .next()
        .unwrap_or(without_build);
    without_suffix.trim().to_owned()
}

/// Normalized release version of the currently installed Zinc build, or `None` on development
/// builds (without `version.txt` / `ZN_BUILD_VERSION`) and WASM builds.
pub fn current_installed_release_version() -> Option<String> {
    #[cfg(target_arch = "wasm32")]
    {
        None
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        zn_updater::updater::installed_version().and_then(|raw| {
            let normalized = normalize_release_version(&zn_updater::updater::display_version(raw));
            (!normalized.is_empty()).then_some(normalized)
        })
    }
}

/// Choose which release entry to select by default in the "What's New" modal.
///
/// If `installed` matches a non-`Unreleased` entry in `releases` (after normalizing), returns
/// that entry's index so an active `## [Unreleased]` section does not hide the running release's
/// notes. Otherwise returns `0`.
pub fn default_selected_release_index(
    releases: &[ReleaseNotesEntry],
    installed: Option<&str>,
) -> usize {
    let Some(cur) = installed
        .map(normalize_release_version)
        .filter(|v| !v.is_empty())
    else {
        return 0;
    };
    releases
        .iter()
        .position(|entry| {
            !entry.version.eq_ignore_ascii_case("unreleased")
                && normalize_release_version(&entry.version) == cur
        })
        .unwrap_or(0)
}

/// Returns `true` when Zinc should automatically display the "What's New" modal on startup.
///
/// - Never shows during first-run onboarding (`is_first_run == true`), on a brand-new install
///   (`had_existing_prefs == false`), or when the installed release version is unknown (`None`).
/// - Shows once when upgrading from an existing install without a recorded `last_seen_version`
///   (e.g. `0.4.15` → `0.5.0`) or when `current` is strictly newer than `last_seen`.
/// - Skips identical versions and downgrades (`current <= last_seen`).
pub fn should_show_whats_new_after_update(
    current: Option<&str>,
    last_seen: Option<&str>,
    had_existing_prefs: bool,
    is_first_run: bool,
) -> bool {
    if is_first_run || !had_existing_prefs {
        return false;
    }
    let Some(cur_raw) = current else {
        return false;
    };
    let cur = normalize_release_version(cur_raw);
    if cur.is_empty() {
        return false;
    }
    let Some(prev_raw) = last_seen else {
        return true;
    };
    let prev = normalize_release_version(prev_raw);
    if prev.is_empty() {
        return true;
    }
    if cur == prev {
        return false;
    }
    matches!(
        zn_updater::updater::compare_versions(&cur, &prev),
        Ok(Ordering::Greater)
    )
}

impl AppState {
    /// Open the Quiet Paper "What's New" modal and record the current installed version as seen.
    pub fn open_whats_new(&mut self, cx: &mut Context<Self>) {
        self.open_dialog = Some(ActiveDialog::WhatsNew);
        if let Some(cur) = current_installed_release_version()
            && self.last_seen_version.as_deref() != Some(cur.as_str())
        {
            self.last_seen_version = Some(cur);
            self.save_prefs_now();
        }
        cx.notify();
    }

    /// Check whether Zinc was just updated to a newer release version and open the What's New
    /// modal once if so. Returns `true` if the modal was opened.
    pub fn check_and_show_whats_new_on_startup(
        &mut self,
        is_first_run: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let current = current_installed_release_version();
        self.check_and_show_whats_new_for_version(current.as_deref(), is_first_run, cx)
    }

    /// Version-injected startup check used by [`Self::check_and_show_whats_new_on_startup`] and
    /// headless UI tests.
    pub fn check_and_show_whats_new_for_version(
        &mut self,
        current_version: Option<&str>,
        is_first_run: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let current = current_version
            .map(normalize_release_version)
            .filter(|v| !v.is_empty());

        if should_show_whats_new_after_update(
            current.as_deref(),
            self.last_seen_version.as_deref(),
            self.had_existing_prefs_on_load,
            is_first_run,
        ) {
            self.open_dialog = Some(ActiveDialog::WhatsNew);
            self.last_seen_version = current;
            self.save_prefs_now();
            cx.notify();
            return true;
        }

        if let Some(cur) = current
            && self.last_seen_version.is_none()
        {
            self.last_seen_version = Some(cur);
            self.save_prefs_now();
        }

        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_real_embedded_changelog() {
        let releases = recent_release_notes();
        assert!(
            !releases.is_empty(),
            "embedded CHANGELOG.md must yield at least one release"
        );
        assert!(releases.len() <= MAX_RECENT_RELEASES + 1);
        let latest = &releases[0];
        assert!(
            !latest.version.is_empty() && !latest.groups.is_empty(),
            "newest release in CHANGELOG.md must have version and grouped items"
        );
        assert!(
            latest.groups.iter().all(|g| !g.items.is_empty()),
            "every group in newest release must contain at least one item"
        );

        let all_releases = parse_changelog_releases(CHANGELOG_MD, usize::MAX);
        // Not from `releases`: every newer release pushes 0.7.0 further out of the recent ones.
        let v070 = all_releases
            .iter()
            .find(|r| r.version == "0.7.0")
            .expect("embedded CHANGELOG.md must include 0.7.0");
        assert_eq!(v070.date.as_deref(), Some("2026-12-21"));
        let v070_added = v070
            .groups
            .iter()
            .find(|g| g.heading == "Added")
            .expect("0.7.0 must include an Added group");
        assert!(
            !v070_added.items.is_empty()
                && v070_added
                    .items
                    .iter()
                    .any(|item| item.title.contains("New Tab Page")),
            "0.7.0 Added highlights should include New Tab Page"
        );
        let v070_changed = v070
            .groups
            .iter()
            .find(|g| g.heading == "Changed")
            .expect("0.7.0 must include a Changed group");
        assert!(
            !v070_changed.items.is_empty()
                && v070_changed
                    .items
                    .iter()
                    .any(|item| item.title.contains("Static Hermes")),
            "0.7.0 Changed highlights should include Static Hermes"
        );
        let v070_fixed = v070
            .groups
            .iter()
            .find(|g| g.heading == "Fixed")
            .expect("0.7.0 must include a Fixed group");
        assert!(
            !v070_fixed.items.is_empty(),
            "0.7.0 Fixed group must not be empty"
        );

        let v050 = all_releases
            .iter()
            .find(|r| r.version == "0.5.0")
            .expect("embedded CHANGELOG.md must include 0.5.0");
        let added = v050
            .groups
            .iter()
            .find(|g| g.heading == "Added")
            .expect("0.5.0 must include an Added group");
        assert!(
            added
                .items
                .iter()
                .any(|item| item.title.contains("What's New")),
            "0.5.0 Added highlights should include What's New"
        );
        assert!(
            all_releases.iter().any(|r| r.version == "0.4.11"),
            "embedded CHANGELOG.md should include 0.4.11"
        );
    }

    #[test]
    fn an_unreleased_change_pushes_no_release_out() {
        let releases: String = (1..=9).rev().map(|n| format!("## [0.{n}.0] - 2027-01-02\n\n### Fixed\n- A.\n\n")).collect();
        let versions = |unreleased: &str| -> Vec<String> {
            let md = format!("# Changelog\n\n## [Unreleased]\n\n{unreleased}{releases}");
            recent_releases(&md).into_iter().map(|entry| entry.version).collect()
        };
        assert_eq!(versions(""), ["0.9.0", "0.8.0", "0.7.0", "0.6.0", "0.5.0", "0.4.0"]);
        let with_a_change = versions("### Added\n- B.\n\n");
        assert_eq!(with_a_change, ["Unreleased", "0.9.0", "0.8.0", "0.7.0", "0.6.0", "0.5.0", "0.4.0"]);
    }

    /// A picture that is missing here shows on GitHub but not in Zinc, and an unused one is dead weight.
    #[test]
    fn the_pictures_of_the_recent_releases_are_built_in() {
        let mut wanted: Vec<_> = recent_release_notes()
            .iter()
            .flat_map(|r| &r.groups)
            .flat_map(|g| &g.items)
            .flat_map(|i| &i.pictures)
            .map(|p| {
                assert!(!p.alt.is_empty(), "{} needs a description", p.file);
                p.file.as_str()
            })
            .collect();
        let mut built_in: Vec<_> = RELEASE_PICTURES.iter().map(|p| p.name).collect();
        wanted.sort_unstable();
        built_in.sort_unstable();
        assert_eq!(wanted, built_in);
    }

    #[test]
    fn parses_synthetic_changelog_skips_empty_unreleased_and_caps_releases() {
        let md = "\
# Changelog

## [Unreleased]

### Added

## [0.5.0] - 2026-12-13

### Added
- **Citation Manager:** always-on right-edge sidebar with `Ctrl+Alt+K`.

  ![The sidebar](https://example.org/main/0.5.0-sidebar.webp)

- Plain bullet without bold title.
- **Parent Group:**
  - **Child A** details with [link](https://example.org).

### Fixed
- **macOS Updater**: asks for admin permission once.

## [0.4.11] - 2026-12-11

### Changed
- **Faster Startup:** cut idle wakeups.

## [0.4.10] - 2026-12-10

### Added
- **Password PDFs:** unlock encrypted PDFs.
";
        let releases = parse_changelog_releases(md, 2);
        assert_eq!(releases.len(), 2);

        assert_eq!(releases[0].version, "0.5.0");
        assert_eq!(releases[0].date.as_deref(), Some("2026-12-13"));
        assert_eq!(releases[0].groups.len(), 2);
        assert_eq!(releases[0].groups[0].heading, "Added");
        assert_eq!(releases[0].groups[0].items.len(), 3);
        assert_eq!(releases[0].groups[0].items[0].title, "Citation Manager");
        assert_eq!(
            releases[0].groups[0].items[0].body,
            "always-on right-edge sidebar with Ctrl+Alt+K."
        );
        assert_eq!(
            releases[0].groups[0].items[0].pictures,
            [ReleaseNotePicture {
                alt: "The sidebar".to_owned(),
                file: "0.5.0-sidebar.webp".to_owned(),
            }]
        );
        assert!(releases[0].groups[0].items[1].pictures.is_empty());
        assert_eq!(releases[0].groups[0].items[1].title, "");
        assert_eq!(
            releases[0].groups[0].items[1].body,
            "Plain bullet without bold title."
        );
        assert_eq!(releases[0].groups[0].items[2].title, "Parent Group");
        assert_eq!(
            releases[0].groups[0].items[2].body,
            "• Child A details with link."
        );
        assert_eq!(releases[0].groups[1].heading, "Fixed");
        assert_eq!(releases[0].groups[1].items[0].title, "macOS Updater");
        assert_eq!(
            releases[0].groups[1].items[0].body,
            "asks for admin permission once."
        );

        assert_eq!(releases[1].version, "0.4.11");
        assert_eq!(releases[1].date.as_deref(), Some("2026-12-11"));
        assert_eq!(parse_changelog_releases(md, 0).len(), 0);
    }

    #[test]
    fn normalizes_release_versions() {
        assert_eq!(
            normalize_release_version("v0.5.0+abc1234-20261213"),
            "0.5.0"
        );
        assert_eq!(
            normalize_release_version("V0.5.0+abc1234-20261213"),
            "0.5.0"
        );
        assert_eq!(normalize_release_version("0.5.0 (2026-12-13)"), "0.5.0");
        assert_eq!(
            normalize_release_version("  v0.5.0-beta.1+deadbeef-20261213  "),
            "0.5.0-beta.1"
        );
        assert_eq!(normalize_release_version("0.4.11"), "0.4.11");
        assert_eq!(normalize_release_version("   "), "");
    }

    #[test]
    fn default_selected_release_index_handles_unreleased_and_matching_versions() {
        let with_unreleased = vec![
            ReleaseNotesEntry {
                version: "Unreleased".to_owned(),
                date: None,
                groups: Vec::new(),
            },
            ReleaseNotesEntry {
                version: "0.7.0".to_owned(),
                date: Some("2026-12-21".to_owned()),
                groups: Vec::new(),
            },
        ];
        assert_eq!(
            default_selected_release_index(&with_unreleased, Some("0.7.0")),
            1
        );
        assert_eq!(default_selected_release_index(&with_unreleased, None), 0);
        assert_eq!(
            default_selected_release_index(&with_unreleased, Some("0.8.0")),
            0
        );

        let released_first = vec![ReleaseNotesEntry {
            version: "0.7.0".to_owned(),
            date: Some("2026-12-21".to_owned()),
            groups: Vec::new(),
        }];
        assert_eq!(
            default_selected_release_index(&released_first, Some("v0.7.0+abc1234-20261221")),
            0
        );
    }

    #[test]
    fn update_trigger_handles_all_edge_cases() {
        // Fresh install -> false
        assert!(!should_show_whats_new_after_update(
            Some("0.5.0"),
            None,
            false,
            false
        ));
        // First run -> false even if prefs existed
        assert!(!should_show_whats_new_after_update(
            Some("0.5.0"),
            Some("0.4.15"),
            true,
            true
        ));
        // Dev build (None) -> false
        assert!(!should_show_whats_new_after_update(
            None,
            Some("0.4.15"),
            true,
            false
        ));
        // Upgrade from older install without last_seen_version -> true
        assert!(should_show_whats_new_after_update(
            Some("0.5.0"),
            None,
            true,
            false
        ));
        // Upgrade 0.4.15 -> 0.5.0 -> true
        assert!(should_show_whats_new_after_update(
            Some("v0.5.0+abc1234-20261213"),
            Some("0.4.15"),
            true,
            false
        ));
        // Same version 0.5.0 -> 0.5.0 -> false
        assert!(!should_show_whats_new_after_update(
            Some("v0.5.0+def5678-20261214"),
            Some("0.5.0"),
            true,
            false
        ));
        // Downgrade 0.5.0 -> 0.4.15 -> false
        assert!(!should_show_whats_new_after_update(
            Some("0.4.15"),
            Some("0.5.0"),
            true,
            false
        ));
    }
}
