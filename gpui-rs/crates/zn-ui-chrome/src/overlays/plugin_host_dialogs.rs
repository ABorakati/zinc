//! What plugins put on screen besides toasts: `ui.open-dialog` content, `ui.alert`, `ui.confirm`, `ui.prompt`
//! and `ui.popup-menu`.
//!
//! The state lives in the plugin UI host; this view draws its [`UiSurface`] and reports what the user did. Calls
//! into the plugin run off the UI thread (`AppState::deliver_plugin_ui`), so nothing here waits for one.

use std::collections::HashMap;

use gpui::{
    div, point, px, rgba, AnyElement, App, AppContext, Context, Entity, FocusHandle, Focusable,
    FontWeight, InteractiveElement, IntoElement, MouseButton, ParentElement, Pixels, Point, Render,
    SharedString, StatefulInteractiveElement, Styled, Subscription, Window,
};
use serde_json::{json, Value};
use zn_ui_state::backend::plugin_host_ui::{
    default_ui_text, initial_value, ButtonRole, FormValue, InstanceId, MenuAnchor, MenuEntry,
    MenuItemKind, OpenDialogView, PluginUiHost, RequestId, Tone, UiAction, UiAnswer, UiDelivery,
    UiSurface, WitUiEvent,
};
use zn_ui_state::AppState;
use zn_ui_theme::{
    button, icon, toggle_switch, ButtonVariant, TextInputEvent, ThemeTokens, ZnTextInput,
};

/// Width of alerts, questions and prompts.
const QUESTION_WIDTH: f32 = 440.;
const MENU_WIDTH: f32 = 240.;
const MENU_ROW_HEIGHT: f32 = 28.;

/// The view to add to the overlays this frame, or `None` while no plugin has anything on screen. Call it on
/// every render of the host: the view lives only as long as it is asked for.
pub(crate) fn layer(
    state: &Entity<AppState>,
    window: &mut Window,
    cx: &mut App,
) -> Option<Entity<PluginHostDialogs>> {
    let state = state.clone();
    let view = window.use_keyed_state("plugin-host-dialogs", cx, |_, cx| PluginHostDialogs {
        state,
        host: None,
        surface: UiSurface::default(),
        shown: None,
        fields: HashMap::new(),
        local: HashMap::new(),
        checkbox: false,
        menu_at: Point::default(),
        focus: cx.focus_handle(),
        restore_focus: None,
    });
    view.update(cx, |this, cx| this.refresh(window, cx));
    view.read(cx).shown.is_some().then(|| view.clone())
}

/// What is on top.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shown {
    Request(RequestId),
    Dialog(InstanceId),
}

/// One text box on screen.
struct Field {
    input: Entity<ZnTextInput>,
    /// The value the plugin's tree had when last looked at; a change there replaces what is typed.
    tree_value: String,
    _changes: Subscription,
}

/// A text box the surface asks for.
struct FieldSpec {
    key: String,
    tree_value: String,
    value: String,
    name: Option<String>,
    placeholder: String,
    multiline: bool,
    masked: bool,
    autofocus: bool,
}

pub(crate) struct PluginHostDialogs {
    state: Entity<AppState>,
    /// Kept so drawing still works while plugin code holds the runtime.
    host: Option<PluginUiHost>,
    surface: UiSurface,
    shown: Option<Shown>,
    /// Text boxes by the key of their node (the prompt's is empty).
    fields: HashMap<String, Field>,
    /// Choices of inputs without a name, and of tab rows, by node path.
    local: HashMap<String, FormValue>,
    checkbox: bool,
    menu_at: Point<Pixels>,
    focus: FocusHandle,
    restore_focus: Option<FocusHandle>,
}

fn text_of(node: &Value, key: &str) -> String {
    node.get(key).map(default_ui_text).unwrap_or_default()
}

fn node_type(node: &Value) -> &str {
    node.get("type").and_then(Value::as_str).unwrap_or("")
}

fn node_flag(node: &Value, key: &str) -> bool {
    node.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn node_name(node: &Value) -> Option<&str> {
    node.get("name").and_then(Value::as_str)
}

fn children(node: &Value) -> &[Value] {
    node.get("children")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice)
}

/// The handler a node's `on` map binds to `kind`.
fn handler(node: &Value, kind: &str) -> Option<String> {
    let binding = node.get("on")?.get(kind)?;
    binding
        .as_str()
        .or_else(|| binding.get("handler").and_then(Value::as_str))
        .map(str::to_owned)
}

/// The node at `path` (`""` is the root, `"/1/0"` the first child of its second child).
fn node_at<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('/')
        .filter(|s| !s.is_empty())
        .try_fold(root, |node, index| {
            children(node).get(index.parse::<usize>().ok()?)
        })
}

/// What an input shows as text.
fn value_text(value: &FormValue) -> String {
    match value {
        FormValue::Text(s) | FormValue::Color(s) => s.clone(),
        FormValue::Number(n) => n.to_string(),
        FormValue::Flag(b) => b.to_string(),
        FormValue::Texts(v) => v.join(", "),
        FormValue::None => String::new(),
    }
}

/// What typed text means for an input of `kind`.
fn typed_value(kind: &str, text: &str) -> FormValue {
    match kind {
        "number-input" | "slider" => text
            .trim()
            .parse::<f64>()
            .map_or(FormValue::None, FormValue::Number),
        "color-input" => FormValue::Color(text.to_owned()),
        "token-input" => FormValue::Texts(
            text.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect(),
        ),
        _ => FormValue::Text(text.to_owned()),
    }
}

fn is_text_box(kind: &str) -> bool {
    matches!(
        kind,
        "text-input" | "number-input" | "date-input" | "color-input" | "token-input" | "slider"
    )
}

/// The key of a text box: its name, else its node key, else where it is.
fn field_key(node: &Value, path: &str) -> String {
    node_name(node)
        .or_else(|| node.get("key").and_then(Value::as_str))
        .unwrap_or(path)
        .to_owned()
}

fn collect_fields(node: &Value, path: &str, form: &[(String, FormValue)], out: &mut Vec<FieldSpec>) {
    let kind = node_type(node);
    if is_text_box(kind) && !node_flag(node, "hidden") {
        let tree_value = initial_value(kind, node)
            .map(|v| value_text(&v))
            .unwrap_or_default();
        let name = node_name(node).map(str::to_owned);
        let value = name
            .as_ref()
            .and_then(|n| form.iter().find(|(f, _)| f == n))
            .map_or_else(|| tree_value.clone(), |(_, v)| value_text(v));
        out.push(FieldSpec {
            key: field_key(node, path),
            tree_value,
            value,
            name,
            placeholder: text_of(node, "placeholder"),
            multiline: node_flag(node, "multiline"),
            masked: node.get("kind").and_then(Value::as_str) == Some("password"),
            autofocus: node_flag(node, "autoFocus"),
        });
    }
    for (index, child) in children(node).iter().enumerate() {
        collect_fields(child, &format!("{path}/{index}"), form, out);
    }
}

fn menu_rows<'a>(entries: &'a [MenuEntry], depth: usize, out: &mut Vec<(usize, &'a MenuEntry)>) {
    for entry in entries {
        out.push((depth, entry));
        menu_rows(&entry.children, depth + 1, out);
    }
}

impl PluginHostDialogs {
    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(host) = self.state.read(cx).try_plugin_ui_host() {
            self.host = Some(host);
        }
        let Some(host) = self.host.clone() else {
            return;
        };
        let Some(surface) = host.surface_since(self.surface.revision) else {
            return;
        };
        self.surface = surface;
        let shown = match self.surface.request.as_ref().and_then(UiAction::request_id) {
            Some(request) => Some(Shown::Request(request)),
            None => self.surface.dialogs.last().map(|d| Shown::Dialog(d.instance)),
        };
        let appeared = shown != self.shown;
        if appeared {
            if self.shown.is_none() {
                self.restore_focus = window.focused(cx);
            }
            self.shown = shown;
            self.fields.clear();
            self.local.clear();
            self.checkbox = false;
            self.menu_at = window.mouse_position();
        }
        let first = self.sync_fields(&host, cx);
        if appeared {
            let target = match shown {
                Some(_) => Some(first.map_or_else(
                    || self.focus.clone(),
                    |input| input.read(cx).focus_handle(cx),
                )),
                None => self.restore_focus.take(),
            };
            if let Some(handle) = target {
                window.focus(&handle, cx);
            }
        }
    }

    fn top_dialog(&self) -> Option<&OpenDialogView> {
        match self.shown {
            Some(Shown::Dialog(instance)) => {
                self.surface.dialogs.iter().find(|d| d.instance == instance)
            }
            _ => None,
        }
    }

    fn form_of(&self, instance: InstanceId) -> Vec<(String, FormValue)> {
        self.host.as_ref().map_or_else(Vec::new, |host| {
            host.dialog_form(instance)
                .into_iter()
                .map(|f| (f.name, f.value))
                .collect()
        })
    }

    /// Builds the text boxes on screen; returns the one that should get the keyboard.
    fn sync_fields(
        &mut self,
        host: &PluginUiHost,
        cx: &mut Context<Self>,
    ) -> Option<Entity<ZnTextInput>> {
        let mut specs = Vec::new();
        if let Some(UiAction::Prompt { prompt, .. }) = &self.surface.request {
            specs.push(FieldSpec {
                key: String::new(),
                tree_value: prompt.value.clone(),
                value: prompt.value.clone(),
                name: None,
                placeholder: prompt.placeholder.clone().unwrap_or_default(),
                multiline: false,
                masked: prompt.password,
                autofocus: true,
            });
        } else if let Some(dialog) = self.top_dialog() {
            let form = self.form_of(dialog.instance);
            collect_fields(&dialog.tree.root, "", &form, &mut specs);
        }

        self.fields
            .retain(|key, _| specs.iter().any(|s| &s.key == key));
        for spec in &specs {
            if let Some(field) = self.fields.get_mut(&spec.key) {
                if field.tree_value != spec.tree_value {
                    field.tree_value = spec.tree_value.clone();
                    field
                        .input
                        .update(cx, |input, cx| input.set_text(spec.tree_value.clone(), cx));
                    if let (Some(name), Some(Shown::Dialog(instance))) = (&spec.name, self.shown) {
                        host.set_form_value(
                            instance,
                            name,
                            FormValue::Text(spec.tree_value.clone()),
                        );
                    }
                }
                continue;
            }
            let input = cx.new(|cx| {
                let mut input = ZnTextInput::new(spec.placeholder.clone(), cx)
                    .with_value(spec.value.clone());
                if spec.multiline {
                    input = input.with_multiline();
                }
                // A masked box is drawn by `field_element`; the input itself stays invisible.
                if !spec.masked {
                    input = input.with_bordered();
                }
                input
            });
            let key = spec.key.clone();
            let changes = cx.subscribe(&input, move |this, _, event: &TextInputEvent, cx| {
                this.on_input(&key, event, cx);
            });
            self.fields.insert(
                spec.key.clone(),
                Field {
                    input,
                    tree_value: spec.tree_value.clone(),
                    _changes: changes,
                },
            );
        }
        specs
            .iter()
            .find(|s| s.autofocus)
            .or_else(|| specs.first())
            .and_then(|s| self.fields.get(&s.key))
            .map(|f| f.input.clone())
    }

    // ---- what the user did

    fn answer(&mut self, request: RequestId, answer: UiAnswer, cx: &mut Context<Self>) {
        if let Some(host) = &self.host {
            host.answer(request, answer);
        }
        cx.notify();
    }

    /// A footer button, or the close cross (`button` none).
    fn close_or_press(
        &mut self,
        instance: InstanceId,
        button_id: Option<&str>,
        closes: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = &self.host else {
            return;
        };
        let delivery = match button_id {
            Some(id) if !closes => host.dialog_button_pressed(instance, id),
            id => host.dialog_closed(instance, id),
        };
        if let Some(delivery) = delivery {
            self.state.read(cx).deliver_plugin_ui(delivery);
        }
        cx.notify();
    }

    /// Sends `on-event` for a node of the dialog on top.
    fn emit(&self, node: &Value, handler: String, kind: &str, payload: Value, cx: &App) {
        let Some(dialog) = self.top_dialog() else {
            return;
        };
        let event = WitUiEvent {
            handler,
            node_key: node.get("key").and_then(Value::as_str).map(str::to_owned),
            kind: kind.to_owned(),
            modifiers: json!({ "shift": false, "ctrl": false, "alt": false, "meta": false }),
            payload,
            rev: dialog.tree.rev,
        };
        self.state.read(cx).deliver_plugin_ui(UiDelivery {
            plugin_id: dialog.plugin_id.clone(),
            instance: dialog.instance,
            events: vec![event],
            unmount: false,
        });
    }

    /// Stores what an input now holds and tells the plugin when the node asked to hear it.
    fn set_value(
        &mut self,
        path: &str,
        node: &Value,
        value: FormValue,
        kind: &str,
        payload: Value,
        cx: &mut Context<Self>,
    ) {
        match (node_name(node), self.shown, &self.host) {
            (Some(name), Some(Shown::Dialog(instance)), Some(host)) => {
                host.set_form_value(instance, name, value);
            }
            _ => {
                self.local.insert(path.to_owned(), value);
            }
        }
        if let Some(handler) = handler(node, kind) {
            self.emit(node, handler, kind, payload, cx);
        }
        cx.notify();
    }

    fn on_input(&mut self, key: &str, event: &TextInputEvent, cx: &mut Context<Self>) {
        match (self.shown, event) {
            (_, TextInputEvent::Cancel) => {
                self.state.update(cx, |st, cx| {
                    st.dismiss_plugin_ui(cx);
                });
            }
            (Some(Shown::Request(request)), TextInputEvent::Submit(text)) => {
                self.answer(request, UiAnswer::Prompt(Some(text.clone())), cx);
            }
            (Some(Shown::Dialog(_)), TextInputEvent::Changed(text)) => {
                self.typed(key, text, "input", cx);
            }
            (Some(Shown::Dialog(_)), TextInputEvent::Submit(text)) => {
                self.typed(key, text, "change", cx);
                self.submit_from_field(key, cx);
            }
            _ => {}
        }
        cx.notify();
    }

    /// The path and node of the text box `key` in the dialog on top.
    fn field_node(&self, key: &str) -> Option<(String, Value)> {
        fn find(node: &Value, path: String, key: &str) -> Option<(String, Value)> {
            if is_text_box(node_type(node)) && field_key(node, &path) == key {
                return Some((path, node.clone()));
            }
            children(node)
                .iter()
                .enumerate()
                .find_map(|(i, child)| find(child, format!("{path}/{i}"), key))
        }
        find(&self.top_dialog()?.tree.root, String::new(), key)
    }

    fn typed(&mut self, key: &str, text: &str, kind: &str, cx: &mut Context<Self>) {
        let Some((path, node)) = self.field_node(key) else {
            return;
        };
        let value = typed_value(node_type(&node), text);
        let payload = json!({ "tag": "value", "val": value.to_wit() });
        self.set_value(&path, &node, value, kind, payload, cx);
    }

    /// Enter in a text box: submit its form, else press the default button.
    fn submit_from_field(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some((path, _)) = self.field_node(key) else {
            return;
        };
        if self.submit_form(&path, cx) {
            return;
        }
        let Some(dialog) = self.top_dialog() else {
            return;
        };
        if let Some(b) = dialog.buttons.iter().find(|b| b.is_default && !b.disabled) {
            let (instance, id, closes) = (dialog.instance, b.id.clone(), b.closes);
            self.close_or_press(instance, Some(&id), closes, cx);
        }
    }

    /// Sends `submit` for the nearest form around `path` that listens for it.
    fn submit_form(&self, path: &str, cx: &App) -> bool {
        let Some(dialog) = self.top_dialog() else {
            return false;
        };
        let mut at = path;
        loop {
            if let Some(node) = node_at(&dialog.tree.root, at) {
                if node_type(node) == "form" {
                    if let (Some(handler), Some(host)) = (handler(node, "submit"), &self.host) {
                        let fields: Vec<Value> = host
                            .dialog_form(dialog.instance)
                            .iter()
                            .map(|f| f.to_wit())
                            .collect();
                        let payload = json!({ "tag": "form", "val": fields });
                        self.emit(node, handler, "submit", payload, cx);
                        return true;
                    }
                }
            }
            let Some(parent) = at.rfind('/') else {
                return false;
            };
            at = &at[..parent];
        }
    }

    fn press_node(&mut self, path: &str, cx: &mut Context<Self>) {
        let Some(node) = self
            .top_dialog()
            .and_then(|d| node_at(&d.tree.root, path))
            .cloned()
        else {
            return;
        };
        if node_type(&node) == "link" {
            let target = node.get("target");
            let url = target.and_then(|t| t.get("url")).and_then(Value::as_str);
            if let Some(url) = url.filter(|u| super::mj_is_safe_http_url(u)) {
                if let Err(err) = super::open_browser_url(url, cx) {
                    self.state.update(cx, |st, cx| {
                        st.toast(
                            "Could not open the link",
                            Some(err),
                            zn_ui_state::ToastKind::Error,
                            cx,
                        );
                    });
                }
            } else if let Some(handler) = target
                .and_then(|t| t.get("handler"))
                .and_then(Value::as_str)
            {
                self.emit(&node, handler.to_owned(), "press", json!({ "tag": "none" }), cx);
            }
            return;
        }
        if let Some(handler) = handler(&node, "press") {
            self.emit(&node, handler, "press", json!({ "tag": "none" }), cx);
        }
        if node_flag(&node, "submit") {
            self.submit_form(path, cx);
        }
    }

    /// A checkbox or switch was clicked.
    fn toggle_node(&mut self, path: &str, on: bool, cx: &mut Context<Self>) {
        let Some(node) = self
            .top_dialog()
            .and_then(|d| node_at(&d.tree.root, path))
            .cloned()
        else {
            return;
        };
        let kind = if handler(&node, "toggle").is_some() {
            "toggle"
        } else {
            "change"
        };
        let payload = json!({ "tag": "toggled", "val": on });
        self.set_value(path, &node, FormValue::Flag(on), kind, payload, cx);
    }

    /// An option of a select or radio group was clicked, or a tab.
    fn choose(&mut self, path: &str, choice: String, cx: &mut Context<Self>) {
        let Some(node) = self
            .top_dialog()
            .and_then(|d| node_at(&d.tree.root, path))
            .cloned()
        else {
            return;
        };
        if node_type(&node) == "tabs" {
            self.local
                .insert(path.to_owned(), FormValue::Text(choice.clone()));
            if let Some(handler) = handler(&node, "change") {
                let payload = json!({ "tag": "tab", "val": choice });
                self.emit(&node, handler, "change", payload, cx);
            }
            cx.notify();
            return;
        }
        let value = if node_flag(&node, "multiple") {
            let mut chosen = match self.current(path, &node) {
                FormValue::Texts(v) => v,
                _ => Vec::new(),
            };
            match chosen.iter().position(|c| c == &choice) {
                Some(i) => {
                    chosen.remove(i);
                }
                None => chosen.push(choice),
            }
            FormValue::Texts(chosen)
        } else {
            FormValue::Text(choice)
        };
        let payload = json!({ "tag": "value", "val": value.to_wit() });
        self.set_value(path, &node, value, "change", payload, cx);
    }

    /// What an input at `path` holds now.
    fn current(&self, path: &str, node: &Value) -> FormValue {
        if let (Some(name), Some(Shown::Dialog(instance))) = (node_name(node), self.shown) {
            if let Some((_, value)) = self.form_of(instance).into_iter().find(|(n, _)| n == name) {
                return value;
            }
        }
        self.local
            .get(path)
            .cloned()
            .or_else(|| initial_value(node_type(node), node))
            .unwrap_or(FormValue::None)
    }

    // ---- drawing

    fn field_element(&self, key: &str, masked: bool, theme: &ThemeTokens, cx: &App) -> AnyElement {
        let Some(field) = self.fields.get(key) else {
            return div().into_any_element();
        };
        if !masked {
            return div()
                .w_full()
                .child(field.input.clone())
                .into_any_element();
        }
        let dots = "\u{2022}".repeat(field.input.read(cx).text().chars().count());
        div()
            .relative()
            .w_full()
            .h(px(crate::grow(theme.scale, 30.)))
            .rounded(px(6.))
            .border_1()
            .border_color(theme.input)
            .bg(theme.background)
            .child(div().opacity(0.).child(field.input.clone()))
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .h(px(crate::grow(theme.scale, 28.)))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .text_color(theme.foreground)
                    .child(dots),
            )
            .into_any_element()
    }

    fn render_node(
        &self,
        node: &Value,
        path: &str,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if node_flag(node, "hidden") {
            return div().into_any_element();
        }
        let kind = node_type(node);
        let id = SharedString::from(format!("plugin-node-{path}"));
        let disabled = node_flag(node, "disabled");
        let line = |text: String, size: f32, muted: bool| {
            div()
                .text_size(px(size * theme.scale))
                .text_color(if muted {
                    theme.muted_foreground
                } else {
                    theme.popover_foreground
                })
                .child(text)
        };
        match kind {
            "box" | "grid" | "scroll" | "split" | "deck" | "section" | "group" | "toolbar"
            | "card" | "form" | "popover" => {
                if kind == "popover" && !node_flag(node, "open") {
                    return div().into_any_element();
                }
                let row = kind == "toolbar"
                    || node.get("orientation").and_then(Value::as_str) == Some("row")
                    || node
                        .pointer("/style/direction")
                        .and_then(Value::as_str)
                        .is_some_and(|d| d.starts_with("row"));
                let mut el = div().flex().gap(px(8.)).w_full();
                el = if row {
                    el.flex_row().flex_wrap().items_center()
                } else {
                    el.flex_col()
                };
                for key in ["title", "caption"] {
                    let text = text_of(node, key);
                    if !text.is_empty() {
                        el = el.child(line(text, 12.5, false).font_weight(FontWeight::SEMIBOLD));
                    }
                }
                let selected = (kind == "deck").then(|| {
                    node.get("selected").and_then(Value::as_u64).unwrap_or(0) as usize
                });
                for (index, child) in children(node).iter().enumerate() {
                    if selected.is_none_or(|s| s == index) {
                        el = el.child(self.render_node(
                            child,
                            &format!("{path}/{index}"),
                            theme,
                            cx,
                        ));
                    }
                }
                el.into_any_element()
            }
            "tabs" => {
                let tabs = node
                    .get("tabs")
                    .and_then(Value::as_array)
                    .map_or(&[][..], Vec::as_slice);
                let selected = match self.local.get(path) {
                    Some(FormValue::Text(key)) => Some(key.as_str()),
                    _ => node.get("selected").and_then(Value::as_str),
                };
                let at = tabs
                    .iter()
                    .position(|t| t.get("key").and_then(Value::as_str) == selected)
                    .unwrap_or(0);
                let mut row = div().flex().flex_row().flex_wrap().gap(px(4.));
                for (index, tab) in tabs.iter().enumerate() {
                    let key = text_of(tab, "key");
                    let path = path.to_owned();
                    row = row.child(
                        button(
                            SharedString::from(format!("plugin-tab-{path}-{index}")),
                            text_of(tab, "label"),
                            None,
                            if index == at {
                                ButtonVariant::Primary
                            } else {
                                ButtonVariant::Ghost
                            },
                            26.,
                            theme,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.choose(&path, key.clone(), cx);
                        })),
                    );
                }
                let mut el = div().flex().flex_col().gap(px(8.)).w_full().child(row);
                if let Some(child) = children(node).get(at) {
                    el = el.child(self.render_node(child, &format!("{path}/{at}"), theme, cx));
                }
                el.into_any_element()
            }
            "text" => {
                let mut text = text_of(node, "text");
                if let Some(runs) = node.get("runs").and_then(Value::as_array) {
                    text = runs
                        .iter()
                        .map(|r| match r {
                            Value::String(s) => s.clone(),
                            run => text_of(run, "text"),
                        })
                        .collect();
                }
                match node.get("kind").and_then(Value::as_str) {
                    Some("title" | "heading1" | "heading2" | "heading3") => {
                        line(text, 13.5, false).font_weight(FontWeight::SEMIBOLD)
                    }
                    Some("caption") => line(text, 11.5, true),
                    Some("label") => line(text, 12., true),
                    Some("mono") => line(text, 11.5, false).font_family(theme.font_mono.clone()),
                    _ => line(text, 12.5, false),
                }
                .into_any_element()
            }
            "rich-text" | "code" => {
                let source = node.get("source").and_then(Value::as_str).unwrap_or("");
                let mut el = line(source.to_owned(), 12., false);
                if kind == "code" {
                    el = el.font_family(theme.font_mono.clone());
                }
                el.into_any_element()
            }
            "badge" => line(text_of(node, "label"), 11., true).into_any_element(),
            "callout" => div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .rounded(px(8.))
                .border_1()
                .border_color(theme.border_soft)
                .p(px(8.))
                .child(line(text_of(node, "title"), 12.5, false).font_weight(FontWeight::SEMIBOLD))
                .child(line(text_of(node, "message"), 12.5, false))
                .into_any_element(),
            "progress" => {
                let percent = node
                    .get("value")
                    .and_then(Value::as_f64)
                    .map(|v| format!(" {:.0}%", v.clamp(0., 1.) * 100.))
                    .unwrap_or_default();
                let label = text_of(node, "label");
                let label = if label.is_empty() {
                    "Working\u{2026}".to_owned()
                } else {
                    label
                };
                line(format!("{label}{percent}"), 12., true).into_any_element()
            }
            "separator" => div()
                .h(px(1.))
                .w_full()
                .bg(theme.border_soft)
                .into_any_element(),
            "spacer" => div().h(px(8.)).flex_1().into_any_element(),
            "image" => line(text_of(node, "alt"), 12., true).into_any_element(),
            "icon" => match node.get("icon").and_then(Value::as_str) {
                Some(name) => icon(name, 14., theme.muted_foreground).into_any_element(),
                None => div().into_any_element(),
            },
            "skeleton" => div().into_any_element(),
            "button" | "link" => {
                let path = path.to_owned();
                let variant = match node.get("look").and_then(Value::as_str) {
                    _ if kind == "link" => ButtonVariant::Ghost,
                    Some("primary") => ButtonVariant::Primary,
                    Some("destructive") => ButtonVariant::Danger,
                    Some("ghost" | "link") => ButtonVariant::Ghost,
                    _ => ButtonVariant::Outline,
                };
                let mut el = button(id, text_of(node, "label"), None, variant, 28., theme);
                if disabled {
                    el = el.opacity(0.45);
                } else {
                    el = el.on_click(cx.listener(move |this, _, _, cx| this.press_node(&path, cx)));
                }
                div().flex().child(el).into_any_element()
            }
            "checkbox" | "switch" => {
                let on = matches!(self.current(path, node), FormValue::Flag(true));
                let mut toggle = toggle_switch(id, on, theme);
                if disabled {
                    toggle = toggle.opacity(0.45);
                } else {
                    let path = path.to_owned();
                    toggle = toggle.on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_node(&path, !on, cx);
                    }));
                }
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .w_full()
                    .child(line(text_of(node, "label"), 12.5, false))
                    .child(toggle)
                    .into_any_element()
            }
            "select" | "radio-group" => {
                let chosen = self.current(path, node);
                let mut el = div().flex().flex_row().flex_wrap().gap(px(4.)).w_full();
                let options = node.get("options").and_then(Value::as_array);
                for (index, option) in options.into_iter().flatten().enumerate() {
                    let value = text_of(option, "value");
                    let selected = match &chosen {
                        FormValue::Text(s) => *s == value,
                        FormValue::Texts(v) => v.contains(&value),
                        _ => false,
                    };
                    let mut chip = button(
                        SharedString::from(format!("plugin-option-{path}-{index}")),
                        text_of(option, "label"),
                        None,
                        if selected {
                            ButtonVariant::Primary
                        } else {
                            ButtonVariant::Outline
                        },
                        26.,
                        theme,
                    );
                    if disabled || node_flag(option, "disabled") {
                        chip = chip.opacity(0.45);
                    } else {
                        let path = path.to_owned();
                        chip = chip.on_click(cx.listener(move |this, _, _, cx| {
                            this.choose(&path, value.clone(), cx);
                        }));
                    }
                    el = el.child(chip);
                }
                el.into_any_element()
            }
            _ if is_text_box(kind) => {
                let masked = node.get("kind").and_then(Value::as_str) == Some("password");
                self.field_element(&field_key(node, path), masked, theme, cx)
            }
            _ => line(
                "This part of the plugin's window cannot be shown.".to_owned(),
                12.,
                true,
            )
            .into_any_element(),
        }
    }

    /// The centred card over the window. `modal` dims and blocks what is behind.
    fn card(&self, width: f32, modal: bool, theme: &ThemeTokens, body: AnyElement) -> AnyElement {
        let mut layer = div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .p(px(12.));
        if modal {
            layer = layer.child(
                div()
                    .id("plugin-host-backdrop")
                    .absolute()
                    .inset_0()
                    .occlude()
                    .bg(rgba(0x00000044)),
            );
        }
        layer
            .child(
                div()
                    .id("plugin-host-card")
                    .track_focus(&self.focus)
                    .occlude()
                    .relative()
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .w_full()
                    .max_w(px(crate::grow(theme.scale, width)))
                    .max_h_full()
                    .overflow_y_scroll()
                    .rounded(px(12.))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.popover)
                    .p(px(20.))
                    .shadow(theme.raised_shadow())
                    .child(body),
            )
            .into_any_element()
    }

    fn plugin_name(&self, plugin_id: &str, cx: &App) -> String {
        self.state
            .read(cx)
            .plugins
            .plugins
            .iter()
            .find(|p| p.id == plugin_id)
            .map(|p| p.name.clone())
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| plugin_id.to_owned())
    }

    /// The title row, with the name of the plugin that is asking.
    fn heading(&self, title: &str, plugin_id: &str, theme: &ThemeTokens, cx: &App) -> gpui::Div {
        div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .min_w_0()
            .flex_1()
            .child(
                div()
                    .text_size(px(15. * theme.scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.popover_foreground)
                    .child(title.to_owned()),
            )
            .child(
                div()
                    .text_size(px(11. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(format!("From the plugin {}", self.plugin_name(plugin_id, cx))),
            )
    }

    fn render_dialog(&self, theme: &ThemeTokens, cx: &mut Context<Self>) -> AnyElement {
        let Some(dialog) = self.top_dialog() else {
            return div().into_any_element();
        };
        let instance = dialog.instance;
        let header = div()
            .flex()
            .items_start()
            .gap(px(8.))
            .child(self.heading(&dialog.title, &dialog.plugin_id, theme, cx))
            .child(
                div()
                    .id("plugin-dialog-dismiss")
                    .cursor_pointer()
                    .p(px(4.))
                    .child(icon("x", 14., theme.muted_foreground))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.close_or_press(instance, None, true, cx);
                    })),
            );
        let content = self.render_node(&dialog.tree.root, "", theme, cx);
        let mut footer = div().flex().flex_wrap().justify_end().gap(px(8.));
        for (index, b) in dialog.buttons.iter().enumerate() {
            let variant = match b.role {
                ButtonRole::Destructive => ButtonVariant::Danger,
                ButtonRole::Accept => ButtonVariant::Primary,
                _ if b.is_default => ButtonVariant::Primary,
                _ => ButtonVariant::Outline,
            };
            let mut el = button(
                ("plugin-dialog-button", index),
                b.label.clone(),
                None,
                variant,
                30.,
                theme,
            );
            if b.disabled {
                el = el.opacity(0.45);
            } else {
                let (id, closes) = (b.id.clone(), b.closes);
                el = el.on_click(cx.listener(move |this, _, _, cx| {
                    this.close_or_press(instance, Some(&id), closes, cx);
                }));
            }
            footer = footer.child(el);
        }
        let body = div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(header)
            .child(content)
            .child(footer)
            .into_any_element();
        self.card(dialog.width.clamp(240., 800.), dialog.modal, theme, body)
    }

    fn render_question(
        &self,
        request: RequestId,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let description = |text: String| {
            div()
                .text_size(px(13. * theme.scale))
                .text_color(theme.muted_foreground)
                .child(text)
        };
        let actions = || div().flex().justify_end().gap(px(8.));
        let mut body = div().flex().flex_col().gap(px(12.)).w_full();
        match &self.surface.request {
            Some(UiAction::Alert {
                plugin_id, alert, ..
            }) => {
                let color = match alert.tone {
                    Tone::Error => theme.destructive,
                    Tone::Warning => theme.warning,
                    Tone::Success => theme.success,
                    Tone::Neutral | Tone::Info => theme.primary,
                };
                body = body
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .gap(px(8.))
                            .child(icon(alert.tone.icon_name(), 18., color))
                            .child(self.heading(&alert.title, plugin_id, theme, cx)),
                    )
                    .child(description(alert.message.clone()))
                    .child(
                        actions().child(
                            button(
                                "plugin-alert-ok",
                                "OK",
                                None,
                                ButtonVariant::Primary,
                                30.,
                                theme,
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.answer(request, UiAnswer::Ack, cx);
                            })),
                        ),
                    );
            }
            Some(UiAction::Confirm {
                plugin_id, confirm, ..
            }) => {
                body = body
                    .child(self.heading(&confirm.title, plugin_id, theme, cx))
                    .child(description(confirm.message.clone()));
                if let Some(label) = &confirm.checkbox_label {
                    body = body.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                toggle_switch("plugin-confirm-checkbox", self.checkbox, theme)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.checkbox = !this.checkbox;
                                        cx.notify();
                                    })),
                            )
                            .child(description(label.clone())),
                    );
                }
                let accept = if confirm.destructive {
                    ButtonVariant::Danger
                } else {
                    ButtonVariant::Primary
                };
                let decide = move |accepted: bool| {
                    move |this: &mut Self,
                          _: &gpui::ClickEvent,
                          _: &mut Window,
                          cx: &mut Context<Self>| {
                        let checkbox = this.checkbox;
                        this.answer(request, UiAnswer::Confirm { accepted, checkbox }, cx);
                    }
                };
                body = body.child(
                    actions()
                        .child(
                            button(
                                "plugin-confirm-cancel",
                                confirm.cancel_text().to_owned(),
                                None,
                                ButtonVariant::Outline,
                                30.,
                                theme,
                            )
                            .on_click(cx.listener(decide(false))),
                        )
                        .child(
                            button(
                                "plugin-confirm-accept",
                                confirm.accept_text().to_owned(),
                                None,
                                accept,
                                30.,
                                theme,
                            )
                            .on_click(cx.listener(decide(true))),
                        ),
                );
            }
            Some(UiAction::Prompt {
                plugin_id, prompt, ..
            }) => {
                body = body.child(self.heading(&prompt.title, plugin_id, theme, cx));
                if let Some(message) = &prompt.message {
                    body = body.child(description(message.clone()));
                }
                body = body
                    .child(self.field_element("", prompt.password, theme, cx))
                    .child(
                        actions()
                            .child(
                                button(
                                    "plugin-prompt-cancel",
                                    "Cancel",
                                    None,
                                    ButtonVariant::Outline,
                                    30.,
                                    theme,
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.answer(request, UiAnswer::Prompt(None), cx);
                                })),
                            )
                            .child(
                                button(
                                    "plugin-prompt-ok",
                                    "OK",
                                    None,
                                    ButtonVariant::Primary,
                                    30.,
                                    theme,
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let text = this
                                        .fields
                                        .get("")
                                        .map(|f| f.input.read(cx).text().to_owned());
                                    this.answer(request, UiAnswer::Prompt(text), cx);
                                })),
                            ),
                    );
            }
            _ => {}
        }
        self.card(QUESTION_WIDTH, true, theme, body.into_any_element())
    }

    fn render_menu(
        &self,
        request: RequestId,
        anchor: &MenuAnchor,
        entries: &[MenuEntry],
        theme: &ThemeTokens,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut rows = Vec::new();
        menu_rows(entries, 0, &mut rows);
        // A node anchor opens at the pointer: the menu answers a click on that node.
        let at = match anchor {
            MenuAnchor::Point { x, y } => point(px(*x), px(*y)),
            MenuAnchor::Pointer | MenuAnchor::Node { .. } => self.menu_at,
        };
        let viewport = window.viewport_size();
        let menu_width = crate::grow(theme.scale, MENU_WIDTH);
        let row_height = crate::grow(theme.scale, MENU_ROW_HEIGHT);
        let height = px(rows.len() as f32 * row_height + 10.);
        let left = at.x.min(viewport.width - px(menu_width + 8.)).max(px(8.));
        let top = at.y.min(viewport.height - height - px(8.)).max(px(8.));

        let mut panel = div()
            .id("plugin-menu")
            .track_focus(&self.focus)
            .occlude()
            .absolute()
            .left(left)
            .top(top)
            .w(px(menu_width))
            .max_h(viewport.height - px(16.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .p(px(4.))
            .rounded(px(8.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .shadow(theme.raised_shadow());
        for (index, (depth, entry)) in rows.into_iter().enumerate() {
            if entry.kind == MenuItemKind::Separator {
                panel = panel.child(div().h(px(1.)).w_full().my(px(3.)).bg(theme.border_soft));
                continue;
            }
            let color = if entry.disabled || entry.kind == MenuItemKind::Heading {
                theme.muted_foreground
            } else if entry.danger {
                theme.destructive
            } else {
                theme.popover_foreground
            };
            let mut row = div()
                .id(("plugin-menu-row", index))
                .flex()
                .flex_none()
                .items_center()
                .gap(px(6.))
                .h(px(row_height))
                .pl(px(8. + depth as f32 * 12.))
                .pr(px(8.))
                .rounded(px(5.))
                .text_size(px(12.5 * theme.scale))
                .text_color(color)
                .child(div().w(px(14.)).flex_none().child(if entry.checked {
                    icon("check", 12., color).into_any_element()
                } else {
                    div().into_any_element()
                }))
                .child(div().flex_1().min_w_0().child(entry.label.clone()));
            if let Some(shortcut) = &entry.shortcut {
                row = row.child(
                    div()
                        .text_color(theme.muted_foreground)
                        .child(shortcut.clone()),
                );
            }
            if entry.kind.is_selectable() && !entry.disabled {
                let id = entry.id.clone();
                row = row
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.muted))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.answer(request, UiAnswer::Menu(Some(id.clone())), cx);
                    }));
            }
            panel = panel.child(row);
        }
        div()
            .absolute()
            .inset_0()
            .child(
                div()
                    .id("plugin-menu-backdrop")
                    .absolute()
                    .inset_0()
                    .occlude()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.answer(request, UiAnswer::Menu(None), cx);
                        }),
                    ),
            )
            .child(panel)
            .into_any_element()
    }
}

impl Render for PluginHostDialogs {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<ThemeTokens>().clone();
        match (self.shown, &self.surface.request) {
            (Some(Shown::Request(request)), Some(UiAction::PopupMenu { menu, .. })) => {
                self.render_menu(request, &menu.anchor, &menu.entries, &theme, window, cx)
            }
            (Some(Shown::Request(request)), _) => self.render_question(request, &theme, cx),
            (Some(Shown::Dialog(_)), _) => self.render_dialog(&theme, cx),
            (None, _) => div().into_any_element(),
        }
    }
}
