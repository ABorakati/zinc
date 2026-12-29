//! Zinc's own tools for a chat about the whole library.
//!
//! The chat asks Zinc's local server the way an outside assistant does, so it has the same tools,
//! plugin tools included, and slow ones stay off the library's writer lane. The broker calls these
//! from its own threads, never from the UI thread.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use serde_json::{Value, json};
use zn_chat_broker::{HostError, LibraryTools, WAIT_TOOL};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const LIST_TIMEOUT: Duration = Duration::from_secs(10);
/// An import or a search for full text can take minutes.
const CALL_TIMEOUT: Duration = Duration::from_secs(600);
const MAX_ANSWER_BYTES: u64 = 32 * 1024 * 1024;
const NOT_RUNNING: &str = "Zinc's local connection is not running.";

/// Zinc's local server. No `Debug` output shows the token.
pub(crate) struct ServerTools {
    /// Address and access token.
    server: RwLock<Option<(String, String)>>,
    agent: ureq::Agent,
}

impl std::fmt::Debug for ServerTools {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ServerTools")
    }
}

impl ServerTools {
    pub(crate) fn new() -> Self {
        let config = ureq::Agent::config_builder()
            // The server is on this computer: a proxy must never see the token.
            .proxy(None)
            .max_redirects(0)
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .build();
        Self {
            server: RwLock::new(None),
            agent: config.into(),
        }
    }

    pub(crate) fn set_server(&self, server: Option<(String, String)>) {
        let mut held = self.server.write().unwrap_or_else(|e| e.into_inner());
        if *held != server {
            *held = server;
        }
    }

    fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, HostError> {
        let unavailable = || HostError::Unavailable(NOT_RUNNING.to_owned());
        let (url, token) = self
            .server
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(unavailable)?;
        let failed = |error: ureq::Error| match error {
            ureq::Error::Timeout(_) => HostError::Unavailable(
                "Zinc did not answer in time. It may still be working on this.".to_owned(),
            ),
            _ => unavailable(),
        };
        let body =
            json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }).to_string();
        let mut response = self
            .agent
            .post(format!("{url}/mcp"))
            .config()
            .timeout_global(Some(timeout))
            .build()
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {token}"))
            .send(body.as_str())
            .map_err(failed)?;
        let mut text = response
            .body_mut()
            .with_config()
            .limit(MAX_ANSWER_BYTES)
            .read_to_string()
            .map_err(failed)?;
        // An assistant sends what it reads to its provider.
        if !token.is_empty() && text.contains(&token) {
            text = text.replace(&token, "[hidden]");
        }
        let unreadable = || HostError::Internal("Zinc's answer could not be read.".to_owned());
        let mut answer: Value = serde_json::from_str(&text).map_err(|_| unreadable())?;
        if let Some(message) = answer.pointer("/error/message").and_then(Value::as_str) {
            return Err(HostError::Internal(message.to_owned()));
        }
        answer
            .get_mut("result")
            .map(Value::take)
            .ok_or_else(unreadable)
    }
}

impl LibraryTools for ServerTools {
    fn list(&self) -> Result<Vec<Value>, HostError> {
        let mut result = self.request("tools/list", json!({}), LIST_TIMEOUT)?;
        match result.get_mut("tools").map(Value::take) {
            Some(Value::Array(tools)) => Ok(tools),
            _ => Err(HostError::Internal(
                "Zinc's answer could not be read.".to_owned(),
            )),
        }
    }

    fn call(&self, name: &str, args: &Value) -> Result<Value, HostError> {
        self.request(
            "tools/call",
            json!({ "name": name, "arguments": args }),
            CALL_TIMEOUT,
        )
    }
}

/// Remembers the names of the offered tools, for the permission check and for readable labels.
#[derive(Debug)]
pub(crate) struct KnownTools {
    tools: Arc<dyn LibraryTools>,
    /// Name and title.
    titles: Mutex<HashMap<String, String>>,
}

impl KnownTools {
    pub(crate) fn new(tools: Arc<dyn LibraryTools>) -> Self {
        Self {
            tools,
            titles: Mutex::new(HashMap::new()),
        }
    }

    fn titles(&self) -> std::sync::MutexGuard<'_, HashMap<String, String>> {
        self.titles.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether `name` is a tool the chat was offered.
    pub(crate) fn contains(&self, name: &str) -> bool {
        let titles = self.titles();
        titles.contains_key(name) || (name == WAIT_TOOL && !titles.is_empty())
    }

    /// The tool's title, if it has one.
    pub(crate) fn title(&self, name: &str) -> Option<String> {
        self.titles().get(name).filter(|t| !t.is_empty()).cloned()
    }
}

impl LibraryTools for KnownTools {
    fn list(&self) -> Result<Vec<Value>, HostError> {
        let tools = self.tools.list()?;
        let text = |v: Option<&Value>| v.and_then(Value::as_str).unwrap_or_default().to_owned();
        *self.titles() = tools
            .iter()
            .map(|def| (text(def.get("name")), text(def.get("title"))))
            .filter(|(name, _)| !name.is_empty())
            .collect();
        Ok(tools)
    }

    fn call(&self, name: &str, args: &Value) -> Result<Value, HostError> {
        self.tools.call(name, args)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_has_the_tools_of_zincs_local_server_and_never_shows_the_token() {
        let mut services = zn_services::ServicesManager::new();
        services
            .start_connector(zn_services::ConnectorServerConfig {
                port: 0,
                fallback_ephemeral: true,
                retry_preferred: false,
                db_path: None,
            })
            .expect("local server");
        let url = services.connector_base_url().expect("address");
        let tools = KnownTools::new(Arc::new(ServerTools::new()));
        assert!(matches!(tools.list(), Err(HostError::Unavailable(_))));

        let server = Arc::new(ServerTools::new());
        let tools = KnownTools::new(server.clone());
        server.set_server(Some((url.clone(), services.access_token())));
        let listed = tools.list().expect("tools");
        assert!(listed.iter().any(|t| t["name"] == "search_library"));
        assert!(tools.contains("add_items"));
        assert!(tools.contains(WAIT_TOOL));
        let result = tools
            .call("list_collections", &json!({}))
            .expect("call a tool");
        assert!(result.get("content").is_some(), "{result}");

        // A refused token is in no message.
        server.set_server(Some((url, "wrong-secret-token".to_owned())));
        let refused = format!("{:?}", tools.list().unwrap_err());
        assert!(!refused.contains("wrong-secret-token"), "{refused}");
        assert_eq!(format!("{server:?}"), "ServerTools");
        services.stop_connector();
    }
}
