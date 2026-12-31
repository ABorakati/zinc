//! The tools of plugins for AI Chat: those the user offers to it in Settings > AI.
//!
//! The broker asks the user before every use (`zn_chat_broker::plugin_tools`). It calls this from
//! its own threads, never from the UI thread, and a plugin runs without the lock of its host.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};

use zn_chat_broker::{PluginCall, PluginTool, PluginTools};
use zn_i18n::{Arg, MsgId};
use zn_wasm_runtime::{OfferedTool, PluginHostRuntime, ToolAudience};

type Host = Arc<Mutex<PluginHostRuntime>>;

#[derive(Default)]
pub(crate) struct HostTools {
    host: RwLock<Option<Host>>,
    /// Names the assistant was told, with the text that stands for the call in the chat.
    labels: Mutex<HashMap<String, String>>,
}

impl std::fmt::Debug for HostTools {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HostTools")
    }
}

impl HostTools {
    /// The plugins that run. Zinc replaces their host once while it starts.
    pub(crate) fn set_host(&self, host: &Host) {
        let mut held = self.host.write().unwrap_or_else(|e| e.into_inner());
        if !held.as_ref().is_some_and(|held| Arc::ptr_eq(held, host)) {
            *held = Some(Arc::clone(host));
        }
    }

    pub(crate) fn label(&self, name: &str) -> Option<String> {
        let labels = self.labels.lock().unwrap_or_else(|e| e.into_inner());
        labels.get(name).cloned()
    }

    fn offered(&self) -> Option<(Host, Vec<OfferedTool>)> {
        let host = self.host.read().unwrap_or_else(|e| e.into_inner()).clone()?;
        let tools = host.lock().ok()?.offered_tools(ToolAudience::Chat);
        Some((host, tools))
    }
}

fn described(tool: &OfferedTool) -> PluginTool {
    PluginTool {
        name: tool.name.clone(),
        plugin_id: tool.def.plugin_id.clone(),
        plugin_name: tool.plugin_name.clone(),
        tool: tool.def.name.clone(),
        description: tool.def.description.clone(),
        input_schema: tool.def.input_schema.clone(),
    }
}

impl PluginTools for HostTools {
    fn list(&self) -> Vec<PluginTool> {
        let tools = self.offered().map(|(_, tools)| tools).unwrap_or_default();
        self.labels.lock().unwrap_or_else(|e| e.into_inner()).extend(
            tools
                .iter()
                .map(|tool| {
                    let args = [
                        ("plugin", Arg::Text(&tool.plugin_name)),
                        ("tool", Arg::Ltr(&tool.def.name)),
                    ];
                    (tool.name.clone(), zn_i18n::tf(MsgId::AppChatPluginToolLabel, &args))
                }),
        );
        tools.iter().map(described).collect()
    }

    fn prepare(&self, name: &str) -> Option<(PluginTool, PluginCall)> {
        let (host, tools) = self.offered()?;
        let tool = tools.into_iter().find(|tool| tool.name == name)?;
        let shown = described(&tool);
        let call = move |args: &serde_json::Value| {
            PluginHostRuntime::call_tool_off_lock(&host, ToolAudience::Chat, &tool, args)
        };
        Some((shown, Box::new(call)))
    }
}
