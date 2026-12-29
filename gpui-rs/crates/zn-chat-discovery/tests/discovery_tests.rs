use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use zn_chat_discovery::{
    AcquireConsent, AgentAvailability, AgentCommand, AgentId, CustomAgentConfig,
    DistributionSummary, build_opt_in_plan, discover, discover_report, discover_report_with_custom,
    discover_report_with_env, discover_report_with_local_root, discover_with_env, find_executable,
    parse_agent_manifest_json, parse_registry_json, validate_custom_agent,
    validate_local_adapter_install, validate_relative_cmd, validate_user_local_root,
    verify_archive_file_sha256, verify_archive_sha256, with_claude_code_executable,
    with_codex_path,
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
    assert_eq!(report.statuses.len(), 3);
    assert!(
        report
            .statuses
            .iter()
            .all(|s| matches!(s.availability, AgentAvailability::NotInstalled { .. }))
    );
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
            assert!(action.contains("CLAUDE_CODE_EXECUTABLE"));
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
fn registry_metadata_parser_validates_and_never_downloads() {
    let sample = r#"{
      "version": "1.0.0",
      "agents": [
        {
          "id": "codex-acp",
          "name": "Codex",
          "version": "0.10.0",
          "description": "ACP adapter for OpenAI Codex",
          "repository": "https://github.com/agentclientprotocol/codex-acp",
          "authors": ["OpenAI", "Zed"],
          "license": "Apache-2.0",
          "distribution": {
            "binary": {
              "windows-x86_64": {
                "archive": "https://example.invalid/codex-acp-win.zip",
                "sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
                "cmd": "codex-acp.exe"
              }
            },
            "npx": {
              "package": "@agentclientprotocol/codex-acp",
              "args": []
            }
          }
        },
        {
          "id": "claude-acp",
          "name": "Claude Agent",
          "version": "0.12.0",
          "description": "ACP adapter for Claude Code",
          "distribution": {
            "npx": {
              "package": "@agentclientprotocol/claude-agent-acp"
            }
          }
        }
      ],
      "extensions": []
    }"#;

    let index = parse_registry_json(sample).expect("valid registry");
    let priority: Vec<&str> = index
        .priority_agents()
        .iter()
        .map(|a| a.id.as_str())
        .collect();
    assert_eq!(priority, vec!["claude-acp", "codex-acp"]);

    let codex = index.find("codex-acp").expect("codex-acp");
    let summaries = codex.describe_distributions(Some("windows-x86_64"));
    assert_eq!(summaries.len(), 2);
    assert!(matches!(
        &summaries[0],
        DistributionSummary::BinaryArchive { platform, cmd, .. }
            if platform == "windows-x86_64" && cmd == "codex-acp.exe"
    ));

    // Reject single manifest with insecure archive URL
    let insecure = r#"{
      "id": "bad-agent",
      "name": "Bad",
      "version": "1.0.0",
      "description": "Insecure URL",
      "distribution": {
        "binary": {
          "linux-x86_64": {
            "archive": "http://example.invalid/bad.tar.gz",
            "cmd": "./bad"
          }
        }
      }
    }"#;
    assert!(parse_agent_manifest_json(insecure).is_err());

    // Reject invalid sha256
    let bad_sha = sample.replace(
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        "not-a-sha",
    );
    assert!(parse_registry_json(&bad_sha).is_err());

    // Reject unsupported major schema version
    let v2 = sample.replace("\"1.0.0\"", "\"2.0.0\"");
    assert!(parse_registry_json(&v2).is_err());

    // Reject invalid agent id
    let bad_id = sample.replace("\"claude-acp\"", "\"Claude_ACP\"");
    assert!(parse_registry_json(&bad_id).is_err());

    // Reject empty distribution
    let no_dist = r#"{
      "id": "empty-dist",
      "name": "Empty",
      "version": "1.0.0",
      "description": "No distributions",
      "distribution": {}
    }"#;
    assert!(parse_agent_manifest_json(no_dist).is_err());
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

#[test]
fn opt_in_acquisition_plan_enforces_consent_user_local_root_and_sha256() {
    let root = TempDir::new("local-adapters");
    let manifest = parse_agent_manifest_json(
        r#"{
          "id": "codex-acp",
          "name": "Codex",
          "version": "0.10.0",
          "description": "ACP adapter for OpenAI Codex",
          "repository": "https://github.com/agentclientprotocol/codex-acp",
          "distribution": {
            "binary": {
              "windows-x86_64": {
                "archive": "https://example.invalid/codex-acp-win.zip",
                "sha256": "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
                "cmd": "codex-acp.exe"
              }
            },
            "npx": {
              "package": "@agentclientprotocol/codex-acp"
            }
          }
        }"#,
    )
    .expect("valid manifest");

    // Denied consent fails closed.
    assert!(
        build_opt_in_plan(
            AgentId::Codex,
            &manifest,
            "windows-x86_64",
            root.path(),
            AcquireConsent::Denied,
            true,
        )
        .is_err()
    );

    // Explicit opt-in returns metadata-only plan with auto-exec disabled.
    let plan = build_opt_in_plan(
        AgentId::Codex,
        &manifest,
        "windows-x86_64",
        root.path(),
        AcquireConsent::ExplicitUserOptIn,
        true,
    )
    .expect("opt-in plan");
    assert!(!plan.manual_browse_only);
    assert!(plan.requires_explicit_opt_in);
    assert!(!plan.auto_execute_after_download);
    assert_eq!(plan.cli_path_env_var.as_deref(), Some("CODEX_PATH"));
    assert_eq!(
        plan.browse_url,
        "https://github.com/agentclientprotocol/codex-acp/releases"
    );
    assert_eq!(
        plan.expected_executable_path,
        Some(
            root.path()
                .join("codex-acp")
                .join("0.10.0")
                .join("codex-acp.exe")
        )
    );

    // Platform without binary falls back to manual browse only.
    let browse_only = build_opt_in_plan(
        AgentId::Codex,
        &manifest,
        "freebsd-x86_64",
        root.path(),
        AcquireConsent::ExplicitUserOptIn,
        true,
    )
    .expect("browse-only plan");
    assert!(browse_only.manual_browse_only);
    assert!(browse_only.archive_url.is_none());

    // Global/system roots rejected.
    #[cfg(windows)]
    {
        assert!(validate_user_local_root(Path::new(r"C:\Windows\System32")).is_err());
        assert!(validate_user_local_root(Path::new(r"C:\Program Files\Zinc")).is_err());
    }
    #[cfg(not(windows))]
    {
        assert!(validate_user_local_root(Path::new("/usr/local/bin")).is_err());
        assert!(validate_user_local_root(Path::new("/opt/zinc")).is_err());
    }
    assert!(validate_user_local_root(Path::new("relative/dir")).is_err());

    // Relative cmd traversal rejected.
    assert!(validate_relative_cmd("../evil.exe").is_err());
    assert!(validate_relative_cmd("/abs/bin").is_err());
    assert!(validate_relative_cmd("codex-acp.exe").is_ok());

    // Missing sha256 fails when require_sha256 is true.
    let no_sha = parse_agent_manifest_json(
        r#"{
          "id": "codex-acp",
          "name": "Codex",
          "version": "0.10.0",
          "description": "No checksum",
          "distribution": {
            "binary": {
              "windows-x86_64": {
                "archive": "https://example.invalid/codex-acp-win.zip",
                "cmd": "codex-acp.exe"
              }
            }
          }
        }"#,
    )
    .expect("valid manifest without sha256");
    assert!(
        build_opt_in_plan(
            AgentId::Codex,
            &no_sha,
            "windows-x86_64",
            root.path(),
            AcquireConsent::ExplicitUserOptIn,
            true,
        )
        .is_err()
    );
}

#[test]
fn sha256_verification_and_local_adapter_discovery_work_without_global_install() {
    let sha_abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    assert!(verify_archive_sha256(b"abc", sha_abc).is_ok());
    assert!(verify_archive_sha256(b"abd", sha_abc).is_err());

    let local_root = TempDir::new("user-local-root");
    let archive = local_root.write_file("sample.bin", b"abc");
    assert!(verify_archive_file_sha256(&archive, sha_abc).is_ok());
    assert!(verify_archive_file_sha256(&archive, &"0".repeat(64)).is_err());

    // Prepare user-local claude-acp and codex-acp binaries without touching PATH.
    let cli_dir = TempDir::new("existing-clis");
    let claude_cli = cli_dir.write_exec("claude");
    let codex_cli = cli_dir.write_exec("codex");
    let cli_path = join_paths(&[cli_dir.path()]);

    let claude_local_dir = local_root.path().join("claude-acp").join("0.12.0");
    fs::create_dir_all(&claude_local_dir).unwrap();
    #[cfg(windows)]
    let claude_adapter = claude_local_dir.join("claude-agent-acp.exe");
    #[cfg(not(windows))]
    let claude_adapter = claude_local_dir.join("claude-agent-acp");
    fs::write(&claude_adapter, b"stub").unwrap();
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&claude_adapter).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&claude_adapter, perms).unwrap();
    }

    let report =
        discover_report_with_local_root(Some(&cli_path), None, Some(local_root.path()), &[]);
    let cmds = report.commands();
    assert_eq!(cmds.len(), 1);
    assert_eq!(cmds[0].name, "Claude Code");
    assert_eq!(cmds[0].executable, claude_adapter);
    assert_eq!(
        cmds[0].env.get("CLAUDE_CODE_EXECUTABLE"),
        Some(&claude_cli.display().to_string())
    );
    // Codex has no local adapter placed yet, so it still fails closed with browse_url.
    let missing = report.missing_adapters();
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0].name, "Codex");
    assert_eq!(
        missing[0].browse_url(),
        Some("https://github.com/agentclientprotocol/codex-acp/releases")
    );

    // Explicit CODEX_PATH helper and validate_local_adapter_install.
    let codex_local_dir = local_root.path().join("codex-acp").join("0.10.0");
    fs::create_dir_all(&codex_local_dir).unwrap();
    #[cfg(windows)]
    let codex_cmd_name = "codex-acp.exe";
    #[cfg(not(windows))]
    let codex_cmd_name = "codex-acp";
    let codex_adapter = codex_local_dir.join(codex_cmd_name);
    fs::write(&codex_adapter, b"stub").unwrap();
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&codex_adapter).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&codex_adapter, perms).unwrap();
    }

    let platform = zn_chat_discovery::current_platform_key().unwrap_or("windows-x86_64");
    let codex_manifest = parse_agent_manifest_json(&format!(
        r#"{{
          "id": "codex-acp",
          "name": "Codex",
          "version": "0.10.0",
          "description": "Codex ACP",
          "distribution": {{
            "binary": {{
              "{platform}": {{
                "archive": "https://example.invalid/codex.zip",
                "cmd": "{codex_cmd_name}"
              }}
            }}
          }}
        }}"#
    ))
    .expect("codex manifest");

    let codex_cmd = validate_local_adapter_install(
        AgentId::Codex,
        &codex_manifest,
        platform,
        local_root.path(),
        Some(&codex_cli),
        true,
    )
    .expect("validated local codex install");
    assert_eq!(
        codex_cmd.env.get("CODEX_PATH"),
        Some(&codex_cli.display().to_string())
    );

    // Direct helpers reject relative paths and accept valid existing binaries.
    assert!(with_claude_code_executable(codex_cmd.clone(), Path::new("rel/claude")).is_err());
    assert!(with_codex_path(codex_cmd.clone(), Path::new("rel/codex")).is_err());
    let patched = with_claude_code_executable(codex_cmd, &claude_cli).expect("valid claude env");
    assert_eq!(
        patched.env.get("CLAUDE_CODE_EXECUTABLE"),
        Some(&claude_cli.display().to_string())
    );
}
