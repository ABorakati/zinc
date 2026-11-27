//! Opening a file, a folder or a URL with the operating system's own opener
//! (`core/src/os-open.ts`). The command is an argument array that goes straight to the
//! process (never a shell), and the target is validated first so it can never be parsed as
//! an option flag.

use serde::{Deserialize, Serialize};

use crate::error::{CoreError, CoreResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OpenAction {
    Reveal,
    OpenFile,
    OpenUrl,
}

/// Windows: `C:\` or `\\server`. Elsewhere: starts with `"/"`.
/// None of these can be read as an option (`"-x"`, and on Windows `"/x"`).
pub fn is_absolute(platform: &str, path: &str) -> bool {
    if path.contains('\0') {
        return false;
    }
    if platform == "win32" {
        let bytes = path.as_bytes();
        if bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes[2] == b'\\' || bytes[2] == b'/')
        {
            return true;
        }
        if let Some(after_unc) = path.strip_prefix("\\\\")
            && let Some(first) = after_unc.chars().next()
        {
            return first != '\\' && first != '/' && first != '?';
        }
        false
    } else {
        path.starts_with('/')
    }
}

fn is_valid_http_url(target: &str) -> bool {
    let b = target.as_bytes();
    let has_scheme = (b.len() >= 7 && b[..7].eq_ignore_ascii_case(b"http://"))
        || (b.len() >= 8 && b[..8].eq_ignore_ascii_case(b"https://"));
    if !has_scheme {
        return false;
    }
    !target
        .chars()
        .any(|c| (c as u32) <= 0x1f || c == '\u{007f}' || c.is_whitespace() || c == '\u{FEFF}')
}

/// Returns the argument vector that performs `action` on `target` for `platform`.
/// Errors with HTTP 400 on an empty target or one that is not an absolute path / http(s) URL.
pub fn opener_argv(platform: &str, action: OpenAction, target: &str) -> CoreResult<Vec<String>> {
    if target.is_empty() {
        return Err(CoreError::http(400, "nothing to open"));
    }
    if action == OpenAction::OpenUrl {
        if !is_valid_http_url(target) {
            return Err(CoreError::http(400, "only http and https URLs can be opened"));
        }
        return Ok(match platform {
            "win32" => vec![
                "rundll32.exe".into(),
                "url.dll,FileProtocolHandler".into(),
                target.into(),
            ],
            "darwin" => vec!["open".into(), target.into()],
            _ => vec!["xdg-open".into(), target.into()],
        });
    }

    if !is_absolute(platform, target) {
        return Err(CoreError::http(400, "a full path is needed"));
    }

    Ok(match platform {
        "win32" => match action {
            OpenAction::Reveal => vec!["explorer.exe".into(), "/select,".into(), target.into()],
            OpenAction::OpenFile => vec!["explorer.exe".into(), target.into()],
            OpenAction::OpenUrl => unreachable!(),
        },
        "darwin" => match action {
            OpenAction::Reveal => vec!["open".into(), "-R".into(), target.into()],
            OpenAction::OpenFile => vec!["open".into(), target.into()],
            OpenAction::OpenUrl => unreachable!(),
        },
        _ => match action {
            // No call that selects a file is common to Linux desktops: show its containing folder.
            OpenAction::Reveal => {
                let dir = match target.rfind('/') {
                    Some(0) | None => "/",
                    Some(idx) => &target[..idx],
                };
                vec!["xdg-open".into(), dir.into()]
            }
            OpenAction::OpenFile => vec!["xdg-open".into(), target.into()],
            OpenAction::OpenUrl => unreachable!(),
        },
    })
}

/// Validates `target` and passes the resulting argv to an injected `spawn` callback.
pub fn open_with_system_using<F>(
    action: OpenAction,
    target: &str,
    platform: &str,
    mut spawn: F,
) -> CoreResult<()>
where
    F: FnMut(&[String]) -> CoreResult<()>,
{
    let argv = opener_argv(platform, action, target)?;
    spawn(&argv)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn host_platform() -> &'static str {
    if cfg!(target_os = "windows") {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn default_spawn(cmd: &[String]) -> CoreResult<()> {
    use std::process::{Command, Stdio};
    let Some((exe, args)) = cmd.split_first() else {
        return Err(CoreError::http(400, "nothing to open"));
    };
    Command::new(exe)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|_| CoreError::http(501, format!("this system has no \"{exe}\" to open it with")))
}

#[cfg(not(target_arch = "wasm32"))]
pub fn open_with_system(action: OpenAction, target: &str) -> CoreResult<()> {
    open_with_system_using(action, target, host_platform(), default_spawn)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opener_argv_windows() {
        assert_eq!(
            opener_argv("win32", OpenAction::Reveal, "C:\\Lib\\a b.pdf").unwrap(),
            vec!["explorer.exe", "/select,", "C:\\Lib\\a b.pdf"]
        );
        assert_eq!(
            opener_argv("win32", OpenAction::OpenFile, "C:\\Lib\\a.pdf").unwrap(),
            vec!["explorer.exe", "C:\\Lib\\a.pdf"]
        );
        assert_eq!(
            opener_argv("win32", OpenAction::OpenFile, "\\\\server\\share\\a.pdf").unwrap(),
            vec!["explorer.exe", "\\\\server\\share\\a.pdf"]
        );
        assert_eq!(
            opener_argv("win32", OpenAction::OpenUrl, "https://x.test/a?b=1&c=2").unwrap(),
            vec![
                "rundll32.exe",
                "url.dll,FileProtocolHandler",
                "https://x.test/a?b=1&c=2"
            ]
        );
    }

    #[test]
    fn opener_argv_macos() {
        assert_eq!(
            opener_argv("darwin", OpenAction::Reveal, "/Users/u/a.pdf").unwrap(),
            vec!["open", "-R", "/Users/u/a.pdf"]
        );
        assert_eq!(
            opener_argv("darwin", OpenAction::OpenFile, "/Users/u/a.pdf").unwrap(),
            vec!["open", "/Users/u/a.pdf"]
        );
        assert_eq!(
            opener_argv("darwin", OpenAction::OpenUrl, "https://x.test/").unwrap(),
            vec!["open", "https://x.test/"]
        );
    }

    #[test]
    fn opener_argv_linux_and_other_unix() {
        for p in ["linux", "freebsd"] {
            assert_eq!(
                opener_argv(p, OpenAction::OpenFile, "/home/u/a.pdf").unwrap(),
                vec!["xdg-open", "/home/u/a.pdf"]
            );
            assert_eq!(
                opener_argv(p, OpenAction::Reveal, "/home/u/lib/a.pdf").unwrap(),
                vec!["xdg-open", "/home/u/lib"]
            );
            assert_eq!(
                opener_argv(p, OpenAction::Reveal, "/a.pdf").unwrap(),
                vec!["xdg-open", "/"]
            );
            assert_eq!(
                opener_argv(p, OpenAction::OpenUrl, "http://x.test/").unwrap(),
                vec!["xdg-open", "http://x.test/"]
            );
        }
    }

    #[test]
    fn hostile_targets_are_refused_on_every_platform() {
        for p in ["win32", "darwin", "linux"] {
            for a in [OpenAction::Reveal, OpenAction::OpenFile] {
                for bad in [
                    "-a Calculator",
                    "--help",
                    "-R",
                    "relative/a.pdf",
                    "",
                    "/select,x",
                    "file\0.pdf",
                ] {
                    if p != "win32" && bad == "/select,x" {
                        continue;
                    }
                    assert!(opener_argv(p, a, bad).is_err(), "{p} {a:?} {bad:?}");
                }
            }
            for bad in [
                "-a Calculator",
                "--help",
                "file:///etc/passwd",
                "javascript:alert(1)",
                "ftp://x/",
                "https://x.test/ a",
                "https://x\n.test/",
            ] {
                assert!(
                    opener_argv(p, OpenAction::OpenUrl, bad).is_err(),
                    "{p} openUrl {bad:?}"
                );
            }
        }
    }

    #[test]
    fn open_with_system_passes_argv_and_blocks_refused_before_spawn() {
        let mut seen: Vec<Vec<String>> = Vec::new();
        open_with_system_using(OpenAction::OpenFile, "/home/u/a b;rm -rf.pdf", "linux", |c| {
            seen.push(c.to_vec());
            Ok(())
        })
        .unwrap();
        open_with_system_using(OpenAction::Reveal, "/Users/u/a.pdf", "darwin", |c| {
            seen.push(c.to_vec());
            Ok(())
        })
        .unwrap();
        assert_eq!(
            seen,
            vec![
                vec!["xdg-open", "/home/u/a b;rm -rf.pdf"],
                vec!["open", "-R", "/Users/u/a.pdf"],
            ]
        );

        let mut refused_seen: Vec<Vec<String>> = Vec::new();
        assert!(
            open_with_system_using(OpenAction::OpenFile, "--version", "linux", |c| {
                refused_seen.push(c.to_vec());
                Ok(())
            })
            .is_err()
        );
        assert!(refused_seen.is_empty());
    }
}
