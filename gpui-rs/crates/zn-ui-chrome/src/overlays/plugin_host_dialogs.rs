//! What plugins put on screen besides toasts: `ui.open-dialog` content, `ui.alert`, `ui.confirm`, `ui.prompt`
//! and `ui.popup-menu`.
//!
//! The state lives in the plugin UI host; this view draws its [`UiSurface`] and reports what the user did. Calls
//! into the plugin run off the UI thread (`AppState::deliver_plugin_ui`), so nothing here waits for one.

use std::collections::HashMap;

use gpui::{
    div, point, px, rgba, AnyElement, App, AppContext, Context, Entity, FocusHandle, Focusable,
    FontWeight, Hsla, InteractiveElement, IntoElement, KeyDownEvent, Keystroke, MouseButton,
    ParentElement, Pixels, Point, Render, Role, SharedString, StatefulInteractiveElement, Styled,
    Subscription, Toggled, Window,
};
use serde_json::{json, Value};
use zn_ui_state::backend::plugin_host_ui::{
    default_ui_text, initial_value, ButtonRole, FormValue, InstanceId, MenuAnchor, MenuEntry,
    MenuItemKind, OpenDialogView, PluginUiHost, RequestId, Tone, UiAction, UiAnswer, UiDelivery,
    UiSurface, WitUiEvent,
};
use zn_ui_state::AppState;
use zn_ui_theme::{
    button, focus_ring_shadows, icon, icon_button, is_tab_key, toggle_switch, ButtonVariant,
    TextInputEvent, ThemeTokens, WhenExt, ZnTextInput,
};

/// Width of alerts, questions and prompts.
const QUESTION_WIDTH: f32 = 440.;
const MENU_WIDTH: f32 = 240.;
const MENU_ROW_HEIGHT: f32 = 28.;

/// The view to add to the overlays this frame, or `None` while no plugin has anything on screen or it waits
/// (`AppState::holds_plugin_ui`). Call it on every render of the host: the view lives only as long as it is asked
/// for.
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
        held: false,
        fields: HashMap::new(),
        local: HashMap::new(),
        checkbox: false,
        menu_at: Point::default(),
        focus: cx.focus_handle(),
        restore_focus: None,
    });
    view.update(cx, |this, cx| this.refresh(window, cx));
    let this = view.read(cx);
    (this.shown.is_some() && !this.held).then(|| view.clone())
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
    /// Not drawn and without the keyboard for now; what is typed and chosen stays.
    held: bool,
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

/// Parses `#rgb`, `#rrggbb`, or `#rrggbbaa` into a packed `0xRRGGBBAA` `u32`.
fn parse_hex_rgba(raw: &str) -> Option<u32> {
    let hex = raw.trim().strip_prefix('#')?;
    match hex.len() {
        3 => {
            let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
            let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
            let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
            Some(u32::from_be_bytes([r, g, b, 0xff]))
        }
        6 => {
            let rgb = u32::from_str_radix(hex, 16).ok()?;
            Some((rgb << 8) | 0xff)
        }
        8 => u32::from_str_radix(hex, 16).ok(),
        _ => None,
    }
}

/// Resolves a `ui-tree.schema.json` color value (hex string, theme token name, or `{token|hex}`
/// object) to a GPUI `Hsla`.
fn parse_ui_color(value: &Value, theme: &ThemeTokens) -> Option<Hsla> {
    let token_or_hex = value
        .as_str()
        .or_else(|| value.get("hex").and_then(Value::as_str))
        .or_else(|| value.get("token").and_then(Value::as_str))
        .or_else(|| value.get("val").and_then(Value::as_str))?;
    if let Some(packed) = parse_hex_rgba(token_or_hex) {
        return Some(Hsla::from(rgba(packed)));
    }
    Some(match token_or_hex {
        "background" => theme.background,
        "foreground" => theme.foreground,
        "card" => theme.card,
        "muted" => theme.muted,
        "muted-foreground" => theme.muted_foreground,
        "popover" => theme.popover,
        "popover-foreground" => theme.popover_foreground,
        "border" => theme.border,
        "input" => theme.input,
        "ring" => theme.ring,
        "primary" => theme.primary,
        "primary-foreground" => theme.primary_foreground,
        "primary-soft" => theme.primary_soft,
        "primary-tint" => theme.primary_tint,
        "primary-line" => theme.primary_line,
        "primary-deep" => theme.primary_deep,
        "secondary" => theme.secondary,
        "secondary-foreground" => theme.secondary_foreground,
        "accent" => theme.accent,
        "accent-foreground" => theme.accent_foreground,
        "destructive" | "error" => theme.destructive,
        "destructive-foreground" | "error-foreground" => theme.destructive_foreground,
        "success" => theme.success,
        "success-foreground" => theme.success_foreground,
        "warning" => theme.warning,
        "warning-foreground" => theme.warning_foreground,
        _ => return None,
    })
}

/// Computes the next selection list when clicking `row_id` under `mode` (`"none"`, `"single"`, `"multiple"`).
fn next_row_selection(current: &[String], row_id: &str, mode: &str) -> Vec<String> {
    match mode {
        "none" => Vec::new(),
        "multiple" => {
            let mut next = current.to_vec();
            if let Some(pos) = next.iter().position(|id| id == row_id) {
                next.remove(pos);
            } else {
                next.push(row_id.to_owned());
            }
            next
        }
        _ => vec![row_id.to_owned()],
    }
}

/// Computes the next sort direction when clicking column `col` given current `(column, direction)`.
fn next_sort_direction(current_col: Option<&str>, current_dir: Option<&str>, col: &str) -> &'static str {
    if current_col == Some(col) && current_dir == Some("ascending") {
        "descending"
    } else {
        "ascending"
    }
}

/// Strips HTML tags and collapses whitespace for a safe, plain-text `web-view` HTML preview.
fn strip_html_preview(html: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    let mut last_ws = true;
    for ch in html.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                if !last_ws && out.chars().count() < max_chars {
                    out.push(' ');
                    last_ws = true;
                }
            }
            c if !in_tag => {
                if c.is_whitespace() {
                    if !last_ws && out.chars().count() < max_chars {
                        out.push(' ');
                        last_ws = true;
                    }
                } else {
                    if out.chars().count() >= max_chars {
                        out.push('\u{2026}');
                        break;
                    }
                    out.push(c);
                    last_ws = false;
                }
            }
            _ => {}
        }
    }
    out.trim().to_owned()
}

/// Plain-language title for a `ui-tree.schema.json` `embed.component` id.
fn embed_component_title(component: &str) -> SharedString {
    use zn_i18n::MsgId;
    zn_ui_theme::tr(match component {
        "note-editor" => MsgId::ChromePluginHostNoteEditor,
        "item-box" => MsgId::ChromePluginHostItemDetails,
        "abstract-box" => MsgId::ItemPaneSecAbstract,
        "attachments-box" => MsgId::ItemPaneSecAttachments,
        "notes-box" => MsgId::ItemPaneSecNotes,
        "tags-box" => MsgId::ItemPaneSecTags,
        "related-box" => MsgId::ChromePluginHostRelatedItems,
        "libraries-collections-box" => MsgId::ItemPaneSecLibrariesCollections,
        "attachment-preview" => MsgId::ChromePluginHostAttachPreview,
        "attachment-annotations" => MsgId::ReaderTabAnnotations,
        "item-picker" => MsgId::ChromePluginHostItemPicker,
        "collection-picker" => MsgId::ChromePluginHostColPicker,
        "search-builder" => MsgId::ChromePluginHostSearchBuilder,
        "style-picker" => MsgId::ChromePluginHostStylePicker,
        _ => MsgId::ChromePluginHostEmbeddedComp,
    })
}

impl PluginHostDialogs {
    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(host) = self.state.read(cx).try_plugin_ui_host() {
            self.host = Some(host);
        }
        let was_held = self.held;
        self.held = self.state.read(cx).holds_plugin_ui();
        if self.held {
            if !was_held {
                self.give_keys_back(window, cx);
            }
            return;
        }
        let Some(host) = self.host.clone() else {
            return;
        };
        // After a wait everything is looked at again, and the dialog on top gets the keyboard back.
        let seen = if was_held { 0 } else { self.surface.revision };
        let Some(surface) = host.surface_since(seen) else {
            return;
        };
        self.surface = surface;
        let shown = match self.surface.request.as_ref().and_then(UiAction::request_id) {
            Some(request) => Some(Shown::Request(request)),
            None => self.surface.dialogs.last().map(|d| Shown::Dialog(d.instance)),
        };
        let appeared = shown != self.shown;
        if was_held || (appeared && self.shown.is_none()) {
            self.restore_focus = window.focused(cx);
        }
        if appeared {
            self.shown = shown;
            self.fields.clear();
            self.local.clear();
            self.checkbox = false;
            self.menu_at = window.mouse_position();
        }
        let first = self.sync_fields(&host, cx);
        if appeared || was_held {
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

    /// The keyboard must not stay in a dialog that is not drawn.
    fn give_keys_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let inside = self.focus.contains_focused(window, cx)
            || self
                .fields
                .values()
                .any(|field| field.input.read(cx).focus_handle(cx).is_focused(window));
        if inside {
            match self.restore_focus.take() {
                Some(handle) => window.focus(&handle, cx),
                None => window.blur(cx),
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
                            zn_ui_theme::tr(zn_i18n::MsgId::StateCouldNotOpenLink),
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

    fn selected_rows(&self, path: &str, node: &Value) -> Vec<String> {
        if let Some(FormValue::Texts(ids)) = self.local.get(path) {
            return ids.clone();
        }
        node.get("selected")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    }

    fn current_sort(&self, path: &str, node: &Value) -> (Option<String>, Option<String>) {
        if let Some(FormValue::Text(spec)) = self.local.get(&format!("{path}#sort")) {
            if let Some((col, dir)) = spec.split_once(':') {
                return (Some(col.to_owned()), Some(dir.to_owned()));
            }
        }
        let col = node
            .pointer("/sort/column")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let dir = node
            .pointer("/sort/direction")
            .and_then(Value::as_str)
            .map(str::to_owned);
        (col, dir)
    }

    fn click_row(&mut self, path: &str, row_id: String, double_click: bool, cx: &mut Context<Self>) {
        let Some(node) = self
            .top_dialog()
            .and_then(|d| node_at(&d.tree.root, path))
            .cloned()
        else {
            return;
        };
        let mode = node
            .get("selection")
            .and_then(Value::as_str)
            .unwrap_or_else(|| {
                if handler(&node, "select").is_some() {
                    "single"
                } else {
                    "none"
                }
            });
        if mode != "none" {
            let current = self.selected_rows(path, &node);
            let next = next_row_selection(&current, &row_id, mode);
            self.local
                .insert(path.to_owned(), FormValue::Texts(next.clone()));
            if let Some(h) = handler(&node, "select") {
                self.emit(&node, h, "select", json!({ "tag": "selection", "val": next }), cx);
            }
            cx.notify();
        }
        if (double_click || mode == "none") && handler(&node, "activate").is_some() {
            if let Some(h) = handler(&node, "activate") {
                self.emit(&node, h, "activate", json!({ "tag": "row", "val": row_id }), cx);
            }
        }
    }

    fn sort_table(&mut self, path: &str, column: String, cx: &mut Context<Self>) {
        let Some(node) = self
            .top_dialog()
            .and_then(|d| node_at(&d.tree.root, path))
            .cloned()
        else {
            return;
        };
        let (cur_col, cur_dir) = self.current_sort(path, &node);
        let next_dir = next_sort_direction(cur_col.as_deref(), cur_dir.as_deref(), &column);
        self.local.insert(
            format!("{path}#sort"),
            FormValue::Text(format!("{column}:{next_dir}")),
        );
        if let Some(h) = handler(&node, "sort") {
            self.emit(
                &node,
                h,
                "sort",
                json!({ "tag": "sort", "val": { "column": column, "direction": next_dir } }),
                cx,
            );
        }
        cx.notify();
    }

    fn hit_canvas(&mut self, path: &str, hit_id: String, cx: &mut Context<Self>) {
        let Some(node) = self
            .top_dialog()
            .and_then(|d| node_at(&d.tree.root, path))
            .cloned()
        else {
            return;
        };
        if let Some(h) = handler(&node, "pointer-down") {
            self.emit(&node, h, "pointer-down", json!({ "tag": "hit", "val": hit_id }), cx);
        } else if let Some(h) = handler(&node, "press") {
            self.emit(&node, h, "press", json!({ "tag": "hit", "val": hit_id }), cx);
        }
    }

    fn handle_key(&mut self, ks: &Keystroke, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(shown) = self.shown else {
            return false;
        };
        if let Some(reverse) = is_tab_key(ks) {
            super::trap_focus_in_container(&self.focus, reverse, window, cx);
            return true;
        }
        let m = &ks.modifiers;
        let is_menu = matches!(shown, Shown::Request(_))
            && matches!(
                self.surface.request.as_ref(),
                Some(UiAction::PopupMenu { .. })
            );
        if is_menu && !m.modified() {
            if ks.key.eq_ignore_ascii_case("down") {
                super::trap_focus_in_container(&self.focus, false, window, cx);
                return true;
            }
            if ks.key.eq_ignore_ascii_case("up") {
                super::trap_focus_in_container(&self.focus, true, window, cx);
                return true;
            }
        }
        if !m.control && !m.platform && !m.alt && ks.key.eq_ignore_ascii_case("escape") {
            match shown {
                Shown::Request(request) => {
                    let answer = match self.surface.request.as_ref() {
                        Some(UiAction::Alert { .. }) => Some(UiAnswer::Ack),
                        Some(UiAction::Confirm { .. }) => Some(UiAnswer::Confirm {
                            accepted: false,
                            checkbox: self.checkbox,
                        }),
                        Some(UiAction::Prompt { .. }) => Some(UiAnswer::Prompt(None)),
                        Some(UiAction::PopupMenu { .. }) => Some(UiAnswer::Menu(None)),
                        _ => None,
                    };
                    if let Some(ans) = answer {
                        self.answer(request, ans, cx);
                        return true;
                    }
                }
                Shown::Dialog(instance) => {
                    self.close_or_press(instance, None, true, cx);
                    return true;
                }
            }
        }
        if !m.modified() && ks.key.eq_ignore_ascii_case("enter") && self.focus.is_focused(window) {
            match shown {
                Shown::Request(request) => {
                    let answer = match self.surface.request.as_ref() {
                        Some(UiAction::Alert { .. }) => Some(UiAnswer::Ack),
                        Some(UiAction::Confirm { .. }) => Some(UiAnswer::Confirm {
                            accepted: true,
                            checkbox: self.checkbox,
                        }),
                        Some(UiAction::Prompt { .. }) => {
                            let text = self
                                .fields
                                .get("")
                                .map(|f| f.input.read(cx).text().to_owned());
                            Some(UiAnswer::Prompt(text))
                        }
                        _ => None,
                    };
                    if let Some(ans) = answer {
                        self.answer(request, ans, cx);
                        return true;
                    }
                }
                Shown::Dialog(_) => {
                    if let Some(dialog) = self.top_dialog() {
                        if let Some(b) = dialog.buttons.iter().find(|b| b.is_default && !b.disabled)
                        {
                            let (instance, id, closes) = (dialog.instance, b.id.clone(), b.closes);
                            self.close_or_press(instance, Some(&id), closes, cx);
                            return true;
                        }
                    }
                }
            }
        }
        false
    }

    fn on_key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.handle_key(&ev.keystroke, window, cx) {
            cx.stop_propagation();
        }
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
            .rounded(px(theme.radius_md))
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
                let mut row = div()
                    .id(SharedString::from(format!("plugin-tablist-{path}")))
                    .role(Role::TabList)
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(4.));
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
                        .role(Role::Tab)
                        .aria_selected(index == at)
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
                .rounded(px(theme.radius_md))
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
                    zn_ui_theme::tr(zn_i18n::MsgId::ReaderWorking).to_string()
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
                let label = text_of(node, "label");
                let mut toggle = toggle_switch(id, on, theme).aria_label(label.clone());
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
                    .child(line(label, 12.5, false))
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
            "list-view" => self.render_list_view(node, path, disabled, theme, cx),
            "table" => self.render_table(node, path, disabled, theme, cx),
            "canvas" => self.render_canvas(node, path, disabled, theme, cx),
            "web-view" => self.render_web_view(node, path, theme, cx),
            "embed" => self.render_embed(node, theme, cx),
            _ => line(
                zn_ui_theme::tr(zn_i18n::MsgId::ChromePluginHostCannotShow).to_string(),
                12.,
                true,
            )
            .into_any_element(),
        }
    }

    fn render_list_view(
        &self,
        node: &Value,
        path: &str,
        disabled: bool,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selected = self.selected_rows(path, node);
        let empty_text = {
            let t = text_of(node, "empty");
            if t.is_empty() {
                zn_ui_theme::tr(zn_i18n::MsgId::ListEmptyTitle).to_string()
            } else {
                t
            }
        };
        let mut box_el = div()
            .id(SharedString::from(format!("plugin-list-{path}")))
            .role(Role::List)
            .w_full()
            .max_h(px(crate::grow(theme.scale, 260.)))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(theme.border_soft)
            .bg(theme.background)
            .p(px(4.));

        match node.get("rows") {
            Some(Value::Array(rows)) if !rows.is_empty() => {
                for (index, row) in rows.iter().enumerate() {
                    let row_id = row
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    let depth = row.get("depth").and_then(Value::as_u64).unwrap_or(0).min(8) as f32;
                    let row_disabled = disabled || node_flag(row, "disabled");
                    let is_selected = selected.iter().any(|s| s == &row_id);
                    let mut row_el = div()
                        .id(SharedString::from(format!("plugin-list-{path}-row-{index}")))
                        .role(Role::ListItem)
                        .aria_selected(is_selected)
                        .w_full()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .pl(px(8. + depth * 14.))
                        .pr(px(8.))
                        .py(px(5.))
                        .rounded(px(theme.radius_sm))
                        .text_size(px(12.5 * theme.scale))
                        .text_color(if row_disabled {
                            theme.muted_foreground
                        } else {
                            theme.popover_foreground
                        });
                    if is_selected {
                        row_el = row_el.bg(theme.primary_soft);
                    }
                    if let Some(content) = row.get("content") {
                        row_el = row_el.child(self.render_node(
                            content,
                            &format!("{path}/row-{index}"),
                            theme,
                            cx,
                        ));
                    } else if let Some(cells) = row.get("cells").and_then(Value::as_array) {
                        for (ci, cell) in cells.iter().enumerate() {
                            if let Some(cell_content) = cell.get("content") {
                                row_el = row_el.child(self.render_node(
                                    cell_content,
                                    &format!("{path}/row-{index}/cell-{ci}"),
                                    theme,
                                    cx,
                                ));
                            } else {
                                let label = text_of(cell, "text");
                                let mut cell_el = div().child(label);
                                if node_flag(cell, "bold") {
                                    cell_el = cell_el.font_weight(FontWeight::SEMIBOLD);
                                }
                                if let Some(c) = cell.get("color").and_then(|v| parse_ui_color(v, theme)) {
                                    cell_el = cell_el.text_color(c);
                                }
                                row_el = row_el.child(cell_el);
                            }
                        }
                    } else {
                        row_el = row_el.child(row_id.clone());
                    }
                    if !row_disabled {
                        let path_owned = path.to_owned();
                        let rid = row_id.clone();
                        let ring = focus_ring_shadows(theme);
                        row_el = row_el
                            .tab_index(0)
                            .cursor_pointer()
                            .hover(|s| s.bg(theme.muted))
                            .focus_visible(move |s| s.shadow(ring))
                            .on_click(cx.listener(move |this, ev: &gpui::ClickEvent, _, cx| {
                                this.click_row(
                                    &path_owned,
                                    rid.clone(),
                                    ev.click_count() >= 2,
                                    cx,
                                );
                            }));
                    }
                    box_el = box_el.child(row_el);
                }
            }
            Some(Value::Object(virt)) => {
                let count = virt.get("count").and_then(Value::as_u64).unwrap_or(0);
                let msg = if count == 0 {
                    empty_text
                } else {
                    zn_ui_theme::tr_plural(
                        zn_i18n::MsgId::ChromePluginHostItemCount,
                        count,
                        &[("count", zn_i18n::Arg::Int(count as i64))],
                    )
                    .to_string()
                };
                box_el = box_el.child(
                    div()
                        .p(px(10.))
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(msg),
                );
            }
            _ => {
                box_el = box_el.child(
                    div()
                        .p(px(10.))
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(empty_text),
                );
            }
        }
        box_el.into_any_element()
    }

    fn render_table(
        &self,
        node: &Value,
        path: &str,
        disabled: bool,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let all_columns = node
            .get("columns")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        let visible_cols: Vec<(usize, &Value)> = all_columns
            .iter()
            .enumerate()
            .filter(|(_, col)| !node_flag(col, "hidden"))
            .collect();
        let show_header = node.get("header").and_then(Value::as_bool).unwrap_or(true);
        let striped = node_flag(node, "striped");
        let selected = self.selected_rows(path, node);
        let (sort_col, sort_dir) = self.current_sort(path, node);

        let mut container = div()
            .id(SharedString::from(format!("plugin-table-{path}")))
            .role(Role::Table)
            .w_full()
            .flex()
            .flex_col()
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(theme.border_soft)
            .bg(theme.background)
            .overflow_hidden();

        if show_header && !visible_cols.is_empty() {
            let mut header = div()
                .w_full()
                .flex()
                .items_center()
                .gap(px(6.))
                .px(px(8.))
                .py(px(6.))
                .bg(theme.muted)
                .border_b_1()
                .border_color(theme.border_soft);
            for (ci, (_, col)) in visible_cols.iter().enumerate() {
                let key = col
                    .get("key")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let mut label = text_of(col, "label");
                if label.is_empty() {
                    label = key.clone();
                }
                if sort_col.as_deref() == Some(key.as_str()) {
                    let arrow = if sort_dir.as_deref() == Some("descending") {
                        " \u{25BE}"
                    } else {
                        " \u{25B4}"
                    };
                    label.push_str(arrow);
                }
                let mut cell = div()
                    .id(SharedString::from(format!("plugin-tbl-hdr-{path}-{ci}")))
                    .role(Role::ColumnHeader)
                    .aria_label(label.clone())
                    .flex_1()
                    .min_w_0()
                    .text_size(px(11.5 * theme.scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.muted_foreground)
                    .child(label);
                if let Some(w) = col.get("width").and_then(Value::as_f64) {
                    cell = cell.flex_none().w(px(w.clamp(36., 320.) as f32));
                }
                if node_flag(col, "sortable") && !disabled {
                    let path_owned = path.to_owned();
                    let col_key = key.clone();
                    let ring = focus_ring_shadows(theme);
                    cell = cell
                        .tab_index(0)
                        .cursor_pointer()
                        .hover(|s| s.text_color(theme.foreground))
                        .focus_visible(move |s| s.shadow(ring))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.sort_table(&path_owned, col_key.clone(), cx);
                        }));
                }
                header = header.child(cell);
            }
            container = container.child(header);
        }

        let empty_text = {
            let t = text_of(node, "empty");
            if t.is_empty() {
                zn_ui_theme::tr(zn_i18n::MsgId::PluginViewNoRows).to_string()
            } else {
                t
            }
        };
        let mut body = div()
            .id(SharedString::from(format!("plugin-tbl-body-{path}")))
            .w_full()
            .max_h(px(crate::grow(theme.scale, 240.)))
            .overflow_y_scroll()
            .flex()
            .flex_col();

        match node.get("rows") {
            Some(Value::Array(rows)) if !rows.is_empty() => {
                for (index, row) in rows.iter().enumerate() {
                    let row_id = row
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    let depth = row.get("depth").and_then(Value::as_u64).unwrap_or(0).min(8) as f32;
                    let row_disabled = disabled || node_flag(row, "disabled");
                    let is_selected = selected.iter().any(|s| s == &row_id);
                    let mut row_el = div()
                        .id(SharedString::from(format!("plugin-tbl-{path}-row-{index}")))
                        .role(Role::Row)
                        .aria_selected(is_selected)
                        .w_full()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .px(px(8.))
                        .py(px(5.))
                        .border_b_1()
                        .border_color(theme.border_soft)
                        .text_size(px(12. * theme.scale))
                        .text_color(if row_disabled {
                            theme.muted_foreground
                        } else {
                            theme.popover_foreground
                        });
                    if is_selected {
                        row_el = row_el.bg(theme.primary_soft);
                    } else if striped && index % 2 == 1 {
                        row_el = row_el.bg(theme.card);
                    }

                    let cells = row
                        .get("cells")
                        .and_then(Value::as_array)
                        .map_or(&[][..], Vec::as_slice);
                    for (vis_idx, (col_idx, col)) in visible_cols.iter().enumerate() {
                        let cell_val = cells.get(*col_idx);
                        let mut cell_el = div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(4.));
                        if vis_idx == 0 && depth > 0.0 {
                            cell_el = cell_el.pl(px(depth * 14.));
                        }
                        if let Some(w) = col.get("width").and_then(Value::as_f64) {
                            cell_el = cell_el.flex_none().w(px(w.clamp(36., 320.) as f32));
                        }
                        if let Some(cv) = cell_val {
                            if let Some(content) = cv.get("content") {
                                cell_el = cell_el.child(self.render_node(
                                    content,
                                    &format!("{path}/row-{index}/cell-{col_idx}"),
                                    theme,
                                    cx,
                                ));
                            } else {
                                if let Some(icon_name) = cv
                                    .get("icon")
                                    .and_then(|v| v.as_str().or_else(|| v.get("builtin")?.as_str()))
                                {
                                    cell_el = cell_el.child(icon(icon_name, 12., theme.muted_foreground));
                                }
                                let mut text_el = div().child(text_of(cv, "text"));
                                if node_flag(cv, "bold") {
                                    text_el = text_el.font_weight(FontWeight::SEMIBOLD);
                                }
                                if let Some(c) = cv.get("color").and_then(|v| parse_ui_color(v, theme)) {
                                    text_el = text_el.text_color(c);
                                }
                                cell_el = cell_el.child(text_el);
                            }
                        }
                        row_el = row_el.child(cell_el);
                    }

                    if !row_disabled {
                        let path_owned = path.to_owned();
                        let rid = row_id.clone();
                        let ring = focus_ring_shadows(theme);
                        row_el = row_el
                            .tab_index(0)
                            .cursor_pointer()
                            .hover(|s| s.bg(theme.muted))
                            .focus_visible(move |s| s.shadow(ring))
                            .on_click(cx.listener(move |this, ev: &gpui::ClickEvent, _, cx| {
                                this.click_row(
                                    &path_owned,
                                    rid.clone(),
                                    ev.click_count() >= 2,
                                    cx,
                                );
                            }));
                    }
                    body = body.child(row_el);
                }
            }
            Some(Value::Object(virt)) => {
                let count = virt.get("count").and_then(Value::as_u64).unwrap_or(0);
                let msg = if count == 0 {
                    empty_text
                } else {
                    zn_ui_theme::tr_plural(
                        zn_i18n::MsgId::ChromePluginHostRowCount,
                        count,
                        &[("count", zn_i18n::Arg::Int(count as i64))],
                    )
                    .to_string()
                };
                body = body.child(
                    div()
                        .p(px(10.))
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(msg),
                );
            }
            _ => {
                body = body.child(
                    div()
                        .p(px(10.))
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(empty_text),
                );
            }
        }
        container.child(body).into_any_element()
    }

    fn render_canvas(
        &self,
        node: &Value,
        path: &str,
        disabled: bool,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let raw_w = node.get("width").and_then(Value::as_f64).unwrap_or(320.) as f32;
        let raw_h = node.get("height").and_then(Value::as_f64).unwrap_or(180.) as f32;
        let width = raw_w.clamp(60., 760.);
        let height = raw_h.clamp(40., 420.);

        let mut surface = div()
            .id(SharedString::from(format!("plugin-canvas-{path}")))
            .relative()
            .w(px(width))
            .h(px(height))
            .overflow_hidden()
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(theme.border_soft)
            .bg(node
                .get("background")
                .and_then(|v| parse_ui_color(v, theme))
                .unwrap_or(theme.card));

        #[derive(Clone, Copy)]
        struct Xform {
            tx: f32,
            ty: f32,
            scale: f32,
            opacity: f32,
        }
        let mut stack = vec![Xform {
            tx: 0.,
            ty: 0.,
            scale: 1.,
            opacity: 1.,
        }];

        let ops = node
            .get("ops")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        for (idx, op) in ops.iter().enumerate() {
            let cur = stack.last().copied().unwrap_or(Xform {
                tx: 0.,
                ty: 0.,
                scale: 1.,
                opacity: 1.,
            });
            let kind = op.get("op").and_then(Value::as_str).unwrap_or("");
            match kind {
                "push-group" => {
                    let next = Xform {
                        tx: cur.tx
                            + op.get("translateX").and_then(Value::as_f64).unwrap_or(0.) as f32
                                * cur.scale,
                        ty: cur.ty
                            + op.get("translateY").and_then(Value::as_f64).unwrap_or(0.) as f32
                                * cur.scale,
                        scale: cur.scale
                            * op.get("scale").and_then(Value::as_f64).unwrap_or(1.) as f32,
                        opacity: (cur.opacity
                            * op.get("opacity").and_then(Value::as_f64).unwrap_or(1.) as f32)
                            .clamp(0., 1.),
                    };
                    stack.push(next);
                }
                "pop-group" => {
                    if stack.len() > 1 {
                        stack.pop();
                    }
                }
                "rect" => {
                    let x = cur.tx + op.get("x").and_then(Value::as_f64).unwrap_or(0.) as f32 * cur.scale;
                    let y = cur.ty + op.get("y").and_then(Value::as_f64).unwrap_or(0.) as f32 * cur.scale;
                    let w = (op.get("width").and_then(Value::as_f64).unwrap_or(0.) as f32 * cur.scale).max(1.);
                    let h = (op.get("height").and_then(Value::as_f64).unwrap_or(0.) as f32 * cur.scale).max(1.);
                    let radius = op.get("cornerRadius").and_then(Value::as_f64).unwrap_or(0.) as f32 * cur.scale;
                    let style = op.get("style");
                    let opacity = (cur.opacity
                        * style
                            .and_then(|s| s.get("opacity"))
                            .and_then(Value::as_f64)
                            .unwrap_or(1.) as f32)
                        .clamp(0., 1.);
                    let mut shape = div()
                        .id(SharedString::from(format!("plugin-canvas-{path}-op-{idx}")))
                        .absolute()
                        .left(px(x))
                        .top(px(y))
                        .w(px(w))
                        .h(px(h))
                        .rounded(px(radius))
                        .opacity(opacity);
                    if let Some(fill) = style
                        .and_then(|s| s.get("fill"))
                        .and_then(|c| parse_ui_color(c, theme))
                    {
                        shape = shape.bg(fill);
                    }
                    if let Some(stroke_color) = style
                        .and_then(|s| s.pointer("/stroke/color"))
                        .and_then(|c| parse_ui_color(c, theme))
                    {
                        shape = shape.border_1().border_color(stroke_color);
                    }
                    if !disabled {
                        if let Some(hit) = style.and_then(|s| s.get("hit")).and_then(Value::as_str) {
                            let path_owned = path.to_owned();
                            let hit_id = hit.to_owned();
                            shape = shape.cursor_pointer().on_click(cx.listener(
                                move |this, _, _, cx| this.hit_canvas(&path_owned, hit_id.clone(), cx),
                            ));
                        }
                    }
                    surface = surface.child(shape);
                }
                "ellipse" => {
                    let cx_pos = cur.tx + op.get("cx").and_then(Value::as_f64).unwrap_or(0.) as f32 * cur.scale;
                    let cy_pos = cur.ty + op.get("cy").and_then(Value::as_f64).unwrap_or(0.) as f32 * cur.scale;
                    let rx = (op.get("rx").and_then(Value::as_f64).unwrap_or(0.) as f32 * cur.scale).max(1.);
                    let ry = (op.get("ry").and_then(Value::as_f64).unwrap_or(0.) as f32 * cur.scale).max(1.);
                    let style = op.get("style");
                    let opacity = (cur.opacity
                        * style
                            .and_then(|s| s.get("opacity"))
                            .and_then(Value::as_f64)
                            .unwrap_or(1.) as f32)
                        .clamp(0., 1.);
                    let mut shape = div()
                        .id(SharedString::from(format!("plugin-canvas-{path}-op-{idx}")))
                        .absolute()
                        .left(px(cx_pos - rx))
                        .top(px(cy_pos - ry))
                        .w(px(rx * 2.))
                        .h(px(ry * 2.))
                        .rounded_full()
                        .opacity(opacity);
                    if let Some(fill) = style
                        .and_then(|s| s.get("fill"))
                        .and_then(|c| parse_ui_color(c, theme))
                    {
                        shape = shape.bg(fill);
                    }
                    if let Some(stroke_color) = style
                        .and_then(|s| s.pointer("/stroke/color"))
                        .and_then(|c| parse_ui_color(c, theme))
                    {
                        shape = shape.border_1().border_color(stroke_color);
                    }
                    if !disabled {
                        if let Some(hit) = style.and_then(|s| s.get("hit")).and_then(Value::as_str) {
                            let path_owned = path.to_owned();
                            let hit_id = hit.to_owned();
                            shape = shape.cursor_pointer().on_click(cx.listener(
                                move |this, _, _, cx| this.hit_canvas(&path_owned, hit_id.clone(), cx),
                            ));
                        }
                    }
                    surface = surface.child(shape);
                }
                "line" => {
                    let x1 = cur.tx + op.get("x1").and_then(Value::as_f64).unwrap_or(0.) as f32 * cur.scale;
                    let y1 = cur.ty + op.get("y1").and_then(Value::as_f64).unwrap_or(0.) as f32 * cur.scale;
                    let x2 = cur.tx + op.get("x2").and_then(Value::as_f64).unwrap_or(0.) as f32 * cur.scale;
                    let y2 = cur.ty + op.get("y2").and_then(Value::as_f64).unwrap_or(0.) as f32 * cur.scale;
                    let stroke_w = op
                        .pointer("/style/stroke/width")
                        .and_then(Value::as_f64)
                        .unwrap_or(1.5) as f32;
                    let color = op
                        .pointer("/style/stroke/color")
                        .and_then(|c| parse_ui_color(c, theme))
                        .unwrap_or(theme.border);
                    let min_x = x1.min(x2);
                    let min_y = y1.min(y2);
                    let w = (x2 - x1).abs().max(stroke_w);
                    let h = (y2 - y1).abs().max(stroke_w);
                    surface = surface.child(
                        div()
                            .absolute()
                            .left(px(min_x))
                            .top(px(min_y))
                            .w(px(w))
                            .h(px(h))
                            .bg(color)
                            .opacity(cur.opacity),
                    );
                }
                "text" => {
                    let x = cur.tx + op.get("x").and_then(Value::as_f64).unwrap_or(0.) as f32 * cur.scale;
                    let y = cur.ty + op.get("y").and_then(Value::as_f64).unwrap_or(0.) as f32 * cur.scale;
                    let size = match op.get("size").and_then(Value::as_str) {
                        Some("xs") => 10.5,
                        Some("sm") => 11.5,
                        Some("lg") => 14.5,
                        Some("xl") => 16.5,
                        Some("xl2") => 19.,
                        Some("xl3") => 22.,
                        _ => 12.5,
                    };
                    let color = op
                        .get("color")
                        .and_then(|c| parse_ui_color(c, theme))
                        .unwrap_or(theme.foreground);
                    let mut label = div()
                        .id(SharedString::from(format!("plugin-canvas-{path}-op-{idx}")))
                        .absolute()
                        .left(px(x))
                        .top(px(y))
                        .text_size(px(size * theme.scale))
                        .text_color(color)
                        .opacity(cur.opacity)
                        .child(text_of(op, "text"));
                    if matches!(op.get("weight").and_then(Value::as_str), Some("semibold" | "bold")) {
                        label = label.font_weight(FontWeight::SEMIBOLD);
                    }
                    if op.get("family").and_then(Value::as_str) == Some("mono") {
                        label = label.font_family(theme.font_mono.clone());
                    }
                    if !disabled {
                        if let Some(hit) = op.get("hit").and_then(Value::as_str) {
                            let path_owned = path.to_owned();
                            let hit_id = hit.to_owned();
                            label = label.cursor_pointer().on_click(cx.listener(
                                move |this, _, _, cx| this.hit_canvas(&path_owned, hit_id.clone(), cx),
                            ));
                        }
                    }
                    surface = surface.child(label);
                }
                _ => {}
            }
        }
        surface.into_any_element()
    }

    fn render_web_view(
        &self,
        node: &Value,
        path: &str,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let source = node.get("source");
        let mut card = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.))
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(theme.border_soft)
            .bg(theme.card)
            .p(px(10.));

        if let Some(url) = source.and_then(|s| s.get("url")).and_then(Value::as_str) {
            card = card.child(
                div()
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(url.to_owned()),
            );
            if super::mj_is_safe_http_url(url) {
                let target = url.to_owned();
                card = card.child(
                    div().flex().child(
                        button(
                            SharedString::from(format!("plugin-webview-open-{path}")),
                            zn_ui_theme::tr(zn_i18n::MsgId::ChromeOpenInBrowser),
                            Some("external-link"),
                            ButtonVariant::Outline,
                            26.,
                            theme,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Err(err) = super::open_browser_url(&target, cx) {
                                this.state.update(cx, |st, cx| {
                                    st.toast(
                                        zn_ui_theme::tr(zn_i18n::MsgId::StateCouldNotOpenLink),
                                        Some(err),
                                        zn_ui_state::ToastKind::Error,
                                        cx,
                                    );
                                });
                            }
                        })),
                    ),
                );
            }
        } else if let Some(html) = source.and_then(|s| s.get("html")).and_then(Value::as_str) {
            let preview = strip_html_preview(html, 600);
            let text = if preview.is_empty() {
                zn_ui_theme::tr(zn_i18n::MsgId::ChromePluginHostEmptyWeb).to_string()
            } else {
                preview
            };
            card = card
                .child(
                    div()
                        .id(SharedString::from(format!("plugin-webview-html-{path}")))
                        .max_h(px(crate::grow(theme.scale, 180.)))
                        .overflow_y_scroll()
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.popover_foreground)
                        .child(text),
                )
                .child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromePluginPlainText)),
                );
        } else {
            let asset_default = zn_ui_theme::tr(zn_i18n::MsgId::ChromePluginHostPluginContent);
            let asset = source
                .and_then(|s| s.get("asset"))
                .and_then(Value::as_str)
                .unwrap_or(asset_default.as_ref());
            card = card.child(
                div()
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(zn_ui_theme::tf(
                    zn_i18n::MsgId::ChromePluginWebCannotEmbed,
                    &[("asset", zn_i18n::Arg::Ltr(&asset))],
                )),
            );
        }
        card.into_any_element()
    }

    fn render_embed(&self, node: &Value, theme: &ThemeTokens, cx: &App) -> AnyElement {
        let component = node
            .get("component")
            .and_then(Value::as_str)
            .unwrap_or("");
        let title = embed_component_title(component);
        let item_key = node
            .pointer("/params/itemKey")
            .and_then(Value::as_str)
            .map(str::to_owned);

        let detail_line = {
            let st = self.state.read(cx);
            match (component, item_key.as_deref()) {
                (_, Some(key)) => st
                    .items
                    .iter()
                    .find(|i| i.key == key)
                    .map(|item| {
                        if item.creators_summary.is_empty() {
                            item.title.clone()
                        } else {
                            format!("{} — {}", item.title, item.creators_summary)
                        }
                    })
                    .unwrap_or_else(|| {
                        zn_ui_theme::tf(
                            zn_i18n::MsgId::ChromePluginHostSelectedItem,
                            &[("key", zn_i18n::Arg::Ltr(key))],
                        )
                        .to_string()
                    }),
                ("collection-picker" | "libraries-collections-box", None) => {
                    let count = st.collections.len();
                    zn_ui_theme::tr_plural(
                        zn_i18n::MsgId::ChromePluginHostColAvailCount,
                        count as u64,
                        &[("count", zn_i18n::Arg::Int(count as i64))],
                    )
                    .to_string()
                }
                _ => zn_ui_theme::tr(zn_i18n::MsgId::ChromePluginHostMainWinOnly).to_string(),
            }
        };

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(4.))
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(theme.border_soft)
            .bg(theme.card)
            .p(px(10.))
            .child(
                div()
                    .text_size(px(12.5 * theme.scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.popover_foreground)
                    .child(title),
            )
            .child(
                div()
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(detail_line),
            )
            .into_any_element()
    }

    /// The centred card over the window. `modal` dims and blocks what is behind.
    fn card(
        &self,
        width: f32,
        modal: bool,
        role: Role,
        label: String,
        theme: &ThemeTokens,
        body: AnyElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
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
                    .debug_selector(|| "plugin-host-card".into())
                    .track_focus(&self.focus)
                    .tab_group()
                    .role(role)
                    .aria_label(label)
                    .on_key_down(cx.listener(Self::on_key_down))
                    .occlude()
                    .relative()
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .w_full()
                    .max_w(px(crate::grow(theme.scale, width)))
                    .max_h_full()
                    .overflow_y_scroll()
                    .rounded(px(theme.radius_lg))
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
                    .id(SharedString::from(format!("plugin-dialog-heading-{plugin_id}")))
                    .role(Role::Heading)
                    .aria_level(2)
                    .aria_label(title.to_owned())
                    .text_size(px(15. * theme.scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.popover_foreground)
                    .child(title.to_owned()),
            )
            .child(
                div()
                    .text_size(px(11. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(zn_ui_theme::tf(
                    zn_i18n::MsgId::ChromePluginFrom,
                    &[("name", zn_i18n::Arg::Text(&self.plugin_name(plugin_id, cx)))],
                )),
            )
    }

    fn render_dialog(&self, theme: &ThemeTokens, cx: &mut Context<Self>) -> AnyElement {
        let Some(dialog) = self.top_dialog() else {
            return div().into_any_element();
        };
        let instance = dialog.instance;
        let dialog_title = dialog.title.clone();
        let header = div()
            .flex()
            .items_start()
            .gap(px(8.))
            .child(self.heading(&dialog.title, &dialog.plugin_id, theme, cx))
            .child(
                icon_button("plugin-dialog-dismiss", "x", 24., 14., false, false, theme)
                    .aria_label(zn_ui_theme::tr(zn_i18n::MsgId::ChromeCloseDialogAria))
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
        self.card(
            dialog.width.clamp(240., 800.),
            dialog.modal,
            Role::Dialog,
            dialog_title,
            theme,
            body,
            cx,
        )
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
        let actions = || div().flex().flex_wrap().justify_end().gap(px(8.));
        let mut body = div().flex().flex_col().gap(px(12.)).w_full();
        let (card_role, card_label) = match self.surface.request.as_ref() {
            Some(action) => question_a11y_role_and_label(action),
            None => (
                Role::Dialog,
                zn_ui_theme::tr(zn_i18n::MsgId::A11yPluginDialog).to_string(),
            ),
        };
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
                                zn_ui_theme::tr(zn_i18n::MsgId::CommonOk),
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
                                    .aria_label(label.clone())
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
                let cancel_label: SharedString = confirm
                    .cancel_label
                    .clone()
                    .map(SharedString::from)
                    .unwrap_or_else(|| zn_ui_theme::tr(zn_i18n::MsgId::CommonCancel));
                let accept_label: SharedString = confirm
                    .accept_label
                    .clone()
                    .map(SharedString::from)
                    .unwrap_or_else(|| zn_ui_theme::tr(zn_i18n::MsgId::CommonOk));
                body = body.child(
                    actions()
                        .child(
                            button(
                                "plugin-confirm-cancel",
                                cancel_label,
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
                                accept_label,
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
                                    zn_ui_theme::tr(zn_i18n::MsgId::CommonCancel),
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
                                    zn_ui_theme::tr(zn_i18n::MsgId::CommonOk),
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
        self.card(
            QUESTION_WIDTH,
            true,
            card_role,
            card_label,
            theme,
            body.into_any_element(),
            cx,
        )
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
            .debug_selector(|| "plugin-menu".into())
            .track_focus(&self.focus)
            .tab_group()
            .role(Role::Menu)
            .aria_label(zn_ui_theme::tr(zn_i18n::MsgId::ChromePluginMenuAria))
            .on_key_down(cx.listener(Self::on_key_down))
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
            .rounded(px(theme.radius_lg))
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
                .role(if entry.checked {
                    Role::MenuItemCheckBox
                } else {
                    Role::MenuItem
                })
                .aria_label(entry.label.clone())
                .when(entry.checked, |d| d.aria_toggled(Toggled::True))
                .flex()
                .flex_none()
                .items_center()
                .gap(px(6.))
                .h(px(row_height))
                .pl(px(8. + depth as f32 * 12.))
                .pr(px(8.))
                .rounded(px(theme.radius_sm))
                .text_size(px(12.5 * theme.scale))
                .text_color(color)
                .child(div().w(px(14.)).flex_none().child(if entry.checked {
                    icon("check", 12., color).into_any_element()
                } else {
                    div().into_any_element()
                }))
                .child(div().flex_1().min_w_0().child(entry.label.clone()));
            if let Some(shortcut) = &entry.shortcut {
                row = row.aria_keyshortcuts(shortcut.clone()).child(
                    div()
                        .text_color(theme.muted_foreground)
                        .child(shortcut.clone()),
                );
            }
            if entry.kind.is_selectable() && !entry.disabled {
                let id = entry.id.clone();
                let ring = focus_ring_shadows(theme);
                row = row
                    .tab_index(0)
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.muted))
                    .focus_visible(move |s| s.shadow(ring))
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

fn question_a11y_role_and_label(action: &UiAction) -> (Role, String) {
    match action {
        UiAction::Alert { alert, .. } => (Role::AlertDialog, alert.title.clone()),
        UiAction::Confirm { confirm, .. } => (Role::AlertDialog, confirm.title.clone()),
        UiAction::Prompt { prompt, .. } => (Role::Dialog, prompt.title.clone()),
        UiAction::PopupMenu { .. } => (
            Role::Menu,
            zn_ui_theme::tr(zn_i18n::MsgId::ChromePluginMenuAria).to_string(),
        ),
        _ => (
            Role::Dialog,
            zn_ui_theme::tr(zn_i18n::MsgId::A11yPluginDialog).to_string(),
        ),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_and_table_selection_and_sort_helpers_behave_consistently() {
        assert_eq!(next_row_selection(&[], "r1", "none"), Vec::<String>::new());
        assert_eq!(next_row_selection(&["r1".into()], "r2", "single"), vec!["r2"]);
        assert_eq!(
            next_row_selection(&["r1".into()], "r2", "multiple"),
            vec!["r1", "r2"]
        );
        assert_eq!(
            next_row_selection(&["r1".into(), "r2".into()], "r1", "multiple"),
            vec!["r2"]
        );

        assert_eq!(next_sort_direction(None, None, "title"), "ascending");
        assert_eq!(
            next_sort_direction(Some("title"), Some("ascending"), "title"),
            "descending"
        );
        assert_eq!(
            next_sort_direction(Some("title"), Some("descending"), "title"),
            "ascending"
        );
        assert_eq!(
            next_sort_direction(Some("title"), Some("ascending"), "year"),
            "ascending"
        );
    }

    #[test]
    fn canvas_color_html_preview_and_embed_titles_parse_cleanly() {
        assert_eq!(parse_hex_rgba("#fff"), Some(0xffff_ffff));
        assert_eq!(parse_hex_rgba("#2f6fdc"), Some(0x2f6f_dcff));
        assert_eq!(parse_hex_rgba("#2f6fdc80"), Some(0x2f6f_dc80));
        assert_eq!(parse_hex_rgba("not-a-color"), None);

        assert_eq!(
            strip_html_preview("<h1>Title</h1><p>Hello   <b>world</b></p>", 100),
            "Title Hello world"
        );
        assert_eq!(embed_component_title("note-editor"), "Note Editor");
        assert_eq!(embed_component_title("style-picker"), "Citation Style Picker");
        assert_eq!(embed_component_title("unknown-id"), "Embedded Component");
    }
}
