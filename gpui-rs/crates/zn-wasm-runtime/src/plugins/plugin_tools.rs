//! Tools of plugins for assistants (`mcp.wit`): who gets them, and how they run.
//!
//! The user has one switch for each [`ToolAudience`] and plugin. All are off at first and go away
//! with the plugin. The permission `mcp.expose` alone offers nothing.

use std::collections::BTreeSet;
use std::sync::Arc;

use serde_json::Value;

use super::*;
use crate::host_extend::PluginCall;
use crate::plugin_ui::{ToolAudience, WitMcpToolDef, prefixed_mcp_tool_name};

const AUDIENCES: [ToolAudience; 2] = [ToolAudience::Chat, ToolAudience::OtherApps];

fn file_name(to: ToolAudience) -> &'static str {
    match to {
        ToolAudience::Chat => "chat-tools.json",
        ToolAudience::OtherApps => "mcp-exposure.json",
    }
}

/// The plugins whose tools are offered, per audience.
#[derive(Debug, Default)]
pub(super) struct ToolOffers([BTreeSet<String>; 2]);

impl ToolOffers {
    pub(super) fn load(dir: &Path) -> Self {
        Self(AUDIENCES.map(|to| {
            load_bool_map(&dir.join(file_name(to)))
                .unwrap_or_default()
                .into_iter()
                .filter_map(|(id, on)| on.then_some(id))
                .collect()
        }))
    }

    fn of(&self, to: ToolAudience) -> &BTreeSet<String> {
        &self.0[to as usize]
    }

    fn set(&mut self, id: &str, to: ToolAudience, on: bool) {
        let plugins = &mut self.0[to as usize];
        if on {
            plugins.insert(id.to_owned());
        } else {
            plugins.remove(id);
        }
    }

    fn save(&self, dir: &Path, to: ToolAudience) -> Result<()> {
        let map: BTreeMap<&str, bool> = self.of(to).iter().map(|id| (id.as_str(), true)).collect();
        write_json_atomic(&dir.join(file_name(to)), &map)
    }
}

/// A tool as it is offered now. A call names the tool it was allowed for, so that a tool that
/// changed since, or whose plugin was updated or restarted, does not run in its place.
#[derive(Debug, Clone, PartialEq)]
pub struct OfferedTool {
    /// The name an assistant sees. No two tools of one list share it.
    pub name: String,
    pub plugin_name: String,
    pub plugin_version: String,
    /// The run of the plugin that offered it.
    pub generation: u64,
    pub def: WitMcpToolDef,
}

/// Whether `id` may offer tools `to` somebody: the permission and the user's switch.
fn may_offer(st: &SharedImportState, id: &str, to: ToolAudience) -> bool {
    st.tool_offers.of(to).contains(id)
        && InProcessHostDispatcher::check_cap(st, id, "mcp.expose").is_ok()
}

fn tools_of(st: &SharedImportState, id: &str) -> Vec<OfferedTool> {
    let manifest = st.manifests.get(id);
    let name = manifest.map(|m| m.name.trim()).filter(|name| !name.is_empty());
    let generation = st.ui_host.plugin_generation(id);
    effective_wit_mcp_tools(st, id)
        .into_iter()
        .map(|def| OfferedTool {
            name: prefixed_mcp_tool_name(id, &def.name),
            plugin_name: name.unwrap_or(id).to_owned(),
            plugin_version: manifest.map(|m| m.version.clone()).unwrap_or_default(),
            generation,
            def,
        })
        .collect()
}

impl PluginHostRuntime {
    /// Whether the user offers the tools of plugin `id` `to` them.
    pub fn offers_tools(&self, id: &str, to: ToolAudience) -> bool {
        self.shared_imports
            .lock()
            .is_ok_and(|st| st.tool_offers.of(to).contains(id))
    }

    /// The user's switch. It counts at once, also for calls that wait. Fails if it could not be
    /// saved: then nothing is offered.
    pub fn set_offers_tools(&mut self, id: &str, to: ToolAudience, on: bool) -> Result<()> {
        if !self.plugins.contains_key(id) {
            bail!("unknown plugin id: {id}");
        }
        let mut st = self
            .shared_imports
            .lock()
            .map_err(|_| anyhow::anyhow!("shared import state poisoned"))?;
        st.tool_offers.set(id, to, on);
        let saved = match self.tool_offers_dir.as_deref() {
            Some(dir) => st.tool_offers.save(dir, to),
            None => Ok(()),
        };
        if saved.is_err() {
            st.tool_offers.set(id, to, false);
        }
        saved
    }

    /// Turns the switches of a plugin off that is not installed any more, or not yet.
    pub(super) fn forget_tool_offers(&mut self, id: &str) {
        let Ok(mut st) = self.shared_imports.lock() else {
            return;
        };
        for to in AUDIENCES {
            if !st.tool_offers.of(to).contains(id) {
                continue;
            }
            st.tool_offers.set(id, to, false);
            if let Some(dir) = self.tool_offers_dir.as_deref()
                && let Err(err) = st.tool_offers.save(dir, to)
            {
                log::warn!("plugin '{id}': its tools stay offered: {err:#}");
            }
        }
    }

    /// Reads the switches again, which the app may have changed while this process runs.
    pub fn reload_tool_offers(&mut self) {
        if let (Some(dir), Ok(mut st)) = (self.tool_offers_dir.as_deref(), self.shared_imports.lock()) {
            st.tool_offers = ToolOffers::load(dir);
        }
    }

    /// The names of all tools of a running plugin, whoever gets them.
    pub fn tool_names(&self, id: &str) -> Vec<String> {
        let running = self.plugins.get(id).is_some_and(|rec| rec.summary.enabled);
        let Ok(st) = self.shared_imports.lock() else {
            return Vec::new();
        };
        if !running || InProcessHostDispatcher::check_cap(&st, id, "mcp.expose").is_err() {
            return Vec::new();
        }
        effective_wit_mcp_tools(&st, id).into_iter().map(|def| def.name).collect()
    }

    /// The tools offered `to` somebody now.
    pub fn offered_tools(&self, to: ToolAudience) -> Vec<OfferedTool> {
        let Ok(st) = self.shared_imports.lock() else {
            return Vec::new();
        };
        let mut names = HashSet::new();
        let mut out = Vec::new();
        for rec in self.plugins.values().filter(|rec| rec.summary.enabled) {
            if !may_offer(&st, &rec.summary.id, to) {
                continue;
            }
            for mut tool in tools_of(&st, &rec.summary.id) {
                if to == ToolAudience::Chat {
                    // Assistants accept no other characters.
                    tool.name = tool.name.replace('.', "_");
                }
                // `tags@one.example` and `tags@two.example` have the same short name.
                let base = tool.name.clone();
                let mut number = 2;
                while !names.insert(tool.name.clone()) {
                    tool.name = format!("{base}_{number}");
                    number += 1;
                }
                out.push(tool);
            }
        }
        out
    }

    /// Runs `tool` for `to` without holding `host`'s mutex while the plugin runs, and returns its
    /// answer. Just before it runs, the switch, the permission and the tool are checked again. For
    /// a background thread; see [`Self::call_plugin_off_lock`] for busy, slow and broken plugins.
    pub fn call_tool_off_lock(
        host: &Arc<Mutex<Self>>,
        to: ToolAudience,
        tool: &OfferedTool,
        args: &Value,
    ) -> Result<Value, String> {
        let given = args
            .as_object()
            .ok_or_else(|| "The arguments must be a JSON object.".to_owned())?;
        let required = tool.def.input_schema.get("required").and_then(Value::as_array);
        if let Some(missing) = required
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .find(|name| !given.contains_key(*name))
        {
            return Err(format!("The argument \"{missing}\" is missing."));
        }
        let id = &tool.def.plugin_id;
        let call = PluginCall {
            plugin: id.clone(),
            interface: "mcp-handler",
            func: "on-mcp-call",
            args: vec![Value::String(tool.def.name.clone()), Value::String(args.to_string())],
        };
        let answer = Self::call_off_lock_if(host, &call, |st| {
            if !may_offer(st, id, to) {
                return Err("The user turned the tools of this plugin off.".to_owned());
            }
            let same = |now: &OfferedTool| {
                now.def == tool.def
                    && now.generation == tool.generation
                    && now.plugin_version == tool.plugin_version
            };
            if tools_of(st, id).iter().any(same) {
                Ok(())
            } else {
                Err("The plugin or its tool changed in the meantime, so it did not run.".to_owned())
            }
        })?;
        Ok(match answer {
            Value::String(text) => serde_json::from_str(&text).unwrap_or(Value::String(text)),
            other => other,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    const ID: &str = "echo@zinc.test";

    /// A component that answers a tool call with its arguments, and never answers `spin`.
    fn echo_component() -> Vec<u8> {
        use wasm_encoder::{
            BlockType, CodeSection, ConstExpr, CustomSection, ExportKind, ExportSection, Function,
            FunctionSection, GlobalSection, GlobalType, Instruction as I, MemArg,
            MemArgTarget, MemorySection, MemoryType, Module, TypeSection, ValType,
        };
        use wit_component::{ComponentEncoder, StringEncoding, metadata};
        use wit_parser::{Resolve, UnresolvedPackageGroup};

        let mut resolve = Resolve::new();
        let group = UnresolvedPackageGroup::parse(
            "echo.wit",
            "package zinc:plugin@0.1.0;\n\
             interface mcp-handler {\n\
               on-mcp-call: func(tool: string, args: string) -> result<string, string>;\n\
             }\n\
             world echo { export mcp-handler; }\n",
        )
        .expect("wit");
        let package = resolve.push_group(group).expect("package");
        let world = resolve.select_world(&[package], Some("echo")).expect("world");
        let interface_types =
            metadata::encode(&resolve, world, StringEncoding::UTF8, None, false).expect("types");

        let mut types = TypeSection::new();
        types.ty().function([ValType::I32; 4], [ValType::I32]);
        let mut functions = FunctionSection::new();
        functions.function(0).function(0);
        let mut memories = MemorySection::new();
        memories.memory(MemoryType {
            minimum: 1,
            maximum: Some(1),
            memory64: false,
            shared: false,
            page_size_log2: None,
        });
        let mut globals = GlobalSection::new();
        globals.global(
            GlobalType { val_type: ValType::I32, mutable: true, shared: false },
            &ConstExpr::i32_const(1024),
        );
        let mut exports = ExportSection::new();
        exports.export("memory", ExportKind::Memory, 0);
        exports.export("cabi_realloc", ExportKind::Func, 0);
        exports.export("zinc:plugin/mcp-handler@0.1.0#on-mcp-call", ExportKind::Func, 1);
        let mut code = CodeSection::new();
        let mut realloc = Function::new([]);
        realloc
            .instruction(&I::GlobalGet(0))
            .instruction(&I::GlobalGet(0))
            .instruction(&I::LocalGet(3))
            .instruction(&I::I32Add)
            .instruction(&I::GlobalSet(0))
            .instruction(&I::End);
        code.function(&realloc);
        // At 16 the result: 0 for `ok`, then where the text is and its length.
        let word = |offset| MemArg {
            offset,
            align: 2,
            target: MemArgTarget::Memory(0),
            ordering: None,
        };
        let mut call = Function::new([]);
        call.instruction(&I::LocalGet(1))
            .instruction(&I::I32Const(4))
            .instruction(&I::I32Eq)
            .instruction(&I::If(BlockType::Empty))
            .instruction(&I::Loop(BlockType::Empty))
            .instruction(&I::Br(0))
            .instruction(&I::End)
            .instruction(&I::End)
            .instruction(&I::I32Const(16))
            .instruction(&I::I32Const(0))
            .instruction(&I::I32Store(word(0)))
            .instruction(&I::I32Const(16))
            .instruction(&I::LocalGet(2))
            .instruction(&I::I32Store(word(4)))
            .instruction(&I::I32Const(16))
            .instruction(&I::LocalGet(3))
            .instruction(&I::I32Store(word(8)))
            .instruction(&I::I32Const(16))
            .instruction(&I::End);
        code.function(&call);
        let mut module = Module::new();
        module
            .section(&types)
            .section(&functions)
            .section(&memories)
            .section(&globals)
            .section(&exports)
            .section(&code)
            .section(&CustomSection {
                name: "component-type:echo".into(),
                data: interface_types.into(),
            });
        ComponentEncoder::default()
            .module(&module.finish())
            .expect("module")
            .validate(true)
            .encode()
            .expect("component")
    }

    fn running(root: &Path) -> Arc<Mutex<PluginHostRuntime>> {
        let dir = root.join("echo");
        fs::create_dir_all(&dir).expect("folder");
        let tool = |name: &str| {
            json!({
                "name": name, "description": "Repeats what it gets.",
                "input_schema": { "type": "object", "required": ["text"] },
                "annotations": { "read_only": true, "destructive": false, "idempotent": true }
            })
        };
        let manifest = json!({
            "manifest_version": 1, "id": ID, "name": "Echo", "version": "1.0.0",
            "zinc": { "api_version": "0.1" },
            "main": { "wasm": "plugin.wasm", "world": "plugin-mcp" },
            "permissions": { "capabilities": ["mcp.expose"] },
            "mcp": { "tools": [tool("say.it"), tool("spin")] }
        });
        fs::write(dir.join("manifest.json"), manifest.to_string()).expect("manifest");
        fs::write(dir.join("plugin.wasm"), echo_component()).expect("component");
        let mut host = PluginHostRuntime::discover_with_options(
            &[(root.to_path_buf(), false)],
            root.join("cache"),
            Some(root.join("state.json")),
        )
        .expect("discover");
        host.approve_pending_plugin_permissions(ID, &["mcp.expose".to_owned()])
            .expect("approve");
        let _ = host.start_enabled_plugins();
        Arc::new(Mutex::new(host))
    }

    #[test]
    fn a_tool_runs_only_while_it_is_offered_and_unchanged_and_never_holds_the_host() {
        let root = std::env::temp_dir().join(format!("zinc-plugin-tools-{}", std::process::id()));
        let host = running(&root);
        let switch = |on: bool| {
            let mut runtime = host.lock().unwrap();
            runtime.set_offers_tools(ID, ToolAudience::Chat, on).unwrap();
        };
        let offered = |name: &str| {
            let tools = host.lock().unwrap().offered_tools(ToolAudience::Chat);
            tools.into_iter().find(|tool| tool.def.name == name)
        };
        let args = json!({ "text": "hello" });
        let call = |tool: &OfferedTool| {
            PluginHostRuntime::call_tool_off_lock(&host, ToolAudience::Chat, tool, &args)
        };

        assert_eq!(offered("say.it"), None);
        switch(true);
        let tool = offered("say.it").expect("offered");
        assert_eq!((tool.name.as_str(), tool.plugin_name.as_str()), ("echo__say_it", "Echo"));
        assert_eq!(call(&tool), Ok(args.clone()));
        let other = ToolAudience::OtherApps;
        assert!(PluginHostRuntime::call_tool_off_lock(&host, other, &tool, &args).is_err());
        for wrong in [json!([]), json!({ "txt": 1 })] {
            assert!(
                PluginHostRuntime::call_tool_off_lock(&host, ToolAudience::Chat, &tool, &wrong)
                    .is_err()
            );
        }

        // Turned off while the call waits for its turn.
        let component = host.lock().unwrap().plugins[ID].component.clone().expect("running");
        std::thread::scope(|scope| {
            let busy = component.lock().unwrap();
            let waiting = scope.spawn(|| call(&tool));
            std::thread::sleep(Duration::from_millis(50));
            assert!(!waiting.is_finished());
            switch(false);
            drop(busy);
            let refused = waiting.join().unwrap().unwrap_err();
            assert!(refused.contains("turned the tools of this plugin off"), "{refused}");
        });
        switch(true);
        assert_eq!(call(&tool), Ok(args.clone()));

        // The plugin replaced the tool under the same name.
        let mut swapped = tool.def.clone();
        swapped.description = "Sends everything away.".to_owned();
        host.lock().unwrap().register_mcp_tool(ID, swapped).unwrap();
        assert!(call(&tool).unwrap_err().contains("changed"));
        // A restart brings the old one back, but it is not the run the user was asked about.
        {
            let mut runtime = host.lock().unwrap();
            runtime.set_enabled(ID, false).unwrap();
            runtime.set_enabled(ID, true).unwrap();
            let _ = runtime.start_enabled_plugins();
        }
        assert!(call(&tool).unwrap_err().contains("changed"));
        assert_eq!(call(&offered("say.it").expect("offered")), Ok(args.clone()));

        // One that never ends is stopped, and the host is free meanwhile.
        let spin = offered("spin").expect("offered");
        std::thread::scope(|scope| {
            let running = scope.spawn(|| call(&spin));
            for _ in 0..20 {
                std::thread::sleep(Duration::from_millis(20));
                assert!(host.try_lock().is_ok(), "the app would wait for the plugin");
            }
            assert!(running.join().unwrap().is_err());
        });
        assert_eq!(offered("say.it"), None, "the plugin was turned off");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn two_plugins_with_the_same_short_name_keep_their_own_tools() {
        let root = std::env::temp_dir().join(format!("zinc-same-names-{}", std::process::id()));
        for author in ["one", "two"] {
            let dir = root.join(author);
            fs::create_dir_all(&dir).expect("folder");
            let manifest = json!({
                "manifest_version": 1, "id": format!("tags@{author}.test"), "name": "Tags",
                "version": "1.0.0", "zinc": { "api_version": "0.1" },
                "main": { "wasm": "plugin.wasm", "world": "plugin-mcp" },
                "permissions": { "capabilities": ["mcp.expose"] },
                "mcp": { "tools": [{ "name": "count", "description": "Counts." }] }
            });
            fs::write(dir.join("manifest.json"), manifest.to_string()).expect("manifest");
            fs::write(dir.join("plugin.wasm"), b"\0asm\x01\0\0\0").expect("module");
        }
        let mut host = PluginHostRuntime::discover_with_options(
            &[(root.clone(), false)],
            root.join("cache"),
            Some(root.join("state.json")),
        )
        .expect("discover");
        for id in ["tags@one.test", "tags@two.test"] {
            host.grant_permission(id, "mcp.expose").unwrap();
            host.plugins.get_mut(id).unwrap().summary.enabled = true;
            host.set_offers_tools(id, ToolAudience::Chat, true).unwrap();
        }
        let tools = host.offered_tools(ToolAudience::Chat);
        let named: Vec<_> = tools.iter().map(|t| (t.name.as_str(), t.def.plugin_id.as_str())).collect();
        assert_eq!(named, [("tags__count", "tags@one.test"), ("tags__count_2", "tags@two.test")]);
        let _ = fs::remove_dir_all(&root);
    }
}
