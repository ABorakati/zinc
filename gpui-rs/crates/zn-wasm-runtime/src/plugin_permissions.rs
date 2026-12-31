//! The plugin permission prompt and the install decisions behind it (also in the runtime's own unit
//! tests; this file exercises the public surface the UI calls).
//!
//! Every package here is a folder in a temp directory with a hand-written `manifest.json` and a minimal
//! `.wasm` header, so nothing is built, fetched or started; the component never instantiates, which is
//! what makes these tests deterministic and offline.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use crate::plugin_grants::{save_grants_file, GrantMap, GrantRecord};
use crate::plugin_secrets;
use crate::{PluginHostRuntime, ToolAudience};

fn temp_root(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("zinc-permissions-{tag}-{nanos}"));
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

fn write_package(dir: &Path, manifest: Value) {
    std::fs::create_dir_all(dir).expect("package dir");
    std::fs::write(
        dir.join("manifest.json"),
        serde_json::to_string_pretty(&manifest).expect("manifest json"),
    )
    .expect("write manifest");
    std::fs::write(dir.join("plugin.wasm"), b"\0asm\x01\0\0\0").expect("write wasm");
}

fn manifest(version: &str, capabilities: &[&str], hosts: &[&str]) -> Value {
    json!({
        "manifest_version": 1,
        "id": "permissions@zinc.test",
        "name": "Permissions Demo",
        "version": version,
        "description": "Asks for permissions",
        "zinc": { "api_version": "0.1" },
        "main": { "wasm": "plugin.wasm", "world": "plugin" },
        "permissions": {
            "capabilities": capabilities,
            "net": { "hosts": hosts }
        }
    })
}

fn host(plugins: &Path, cache: &Path, state: &Path) -> PluginHostRuntime {
    PluginHostRuntime::discover_with_options(
        &[(plugins.to_path_buf(), false)],
        cache.to_path_buf(),
        Some(state.to_path_buf()),
    )
    .expect("discover")
}

#[test]
fn a_plugin_without_a_grant_record_is_disabled_and_pends_its_required_ids() {
    let root = temp_root("untrusted");
    let plugins = root.join("plugins");
    let cache = root.join("cache");
    write_package(
        &plugins.join("permissions"),
        manifest("1.0.0", &["library.read", "library.erase"], &["*"]),
    );

    let runtime = host(&plugins, &cache, &root.join("plugins").join("state.json"));
    let summary = runtime
        .get_plugin("permissions@zinc.test")
        .expect("discovered");
    assert!(!summary.enabled, "an unapproved plugin must not run");
    assert!(
        summary
            .pending_approval
            .contains(&"library.read".to_owned()),
        "its required permissions wait for approval: {:?}",
        summary.pending_approval
    );
    assert!(
        summary.pending_approval.contains(&"net.hosts:*".to_owned()),
        "a `*` net host waits for approval too"
    );
    assert!(
        runtime
            .grants("permissions@zinc.test")
            .map_or(true, |g| g.capabilities.is_empty()),
        "nothing is granted without the user approving it"
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_prompt_shows_risk_groups_and_installs_only_the_ticked_ids() {
    let root = temp_root("prompt");
    let plugins = root.join("plugins");
    let cache = root.join("cache");
    let source = root.join("source");
    write_package(
        &source,
        manifest(
            "1.0.0",
            &["library.read", "library.erase"],
            &["api.crossref.org"],
        ),
    );

    let mut runtime = host(&plugins, &cache, &root.join("plugins").join("state.json"));
    let plan = runtime.plan_plugin_install(&source).expect("plan");
    assert!(
        plan.needs_approval,
        "the prompt must ask before anything runs"
    );
    assert!(
        runtime.list_plugins().is_empty(),
        "planning a package must not install it"
    );
    assert!(
        plan.default_granted.contains(&"library.read".to_owned()),
        "only the low-risk id is pre-ticked: {:?}",
        plan.default_granted
    );
    assert!(
        plan.groups.iter().any(|g| g.tier.as_str() == "high"),
        "the prompt shows a high-risk group"
    );

    // The user ticked the low-risk capability and the public host, and left the delete alone.
    let approved = vec![
        "library.read".to_string(),
        "net.hosts:api.crossref.org".to_string(),
    ];
    runtime
        .install_plugin_with_approval(&source, Some(&approved))
        .expect("install");
    let grants = runtime.grants("permissions@zinc.test").expect("grants");
    assert_eq!(grants.capabilities, vec!["library.read".to_owned()]);
    assert_eq!(grants.net_hosts, vec!["api.crossref.org".to_owned()]);
    assert!(
        !grants.capabilities.contains(&"library.erase".to_owned()),
        "an unticked permission is refused"
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn an_update_that_adds_permissions_waits_and_then_starts_once_approved() {
    let root = temp_root("upgrade");
    let plugins = root.join("plugins");
    let cache = root.join("cache");
    let state = plugins.join("state.json");
    let source = root.join("source");
    write_package(&source, manifest("1.0.0", &["library.read"], &[]));

    let mut runtime = host(&plugins, &cache, &state);
    runtime
        .install_plugin_with_approval(&source, Some(&["library.read".to_string()]))
        .expect("install");

    // The update asks for one more permission.
    write_package(
        &source,
        manifest("1.1.0", &["library.read", "library.erase"], &[]),
    );
    runtime
        .install_plugin_with_approval(&source, None)
        .expect("update");
    let summary = runtime.get_plugin("permissions@zinc.test").expect("plugin");
    assert!(
        !summary.enabled,
        "an update that adds permissions stays off"
    );
    assert_eq!(
        summary.pending_approval,
        vec!["library.erase".to_owned()],
        "the new permission waits for approval"
    );
    assert!(
        runtime.set_enabled("permissions@zinc.test", true).is_err(),
        "it cannot be switched on before its permissions are approved"
    );

    let remaining = runtime
        .approve_pending_plugin_permissions(
            "permissions@zinc.test",
            &["library.erase".to_string()],
        )
        .expect("approve");
    assert!(remaining.is_empty(), "nothing pends after approval");
    let summary = runtime.get_plugin("permissions@zinc.test").expect("plugin");
    assert!(summary.pending_approval.is_empty());
    assert!(
        runtime
            .grants("permissions@zinc.test")
            .expect("grants")
            .capabilities
            .contains(&"library.erase".to_owned()),
        "the approved permission is granted"
    );

    // A restart keeps the decision: the update no longer pends.
    let runtime = host(&plugins, &cache, &state);
    let summary = runtime.get_plugin("permissions@zinc.test").expect("plugin");
    assert!(
        summary.pending_approval.is_empty(),
        "the approval was persisted"
    );
    assert!(summary.enabled, "the plugin comes back on after a restart");

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn uninstall_deletes_the_package_data_prefs_and_secrets() {
    let root = temp_root("uninstall");
    let plugins = root.join("plugins");
    let cache = root.join("cache");
    let state = plugins.join("state.json");
    let source = root.join("source");
    write_package(&source, manifest("1.0.0", &["library.read"], &[]));

    let mut runtime = host(&plugins, &cache, &state);
    runtime
        .install_plugin_with_approval(&source, Some(&["library.read".to_string()]))
        .expect("install");
    let installed = runtime
        .get_plugin("permissions@zinc.test")
        .expect("plugin")
        .plugin_dir;
    let audiences = [ToolAudience::Chat, ToolAudience::OtherApps];
    for to in audiences {
        assert!(!runtime.offers_tools("permissions@zinc.test", to), "off at first");
    }
    runtime.offer_in_chat("permissions@zinc.test", true).expect("switch");
    runtime.offer_to_apps("permissions@zinc.test", &[]).expect("switch");
    // An update keeps the switches.
    runtime
        .install_plugin_with_approval(&source, Some(&["library.read".to_string()]))
        .expect("install again");
    assert!(audiences.iter().all(|to| runtime.offers_tools("permissions@zinc.test", *to)));

    // The plugin keeps data, preferences and secrets in the app's own folders.
    let data = plugins.join("data").join("permissions@zinc.test");
    std::fs::create_dir_all(&data).expect("data dir");
    std::fs::write(data.join("notes.json"), b"{}").expect("data file");
    let prefs = plugins.join("prefs").join("permissions@zinc.test.json");
    std::fs::create_dir_all(prefs.parent().expect("prefs parent")).expect("prefs dir");
    std::fs::write(&prefs, b"{\"api.key\":\"value\"}").expect("prefs file");
    let secrets = plugins.join("secrets");
    let mut map = std::collections::BTreeMap::new();
    map.insert("api.key".to_string(), "secret-value".to_string());
    plugin_secrets::save(&secrets, "permissions@zinc.test", &map).expect("secrets");
    let secrets_file = plugin_secrets::file_for(&secrets, "permissions@zinc.test");
    assert!(secrets_file.is_file());

    let name = runtime
        .uninstall_plugin("permissions@zinc.test")
        .expect("uninstall");
    assert_eq!(name, "Permissions Demo");
    assert!(!installed.exists(), "the package folder is deleted");
    assert!(!data.exists(), "the plugin's data is deleted");
    assert!(!prefs.exists(), "the plugin's preferences are deleted");
    assert!(!secrets_file.exists(), "the plugin's secrets are deleted");
    assert!(
        source.is_dir(),
        "the folder the user installed from is untouched"
    );

    let saved = std::fs::read_to_string(&state).unwrap_or_default();
    assert!(
        !saved.contains("permissions@zinc.test"),
        "state.json no longer lists it"
    );
    let saved = std::fs::read_to_string(plugins.join("grants.json")).unwrap_or_default();
    assert!(
        !saved.contains("permissions@zinc.test"),
        "grants.json no longer lists it"
    );
    for file in ["chat-tools.json", "mcp-exposure.json"] {
        let saved = std::fs::read_to_string(plugins.join(file)).expect(file);
        assert!(!saved.contains("permissions@zinc.test"), "{file} no longer lists it");
    }
    // Installed again, it starts with both switches off, also when a file still names it.
    std::fs::write(plugins.join("chat-tools.json"), r#"{"permissions@zinc.test":true}"#).unwrap();
    std::fs::write(plugins.join("mcp-exposure.json"), r#"{"permissions@zinc.test":{}}"#).unwrap();
    let mut runtime = host(&plugins, &cache, &state);
    runtime
        .install_plugin_with_approval(&source, Some(&["library.read".to_string()]))
        .expect("install");
    assert!(audiences.iter().all(|to| !runtime.offers_tools("permissions@zinc.test", *to)));

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_known_grant_file_keeps_its_decisions_after_a_restart() {
    let root = temp_root("persisted");
    let plugins = root.join("plugins");
    let cache = root.join("cache");
    let state = plugins.join("state.json");
    // The package already sits in the plugins folder, as an installed plugin does after a restart.
    let source = plugins.join("permissions");
    write_package(
        &source,
        manifest("1.0.0", &["library.read", "library.erase"], &[]),
    );

    // The grant file of an earlier run: `library.read` allowed, every declared id already shown.
    std::fs::create_dir_all(&plugins).expect("plugins dir");
    let mut record = GrantRecord::default();
    record.grant("library.read");
    let raw = std::fs::read_to_string(source.join("manifest.json")).expect("manifest");
    let manifest: zn_plugin_sup::PluginManifest = serde_json::from_str(&raw).expect("parse");
    record.remember_shown(&zn_plugin_sup::declared_permissions(&manifest));
    let mut map = GrantMap::new();
    map.insert("permissions@zinc.test".to_string(), record);
    save_grants_file(&plugins.join("grants.json"), &map).expect("write grants");

    let runtime = host(&plugins, &cache, &state);
    let summary = runtime.get_plugin("permissions@zinc.test").expect("plugin");
    assert!(
        summary.enabled,
        "a plugin the user already approved stays on"
    );
    assert!(summary.pending_approval.is_empty());
    let grants = runtime.grants("permissions@zinc.test").expect("grants");
    assert_eq!(
        grants.capabilities,
        vec!["library.read".to_owned()],
        "the refused permission stays refused"
    );

    let _ = std::fs::remove_dir_all(&root);
}
