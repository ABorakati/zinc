use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use zn_chat_discovery::{
    AgentAvailability, AgentCommand, CustomAgentConfig, asks_first, discover, discover_report,
    discover_report_with_custom, discover_report_with_env, discover_with_env, find_executable,
    validate_custom_agent,
};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "zn-chat-discovery-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn write_exec(&self, base_name: &str) -> PathBuf {
        #[cfg(windows)]
        let file = self.path.join(format!("{base_name}.exe"));
        #[cfg(not(windows))]
        let file = self.path.join(base_name);
        fs::write(&file, b"stub").expect("write stub executable");
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&file).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&file, perms).unwrap();
        }
        file
    }

    fn write_file(&self, name: &str, contents: &[u8]) -> PathBuf {
        let file = self.path.join(name);
        fs::write(&file, contents).expect("write file");
        file
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn join_paths(dirs: &[&Path]) -> OsString {
    std::env::join_paths(dirs.iter().copied()).expect("join PATH entries")
}

#[test]
fn empty_path_discovers_nothing_and_fails_closed() {
    let empty = OsString::from("");
    assert!(discover_with_env(Some(&empty), None).is_empty());

    let report = discover_report_with_env(Some(&empty), None);
    assert!(report.commands().is_empty());
    assert!(report.missing_adapters().is_empty());
    assert_eq!(report.statuses.len(), 5);
    assert!(
        report
            .statuses
            .iter()
            .all(|s| matches!(s.availability, AgentAvailability::NotInstalled { .. }))
    );
}

#[test]
fn opencode_and_oh_my_pi_start_in_the_mode_that_asks_first() {
    let dir = TempDir::new("native-ask");
    let opencode = dir.write_exec("opencode");
    let omp = dir.write_exec("omp");
    let path = join_paths(&[dir.path()]);
    let commands = discover_with_env(Some(&path), None);
    assert_eq!(commands.len(), 2);
    assert_eq!(commands[0].executable, opencode);
    assert_eq!(commands[0].args, ["acp"]);
    let rules: serde_json::Value =
        serde_json::from_str(&commands[0].env["OPENCODE_CONFIG_CONTENT"]).expect("JSON");
    assert_eq!(rules["permission"]["bash"], "ask");
    assert_eq!(rules["permission"]["edit"], "ask");
    assert_eq!(commands[1].executable, omp);
    assert_eq!(commands[1].args, ["acp", "--approval-mode=always-ask"]);
    assert!(commands.iter().all(asks_first));
}

#[test]
fn claude_and_codex_without_adapters_fail_closed_with_actionable_status() {
    let dir = TempDir::new("missing-adapters");
    let claude = dir.write_exec("claude");
    let codex = dir.write_exec("codex");
    let agy = dir.write_exec("agy");
    let path = join_paths(&[dir.path()]);

    let report = discover_report_with_env(Some(&path), None);
    let commands = report.commands();

    // Only native ACP `agy acp` is runnable; claude and codex must fail closed.
    assert_eq!(commands.len(), 1);
    assert_eq!(
        commands[0],
        AgentCommand {
            name: "Antigravity".to_owned(),
            executable: agy,
            args: vec!["acp".to_owned()],
            env: BTreeMap::new(),
        }
    );

    let missing = report.missing_adapters();
    assert_eq!(missing.len(), 2);

    match &missing[0].availability {
        AgentAvailability::MissingAdapter {
            cli_path,
            expected_adapters,
            adapter_package,
            cli_path_env_var,
            browse_url,
            action,
        } => {
            assert_eq!(missing[0].name, "Claude Code");
            assert_eq!(cli_path, &claude);
            assert!(expected_adapters.contains(&"claude-agent-acp".to_owned()));
            assert_eq!(
                adapter_package.as_deref(),
                Some("@agentclientprotocol/claude-agent-acp")
            );
            assert_eq!(cli_path_env_var.as_deref(), Some("CLAUDE_CODE_EXECUTABLE"));
            assert_eq!(
                browse_url.as_deref(),
                Some("https://github.com/agentclientprotocol/claude-agent-acp/releases")
            );
            assert_eq!(missing[0].browse_url(), browse_url.as_deref());
            assert!(action.contains("@agentclientprotocol/claude-agent-acp"));
        }
        other => panic!("expected MissingAdapter for Claude Code, got {other:?}"),
    }

    match &missing[1].availability {
        AgentAvailability::MissingAdapter {
            cli_path,
            expected_adapters,
            adapter_package,
            cli_path_env_var,
            browse_url,
            action,
        } => {
            assert_eq!(missing[1].name, "Codex");
            assert_eq!(cli_path, &codex);
            assert!(expected_adapters.contains(&"codex-acp".to_owned()));
            assert_eq!(
                adapter_package.as_deref(),
                Some("@agentclientprotocol/codex-acp")
            );
            assert_eq!(cli_path_env_var.as_deref(), Some("CODEX_PATH"));
            assert_eq!(
                browse_url.as_deref(),
                Some("https://github.com/agentclientprotocol/codex-acp/releases")
            );
            assert!(action.contains("@agentclientprotocol/codex-acp"));
        }
        other => panic!("expected MissingAdapter for Codex, got {other:?}"),
    }
}

#[test]
fn claude_adapter_injects_existing_claude_binary_path() {
    let dir = TempDir::new("claude-adapter");
    let claude = dir.write_exec("claude");
    let adapter = dir.write_exec("claude-agent-acp");
    let path = join_paths(&[dir.path()]);

    let report = discover_report_with_env(Some(&path), None);
    let commands = report.commands();
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0].name, "Claude Code");
    assert_eq!(commands[0].executable, adapter);
    assert!(commands[0].args.is_empty());
    assert_eq!(
        commands[0].env.get("CLAUDE_CODE_EXECUTABLE"),
        Some(&claude.display().to_string())
    );
}

#[test]
fn claude_legacy_adapter_without_cli_uses_bundled_default() {
    let dir = TempDir::new("claude-legacy");
    let adapter = dir.write_exec("claude-code-acp");
    let path = join_paths(&[dir.path()]);

    let commands = discover_with_env(Some(&path), None);
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0].executable, adapter);
    assert!(commands[0].env.is_empty());
}

#[test]
fn codex_adapter_runs_the_installed_codex_in_priority_order() {
    let dir = TempDir::new("codex-priority");
    let _claude = dir.write_exec("claude");
    let _claude_adapter = dir.write_exec("claude-agent-acp");
    let codex = dir.write_exec("codex");
    let codex_adapter = dir.write_exec("codex-acp");
    let _agy = dir.write_exec("agy");
    let path = join_paths(&[dir.path()]);

    let commands = discover_with_env(Some(&path), None);
    let names: Vec<&str> = commands.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, vec!["Claude Code", "Codex", "Antigravity"]);
    assert_eq!(commands[1].executable, codex_adapter);
    assert_eq!(
        commands[1].env.get("CODEX_PATH"),
        Some(&codex.display().to_string())
    );
    assert_eq!(commands[2].args, vec!["acp".to_owned()]);
}

#[test]
fn path_probe_rejects_traversal_and_empty_segments() {
    let dir = TempDir::new("probe-safety");
    let _bin = dir.write_exec("agy");
    let path = join_paths(&[dir.path()]);

    assert!(find_executable("../agy", Some(&path), None).is_none());
    assert!(find_executable("sub/agy", Some(&path), None).is_none());
    assert!(find_executable("", Some(&path), None).is_none());

    #[cfg(windows)]
    {
        // Ignore PowerShell scripts and extensionless POSIX shims on Windows.
        let ps_dir = TempDir::new("win-exts");
        ps_dir.write_file("agy.ps1", b"Write-Host hi");
        ps_dir.write_file("agy", b"#!/bin/sh");
        let ps_path = join_paths(&[ps_dir.path()]);
        assert!(find_executable("agy", Some(&ps_path), None).is_none());

        // Prefer .exe over .cmd in the same directory.
        let mix_dir = TempDir::new("win-mix");
        let cmd_file = mix_dir.write_file("my-tool.cmd", b"@echo off");
        let path_cmd = join_paths(&[mix_dir.path()]);
        assert_eq!(
            find_executable("my-tool", Some(&path_cmd), None),
            Some(cmd_file)
        );

        let exe_file = mix_dir.write_exec("my-tool");
        assert_eq!(
            find_executable("my-tool", Some(&path_cmd), None),
            Some(exe_file)
        );
    }
}

#[test]
fn custom_agent_validation_accepts_safe_and_rejects_unsafe_configs() {
    let dir = TempDir::new("custom-valid");
    let exe = dir.write_exec("my-acp-agent");
    let claude_bin = dir.write_exec("claude");

    let valid = CustomAgentConfig {
        name: "My ACP Agent".to_owned(),
        executable: exe.clone(),
        args: vec!["--stdio".to_owned()],
        env: BTreeMap::from([(
            "CLAUDE_CODE_EXECUTABLE".to_owned(),
            claude_bin.display().to_string(),
        )]),
    };
    let cmd = validate_custom_agent(&valid).expect("valid custom agent");
    assert_eq!(cmd.executable, exe);
    assert_eq!(cmd.args, vec!["--stdio".to_owned()]);

    // Relative path rejected
    let rel = CustomAgentConfig {
        executable: PathBuf::from("relative/agent.exe"),
        ..valid.clone()
    };
    assert!(validate_custom_agent(&rel).is_err());

    // Parent traversal rejected
    let traversal = CustomAgentConfig {
        executable: dir.path().join("..").join(exe.file_name().unwrap()),
        ..valid.clone()
    };
    assert!(validate_custom_agent(&traversal).is_err());

    // Missing executable rejected
    let missing = CustomAgentConfig {
        executable: dir.path().join("does-not-exist.exe"),
        ..valid.clone()
    };
    assert!(validate_custom_agent(&missing).is_err());

    // Permission-bypass args rejected
    for bad_arg in [
        "--dangerously-skip-permissions",
        "--yolo",
        "--approval-mode=yolo",
    ] {
        let cfg = CustomAgentConfig {
            args: vec![bad_arg.to_owned()],
            ..valid.clone()
        };
        assert!(
            validate_custom_agent(&cfg).is_err(),
            "should reject {bad_arg}"
        );
    }
    let split_yolo = CustomAgentConfig {
        args: vec!["--approval-mode".to_owned(), "yolo".to_owned()],
        ..valid.clone()
    };
    assert!(validate_custom_agent(&split_yolo).is_err());

    // Dangerous env override rejected
    let bad_env = CustomAgentConfig {
        env: BTreeMap::from([("PATH".to_owned(), "C:\\evil".to_owned())]),
        ..valid.clone()
    };
    assert!(validate_custom_agent(&bad_env).is_err());

    // Invalid CLAUDE_CODE_EXECUTABLE rejected
    let bad_claude_env = CustomAgentConfig {
        env: BTreeMap::from([(
            "CLAUDE_CODE_EXECUTABLE".to_owned(),
            "relative\\claude.exe".to_owned(),
        )]),
        ..valid.clone()
    };
    assert!(validate_custom_agent(&bad_claude_env).is_err());

    // Report integration fails closed on invalid custom entries
    let empty = OsString::from("");
    let report = discover_report_with_custom(Some(&empty), None, &[valid, rel]);
    let cmds = report.commands();
    assert_eq!(cmds.len(), 1);
    assert_eq!(cmds[0].name, "My ACP Agent");
    assert!(report.statuses.iter().any(|s| matches!(
        s.availability,
        AgentAvailability::InvalidCustomConfig { .. }
    )));
}

#[test]
fn live_host_discovery_never_emits_bare_claude_or_codex_without_adapters() {
    let report = discover_report();
    let cmds = discover();
    assert_eq!(cmds, report.commands());
    for cmd in &cmds {
        assert!(
            cmd.executable.is_file(),
            "discovered path must exist: {:?}",
            cmd.executable
        );
        let stem = cmd
            .executable
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        assert_ne!(stem, "claude", "bare claude does not speak ACP");
        assert_ne!(stem, "codex", "bare codex does not speak ACP");
    }
}
