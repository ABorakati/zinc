//! Native PDF selection popup button views. Each actual popup has its own WIT instance, not
//! the legacy item-pane action surface. Calls share the ordinary per-plugin queue.
use super::plugin_events::queue_job;
use super::*;
use crate::events::PumpSignal;
use crate::host_reader::PluginReaderHost;
use crate::host_ui::{PluginUiHost, UI_JSON_MAX_BYTES, default_ui_text};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReaderPopupAction {
    pub handler: String,
    pub node_key: Option<String>,
    pub label: String,
    pub disabled: bool,
    pub rev: u64,
}

const MAX_POPUP_ACTIONS: usize = 8;

/// Native chrome must not display control or direction overrides from guest labels.
pub fn sanitize_popup_label(label: &str) -> String {
    label
        .chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(
                    *c,
                    '\u{061c}' | '\u{200b}' | '\u{200e}' | '\u{200f}'
                        | '\u{2028}'..='\u{202e}' | '\u{2060}' | '\u{2066}'..='\u{206f}' | '\u{feff}'
                )
        })
        .collect::<String>()
        .trim()
        .to_owned()
}

fn collect_actions(
    node: &Value,
    rev: u64,
    inherited_disabled: bool,
    out: &mut Vec<ReaderPopupAction>,
) {
    if out.len() >= MAX_POPUP_ACTIONS || node.get("hidden").and_then(Value::as_bool) == Some(true) {
        return;
    }
    let disabled =
        inherited_disabled || node.get("disabled").and_then(Value::as_bool) == Some(true);
    if node.get("type").and_then(Value::as_str) == Some("button") {
        let binding = &node["on"]["press"];
        let handler = binding.as_str().or_else(|| binding["handler"].as_str());
        if let Some(handler) = handler.filter(|h| !h.is_empty()) {
            let label = sanitize_popup_label(&default_ui_text(&node["label"]));
            if !label.is_empty() {
                out.push(ReaderPopupAction {
                    handler: handler.to_owned(),
                    node_key: node["key"].as_str().map(str::to_owned),
                    label,
                    disabled,
                    rev,
                });
            }
        }
        return;
    }
    // Only ordinary layout containers are supported initially, not hidden tab/deck content
    // or interactive inputs. A popup is a small action strip, not a second item pane.
    if matches!(
        node["type"].as_str(),
        Some("box" | "grid" | "toolbar" | "group" | "section" | "card" | "scroll")
    ) {
        if let Some(children) = node["children"].as_array() {
            for child in children {
                collect_actions(child, rev, disabled, out);
            }
        }
    }
}

fn actions(tree: &WitUiTree) -> Vec<ReaderPopupAction> {
    let mut out = Vec::new();
    collect_actions(&tree.root, tree.rev, false, &mut out);
    out
}

#[derive(Default)]
struct PopupState {
    mounted: Option<std::sync::Weak<Mutex<ComponentInstanceHandle>>>,
    hidden: bool,
    pending_update: Option<Value>,
    tree: Option<WitUiTree>,
}

struct PopupInner {
    host: Arc<Mutex<PluginHostRuntime>>,
    ui: PluginUiHost,
    reader_host: PluginReaderHost,
    plugin: String,
    listener: String,
    generation: u64,
    reader: String,
    instance: u64,
    alive: AtomicBool,
    state: Mutex<PopupState>,
    signal: Arc<PumpSignal>,
}

impl PopupInner {
    fn lock(&self) -> std::sync::MutexGuard<'_, PopupState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn queue(self: &Arc<Self>, func: &'static str, context: Value) {
        // Resize/theme changes may produce many render passes while a plugin is
        // busy. Keep at most one queued, latest update for this mounted view.
        let context = if func == "update-context" {
            let mut state = self.lock();
            if state.pending_update.replace(context).is_some() {
                return;
            }
            Value::Null
        } else {
            context
        };
        let owned = self.clone();
        queue_job(
            format!("{:p}/{}", Arc::as_ptr(&self.host), self.plugin),
            move || {
                let context = if func == "update-context" {
                    let Some(latest) = owned.lock().pending_update.take() else {
                        return;
                    };
                    latest
                } else {
                    context
                };
                owned.call(func, context);
                owned.signal.raise();
            },
        );
    }

    fn allowed(&self, runtime: &PluginHostRuntime) -> bool {
        self.ui.plugin_generation(&self.plugin) == self.generation
            && runtime
            .plugins
            .get(&self.plugin)
            .is_some_and(|r| r.summary.enabled)
            && runtime
                .require_permission(&self.plugin, "reader.ui")
                .is_ok()
            && runtime
                .require_permission(&self.plugin, "reader.read")
                .is_ok()
            && runtime.contributions().iter().any(|c| {
                c.plugin_id == self.plugin
                    && c.id == self.listener
                    && c.kind == ContributionKind::ReaderButton
                    && is_pdf_selection_popup_listener(&c.metadata)
            })
    }

    fn call(&self, func: &str, context: Value) {
        let closing = func == "unmount";
        if !closing && !self.alive.load(Ordering::Acquire) {
            return;
        }
        let prep = self.host.lock().ok().and_then(|runtime| {
            if !closing && !self.allowed(&runtime) {
                return None;
            }
            let component = runtime.plugins.get(&self.plugin)?.component.clone()?;
            let engine = runtime
                .sandbox
                .get()
                .and_then(|s| s.as_ref().ok())
                .map(|s| s.engine().clone());
            Some((component, engine))
        });
        let Some((component, engine)) = prep else {
            self.lock().tree = None;
            if closing {
                self.ui.unregister_view(self.instance);
            }
            return;
        };
        if func != "mount" {
            // A plugin may have been disabled or upgraded while its old view was open.
            // Never dispatch its old instance to a replacement component.
            let mut state = self.lock();
            if !state
                .mounted
                .as_ref()
                .and_then(std::sync::Weak::upgrade)
                .is_some_and(|mounted| Arc::ptr_eq(&mounted, &component))
            {
                state.tree = None;
                if closing {
                    self.ui.unregister_view(self.instance);
                }
                return;
            }
        }
        let is_press = func == "on-event";
        let mut args = vec![json!({"$big": self.instance.to_string()})];
        if !closing {
            let Some(current) = self.reader_host.pdf_popup_context(&self.reader) else {
                return;
            };
            // Ignore a mount/update or press queued for an earlier selection.
            if current["selection"] != context["selection"] || !self.alive.load(Ordering::Acquire) {
                return;
            }
            if is_press {
                let Some(event) = context.get("event") else {
                    return;
                };
                let state = self.lock();
                if state.hidden {
                    return;
                }
                let Some(tree) = state.tree.as_ref() else {
                    return;
                };
                if !actions(tree).iter().any(|a| {
                    !a.disabled
                        && json!(a.handler) == event["handler"]
                        && json!(a.node_key) == event["nodeKey"]
                        && event["rev"]["$big"] == a.rev.to_string()
                }) {
                    return;
                }
                args.push(event.clone());
            } else {
                args.push(context["context"].clone());
            }
        }
        // Another callback may have held the component for a while. Check permission,
        // current reader selection and component identity again after obtaining its lock.
        // Never wait for the runtime lock while holding the component lock: other
        // runtime paths take them in the opposite order.
        let mut handle = loop {
            let handle = component
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let runtime = match self.host.try_lock() {
                Ok(runtime) => runtime,
                Err(std::sync::TryLockError::WouldBlock) => {
                    drop(handle);
                    drop(self.host.lock());
                    continue;
                }
                Err(std::sync::TryLockError::Poisoned(_)) => {
                    self.lock().tree = None;
                    if closing {
                        self.ui.unregister_view(self.instance);
                    }
                    return;
                }
            };
            let same_component = runtime
                .plugins
                .get(&self.plugin)
                .and_then(|r| r.component.as_ref())
                .is_some_and(|current| Arc::ptr_eq(current, &component));
            let valid = same_component
                && (closing
                    || (self.alive.load(Ordering::Acquire)
                        && self.allowed(&runtime)
                        && self
                            .reader_host
                            .pdf_popup_context(&self.reader)
                            .is_some_and(|current| current["selection"] == context["selection"])));
            drop(runtime);
            if !valid {
                self.lock().tree = None;
                if closing {
                    self.ui.unregister_view(self.instance);
                }
                return;
            }
            break handle;
        };
        if !handle.has_export("ui-events", func) {
            if closing {
                self.ui.unregister_view(self.instance);
            }
            return;
        }
        if !closing && (!self.alive.load(Ordering::Acquire) || Arc::strong_count(&component) == 1) {
            return;
        }
        let invoke = |handle: &mut ComponentInstanceHandle, func: &str, args: &[Value]| {
            self.ui.interactive(&self.plugin, || match &engine {
                Some(eng) => {
                    handle.call_export_within("ui-events", func, args, eng, UI_CALL_DEADLINE_MS)
                }
                None => handle.call_export("ui-events", func, args),
            })
        };
        if func == "mount" {
            self.lock().mounted = Some(Arc::downgrade(&component));
        }
        let response = invoke(&mut handle, func, &args);
        if closing {
            self.ui.unregister_view(self.instance);
        }
        if let Some(failure) = component_call_failure(&format!("ui-events.{func}"), &response) {
            drop(handle);
            if let Ok(mut runtime) = self.host.lock() {
                let current = runtime
                    .plugins
                    .get(&self.plugin)
                    .and_then(|r| r.component.as_ref());
                if current.is_some_and(|c| Arc::ptr_eq(c, &component)) {
                    let report = runtime.record_plugin_failure(&self.plugin, &failure);
                    runtime.defer_failures([report]);
                }
            }
            self.lock().tree = None;
            return;
        }
        if closing || !self.alive.load(Ordering::Acquire) {
            return;
        }
        let WireResult::Ok(value) = response else {
            return;
        };
        let Ok(result) = serde_json::from_value::<WitRenderResult>(value) else {
            return;
        };
        let tree = self.lock().tree.clone();
        let (updated, hidden) = resolve_render_result(tree, result, || {
            invoke(&mut handle, "resync", &args[..1])
        });
        // Drop the component lock before re-checking the runtime to avoid reversing lock order.
        drop(handle);
        let valid = self.alive.load(Ordering::Acquire)
            && self
                .reader_host
                .pdf_popup_context(&self.reader)
                .is_some_and(|current| current["selection"] == context["selection"])
            && self.host.lock().ok().is_some_and(|runtime| {
                runtime
                    .plugins
                    .get(&self.plugin)
                    .and_then(|r| r.component.as_ref())
                    .is_some_and(|current| Arc::ptr_eq(current, &component))
                    && self.allowed(&runtime)
            });
        let mut state = self.lock();
        state.tree = if valid { updated } else { None };
        if let Some(hidden) = hidden {
            state.hidden = hidden;
        }
    }
}

/// Resolve a render response, requesting a whole tree on a lost patch base.
fn resolve_render_result(
    tree: Option<WitUiTree>,
    result: WitRenderResult,
    resync: impl FnOnce() -> WireResult,
) -> (Option<WitUiTree>, Option<bool>) {
    let hidden = result.meta.and_then(|meta| meta.enabled).map(|enabled| !enabled);
    let parse_tree = |raw: String| {
        if raw.len() > UI_JSON_MAX_BYTES {
            return None;
        }
        serde_json::from_str::<WitUiTree>(&raw)
            .ok()
            .filter(|tree| tree.validate().is_ok())
    };
    let updated = match result.content {
        WitContentUpdate::Unchanged => tree,
        WitContentUpdate::Json(raw) => parse_tree(raw),
        WitContentUpdate::Patch(raw) => {
            if raw.len() > UI_JSON_MAX_BYTES {
                return (None, None);
            }
            let patched = tree.and_then(|mut tree| {
                let patch: WitPatchSet = serde_json::from_str(&raw).ok()?;
                tree.apply_patch(&patch).ok()?;
                Some(tree)
            });
            if patched.is_none() {
                // The recovered response, not the failed patch, controls visibility.
                let WireResult::Ok(value) = resync() else { return (None, None); };
                let Ok(recovered) = serde_json::from_value::<WitRenderResult>(value) else {
                    return (None, None);
                };
                let WitContentUpdate::Json(raw) = recovered.content else {
                    return (None, None);
                };
                let recovered_hidden = recovered.meta.and_then(|meta| meta.enabled).map(|enabled| !enabled);
                return (parse_tree(raw), recovered_hidden);
            }
            patched
        }
    };
    (updated, hidden)
}

/// Registration metadata is canonical WIT JSON, not a generic toolbar button.
pub(super) fn is_selection_popup_target(metadata: &Value) -> bool {
    metadata["target"]["tag"].as_str() == Some("slot")
        && metadata["target"]["val"].as_str() == Some("text-selection-popup")
}

pub fn is_pdf_selection_popup_listener(metadata: &Value) -> bool {
    is_selection_popup_target(metadata)
        && metadata["readerKinds"].as_array().is_some_and(|kinds| {
            kinds.is_empty() || kinds.iter().any(|kind| kind.as_str() == Some("pdf"))
        })
}

/// One mounted popup. Dropping it immediately makes pending presses stale, then queues unmount
/// after calls already sent to that plugin. The result signal wakes only its waiting UI task.
pub struct ReaderPopupView {
    inner: Arc<PopupInner>,
    selection: Value,
    context: Value,
}

impl ReaderPopupView {
    pub fn new(
        host: Arc<Mutex<PluginHostRuntime>>,
        ui: PluginUiHost,
        reader_host: PluginReaderHost,
        plugin: String,
        listener: String,
        generation: u64,
        reader: String,
        params: Value,
        width: f32,
    ) -> Self {
        let instance = ui.alloc_instance();
        ui.register_view(&plugin, instance);
        let inner = Arc::new(PopupInner {
            host,
            ui,
            reader_host,
            plugin,
            listener,
            generation,
            reader,
            instance,
            alive: AtomicBool::new(true),
            state: Mutex::new(PopupState::default()),
            signal: Arc::new(PumpSignal::default()),
        });
        let context = Self::view_context(&inner, &params, width);
        let selection = params["selection"].clone();
        inner.queue("mount", json!({"context": context, "selection": selection}));
        Self {
            inner,
            selection,
            context,
        }
    }

    fn view_context(inner: &PopupInner, params: &Value, width: f32) -> Value {
        let theme = inner.ui.theme_info_json();
        json!({
            "view": inner.listener,
            "surface": "popover",
            "params": params.to_string(),
            "theme": theme["mode"].as_str().unwrap_or("light"),
            "width": width,
            "height": 34.0,
            "locale": theme["locale"].as_str().unwrap_or("en-US"),
        })
    }

    pub fn belongs_to(
        &self,
        host: &Arc<Mutex<PluginHostRuntime>>,
        plugin: &str,
        listener: &str,
        generation: u64,
        params: &Value,
    ) -> bool {
        Arc::ptr_eq(&self.inner.host, host)
            && self.inner.plugin == plugin
            && self.inner.listener == listener
            && self.inner.generation == generation
            && self.selection == params["selection"]
    }

    pub fn update(&mut self, params: &Value, width: f32) {
        let context = Self::view_context(&self.inner, params, width);
        if context != self.context {
            self.context = context;
            self.inner.queue(
                "update-context",
                json!({"context": self.context, "selection": self.selection}),
            );
        }
    }

    pub fn signal(&self) -> Arc<PumpSignal> {
        self.inner.signal.clone()
    }

    pub fn plugin_id(&self) -> &str {
        &self.inner.plugin
    }

    pub fn instance(&self) -> u64 {
        self.inner.instance
    }

    pub fn actions(&self) -> Vec<ReaderPopupAction> {
        self.inner
            .state
            .try_lock()
            .ok()
            .and_then(|s| {
                if s.hidden {
                    None
                } else {
                    s.tree.as_ref().map(actions)
                }
            })
            .unwrap_or_default()
    }

    pub fn press(&self, action: &ReaderPopupAction) {
        if action.disabled {
            return;
        }
        self.inner.queue(
            "on-event",
            json!({
                "selection": self.selection,
                "event": {
                    "handler": action.handler,
                    "nodeKey": action.node_key,
                    "kind": "press",
                    "modifiers": {},
                    "payload": {"tag": "none"},
                    "rev": {"$big": action.rev.to_string()}
                }
            }),
        );
    }
}

impl Drop for ReaderPopupView {
    fn drop(&mut self) {
        self.inner.alive.store(false, Ordering::Release);
        self.inner.queue("unmount", Value::Null);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popup_actions_sanitize_and_cap_valid_buttons() {
        let mut buttons = vec![
            json!({"type":"button","label":" \u{202e}\t ", "on":{"press":"blank"}}),
            json!({"type":"button","label":" \u{2067}翻译\u{2069}\n ", "on":{"press":"translate"}}),
        ];
        for n in 0..10 {
            buttons.push(json!({"type":"button","label":format!("Button {n}"),
                "on":{"press":format!("handler-{n}")}}));
        }
        let tree = WitUiTree {
            rev: 1,
            styles: vec![],
            root: json!({"type":"box","children":buttons}),
        };
        let result = actions(&tree);
        assert_eq!(result.len(), MAX_POPUP_ACTIONS);
        assert_eq!(result[0].label, "翻译");
        assert_eq!(result[7].handler, "handler-6");
    }

    #[test]
    fn popup_render_json_budget_applies_to_full_patch_and_resync() {
        let raw = json!({"rev":1,"root":{"type":"button","label":"Translate",
            "on":{"press":"translate"}}}).to_string();
        let prior: WitUiTree = serde_json::from_str(&raw).unwrap();
        // JSON padded to over the byte budget is otherwise parseable.
        let oversized = format!("{raw}{}", " ".repeat(UI_JSON_MAX_BYTES));
        let result = |tag: &str, val: String| {
            serde_json::from_value::<WitRenderResult>(json!({
                "content":{"tag":tag,"val":val}
            })).unwrap()
        };
        let (full, _) = resolve_render_result(None, result("json", oversized.clone()), || {
            panic!("no resync for a full tree")
        });
        assert!(full.is_none());

        let patch = json!({"baseRev":1,"rev":2,"ops":[]}).to_string();
        let oversized_patch = format!("{patch}{}", " ".repeat(UI_JSON_MAX_BYTES));
        let (patched, _) = resolve_render_result(
            Some(prior.clone()),
            result("patch", oversized_patch),
            || panic!("oversized patch must not resync"),
        );
        assert!(patched.is_none());

        let stale = json!({"baseRev":0,"rev":2,"ops":[]}).to_string();
        let (resynced, _) = resolve_render_result(Some(prior), result("patch", stale), || {
            WireResult::Ok(json!({"content":{"tag":"json","val":oversized}}))
        });
        assert!(resynced.is_none());
    }

    #[test]
    fn popup_resync_uses_recovered_visibility() {
        let tree = json!({"rev": 4, "root": {"type":"button", "label":"Translate",
            "on":{"press":"translate"}}});
        for enabled in [false, true] {
            let prior: WitUiTree = serde_json::from_value(tree.clone()).unwrap();
            let result: WitRenderResult = serde_json::from_value(json!({
                "content":{"tag":"patch","val":json!({"baseRev":1,"rev":5,"ops":[]}).to_string()},
                "meta":{"enabled":!enabled}
            })).unwrap();
            let recovered = json!({"content":{"tag":"json", "val": tree.to_string()},
                "meta":{"enabled":enabled}});
            let (updated, hidden) = resolve_render_result(Some(prior), result, || {
                WireResult::Ok(recovered)
            });
            let decoded = updated.expect("full recovery tree");
            assert_eq!(decoded.rev, 4);
            assert_eq!(actions(&decoded).len(), 1);
            assert_eq!(hidden, Some(!enabled));
        }
    }

    #[test]
    fn popup_actions_honor_binding_visibility_and_disabled_ancestors() {
        let tree = WitUiTree {
            rev: 8,
            styles: vec![],
            root: json!({
                "type":"box", "children":[
                    {"type":"button","label":"Translate","key":"btn","on":{"press":{"handler":"translate"}}},
                    {"type":"button","label":"Hidden","hidden":true,"on":{"press":"hidden"}},
                    {"type":"box","disabled":true,"children":[{"type":"button","label":"Disabled","on":{"press":"disabled"}}]},
                    {"type":"button","label":"No handler"}
                ]
            }),
        };
        let result = actions(&tree);
        assert_eq!(result.len(), 2);
        assert_eq!(
            result[0],
            ReaderPopupAction {
                handler: "translate".into(),
                node_key: Some("btn".into()),
                label: "Translate".into(),
                disabled: false,
                rev: 8
            }
        );
        assert!(result[1].disabled);
    }
}
