//! Keeps an assistant in AI Chat off the servers of Zinc that the user added to it for use outside
//! the chat. The chat gives the assistant Zinc's tools itself and asks before each change; through
//! such a server the assistant could change the library without that question.
//!
//! Nothing here changes the user's files: what is said here counts for the one start. Other servers
//! the user added keep working.
//!
//! | How the assistant reaches Zinc | What closes it |
//! | --- | --- |
//! | It starts `zinc-gpui --mcp-stdio` | The mark AI Chat leaves in its environment (`zn_engine_ctl::assistant_command`), which that program checks. Codex does not pass it on: see below |
//! | By address, Claude Code | A denied address in the options of the session |
//! | By address or command, Codex | It lists its servers for us, and those of Zinc are turned off |
//! | By address, OpenCode | The names Zinc's guide uses are turned off (`KNOWN_AGENTS`) |
//! | By address, Antigravity, Oh My Pi and others | Nothing: they have no setting for one start |

use std::ffi::OsStr;
use std::path::Path;
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::addon::output_of;
use crate::{AgentCommand, AgentId};

/// Settings that the add-on of Codex lays over those of the user, as JSON.
const CODEX_CONFIG: &str = "CODEX_CONFIG";

/// Makes `command` start its assistant without the user's own servers of Zinc, as far as the
/// assistant allows. `zinc` holds the addresses of Zinc's local server, such as
/// `http://127.0.0.1:23120/`. Returns the `_meta` for the request that starts a session.
///
/// Can start another program (`codex mcp list`), so not for the UI thread.
pub fn without_own_zinc_servers(
    agent: Option<AgentId>,
    command: &mut AgentCommand,
    zinc: &[String],
) -> Option<Map<String, Value>> {
    match agent? {
        AgentId::ClaudeCode => {
            let denied: Vec<_> =
                zinc.iter().map(|address| json!({ "serverUrl": format!("{address}*") })).collect();
            let options = json!({ "options": { "settings": { "deniedMcpServers": denied } } });
            Some(Map::from_iter([("claudeCode".to_owned(), options)]))
        }
        AgentId::Codex => {
            let codex = command.env.get("CODEX_PATH")?;
            let path = command.env.get("PATH").map(OsStr::new);
            let list = output_of(Path::new(codex), &["mcp", "list", "--json"], path, Duration::from_secs(5))?;
            let set = match command.env.get(CODEX_CONFIG) {
                Some(set) => Some(set.clone()),
                None => std::env::var(CODEX_CONFIG).ok(),
            };
            if let Some(config) = codex_config(set.as_deref(), &list, zinc) {
                command.env.insert(CODEX_CONFIG.to_owned(), config);
            }
            None
        }
        AgentId::Antigravity | AgentId::OpenCode | AgentId::OhMyPi => None,
    }
}

/// The user's own `CODEX_CONFIG` (`set`), with the servers of Zinc from `list` turned off. `None`
/// when there is nothing to turn off, or `set` is not what the add-on can read.
///
/// Only servers from the list are named: Codex does not start a session if one is unknown to it.
fn codex_config(set: Option<&str>, list: &str, zinc: &[String]) -> Option<String> {
    let servers: Vec<Value> = serde_json::from_str(list).ok()?;
    let mut ours = servers
        .iter()
        .filter(|server| reaches_zinc(&server["transport"], zinc))
        .filter_map(|server| server["name"].as_str())
        .peekable();
    ours.peek()?;
    let mut config: Map<String, Value> = match set {
        Some(set) => serde_json::from_str(set).ok()?,
        None => Map::new(),
    };
    let table = config.entry("mcp_servers").or_insert_with(|| json!({})).as_object_mut()?;
    for name in ours {
        table.entry(name).or_insert_with(|| json!({})).as_object_mut()?.insert("enabled".to_owned(), json!(false));
    }
    serde_json::to_string(&config).ok()
}

/// Is this the address of Zinc's local server, or a command that starts Zinc as a server?
fn reaches_zinc(transport: &Value, zinc: &[String]) -> bool {
    if let Some(url) = transport["url"].as_str() {
        let url = url.to_ascii_lowercase();
        return zinc.iter().any(|address| url.starts_with(address.as_str()));
    }
    let args = transport["args"].as_array().into_iter().flatten();
    let words: Vec<String> = std::iter::once(&transport["command"])
        .chain(args)
        .filter_map(Value::as_str)
        .map(str::to_ascii_lowercase)
        .collect();
    words.iter().any(|word| word.contains("--mcp-stdio")) && words.iter().any(|word| word.contains("zinc"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zinc() -> Vec<String> {
        vec!["http://127.0.0.1:23120/".to_owned(), "http://localhost:23120/".to_owned()]
    }

    #[test]
    fn claude_code_is_denied_the_addresses_of_zinc_and_no_other_server() {
        let mut command = AgentCommand::default();
        let meta = without_own_zinc_servers(Some(AgentId::ClaudeCode), &mut command, &zinc()).unwrap();
        assert_eq!(
            Value::Object(meta),
            json!({ "claudeCode": { "options": { "settings": { "deniedMcpServers": [
                { "serverUrl": "http://127.0.0.1:23120/*" },
                { "serverUrl": "http://localhost:23120/*" },
            ] } } } })
        );
        assert!(command.env.is_empty());
    }

    #[test]
    fn codex_turns_off_the_servers_of_zinc_whatever_their_name() {
        let list = json!([
            { "name": "library", "transport": { "type": "stdio", "command": r"C:\Zinc\zinc-gpui.exe", "args": ["--mcp-stdio"] } },
            { "name": "by address", "transport": { "type": "streamable_http", "url": "http://LOCALHOST:23120/mcp" } },
            { "name": "word", "transport": { "type": "streamable_http", "url": "http://127.0.0.1:23125/mcp" } },
            { "name": "zinc", "transport": { "type": "stdio", "command": "node", "args": ["zinc-prices.js"] } },
            { "name": "far", "transport": { "type": "streamable_http", "url": "https://example.com/http://127.0.0.1:23120/mcp" } },
        ])
        .to_string();
        let off = |set: Option<&str>| {
            codex_config(set, &list, &zinc()).map(|config| serde_json::from_str::<Value>(&config).unwrap())
        };
        let servers = json!({ "library": { "enabled": false }, "by address": { "enabled": false } });
        assert_eq!(off(None), Some(json!({ "mcp_servers": servers })));

        // What the user set stays.
        let set = r#"{"model":"m","mcp_servers":{"library":{"startup_timeout_sec":9},"mine":{"url":"x"}}}"#;
        assert_eq!(
            off(Some(set)),
            Some(json!({ "model": "m", "mcp_servers": {
                "library": { "startup_timeout_sec": 9, "enabled": false },
                "by address": { "enabled": false },
                "mine": { "url": "x" },
            } }))
        );
        assert_eq!(off(Some("not json")), None);
        for nothing in ["[]", "", r#"[{"name":"other","transport":{"command":"node"}}]"#] {
            assert_eq!(codex_config(None, nothing, &zinc()), None, "{nothing}");
        }
    }
}
