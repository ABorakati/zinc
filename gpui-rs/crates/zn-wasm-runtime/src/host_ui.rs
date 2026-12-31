//! Host side of the `ui` import (`plugin-api/wit/ui.wit`, interface `ui`).
//!
//! The old app implemented this in `gpui-ui/src/wasmplugins/ui/host.tsx` and `measure.ts`. This module is the Rust
//! port. It has no GPUI dependency. It parses the JSON the component linker hands to an import
//! (`sandbox::component_val_to_json`: camelCase record keys, `None` fields omitted, `u64` as a number or `{"$big":"n"}`,
//! variants as `{"tag":..,"val":..}`), validates it, and turns every call into data.
//!
//! # Wiring (for `PluginHostContext` / `InProcessHostDispatcher`)
//!
//! 1. Keep one [`PluginUiHost`] (cheap to clone, thread-safe) next to the other shared import state.
//! 2. In `call_import`, when the interface name is `ui`, call [`dispatch_ui_import`]. `Ok(None)` means "not a `ui`
//!    function". The permission closure answers `ui.windows` and `ui.theme` for the calling plugin.
//! 3. The app drains [`PluginUiHost::drain_actions`] on the UI thread (toasts, dialog content mounts, programmatic
//!    closes) and draws what [`PluginUiHost::surface_since`] reports (dialogs, alerts, confirms, prompts, menus).
//! 4. The view reports what the user did: [`PluginUiHost::answer`] for [`UiAction::Alert`], [`UiAction::Confirm`],
//!    [`UiAction::Prompt`] and [`UiAction::PopupMenu`]; [`PluginUiHost::dialog_button_pressed`],
//!    [`PluginUiHost::dialog_closed`], [`PluginUiHost::toast_action_pressed`], [`PluginUiHost::toast_dismissed`] and
//!    [`PluginUiHost::toast_expired`] for dialogs and toasts. The ones that return a [`UiDelivery`] need the caller to
//!    run `ui-events.on-event` (and `ui-events.unmount` when `unmount` is set) on the plugin. Use
//!    [`UiDelivery::call_args`] for the argument JSON.
//! 5. When the plugin stops, is disabled or fails, call [`PluginUiHost::clear_plugin`].
//!
//! # Blocking calls
//!
//! A guest call is synchronous, so `alert`, `confirm`, `prompt` and `popup-menu` can only wait for the user when the
//! calling thread holds no lock the app needs. Such a call runs inside [`PluginUiHost::interactive`] (dialog, toast
//! and menu events do, see `PluginHostRuntime::queue_calls`). There the thread blocks until [`PluginUiHost::answer`]
//! runs (from the UI thread), the plugin is cleared, or the blocking timeout passes (a timeout answers "dismissed").
//!
//! Everywhere else (the UI thread, or under the plugin runtime's lock) nothing ever waits: `confirm`, `prompt` and
//! `popup-menu` answer "dismissed" at once and are not shown; `alert` is shown and returns at once. A
//! [`UiResponder`] answers inline in both cases.
//!
//! # Decisions that differ from the old host
//!
//! * `update-toast`, `update-dialog`, `push`, `refresh`, `focus`, `scroll-to` and `web-post-message` on an instance
//!   that is gone (closed by the user, expired) are ignored. These WIT functions have no `result`, so an error would
//!   trap the plugin for a race it cannot avoid. Malformed arguments still fail with `invalid-argument`.
//! * A dialog `close` event carries the `form` payload only when the dialog has named inputs (WIT text).
//! * `open-window` keeps the old answer: `permission-denied("ui.windows")` without the permission, then
//!   `unavailable` (Zinc has one window).

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use serde_json::{json, Map, Number, Value};
use zn_base::wake_signal::WakeSignal;

use crate::host_bridge::substitute_fluent_vars;
use crate::plugin_ui::{WitPatchSet, WitUiEvent, WitUiTree};
use crate::sandbox::{kebab_case, ComponentImportError};

type HostResult<T> = Result<T, ComponentImportError>;

/// Id of one mounted piece of UI (`ui.instance-id`).
pub type InstanceId = u64;
/// Id of one pending blocking request (`alert`, `confirm`, `prompt`, `popup-menu`).
pub type RequestId = u64;

/// Modeless dialogs one plugin may have open at once. One modal dialog is allowed on top of these.
pub const MODELESS_DIALOG_MAX: usize = 3;
/// Toasts one plugin may keep open at once.
pub const TOASTS_PER_PLUGIN_MAX: usize = 16;
/// Lines in one toast.
pub const TOAST_LINES_MAX: usize = 8;
/// Action buttons in one toast.
pub const TOAST_ACTIONS_MAX: usize = 3;
/// Entries (counting every reachable entry once per path) in one popup menu.
pub const POPUP_MENU_ITEMS_MAX: usize = 512;
/// Submenu nesting depth in one popup menu.
pub const POPUP_MENU_DEPTH_MAX: usize = 8;
/// Buttons in one dialog.
pub const DIALOG_BUTTONS_MAX: usize = 8;
/// Bytes in one JSON string argument (dialog content, patch).
pub const UI_JSON_MAX_BYTES: usize = 1 << 20;
/// Bytes in one `web-post-message`.
pub const WEB_MESSAGE_MAX_BYTES: usize = 1 << 20;
/// Strings in one `measure-text` call.
pub const MEASURE_REQUESTS_MAX: usize = 256;
/// Bytes of text in one `measure-text` request.
pub const MEASURE_TEXT_MAX_BYTES: usize = 64 * 1024;
/// Default dialog width in logical pixels (`dialog-spec.width` none).
pub const DEFAULT_DIALOG_WIDTH: f32 = 480.0;
/// Width of `alert`, `confirm` and `prompt` dialogs.
pub const SIMPLE_DIALOG_WIDTH: f32 = 440.0;
/// How long a blocking call waits for the user by default.
pub const DEFAULT_BLOCKING_TIMEOUT: Duration = Duration::from_secs(600);
/// Unanswered alerts from calls that could not wait that one plugin may have on screen; more are dropped.
pub const ALERTS_PER_PLUGIN_MAX: usize = 4;

thread_local! {
    /// The plugin (and its generation) whose call this thread may wait in. See [`PluginUiHost::interactive`].
    static MAY_WAIT: RefCell<Option<(String, u64)>> = const { RefCell::new(None) };
}

/// The 36 `types.color-token` names, in WIT order.
pub const THEME_TOKENS: &[&str] = &[
    "background",
    "foreground",
    "card",
    "muted",
    "muted-foreground",
    "popover",
    "popover-foreground",
    "border",
    "input",
    "ring",
    "primary",
    "primary-foreground",
    "primary-soft",
    "primary-tint",
    "primary-line",
    "primary-deep",
    "secondary",
    "secondary-foreground",
    "accent",
    "accent-foreground",
    "destructive",
    "destructive-foreground",
    "success",
    "success-foreground",
    "warning",
    "warning-foreground",
    "error",
    "error-foreground",
    "palette-blue",
    "palette-sky",
    "palette-green",
    "palette-amber",
    "palette-rust",
    "palette-rose",
    "palette-violet",
    "palette-slate",
];

// ------------------------------------------------------------------------------------------------------ enums

/// `ui.tone`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Neutral,
    Info,
    Success,
    Warning,
    Error,
}

impl Tone {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match kebab_case(s).as_str() {
            "neutral" => Self::Neutral,
            "info" => Self::Info,
            "success" => Self::Success,
            "warning" => Self::Warning,
            "error" => Self::Error,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Neutral => "neutral",
            Self::Info => "info",
            Self::Success => "success",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }

    /// Built-in icon the old alert dialog drew for this tone.
    pub fn icon_name(self) -> &'static str {
        match self {
            Self::Success => "circle-check",
            Self::Warning => "triangle-alert",
            Self::Error => "circle-x",
            Self::Neutral | Self::Info => "info",
        }
    }

    /// Theme token the old alert dialog used for the icon.
    pub fn color_token(self) -> &'static str {
        match self {
            Self::Error => "destructive",
            Self::Success => "success-foreground",
            Self::Warning => "warning-foreground",
            Self::Neutral | Self::Info => "primary",
        }
    }

    /// The toast kind of the app's toast system: `"error"`, `"success"` or `"info"` (warning and neutral show as info).
    pub fn toast_kind(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Success => "success",
            _ => "info",
        }
    }
}

/// `ui.scroll-align`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollAlign {
    Start,
    Center,
    End,
    Nearest,
}

impl ScrollAlign {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match kebab_case(s).as_str() {
            "start" => Self::Start,
            "center" => Self::Center,
            "end" => Self::End,
            "nearest" => Self::Nearest,
            _ => return None,
        })
    }
}

/// `ui.button-role`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonRole {
    Accept,
    Cancel,
    Destructive,
    Extra,
}

impl ButtonRole {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match kebab_case(s).as_str() {
            "accept" => Self::Accept,
            "cancel" => Self::Cancel,
            "destructive" => Self::Destructive,
            "extra" => Self::Extra,
            _ => return None,
        })
    }

    /// Button style of the old dialog body: `primary`, `outline`, `destructive` or `default`.
    pub fn variant(self) -> &'static str {
        match self {
            Self::Accept => "primary",
            Self::Cancel => "outline",
            Self::Destructive => "destructive",
            Self::Extra => "default",
        }
    }
}

/// `ui.menu-item-kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuItemKind {
    Item,
    Check,
    Radio,
    Separator,
    Heading,
    Submenu,
}

impl MenuItemKind {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match kebab_case(s).as_str() {
            "item" => Self::Item,
            "check" => Self::Check,
            "radio" => Self::Radio,
            "separator" => Self::Separator,
            "heading" => Self::Heading,
            "submenu" => Self::Submenu,
            _ => return None,
        })
    }

    /// `true` for the kinds the user can choose.
    pub fn is_selectable(self) -> bool {
        matches!(self, Self::Item | Self::Check | Self::Radio)
    }
}

/// `ui.font-size`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FontSize {
    Xs,
    Sm,
    Base,
    Lg,
    Xl,
    Xl2,
    Xl3,
}

impl FontSize {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match kebab_case(s).as_str() {
            "xs" => Self::Xs,
            "sm" => Self::Sm,
            "base" => Self::Base,
            "lg" => Self::Lg,
            "xl" => Self::Xl,
            "xl2" => Self::Xl2,
            "xl3" => Self::Xl3,
            _ => return None,
        })
    }

    /// Size in logical pixels (`styleMap.ts` `FONT_SIZE`).
    pub fn px(self) -> f32 {
        match self {
            Self::Xs => 11.0,
            Self::Sm => 12.0,
            Self::Base => 13.0,
            Self::Lg => 15.0,
            Self::Xl => 18.0,
            Self::Xl2 => 22.0,
            Self::Xl3 => 28.0,
        }
    }
}

/// `ui.font-weight`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FontWeight {
    Normal,
    Medium,
    Semibold,
    Bold,
}

impl FontWeight {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match kebab_case(s).as_str() {
            "normal" => Self::Normal,
            "medium" => Self::Medium,
            "semibold" => Self::Semibold,
            "bold" => Self::Bold,
            _ => return None,
        })
    }

    fn width_factor(self) -> f32 {
        match self {
            Self::Normal => 1.0,
            Self::Medium => 1.02,
            Self::Semibold => 1.04,
            Self::Bold => 1.06,
        }
    }
}

/// `ui.font-family`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FontFamily {
    Sans,
    Title,
    Mono,
}

impl FontFamily {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match kebab_case(s).as_str() {
            "sans" => Self::Sans,
            "title" => Self::Title,
            "mono" => Self::Mono,
            _ => return None,
        })
    }
}

// ------------------------------------------------------------------------------------------------------ data types

/// `types.icon-ref`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiIcon {
    /// A name from Zinc's icon set.
    Builtin(String),
    /// A file in the plugin package.
    Bundled(String),
    /// Inline SVG markup.
    Svg(String),
}

/// Resolved `ui.view-meta` (text already resolved to display strings).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ViewMeta {
    pub title: Option<String>,
    pub summary: Option<String>,
    pub enabled: Option<bool>,
    pub badge: Option<u32>,
    pub buttons: Vec<ButtonState>,
}

/// `ui.button-state`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ButtonState {
    pub id: String,
    pub disabled: bool,
    pub hidden: bool,
}

/// `ui.content-update`, validated.
#[derive(Debug, Clone, PartialEq)]
pub enum ContentUpdate {
    /// Keep what is shown.
    Unchanged,
    /// A whole tree.
    Json(WitUiTree),
    /// An incremental patch set.
    Patch(WitPatchSet),
}

/// `ui.render-result`, validated.
#[derive(Debug, Clone, PartialEq)]
pub struct RenderUpdate {
    pub content: ContentUpdate,
    pub meta: Option<ViewMeta>,
    /// Node key to focus after rendering.
    pub focus: Option<String>,
}

/// `ui.dialog-button`.
#[derive(Debug, Clone, PartialEq)]
pub struct DialogButton {
    pub id: String,
    pub label: String,
    pub role: ButtonRole,
    pub disabled: bool,
    /// Close the dialog when pressed.
    pub closes: bool,
    /// Activated by Enter.
    pub is_default: bool,
}

/// `ui.dialog-spec`, validated. `content` is always the full `{rev, styles, root}` form.
#[derive(Debug, Clone, PartialEq)]
pub struct DialogRequest {
    pub title: String,
    pub icon: Option<UiIcon>,
    pub content: WitUiTree,
    pub buttons: Vec<DialogButton>,
    /// Width in logical pixels ([`DEFAULT_DIALOG_WIDTH`] when the plugin gave none).
    pub width: f32,
    pub height: Option<f32>,
    pub resizable: bool,
    pub modal: bool,
    pub dismiss_on_escape: bool,
}

impl DialogRequest {
    /// The `ui.view-context` JSON for `ui-events.mount` of this dialog (`surface: dialog`).
    pub fn view_context(&self, theme_mode: &str, locale: &str) -> Value {
        let mut m = Map::new();
        m.insert("view".to_owned(), json!(""));
        m.insert("surface".to_owned(), json!("dialog"));
        m.insert("params".to_owned(), json!("{}"));
        m.insert("theme".to_owned(), json!(theme_mode));
        m.insert("width".to_owned(), json!(self.width));
        if let Some(h) = self.height {
            m.insert("height".to_owned(), json!(h));
        }
        m.insert("locale".to_owned(), json!(locale));
        Value::Object(m)
    }
}

/// `ui.alert`.
#[derive(Debug, Clone, PartialEq)]
pub struct AlertRequest {
    pub title: String,
    pub message: String,
    pub tone: Tone,
}

/// `ui.confirm-spec`, resolved.
#[derive(Debug, Clone, PartialEq)]
pub struct ConfirmRequest {
    pub title: String,
    pub message: String,
    pub accept_label: Option<String>,
    pub cancel_label: Option<String>,
    pub destructive: bool,
    /// A "Do not ask again" style checkbox.
    pub checkbox_label: Option<String>,
}

impl ConfirmRequest {
    /// Accept button text (`"OK"` when the plugin gave none).
    pub fn accept_text(&self) -> &str {
        self.accept_label.as_deref().unwrap_or("OK")
    }

    /// Cancel button text (`"Cancel"` when the plugin gave none).
    pub fn cancel_text(&self) -> &str {
        self.cancel_label.as_deref().unwrap_or("Cancel")
    }
}

/// `ui.prompt-spec`, resolved.
#[derive(Debug, Clone, PartialEq)]
pub struct PromptRequest {
    pub title: String,
    pub message: Option<String>,
    pub value: String,
    pub placeholder: Option<String>,
    pub password: bool,
}

/// `ui.anchor`.
#[derive(Debug, Clone, PartialEq)]
pub enum MenuAnchor {
    /// Where the pointer is.
    Pointer,
    /// A keyed node of a mounted view.
    Node { instance: InstanceId, key: String },
    /// A point in window coordinates.
    Point { x: f32, y: f32 },
}

/// One entry of a popup menu (`ui.menu-item`, resolved; hidden entries are dropped, submenu children are nested).
#[derive(Debug, Clone, PartialEq)]
pub struct MenuEntry {
    pub kind: MenuItemKind,
    /// The value `popup-menu` returns when the user chooses this entry.
    pub id: String,
    pub label: String,
    pub icon: Option<UiIcon>,
    /// Display only.
    pub shortcut: Option<String>,
    pub checked: bool,
    pub disabled: bool,
    pub danger: bool,
    pub children: Vec<MenuEntry>,
}

/// `ui.popup-menu` request.
#[derive(Debug, Clone, PartialEq)]
pub struct PopupMenuRequest {
    pub anchor: MenuAnchor,
    pub entries: Vec<MenuEntry>,
}

/// `ui.toast-line`, resolved.
#[derive(Debug, Clone, PartialEq)]
pub struct ToastLine {
    pub text: String,
    pub icon: Option<UiIcon>,
    /// 0 to 1.
    pub progress: Option<f32>,
    pub tone: Tone,
}

/// `ui.toast-action`, resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToastAction {
    pub id: String,
    pub label: String,
}

/// `ui.toast-spec`, resolved.
#[derive(Debug, Clone, PartialEq)]
pub struct ToastRequest {
    /// Stable id of this toast in the app's toast system: `wp-<plugin id>-<instance>`.
    pub toast_id: String,
    pub title: Option<String>,
    pub lines: Vec<ToastLine>,
    pub icon: Option<UiIcon>,
    pub tone: Tone,
    /// Auto-close delay. `None` = stays until closed.
    pub duration_ms: Option<u32>,
    pub actions: Vec<ToastAction>,
}

impl ToastRequest {
    /// Line texts as the old host showed them: the text, plus `"  NN%"` when the line has progress.
    pub fn line_texts(&self) -> Vec<String> {
        self.lines
            .iter()
            .map(|l| match l.progress {
                Some(p) => format!("{}  {}%", l.text, (p * 100.0).round() as i64),
                None => l.text.clone(),
            })
            .collect()
    }

    /// Toast title: the spec title, else the first line.
    pub fn display_title(&self) -> String {
        match &self.title {
            Some(t) => t.clone(),
            None => self.line_texts().into_iter().next().unwrap_or_default(),
        }
    }

    /// Toast description: the remaining lines (all lines when there is a title), one per row.
    pub fn display_description(&self) -> Option<String> {
        let skip = usize::from(self.title.is_none());
        let rest: Vec<String> = self.line_texts().into_iter().skip(skip).collect();
        (!rest.is_empty()).then(|| rest.join("\n"))
    }

    /// `"error"`, `"success"` or `"info"` (see [`Tone::toast_kind`]).
    pub fn kind(&self) -> &'static str {
        self.tone.toast_kind()
    }
}

/// The value of one named input (`ui.value`).
#[derive(Debug, Clone, PartialEq)]
pub enum FormValue {
    Text(String),
    Number(f64),
    Flag(bool),
    Texts(Vec<String>),
    /// `#rrggbb` or `#rrggbbaa`.
    Color(String),
    None,
}

impl FormValue {
    /// The WIT variant as JSON.
    pub fn to_wit(&self) -> Value {
        match self {
            Self::Text(s) => json!({ "tag": "text", "val": s }),
            Self::Number(n) => {
                json!({ "tag": "number", "val": Number::from_f64(*n).map_or(Value::from(0), Value::Number) })
            }
            Self::Flag(b) => json!({ "tag": "flag", "val": b }),
            Self::Texts(v) => json!({ "tag": "texts", "val": v }),
            Self::Color(s) => json!({ "tag": "color", "val": s }),
            Self::None => json!({ "tag": "none" }),
        }
    }
}

/// `ui.form-field`.
#[derive(Debug, Clone, PartialEq)]
pub struct FormField {
    pub name: String,
    pub value: FormValue,
}

impl FormField {
    /// The WIT record as JSON.
    pub fn to_wit(&self) -> Value {
        json!({ "name": self.name, "value": self.value.to_wit() })
    }
}

/// `ui.measure-request`.
#[derive(Debug, Clone, PartialEq)]
pub struct MeasureRequest {
    pub text: String,
    pub size: FontSize,
    pub weight: FontWeight,
    pub family: FontFamily,
    pub max_width: Option<f32>,
}

/// `ui.text-size`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextSize {
    pub width: f32,
    pub height: f32,
    pub lines: u32,
}

/// What the app's GPUI text system measured, when the app wants exact numbers instead of [`estimate_text_size`].
pub type TextMeasurer = Arc<dyn Fn(&MeasureRequest) -> TextSize + Send + Sync>;

/// A theme the host reports through `get-theme` (`ui.theme-info`). `colors` are `0xRRGGBBAA` per token name.
#[derive(Debug, Clone, PartialEq)]
pub struct ThemeSnapshot {
    /// `"light"` or `"dark"`.
    pub mode: String,
    pub colors: Vec<(String, u32)>,
    pub font_sans: String,
    pub font_title: String,
    pub font_mono: String,
    pub base_font_size: f32,
    pub scale: f32,
    pub reduced_motion: bool,
    pub locale: String,
    pub rtl: bool,
}

impl Default for ThemeSnapshot {
    /// Light mode with the app fonts and no colors. The app fills `colors` with [`PluginUiHost::set_theme_snapshot`].
    fn default() -> Self {
        Self {
            mode: "light".to_owned(),
            colors: Vec::new(),
            font_sans: "Inter".to_owned(),
            font_title: "Source Serif 4".to_owned(),
            font_mono: "Cascadia Mono".to_owned(),
            base_font_size: 13.0,
            scale: 1.0,
            reduced_motion: false,
            locale: "en-US".to_owned(),
            rtl: false,
        }
    }
}

/// Colors a plugin contributes to Zinc's theme (`ui.theme-override`).
#[derive(Debug, Clone, PartialEq)]
pub struct ThemeOverride {
    pub label: String,
    pub light: Vec<(String, u32)>,
    pub dark: Vec<(String, u32)>,
}

/// One row for Settings: which plugin overrides the theme, and its label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeOverrideInfo {
    pub plugin_id: String,
    pub label: String,
}

// ------------------------------------------------------------------------------------------------------ actions

/// One thing the UI has to do. Drain them with [`PluginUiHost::drain_actions`].
#[derive(Debug, Clone, PartialEq)]
pub enum UiAction {
    /// `push`: show a new state of a mounted view.
    Push {
        plugin_id: String,
        instance: InstanceId,
        update: RenderUpdate,
    },
    /// `refresh`: call `ui-events.update-context` for the view.
    Refresh {
        plugin_id: String,
        instance: InstanceId,
    },
    /// `focus`.
    Focus {
        plugin_id: String,
        instance: InstanceId,
        key: String,
    },
    /// `scroll-to`.
    ScrollTo {
        plugin_id: String,
        instance: InstanceId,
        key: String,
        align: ScrollAlign,
    },
    /// `web-post-message`: `message` is a JSON string.
    WebPostMessage {
        plugin_id: String,
        instance: InstanceId,
        key: String,
        message: String,
    },
    /// `open-dialog`: show the dialog, mount its content (`ui-events.mount`, see [`DialogRequest::view_context`]).
    OpenDialog {
        plugin_id: String,
        instance: InstanceId,
        dialog: DialogRequest,
    },
    /// `update-dialog` (and `push` to a dialog).
    UpdateDialog {
        plugin_id: String,
        instance: InstanceId,
        update: RenderUpdate,
    },
    /// `close-dialog`: press `button` as if the user had, or dismiss. The view then calls [`PluginUiHost::dialog_closed`].
    CloseDialog {
        plugin_id: String,
        instance: InstanceId,
        button: Option<String>,
    },
    /// `alert`: answer with [`UiAnswer::Ack`].
    Alert {
        plugin_id: String,
        request: RequestId,
        alert: AlertRequest,
    },
    /// `confirm`: answer with [`UiAnswer::Confirm`].
    Confirm {
        plugin_id: String,
        request: RequestId,
        confirm: ConfirmRequest,
    },
    /// `prompt`: answer with [`UiAnswer::Prompt`].
    Prompt {
        plugin_id: String,
        request: RequestId,
        prompt: PromptRequest,
    },
    /// `popup-menu`: answer with [`UiAnswer::Menu`].
    PopupMenu {
        plugin_id: String,
        request: RequestId,
        menu: PopupMenuRequest,
    },
    /// `show-toast`.
    ShowToast {
        plugin_id: String,
        instance: InstanceId,
        toast: ToastRequest,
    },
    /// `update-toast`: replace the toast with the same `toast.toast_id`.
    UpdateToast {
        plugin_id: String,
        instance: InstanceId,
        toast: ToastRequest,
    },
    /// `close-toast` (or the plugin stopped): dismiss the toast with this id.
    CloseToast {
        plugin_id: String,
        instance: InstanceId,
        toast_id: String,
    },
    /// A blocking request ended without an answer (timeout, plugin stopped). Close its UI if it is still open.
    CancelRequest { request: RequestId },
    /// A theme override was set, cleared or removed: recompute the theme ([`PluginUiHost::effective_theme_colors`]).
    ThemeOverridesChanged,
}

impl UiAction {
    /// The plugin that caused this action (none for [`UiAction::CancelRequest`] and [`UiAction::ThemeOverridesChanged`]).
    pub fn plugin_id(&self) -> Option<&str> {
        match self {
            Self::Push { plugin_id, .. }
            | Self::Refresh { plugin_id, .. }
            | Self::Focus { plugin_id, .. }
            | Self::ScrollTo { plugin_id, .. }
            | Self::WebPostMessage { plugin_id, .. }
            | Self::OpenDialog { plugin_id, .. }
            | Self::UpdateDialog { plugin_id, .. }
            | Self::CloseDialog { plugin_id, .. }
            | Self::Alert { plugin_id, .. }
            | Self::Confirm { plugin_id, .. }
            | Self::Prompt { plugin_id, .. }
            | Self::PopupMenu { plugin_id, .. }
            | Self::ShowToast { plugin_id, .. }
            | Self::UpdateToast { plugin_id, .. }
            | Self::CloseToast { plugin_id, .. } => Some(plugin_id),
            Self::CancelRequest { .. } | Self::ThemeOverridesChanged => None,
        }
    }

    /// The request id of a blocking action.
    pub fn request_id(&self) -> Option<RequestId> {
        match self {
            Self::Alert { request, .. }
            | Self::Confirm { request, .. }
            | Self::Prompt { request, .. }
            | Self::PopupMenu { request, .. }
            | Self::CancelRequest { request } => Some(*request),
            _ => None,
        }
    }
}

/// What the user answered to a blocking action.
#[derive(Debug, Clone, PartialEq)]
pub enum UiAnswer {
    /// The alert was closed.
    Ack,
    /// A confirm dialog ended.
    Confirm { accepted: bool, checkbox: bool },
    /// A prompt ended (`None` = cancelled).
    Prompt(Option<String>),
    /// A popup menu ended (`None` = dismissed). The id must be a selectable entry, else it counts as dismissed.
    Menu(Option<String>),
    /// Dismissed without a choice (any kind).
    Cancelled,
}

/// Answers blocking actions on the calling thread, before they are queued. For a native modal dialog on the plugin
/// thread, or for tests. Return `None` to queue the action for the GPUI view instead.
pub trait UiResponder: Send + Sync {
    fn respond(&self, plugin_id: &str, action: &UiAction) -> Option<UiAnswer>;
}

impl<F> UiResponder for F
where
    F: Fn(&str, &UiAction) -> Option<UiAnswer> + Send + Sync,
{
    fn respond(&self, plugin_id: &str, action: &UiAction) -> Option<UiAnswer> {
        self(plugin_id, action)
    }
}

/// `ui-events.on-event` (and `unmount`) calls the caller must make on a plugin after the user acted.
#[derive(Debug, Clone, PartialEq)]
pub struct UiDelivery {
    pub plugin_id: String,
    pub instance: InstanceId,
    /// Call `ui-events.on-event(instance, event)` for each, in order.
    pub events: Vec<WitUiEvent>,
    /// Then call `ui-events.unmount(instance)` (the dialog's content view is gone).
    pub unmount: bool,
}

impl UiDelivery {
    /// The JSON arguments of `ui-events.on-event` for `events[index]`: `[instance, ui-event]`.
    pub fn call_args(&self, index: usize) -> Option<Vec<Value>> {
        let event = self.events.get(index)?;
        Some(vec![
            json!(self.instance),
            serde_json::to_value(event).ok()?,
        ])
    }
}

/// One open dialog as the app draws it.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenDialogView {
    pub plugin_id: String,
    pub instance: InstanceId,
    pub title: String,
    /// The current content.
    pub tree: WitUiTree,
    /// The buttons that are not hidden.
    pub buttons: Vec<DialogButton>,
    pub width: f32,
    pub modal: bool,
    pub dismiss_on_escape: bool,
}

/// Everything plugins want on screen besides toasts.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UiSurface {
    /// Changes whenever anything below does.
    pub revision: u64,
    /// The oldest unanswered [`UiAction::Alert`], [`UiAction::Confirm`], [`UiAction::Prompt`] or
    /// [`UiAction::PopupMenu`].
    pub request: Option<UiAction>,
    /// Open dialogs, oldest first.
    pub dialogs: Vec<OpenDialogView>,
}

/// The named inputs of a UI tree with their initial values, in tree order.
pub fn named_inputs(root: &Value) -> Vec<FormField> {
    fn walk(node: &Value, out: &mut Vec<FormField>) {
        let name = node.get("name").and_then(Value::as_str);
        if let (Some(name), Some(kind)) = (name, node.get("type").and_then(Value::as_str)) {
            if let Some(value) = initial_value(kind, node) {
                if !out.iter().any(|f| f.name == name) {
                    out.push(FormField {
                        name: name.to_owned(),
                        value,
                    });
                }
            }
        }
        for child in node.get("children").and_then(Value::as_array).into_iter().flatten() {
            walk(child, out);
        }
    }
    let mut out = Vec::new();
    walk(root, &mut out);
    out
}

/// What an input of `kind` holds before the user touches it. `None` when the node is not an input.
pub fn initial_value(kind: &str, node: &Value) -> Option<FormValue> {
    let text = || {
        node.get("value")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let strings = |key: &str, field: Option<&str>| -> Vec<String> {
        node.get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|v| field.map_or(Some(v), |f| v.get(f)).and_then(Value::as_str))
            .map(str::to_owned)
            .collect()
    };
    let flag = |key: &str| node.get(key).and_then(Value::as_bool).unwrap_or(false);
    Some(match kind {
        "text-input" | "date-input" | "radio-group" => FormValue::Text(text()),
        "select" if flag("multiple") => FormValue::Texts(strings("values", None)),
        "select" => FormValue::Text(text()),
        "color-input" => FormValue::Color(text()),
        "number-input" | "slider" => node
            .get("value")
            .and_then(Value::as_f64)
            .map_or(FormValue::None, FormValue::Number),
        "checkbox" => FormValue::Flag(flag("checked")),
        "switch" => FormValue::Flag(flag("on")),
        "token-input" => FormValue::Texts(strings("tokens", Some("id"))),
        _ => return None,
    })
}

// ------------------------------------------------------------------------------------------------------ text

/// Turns a `ui-text` JSON value into display text for a plugin. The app plugs in its Fluent bundles here
/// ([`PluginUiHost::set_text_resolver`]); the default is [`default_ui_text`].
pub type UiTextResolver = Arc<dyn Fn(&str, &Value) -> String + Send + Sync>;

/// Resolves a `localized-string` JSON value without a Fluent bundle: `plain` text, or the `fallback` of a `localized`
/// reference with `{$name}` arguments filled in, or its id. A bare JSON string is taken as plain text.
pub fn default_ui_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Object(o) => match o.get("tag").and_then(Value::as_str) {
            Some("plain") => o
                .get("val")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            Some("localized") => o.get("val").map(l10n_ref_text).unwrap_or_default(),
            _ if o.contains_key("id") => l10n_ref_text(v),
            _ => String::new(),
        },
        _ => String::new(),
    }
}

fn l10n_ref_text(v: &Value) -> String {
    let Some(o) = v.as_object() else {
        return String::new();
    };
    let id = o.get("id").and_then(Value::as_str).unwrap_or_default();
    let pattern = o.get("fallback").and_then(Value::as_str).unwrap_or(id);
    let mut vars = Map::new();
    if let Some(args) = o.get("args").and_then(Value::as_array) {
        for a in args {
            let Some(name) = a.get("name").and_then(Value::as_str) else {
                continue;
            };
            let Some(val) = a.get("value") else {
                continue;
            };
            let inner = val.get("val").cloned().unwrap_or(Value::Null);
            let v = match val.get("tag").and_then(Value::as_str) {
                Some("integer") => parse_u64_or_i64(&inner).map_or(inner, Value::from),
                Some("date") => {
                    Value::String(parse_u64(&inner).map(|n| n.to_string()).unwrap_or_default())
                }
                _ => inner,
            };
            vars.insert(name.to_owned(), v);
        }
    }
    substitute_fluent_vars(pattern, Some(&vars))
}

fn parse_u64_or_i64(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64(),
        Value::Object(o) => o
            .get("$big")
            .and_then(Value::as_str)
            .and_then(|s| s.parse().ok()),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

// ------------------------------------------------------------------------------------------------------ shared state

struct DialogEntry {
    plugin_id: String,
    title: String,
    width: f32,
    modal: bool,
    dismiss_on_escape: bool,
    tree: WitUiTree,
    buttons: Vec<DialogButton>,
    hidden_buttons: HashSet<String>,
}

struct ToastEntry {
    plugin_id: String,
    toast_id: String,
    action_ids: Vec<String>,
}

#[derive(Clone)]
enum PendingKind {
    Alert,
    Confirm { has_checkbox: bool },
    Prompt,
    Menu { selectable: HashSet<String> },
}

impl PendingKind {
    /// The answer, shaped for this kind of request. A mismatched or invalid answer counts as dismissed.
    fn normalize(&self, answer: UiAnswer) -> UiAnswer {
        match (self, answer) {
            (Self::Alert, _) => UiAnswer::Ack,
            (Self::Confirm { has_checkbox }, UiAnswer::Confirm { accepted, checkbox }) => {
                UiAnswer::Confirm {
                    accepted,
                    checkbox: checkbox && *has_checkbox,
                }
            }
            (Self::Confirm { .. }, _) => UiAnswer::Confirm {
                accepted: false,
                checkbox: false,
            },
            (Self::Prompt, UiAnswer::Prompt(v)) => UiAnswer::Prompt(v),
            (Self::Prompt, _) => UiAnswer::Prompt(None),
            (Self::Menu { selectable }, UiAnswer::Menu(Some(id))) if selectable.contains(&id) => {
                UiAnswer::Menu(Some(id))
            }
            (Self::Menu { .. }, _) => UiAnswer::Menu(None),
        }
    }

    fn dismissed(&self) -> UiAnswer {
        self.normalize(UiAnswer::Cancelled)
    }
}

struct Pending {
    plugin_id: String,
    kind: PendingKind,
    /// What the surface shows.
    action: UiAction,
    /// A thread is blocked on the answer. `false` for an alert that returned at once.
    waiting: bool,
    answer: Option<UiAnswer>,
}

struct State {
    next_instance: u64,
    next_request: u64,
    actions: VecDeque<UiAction>,
    /// Views owned by other parts of the host (item pane sections, tabs, ...): instance -> plugin id.
    views: HashMap<InstanceId, String>,
    dialogs: HashMap<InstanceId, DialogEntry>,
    toasts: HashMap<InstanceId, ToastEntry>,
    /// Ordered, so the surface shows the oldest request first.
    pending: BTreeMap<RequestId, Pending>,
    /// Bumped by [`PluginUiHost::clear_plugin`]: a call that started before may no longer wait.
    generations: HashMap<String, u64>,
    /// Bumped whenever [`PluginUiHost::surface_since`] would answer differently.
    revision: u64,
    form_values: HashMap<InstanceId, Vec<FormField>>,
    /// In the order they were set: the last one wins per token.
    theme_overrides: Vec<(String, ThemeOverride)>,
    theme: ThemeSnapshot,
    resolver: UiTextResolver,
    responder: Option<Arc<dyn UiResponder>>,
    measurer: Option<TextMeasurer>,
    blocking_timeout: Duration,
    /// Raised when a question for the user is queued, so an idle window wakes up at once.
    news: Option<Arc<WakeSignal>>,
}

impl State {
    fn owns(&self, plugin_id: &str, instance: InstanceId) -> bool {
        self.views.get(&instance).is_some_and(|p| p == plugin_id)
            || self
                .dialogs
                .get(&instance)
                .is_some_and(|d| d.plugin_id == plugin_id)
    }

    fn alloc_instance(&mut self) -> InstanceId {
        let id = self.next_instance;
        self.next_instance += 1;
        id
    }

    fn alloc_request(&mut self) -> RequestId {
        let id = self.next_request;
        self.next_request += 1;
        id
    }

    fn generation(&self, plugin_id: &str) -> u64 {
        self.generations.get(plugin_id).copied().unwrap_or(0)
    }

    fn changed(&mut self) {
        self.revision += 1;
    }

    /// The named inputs of a dialog: what the tree starts them with, overlaid with what the user entered.
    fn dialog_form(&self, instance: InstanceId, dialog: &DialogEntry) -> Vec<FormField> {
        let mut fields = named_inputs(&dialog.tree.root);
        if let Some(edited) = self.form_values.get(&instance) {
            for field in &mut fields {
                if let Some(e) = edited.iter().find(|e| e.name == field.name) {
                    field.value = e.value.clone();
                }
            }
        }
        fields
    }
}

struct Shared {
    state: Mutex<State>,
    answered: Condvar,
}

/// Thread-safe, cheap-to-clone state of the `ui` import: open dialogs and toasts, queued UI actions, blocking
/// requests, theme overrides and form values. See the module docs for the wiring.
#[derive(Clone)]
pub struct PluginUiHost {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for PluginUiHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginUiHost").finish_non_exhaustive()
    }
}

impl Default for PluginUiHost {
    fn default() -> Self {
        Self::new()
    }
}

/// First instance id [`PluginUiHost::new`] hands out. The item pane keeps its own small counter, so these start high.
pub const FIRST_UI_INSTANCE: InstanceId = 1_000_000;

impl PluginUiHost {
    pub fn new() -> Self {
        Self::with_first_instance(FIRST_UI_INSTANCE)
    }

    /// Like [`PluginUiHost::new`], with the first instance id to hand out.
    pub fn with_first_instance(first: InstanceId) -> Self {
        let state = State {
            next_instance: first,
            next_request: 1,
            actions: VecDeque::new(),
            views: HashMap::new(),
            dialogs: HashMap::new(),
            toasts: HashMap::new(),
            pending: BTreeMap::new(),
            generations: HashMap::new(),
            revision: 0,
            form_values: HashMap::new(),
            theme_overrides: Vec::new(),
            theme: ThemeSnapshot::default(),
            resolver: Arc::new(|_plugin_id: &str, v: &Value| default_ui_text(v)),
            responder: None,
            measurer: None,
            blocking_timeout: DEFAULT_BLOCKING_TIMEOUT,
            news: None,
        };
        Self {
            shared: Arc::new(Shared {
                state: Mutex::new(state),
                answered: Condvar::new(),
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.shared.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Identity of the current plugin lifecycle, advanced when its views are cleared.
    pub fn plugin_generation(&self, plugin_id: &str) -> u64 {
        self.lock().generation(plugin_id)
    }

    // ---- waiting

    /// Run `f`, a call into `plugin_id`, on a thread that may block until the user answers: `alert`, `confirm`,
    /// `prompt` and `popup-menu` wait inside it. The caller must hold no lock the UI thread takes, and must not be
    /// the UI thread.
    pub fn interactive<R>(&self, plugin_id: &str, f: impl FnOnce() -> R) -> R {
        struct Restore(Option<(String, u64)>);
        impl Drop for Restore {
            fn drop(&mut self) {
                let previous = self.0.take();
                MAY_WAIT.with(|w| *w.borrow_mut() = previous);
            }
        }
        let generation = self.lock().generation(plugin_id);
        let _restore = Restore(
            MAY_WAIT.with(|w| w.borrow_mut().replace((plugin_id.to_owned(), generation))),
        );
        f()
    }

    // ---- configuration

    /// Plug in the plugin's Fluent bundle for `localized` strings. The resolver gets the plugin id and the `ui-text` JSON.
    pub fn set_text_resolver(&self, resolver: UiTextResolver) {
        self.lock().resolver = resolver;
    }

    /// Answer blocking actions inline (see [`UiResponder`]). `None` removes it.
    pub fn set_responder(&self, responder: Option<Arc<dyn UiResponder>>) {
        self.lock().responder = responder;
    }

    /// Raises `news` whenever a question for the user (`alert`, `confirm`, `prompt`, or
    /// `popup-menu`) is queued.
    pub fn tell_with(&self, news: Option<Arc<WakeSignal>>) {
        self.lock().news = news;
    }

    /// How long a blocking call waits for the user. Zero never waits (see the module docs).
    pub fn set_blocking_timeout(&self, timeout: Duration) {
        self.lock().blocking_timeout = timeout;
    }

    /// Use exact text measurement from the GPUI text system instead of [`estimate_text_size`].
    pub fn set_text_measurer(&self, measurer: Option<TextMeasurer>) {
        self.lock().measurer = measurer;
    }

    /// Set what `get-theme` reports (mode, resolved token colors, fonts, scale, locale). Call it when the theme changes.
    pub fn set_theme_snapshot(&self, theme: ThemeSnapshot) {
        self.lock().theme = theme;
    }

    // ---- instances owned by other parts of the host

    /// Allocate an instance id from the same counter the dialogs and toasts use, so ids never collide.
    pub fn alloc_instance(&self) -> InstanceId {
        self.lock().alloc_instance()
    }

    /// Tell the host that `instance` is a mounted view of `plugin_id` (an item pane section, tab, side panel, ...), so
    /// `push`, `refresh`, `focus`, `scroll-to`, `form-values`, `web-post-message` and menu anchors accept it.
    pub fn register_view(&self, plugin_id: &str, instance: InstanceId) {
        self.lock().views.insert(instance, plugin_id.to_owned());
    }

    /// The view is gone (`ui-events.unmount` ran).
    pub fn unregister_view(&self, instance: InstanceId) {
        let mut st = self.lock();
        st.views.remove(&instance);
        st.form_values.remove(&instance);
    }

    /// `true` when `instance` is a view or dialog of `plugin_id`.
    pub fn owns_instance(&self, plugin_id: &str, instance: InstanceId) -> bool {
        self.lock().owns(plugin_id, instance)
    }

    /// Store the user's current values of the named inputs of a view. `form-values` returns them.
    pub fn set_form_values(&self, instance: InstanceId, values: Vec<FormField>) {
        self.lock().form_values.insert(instance, values);
    }

    /// The user changed one named input of a dialog or view.
    pub fn set_form_value(&self, instance: InstanceId, name: &str, value: FormValue) {
        let mut st = self.lock();
        let fields = st.form_values.entry(instance).or_default();
        match fields.iter_mut().find(|f| f.name == name) {
            Some(field) => field.value = value,
            None => fields.push(FormField {
                name: name.to_owned(),
                value,
            }),
        }
    }

    /// The named inputs of an open dialog with their current values (empty when the dialog is gone).
    pub fn dialog_form(&self, instance: InstanceId) -> Vec<FormField> {
        let st = self.lock();
        st.dialogs
            .get(&instance)
            .map(|d| st.dialog_form(instance, d))
            .unwrap_or_default()
    }

    // ---- UI side: drain actions, report what the user did

    /// Take every queued action, oldest first.
    pub fn drain_actions(&self) -> Vec<UiAction> {
        self.lock().actions.drain(..).collect()
    }

    /// Number of queued actions.
    pub fn pending_action_count(&self) -> usize {
        self.lock().actions.len()
    }

    /// Answer a blocking action. `false` when the request is gone (timed out, plugin stopped, already answered).
    pub fn answer(&self, request: RequestId, answer: UiAnswer) -> bool {
        let mut st = self.lock();
        let Some(p) = st.pending.get_mut(&request) else {
            return false;
        };
        if p.answer.is_some() {
            return false;
        }
        if p.waiting {
            p.answer = Some(p.kind.normalize(answer));
        } else {
            st.pending.remove(&request);
        }
        st.changed();
        drop(st);
        self.shared.answered.notify_all();
        true
    }

    /// A button that does not close the dialog was pressed: the plugin gets `on-event(press, handler = button id)`.
    pub fn dialog_button_pressed(
        &self,
        instance: InstanceId,
        button_id: &str,
    ) -> Option<UiDelivery> {
        let st = self.lock();
        let d = st.dialogs.get(&instance)?;
        if !d.buttons.iter().any(|b| b.id == button_id) {
            return None;
        }
        Some(UiDelivery {
            plugin_id: d.plugin_id.clone(),
            instance,
            events: vec![ui_event(button_id, "press", json!({ "tag": "none" }))],
            unmount: false,
        })
    }

    /// The dialog ended. `button` is the pressed button (`None` = dismissed).
    /// Returns the plugin's `close` events (the button, then the form when there are named inputs) and `unmount`.
    pub fn dialog_closed(&self, instance: InstanceId, button: Option<&str>) -> Option<UiDelivery> {
        let mut st = self.lock();
        let d = st.dialogs.remove(&instance)?;
        let form = st.dialog_form(instance, &d);
        st.form_values.remove(&instance);
        st.changed();
        let payload = match button {
            Some(b) => json!({ "tag": "button", "val": b }),
            None => json!({ "tag": "none" }),
        };
        let mut events = vec![ui_event(button.unwrap_or(""), "close", payload)];
        if !form.is_empty() {
            let fields: Vec<Value> = form.iter().map(FormField::to_wit).collect();
            events.push(ui_event(
                button.unwrap_or(""),
                "close",
                json!({ "tag": "form", "val": fields }),
            ));
        }
        Some(UiDelivery {
            plugin_id: d.plugin_id,
            instance,
            events,
            unmount: true,
        })
    }

    /// A toast action was pressed: `on-event(press, handler = action id)` with the toast's instance id.
    pub fn toast_action_pressed(
        &self,
        instance: InstanceId,
        action_id: &str,
    ) -> Option<UiDelivery> {
        let st = self.lock();
        let t = st.toasts.get(&instance)?;
        if !t.action_ids.iter().any(|a| a == action_id) {
            return None;
        }
        Some(UiDelivery {
            plugin_id: t.plugin_id.clone(),
            instance,
            events: vec![ui_event(action_id, "press", json!({ "tag": "none" }))],
            unmount: false,
        })
    }

    /// The user closed the toast: the plugin gets `on-event(close)`.
    pub fn toast_dismissed(&self, instance: InstanceId) -> Option<UiDelivery> {
        let t = self.lock().toasts.remove(&instance)?;
        Some(UiDelivery {
            plugin_id: t.plugin_id,
            instance,
            events: vec![ui_event("", "close", json!({ "tag": "none" }))],
            unmount: false,
        })
    }

    /// The toast timed out. The plugin is not told. Returns `false` when the toast was already gone.
    pub fn toast_expired(&self, instance: InstanceId) -> bool {
        self.lock().toasts.remove(&instance).is_some()
    }

    /// Everything a plugin put on screen goes: its dialogs and toasts are closed, its views forgotten, blocking
    /// requests answered "dismissed", and its theme override removed. Call it when a plugin stops, is disabled or fails.
    pub fn clear_plugin(&self, plugin_id: &str) {
        let mut st = self.lock();
        *st.generations.entry(plugin_id.to_owned()).or_default() += 1;
        st.changed();
        let dialogs: Vec<InstanceId> = st
            .dialogs
            .iter()
            .filter(|(_, d)| d.plugin_id == plugin_id)
            .map(|(i, _)| *i)
            .collect();
        for instance in dialogs {
            st.dialogs.remove(&instance);
            st.form_values.remove(&instance);
            st.actions.push_back(UiAction::CloseDialog {
                plugin_id: plugin_id.to_owned(),
                instance,
                button: None,
            });
        }
        let toasts: Vec<InstanceId> = st
            .toasts
            .iter()
            .filter(|(_, t)| t.plugin_id == plugin_id)
            .map(|(i, _)| *i)
            .collect();
        for instance in toasts {
            if let Some(t) = st.toasts.remove(&instance) {
                st.actions.push_back(UiAction::CloseToast {
                    plugin_id: plugin_id.to_owned(),
                    instance,
                    toast_id: t.toast_id,
                });
            }
        }
        let views: Vec<InstanceId> = st
            .views
            .iter()
            .filter(|(_, p)| p.as_str() == plugin_id)
            .map(|(i, _)| *i)
            .collect();
        for instance in views {
            st.views.remove(&instance);
            st.form_values.remove(&instance);
        }
        let requests: Vec<RequestId> = st
            .pending
            .iter()
            .filter(|(_, p)| p.plugin_id == plugin_id && p.answer.is_none())
            .map(|(r, _)| *r)
            .collect();
        for request in &requests {
            if !st.pending.get(request).is_some_and(|p| p.waiting) {
                st.pending.remove(request);
            } else if let Some(p) = st.pending.get_mut(request) {
                p.answer = Some(p.kind.dismissed());
            }
            let before = st.actions.len();
            st.actions.retain(|a| a.request_id() != Some(*request));
            if st.actions.len() == before {
                st.actions
                    .push_back(UiAction::CancelRequest { request: *request });
            }
        }
        let had_override = st.theme_overrides.iter().any(|(p, _)| p == plugin_id);
        st.theme_overrides.retain(|(p, _)| p != plugin_id);
        if had_override {
            st.actions.push_back(UiAction::ThemeOverridesChanged);
        }
        drop(st);
        if !requests.is_empty() {
            self.shared.answered.notify_all();
        }
    }

    /// [`PluginUiHost::clear_plugin`] for every plugin (the plugin host restarts).
    pub fn clear_all(&self) {
        let ids: HashSet<String> = {
            let st = self.lock();
            st.views
                .values()
                .cloned()
                .chain(st.dialogs.values().map(|d| d.plugin_id.clone()))
                .chain(st.toasts.values().map(|t| t.plugin_id.clone()))
                .chain(st.pending.values().map(|p| p.plugin_id.clone()))
                .chain(st.theme_overrides.iter().map(|(p, _)| p.clone()))
                .collect()
        };
        for id in ids {
            self.clear_plugin(&id);
        }
    }

    // ---- theme

    /// The plugins that override the theme, in the order they were set (for Settings).
    pub fn theme_overrides(&self) -> Vec<ThemeOverrideInfo> {
        self.lock()
            .theme_overrides
            .iter()
            .map(|(p, o)| ThemeOverrideInfo {
                plugin_id: p.clone(),
                label: o.label.clone(),
            })
            .collect()
    }

    /// The user switched a plugin's override off in Settings.
    pub fn remove_theme_override(&self, plugin_id: &str) -> bool {
        let mut st = self.lock();
        let before = st.theme_overrides.len();
        st.theme_overrides.retain(|(p, _)| p != plugin_id);
        let changed = st.theme_overrides.len() != before;
        if changed {
            st.actions.push_back(UiAction::ThemeOverridesChanged);
        }
        changed
    }

    /// Token colors the overrides ask for in `mode` (`"light"` or `"dark"`): the last override set wins per token.
    pub fn override_colors(&self, mode: &str) -> Vec<(String, u32)> {
        override_colors_of(&self.lock().theme_overrides, mode)
    }

    /// The snapshot colors with the overrides applied for the snapshot's own mode (what `get-theme` returns).
    pub fn effective_theme_colors(&self) -> Vec<(String, u32)> {
        let st = self.lock();
        effective_colors(&st.theme, &st.theme_overrides)
    }

    // ---- the 22 functions on parsed data

    /// `ui.push`. `Ok(false)` when the plugin has no such view (it was closed): nothing happens.
    pub fn push(
        &self,
        plugin_id: &str,
        instance: InstanceId,
        update: RenderUpdate,
    ) -> HostResult<bool> {
        let mut st = self.lock();
        if !st.owns(plugin_id, instance) {
            return Ok(false);
        }
        let is_dialog = st.dialogs.contains_key(&instance);
        if let Some(d) = st.dialogs.get_mut(&instance) {
            apply_to_dialog(d, &update)?;
            st.changed();
        }
        let action = if is_dialog {
            UiAction::UpdateDialog {
                plugin_id: plugin_id.to_owned(),
                instance,
                update,
            }
        } else {
            UiAction::Push {
                plugin_id: plugin_id.to_owned(),
                instance,
                update,
            }
        };
        st.actions.push_back(action);
        Ok(true)
    }

    /// `ui.refresh`.
    pub fn refresh(&self, plugin_id: &str, instance: InstanceId) -> bool {
        let mut st = self.lock();
        if !st.owns(plugin_id, instance) {
            return false;
        }
        st.actions.push_back(UiAction::Refresh {
            plugin_id: plugin_id.to_owned(),
            instance,
        });
        true
    }

    /// `ui.focus`.
    pub fn focus(&self, plugin_id: &str, instance: InstanceId, key: &str) -> bool {
        let mut st = self.lock();
        if !st.owns(plugin_id, instance) {
            return false;
        }
        st.actions.push_back(UiAction::Focus {
            plugin_id: plugin_id.to_owned(),
            instance,
            key: key.to_owned(),
        });
        true
    }

    /// `ui.scroll-to`.
    pub fn scroll_to(
        &self,
        plugin_id: &str,
        instance: InstanceId,
        key: &str,
        align: ScrollAlign,
    ) -> bool {
        let mut st = self.lock();
        if !st.owns(plugin_id, instance) {
            return false;
        }
        st.actions.push_back(UiAction::ScrollTo {
            plugin_id: plugin_id.to_owned(),
            instance,
            key: key.to_owned(),
            align,
        });
        true
    }

    /// `ui.form-values`: a dialog's named inputs, or the values the view reported with
    /// [`PluginUiHost::set_form_values`] (none yet = empty). `None` when the plugin has no such view.
    pub fn form_values(&self, plugin_id: &str, instance: InstanceId) -> Option<Vec<FormField>> {
        let st = self.lock();
        if let Some(d) = st.dialogs.get(&instance) {
            return (d.plugin_id == plugin_id).then(|| st.dialog_form(instance, d));
        }
        st.owns(plugin_id, instance)
            .then(|| st.form_values.get(&instance).cloned().unwrap_or_default())
    }

    /// `ui.web-post-message`. `message` is a JSON string.
    pub fn web_post_message(
        &self,
        plugin_id: &str,
        instance: InstanceId,
        key: &str,
        message: &str,
    ) -> HostResult<bool> {
        if message.len() > WEB_MESSAGE_MAX_BYTES {
            return Err(ComponentImportError::limit_exceeded(format!(
                "web message is larger than {WEB_MESSAGE_MAX_BYTES} bytes"
            )));
        }
        let mut st = self.lock();
        if !st.owns(plugin_id, instance) {
            return Ok(false);
        }
        st.actions.push_back(UiAction::WebPostMessage {
            plugin_id: plugin_id.to_owned(),
            instance,
            key: key.to_owned(),
            message: message.to_owned(),
        });
        Ok(true)
    }

    /// `ui.open-dialog`. Fails with `limit-exceeded` when the plugin already has its modal dialog open (or
    /// [`MODELESS_DIALOG_MAX`] modeless ones).
    pub fn open_dialog(&self, plugin_id: &str, dialog: DialogRequest) -> HostResult<InstanceId> {
        let mut st = self.lock();
        let mine: Vec<&DialogEntry> = st
            .dialogs
            .values()
            .filter(|d| d.plugin_id == plugin_id)
            .collect();
        if dialog.modal && mine.iter().any(|d| d.modal) {
            return Err(ComponentImportError::limit_exceeded(
                "a plugin can have one modal dialog open at a time",
            ));
        }
        if !dialog.modal && mine.iter().filter(|d| !d.modal).count() >= MODELESS_DIALOG_MAX {
            return Err(ComponentImportError::limit_exceeded(format!(
                "a plugin can have {MODELESS_DIALOG_MAX} modeless dialogs open at a time"
            )));
        }
        let instance = st.alloc_instance();
        st.dialogs.insert(
            instance,
            DialogEntry {
                plugin_id: plugin_id.to_owned(),
                title: dialog.title.clone(),
                width: dialog.width,
                modal: dialog.modal,
                dismiss_on_escape: dialog.dismiss_on_escape,
                tree: dialog.content.clone(),
                buttons: dialog.buttons.clone(),
                hidden_buttons: HashSet::new(),
            },
        );
        st.changed();
        st.actions.push_back(UiAction::OpenDialog {
            plugin_id: plugin_id.to_owned(),
            instance,
            dialog,
        });
        Ok(instance)
    }

    /// `ui.update-dialog`. `Ok(false)` when the plugin has no such dialog (it was closed): nothing happens. A patch
    /// for another revision fails with `conflict` (the plugin should send the whole tree).
    pub fn update_dialog(
        &self,
        plugin_id: &str,
        instance: InstanceId,
        update: RenderUpdate,
    ) -> HostResult<bool> {
        let mut st = self.lock();
        let Some(d) = st
            .dialogs
            .get_mut(&instance)
            .filter(|d| d.plugin_id == plugin_id)
        else {
            return Ok(false);
        };
        apply_to_dialog(d, &update)?;
        st.changed();
        st.actions.push_back(UiAction::UpdateDialog {
            plugin_id: plugin_id.to_owned(),
            instance,
            update,
        });
        Ok(true)
    }

    /// Apply the render result `ui-events.mount` or `on-event` returned for an open dialog. `false` when the dialog
    /// is gone or the value is not a usable render result.
    pub fn apply_dialog_render_result(
        &self,
        plugin_id: &str,
        instance: InstanceId,
        result: &Value,
    ) -> bool {
        let hooks = self.hooks();
        let cx = Ctx {
            plugin_id,
            resolver: &hooks.resolver,
        };
        parse_render_result(&cx, result)
            .and_then(|update| self.update_dialog(plugin_id, instance, update))
            .unwrap_or_else(|e| {
                log::warn!("plugin {plugin_id}: dialog content was not applied: {e:?}");
                false
            })
    }

    /// What to draw, or `None` when nothing changed since `seen` (a [`UiSurface::revision`], 0 at first).
    pub fn surface_since(&self, seen: u64) -> Option<UiSurface> {
        let st = self.lock();
        if st.revision == seen {
            return None;
        }
        let mut dialogs: Vec<OpenDialogView> = st
            .dialogs
            .iter()
            .map(|(instance, d)| OpenDialogView {
                plugin_id: d.plugin_id.clone(),
                instance: *instance,
                title: d.title.clone(),
                tree: d.tree.clone(),
                buttons: d
                    .buttons
                    .iter()
                    .filter(|b| !d.hidden_buttons.contains(&b.id))
                    .cloned()
                    .collect(),
                width: d.width,
                modal: d.modal,
                dismiss_on_escape: d.dismiss_on_escape,
            })
            .collect();
        dialogs.sort_by_key(|d| d.instance);
        Some(UiSurface {
            revision: st.revision,
            request: st
                .pending
                .values()
                .find(|p| p.answer.is_none())
                .map(|p| p.action.clone()),
            dialogs,
        })
    }

    /// `ui.close-dialog`. `false` when the plugin has no such dialog. The dialog goes away when the view calls
    /// [`PluginUiHost::dialog_closed`].
    pub fn close_dialog(
        &self,
        plugin_id: &str,
        instance: InstanceId,
        button: Option<String>,
    ) -> bool {
        let mut st = self.lock();
        if !st
            .dialogs
            .get(&instance)
            .is_some_and(|d| d.plugin_id == plugin_id)
        {
            return false;
        }
        st.actions.push_back(UiAction::CloseDialog {
            plugin_id: plugin_id.to_owned(),
            instance,
            button,
        });
        true
    }

    /// `ui.alert`: waits until the user closes it when the call may wait, else returns at once.
    pub fn alert(&self, plugin_id: &str, alert: AlertRequest) {
        let request = self.lock().alloc_request();
        let action = UiAction::Alert {
            plugin_id: plugin_id.to_owned(),
            request,
            alert,
        };
        self.ask(plugin_id, request, action, PendingKind::Alert);
    }

    /// `ui.confirm`: waits for the user when the call may wait. Dismissed counts as not accepted.
    pub fn confirm(&self, plugin_id: &str, confirm: ConfirmRequest) -> (bool, bool) {
        let request = self.lock().alloc_request();
        let kind = PendingKind::Confirm {
            has_checkbox: confirm.checkbox_label.is_some(),
        };
        let action = UiAction::Confirm {
            plugin_id: plugin_id.to_owned(),
            request,
            confirm,
        };
        match self.ask(plugin_id, request, action, kind) {
            UiAnswer::Confirm { accepted, checkbox } => (accepted, checkbox),
            _ => (false, false),
        }
    }

    /// `ui.prompt`: waits for the user. `None` = cancelled.
    pub fn prompt(&self, plugin_id: &str, prompt: PromptRequest) -> Option<String> {
        let request = self.lock().alloc_request();
        let action = UiAction::Prompt {
            plugin_id: plugin_id.to_owned(),
            request,
            prompt,
        };
        match self.ask(plugin_id, request, action, PendingKind::Prompt) {
            UiAnswer::Prompt(v) => v,
            _ => None,
        }
    }

    /// `ui.popup-menu`: waits for the user. Returns the chosen entry id, or `None` when dismissed.
    pub fn popup_menu(
        &self,
        plugin_id: &str,
        menu: PopupMenuRequest,
    ) -> HostResult<Option<String>> {
        if let MenuAnchor::Node { instance, .. } = &menu.anchor {
            if !self.owns_instance(plugin_id, *instance) {
                return Err(ComponentImportError::not_found(format!(
                    "no UI instance {instance}"
                )));
            }
        }
        let mut selectable = HashSet::new();
        collect_selectable(&menu.entries, &mut selectable);
        let request = self.lock().alloc_request();
        let action = UiAction::PopupMenu {
            plugin_id: plugin_id.to_owned(),
            request,
            menu,
        };
        Ok(
            match self.ask(plugin_id, request, action, PendingKind::Menu { selectable }) {
                UiAnswer::Menu(v) => v,
                _ => None,
            },
        )
    }

    /// `ui.show-toast`.
    pub fn show_toast(&self, plugin_id: &str, mut toast: ToastRequest) -> HostResult<InstanceId> {
        let mut st = self.lock();
        if st
            .toasts
            .values()
            .filter(|t| t.plugin_id == plugin_id)
            .count()
            >= TOASTS_PER_PLUGIN_MAX
        {
            return Err(ComponentImportError::limit_exceeded(format!(
                "a plugin can have {TOASTS_PER_PLUGIN_MAX} toasts open at a time"
            )));
        }
        let instance = st.alloc_instance();
        toast.toast_id = format!("wp-{plugin_id}-{instance}");
        st.toasts.insert(
            instance,
            ToastEntry {
                plugin_id: plugin_id.to_owned(),
                toast_id: toast.toast_id.clone(),
                action_ids: toast.actions.iter().map(|a| a.id.clone()).collect(),
            },
        );
        st.actions.push_back(UiAction::ShowToast {
            plugin_id: plugin_id.to_owned(),
            instance,
            toast,
        });
        Ok(instance)
    }

    /// `ui.update-toast`. `false` when the plugin has no such toast (it was closed): nothing happens.
    pub fn update_toast(
        &self,
        plugin_id: &str,
        instance: InstanceId,
        mut toast: ToastRequest,
    ) -> bool {
        let mut st = self.lock();
        let Some(t) = st
            .toasts
            .get_mut(&instance)
            .filter(|t| t.plugin_id == plugin_id)
        else {
            return false;
        };
        toast.toast_id = t.toast_id.clone();
        t.action_ids = toast.actions.iter().map(|a| a.id.clone()).collect();
        st.actions.push_back(UiAction::UpdateToast {
            plugin_id: plugin_id.to_owned(),
            instance,
            toast,
        });
        true
    }

    /// `ui.close-toast`. `false` when the plugin has no such toast.
    pub fn close_toast(&self, plugin_id: &str, instance: InstanceId) -> bool {
        let mut st = self.lock();
        if !st
            .toasts
            .get(&instance)
            .is_some_and(|t| t.plugin_id == plugin_id)
        {
            return false;
        }
        let Some(t) = st.toasts.remove(&instance) else {
            return false;
        };
        st.actions.push_back(UiAction::CloseToast {
            plugin_id: plugin_id.to_owned(),
            instance,
            toast_id: t.toast_id,
        });
        true
    }

    /// `ui.get-theme` as the WIT `theme-info` record (JSON). Overrides are applied to the colors.
    pub fn theme_info_json(&self) -> Value {
        let st = self.lock();
        let t = &st.theme;
        let colors: Vec<Value> = effective_colors(t, &st.theme_overrides)
            .into_iter()
            .map(|(k, c)| json!([k, c]))
            .collect();
        json!({
            "mode": t.mode,
            "colors": colors,
            "fontSans": t.font_sans,
            "fontTitle": t.font_title,
            "fontMono": t.font_mono,
            "baseFontSize": t.base_font_size,
            "scale": t.scale,
            "reducedMotion": t.reduced_motion,
            "locale": t.locale,
            "rtl": t.rtl,
        })
    }

    /// `ui.set-theme-override`. Needs `ui.theme` (the caller checks it). Setting again moves the override to the end,
    /// so the last one set wins.
    pub fn set_theme_override(&self, plugin_id: &str, over: ThemeOverride) {
        let mut st = self.lock();
        st.theme_overrides.retain(|(p, _)| p != plugin_id);
        st.theme_overrides.push((plugin_id.to_owned(), over));
        st.actions.push_back(UiAction::ThemeOverridesChanged);
    }

    /// `ui.clear-theme-override`.
    pub fn clear_theme_override(&self, plugin_id: &str) {
        let mut st = self.lock();
        let before = st.theme_overrides.len();
        st.theme_overrides.retain(|(p, _)| p != plugin_id);
        if st.theme_overrides.len() != before {
            st.actions.push_back(UiAction::ThemeOverridesChanged);
        }
    }

    /// `ui.measure-text`.
    pub fn measure_text(&self, requests: &[MeasureRequest]) -> Vec<TextSize> {
        let measurer = self.lock().measurer.clone();
        requests
            .iter()
            .map(|r| match &measurer {
                Some(m) => m(r),
                None => estimate_text_size(r),
            })
            .collect()
    }

    fn hooks(&self) -> Hooks {
        let st = self.lock();
        Hooks {
            resolver: st.resolver.clone(),
        }
    }

    /// Ask the user: inline through the responder, else on the surface. Waits only inside
    /// [`PluginUiHost::interactive`].
    fn ask(
        &self,
        plugin_id: &str,
        request: RequestId,
        action: UiAction,
        kind: PendingKind,
    ) -> UiAnswer {
        let responder = self.lock().responder.clone();
        if let Some(r) = responder {
            if let Some(a) = r.respond(plugin_id, &action) {
                return kind.normalize(a);
            }
        }
        let mut st = self.lock();
        let timeout = st.blocking_timeout;
        let generation = st.generation(plugin_id);
        let waiting = !timeout.is_zero()
            && MAY_WAIT.with(|w| {
                w.borrow()
                    .as_ref()
                    .is_some_and(|(p, g)| p == plugin_id && *g == generation)
            });
        if !waiting {
            // Only an alert is worth showing when nobody will read the answer.
            let shown = st
                .pending
                .values()
                .filter(|p| !p.waiting && p.plugin_id == plugin_id)
                .count();
            if !matches!(kind, PendingKind::Alert) || shown >= ALERTS_PER_PLUGIN_MAX {
                return kind.dismissed();
            }
        }
        st.pending.insert(
            request,
            Pending {
                plugin_id: plugin_id.to_owned(),
                kind: kind.clone(),
                action: action.clone(),
                waiting,
                answer: None,
            },
        );
        st.actions.push_back(action);
        st.changed();
        let news = st.news.clone();
        if !waiting {
            drop(st);
            if let Some(news) = news {
                news.raise();
            }
            return kind.dismissed();
        }
        if let Some(news) = news {
            news.raise();
        }
        let (mut st, _timed_out) = crate::sandbox::while_waiting_for_user(|| {
            self.shared
                .answered
                .wait_timeout_while(st, timeout, |s| {
                    s.pending.get(&request).is_some_and(|p| p.answer.is_none())
                })
                .unwrap_or_else(|e| e.into_inner())
        });
        let answer = st.pending.remove(&request).and_then(|p| p.answer);
        match answer {
            Some(a) => a,
            None => {
                // Timed out: withdraw the action, or tell the UI to close what it already shows.
                let before = st.actions.len();
                st.actions.retain(|a| a.request_id() != Some(request));
                if st.actions.len() == before {
                    st.actions.push_back(UiAction::CancelRequest { request });
                }
                st.changed();
                kind.dismissed()
            }
        }
    }
}

struct Hooks {
    resolver: UiTextResolver,
}

fn ui_event(handler: &str, kind: &str, payload: Value) -> WitUiEvent {
    WitUiEvent {
        handler: handler.to_owned(),
        node_key: None,
        kind: kind.to_owned(),
        modifiers: json!({ "shift": false, "ctrl": false, "alt": false, "meta": false }),
        payload,
        rev: 0,
    }
}

fn apply_to_dialog(d: &mut DialogEntry, update: &RenderUpdate) -> HostResult<()> {
    match &update.content {
        ContentUpdate::Unchanged => {}
        ContentUpdate::Json(tree) => d.tree = tree.clone(),
        ContentUpdate::Patch(patch) => {
            let mut next = d.tree.clone();
            next.apply_patch(patch).map_err(|e| {
                if e == "rev-mismatch" {
                    ComponentImportError::wit(
                        "conflict",
                        "the patch is for another revision; send the whole tree",
                    )
                } else {
                    ComponentImportError::invalid_argument(e)
                }
            })?;
            d.tree = next;
        }
    }
    for state in update.meta.iter().flat_map(|m| &m.buttons) {
        if let Some(button) = d.buttons.iter_mut().find(|b| b.id == state.id) {
            button.disabled = state.disabled;
        }
        if state.hidden {
            d.hidden_buttons.insert(state.id.clone());
        } else {
            d.hidden_buttons.remove(&state.id);
        }
    }
    Ok(())
}

fn collect_selectable(entries: &[MenuEntry], out: &mut HashSet<String>) {
    for e in entries {
        if e.kind.is_selectable() && !e.disabled {
            out.insert(e.id.clone());
        }
        if !e.disabled {
            collect_selectable(&e.children, out);
        }
    }
}

fn override_colors_of(overrides: &[(String, ThemeOverride)], mode: &str) -> Vec<(String, u32)> {
    let mut out: Vec<(String, u32)> = Vec::new();
    for (_, o) in overrides {
        let list = if mode == "dark" { &o.dark } else { &o.light };
        for (token, color) in list {
            match out.iter_mut().find(|(t, _)| t == token) {
                Some(slot) => slot.1 = *color,
                None => out.push((token.clone(), *color)),
            }
        }
    }
    out
}

fn effective_colors(
    theme: &ThemeSnapshot,
    overrides: &[(String, ThemeOverride)],
) -> Vec<(String, u32)> {
    let mut out = theme.colors.clone();
    for (token, color) in override_colors_of(overrides, &theme.mode) {
        match out.iter_mut().find(|(t, _)| *t == token) {
            Some(slot) => slot.1 = color,
            None => out.push((token, color)),
        }
    }
    out
}

// ------------------------------------------------------------------------------------------------------ JSON parsing

fn invalid(message: impl Into<String>) -> ComponentImportError {
    ComponentImportError::invalid_argument(message)
}

/// Field lookup by camelCase key (the linker's record keys), also accepting the kebab-case WIT name. `null` = absent.
fn get<'a>(o: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    o.get(key)
        .or_else(|| o.get(&kebab_case(key)))
        .filter(|v| !v.is_null())
}

fn as_obj<'a>(v: &'a Value, what: &str) -> HostResult<&'a Map<String, Value>> {
    v.as_object()
        .ok_or_else(|| invalid(format!("{what} must be a record")))
}

fn req<'a>(o: &'a Map<String, Value>, key: &str, what: &str) -> HostResult<&'a Value> {
    get(o, key).ok_or_else(|| invalid(format!("{what} is missing `{key}`")))
}

fn req_str(o: &Map<String, Value>, key: &str, what: &str) -> HostResult<String> {
    req(o, key, what)?
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| invalid(format!("{what} `{key}` must be a string")))
}

fn opt_str(o: &Map<String, Value>, key: &str) -> Option<String> {
    get(o, key).and_then(Value::as_str).map(str::to_owned)
}

fn flag(o: &Map<String, Value>, key: &str) -> bool {
    get(o, key).and_then(Value::as_bool).unwrap_or(false)
}

fn opt_f32(o: &Map<String, Value>, key: &str) -> Option<f32> {
    get(o, key)
        .and_then(Value::as_f64)
        .map(|f| f as f32)
        .filter(|f| f.is_finite())
}

fn list<'a>(o: &'a Map<String, Value>, key: &str) -> &'a [Value] {
    get(o, key)
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice)
}

/// A `u64` as the linker sends it: a number, `{"$big":"n"}` or a string.
fn parse_u64(v: &Value) -> Option<u64> {
    match v {
        Value::Number(n) => n
            .as_u64()
            .or_else(|| n.as_f64().filter(|f| *f >= 0.0).map(|f| f as u64)),
        Value::Object(o) => o
            .get("$big")
            .and_then(Value::as_str)
            .and_then(|s| s.parse().ok()),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

fn instance_id_json(id: InstanceId) -> Value {
    json!({ "$big": id.to_string() })
}

fn arg<'a>(args: &'a [Value], idx: usize, func: &str) -> HostResult<&'a Value> {
    args.get(idx)
        .ok_or_else(|| invalid(format!("ui.{func} is missing argument {idx}")))
}

fn instance_arg(args: &[Value], idx: usize, func: &str) -> HostResult<InstanceId> {
    parse_u64(arg(args, idx, func)?)
        .ok_or_else(|| invalid(format!("ui.{func} needs an instance id")))
}

fn str_arg(args: &[Value], idx: usize, func: &str) -> HostResult<String> {
    arg(args, idx, func)?
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| invalid(format!("ui.{func} argument {idx} must be a string")))
}

struct Ctx<'a> {
    plugin_id: &'a str,
    resolver: &'a UiTextResolver,
}

impl Ctx<'_> {
    fn text(&self, v: &Value) -> String {
        (self.resolver)(self.plugin_id, v)
    }

    fn req_text(&self, o: &Map<String, Value>, key: &str, what: &str) -> HostResult<String> {
        Ok(self.text(req(o, key, what)?))
    }

    fn opt_text(&self, o: &Map<String, Value>, key: &str) -> Option<String> {
        get(o, key).map(|v| self.text(v))
    }
}

fn parse_icon(o: &Map<String, Value>, key: &str) -> Option<UiIcon> {
    let v = get(o, key)?;
    let tag = v.get("tag").and_then(Value::as_str)?;
    let val = v.get("val").and_then(Value::as_str)?.to_owned();
    match kebab_case(tag).as_str() {
        "builtin" => Some(UiIcon::Builtin(val)),
        "bundled" => Some(UiIcon::Bundled(val)),
        "svg" => Some(UiIcon::Svg(val)),
        _ => None,
    }
}

fn parse_tone(o: &Map<String, Value>, key: &str, what: &str) -> HostResult<Tone> {
    let s = req_str(o, key, what)?;
    Tone::parse(&s).ok_or_else(|| invalid(format!("{what} has an unknown tone `{s}`")))
}

/// Parse a UI tree for a dialog or view: the whole `{rev, styles, root}` record, or a bare root node, as a JSON string
/// or an already-parsed value. Validated against the node rules of `ui-tree.schema.json`.
pub fn parse_ui_tree(content: &Value) -> Result<WitUiTree, String> {
    let parsed: Value;
    let v: &Value = if let Value::String(s) = content {
        if s.len() > UI_JSON_MAX_BYTES {
            return Err(format!("UI tree is larger than {UI_JSON_MAX_BYTES} bytes"));
        }
        parsed = serde_json::from_str(s).map_err(|e| format!("UI tree is not valid JSON: {e}"))?;
        &parsed
    } else {
        content
    };
    let tree = match v.get("root").filter(|r| r.is_object()) {
        Some(root) => WitUiTree {
            rev: v.get("rev").and_then(parse_u64).unwrap_or(0),
            styles: v
                .get("styles")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
            root: root.clone(),
        },
        None => WitUiTree {
            rev: 0,
            styles: Vec::new(),
            root: v.clone(),
        },
    };
    tree.validate()?;
    Ok(tree)
}

fn parse_patch(v: &Value) -> Result<WitPatchSet, String> {
    let s = v
        .as_str()
        .ok_or_else(|| "a patch must be a JSON string".to_owned())?;
    if s.len() > UI_JSON_MAX_BYTES {
        return Err(format!("patch is larger than {UI_JSON_MAX_BYTES} bytes"));
    }
    serde_json::from_str(s).map_err(|e| format!("patch is not a valid patch set: {e}"))
}

fn parse_view_meta(cx: &Ctx, v: &Value) -> HostResult<ViewMeta> {
    let o = as_obj(v, "view meta")?;
    let mut buttons = Vec::new();
    for b in list(o, "buttons") {
        let bo = as_obj(b, "button state")?;
        buttons.push(ButtonState {
            id: req_str(bo, "id", "button state")?,
            disabled: flag(bo, "disabled"),
            hidden: flag(bo, "hidden"),
        });
    }
    Ok(ViewMeta {
        title: cx.opt_text(o, "title"),
        summary: cx.opt_text(o, "summary"),
        enabled: get(o, "enabled").and_then(Value::as_bool),
        badge: get(o, "badge")
            .and_then(parse_u64)
            .map(|n| n.min(u64::from(u32::MAX)) as u32),
        buttons,
    })
}

/// Parse `ui.render-result`.
fn parse_render_result(cx: &Ctx, v: &Value) -> HostResult<RenderUpdate> {
    let o = as_obj(v, "render result")?;
    let content = req(o, "content", "render result")?;
    let tag = content
        .get("tag")
        .and_then(Value::as_str)
        .unwrap_or("unchanged");
    let content = match kebab_case(tag).as_str() {
        "unchanged" => ContentUpdate::Unchanged,
        "json" => ContentUpdate::Json(
            parse_ui_tree(content.get("val").unwrap_or(&Value::Null)).map_err(invalid)?,
        ),
        "patch" => ContentUpdate::Patch(
            parse_patch(content.get("val").unwrap_or(&Value::Null)).map_err(invalid)?,
        ),
        other => return Err(invalid(format!("unknown content update `{other}`"))),
    };
    let meta = match get(o, "meta") {
        Some(m) => Some(parse_view_meta(cx, m)?),
        None => None,
    };
    Ok(RenderUpdate {
        content,
        meta,
        focus: opt_str(o, "focus"),
    })
}

fn parse_dialog_spec(cx: &Ctx, v: &Value) -> HostResult<DialogRequest> {
    let o = as_obj(v, "dialog spec")?;
    let content = parse_ui_tree(req(o, "content", "dialog spec")?)
        .map_err(|e| invalid(format!("dialog content: {e}")))?;
    let mut buttons = Vec::new();
    for b in list(o, "buttons") {
        let bo = as_obj(b, "dialog button")?;
        let id = req_str(bo, "id", "dialog button")?;
        if id.is_empty() {
            return Err(invalid("a dialog button needs an id"));
        }
        let role = req_str(bo, "role", "dialog button")?;
        buttons.push(DialogButton {
            id,
            label: cx.req_text(bo, "label", "dialog button")?,
            role: ButtonRole::parse(&role)
                .ok_or_else(|| invalid(format!("unknown button role `{role}`")))?,
            disabled: flag(bo, "disabled"),
            closes: flag(bo, "closes"),
            is_default: flag(bo, "isDefault"),
        });
    }
    if buttons.len() > DIALOG_BUTTONS_MAX {
        return Err(ComponentImportError::limit_exceeded(format!(
            "a dialog can have {DIALOG_BUTTONS_MAX} buttons"
        )));
    }
    Ok(DialogRequest {
        title: cx.req_text(o, "title", "dialog spec")?,
        icon: parse_icon(o, "icon"),
        content,
        buttons,
        width: opt_f32(o, "width").map_or(DEFAULT_DIALOG_WIDTH, |w| w.clamp(240.0, 1600.0)),
        height: opt_f32(o, "height").map(|h| h.clamp(120.0, 1200.0)),
        resizable: flag(o, "resizable"),
        modal: flag(o, "modal"),
        dismiss_on_escape: flag(o, "dismissOnEscape"),
    })
}

fn parse_confirm_spec(cx: &Ctx, v: &Value) -> HostResult<ConfirmRequest> {
    let o = as_obj(v, "confirm spec")?;
    Ok(ConfirmRequest {
        title: cx.req_text(o, "title", "confirm spec")?,
        message: cx.req_text(o, "message", "confirm spec")?,
        accept_label: cx.opt_text(o, "acceptLabel"),
        cancel_label: cx.opt_text(o, "cancelLabel"),
        destructive: flag(o, "destructive"),
        checkbox_label: cx.opt_text(o, "checkboxLabel"),
    })
}

fn parse_prompt_spec(cx: &Ctx, v: &Value) -> HostResult<PromptRequest> {
    let o = as_obj(v, "prompt spec")?;
    Ok(PromptRequest {
        title: cx.req_text(o, "title", "prompt spec")?,
        message: cx.opt_text(o, "message"),
        value: opt_str(o, "value").unwrap_or_default(),
        placeholder: cx.opt_text(o, "placeholder"),
        password: flag(o, "password"),
    })
}

fn parse_anchor(v: &Value) -> HostResult<MenuAnchor> {
    let tag = v
        .get("tag")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("anchor needs a tag"))?;
    let val = v.get("val");
    match kebab_case(tag).as_str() {
        "pointer" => Ok(MenuAnchor::Pointer),
        "node" => {
            let o = as_obj(val.unwrap_or(&Value::Null), "node anchor")?;
            let instance = req(o, "instance", "node anchor")?;
            Ok(MenuAnchor::Node {
                instance: parse_u64(instance)
                    .ok_or_else(|| invalid("node anchor needs an instance id"))?,
                key: req_str(o, "key", "node anchor")?,
            })
        }
        "point" => {
            let o = as_obj(val.unwrap_or(&Value::Null), "point anchor")?;
            Ok(MenuAnchor::Point {
                x: opt_f32(o, "x").unwrap_or(0.0),
                y: opt_f32(o, "y").unwrap_or(0.0),
            })
        }
        other => Err(invalid(format!("unknown anchor `{other}`"))),
    }
}

fn parse_menu_entries(cx: &Ctx, v: &Value) -> HostResult<Vec<MenuEntry>> {
    let o = as_obj(v, "menu")?;
    let items = list(o, "items");
    if items.len() > POPUP_MENU_ITEMS_MAX {
        return Err(ComponentImportError::limit_exceeded(format!(
            "a menu can have {POPUP_MENU_ITEMS_MAX} entries"
        )));
    }
    let mut visited = 0usize;
    let mut path: Vec<usize> = Vec::new();
    let mut out = Vec::new();
    for root in list(o, "roots") {
        let idx = parse_u64(root).ok_or_else(|| invalid("menu roots must be indices"))? as usize;
        if let Some(e) = build_menu_entry(cx, items, idx, 0, &mut visited, &mut path)? {
            out.push(e);
        }
    }
    Ok(out)
}

fn build_menu_entry(
    cx: &Ctx,
    items: &[Value],
    idx: usize,
    depth: usize,
    visited: &mut usize,
    path: &mut Vec<usize>,
) -> HostResult<Option<MenuEntry>> {
    if depth > POPUP_MENU_DEPTH_MAX {
        return Err(invalid("menu submenus are nested too deep"));
    }
    let item = items
        .get(idx)
        .ok_or_else(|| invalid(format!("menu index {idx} is out of range")))?;
    if path.contains(&idx) {
        return Err(invalid("menu entries must not contain themselves"));
    }
    *visited += 1;
    if *visited > POPUP_MENU_ITEMS_MAX {
        return Err(ComponentImportError::limit_exceeded(format!(
            "a menu can have {POPUP_MENU_ITEMS_MAX} entries"
        )));
    }
    let o = as_obj(item, "menu item")?;
    if flag(o, "hidden") {
        return Ok(None);
    }
    let kind_name = req_str(o, "kind", "menu item")?;
    let kind = MenuItemKind::parse(&kind_name)
        .ok_or_else(|| invalid(format!("unknown menu item kind `{kind_name}`")))?;
    let id = opt_str(o, "id").unwrap_or_default();
    if kind.is_selectable() && id.is_empty() {
        return Err(invalid("a menu entry the user can choose needs an id"));
    }
    let mut children = Vec::new();
    if kind == MenuItemKind::Submenu {
        path.push(idx);
        for c in list(o, "children") {
            let ci = parse_u64(c).ok_or_else(|| invalid("menu children must be indices"))? as usize;
            if let Some(e) = build_menu_entry(cx, items, ci, depth + 1, visited, path)? {
                children.push(e);
            }
        }
        path.pop();
    }
    Ok(Some(MenuEntry {
        kind,
        id,
        label: cx.opt_text(o, "label").unwrap_or_default(),
        icon: parse_icon(o, "icon"),
        shortcut: opt_str(o, "shortcut"),
        checked: flag(o, "checked"),
        disabled: flag(o, "disabled"),
        danger: flag(o, "danger"),
        children,
    }))
}

fn parse_toast_spec(cx: &Ctx, v: &Value) -> HostResult<ToastRequest> {
    let o = as_obj(v, "toast spec")?;
    let line_values = list(o, "lines");
    if line_values.len() > TOAST_LINES_MAX {
        return Err(ComponentImportError::limit_exceeded(format!(
            "a toast can have {TOAST_LINES_MAX} lines"
        )));
    }
    let mut lines = Vec::new();
    for l in line_values {
        let lo = as_obj(l, "toast line")?;
        lines.push(ToastLine {
            text: cx.req_text(lo, "text", "toast line")?,
            icon: parse_icon(lo, "icon"),
            progress: opt_f32(lo, "progress").map(|p| p.clamp(0.0, 1.0)),
            tone: parse_tone(lo, "tone", "toast line")?,
        });
    }
    let action_values = list(o, "actions");
    if action_values.len() > TOAST_ACTIONS_MAX {
        return Err(ComponentImportError::limit_exceeded(format!(
            "a toast can have {TOAST_ACTIONS_MAX} actions"
        )));
    }
    let mut actions = Vec::new();
    for a in action_values {
        let ao = as_obj(a, "toast action")?;
        let id = req_str(ao, "id", "toast action")?;
        if id.is_empty() {
            return Err(invalid("a toast action needs an id"));
        }
        actions.push(ToastAction {
            id,
            label: cx.req_text(ao, "label", "toast action")?,
        });
    }
    Ok(ToastRequest {
        toast_id: String::new(),
        title: cx.opt_text(o, "title"),
        lines,
        icon: parse_icon(o, "icon"),
        tone: parse_tone(o, "tone", "toast spec")?,
        duration_ms: get(o, "durationMs")
            .and_then(parse_u64)
            .map(|n| n.min(u64::from(u32::MAX)) as u32),
        actions,
    })
}

fn parse_token_colors(o: &Map<String, Value>, key: &str) -> HostResult<Vec<(String, u32)>> {
    let mut out = Vec::new();
    for tc in list(o, key) {
        let to = as_obj(tc, "token color")?;
        let token = req_str(to, "token", "token color")?;
        if !THEME_TOKENS.contains(&token.as_str()) {
            return Err(invalid(format!("unknown theme token `{token}`")));
        }
        let color = parse_u64(req(to, "color", "token color")?)
            .filter(|c| *c <= u64::from(u32::MAX))
            .ok_or_else(|| invalid("a token color must be 0xRRGGBBAA"))?;
        out.push((token, color as u32));
    }
    if out.len() > THEME_TOKENS.len() {
        return Err(ComponentImportError::limit_exceeded(
            "a theme override has too many colors",
        ));
    }
    Ok(out)
}

fn parse_theme_override(cx: &Ctx, v: &Value) -> HostResult<ThemeOverride> {
    let o = as_obj(v, "theme override")?;
    Ok(ThemeOverride {
        label: cx.req_text(o, "label", "theme override")?,
        light: parse_token_colors(o, "light")?,
        dark: parse_token_colors(o, "dark")?,
    })
}

fn parse_measure_requests(v: &Value) -> HostResult<Vec<MeasureRequest>> {
    let arr = v
        .as_array()
        .ok_or_else(|| invalid("measure-text needs a list"))?;
    if arr.len() > MEASURE_REQUESTS_MAX {
        return Err(ComponentImportError::limit_exceeded(format!(
            "measure-text takes at most {MEASURE_REQUESTS_MAX} strings"
        )));
    }
    let mut out = Vec::with_capacity(arr.len());
    for r in arr {
        let o = as_obj(r, "measure request")?;
        let text = req_str(o, "text", "measure request")?;
        if text.len() > MEASURE_TEXT_MAX_BYTES {
            return Err(ComponentImportError::limit_exceeded(
                "a string to measure is too long",
            ));
        }
        let size = req_str(o, "size", "measure request")?;
        let weight = req_str(o, "weight", "measure request")?;
        let family = req_str(o, "family", "measure request")?;
        out.push(MeasureRequest {
            text,
            size: FontSize::parse(&size)
                .ok_or_else(|| invalid(format!("unknown font size `{size}`")))?,
            weight: FontWeight::parse(&weight)
                .ok_or_else(|| invalid(format!("unknown font weight `{weight}`")))?,
            family: FontFamily::parse(&family)
                .ok_or_else(|| invalid(format!("unknown font family `{family}`")))?,
            max_width: opt_f32(o, "maxWidth"),
        });
    }
    Ok(out)
}

// ------------------------------------------------------------------------------------------------------ text measurement

fn advance_em(ch: char, family: FontFamily) -> f32 {
    if family == FontFamily::Mono {
        return 0.6;
    }
    if ch == ' ' || "iIjl.,:;'|!".contains(ch) {
        0.28
    } else if "mwMW@%".contains(ch) {
        0.86
    } else if ch.is_ascii_uppercase() {
        0.66
    } else if ch.is_ascii_digit() {
        0.6
    } else if (ch as u32) > 0x2e80 {
        1.0 // CJK and everything above
    } else {
        0.54
    }
}

fn round2(x: f32) -> f32 {
    (x * 100.0).round() / 100.0
}

/// Pieces of `s` that each end after a space (the last may not).
fn words_after_spaces(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    for (i, c) in s.char_indices() {
        if c == ' ' {
            out.push(&s[start..=i]);
            start = i + 1;
        }
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

/// The old host's text-size estimate (`measure.ts`): per-character advances of Inter (Cascadia Mono for `mono`),
/// greedy wrapping on spaces, line height 1.4 times the font size. Close enough for label layout in a canvas.
pub fn estimate_text_size(r: &MeasureRequest) -> TextSize {
    let size = r.size.px();
    let factor = size * r.weight.width_factor();
    let width_of = |s: &str| s.chars().map(|c| advance_em(c, r.family)).sum::<f32>() * factor;
    let mut lines: Vec<String> = Vec::new();
    for para in r.text.split('\n') {
        match r.max_width {
            None => lines.push(para.to_owned()),
            Some(max) => {
                let mut cur = String::new();
                let mut cur_w = 0.0f32;
                for word in words_after_spaces(para) {
                    let w = width_of(word);
                    if !cur.is_empty() && cur_w + w > max {
                        lines.push(std::mem::take(&mut cur));
                        cur.push_str(word);
                        cur_w = w;
                    } else {
                        cur.push_str(word);
                        cur_w += w;
                    }
                }
                lines.push(cur);
            }
        }
    }
    let widest = lines
        .iter()
        .map(|l| width_of(l.trim_end_matches(' ')))
        .fold(0.0f32, f32::max);
    let line_count = lines.len().max(1) as u32;
    let line_height = round2(size * 1.4);
    TextSize {
        width: round2(r.max_width.map_or(widest, |m| widest.min(m))),
        height: round2(line_count as f32 * line_height),
        lines: line_count,
    }
}

// ------------------------------------------------------------------------------------------------------ dispatcher

/// Answer one call of the `ui` import. `func` is the WIT function name (kebab-case or camelCase), `args` are the JSON
/// arguments the linker produced, `has_permission` answers `ui.windows` and `ui.theme` for the calling plugin.
///
/// Returns `Ok(None)` when `func` is not a `ui` function, `Ok(Some(json))` with the value for the guest (`null` for
/// functions without a result), or the WIT error. A WIT error from a function without `result` traps the plugin call,
/// so those functions only fail on malformed arguments.
pub fn dispatch_ui_import(
    host: &PluginUiHost,
    plugin_id: &str,
    func: &str,
    args: &[Value],
    has_permission: &dyn Fn(&str) -> bool,
) -> HostResult<Option<Value>> {
    let f = kebab_case(func);
    let hooks = host.hooks();
    let cx = Ctx {
        plugin_id,
        resolver: &hooks.resolver,
    };
    let value = match f.as_str() {
        "push" => {
            let instance = instance_arg(args, 0, "push")?;
            let update = parse_render_result(&cx, arg(args, 1, "push")?)?;
            host.push(plugin_id, instance, update)?;
            Value::Null
        }
        "refresh" => {
            host.refresh(plugin_id, instance_arg(args, 0, "refresh")?);
            Value::Null
        }
        "focus" => {
            let instance = instance_arg(args, 0, "focus")?;
            host.focus(plugin_id, instance, &str_arg(args, 1, "focus")?);
            Value::Null
        }
        "scroll-to" => {
            let instance = instance_arg(args, 0, "scroll-to")?;
            let key = str_arg(args, 1, "scroll-to")?;
            let align = str_arg(args, 2, "scroll-to")?;
            let align = ScrollAlign::parse(&align)
                .ok_or_else(|| invalid(format!("unknown scroll alignment `{align}`")))?;
            host.scroll_to(plugin_id, instance, &key, align);
            Value::Null
        }
        "form-values" => {
            let fields = host
                .form_values(plugin_id, instance_arg(args, 0, "form-values")?)
                .unwrap_or_default();
            Value::Array(fields.iter().map(FormField::to_wit).collect())
        }
        "web-post-message" => {
            let instance = instance_arg(args, 0, "web-post-message")?;
            let key = str_arg(args, 1, "web-post-message")?;
            let message = str_arg(args, 2, "web-post-message")?;
            host.web_post_message(plugin_id, instance, &key, &message)?;
            Value::Null
        }
        "open-dialog" => {
            let spec = parse_dialog_spec(&cx, arg(args, 0, "open-dialog")?)?;
            instance_id_json(host.open_dialog(plugin_id, spec)?)
        }
        "update-dialog" => {
            let instance = instance_arg(args, 0, "update-dialog")?;
            let update = parse_render_result(&cx, arg(args, 1, "update-dialog")?)?;
            host.update_dialog(plugin_id, instance, update)?;
            Value::Null
        }
        "close-dialog" => {
            let instance = instance_arg(args, 0, "close-dialog")?;
            let button = args.get(1).and_then(Value::as_str).map(str::to_owned);
            host.close_dialog(plugin_id, instance, button);
            Value::Null
        }
        "alert" => {
            let alert = AlertRequest {
                title: cx.text(arg(args, 0, "alert")?),
                message: cx.text(arg(args, 1, "alert")?),
                tone: {
                    let t = str_arg(args, 2, "alert")?;
                    Tone::parse(&t).ok_or_else(|| invalid(format!("unknown tone `{t}`")))?
                },
            };
            host.alert(plugin_id, alert);
            Value::Null
        }
        "confirm" => {
            let spec = parse_confirm_spec(&cx, arg(args, 0, "confirm")?)?;
            let (accepted, checkbox) = host.confirm(plugin_id, spec);
            json!({ "accepted": accepted, "checkbox": checkbox })
        }
        "prompt" => {
            let spec = parse_prompt_spec(&cx, arg(args, 0, "prompt")?)?;
            host.prompt(plugin_id, spec)
                .map_or(Value::Null, Value::String)
        }
        "open-window" => {
            if !has_permission("ui.windows") {
                return Err(ComponentImportError::permission_denied("ui.windows"));
            }
            return Err(ComponentImportError::unavailable(
                "ui.open-window: Zinc cannot open a second window yet; use ui.open-dialog or extend.open-tab",
            ));
        }
        "close-window" => Value::Null,
        "popup-menu" => {
            let anchor = parse_anchor(arg(args, 0, "popup-menu")?)?;
            let entries = parse_menu_entries(&cx, arg(args, 1, "popup-menu")?)?;
            host.popup_menu(plugin_id, PopupMenuRequest { anchor, entries })?
                .map_or(Value::Null, Value::String)
        }
        "show-toast" => {
            let toast = parse_toast_spec(&cx, arg(args, 0, "show-toast")?)?;
            instance_id_json(host.show_toast(plugin_id, toast)?)
        }
        "update-toast" => {
            let instance = instance_arg(args, 0, "update-toast")?;
            let toast = parse_toast_spec(&cx, arg(args, 1, "update-toast")?)?;
            host.update_toast(plugin_id, instance, toast);
            Value::Null
        }
        "close-toast" => {
            host.close_toast(plugin_id, instance_arg(args, 0, "close-toast")?);
            Value::Null
        }
        "get-theme" => host.theme_info_json(),
        "set-theme-override" => {
            if !has_permission("ui.theme") {
                return Err(ComponentImportError::permission_denied("ui.theme"));
            }
            let over = parse_theme_override(&cx, arg(args, 0, "set-theme-override")?)?;
            host.set_theme_override(plugin_id, over);
            Value::Null
        }
        "clear-theme-override" => {
            host.clear_theme_override(plugin_id);
            Value::Null
        }
        "measure-text" => {
            let requests = parse_measure_requests(arg(args, 0, "measure-text")?)?;
            Value::Array(
                host.measure_text(&requests)
                    .into_iter()
                    .map(|s| json!({ "width": s.width, "height": s.height, "lines": s.lines }))
                    .collect(),
            )
        }
        _ => return Ok(None),
    };
    Ok(Some(value))
}

/// The WIT function names [`dispatch_ui_import`] handles (the 22 functions of `interface ui`).
pub const UI_IMPORT_FUNCTIONS: &[&str] = &[
    "push",
    "refresh",
    "focus",
    "scroll-to",
    "form-values",
    "web-post-message",
    "open-dialog",
    "update-dialog",
    "close-dialog",
    "alert",
    "confirm",
    "prompt",
    "open-window",
    "close-window",
    "popup-menu",
    "show-toast",
    "update-toast",
    "close-toast",
    "get-theme",
    "set-theme-override",
    "clear-theme-override",
    "measure-text",
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;
    use std::time::Instant;

    const P: &str = "demo@example.org";

    fn plain(s: &str) -> Value {
        json!({ "tag": "plain", "val": s })
    }

    fn call(host: &PluginUiHost, func: &str, args: &[Value]) -> HostResult<Option<Value>> {
        dispatch_ui_import(host, P, func, args, &|_| false)
    }

    fn call_ok(host: &PluginUiHost, func: &str, args: &[Value]) -> Value {
        call(host, func, args)
            .expect("call failed")
            .expect("not a ui function")
    }

    fn err_tag(e: &ComponentImportError) -> String {
        match e {
            ComponentImportError::Wit(v) => v
                .get("tag")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            ComponentImportError::Trap(_) => "trap".to_owned(),
        }
    }

    fn id_of(v: &Value) -> InstanceId {
        parse_u64(v).expect("instance id")
    }

    fn tree_json() -> String {
        json!({ "type": "box", "children": [{ "type": "text", "text": "Hello" }] }).to_string()
    }

    fn dialog_spec(modal: bool) -> Value {
        json!({
            "title": plain("Export"),
            "content": tree_json(),
            "buttons": [
                { "id": "ok", "label": plain("Export"), "role": "accept", "disabled": false, "closes": true, "isDefault": true },
                { "id": "more", "label": plain("More"), "role": "extra", "disabled": false, "closes": false, "isDefault": false },
                { "id": "cancel", "label": plain("Cancel"), "role": "cancel", "disabled": false, "closes": true, "isDefault": false },
            ],
            "resizable": false,
            "modal": modal,
            "dismissOnEscape": true,
        })
    }

    fn toast_spec(title: Option<&str>, lines: &[(&str, Option<f64>)], tone: &str) -> Value {
        let lines: Vec<Value> = lines
            .iter()
            .map(|(t, p)| {
                let mut l = json!({ "text": plain(t), "tone": "neutral" });
                if let Some(p) = p {
                    l["progress"] = json!(p);
                }
                l
            })
            .collect();
        let mut spec = json!({
            "lines": lines,
            "tone": tone,
            "actions": [{ "id": "undo", "label": plain("Undo") }],
        });
        if let Some(t) = title {
            spec["title"] = plain(t);
        }
        spec
    }

    fn wait_for_action(host: &PluginUiHost, mut pick: impl FnMut(&UiAction) -> bool) -> UiAction {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut seen = Vec::new();
        while Instant::now() < deadline {
            seen.extend(host.drain_actions());
            if let Some(pos) = seen.iter().position(&mut pick) {
                return seen.remove(pos);
            }
            thread::sleep(Duration::from_millis(5));
        }
        panic!("no matching action, saw {seen:?}");
    }

    #[test]
    fn unknown_function_is_not_handled() {
        let host = PluginUiHost::new();
        assert_eq!(call(&host, "no-such-call", &[]).unwrap(), None);
        for name in UI_IMPORT_FUNCTIONS {
            // every listed function is recognised (it may fail on missing arguments, but never as "not handled")
            assert!(
                call(&host, name, &[]).map(|v| v.is_some()).unwrap_or(true),
                "{name}"
            );
        }
    }

    #[test]
    fn toast_roundtrip_flattens_lines_like_the_old_host() {
        let host = PluginUiHost::new();
        let spec = toast_spec(
            None,
            &[("Importing", Some(0.456)), ("3 items", None)],
            "info",
        );
        let instance = id_of(&call_ok(&host, "show-toast", &[spec]));
        let actions = host.drain_actions();
        let [UiAction::ShowToast {
            instance: i, toast, ..
        }] = actions.as_slice()
        else {
            panic!("expected one ShowToast, got {actions:?}");
        };
        assert_eq!(*i, instance);
        assert_eq!(toast.toast_id, format!("wp-{P}-{instance}"));
        assert_eq!(toast.display_title(), "Importing  46%");
        assert_eq!(toast.display_description().as_deref(), Some("3 items"));
        assert_eq!(toast.kind(), "info");
        assert_eq!(toast.duration_ms, None);

        // A title keeps every line in the description.
        let spec = toast_spec(Some("Done"), &[("Imported 3", None)], "success");
        call_ok(
            &host,
            "update-toast",
            &[json!({ "$big": instance.to_string() }), spec],
        );
        let actions = host.drain_actions();
        let [UiAction::UpdateToast { toast, .. }] = actions.as_slice() else {
            panic!("expected one UpdateToast, got {actions:?}");
        };
        assert_eq!(toast.toast_id, format!("wp-{P}-{instance}"));
        assert_eq!(toast.display_title(), "Done");
        assert_eq!(toast.display_description().as_deref(), Some("Imported 3"));
        assert_eq!(toast.kind(), "success");
    }

    #[test]
    fn toast_actions_and_dismissal_reach_the_plugin_as_events() {
        let host = PluginUiHost::new();
        let instance = id_of(&call_ok(
            &host,
            "show-toast",
            &[toast_spec(Some("Moved"), &[], "info")],
        ));
        host.drain_actions();

        assert!(host.toast_action_pressed(instance, "nope").is_none());
        let d = host
            .toast_action_pressed(instance, "undo")
            .expect("delivery");
        assert_eq!(d.plugin_id, P);
        assert_eq!(d.events.len(), 1);
        assert_eq!(d.events[0].handler, "undo");
        assert_eq!(d.events[0].kind, "press");
        let args = d.call_args(0).unwrap();
        assert_eq!(parse_u64(&args[0]), Some(instance));
        assert_eq!(args[1]["handler"], "undo");
        assert_eq!(args[1]["payload"]["tag"], "none");

        let d = host.toast_dismissed(instance).expect("close delivery");
        assert_eq!(d.events[0].kind, "close");
        assert!(!d.unmount);
        // The toast is gone: an update is ignored and a second dismissal is nothing.
        assert!(!host.update_toast(P, instance, toast_request("x")));
        assert!(host.toast_dismissed(instance).is_none());
        assert_eq!(
            call_ok(
                &host,
                "update-toast",
                &[json!(instance), toast_spec(None, &[], "info")]
            ),
            Value::Null
        );
        assert!(host.drain_actions().is_empty());
    }

    fn toast_request(title: &str) -> ToastRequest {
        ToastRequest {
            toast_id: String::new(),
            title: Some(title.to_owned()),
            lines: Vec::new(),
            icon: None,
            tone: Tone::Info,
            duration_ms: Some(1000),
            actions: Vec::new(),
        }
    }

    #[test]
    fn close_toast_dismisses_by_toast_id_and_only_for_the_owner() {
        let host = PluginUiHost::new();
        let instance = id_of(&call_ok(
            &host,
            "show-toast",
            &[toast_spec(Some("A"), &[], "error")],
        ));
        host.drain_actions();
        // another plugin cannot close it
        assert!(!host.close_toast("other@example.org", instance));
        assert!(host.drain_actions().is_empty());
        call_ok(&host, "close-toast", &[json!(instance)]);
        let actions = host.drain_actions();
        assert_eq!(
            actions,
            vec![UiAction::CloseToast {
                plugin_id: P.to_owned(),
                instance,
                toast_id: format!("wp-{P}-{instance}"),
            }]
        );
        assert!(!host.toast_expired(instance));
    }

    #[test]
    fn toast_limits_and_validation() {
        let host = PluginUiHost::new();
        for _ in 0..TOASTS_PER_PLUGIN_MAX {
            call_ok(&host, "show-toast", &[toast_spec(Some("t"), &[], "info")]);
        }
        let e = call(&host, "show-toast", &[toast_spec(Some("t"), &[], "info")]).unwrap_err();
        assert_eq!(err_tag(&e), "limit-exceeded");

        let host = PluginUiHost::new();
        let mut spec = toast_spec(Some("t"), &[], "info");
        spec["tone"] = json!("loud");
        assert_eq!(
            err_tag(&call(&host, "show-toast", &[spec]).unwrap_err()),
            "invalid-argument"
        );
        let mut spec = toast_spec(Some("t"), &[], "info");
        spec["actions"] = json!([{ "id": "", "label": plain("x") }]);
        assert_eq!(
            err_tag(&call(&host, "show-toast", &[spec]).unwrap_err()),
            "invalid-argument"
        );
    }

    #[test]
    fn localized_text_uses_fallback_and_arguments() {
        let v = json!({
            "tag": "localized",
            "val": {
                "id": "greeting",
                "args": [
                    { "name": "name", "value": { "tag": "text", "val": "Ada" } },
                    { "name": "n", "value": { "tag": "integer", "val": { "$big": "3" } } },
                ],
                "fallback": "Hello {$name}, {$n} new",
            }
        });
        assert_eq!(default_ui_text(&v), "Hello Ada, 3 new");
        let no_fallback = json!({ "tag": "localized", "val": { "id": "greeting", "args": [] } });
        assert_eq!(default_ui_text(&no_fallback), "greeting");
        assert_eq!(default_ui_text(&plain("x")), "x");

        // A plugged-in resolver wins.
        let host = PluginUiHost::new();
        host.set_text_resolver(Arc::new(|plugin_id: &str, v: &Value| {
            format!("{plugin_id}:{}", default_ui_text(v))
        }));
        call_ok(&host, "show-toast", &[toast_spec(Some("Hi"), &[], "info")]);
        let actions = host.drain_actions();
        let [UiAction::ShowToast { toast, .. }] = actions.as_slice() else {
            panic!("{actions:?}")
        };
        assert_eq!(toast.display_title(), format!("{P}:Hi"));
    }

    #[test]
    fn dialog_opens_with_defaults_and_enforces_limits() {
        let host = PluginUiHost::new();
        let a = id_of(&call_ok(&host, "open-dialog", &[dialog_spec(true)]));
        let actions = host.drain_actions();
        let [UiAction::OpenDialog {
            instance, dialog, ..
        }] = actions.as_slice()
        else {
            panic!("{actions:?}")
        };
        assert_eq!(*instance, a);
        assert_eq!(dialog.title, "Export");
        assert_eq!(dialog.width, DEFAULT_DIALOG_WIDTH);
        assert_eq!(dialog.buttons.len(), 3);
        assert_eq!(dialog.buttons[0].role, ButtonRole::Accept);
        assert!(dialog.buttons[0].is_default);
        assert!(!dialog.buttons[1].closes);
        assert_eq!(dialog.content.root["type"], "box");
        assert_eq!(dialog.view_context("dark", "de-DE")["surface"], "dialog");
        assert_eq!(dialog.view_context("dark", "de-DE")["locale"], "de-DE");

        // one modal at a time
        let e = call(&host, "open-dialog", &[dialog_spec(true)]).unwrap_err();
        assert_eq!(err_tag(&e), "limit-exceeded");
        // three modeless ones, not four
        for _ in 0..MODELESS_DIALOG_MAX {
            call_ok(&host, "open-dialog", &[dialog_spec(false)]);
        }
        let e = call(&host, "open-dialog", &[dialog_spec(false)]).unwrap_err();
        assert_eq!(err_tag(&e), "limit-exceeded");
        // another plugin has its own budget
        let other = dispatch_ui_import(
            &host,
            "other@example.org",
            "open-dialog",
            &[dialog_spec(true)],
            &|_| false,
        );
        assert!(other.is_ok());

        // closing the first frees the modal slot
        let d = host.dialog_closed(a, Some("ok")).expect("delivery");
        assert!(d.unmount);
        call_ok(&host, "open-dialog", &[dialog_spec(true)]);
    }

    #[test]
    fn dialog_rejects_bad_content_and_buttons() {
        let host = PluginUiHost::new();
        let mut spec = dialog_spec(false);
        spec["content"] = json!("{ not json");
        assert_eq!(
            err_tag(&call(&host, "open-dialog", &[spec]).unwrap_err()),
            "invalid-argument"
        );
        let mut spec = dialog_spec(false);
        spec["content"] = json!(json!({ "type": "hologram" }).to_string());
        assert_eq!(
            err_tag(&call(&host, "open-dialog", &[spec]).unwrap_err()),
            "invalid-argument"
        );
        let mut spec = dialog_spec(false);
        spec["buttons"][0]["role"] = json!("boss");
        assert_eq!(
            err_tag(&call(&host, "open-dialog", &[spec]).unwrap_err()),
            "invalid-argument"
        );
        let mut spec = dialog_spec(false);
        spec["buttons"] = json!((0..=DIALOG_BUTTONS_MAX)
            .map(|i| json!({ "id": format!("b{i}"), "label": plain("b"), "role": "extra", "disabled": false, "closes": true, "isDefault": false }))
            .collect::<Vec<_>>());
        assert_eq!(
            err_tag(&call(&host, "open-dialog", &[spec]).unwrap_err()),
            "limit-exceeded"
        );
        // nothing was opened by the failures
        assert!(host.drain_actions().is_empty());
    }

    #[test]
    fn dialog_content_also_accepts_the_tree_record_form() {
        let host = PluginUiHost::new();
        let mut spec = dialog_spec(false);
        spec["content"] =
            json!(json!({ "rev": 4, "root": { "type": "text", "text": "x" } }).to_string());
        call_ok(&host, "open-dialog", &[spec]);
        let actions = host.drain_actions();
        let [UiAction::OpenDialog { dialog, .. }] = actions.as_slice() else {
            panic!("{actions:?}")
        };
        assert_eq!(dialog.content.rev, 4);
        assert_eq!(dialog.content.root["type"], "text");
    }

    #[test]
    fn dialog_events_report_button_then_form() {
        let host = PluginUiHost::new();
        let mut spec = dialog_spec(false);
        spec["content"] = json!(json!({ "type": "form", "children": [
            { "type": "text-input", "name": "title", "value": "" },
            { "type": "number-input", "name": "copies", "value": 2 },
        ] })
        .to_string());
        let a = id_of(&call_ok(&host, "open-dialog", &[spec]));
        host.drain_actions();

        assert!(host.dialog_button_pressed(a, "missing").is_none());
        let press = host.dialog_button_pressed(a, "more").expect("press");
        assert_eq!(press.events[0].kind, "press");
        assert_eq!(press.events[0].handler, "more");
        assert!(!press.unmount);

        // one input edited, one left as the tree had it
        host.set_form_value(a, "title", FormValue::Text("T".to_owned()));
        let d = host.dialog_closed(a, Some("ok")).expect("close");
        assert!(d.unmount);
        assert_eq!(d.events.len(), 2);
        assert_eq!(d.events[0].kind, "close");
        assert_eq!(d.events[0].payload, json!({ "tag": "button", "val": "ok" }));
        assert_eq!(d.events[1].payload["tag"], "form");
        assert_eq!(d.events[1].payload["val"][0]["name"], "title");
        assert_eq!(
            d.events[1].payload["val"][0]["value"],
            json!({ "tag": "text", "val": "T" })
        );
        assert_eq!(d.events[1].payload["val"][1]["value"]["val"], json!(2.0));
        // gone now
        assert!(host.dialog_closed(a, None).is_none());

        // dismissed without inputs: one event, payload none, empty handler
        let b = id_of(&call_ok(&host, "open-dialog", &[dialog_spec(false)]));
        let d = host.dialog_closed(b, None).unwrap();
        assert_eq!(d.events.len(), 1);
        assert_eq!(d.events[0].handler, "");
        assert_eq!(d.events[0].payload, json!({ "tag": "none" }));
    }

    #[test]
    fn update_dialog_applies_json_and_patches_and_reports_stale_patches() {
        let host = PluginUiHost::new();
        let a = id_of(&call_ok(&host, "open-dialog", &[dialog_spec(false)]));
        host.drain_actions();
        let id = json!({ "$big": a.to_string() });

        // whole tree
        let tree = json!({ "rev": 1, "root": { "type": "box", "key": "r", "children": [{ "type": "text", "key": "t", "text": "A" }] } });
        let update = json!({ "content": { "tag": "json", "val": tree.to_string() }, "focus": "t",
            "meta": { "title": plain("Renamed"), "buttons": [{ "id": "ok", "disabled": true, "hidden": false }] } });
        call_ok(&host, "update-dialog", &[id.clone(), update]);
        let actions = host.drain_actions();
        let [UiAction::UpdateDialog { update, .. }] = actions.as_slice() else {
            panic!("{actions:?}")
        };
        assert_eq!(update.focus.as_deref(), Some("t"));
        let meta = update.meta.as_ref().unwrap();
        assert_eq!(meta.title.as_deref(), Some("Renamed"));
        assert_eq!(
            meta.buttons,
            vec![ButtonState {
                id: "ok".to_owned(),
                disabled: true,
                hidden: false
            }]
        );

        // patch at the current revision works
        let patch = json!({ "baseRev": 1, "rev": 2, "ops": [{ "op": "set-node", "key": "t", "node": { "type": "text", "key": "t", "text": "B" } }] });
        let update = json!({ "content": { "tag": "patch", "val": patch.to_string() } });
        call_ok(&host, "update-dialog", &[id.clone(), update]);
        assert!(matches!(
            host.drain_actions().as_slice(),
            [UiAction::UpdateDialog { .. }]
        ));

        // replaying it is a conflict, nothing is queued
        let update = json!({ "content": { "tag": "patch", "val": patch.to_string() } });
        let e = call(&host, "update-dialog", &[id.clone(), update]).unwrap_err();
        assert_eq!(err_tag(&e), "conflict");
        assert!(host.drain_actions().is_empty());

        // unchanged content with a closed dialog is ignored
        host.dialog_closed(a, None);
        let update = json!({ "content": { "tag": "unchanged" } });
        assert_eq!(call_ok(&host, "update-dialog", &[id, update]), Value::Null);
        assert!(host.drain_actions().is_empty());
    }

    #[test]
    fn close_dialog_only_for_the_owning_plugin() {
        let host = PluginUiHost::new();
        let a = id_of(&call_ok(&host, "open-dialog", &[dialog_spec(false)]));
        host.drain_actions();
        let other = dispatch_ui_import(
            &host,
            "other@example.org",
            "close-dialog",
            &[json!(a), json!("ok")],
            &|_| false,
        );
        assert_eq!(other.unwrap(), Some(Value::Null));
        assert!(host.drain_actions().is_empty());
        call_ok(&host, "close-dialog", &[json!(a), json!("ok")]);
        assert_eq!(
            host.drain_actions(),
            vec![UiAction::CloseDialog {
                plugin_id: P.to_owned(),
                instance: a,
                button: Some("ok".to_owned())
            }]
        );
    }

    #[test]
    fn view_calls_need_a_registered_view_of_the_same_plugin() {
        let host = PluginUiHost::new();
        let update = json!({ "content": { "tag": "unchanged" } });
        // unknown instance: ignored
        call_ok(&host, "push", &[json!(7), update.clone()]);
        call_ok(&host, "refresh", &[json!(7)]);
        assert!(host.drain_actions().is_empty());
        assert_eq!(call_ok(&host, "form-values", &[json!(7)]), json!([]));

        host.register_view(P, 7);
        assert!(host.owns_instance(P, 7));
        assert!(!host.owns_instance("other@example.org", 7));
        call_ok(&host, "push", &[json!(7), update]);
        call_ok(&host, "refresh", &[json!(7)]);
        call_ok(&host, "focus", &[json!(7), json!("name")]);
        call_ok(
            &host,
            "scroll-to",
            &[json!(7), json!("row-9"), json!("nearest")],
        );
        call_ok(
            &host,
            "web-post-message",
            &[json!(7), json!("web"), json!("{\"a\":1}")],
        );
        let actions = host.drain_actions();
        assert!(matches!(actions[0], UiAction::Push { instance: 7, .. }));
        assert!(matches!(actions[1], UiAction::Refresh { instance: 7, .. }));
        assert_eq!(
            actions[2],
            UiAction::Focus {
                plugin_id: P.to_owned(),
                instance: 7,
                key: "name".to_owned()
            }
        );
        assert_eq!(
            actions[3],
            UiAction::ScrollTo {
                plugin_id: P.to_owned(),
                instance: 7,
                key: "row-9".to_owned(),
                align: ScrollAlign::Nearest
            }
        );
        assert_eq!(
            actions[4],
            UiAction::WebPostMessage {
                plugin_id: P.to_owned(),
                instance: 7,
                key: "web".to_owned(),
                message: "{\"a\":1}".to_owned()
            }
        );

        // form values come from what the view reported
        host.set_form_values(
            7,
            vec![FormField {
                name: "q".to_owned(),
                value: FormValue::Flag(true),
            }],
        );
        assert_eq!(
            call_ok(&host, "form-values", &[json!(7)]),
            json!([{ "name": "q", "value": { "tag": "flag", "val": true } }])
        );
        // other plugins see nothing
        let other = dispatch_ui_import(
            &host,
            "other@example.org",
            "form-values",
            &[json!(7)],
            &|_| false,
        );
        assert_eq!(other.unwrap(), Some(json!([])));

        host.unregister_view(7);
        call_ok(&host, "refresh", &[json!(7)]);
        assert!(host.drain_actions().is_empty());

        // bad arguments are errors
        assert_eq!(
            err_tag(
                &call(&host, "scroll-to", &[json!(7), json!("k"), json!("middle")]).unwrap_err()
            ),
            "invalid-argument"
        );
        host.register_view(P, 8);
        let big = "x".repeat(WEB_MESSAGE_MAX_BYTES + 1);
        assert_eq!(
            err_tag(
                &call(
                    &host,
                    "web-post-message",
                    &[json!(8), json!("w"), json!(big)]
                )
                .unwrap_err()
            ),
            "limit-exceeded"
        );
    }

    #[test]
    fn instance_ids_never_collide_across_views_dialogs_and_toasts() {
        let host = PluginUiHost::with_first_instance(50);
        let view = host.alloc_instance();
        let dialog = id_of(&call_ok(&host, "open-dialog", &[dialog_spec(false)]));
        let toast = id_of(&call_ok(
            &host,
            "show-toast",
            &[toast_spec(Some("t"), &[], "info")],
        ));
        assert_eq!((view, dialog, toast), (50, 51, 52));
    }

    #[test]
    fn confirm_uses_the_inline_responder_and_hides_an_unrequested_checkbox() {
        let host = PluginUiHost::new();
        host.set_responder(Some(Arc::new(|_: &str, action: &UiAction| match action {
            UiAction::Confirm { confirm, .. } => {
                assert_eq!(confirm.accept_text(), "Delete");
                assert_eq!(confirm.cancel_text(), "Cancel");
                assert!(confirm.destructive);
                Some(UiAnswer::Confirm {
                    accepted: true,
                    checkbox: true,
                })
            }
            _ => None,
        })));
        let spec = json!({
            "title": plain("Delete"), "message": plain("Sure?"), "acceptLabel": plain("Delete"),
            "destructive": true,
        });
        // no checkbox label: the checkbox answer is forced to false
        assert_eq!(
            call_ok(&host, "confirm", &[spec.clone()]),
            json!({ "accepted": true, "checkbox": false })
        );
        let mut with_box = spec;
        with_box["checkboxLabel"] = plain("Do not ask again");
        assert_eq!(
            call_ok(&host, "confirm", &[with_box]),
            json!({ "accepted": true, "checkbox": true })
        );
        // answered inline: nothing was queued
        assert!(host.drain_actions().is_empty());
    }

    #[test]
    fn blocking_calls_wait_for_the_ui_answer() {
        let host = PluginUiHost::new();
        let worker = {
            let host = host.clone();
            thread::spawn(move || {
                let spec = json!({ "title": plain("Name"), "message": plain("Your name"), "value": "x", "password": false });
                host.interactive(P, || call_ok(&host, "prompt", &[spec]))
            })
        };
        let action = wait_for_action(&host, |a| matches!(a, UiAction::Prompt { .. }));
        let UiAction::Prompt {
            request,
            prompt,
            plugin_id,
        } = action
        else {
            unreachable!()
        };
        assert_eq!(plugin_id, P);
        assert_eq!(prompt.value, "x");
        assert_eq!(prompt.message.as_deref(), Some("Your name"));
        assert!(host.answer(request, UiAnswer::Prompt(Some("Ada".to_owned()))));
        assert_eq!(worker.join().unwrap(), json!("Ada"));
        // a second answer is refused
        assert!(!host.answer(request, UiAnswer::Prompt(None)));
    }

    #[test]
    fn alert_blocks_until_acknowledged_and_carries_the_tone() {
        let host = PluginUiHost::new();
        let worker = {
            let host = host.clone();
            thread::spawn(move || {
                host.interactive(P, || {
                    call_ok(
                        &host,
                        "alert",
                        &[plain("Oops"), plain("It broke"), json!("error")],
                    )
                })
            })
        };
        let action = wait_for_action(&host, |a| matches!(a, UiAction::Alert { .. }));
        let UiAction::Alert { request, alert, .. } = action else {
            unreachable!()
        };
        assert_eq!(alert.tone, Tone::Error);
        assert_eq!(alert.tone.icon_name(), "circle-x");
        assert_eq!(alert.tone.color_token(), "destructive");
        assert_eq!(alert.message, "It broke");
        assert!(host.answer(request, UiAnswer::Ack));
        assert_eq!(worker.join().unwrap(), Value::Null);
    }

    #[test]
    fn blocking_call_times_out_as_dismissed_and_withdraws_its_action() {
        let host = PluginUiHost::new();
        host.set_blocking_timeout(Duration::from_millis(30));
        let spec = json!({ "title": plain("t"), "message": plain("m"), "destructive": false });
        assert_eq!(
            host.interactive(P, || call_ok(&host, "confirm", &[spec.clone()])),
            json!({ "accepted": false, "checkbox": false })
        );
        assert!(
            host.drain_actions().is_empty(),
            "the unanswered request is withdrawn"
        );

        // zero timeout: no waiting even where waiting is allowed
        host.set_blocking_timeout(Duration::ZERO);
        assert_eq!(
            host.interactive(P, || call_ok(&host, "confirm", &[spec])),
            json!({ "accepted": false, "checkbox": false })
        );
        assert!(host.drain_actions().is_empty());
    }

    #[test]
    fn clearing_a_plugin_releases_its_blocked_call_and_closes_its_ui() {
        let host = PluginUiHost::new();
        call_ok(&host, "open-dialog", &[dialog_spec(true)]);
        call_ok(&host, "show-toast", &[toast_spec(Some("t"), &[], "info")]);
        host.register_view(P, 3);
        host.drain_actions();

        let worker = {
            let host = host.clone();
            thread::spawn(move || {
                let spec =
                    json!({ "title": plain("t"), "message": plain("m"), "destructive": false });
                host.interactive(P, || call_ok(&host, "confirm", &[spec]))
            })
        };
        let UiAction::Confirm { request, .. } =
            wait_for_action(&host, |a| matches!(a, UiAction::Confirm { .. }))
        else {
            unreachable!()
        };
        // the UI already drained the confirm, so clearing must tell it to close
        host.clear_plugin(P);
        assert_eq!(
            worker.join().unwrap(),
            json!({ "accepted": false, "checkbox": false })
        );
        let actions = host.drain_actions();
        assert!(actions
            .iter()
            .any(|a| matches!(a, UiAction::CloseDialog { button: None, .. })));
        assert!(actions
            .iter()
            .any(|a| matches!(a, UiAction::CloseToast { .. })));
        assert!(actions.contains(&UiAction::CancelRequest { request }));
        assert!(!host.owns_instance(P, 3));
        // dialog slot is free again
        call_ok(&host, "open-dialog", &[dialog_spec(true)]);
    }

    #[test]
    fn clear_all_covers_every_plugin() {
        let host = PluginUiHost::new();
        call_ok(&host, "show-toast", &[toast_spec(Some("a"), &[], "info")]);
        dispatch_ui_import(
            &host,
            "b@example.org",
            "show-toast",
            &[toast_spec(Some("b"), &[], "info")],
            &|_| false,
        )
        .unwrap();
        host.drain_actions();
        host.clear_all();
        let closed: Vec<String> = host
            .drain_actions()
            .into_iter()
            .filter_map(|a| match a {
                UiAction::CloseToast { plugin_id, .. } => Some(plugin_id),
                _ => None,
            })
            .collect();
        assert_eq!(closed.len(), 2);
        assert!(closed.contains(&P.to_owned()) && closed.contains(&"b@example.org".to_owned()));
    }

    fn menu_json() -> Value {
        json!({
            "roots": [0, 1, 2, 5],
            "items": [
                { "kind": "item", "id": "open", "label": plain("Open"), "shortcut": "Ctrl+O", "checked": false, "disabled": false, "hidden": false, "danger": false, "children": [] },
                { "kind": "separator", "id": "", "checked": false, "disabled": false, "hidden": false, "danger": false, "children": [] },
                { "kind": "submenu", "id": "", "label": plain("More"), "checked": false, "disabled": false, "hidden": false, "danger": false, "children": [3, 4] },
                { "kind": "check", "id": "wrap", "label": plain("Wrap"), "checked": true, "disabled": false, "hidden": false, "danger": false, "children": [] },
                { "kind": "item", "id": "off", "label": plain("Off"), "checked": false, "disabled": true, "hidden": false, "danger": false, "children": [] },
                { "kind": "item", "id": "gone", "label": plain("Gone"), "checked": false, "disabled": false, "hidden": true, "danger": false, "children": [] },
            ],
        })
    }

    #[test]
    fn popup_menu_builds_nested_entries_and_validates_the_answer() {
        let host = PluginUiHost::new();
        host.set_responder(Some(Arc::new(|_: &str, action: &UiAction| match action {
            UiAction::PopupMenu { menu, .. } => {
                assert_eq!(menu.anchor, MenuAnchor::Point { x: 10.0, y: 20.0 });
                // hidden root dropped, separator and submenu kept
                assert_eq!(menu.entries.len(), 3);
                assert_eq!(menu.entries[0].label, "Open");
                assert_eq!(menu.entries[0].shortcut.as_deref(), Some("Ctrl+O"));
                assert_eq!(menu.entries[1].kind, MenuItemKind::Separator);
                let sub = &menu.entries[2];
                assert_eq!(sub.kind, MenuItemKind::Submenu);
                assert_eq!(sub.children.len(), 2);
                assert!(sub.children[0].checked);
                assert!(sub.children[1].disabled);
                Some(UiAnswer::Menu(Some("wrap".to_owned())))
            }
            _ => None,
        })));
        let at = json!({ "tag": "point", "val": { "x": 10.0, "y": 20.0 } });
        assert_eq!(
            call_ok(&host, "popup-menu", &[at.clone(), menu_json()]),
            json!("wrap")
        );

        // a disabled entry, an unknown id and a hidden id all read as dismissed
        for bad in ["off", "nope", "gone", "more"] {
            let bad = bad.to_owned();
            host.set_responder(Some(Arc::new(move |_: &str, _: &UiAction| {
                Some(UiAnswer::Menu(Some(bad.clone())))
            })));
            assert_eq!(
                call_ok(&host, "popup-menu", &[at.clone(), menu_json()]),
                Value::Null
            );
        }
        // a wrong kind of answer also reads as dismissed
        host.set_responder(Some(Arc::new(|_: &str, _: &UiAction| Some(UiAnswer::Ack))));
        assert_eq!(
            call_ok(&host, "popup-menu", &[at, menu_json()]),
            Value::Null
        );
    }

    #[test]
    fn popup_menu_rejects_bad_menus_and_foreign_anchors() {
        let host = PluginUiHost::new();
        let at = json!({ "tag": "pointer" });
        // index out of range
        let m = json!({ "roots": [9], "items": [] });
        assert_eq!(
            err_tag(&call(&host, "popup-menu", &[at.clone(), m]).unwrap_err()),
            "invalid-argument"
        );
        // cycle
        let m = json!({ "roots": [0], "items": [
            { "kind": "submenu", "id": "", "checked": false, "disabled": false, "hidden": false, "danger": false, "children": [0] } ] });
        assert_eq!(
            err_tag(&call(&host, "popup-menu", &[at.clone(), m]).unwrap_err()),
            "invalid-argument"
        );
        // chooseable entry without id
        let m = json!({ "roots": [0], "items": [
            { "kind": "item", "id": "", "checked": false, "disabled": false, "hidden": false, "danger": false, "children": [] } ] });
        assert_eq!(
            err_tag(&call(&host, "popup-menu", &[at, m]).unwrap_err()),
            "invalid-argument"
        );
        // node anchor of a view the plugin does not own
        let node = json!({ "tag": "node", "val": { "instance": { "$big": "99" }, "key": "k" } });
        assert_eq!(
            err_tag(&call(&host, "popup-menu", &[node, menu_json()]).unwrap_err()),
            "not-found"
        );
        assert!(host.drain_actions().is_empty());
    }

    #[test]
    fn popup_menu_queues_for_the_ui_when_nobody_answers_inline() {
        let host = PluginUiHost::new();
        host.register_view(P, 5);
        let worker = {
            let host = host.clone();
            thread::spawn(move || {
                let node = json!({ "tag": "node", "val": { "instance": 5, "key": "btn" } });
                host.interactive(P, || call_ok(&host, "popup-menu", &[node, menu_json()]))
            })
        };
        let UiAction::PopupMenu { request, menu, .. } =
            wait_for_action(&host, |a| matches!(a, UiAction::PopupMenu { .. }))
        else {
            unreachable!()
        };
        assert_eq!(
            menu.anchor,
            MenuAnchor::Node {
                instance: 5,
                key: "btn".to_owned()
            }
        );
        assert!(host.answer(request, UiAnswer::Menu(Some("open".to_owned()))));
        assert_eq!(worker.join().unwrap(), json!("open"));
    }

    #[test]
    fn open_window_checks_permission_then_is_unavailable() {
        let host = PluginUiHost::new();
        let spec =
            json!({ "id": "w", "title": plain("W"), "content": tree_json(), "resizable": true });
        let e =
            dispatch_ui_import(&host, P, "open-window", &[spec.clone()], &|_| false).unwrap_err();
        assert_eq!(e, ComponentImportError::permission_denied("ui.windows"));
        let e = dispatch_ui_import(&host, P, "open-window", &[spec], &|p| p == "ui.windows")
            .unwrap_err();
        assert_eq!(err_tag(&e), "unavailable");
        assert_eq!(call_ok(&host, "close-window", &[json!(1)]), Value::Null);
    }

    fn override_spec(label: &str, light: &[(&str, u32)], dark: &[(&str, u32)]) -> Value {
        let conv = |v: &[(&str, u32)]| -> Vec<Value> {
            v.iter()
                .map(|(t, c)| json!({ "token": t, "color": c }))
                .collect()
        };
        json!({ "label": plain(label), "light": conv(light), "dark": conv(dark) })
    }

    #[test]
    fn theme_override_needs_permission_and_last_one_wins() {
        let host = PluginUiHost::new();
        host.set_theme_snapshot(ThemeSnapshot {
            colors: vec![
                ("primary".to_owned(), 0x0000_ffff),
                ("background".to_owned(), 0xffff_ffff),
            ],
            ..ThemeSnapshot::default()
        });
        let theme = call_ok(&host, "get-theme", &[]);
        assert_eq!(theme["mode"], "light");
        assert_eq!(
            theme["colors"],
            json!([["primary", 0x0000_ffffu32], ["background", 0xffff_ffffu32]])
        );
        assert_eq!(theme["fontSans"], "Inter");
        assert_eq!(theme["baseFontSize"], json!(13.0));

        let spec = override_spec(
            "Make It Red",
            &[("primary", 0xff00_00ff)],
            &[("primary", 0x8800_00ff)],
        );
        let e = dispatch_ui_import(&host, P, "set-theme-override", &[spec.clone()], &|_| false)
            .unwrap_err();
        assert_eq!(e, ComponentImportError::permission_denied("ui.theme"));
        assert!(host.theme_overrides().is_empty());

        dispatch_ui_import(&host, P, "set-theme-override", &[spec], &|p| {
            p == "ui.theme"
        })
        .unwrap();
        let second = override_spec(
            "Blue",
            &[("primary", 0x0000_aaff), ("ring", 0x1111_11ff)],
            &[],
        );
        dispatch_ui_import(
            &host,
            "b@example.org",
            "set-theme-override",
            &[second],
            &|_| true,
        )
        .unwrap();
        assert_eq!(
            host.theme_overrides(),
            vec![
                ThemeOverrideInfo {
                    plugin_id: P.to_owned(),
                    label: "Make It Red".to_owned()
                },
                ThemeOverrideInfo {
                    plugin_id: "b@example.org".to_owned(),
                    label: "Blue".to_owned()
                },
            ]
        );
        // the plugin that set it last wins per token; tokens only one sets are added
        assert_eq!(
            host.override_colors("light"),
            vec![
                ("primary".to_owned(), 0x0000_aaff),
                ("ring".to_owned(), 0x1111_11ff)
            ]
        );
        assert_eq!(
            host.override_colors("dark"),
            vec![("primary".to_owned(), 0x8800_00ff)]
        );
        assert_eq!(
            host.effective_theme_colors(),
            vec![
                ("primary".to_owned(), 0x0000_aaff),
                ("background".to_owned(), 0xffff_ffff),
                ("ring".to_owned(), 0x1111_11ff)
            ]
        );
        assert_eq!(
            call_ok(&host, "get-theme", &[])["colors"][0],
            json!(["primary", 0x0000_aaffu32])
        );
        assert!(host
            .drain_actions()
            .iter()
            .all(|a| *a == UiAction::ThemeOverridesChanged));

        // re-setting moves it to the end
        let again = override_spec("Red again", &[("primary", 0xff00_00ff)], &[]);
        dispatch_ui_import(&host, P, "set-theme-override", &[again], &|_| true).unwrap();
        assert_eq!(
            host.override_colors("light")[0],
            ("primary".to_owned(), 0xff00_00ff)
        );

        // clearing and the Settings switch
        call_ok(&host, "clear-theme-override", &[]);
        assert_eq!(host.theme_overrides().len(), 1);
        assert!(host.remove_theme_override("b@example.org"));
        assert!(!host.remove_theme_override("b@example.org"));
        assert!(host.override_colors("light").is_empty());
    }

    #[test]
    fn theme_override_rejects_unknown_tokens_and_wide_colors() {
        let host = PluginUiHost::new();
        let bad_token = override_spec("x", &[("primry", 1)], &[]);
        let e = dispatch_ui_import(&host, P, "set-theme-override", &[bad_token], &|_| true)
            .unwrap_err();
        assert_eq!(err_tag(&e), "invalid-argument");
        let mut wide = override_spec("x", &[("primary", 1)], &[]);
        wide["light"][0]["color"] = json!(0x1_0000_0000u64);
        let e = dispatch_ui_import(&host, P, "set-theme-override", &[wide], &|_| true).unwrap_err();
        assert_eq!(err_tag(&e), "invalid-argument");
        assert!(host.theme_overrides().is_empty());
    }

    #[test]
    fn clearing_a_plugin_removes_its_theme_override() {
        let host = PluginUiHost::new();
        dispatch_ui_import(
            &host,
            P,
            "set-theme-override",
            &[override_spec("x", &[("primary", 1)], &[])],
            &|_| true,
        )
        .unwrap();
        host.drain_actions();
        host.clear_plugin(P);
        assert!(host.theme_overrides().is_empty());
        assert_eq!(host.drain_actions(), vec![UiAction::ThemeOverridesChanged]);
    }

    /// f32 results widen to f64 in JSON, so compare with a tolerance.
    fn approx(v: &Value, want: f64) {
        let got = v.as_f64().expect("number");
        assert!((got - want).abs() < 0.01, "got {got}, want {want}");
    }

    fn measure(text: &str, size: &str, weight: &str, family: &str, max: Option<f64>) -> Value {
        let mut r = json!({ "text": text, "size": size, "weight": weight, "family": family });
        if let Some(m) = max {
            r["maxWidth"] = json!(m);
        }
        r
    }

    #[test]
    fn measure_text_matches_the_old_estimate() {
        let host = PluginUiHost::new();
        // mono: 11 chars * 0.6em * 13px, one 18.2px line
        let out = call_ok(
            &host,
            "measure-text",
            &[json!([measure(
                "Hello world",
                "base",
                "normal",
                "mono",
                None
            )])],
        );
        approx(&out[0]["width"], 85.8);
        approx(&out[0]["height"], 18.2);
        assert_eq!(out[0]["lines"], json!(1));

        // bold sans is wider than normal sans
        let out = call_ok(
            &host,
            "measure-text",
            &[json!([
                measure("Hello", "lg", "normal", "sans", None),
                measure("Hello", "lg", "bold", "sans", None)
            ])],
        );
        assert!(out[1]["width"].as_f64().unwrap() > out[0]["width"].as_f64().unwrap());

        // wrapping on spaces: "aaaa " (5 chars * 0.6 * 10... use mono xs=11px: 5*6.6=33) never exceeds 40 alone
        let out = call_ok(
            &host,
            "measure-text",
            &[json!([measure(
                "aaaa bbbb cccc",
                "xs",
                "normal",
                "mono",
                Some(40.0)
            )])],
        );
        assert_eq!(out[0]["lines"], json!(3));
        approx(&out[0]["height"], 46.2); // 3 * 15.4
        approx(&out[0]["width"], 26.4); // "aaaa" = 4 * 6.6, trailing space not counted

        // explicit newlines count as lines even without a width
        let out = call_ok(
            &host,
            "measure-text",
            &[json!([measure("a\nb\n", "base", "normal", "mono", None)])],
        );
        assert_eq!(out[0]["lines"], json!(3));

        // empty text is one empty line
        let out = call_ok(
            &host,
            "measure-text",
            &[json!([measure("", "base", "normal", "sans", Some(100.0))])],
        );
        assert_eq!(out[0]["lines"], json!(1));
        approx(&out[0]["width"], 0.0);

        // a plugged-in measurer replaces the estimate
        host.set_text_measurer(Some(Arc::new(|r: &MeasureRequest| TextSize {
            width: r.text.len() as f32,
            height: 1.0,
            lines: 1,
        })));
        let out = call_ok(
            &host,
            "measure-text",
            &[json!([measure("abc", "base", "normal", "sans", None)])],
        );
        approx(&out[0]["width"], 3.0);

        let e = call(
            &host,
            "measure-text",
            &[json!([measure("a", "huge", "normal", "sans", None)])],
        )
        .unwrap_err();
        assert_eq!(err_tag(&e), "invalid-argument");
    }

    #[test]
    fn enum_names_accept_the_linker_spelling() {
        assert_eq!(FontSize::parse("xl2"), Some(FontSize::Xl2));
        assert_eq!(Tone::parse("warning"), Some(Tone::Warning));
        assert_eq!(MenuItemKind::parse("submenu"), Some(MenuItemKind::Submenu));
        assert_eq!(ScrollAlign::parse("nearest"), Some(ScrollAlign::Nearest));
        assert_eq!(
            ButtonRole::parse("destructive").map(ButtonRole::variant),
            Some("destructive")
        );
        assert_eq!(Tone::Neutral.toast_kind(), "info");
        assert_eq!(Tone::Warning.toast_kind(), "info");
    }

    #[test]
    fn calls_that_may_not_wait_are_dismissed_at_once_and_alerts_are_capped() {
        let host = PluginUiHost::new();
        let started = Instant::now();
        let spec = json!({ "title": plain("t"), "message": plain("m"), "destructive": false });
        assert_eq!(
            call_ok(&host, "confirm", &[spec]),
            json!({ "accepted": false, "checkbox": false })
        );
        let p = json!({ "title": plain("t"), "value": "", "password": false });
        assert_eq!(call_ok(&host, "prompt", &[p]), Value::Null);
        assert_eq!(
            call_ok(&host, "popup-menu", &[json!({ "tag": "pointer" }), menu_json()]),
            Value::Null
        );
        assert!(host.drain_actions().is_empty(), "nothing was queued");
        assert!(host.surface_since(0).is_none(), "nothing to draw");

        for _ in 0..ALERTS_PER_PLUGIN_MAX + 2 {
            call_ok(&host, "alert", &[plain("t"), plain("m"), json!("info")]);
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "nothing waited for a user"
        );
        assert_eq!(host.drain_actions().len(), ALERTS_PER_PLUGIN_MAX);
        let surface = host.surface_since(0).expect("alerts to draw");
        let Some(UiAction::Alert { request, .. }) = surface.request else {
            panic!("expected an alert, saw {:?}", surface.request);
        };
        assert!(host.answer(request, UiAnswer::Ack));
        let next = host.surface_since(surface.revision).expect("next alert");
        assert_ne!(next.request.and_then(|a| a.request_id()), Some(request));
    }

    #[test]
    fn a_cleared_plugin_cannot_start_a_new_wait() {
        let host = PluginUiHost::new();
        let spec = json!({ "title": plain("t"), "message": plain("m"), "destructive": false });
        host.interactive(P, || {
            host.clear_plugin(P);
            assert_eq!(
                call_ok(&host, "confirm", &[spec.clone()]),
                json!({ "accepted": false, "checkbox": false })
            );
        });
        assert!(host.surface_since(0).is_some_and(|s| s.request.is_none()));
    }

    #[test]
    fn the_surface_follows_dialog_updates_and_button_states() {
        let host = PluginUiHost::new();
        let id = id_of(&call_ok(&host, "open-dialog", &[dialog_spec(true)]));
        let first = host.surface_since(0).expect("dialog to draw");
        assert_eq!(first.dialogs.len(), 1);
        assert!(host.surface_since(first.revision).is_none());
        let buttons = first.dialogs[0].buttons.len();
        let hidden = first.dialogs[0].buttons[0].id.clone();
        assert!(host.apply_dialog_render_result(
            P,
            id,
            &json!({
                "content": { "tag": "unchanged" },
                "meta": { "buttons": [{ "id": hidden, "disabled": false, "hidden": true }] },
            }),
        ));
        let next = host.surface_since(first.revision).expect("changed");
        assert_eq!(next.dialogs[0].buttons.len(), buttons - 1);
        assert!(host.dialog_closed(id, None).is_some());
        assert!(host
            .surface_since(next.revision)
            .is_some_and(|s| s.dialogs.is_empty()));
    }

    #[test]
    fn a_queued_question_raises_the_wake_signal() {
        let host = PluginUiHost::new();
        let news = Arc::new(WakeSignal::default());
        host.tell_with(Some(Arc::clone(&news)));

        let seen = news.seen();
        call_ok(&host, "alert", &[plain("t"), plain("m"), json!("info")]);
        assert_ne!(news.seen(), seen, "alert wakes the window");
        let alert_id = host
            .surface_since(0)
            .and_then(|s| s.request)
            .and_then(|a| a.request_id())
            .expect("alert request");
        assert!(host.answer(alert_id, UiAnswer::Ack));

        let seen = news.seen();
        let host_bg = host.clone();
        let confirm = thread::spawn(move || {
            let spec = json!({ "title": plain("t"), "message": plain("m"), "destructive": false });
            host_bg.interactive(P, || call_ok(&host_bg, "confirm", &[spec]))
        });
        let start = Instant::now();
        let request = loop {
            if news.seen() != seen
                && let Some(id) = host
                    .surface_since(0)
                    .and_then(|s| s.request)
                    .and_then(|a| a.request_id())
            {
                break id;
            }
            assert!(start.elapsed() < Duration::from_secs(5), "confirm did not wake the window");
            thread::sleep(Duration::from_millis(2));
        };
        assert!(host.answer(
            request,
            UiAnswer::Confirm {
                accepted: true,
                checkbox: false,
            },
        ));
        assert_eq!(
            confirm.join().expect("confirm thread"),
            json!({ "accepted": true, "checkbox": false })
        );
    }
}
