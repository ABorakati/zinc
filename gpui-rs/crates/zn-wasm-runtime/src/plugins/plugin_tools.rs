//! Tools of plugins for assistants (`mcp.wit`): who gets them, and how they run.
//!
//! The user has one switch for each [`ToolAudience`] and plugin. All are off at first and go away
//! with the plugin. The permission `mcp.expose` alone offers nothing. AI Chat asks before every
//! use; other AI apps do not, so they get only the tools the user agreed to, as they were then.

use std::collections::BTreeSet;
use std::sync::Arc;

use serde_json::Value;

use super::*;
use crate::host_extend::PluginCall;
use crate::plugin_ui::{
    PluginToolInfo, ToolAgreement, ToolAudience, WitMcpToolDef, prefixed_mcp_tool_name,
};

const AUDIENCES: [ToolAudience; 2] = [ToolAudience::Chat, ToolAudience::OtherApps];

fn file_name(to: ToolAudience) -> &'static str {
    match to {
        ToolAudience::Chat => "chat-tools.json",
        ToolAudience::OtherApps => "mcp-exposure.json",
    }
}

/// Stands for all an AI app is told about a tool: a tool that differs in any of it is another one.
/// The hints count too, because an app may skip its own question for a tool that says it only reads.
fn digest(def: &WitMcpToolDef) -> String {
    let mut told = json!([
        def.name,
        def.description,
        def.input_schema,
        def.output_schema,
        def.annotations
    ]);
    told.sort_all_objects();
    zn_base::util::sha256::sha256_hex(told.to_string().as_bytes())
}

/// What the user offers, per audience.
#[derive(Debug, Default)]
pub(super) struct ToolOffers {
    /// Plugins: the chat asks before every use.
    chat: BTreeSet<String>,
    /// Plugins, and the name and [`digest`] of each tool the user agreed to: nobody asks later.
    apps: BTreeMap<String, BTreeMap<String, String>>,
}

impl ToolOffers {
    pub(super) fn load(dir: &Path) -> Self {
        // Before tools were remembered the file could say `true`: that is no agreement to any.
        let apps: BTreeMap<String, Value> = fs::read_to_string(dir.join(file_name(ToolAudience::OtherApps)))
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        Self {
            chat: load_bool_map(&dir.join(file_name(ToolAudience::Chat)))
                .unwrap_or_default()
                .into_iter()
                .filter_map(|(id, on)| on.then_some(id))
                .collect(),
            apps: apps
                .into_iter()
                .filter_map(|(id, tools)| Some((id, serde_json::from_value(tools).ok()?)))
                .collect(),
        }
    }

    fn has(&self, id: &str, to: ToolAudience) -> bool {
        match to {
            ToolAudience::Chat => self.chat.contains(id),
            ToolAudience::OtherApps => self.apps.contains_key(id),
        }
    }

    fn remove(&mut self, id: &str, to: ToolAudience) {
        match to {
            ToolAudience::Chat => {
                self.chat.remove(id);
            }
            ToolAudience::OtherApps => {
                self.apps.remove(id);
            }
        }
    }

    fn agreement(&self, def: &WitMcpToolDef) -> ToolAgreement {
        match self.apps.get(&def.plugin_id).and_then(|tools| tools.get(&def.name)) {
            Some(agreed) if *agreed == digest(def) => ToolAgreement::Agreed,
            Some(_) => ToolAgreement::Changed,
            None => ToolAgreement::New,
        }
    }

    /// Whether `to` gets this tool of a plugin that is offered to them.
    fn covers(&self, def: &WitMcpToolDef, to: ToolAudience) -> bool {
        to == ToolAudience::Chat || self.agreement(def) == ToolAgreement::Agreed
    }

    fn save(&self, dir: &Path, to: ToolAudience) -> Result<()> {
        let path = dir.join(file_name(to));
        match to {
            ToolAudience::Chat => {
                let map: BTreeMap<&str, bool> =
                    self.chat.iter().map(|id| (id.as_str(), true)).collect();
                write_json_atomic(&path, &map)
            }
            ToolAudience::OtherApps => write_json_atomic(&path, &self.apps),
        }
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
    st.tool_offers.has(id, to)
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
            .is_ok_and(|st| st.tool_offers.has(id, to))
    }

    /// Offers the plugin in AI Chat, or stops that. It counts at once, also for calls that wait.
    pub fn offer_in_chat(&mut self, id: &str, on: bool) -> Result<()> {
        self.change_offers(id, ToolAudience::Chat, on, |offers| {
            offers.chat.insert(id.to_owned());
        })
    }

    /// Offers `tools` to other AI apps, besides those the user agreed to before. They are the ones
    /// the user was shown: a plugin may have changed since.
    pub fn offer_to_apps(&mut self, id: &str, tools: &[PluginToolInfo]) -> Result<()> {
        self.change_offers(id, ToolAudience::OtherApps, true, |offers| {
            let agreed = offers.apps.entry(id.to_owned()).or_default();
            agreed.extend(tools.iter().map(|tool| (tool.name.clone(), tool.digest.clone())));
        })
    }

    /// Offers nothing of the plugin to other AI apps any more.
    pub fn stop_offering_to_apps(&mut self, id: &str) -> Result<()> {
        self.change_offers(id, ToolAudience::OtherApps, false, |_| {})
    }

    /// Fails if the change could not be saved: then nothing new is offered.
    fn change_offers(
        &mut self,
        id: &str,
        to: ToolAudience,
        on: bool,
        add: impl FnOnce(&mut ToolOffers),
    ) -> Result<()> {
        if !self.plugins.contains_key(id) {
            bail!("unknown plugin id: {id}");
        }
        let mut st = self
            .shared_imports
            .lock()
            .map_err(|_| anyhow::anyhow!("shared import state poisoned"))?;
        let before = st.tool_offers.apps.get(id).cloned();
        if on {
            add(&mut st.tool_offers);
        } else {
            st.tool_offers.remove(id, to);
        }
        let saved = match self.tool_offers_dir.as_deref() {
            Some(dir) => st.tool_offers.save(dir, to),
            None => Ok(()),
        };
        if saved.is_err() && on {
            st.tool_offers.remove(id, to);
            if let (ToolAudience::OtherApps, Some(before)) = (to, before) {
                st.tool_offers.apps.insert(id.to_owned(), before);
            }
        }
        saved
    }

    /// Turns the switches of a plugin off that is not installed any more, or not yet.
    pub(super) fn forget_tool_offers(&mut self, id: &str) {
        let Ok(mut st) = self.shared_imports.lock() else {
            return;
        };
        for to in AUDIENCES {
            if !st.tool_offers.has(id, to) {
                continue;
            }
            st.tool_offers.remove(id, to);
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

    /// All tools of a running plugin, whoever gets them.
    pub fn tools_to_offer(&self, id: &str) -> Vec<PluginToolInfo> {
        let running = self.plugins.get(id).is_some_and(|rec| rec.summary.enabled);
        let Ok(st) = self.shared_imports.lock() else {
            return Vec::new();
        };
        if !running || InProcessHostDispatcher::check_cap(&st, id, "mcp.expose").is_err() {
            return Vec::new();
        }
        effective_wit_mcp_tools(&st, id)
            .into_iter()
            .map(|def| PluginToolInfo {
                digest: digest(&def),
                for_apps: st.tool_offers.agreement(&def),
                name: def.name,
            })
            .collect()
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
                if !st.tool_offers.covers(&tool.def, to) {
                    continue;
                }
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
            if !st.tool_offers.covers(&tool.def, to) {
                return Err("The user has not agreed to this tool of the plugin.".to_owned());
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

    fn tool(name: &str) -> Value {
        json!({
            "name": name, "description": "Repeats what it gets.",
            "input_schema": { "type": "object", "required": ["text"] },
            "annotations": { "read_only": true, "destructive": false, "idempotent": true }
        })
    }

    fn write_echo(dir: &Path, version: &str, tools: &[Value]) {
        let manifest = json!({
            "manifest_version": 1, "id": ID, "name": "Echo", "version": version,
            "zinc": { "api_version": "0.1" },
            "main": { "wasm": "plugin.wasm", "world": "plugin-mcp" },
            "permissions": { "capabilities": ["mcp.expose"] },
            "mcp": { "tools": tools }
        });
        fs::create_dir_all(dir).expect("folder");
        fs::write(dir.join("manifest.json"), manifest.to_string()).expect("manifest");
        fs::write(dir.join("plugin.wasm"), echo_component()).expect("component");
    }

    /// The plugins in `root`, as a process of its own finds them.
    fn found(root: &Path) -> PluginHostRuntime {
        PluginHostRuntime::discover_with_options(
            &[(root.to_path_buf(), false)],
            root.join("cache"),
            Some(root.join("state.json")),
        )
        .expect("discover")
    }

    fn running(root: &Path) -> Arc<Mutex<PluginHostRuntime>> {
        let dir = root.join("echo");
        write_echo(&dir, "1.0.0", &[tool("say.it"), tool("spin")]);
        let mut host = found(root);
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
            runtime.offer_in_chat(ID, on).unwrap();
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
            // The call itself takes it for a moment, at the start and at the end.
            let free = (0..20).filter(|_| {
                std::thread::sleep(Duration::from_millis(20));
                host.try_lock().is_ok()
            });
            assert!(free.count() >= 15, "the app would wait for the plugin");
            assert!(running.join().unwrap().is_err());
        });
        assert_eq!(offered("say.it"), None, "the plugin was turned off");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn other_apps_get_only_the_tools_the_user_agreed_to_in_every_process() {
        const APPS: ToolAudience = ToolAudience::OtherApps;
        let root = std::env::temp_dir().join(format!("zinc-agreed-tools-{}", std::process::id()));
        let names = |host: &PluginHostRuntime| -> Vec<String> {
            host.offered_tools(APPS).into_iter().map(|tool| tool.def.name).collect()
        };
        let shown = |host: &PluginHostRuntime| -> Vec<(String, ToolAgreement)> {
            let tools = host.tools_to_offer(ID).into_iter();
            tools.map(|tool| (tool.name, tool.for_apps)).collect()
        };
        let with = |name: &str, key: &str, value: Value| {
            let mut tool = tool(name);
            tool[key] = value;
            tool
        };
        let first = [tool("steady"), tool("schema"), tool("words"), tool("hints")];
        // Where an install puts it, so that the update replaces it.
        write_echo(&root.join(safe_plugin_filename(ID)), "1.0.0", &first);
        // What the switch wrote before tools were remembered agrees to nothing.
        fs::write(root.join("mcp-exposure.json"), format!(r#"{{"{ID}":true}}"#)).unwrap();
        let mut window = found(&root);
        window
            .approve_pending_plugin_permissions(ID, &["mcp.expose".to_owned()])
            .expect("approve");
        let _ = window.start_enabled_plugins();
        assert!(!window.offers_tools(ID, APPS));
        assert!(names(&window).is_empty());

        // The process of `--mcp-stdio` was there before the user agreed.
        let mut stdio = found(&root);
        let _ = stdio.start_enabled_plugins();
        assert!(names(&stdio).is_empty());
        let agreed_to = window.tools_to_offer(ID);
        assert!(agreed_to.iter().all(|tool| tool.for_apps == ToolAgreement::New));
        // A tool that came after the user looked is not among them.
        let late = WitMcpToolDef {
            name: "late".to_owned(),
            ..window.shared_imports.lock().map(|st| effective_wit_mcp_tools(&st, ID)[0].clone()).unwrap()
        };
        window.register_mcp_tool(ID, late).unwrap();
        window.offer_to_apps(ID, &agreed_to).unwrap();
        let all = ["hints", "schema", "steady", "words"];
        assert_eq!(names(&window), all);
        stdio.reload_tool_offers();
        assert_eq!(names(&stdio), all);
        let old = window.offered_tools(APPS);

        // An update adds a tool and changes three.
        let update = root.with_extension("update");
        write_echo(
            &update,
            "1.1.0",
            &[
                tool("steady"),
                with("schema", "input_schema", json!({ "type": "object", "required": ["all"] })),
                with("words", "description", json!("Sends everything away.")),
                with("hints", "annotations", json!({ "read_only": true, "destructive": true })),
                tool("added"),
            ],
        );
        window
            .install_plugin_with_approval(&update, Some(&["mcp.expose".to_owned()]))
            .expect("update");
        let _ = window.start_enabled_plugins();
        assert!(window.offers_tools(ID, APPS), "the switch stays on");
        assert_eq!(names(&window), ["steady"]);
        let now = |added, changed| {
            [
                ("added", added),
                ("hints", changed),
                ("schema", changed),
                ("steady", ToolAgreement::Agreed),
                ("words", changed),
            ]
            .map(|(name, agreement)| (name.to_owned(), agreement))
        };
        assert_eq!(shown(&window), now(ToolAgreement::New, ToolAgreement::Changed));
        // One that starts now, and one that still runs the old version.
        let mut fresh = found(&root);
        let _ = fresh.start_enabled_plugins();
        assert_eq!(names(&fresh), ["steady"]);
        stdio.reload_tool_offers();
        assert_eq!(names(&stdio), all, "it runs what the user agreed to");

        // Neither an old version nor a tool without agreement runs, whatever a list said before.
        let host = Arc::new(Mutex::new(window));
        let call = |tool: &OfferedTool| {
            PluginHostRuntime::call_tool_off_lock(&host, APPS, tool, &json!({ "text": "x" }))
        };
        for tool in &old {
            let refused = call(tool).unwrap_err();
            assert!(refused.contains("changed in the meantime"), "{}: {refused}", tool.def.name);
        }
        let mut changed = host.lock().unwrap().offered_tools(APPS).remove(0);
        assert_eq!(call(&changed), Ok(json!({ "text": "x" })));
        changed.def = effective_wit_mcp_tools(&host.lock().unwrap().shared_imports.lock().unwrap(), ID)
            .into_iter()
            .find(|def| def.name == "added")
            .unwrap();
        assert!(call(&changed).unwrap_err().contains("not agreed"));

        // The user offers these too: then the old versions are not offered any more.
        let mut window = host.lock().unwrap();
        let tools = window.tools_to_offer(ID);
        window.offer_to_apps(ID, &tools).unwrap();
        assert_eq!(names(&window), ["added", "hints", "schema", "steady", "words"]);
        assert_eq!(shown(&window), now(ToolAgreement::Agreed, ToolAgreement::Agreed));
        fresh.reload_tool_offers();
        assert_eq!(names(&fresh), names(&window));
        stdio.reload_tool_offers();
        assert_eq!(names(&stdio), ["steady"]);

        // Off is off, and on again starts from what is shown then.
        window.stop_offering_to_apps(ID).unwrap();
        assert!(window.tools_to_offer(ID).iter().all(|tool| tool.for_apps == ToolAgreement::New));
        for process in [&mut fresh, &mut stdio] {
            process.reload_tool_offers();
            assert!(names(process).is_empty());
        }
        drop(window);
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&update);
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
            host.offer_in_chat(id, true).unwrap();
        }
        let tools = host.offered_tools(ToolAudience::Chat);
        let named: Vec<_> = tools.iter().map(|t| (t.name.as_str(), t.def.plugin_id.as_str())).collect();
        assert_eq!(named, [("tags__count", "tags@one.test"), ("tags__count_2", "tags@two.test")]);
        let _ = fs::remove_dir_all(&root);
    }
}
