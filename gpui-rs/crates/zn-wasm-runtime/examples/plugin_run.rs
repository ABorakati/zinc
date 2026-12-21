//! `plugin_run`: install a built Zinc plugin into a throwaway folder, start it in the same in-process
//! runtime the app uses, and drive it over stdin/stdout (one JSON object per line).
//!
//! This is what the plugin skills' `smoke.ts` / `verify-port.ts` and `plugin-api/samples/test.ts` run
//! (through `tools/plugin-kit/src/runner.ts`). It never touches the user's plugins folder or library:
//! everything lives under `%TEMP%\zn-plugin-run-<pid>-<time>`, which is deleted on exit, and library
//! imports answer from an in-memory library.
//!
//! ```text
//! cargo run --offline --manifest-path gpui-rs/Cargo.toml -p zn-wasm-runtime --example plugin_run
//! ```
//!
//! Commands (stdin), each with an `id` that the reply repeats:
//!
//! | command | fields | reply `ok` |
//! |---|---|---|
//! | `open` | `source` (built folder, its `manifest.json`, or a `.zplugin` / `.znplugin` / `.zip` package), `stubs` (`["extend.register-menu", ...]`), `grantOptional` | the plugin id, its summary, grants, `failure` (why startup failed, or null), `trace`, `contributions` |
//! | `call` | `iface`, `fn`, `args` | `result` (`{ok, value}` or `{ok:false, error}`), `trace`, `ui` (`{ok:true}` or `{error}` when the result is a UI render result) |
//! | `import` | `iface`, `fn`, `args`, `elevate` | `ok` / `err`: calls a host import as the plugin does (`elevate` grants library and file access for this one call: seed the in-memory library) |
//! | `contributions` | | everything the plugin registered (menus, columns, sections, tools) |
//! | `shutdown` | | stops the plugin, deletes the folder, exits |
//!
//! Imports named in `stubs` (`iface.fn`, kebab-case) are answered by the client: the runner writes
//! `{"t":"stub","id":N,"plugin":..,"iface":..,"fn":..,"args":[..]}` and waits for
//! `{"t":"stub-reply","id":N,"ok":<value>}`, `{..,"err":{"tag":..,"val":..}}` (a typed error the
//! plugin sees) or `{..,"trap":"text"}` (traps the call). Every other import runs the real handler.
//! Replies are `{"t":"reply","id":N,"ok":{..}}` or `{"t":"reply","id":N,"error":"text"}`.

#[cfg(target_arch = "wasm32")]
fn main() {}

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    if let Err(err) = native::run() {
        eprintln!("plugin_run: {err:#}");
        std::process::exit(1);
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::collections::HashSet;
    use std::fs;
    use std::io::{BufRead, BufReader, Stdin, Stdout, Write};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{SystemTime, UNIX_EPOCH};

    use anyhow::{anyhow, bail, Context, Result};
    use serde_json::{json, Value};
    use zn_wasm_runtime::{
        ComponentImportError, ImportInterceptor, ImportTraceEntry, PluginHostRuntime,
        WitContentUpdate, WitPatchOp, WitPatchSet, WitRenderResult, WitUiTree,
    };

    /// The two pipes to the client. Both sit behind a mutex because a stubbed import writes a
    /// request and reads its reply from inside a running plugin call.
    struct Wire {
        out: Mutex<Stdout>,
        input: Mutex<BufReader<Stdin>>,
        next_stub: AtomicU64,
    }

    impl Wire {
        fn send(&self, value: &Value) {
            if let Ok(mut out) = self.out.lock() {
                let _ = writeln!(out, "{value}");
                let _ = out.flush();
            }
        }

        /// The next JSON line from the client; `None` when the pipe is closed.
        fn recv(&self) -> Option<Value> {
            let mut line = String::new();
            loop {
                line.clear();
                let read = self.input.lock().ok()?.read_line(&mut line).ok()?;
                if read == 0 {
                    return None;
                }
                if line.trim().is_empty() {
                    continue;
                }
                match serde_json::from_str(line.trim()) {
                    Ok(value) => return Some(value),
                    Err(err) => eprintln!("plugin_run: ignored a line that is not JSON: {err}"),
                }
            }
        }
    }

    struct Session {
        runtime: PluginHostRuntime,
        plugin_id: String,
        work_dir: PathBuf,
    }

    pub fn run() -> Result<()> {
        let wire = Arc::new(Wire {
            out: Mutex::new(std::io::stdout()),
            input: Mutex::new(BufReader::new(std::io::stdin())),
            next_stub: AtomicU64::new(1),
        });
        let mut session: Option<Session> = None;
        while let Some(msg) = wire.recv() {
            let id = msg.get("id").cloned().unwrap_or(Value::Null);
            let cmd = msg.get("cmd").and_then(Value::as_str).unwrap_or("");
            if cmd == "shutdown" {
                if let Some(s) = session.take() {
                    finish(s);
                }
                wire.send(&json!({"t": "reply", "id": id, "ok": null}));
                return Ok(());
            }
            if cmd == "open" {
                let outcome = if session.is_some() {
                    Err(anyhow!("a plugin is already open in this process"))
                } else {
                    open(&wire, &msg).map(|(opened, reply)| {
                        session = Some(opened);
                        reply
                    })
                };
                reply_with(&wire, &id, outcome);
                continue;
            }
            let outcome = match session.as_mut() {
                None => Err(anyhow!("no plugin is open: send `open` first")),
                Some(s) => match cmd {
                    "call" => call(s, &msg),
                    "import" => import(s, &msg),
                    "contributions" => {
                        serde_json::to_value(s.runtime.contributions()).map_err(|e| anyhow!("{e}"))
                    }
                    other => Err(anyhow!("unknown command `{other}`")),
                },
            };
            reply_with(&wire, &id, outcome);
        }
        if let Some(s) = session.take() {
            finish(s);
        }
        Ok(())
    }

    fn reply_with(wire: &Wire, id: &Value, outcome: Result<Value>) {
        match outcome {
            Ok(ok) => wire.send(&json!({"t": "reply", "id": id, "ok": ok})),
            Err(err) => wire.send(&json!({"t": "reply", "id": id, "error": format!("{err:#}")})),
        }
    }

    /// Stops the plugin (its `shutdown` hook runs) and deletes the scratch folder.
    fn finish(mut session: Session) {
        let _ = session.runtime.stop_plugin(&session.plugin_id);
        let _ = fs::remove_dir_all(&session.work_dir);
    }

    fn str_field<'a>(msg: &'a Value, name: &str) -> Result<&'a str> {
        msg.get(name)
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("`{name}` (a string) is required"))
    }

    fn args_field(msg: &Value) -> Vec<Value> {
        msg.get("args")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    }

    fn trace_json(entries: Vec<ImportTraceEntry>) -> Value {
        Value::Array(
            entries
                .into_iter()
                .map(|e| {
                    let mut entry = json!({
                        "plugin": e.plugin_id,
                        "iface": e.iface,
                        "fn": e.func,
                        "args": e.args,
                    });
                    match e.result {
                        Ok(value) => entry["ok"] = value,
                        Err(error) => entry["err"] = error,
                    }
                    entry
                })
                .collect(),
        )
    }

    /// Answers the imports the client stubbed: ask it over the wire, wait for the reply.
    fn interceptor(wire: Arc<Wire>, stubs: HashSet<String>) -> ImportInterceptor {
        Arc::new(
            move |plugin: &str, iface: &str, func: &str, args: &[Value]| {
                if !stubs.contains(&format!("{iface}.{func}")) {
                    return None;
                }
                let id = wire.next_stub.fetch_add(1, Ordering::Relaxed);
                wire.send(&json!({
                    "t": "stub", "id": id, "plugin": plugin, "iface": iface, "fn": func, "args": args
                }));
                loop {
                    let Some(reply) = wire.recv() else {
                        return Some(Err(ComponentImportError::Trap(
                            "the test harness closed the pipe".to_owned(),
                        )));
                    };
                    if reply.get("t").and_then(Value::as_str) != Some("stub-reply")
                        || reply.get("id").and_then(Value::as_u64) != Some(id)
                    {
                        continue;
                    }
                    return Some(if let Some(err) = reply.get("err") {
                        Err(ComponentImportError::Wit(err.clone()))
                    } else if let Some(text) = reply.get("trap").and_then(Value::as_str) {
                        Err(ComponentImportError::Trap(text.to_owned()))
                    } else {
                        Ok(reply.get("ok").cloned().unwrap_or(Value::Null))
                    });
                }
            },
        )
    }

    fn open(wire: &Arc<Wire>, msg: &Value) -> Result<(Session, Value)> {
        let source = PathBuf::from(str_field(msg, "source")?);
        let stubs: HashSet<String> = msg
            .get("stubs")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let grant_optional = msg.get("grantOptional").and_then(Value::as_bool) == Some(true);

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let work_dir =
            std::env::temp_dir().join(format!("zn-plugin-run-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&work_dir)
            .with_context(|| format!("cannot create {}", work_dir.display()))?;

        let result = (|| -> Result<(PluginHostRuntime, String, Value)> {
            // No discovery roots: the only plugin is the one installed below, into `work_dir/plugins`.
            let mut runtime = PluginHostRuntime::discover_with_options(
                &[],
                work_dir.join("cache"),
                Some(work_dir.join("plugins").join("state.json")),
            )?;
            runtime.set_import_trace(true);
            if !stubs.is_empty() {
                runtime.set_import_interceptor(Some(interceptor(wire.clone(), stubs)));
            }

            // Grant what the manifest requires, as a user who ticks every box in the install prompt.
            let plan = runtime.plan_plugin_install(&source)?;
            let summary =
                runtime.install_plugin_with_approval(&source, Some(plan.required.as_slice()))?;
            let plugin_id = summary.id.clone();

            if grant_optional {
                grant_optional_permissions(&mut runtime, &plugin_id, &summary.plugin_dir);
            }

            let mut failure = runtime
                .event_bus()
                .lock()
                .ok()
                .and_then(|bus| bus.failure(&plugin_id).map(str::to_owned));
            if failure.is_none() && runtime.failed_start_plugin_ids().contains(&plugin_id) {
                // The install swallows a start error: start again to learn why.
                failure = Some(match runtime.start_plugin(&plugin_id) {
                    Ok(_) => "the plugin did not start the first time".to_owned(),
                    Err(err) => format!("{err:#}"),
                });
            }
            if failure.is_none() && !summary.pending_approval.is_empty() {
                failure = Some(format!(
                    "permissions are still waiting for approval: {}",
                    summary.pending_approval.join(", ")
                ));
            }
            let grants = runtime
                .grants(&plugin_id)
                .map(|g| json!({ "capabilities": g.capabilities, "netHosts": g.net_hosts }));
            let reply = json!({
                "id": plugin_id,
                "summary": serde_json::to_value(runtime.get_plugin(&plugin_id))?,
                "grants": grants,
                "failure": failure,
                "trace": trace_json(runtime.take_import_trace()),
                "contributions": serde_json::to_value(runtime.contributions())?,
            });
            Ok((runtime, plugin_id, reply))
        })();

        match result {
            Ok((runtime, plugin_id, reply)) => Ok((
                Session {
                    runtime,
                    plugin_id,
                    work_dir,
                },
                reply,
            )),
            Err(err) => {
                let _ = fs::remove_dir_all(&work_dir);
                Err(err)
            }
        }
    }

    /// `optional_permissions` of the manifest, granted as if the plugin had asked with `permissions.request`.
    fn grant_optional_permissions(runtime: &mut PluginHostRuntime, id: &str, plugin_dir: &Path) {
        let Ok(raw) = fs::read_to_string(plugin_dir.join("manifest.json")) else {
            return;
        };
        let Ok(manifest) = serde_json::from_str::<Value>(&raw) else {
            return;
        };
        let caps = manifest
            .pointer("/optional_permissions/capabilities")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned);
        let hosts = manifest
            .pointer("/optional_permissions/net/hosts")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|h| format!("net.hosts:{h}"));
        for perm in caps.chain(hosts) {
            if let Err(err) = runtime.grant_permission(id, &perm) {
                eprintln!("plugin_run: could not grant optional `{perm}`: {err:#}");
            }
        }
    }

    fn call(session: &mut Session, msg: &Value) -> Result<Value> {
        let iface = str_field(msg, "iface")?;
        let func = str_field(msg, "fn")?;
        let args = args_field(msg);
        let wire_result =
            session
                .runtime
                .call_component_export(&session.plugin_id, iface, func, &args)?;
        let result = serde_json::to_value(&wire_result)?;
        let mut reply = json!({
            "result": result,
            "trace": trace_json(session.runtime.take_import_trace()),
        });
        if let Some(check) = result
            .get("value")
            .and_then(|value| check_render_result(value))
        {
            reply["ui"] = check;
        }
        Ok(reply)
    }

    /// When the value is a UI render result (`content` is `json` or `patch`), check it with the
    /// rules the app applies to a tree (node and event kinds, depth, node count); `None` for
    /// anything else. The client (`runner.ts`) adds the prop checks of `ui-tree.schema.json`.
    fn check_render_result(value: &Value) -> Option<Value> {
        let render: WitRenderResult = serde_json::from_value(value.clone()).ok()?;
        let outcome: std::result::Result<(), String> = match render.content {
            WitContentUpdate::Unchanged => return None,
            WitContentUpdate::Json(text) => serde_json::from_str::<WitUiTree>(&text)
                .map_err(|e| format!("the tree is not valid UI JSON: {e}"))
                .and_then(|tree| tree.validate()),
            WitContentUpdate::Patch(text) => serde_json::from_str::<WitPatchSet>(&text)
                .map_err(|e| format!("the patch is not valid UI JSON: {e}"))
                .and_then(|patch| {
                    // the nodes a patch brings are checked as a tree of their own
                    patch.ops.into_iter().try_for_each(|op| match op {
                        WitPatchOp::SetNode { node, .. }
                        | WitPatchOp::Replace { node, .. }
                        | WitPatchOp::Insert { node, .. } => WitUiTree {
                            rev: 0,
                            styles: Vec::new(),
                            root: node,
                        }
                        .validate(),
                        _ => Ok(()),
                    })
                }),
        };
        Some(match outcome {
            Ok(()) => json!({"ok": true}),
            Err(error) => json!({"error": error}),
        })
    }

    /// Library and file imports a plugin needs when a test seeds data for it.
    const ELEVATED: &[&str] = &[
        "library.read",
        "library.write",
        "library.fulltext.read",
        "library.fulltext.write",
        "annotations.read",
        "annotations.write",
        "attachments.read",
        "fulltext.read",
    ];

    fn import(session: &mut Session, msg: &Value) -> Result<Value> {
        let iface = str_field(msg, "iface")?;
        let func = str_field(msg, "fn")?;
        let args = args_field(msg);
        let elevate = msg.get("elevate").and_then(Value::as_bool) == Some(true);
        let before = session.runtime.grants(&session.plugin_id);
        if elevate {
            for cap in ELEVATED {
                // an id this runtime does not know is simply not granted
                let _ = session.runtime.grant_permission(&session.plugin_id, cap);
            }
        }
        let answer = session
            .runtime
            .call_host_import(&session.plugin_id, iface, func, &args);
        if elevate {
            if let Some(grants) = before {
                session.runtime.set_grants(&session.plugin_id, grants)?;
            }
        }
        Ok(match answer {
            Ok(value) => {
                json!({"ok": value, "trace": trace_json(session.runtime.take_import_trace())})
            }
            Err(ComponentImportError::Wit(err)) => {
                json!({"err": err, "trace": trace_json(session.runtime.take_import_trace())})
            }
            Err(ComponentImportError::Trap(text)) => bail!("the import trapped: {text}"),
        })
    }
}
