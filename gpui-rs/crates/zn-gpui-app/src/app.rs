use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::rc::Rc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(not(target_arch = "wasm32"))]
use crate::window_open::{self, Attempt};
#[cfg(not(target_arch = "wasm32"))]
use gpui::Task;
use gpui::{
    Action, AnyElement, App, ClickEvent, Context, CursorStyle, Entity, FocusHandle, Focusable,
    FontWeight, Hsla, IntoElement, KeyBinding, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, PathPromptOptions, Render, SharedString, Window, actions, div,
    prelude::*, px, relative, rgba,
};
use zn_ui_chrome::{DragTabGhost, DragTabPayload, OverlayHostView, SidebarView, TopBarView};
#[cfg(not(target_arch = "wasm32"))]
use zn_ui_chrome::{
    EDGE_CITE_HANDLE_H, EDGE_CITE_HANDLE_W, EdgeCiteHandleView, EdgeCiteSidebarView,
    IntegrationDialogView, integration_dialog_window_spec, integration_dialog_window_title,
};
use zn_ui_itempane::{ItemPaneView, NoteTabView};
use zn_ui_list::ItemsPaneView;
use zn_ui_reader::ReaderView;
use zn_ui_settings::SettingsView;
use zn_ui_state::{
    ActiveDialog, ActiveTab, AppState, DragSectionPayload, GlobalKey,
    ItemSection, MenuAction, SectionDestination, ShortcutRegistry, SplitTabOrientation,
    SplitTabPane, StandaloneBibStatus, SyncActivity, SyncActivityState, SyncFileStorage, SyncPartner, TabSplitState, ToastKind,
};
#[cfg(not(target_arch = "wasm32"))]
use zn_ui_theme::telemetry::TraceSpan;
use zn_i18n::{Arg, MsgId};
use zn_ui_theme::{
    ButtonVariant, CloseWindow, DirExt, LogicalStyled, ThemeTokens, WorkStrip, button, hot_call,
    icon, mix_hsla, tf, tp, tr, window_frame, with_alpha,
};

#[cfg(target_arch = "wasm32")]
struct TraceSpan;

#[cfg(target_arch = "wasm32")]
impl TraceSpan {
    #[inline]
    fn start(_phase: &'static str, _detail: impl Into<String>) -> Self {
        Self
    }

    #[inline]
    fn with_slow_warn(self, _threshold: std::time::Duration) -> Self {
        self
    }
}
use zn_ui_webview::{
    ImageViewerView, WebTabKind, WebTabView, is_image_tab_content_type, is_web_tab_content_type,
};

#[cfg(not(target_arch = "wasm32"))]
#[path = "chat_sidebar.rs"]
pub mod chat_sidebar;

use crate::layout_editor::{
    DockDropTarget, DockLayoutState, DragPanePayload, PaneLayoutPreset, PaneSlot, PaneStack,
    PresetPaneEffect,
};

actions!(
    zinc_app,
    [
        Quit,
        OpenSettings,
        ToggleSidebar,
        ToggleItemPane,
        ToggleChatSidebar,
        ToggleMenubar,
        DismissOverlay,
        ToggleLayoutEdit,
        OpenShortcutHelp,
        SyncNow,
        OpenSyncStatus,
        FocusSidebar,
        NewNote,
        ImportLibrary,
        ImportClipboard,
    ]
);

/// Commands that run as GPUI actions: registry id and the action it triggers. The other
/// shortcuts in the registry are checked where the key press arrives (`on_key_down`).
const ACTION_COMMANDS: &[&str] = &[
    "app.quit",
    "app.settings",
    "app.layout_edit",
    "app.shortcut_help",
    "app.sync_now",
    "app.sync_status",
    "app.toggle_sidebar",
    "app.toggle_item_pane",
    "app.toggle_menubar",
    "app.focus_sidebar",
    "library.new_note",
    "library.import",
    "library.import_clipboard",
];

fn action_for_command(id: &str) -> Option<Box<dyn Action>> {
    Some(match id {
        "app.quit" => Box::new(Quit) as Box<dyn Action>,
        "app.settings" => Box::new(OpenSettings),
        "app.layout_edit" => Box::new(ToggleLayoutEdit),
        "app.shortcut_help" => Box::new(OpenShortcutHelp),
        "app.sync_now" => Box::new(SyncNow),
        "app.sync_status" => Box::new(OpenSyncStatus),
        "app.toggle_sidebar" => Box::new(ToggleSidebar),
        "app.toggle_item_pane" => Box::new(ToggleItemPane),
        "app.toggle_menubar" => Box::new(ToggleMenubar),
        "app.focus_sidebar" => Box::new(FocusSidebar),
        "library.new_note" => Box::new(NewNote),
        "library.import" => Box::new(ImportLibrary),
        "library.import_clipboard" => Box::new(ImportClipboard),
        _ => return None,
    })
}

/// The key context of everything except AI Chat.
fn outside_chat() -> String {
    #[cfg(not(target_arch = "wasm32"))]
    let chat_context = zn_chat_ui::sidebar::PANE_KEY_CONTEXT;
    // The web build has no chat.
    #[cfg(target_arch = "wasm32")]
    let chat_context = "ZnChat";
    format!("!{chat_context}")
}

/// Key bindings for the app's own actions, from the shortcuts now in force. Uses Cmd on macOS and
/// Ctrl elsewhere.
pub fn app_key_bindings(registry: &ShortcutRegistry, cx: &App) -> Vec<KeyBinding> {
    let mut out = system_key_bindings(registry, cx);
    // While the keys are AI Chat's, only the app-wide commands answer. The others act on what is
    // behind the chat.
    let not_in_chat = gpui::KeyBindingContextPredicate::parse(&outside_chat())
        .ok()
        .map(Rc::new);
    for id in ACTION_COMMANDS {
        let context = match *id {
            "app.quit" | "app.settings" => None,
            _ => not_in_chat.clone(),
        };
        for keys in registry.gpui_keystrokes(id) {
            let Some(action) = action_for_command(id) else {
                continue;
            };
            if let Ok(binding) = KeyBinding::load(&keys, action, context.clone(), false, None, cx) {
                out.push(binding);
            }
        }
    }
    out
}

/// The key context of the main window. Without one, a binding that excludes the chat would
/// match nowhere.
const ROOT_CONTEXT: &str = "Zinc";

/// Standard hide and minimize keys for this desktop OS, without those the person gave to one of
/// Zinc's commands. `wasm32` gets none.
#[cfg(not(target_arch = "wasm32"))]
fn system_key_bindings(registry: &ShortcutRegistry, cx: &App) -> Vec<KeyBinding> {
    use crate::desktop::{HideApp, MinimizeActiveWindow};
    #[cfg(target_os = "macos")]
    let keys: Vec<(&str, Box<dyn Action>)> = vec![
        ("cmd-h", Box::new(HideApp)),
        ("alt-cmd-h", Box::new(crate::desktop::HideOtherApps)),
        ("cmd-m", Box::new(MinimizeActiveWindow)),
    ];
    #[cfg(not(target_os = "macos"))]
    let keys: Vec<(&str, Box<dyn Action>)> = vec![
        ("ctrl-h", Box::new(HideApp)),
        ("ctrl-m", Box::new(MinimizeActiveWindow)),
    ];
    keys.into_iter()
        .filter(|(keys, _)| {
            gpui::Keystroke::parse(keys).is_ok_and(|k| registry.command_for(&k).is_none())
        })
        .filter_map(|(keys, action)| KeyBinding::load(keys, action, None, false, None, cx).ok())
        .collect()
}

#[cfg(target_arch = "wasm32")]
fn system_key_bindings(_registry: &ShortcutRegistry, _cx: &App) -> Vec<KeyBinding> {
    Vec::new()
}

/// Rebuild every key binding from scratch. GPUI cannot remove single bindings, so this clears the
/// key map and installs the text-box keys, the note editor keys and the app's own shortcuts
/// again. Call it at start-up and whenever a shortcut changes.
pub fn apply_app_shortcuts(cx: &mut App, registry: &ShortcutRegistry) {
    cx.clear_key_bindings();
    let bindings = app_key_bindings(registry, cx);
    cx.bind_keys(bindings);
    // Later bindings win: in a text box or a note its own keys come first (Ctrl+B is bold there).
    zn_ui_theme::bind_text_input_keys(cx);
    zn_ui_richtext::rebind_richtext_keys(cx);
    // The chat's controls: their keys would be gone after a change of shortcuts.
    #[cfg(not(target_arch = "wasm32"))]
    {
        use ely_core::primitives::{FocusNext, FocusPrev};
        ely_core::forms::bind_keys(cx);
        cx.bind_keys([
            KeyBinding::new("tab", FocusNext, Some("ElyFocus")),
            KeyBinding::new("shift-tab", FocusPrev, Some("ElyFocus")),
        ]);
    }
    // Except Esc (fixed), which closes an open dialog or menu before a text box gets it. In the
    // chat, Esc is the chat's.
    cx.bind_keys([KeyBinding::new(
        "escape",
        DismissOverlay,
        Some(&outside_chat()),
    )]);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DragTarget {
    Sidebar,
    Inspector,
    #[cfg(not(target_arch = "wasm32"))]
    ChatSidebar,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum DragSplit {
    LibraryColumn {
        target: DragTarget,
        sign: f32,
        start_x: f32,
        start_w: f32,
        /// The width chosen before the drag. The pane can be drawn narrower.
        chosen_w: f32,
    },
    TabSplit {
        orientation: SplitTabOrientation,
        start_pos: f32,
        start_ratio: f32,
        span: f32,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ReaderSyncKey {
    active_tab: ActiveTab,
    tab_split_pair: Option<(ActiveTab, ActiveTab)>,
    reader_tabs_len: usize,
    reader_tabs_hash: u64,
    connector_port: u16,
    overlay_open: bool,
}

/// In a column with several panes, the last of these kinds decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum ColumnWidthKind {
    Sidebar,
    Inspector,
    Flex,
}

/// Floating Quiet Paper ghost pill rendered under the pointer while dragging a pane.
struct DragPaneGhost(String);

impl Render for DragPaneGhost {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<ThemeTokens>();
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(theme.primary)
            .bg(theme.popover)
            .px(px(10.))
            .py(px(6.))
            .shadow(theme.raised_shadow())
            .font_family(theme.font_sans.clone())
            .child(icon("grip-vertical", 14., theme.primary))
            .child(
                div()
                    .text_size(px(12.5 * theme.scale))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.popover_foreground)
                    .whitespace_nowrap()
                    .child(self.0.clone()),
            )
    }
}

/// Make `el` the drag handle for pane `slot`. Item pane sections are dragged with their own
/// payload (the item pane accepts it too, so a section can be dragged back); other panes use
/// `DragPanePayload`.
fn pane_drag_source(
    el: gpui::Stateful<gpui::Div>,
    slot: PaneSlot,
    app: gpui::WeakEntity<ZincApp>,
) -> gpui::Stateful<gpui::Div> {
    match slot {
        PaneSlot::Section(section) => el.on_drag(
            DragSectionPayload {
                section,
                label: section.label_tr(),
            },
            move |payload: &DragSectionPayload, _pos, _w, cx| {
                let dragged = payload.section;
                let _ = app.update(cx, |this, cx| {
                    this.dragging_pane = Some(PaneSlot::Section(dragged));
                    cx.notify();
                });
                cx.new(|_| DragPaneGhost(payload.label.to_string()))
            },
        ),
        _ => el.on_drag(
            DragPanePayload {
                slot,
                label: slot.label_tr().to_string(),
            },
            move |payload: &DragPanePayload, _pos, _w, cx| {
                let dragged = payload.slot;
                let _ = app.update(cx, |this, cx| {
                    this.dragging_pane = Some(dragged);
                    cx.notify();
                });
                cx.new(|_| DragPaneGhost(payload.label.clone()))
            },
        ),
    }
}

fn is_epub_attachment(content_type: &str, file_path: Option<&str>) -> bool {
    let mime = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if matches!(mime.as_str(), "application/epub+zip" | "application/epub") {
        return true;
    }
    file_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|p| Path::new(p).extension().and_then(|e| e.to_str()))
        .is_some_and(|ext| ext.eq_ignore_ascii_case("epub"))
}

fn tab_icon_and_title(tab: &ActiveTab, st: &AppState) -> (&'static str, SharedString) {
    match tab {
        ActiveTab::Library => ("library", zn_ui_theme::tr(zn_i18n::MsgId::TabLibrary)),
        ActiveTab::Reader(id) => {
            let info = st.reader_tabs.iter().find(|t| t.id == *id);
            let tab_icon = info
                .map(|t| {
                    if is_epub_attachment(&t.content_type, t.file_path.as_deref()) {
                        "book-open"
                    } else if is_web_tab_content_type(&t.content_type, t.file_path.as_deref()) {
                        "globe"
                    } else if is_image_tab_content_type(&t.content_type, t.file_path.as_deref()) {
                        "image"
                    } else {
                        "file-text"
                    }
                })
                .unwrap_or("file-text");
            let title = info
                .map(|t| t.title.trim())
                .filter(|s| !s.is_empty())
                .map(|s| SharedString::from(s.to_owned()))
                .unwrap_or_else(|| zn_ui_theme::tr(zn_i18n::MsgId::SettingsSecReader));
            (tab_icon, title)
        }
        ActiveTab::Note(id) => {
            let title = st
                .note_tabs
                .iter()
                .find(|n| n.id == *id)
                .map(|n| n.title.trim())
                .filter(|s| !s.is_empty())
                .map(|s| SharedString::from(s.to_owned()))
                .unwrap_or_else(|| zn_ui_theme::tr(zn_i18n::MsgId::ChromeSwitcherUntitledNote));
            ("file-pen", title)
        }
        ActiveTab::NewTab(_) => ("sparkles", zn_ui_theme::tr(zn_i18n::MsgId::TabNewTab)),
        ActiveTab::Settings => ("settings", zn_ui_theme::tr(zn_i18n::MsgId::SettingsTitle)),
        ActiveTab::Chat(id) => match st.chats.get(*id) {
            Some(chat) => (chat.icon(), chat.label()),
            None => ("message-square-sparkle", zn_ui_theme::tr(zn_i18n::MsgId::ChatTitle)),
        },
    }
}

/// A window's should-close checks: `true` lets the window close.
pub type CloseRequest = Rc<dyn Fn(&mut Window, &mut App) -> bool>;

/// Why the window shows no library, in the words the person reads.
pub struct StartupError {
    pub title: &'static str,
    /// The library file concerned.
    pub path: String,
    pub reason: String,
    /// Offer the newest backup of the library.
    pub offer_backup: bool,
}

/// Escape: close whatever is open on top (notifications, a menu, the tab switcher, a question, a
/// dialog). Returns `false` when nothing is open.
fn dismiss_overlay(
    state: &Entity<AppState>,
    overlay_host: &Entity<OverlayHostView>,
    cx: &mut App,
) -> bool {
    let mut closed = false;
    let mut dialog_open = false;
    state.update(cx, |s, cx| {
        if s.notification_tray_open {
            s.close_notification_tray(cx);
            closed = true;
        } else if s.open_menu.take().is_some() {
            closed = true;
            cx.notify();
        } else if std::mem::take(&mut s.customise_open) {
            closed = true;
            cx.notify();
        } else if s.tabs_switcher_open {
            s.close_tabs_switcher(cx);
            closed = true;
        } else if s.pending_group_attachment_confirm.is_some() {
            s.cancel_pending_external_attachment(cx);
            closed = true;
        } else {
            dialog_open = s.open_dialog.is_some();
        }
    });
    if dialog_open {
        // The dialog's own cancel rules: the first-run page stays until a library is chosen, and
        // whoever asked a question is told it was cancelled.
        overlay_host.update(cx, |host, cx| host.close_dialog(cx));
    }
    closed || dialog_open
}

/// Run `task` from a foreground task of its own, outside the borrow of the app that is held now.
/// For calls that run a message loop of their own, such as the Windows drag-and-drop: GPUI's tasks
/// run inside that loop and each of them borrows the app.
#[cfg(not(target_arch = "wasm32"))]
fn start_after_app_borrow(cx: &mut App, task: impl FnOnce() + 'static) {
    cx.spawn(async move |_| task()).detach();
}

/// Tooltip of the status bar's local connection indicator.
struct StatusTooltip(SharedString);

impl Render for StatusTooltip {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<ThemeTokens>();
        div()
            .max_w(px(320.))
            .px(px(8.))
            .py(px(4.))
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .shadow(theme.sm_shadow())
            .font_family(theme.font_sans.clone())
            .text_size(px(11.5 * theme.scale))
            .text_color(theme.popover_foreground)
            .child(self.0.clone())
    }
}

/// Maximum number of inactive, still-open PDF tabs kept warm in memory (parsed PDF +
/// `DocumentIntelligence` + `ReadingViewCache` + currently visible page bitmaps) for instant
/// tab switches.
const MAX_INACTIVE_PDF_LRU: usize = 8;

/// The strip between the library and AI Chat that resizes the chat.
#[cfg(not(target_arch = "wasm32"))]
const CHAT_HANDLE_W: f32 = 6.;

pub struct ZincApp {
    pub(crate) state: Entity<AppState>,
    top_bar: Entity<TopBarView>,
    sidebar: Entity<SidebarView>,
    items_pane: Entity<ItemsPaneView>,
    item_pane: Entity<ItemPaneView>,
    /// Panels for item pane sections moved out into the window layout.
    section_panes: HashMap<ItemSection, Entity<ItemPaneView>>,
    settings_view: Entity<SettingsView>,
    overlay_host: Entity<OverlayHostView>,
    reader_views: HashMap<String, Entity<ReaderView>>,
    /// LRU of inactive open PDF tabs (MRU at back) whose distant off-screen page bitmaps are
    /// trimmed while the currently visible page spread, parsed PDF, `DocumentIntelligence`, and
    /// `ReadingViewCache` stay warm across tab switches.
    inactive_reader_lru: Vec<(String, Entity<ReaderView>)>,
    /// Inactive LRU views that need their trimmed distant page bitmaps dropped from the GPU atlas on next render.
    evicted_reader_views: Vec<Entity<ReaderView>>,
    retired_reader_views: Vec<Entity<ReaderView>>,
    web_views: HashMap<String, Entity<WebTabView>>,
    image_views: HashMap<String, Entity<ImageViewerView>>,
    new_tab_views: HashMap<String, Entity<ItemsPaneView>>,
    note_tab_views: HashMap<String, Entity<NoteTabView>>,
    focus_handle: FocusHandle,
    inspector_focus_handle: FocusHandle,
    last_focused_slot: Option<PaneSlot>,
    focus_lost: Option<gpui::Subscription>,
    last_focused_reader_tab: Option<String>,
    drag_split: Option<DragSplit>,
    dragging_pane: Option<PaneSlot>,
    dock_layout: DockLayoutState,
    last_observed_left_open: bool,
    last_observed_right_open: bool,
    last_viewport_narrow: bool,
    narrow_open_pane: Option<PaneSlot>,
    /// The widest the sidebar and the item pane can be in the window as it was last drawn.
    widest_sidebar: f32,
    widest_item_pane: f32,
    /// `AppState::shortcuts_revision` the key bindings were last built for.
    applied_shortcuts_revision: u64,
    /// `zn_i18n::active_generation()` the native menus were last built for.
    #[cfg_attr(
        not(target_os = "macos"),
        allow(dead_code, reason = "only macOS rebuilds native OS menus on locale change")
    )]
    applied_locale_generation: u64,
    /// Cached key skipping `sync_reader_views` when unrelated state (e.g. sidebar toggles) changes.
    last_reader_sync_key: Option<ReaderSyncKey>,
    /// Last `(dark, canvas, foreground, border)` tuple pushed to `sync_native_window_theme`,
    /// so unrelated `AppState` notifications skip `EnumThreadWindows` and DWM LPC calls.
    last_synced_theme_key: Option<(bool, gpui::Hsla, gpui::Hsla, gpui::Hsla)>,
    /// Active OS system tray controller (`BackgroundServiceMode::SystemTray` or `--tray`).
    #[cfg(not(target_arch = "wasm32"))]
    tray: Option<crate::tray::SystemTrayHandle>,
    /// Last `(zotero_port_active, word_port_active)` state pushed to the tray tooltip.
    #[cfg(not(target_arch = "wasm32"))]
    last_tray_ports: Option<(bool, bool)>,
    /// Avoid retrying tray startup on every poll tick when the desktop has no tray backend.
    #[cfg(not(target_arch = "wasm32"))]
    tray_start_failed: bool,
    /// Keep the tray icon active when launched explicitly with `--tray`, unless the user later
    /// switches the background service mode away from `SystemTray` in Settings.
    #[cfg(not(target_arch = "wasm32"))]
    force_tray: bool,
    /// Last observed `BackgroundServiceMode` so we can detect user changes in Settings.
    #[cfg(not(target_arch = "wasm32"))]
    last_background_mode: Option<zn_engine_ctl::zotero_compat::BackgroundServiceMode>,
    /// Shared flag set when the user explicitly chooses Quit (keyboard shortcut, menu, or tray).
    #[cfg(not(target_arch = "wasm32"))]
    explicit_quit: Option<Arc<AtomicBool>>,
    /// The checks the desktop's close button runs (`Window::on_window_should_close`), run by the
    /// close button Zinc draws when the desktop draws no title bar. `None` closes straight away.
    close_request: Option<CloseRequest>,
    /// Shown in place of the library until another one is chosen.
    startup_error: Option<StartupError>,
    /// The backup that the notice above offers.
    #[cfg(not(target_arch = "wasm32"))]
    offered_backup: Option<zn_ui_state::LibraryCopyRow>,
    /// Fills under the top bar while the library is brought up to date in the background.
    work_strip: WorkStrip,
    work_strip_redraw: Option<gpui::Task<()>>,
    /// Standalone floating OS window hosting the active word-processor dialog (`Add Citation`,
    /// `Document Preferences`, `Edit Bibliography`) so the main library window stays hidden/behind.
    #[cfg(not(target_arch = "wasm32"))]
    integration_dialog_window: Option<gpui::WindowHandle<IntegrationDialogView>>,
    /// Set while that window is opening; dropping it cancels the open.
    #[cfg(not(target_arch = "wasm32"))]
    integration_dialog_opening: Option<Task<()>>,
    /// Pending dialog ID last presented in `integration_dialog_window`.
    #[cfg(not(target_arch = "wasm32"))]
    integration_dialog_id: Option<String>,
    /// Dialog kind last presented in `integration_dialog_window` (`"citation"`, `"prefs"`, etc.).
    #[cfg(not(target_arch = "wasm32"))]
    integration_dialog_last_kind: Option<String>,
    /// Deferred close deadline so chained `prefs` → `citation` dialogs reuse the same window
    /// without flickering closed and reopening.
    #[cfg(not(target_arch = "wasm32"))]
    integration_dialog_close_after: Option<std::time::Instant>,
    /// Whether the currently open standalone integration dialog window was opened pinned always-on-top.
    #[cfg(not(target_arch = "wasm32"))]
    integration_dialog_pinned: bool,
    /// Always-on right-edge handle window (`EdgeCiteHandleView`) for quick citation access.
    #[cfg(not(target_arch = "wasm32"))]
    edge_cite_handle_window: Option<gpui::WindowHandle<EdgeCiteHandleView>>,
    #[cfg(not(target_arch = "wasm32"))]
    edge_cite_handle_opening: Option<Task<()>>,
    /// Docked right-edge citation sidebar window (`EdgeCiteSidebarView`).
    #[cfg(not(target_arch = "wasm32"))]
    edge_cite_sidebar_window: Option<gpui::WindowHandle<EdgeCiteSidebarView>>,
    #[cfg(not(target_arch = "wasm32"))]
    edge_cite_sidebar_opening: Option<Task<()>>,
    /// Last synced width (logical px) for the docked right-edge citation sidebar window.
    #[cfg(not(target_arch = "wasm32"))]
    edge_cite_sidebar_last_width: Option<f32>,
    /// Active cross-platform global hotkey controller for Universal Quick Cite Anywhere.
    #[cfg(not(target_arch = "wasm32"))]
    global_hotkey: Option<crate::global_hotkey::GlobalHotkeyHandle>,
    /// Optional desktop resizable AI Chat sidebar host slot (shared across Library and Reader).
    #[cfg(not(target_arch = "wasm32"))]
    chat_sidebar: chat_sidebar::ChatSidebarHost,
    /// The conversations. They start nothing while AI Chat is off.
    #[cfg(not(target_arch = "wasm32"))]
    chats: Vec<chat_sidebar::Chat>,
    /// The chat that plugins ask.
    #[cfg(not(target_arch = "wasm32"))]
    research_chat: Option<u64>,
    #[cfg(not(target_arch = "wasm32"))]
    last_focused_chat: Option<u64>,
    /// Reads AI Chat's answers aloud. Made when first asked.
    #[cfg(not(target_arch = "wasm32"))]
    answer_reader: Option<Entity<crate::answer_reader::AnswerReader>>,
    #[cfg(not(target_arch = "wasm32"))]
    queued_chat_quotes: Vec<zn_ui_state::ChatQuote>,
    #[cfg(not(target_arch = "wasm32"))]
    chat_semantic_snap: std::sync::Arc<std::sync::Mutex<Option<(String, String)>>>,
    #[cfg(not(target_arch = "wasm32"))]
    chat_pump_task: Option<Task<()>>,
    #[cfg(not(target_arch = "wasm32"))]
    chat_db_tx: Option<
        std::sync::mpsc::Sender<Box<dyn FnOnce(&dyn zn_base::traits::SqlBackend) + Send + 'static>>,
    >,
    #[cfg(not(target_arch = "wasm32"))]
    chat_db_rx: Option<
        std::sync::Arc<
            std::sync::Mutex<
                std::sync::mpsc::Receiver<
                    Box<dyn FnOnce(&dyn zn_base::traits::SqlBackend) + Send + 'static>,
                >,
            >,
        >,
    >,
    #[cfg(not(target_arch = "wasm32"))]
    chat_db_task: Option<Task<()>>,
    #[cfg(not(target_arch = "wasm32"))]
    ely_initialized: bool,
    /// The open paper's "authors year", by item key.
    #[cfg(not(target_arch = "wasm32"))]
    chat_byline: Option<(String, Option<String>)>,
    /// The library of the open paper, by its key.
    chat_paper_library: Option<(String, i64)>,
}

/// Open a standalone compact OS window hosting `IntegrationDialogView` (Add Citation, Document
/// Preferences, Edit Bibliography) without linking it as transient to the main library window,
/// so the main Zinc desktop app never pops up behind the picker.
#[cfg(not(target_arch = "wasm32"))]
fn integration_dialog_payload_flags(payload: &serde_json::Value) -> (bool, bool) {
    let editing_existing = payload
        .get("items")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|items| !items.is_empty());
    let is_note = payload
        .get("isNote")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    (editing_existing, is_note)
}

#[cfg(not(target_arch = "wasm32"))]
const EDGE_CITE_HANDLE_TITLE: &str = "Zinc: Quick Cite Handle";
#[cfg(not(target_arch = "wasm32"))]
const EDGE_CITE_SIDEBAR_TITLE: &str = "Zinc: Quick Cite Sidebar";
#[cfg(not(target_arch = "wasm32"))]
const EDGE_CITE_SIDEBAR_MARGIN_Y: f32 = 48.0;
#[cfg(not(target_arch = "wasm32"))]
pub const EDGE_CITE_SIDEBAR_MIN_W: f32 = 320.0;
#[cfg(not(target_arch = "wasm32"))]
pub const EDGE_CITE_SIDEBAR_MAX_W: f32 = 720.0;
#[cfg(not(target_arch = "wasm32"))]
pub const EDGE_CITE_SIDEBAR_DEFAULT_W: f32 = 380.0;

#[cfg(not(target_arch = "wasm32"))]
pub fn clamp_edge_cite_sidebar_width(width: f32) -> f32 {
    if width.is_finite() {
        width.clamp(EDGE_CITE_SIDEBAR_MIN_W, EDGE_CITE_SIDEBAR_MAX_W)
    } else {
        EDGE_CITE_SIDEBAR_DEFAULT_W
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn primary_display_work_area(cx: &App) -> (gpui::Bounds<gpui::Pixels>, Option<gpui::DisplayId>) {
    let display = cx
        .primary_display()
        .or_else(|| cx.displays().into_iter().next());
    if let Some(d) = display {
        let vis = d.visible_bounds();
        let area = if f32::from(vis.size.width) > 0.0 && f32::from(vis.size.height) > 0.0 {
            vis
        } else {
            d.bounds()
        };
        return (area, Some(d.id()));
    }
    (
        gpui::Bounds::new(gpui::point(px(0.), px(0.)), gpui::size(px(1440.), px(900.))),
        None,
    )
}

#[cfg(not(target_arch = "wasm32"))]
fn edge_cite_handle_bounds(work: gpui::Bounds<gpui::Pixels>) -> gpui::Bounds<gpui::Pixels> {
    let work_x = f32::from(work.origin.x);
    let work_y = f32::from(work.origin.y);
    let work_w = f32::from(work.size.width);
    let work_h = f32::from(work.size.height);
    let x = work_x + (work_w - EDGE_CITE_HANDLE_W).max(0.0);
    let y = work_y + ((work_h - EDGE_CITE_HANDLE_H) * 0.5).max(0.0);
    gpui::Bounds::new(
        gpui::point(px(x), px(y)),
        gpui::size(px(EDGE_CITE_HANDLE_W), px(EDGE_CITE_HANDLE_H)),
    )
}

#[cfg(not(target_arch = "wasm32"))]
fn edge_cite_sidebar_bounds(
    work: gpui::Bounds<gpui::Pixels>,
    width: f32,
) -> gpui::Bounds<gpui::Pixels> {
    let work_x = f32::from(work.origin.x);
    let work_y = f32::from(work.origin.y);
    let work_w = f32::from(work.size.width);
    let work_h = f32::from(work.size.height);
    let clamped_w = clamp_edge_cite_sidebar_width(width);
    let height = (work_h - EDGE_CITE_SIDEBAR_MARGIN_Y * 2.0)
        .max(420.0)
        .min(work_h.max(420.0));
    let x = work_x + (work_w - clamped_w).max(0.0);
    let y = work_y + ((work_h - height) * 0.5).max(0.0);
    gpui::Bounds::new(
        gpui::point(px(x), px(y)),
        gpui::size(px(clamped_w), px(height)),
    )
}

/// Sync native windows in both the desktop and standalone processes. A layer surface
/// stays at its maximum width and lays out the visible panel from the preference.
#[cfg(not(target_arch = "wasm32"))]
pub fn sync_edge_cite_sidebar_window_width(
    handle: &gpui::WindowHandle<EdgeCiteSidebarView>,
    desired_width: f32,
    last_synced_width: &mut Option<f32>,
    cx: &mut App,
) {
    let clamped = clamp_edge_cite_sidebar_width(desired_width);
    if last_synced_width.is_some_and(|prev| (prev - clamped).abs() < 1.0) {
        return;
    }
    *last_synced_width = Some(clamped);
    let _ = handle.update(cx, |view, window, _cx| {
        if view.is_layer_surface() {
            return;
        }
        let cur = window.viewport_size();
        let cur_w: f32 = cur.width.into();
        let cur_h: f32 = cur.height.into();
        if cur_h >= 100.0 && (cur_w - clamped).abs() >= 1.0 {
            window.resize(gpui::size(px(clamped), cur.height));
        }
    });
}

/// Smallest size a main library window can be resized to.
#[cfg(not(target_arch = "wasm32"))]
pub const WINDOW_MIN_SIZE: (f32, f32) = (800.0, 540.0);

#[cfg(not(target_arch = "wasm32"))]
pub fn build_titlebar_options_for(
    target_os: &str,
    custom_titlebar: bool,
    show_menubar: bool,
) -> gpui::TitlebarOptions {
    let transparent = custom_titlebar && matches!(target_os, "windows" | "macos");
    let traffic_light_position = (custom_titlebar && target_os == "macos").then(|| {
        // Compute `(40 - 12)/2 = 14` or `(28 - 12)/2 = 8` directly from `MACOS_TRAFFIC_LIGHT_X_PX`
        // and `macos_traffic_light_y(show_menubar)`.
        gpui::point(
            px(zn_ui_theme::MACOS_TRAFFIC_LIGHT_X_PX),
            px(zn_ui_theme::macos_traffic_light_y(show_menubar)),
        )
    });
    gpui::TitlebarOptions {
        title: Some("Zinc".into()),
        appears_transparent: transparent,
        traffic_light_position,
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn build_titlebar_options(custom_titlebar: bool, show_menubar: bool) -> gpui::TitlebarOptions {
    build_titlebar_options_for(std::env::consts::OS, custom_titlebar, show_menubar)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn build_app_owns_titlebar_drag_for(target_os: &str, custom_titlebar: bool) -> bool {
    // On macOS with a custom full-size title bar, claim `_opaqueRectForWindowMoveWhenInTitlebar`
    // (just like Zed) so AppKit does not hijack tab drags or delay clicks in the top 38 px;
    // empty drag zones invoke `[NSWindow performWindowDragWithEvent:]` via `start_window_move`.
    custom_titlebar && target_os == "macos"
}

#[cfg(not(target_arch = "wasm32"))]
pub fn build_app_owns_titlebar_drag(custom_titlebar: bool) -> bool {
    build_app_owns_titlebar_drag_for(std::env::consts::OS, custom_titlebar)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn build_window_decorations_for(
    target_os: &str,
    custom_titlebar: bool,
) -> gpui::WindowDecorations {
    if custom_titlebar && target_os == "linux" {
        gpui::WindowDecorations::Client
    } else {
        // On Windows & macOS, `TitlebarOptions::appears_transparent` hides the OS title bar
        // while keeping native DWM / AppKit borders, shadows, rounded corners, and Snap/Tiling.
        gpui::WindowDecorations::Server
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn build_window_decorations(custom_titlebar: bool) -> gpui::WindowDecorations {
    build_window_decorations_for(std::env::consts::OS, custom_titlebar)
}

/// Main windows asked for that have not opened yet. Every change can be observed.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
pub struct OpeningMainWindows(usize);

#[cfg(not(target_arch = "wasm32"))]
impl gpui::Global for OpeningMainWindows {}

/// [`window_open::open_window`] for a main window, which counts as open from now on. Keep or
/// detach the task: a dropped one leaves the window counted.
#[cfg(not(target_arch = "wasm32"))]
#[must_use = "dropping the task cancels the window; keep it or detach it"]
pub fn open_counted_main_window(
    attempts: Vec<Attempt<ZincApp>>,
    cx: &mut App,
    then: impl FnOnce(anyhow::Result<gpui::WindowHandle<ZincApp>>, &mut App) + 'static,
) -> Task<()> {
    cx.default_global::<OpeningMainWindows>().0 += 1;
    window_open::open_window(attempts, cx, move |opened, cx| {
        cx.global_mut::<OpeningMainWindows>().0 -= 1;
        then(opened, cx);
    })
}

/// Number of main library (`ZincApp`) windows that are open or still opening.
#[cfg(not(target_arch = "wasm32"))]
pub fn open_main_window_count(cx: &App) -> usize {
    let opening = cx.try_global::<OpeningMainWindows>().map_or(0, |o| o.0);
    let open = cx.windows().into_iter();
    opening + open.filter(|w| w.downcast::<ZincApp>().is_some()).count()
}

/// Options for opening an additional independent main library window.
#[cfg(not(target_arch = "wasm32"))]
pub struct SecondaryWindowSetup {
    pub db_path: Option<String>,
    pub is_demo: bool,
    pub theme_tokens: ThemeTokens,
    /// Saved bounds, display, and maximized/fullscreen state to restore; `None` cascades from an
    /// open window.
    pub saved_frame: Option<zn_ui_state::window_frame::SavedWindowFrame>,
    /// Saved tabs, split view, and library tab state to restore before the view renders.
    pub saved_window: Option<zn_ui_state::backend::SavedWindow>,
    /// When `true`, restore tabs in the strip but keep the Library tab in front (after a crash).
    pub after_crash: bool,
    pub focus: bool,
    pub minimize: bool,
}

/// Open an additional independent main library window with its own `AppState`, tabs,
/// column/search/item-pane settings, and `ZincApp` view.
#[cfg(not(target_arch = "wasm32"))]
pub fn open_secondary_main_window(
    db_path: Option<String>,
    is_demo: bool,
    theme_tokens: ThemeTokens,
    cx: &mut App,
    then: impl FnOnce(anyhow::Result<gpui::WindowHandle<ZincApp>>, &mut App) + 'static,
) -> anyhow::Result<Task<()>> {
    open_secondary_main_window_with(
        SecondaryWindowSetup {
            db_path,
            is_demo,
            theme_tokens,
            saved_frame: None,
            saved_window: None,
            after_crash: false,
            focus: true,
            minimize: false,
        },
        cx,
        then,
    )
}

/// Open an additional independent main library window, optionally restoring a saved frame and
/// saved tabs/library state.
#[cfg(not(target_arch = "wasm32"))]
pub fn open_secondary_main_window_with(
    options: SecondaryWindowSetup,
    cx: &mut App,
    then: impl FnOnce(anyhow::Result<gpui::WindowHandle<ZincApp>>, &mut App) + 'static,
) -> anyhow::Result<Task<()>> {
    let SecondaryWindowSetup {
        db_path,
        is_demo,
        theme_tokens,
        saved_frame,
        saved_window,
        after_crash,
        focus,
        minimize,
    } = options;
    let use_sync_open = is_demo
        || db_path
            .as_deref()
            .is_none_or(|p| p.trim().is_empty() || p.trim() == ":memory:");
    let initial_state = if use_sync_open {
        AppState::open(db_path, is_demo)?
    } else {
        AppState::open_for_secondary_window(db_path, saved_window.is_none())?
    };
    let (custom_titlebar, show_menubar) =
        (initial_state.custom_titlebar, initial_state.show_menubar);
    cx.set_global(theme_tokens);
    let new_state = cx.new(|_| initial_state);
    let shared_service_status = crate::window_session::current_service_status(cx);
    new_state.update(cx, |s, cx| {
        s.is_secondary_window = true;
        if let Some(status) = shared_service_status {
            s.service_status = status;
        }
        s.active_custom_titlebar = custom_titlebar;
        if let Some(frame) = saved_frame.as_ref() {
            s.window_frame = Some(frame.clone());
        }
        if let Some(saved) = saved_window {
            s.restore_saved_window(saved, after_crash, cx);
        }
    });

    let (bounds, display_id) = if let Some(frame) = saved_frame.as_ref() {
        let (bounds, display_id, _) = crate::window_frame::initial_window_bounds(
            Some(frame),
            zn_ui_state::window_frame::LaunchRequest {
                width: None,
                height: None,
                min_size: WINDOW_MIN_SIZE,
                can_position: crate::window_frame::can_position_windows(cx),
            },
            cx,
        );
        (bounds, display_id)
    } else {
        let anchor_window = cx
            .active_window()
            .filter(|w| w.downcast::<ZincApp>().is_some())
            .or_else(|| {
                cx.windows()
                    .into_iter()
                    .find(|w| w.downcast::<ZincApp>().is_some())
            });
        let (base_bounds, display_id, display_visible) = anchor_window
            .and_then(|w| {
                w.update(cx, |_, window, cx| {
                    let disp = window.display(cx);
                    let id = disp.as_ref().map(|d| d.id());
                    let visible = disp.as_ref().map(|d| d.visible_bounds());
                    (window.bounds(), id, visible)
                })
                .ok()
            })
            .unwrap_or_else(|| {
                (
                    gpui::Bounds::centered(None, gpui::size(px(1280.), px(820.)), cx),
                    None,
                    None,
                )
            });
        let mut width_f = f32::from(base_bounds.size.width).max(WINDOW_MIN_SIZE.0);
        let mut height_f = f32::from(base_bounds.size.height).max(WINDOW_MIN_SIZE.1);
        if let Some(vis) = display_visible {
            width_f = width_f.min(f32::from(vis.size.width).max(WINDOW_MIN_SIZE.0));
            height_f = height_f.min(f32::from(vis.size.height).max(WINDOW_MIN_SIZE.1));
        }
        let offset = 32.0;
        let mut ox = f32::from(base_bounds.origin.x) + offset;
        let mut oy = f32::from(base_bounds.origin.y) + offset;
        if let Some(vis) = display_visible {
            let min_x = f32::from(vis.origin.x);
            let min_y = f32::from(vis.origin.y);
            let max_x = (min_x + f32::from(vis.size.width) - width_f).max(min_x);
            let max_y = (min_y + f32::from(vis.size.height) - height_f).max(min_y);
            if ox > max_x || oy > max_y {
                ox = min_x + offset;
                oy = min_y + offset;
            }
            ox = ox.clamp(min_x, max_x);
            oy = oy.clamp(min_y, max_y);
        }
        let bounds = gpui::WindowBounds::Windowed(gpui::Bounds::new(
            gpui::point(px(ox), px(oy)),
            gpui::size(px(width_f), px(height_f)),
        ));
        (bounds, display_id)
    };

    let explicit_quit = crate::window_session::explicit_quit_flag(cx);
    let state_view = new_state.clone();
    let attempt = Attempt::new(
        gpui::WindowOptions {
            window_bounds: Some(bounds),
            display_id,
            titlebar: Some(build_titlebar_options(custom_titlebar, show_menubar)),
            app_owns_titlebar_drag: build_app_owns_titlebar_drag(custom_titlebar),
            app_id: Some("org.zinc.app".to_owned()),
            icon: crate::zinc_window_icon(),
            window_min_size: Some(gpui::size(px(WINDOW_MIN_SIZE.0), px(WINDOW_MIN_SIZE.1))),
            window_decorations: Some(build_window_decorations(custom_titlebar)),
            tabbing_identifier: Some("org.zinc.app.main".to_owned()),
            focus: focus && !minimize,
            show: !minimize || cfg!(target_os = "macos"),
            ..Default::default()
        },
        move |_window, cx| {
            cx.new(|cx| {
                let mut app = ZincApp::new(state_view, cx);
                if let Some(flag) = explicit_quit {
                    app.set_explicit_quit_flag(flag);
                }
                app
            })
        },
    );
    Ok(open_counted_main_window(
        vec![attempt],
        cx,
        move |opened, cx| {
            if let Ok(handle) = &opened {
                wire_secondary_main_window(handle, new_state, focus, minimize, cx);
            }
            then(opened, cx);
        },
    ))
}

/// Appearance, closing, background hydration polling, and focus of a window
/// [`open_secondary_main_window`] has opened.
#[cfg(not(target_arch = "wasm32"))]
fn wire_secondary_main_window(
    handle: &gpui::WindowHandle<ZincApp>,
    new_state: Entity<AppState>,
    focus: bool,
    minimize: bool,
    cx: &mut App,
) {
    let win_id = crate::window_session::register_window(handle, new_state.clone(), true, cx);
    start_secondary_hydration_poller(&new_state, cx);
    let state_obs_init = new_state.clone();
    let state_close = new_state.clone();
    let state_tray = new_state;
    let _ = handle.update(cx, |view, window, cx| {
        let appearance = window.appearance();
        state_obs_init.update(cx, |s, cx| s.set_system_appearance(appearance, cx));
        let state_obs = state_obs_init.clone();
        window
            .observe_window_appearance(move |window, cx| {
                hot_call(|| {
                    let appearance = window.appearance();
                    state_obs.update(cx, |s, cx| s.set_system_appearance(appearance, cx));
                    crate::sync_native_window_theme(cx.global::<ThemeTokens>());
                });
            })
            .detach();
        let state_act = state_obs_init.clone();
        cx.observe_window_activation(window, move |_, window, cx| {
            hot_call(|| {
                if window.is_window_active() {
                    state_act.update(cx, |s, cx| s.note_window_activated(cx));
                }
            });
        })
        .detach();

        let app_view = cx.entity().downgrade();
        let should_close: CloseRequest = Rc::new(move |window, cx| {
            hot_call(|| {
                crate::desktop::close_secondary_main_window_request(
                    win_id,
                    app_view.clone(),
                    state_close.clone(),
                    window,
                    cx,
                )
            })
        });
        view.set_close_request(should_close.clone());
        window.on_window_should_close(cx, move |window, cx| should_close(window, cx));

        if minimize {
            window.minimize_window();
            let open = open_main_window_count(cx);
            state_tray.update(cx, |st, cx| {
                st.set_main_windows(open, Some(true));
                st.sync_reader_page_registry(cx);
            });
        } else {
            let fh = view.focus_handle(cx);
            if !fh.contains_focused(window, cx) {
                window.focus(&fh, cx);
            }
            if focus {
                window.activate_window();
                state_obs_init.update(cx, |s, cx| s.note_window_activated(cx));
            } else {
                state_obs_init.update(cx, |s, cx| s.sync_reader_page_registry(cx));
            }
        }
    });
    crate::win_native::apply_window_icon();
    crate::sync_native_window_theme(cx.global::<ThemeTokens>());
}

/// Drains `AppState::open_fast`'s background item/collection-count hydration and on-demand tag
/// loads for a secondary library window, stopping automatically with zero idle wakeups once done.
#[cfg(not(target_arch = "wasm32"))]
fn start_secondary_hydration_poller(state: &Entity<AppState>, cx: &mut App) {
    let polling = Rc::new(std::cell::Cell::new(false));
    let spawn_if_needed = {
        let polling = polling.clone();
        move |state: &Entity<AppState>, cx: &mut App| {
            if polling.get() || !state.read(cx).has_pending_secondary_hydration() {
                return;
            }
            polling.set(true);
            let polling_task = polling.clone();
            let state_weak = state.downgrade();
            cx.spawn(async move |cx| {
                loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(40))
                        .await;
                    let keep_going = cx.update(|cx| {
                        let Some(state) = state_weak.upgrade() else {
                            polling_task.set(false);
                            return false;
                        };
                        let more = state.update(cx, |st, cx| st.poll_secondary_window(cx));
                        if !more {
                            polling_task.set(false);
                        }
                        more
                    });
                    if !keep_going {
                        break;
                    }
                }
            })
            .detach();
        }
    };
    spawn_if_needed(state, cx);
    cx.observe(state, move |state, cx| {
        spawn_if_needed(&state, cx);
    })
    .detach();
}

#[cfg(not(target_arch = "wasm32"))]
pub fn open_integration_dialog_window(
    state: Entity<AppState>,
    kind: &str,
    quit_on_close: Option<Arc<AtomicBool>>,
    cx: &mut App,
    then: impl FnOnce(anyhow::Result<gpui::WindowHandle<IntegrationDialogView>>, &mut App) + 'static,
) -> Task<()> {
    open_integration_dialog_window_with_view(state, kind, quit_on_close, None, cx, then)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn open_integration_dialog_window_with_view(
    state: Entity<AppState>,
    kind: &str,
    quit_on_close: Option<Arc<AtomicBool>>,
    existing_view: Option<Entity<IntegrationDialogView>>,
    cx: &mut App,
    then: impl FnOnce(anyhow::Result<gpui::WindowHandle<IntegrationDialogView>>, &mut App) + 'static,
) -> Task<()> {
    let ((editing_existing, is_note), pinned) = {
        let st = state.read(cx);
        let flags = match &st.open_dialog {
            Some(ActiveDialog::IntegrationDialog(p)) => {
                integration_dialog_payload_flags(&p.payload)
            }
            _ => (false, false),
        };
        let pinned = kind == zn_ui_state::UNIVERSAL_CITE_DIALOG_KIND && st.universal_picker_pinned;
        (flags, pinned)
    };
    let (_, mut width, mut height) = integration_dialog_window_spec(kind, editing_existing, is_note);
    let title = integration_dialog_window_title(kind, editing_existing, is_note);
    const MIN_SIZE: (f32, f32) = (440., 200.);
    let mut place = (kind == zn_ui_state::UNIVERSAL_CITE_DIALOG_KIND)
        .then(|| state.read(cx).citation_window.clone())
        .unwrap_or_default();
    if let Some(size) = place.size {
        (width, height) = size;
    }
    // Where the person left the window, if that screen is still there.
    let saved = place.position.and_then(|(x, y)| {
        use zn_ui_state::window_frame::{Rect, SavedWindowFrame, WindowFrameState};
        SavedWindowFrame::new(
            Rect::new(x, y, width, height),
            WindowFrameState::Windowed,
            place.display.take(),
        )
    });
    let (bounds, display_id) = match &saved {
        Some(saved) => {
            let (bounds, display, _) = crate::window_frame::initial_window_bounds(
                Some(saved),
                zn_ui_state::window_frame::LaunchRequest {
                    width: Some(width),
                    height: Some(height),
                    min_size: MIN_SIZE,
                    can_position: crate::window_frame::can_position_windows(cx),
                },
                cx,
            );
            (bounds, display)
        }
        None => {
            let size = gpui::size(px(width), px(height));
            let bounds = gpui::Bounds::centered(None, size, cx);
            (gpui::WindowBounds::Windowed(bounds), None)
        }
    };
    let make_options = |window_kind: gpui::WindowKind| gpui::WindowOptions {
        window_bounds: Some(bounds),
        display_id,
        titlebar: Some(gpui::TitlebarOptions {
            title: Some(title.clone()),
            appears_transparent: false,
            traffic_light_position: None,
        }),
        app_id: Some("org.zinc.app".to_owned()),
        icon: crate::zinc_window_icon(),
        window_min_size: Some(gpui::size(px(MIN_SIZE.0), px(MIN_SIZE.1))),
        window_decorations: Some(gpui::WindowDecorations::Server),
        window_background: gpui::WindowBackgroundAppearance::Blurred,
        kind: window_kind,
        is_minimizable: false,
        is_resizable: true,
        focus: true,
        show: true,
        ..Default::default()
    };
    let attempt = |window_kind: gpui::WindowKind, reuse: Option<Entity<IntegrationDialogView>>| {
        let state_view = state.clone();
        Attempt::new(make_options(window_kind), move |_window, cx| {
            reuse.unwrap_or_else(|| cx.new(|cx| IntegrationDialogView::new(state_view, true, cx)))
        })
    };

    let attempts = if pinned {
        #[cfg(target_os = "linux")]
        {
            if cx.compositor_name() == "Wayland" {
                let layer_kind =
                    gpui::WindowKind::LayerShell(gpui::layer_shell::LayerShellOptions {
                        namespace: "zinc-cite-picker".to_owned(),
                        layer: gpui::layer_shell::Layer::Top,
                        anchor: gpui::layer_shell::Anchor::TOP,
                        margin: Some((px(84.), px(0.), px(0.), px(0.))),
                        keyboard_interactivity: gpui::layer_shell::KeyboardInteractivity::OnDemand,
                        ..Default::default()
                    });
                vec![
                    attempt(layer_kind, existing_view.clone()),
                    attempt(gpui::WindowKind::Floating, existing_view),
                ]
            } else {
                vec![attempt(gpui::WindowKind::Floating, existing_view)]
            }
        }
        #[cfg(target_os = "macos")]
        {
            vec![attempt(gpui::WindowKind::PopUp, existing_view)]
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            vec![attempt(gpui::WindowKind::Floating, existing_view)]
        }
    } else {
        vec![attempt(gpui::WindowKind::Normal, existing_view)]
    };

    let state_close = state.clone();
    let is_standalone_picker_process = quit_on_close.is_some();
    window_open::open_window(attempts, cx, move |opened, cx| {
        if let Ok(handle) = &opened {
            wire_integration_dialog_window(
                handle,
                state_close,
                quit_on_close,
                is_standalone_picker_process,
                pinned,
                cx,
            );
        }
        then(opened, cx);
    })
}

/// Focus and closing of a floating citation window that has just opened.
#[cfg(not(target_arch = "wasm32"))]
fn wire_integration_dialog_window(
    handle: &gpui::WindowHandle<IntegrationDialogView>,
    state_close: Entity<AppState>,
    quit_on_close: Option<Arc<AtomicBool>>,
    is_standalone_picker_process: bool,
    pinned: bool,
    cx: &mut App,
) {
    let _ = handle.update(cx, |view, window, cx| {
        let fh = view.input_focus_handle(cx);
        window.focus(&fh, cx);
        window.activate_window();
        cx.observe_window_bounds(window, |view, window, cx| {
            hot_call(|| view.window_bounds_changed(window, cx));
        })
        .detach();
        // On macOS, `cx.activate(true)` invokes `NSApp.activateIgnoringOtherApps(true)`, which
        // raises every Zinc window (lifting the main library window behind the floating picker).
        // Only activate the whole app on macOS when running as a standalone `--cite-picker`
        // process with no main library window; otherwise `window.activate_window()` focuses only
        // the floating picker window.
        #[cfg(target_os = "macos")]
        if is_standalone_picker_process {
            cx.activate(true);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = is_standalone_picker_process;
            cx.activate(true);
        }
        window.on_window_should_close(cx, move |_window, cx| {
            hot_call(|| {
                state_close.update(cx, |st, cx| {
                    if let Some(ActiveDialog::IntegrationDialog(pending)) = st.open_dialog.clone() {
                        st.answer_integration_dialog(&pending.id, &pending.secret, None, cx);
                    }
                });
                if let Some(ref flag) = quit_on_close {
                    flag.store(true, Ordering::SeqCst);
                    zn_ui_theme::telemetry::mark_clean_exit();
                    cx.quit();
                }
                true
            })
        });
    });
    crate::win_native::force_show_and_lift_title("Zinc — ", false);
    crate::win_native::apply_window_icon();
    if pinned {
        crate::win_native::set_window_topmost_by_title("Zinc — ", true);
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn open_edge_cite_handle_window(
    state: Entity<AppState>,
    cx: &mut App,
    then: impl FnOnce(anyhow::Result<gpui::WindowHandle<EdgeCiteHandleView>>, &mut App) + 'static,
) -> Task<()> {
    let (work, display_id) = primary_display_work_area(cx);
    let bounds = gpui::WindowBounds::Windowed(edge_cite_handle_bounds(work));
    let make_options = |window_kind: gpui::WindowKind| {
        #[cfg(target_os = "windows")]
        let titlebar = Some(gpui::TitlebarOptions {
            title: Some(EDGE_CITE_HANDLE_TITLE.into()),
            appears_transparent: true,
            traffic_light_position: None,
        });
        #[cfg(not(target_os = "windows"))]
        let titlebar = None;
        gpui::WindowOptions {
            window_bounds: Some(bounds),
            display_id,
            titlebar,
            app_id: Some("org.zinc.app".to_owned()),
            icon: crate::zinc_window_icon(),
            window_decorations: Some(gpui::WindowDecorations::Client),
            window_background: gpui::WindowBackgroundAppearance::Transparent,
            kind: window_kind,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            focus: false,
            show: true,
            ..Default::default()
        }
    };
    let attempt = |window_kind: gpui::WindowKind| {
        let state_view = state.clone();
        Attempt::new(make_options(window_kind), move |_window, cx| {
            cx.new(|cx| EdgeCiteHandleView::new(state_view, cx))
        })
    };

    #[cfg(target_os = "linux")]
    let attempts = if cx.compositor_name() == "Wayland" {
        let layer_kind = gpui::WindowKind::LayerShell(gpui::layer_shell::LayerShellOptions {
            namespace: "zinc-cite-handle".to_owned(),
            layer: gpui::layer_shell::Layer::Top,
            anchor: gpui::layer_shell::Anchor::RIGHT,
            keyboard_interactivity: gpui::layer_shell::KeyboardInteractivity::None,
            ..Default::default()
        });
        vec![attempt(layer_kind), attempt(gpui::WindowKind::PopUp)]
    } else {
        vec![attempt(gpui::WindowKind::PopUp)]
    };

    #[cfg(not(target_os = "linux"))]
    let attempts = vec![attempt(gpui::WindowKind::PopUp)];

    window_open::open_window(attempts, cx, move |opened, cx| {
        if opened.is_ok() {
            crate::win_native::set_window_topmost_by_title(EDGE_CITE_HANDLE_TITLE, true);
        }
        then(opened, cx);
    })
}

#[cfg(not(target_arch = "wasm32"))]
pub fn open_edge_cite_sidebar_window(
    state: Entity<AppState>,
    cx: &mut App,
    then: impl FnOnce(anyhow::Result<gpui::WindowHandle<EdgeCiteSidebarView>>, &mut App) + 'static,
) -> Task<()> {
    let (sidebar_w, focus_on_open) = {
        let st = state.read(cx);
        (
            st.edge_cite_sidebar_width,
            st.edge_cite_sidebar_focus_on_open,
        )
    };
    let (work, display_id) = primary_display_work_area(cx);
    let attempt = |window_kind: gpui::WindowKind| {
        #[cfg(target_os = "linux")]
        let layer = matches!(window_kind, gpui::WindowKind::LayerShell(_));
        #[cfg(not(target_os = "linux"))]
        let layer = false;
        // Only the actual layer surface gets a transparent gutter, never the floating fallback.
        let width = if layer {
            EDGE_CITE_SIDEBAR_MAX_W.min(f32::from(work.size.width))
        } else {
            sidebar_w
        };
        let bounds = gpui::WindowBounds::Windowed(edge_cite_sidebar_bounds(work, width));
        #[cfg(target_os = "windows")]
        let titlebar = Some(gpui::TitlebarOptions {
            title: Some(EDGE_CITE_SIDEBAR_TITLE.into()),
            appears_transparent: true,
            traffic_light_position: None,
        });
        #[cfg(not(target_os = "windows"))]
        let titlebar = None;
        let options = gpui::WindowOptions {
            window_bounds: Some(bounds),
            display_id,
            titlebar,
            app_id: Some("org.zinc.app".to_owned()),
            icon: crate::zinc_window_icon(),
            window_min_size: Some(gpui::size(px(EDGE_CITE_SIDEBAR_MIN_W), px(360.))),
            window_decorations: Some(gpui::WindowDecorations::Client),
            window_background: gpui::WindowBackgroundAppearance::Transparent,
            kind: window_kind,
            is_movable: false,
            is_resizable: true,
            is_minimizable: false,
            focus: focus_on_open,
            show: true,
            ..Default::default()
        };
        let state_view = state.clone();
        Attempt::new(options, move |_window, cx| {
            cx.new(|cx| {
                let view = EdgeCiteSidebarView::new(state_view, cx);
                #[cfg(target_os = "linux")]
                if layer {
                    return view.with_layer_surface();
                }
                view
            })
        })
    };

    #[cfg(target_os = "linux")]
    let attempts = if cx.compositor_name() == "Wayland" {
        let layer_kind = gpui::WindowKind::LayerShell(gpui::layer_shell::LayerShellOptions {
            namespace: "zinc-cite-sidebar".to_owned(),
            layer: gpui::layer_shell::Layer::Top,
            anchor: gpui::layer_shell::Anchor::RIGHT
                | gpui::layer_shell::Anchor::TOP
                | gpui::layer_shell::Anchor::BOTTOM,
            margin: Some((
                px(EDGE_CITE_SIDEBAR_MARGIN_Y),
                px(0.),
                px(EDGE_CITE_SIDEBAR_MARGIN_Y),
                px(0.),
            )),
            keyboard_interactivity: gpui::layer_shell::KeyboardInteractivity::OnDemand,
            ..Default::default()
        });
        vec![attempt(layer_kind), attempt(gpui::WindowKind::Floating)]
    } else {
        vec![attempt(gpui::WindowKind::Floating)]
    };

    #[cfg(not(target_os = "linux"))]
    let attempts = vec![attempt(gpui::WindowKind::PopUp)];

    window_open::open_window(attempts, cx, move |opened, cx| {
        if let Ok(handle) = &opened {
            wire_edge_cite_sidebar_window(handle, state, focus_on_open, cx);
        }
        then(opened, cx);
    })
}

/// Focus, width and closing of a docked citation sidebar that has just opened.
#[cfg(not(target_arch = "wasm32"))]
fn wire_edge_cite_sidebar_window(
    handle: &gpui::WindowHandle<EdgeCiteSidebarView>,
    state: Entity<AppState>,
    focus_on_open: bool,
    cx: &mut App,
) {
    let state_close = state.clone();
    let state_bounds = state.clone();
    let _ = handle.update(cx, |view, window, cx| {
        if focus_on_open {
            let fh = view.input_focus_handle(cx);
            window.focus(&fh, cx);
            window.activate_window();
        }
        view.collapse_on_click_away(window, cx);
        // A layer configure describes the backing surface, not the user's panel width.
        if !view.is_layer_surface() {
            cx.observe_window_bounds(window, move |_, window, cx| {
                hot_call(|| {
                    let w: f32 = window.viewport_size().width.into();
                    if w.is_finite() && w >= 100.0 {
                        let clamped = clamp_edge_cite_sidebar_width(w);
                        state_bounds.update(cx, |st, _| {
                            if (st.edge_cite_sidebar_width - clamped).abs() >= 1.0 {
                                st.edge_cite_sidebar_width = clamped;
                            }
                        });
                    }
                });
            })
            .detach();
        }
        window.on_window_should_close(cx, move |_window, cx| {
            hot_call(|| {
                state_close.update(cx, |st, cx| st.set_edge_cite_sidebar_open(false, cx));
                true
            })
        });
    });
    if !focus_on_open {
        state.update(cx, |st, _| {
            st.edge_cite_sidebar_focus_on_open = true;
        });
    }
    crate::win_native::set_window_topmost_by_title(EDGE_CITE_SIDEBAR_TITLE, true);
}

impl ZincApp {
    /// The item pane (it holds the note editor).
    pub fn item_pane(&self) -> &Entity<ItemPaneView> {
        &self.item_pane
    }

    /// The Settings page (shortcut editing lives there).
    pub fn settings_view(&self) -> &Entity<SettingsView> {
        &self.settings_view
    }

    /// The PDF on screen, for tests and [`crate::scripted`].
    #[doc(hidden)]
    pub fn active_reader_for_test(&self, cx: &App) -> Option<Entity<ReaderView>> {
        match &self.state.read(cx).active_tab {
            ActiveTab::Reader(id) => self.reader_views.get(id).cloned(),
            _ => None,
        }
    }
    /// Test hook: the image tab on screen.
    #[doc(hidden)]
    pub fn active_image_for_test(&self, cx: &App) -> Option<Entity<ImageViewerView>> {
        match &self.state.read(cx).active_tab {
            ActiveTab::Reader(id) => self.image_views.get(id).cloned(),
            _ => None,
        }
    }

    /// Test hook: counts of instantiated `(reader_views, web_views, image_views, note_tab_views)`.
    #[doc(hidden)]
    pub fn loaded_tab_view_counts_for_test(&self) -> (usize, usize, usize, usize) {
        (
            self.reader_views.len(),
            self.web_views.len(),
            self.image_views.len(),
            self.note_tab_views.len(),
        )
    }

    /// Test hook: the window's `AppState`.
    #[doc(hidden)]
    pub fn state_for_test(&self) -> &Entity<AppState> {
        &self.state
    }

    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let _app_span = TraceSpan::start("zinc_app_new", "")
            .with_slow_warn(std::time::Duration::from_millis(250));
        let (is_demo, initial_left_open, initial_right_open) = {
            let st = state.read(cx);
            (st.is_demo, st.left_open, st.right_open)
        };
        let top_bar = {
            let _span = TraceSpan::start("view_top_bar", "");
            cx.new(|cx| TopBarView::new(state.clone(), cx))
        };
        let sidebar = {
            let _span = TraceSpan::start("view_sidebar", "");
            cx.new(|cx| SidebarView::new(state.clone(), cx))
        };
        let items_pane = {
            let _span = TraceSpan::start("view_items_pane", "");
            cx.new(|cx| ItemsPaneView::new(state.clone(), cx))
        };
        let item_pane = {
            let _span = TraceSpan::start("view_item_pane", "");
            cx.new(|cx| ItemPaneView::new(state.clone(), cx))
        };
        let settings_view = {
            let _span = TraceSpan::start("view_settings", "");
            cx.new(|cx| SettingsView::new(state.clone(), cx))
        };
        if !is_demo {
            settings_view.update(cx, |view, cx| view.start_auto_update_checks(cx));
        }
        // Keep an installed browser connector pointed at this build's zinc-host: a Linux
        // AppImage mounts at a new path every launch, and updates replace the binary.
        // Deferred past first window paint so browser manifest disk I/O does not contend
        // with startup under Windows Defender/SPP spikes.
        #[cfg(not(target_arch = "wasm32"))]
        if !is_demo
            && !cfg!(test)
            && std::env::var_os("ZN_TEST_MODE").is_none()
            && std::env::var_os("ZN_AUTOMATION").is_none()
        {
            cx.spawn(
                async move |_this: gpui::WeakEntity<Self>, cx: &mut gpui::AsyncApp| {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(450))
                        .await;
                    let _ = std::thread::Builder::new()
                        .name("zinc-host-sync".into())
                        .spawn(|| {
                            zn_engine_ctl::integrations::sync_native_host_on_startup();
                            zn_engine_ctl::browser_extension::refresh_on_startup();
                        });
                },
            )
            .detach();
        }
        let overlay_host = {
            let _span = TraceSpan::start("view_overlay_host", "");
            #[cfg(not(target_arch = "wasm32"))]
            {
                cx.new(|cx| {
                    OverlayHostView::new(state.clone(), cx)
                        .with_standalone_integration_dialog(!cfg!(test))
                })
            }
            #[cfg(target_arch = "wasm32")]
            {
                cx.new(|cx| OverlayHostView::new(state.clone(), cx))
            }
        };

        let (shortcuts_revision, shortcuts) = {
            let st = state.read(cx);
            (st.shortcuts_revision, st.shortcuts.clone())
        };
        apply_app_shortcuts(cx, &shortcuts);

        cx.observe(&state, |this, state, cx| {
            hot_call(|| {
                let revision = state.read(cx).shortcuts_revision;
                if revision != this.applied_shortcuts_revision {
                    this.applied_shortcuts_revision = revision;
                    let shortcuts = state.read(cx).shortcuts.clone();
                    apply_app_shortcuts(cx, &shortcuts);
                    // The Mac menu bar shows the shortcuts that were in force when it was set.
                    #[cfg(target_os = "macos")]
                    cx.set_menus(crate::desktop::build_app_menus());
                }
                #[cfg(target_os = "macos")]
                {
                    let locale_gen = zn_i18n::active_generation();
                    if locale_gen != this.applied_locale_generation {
                        this.applied_locale_generation = locale_gen;
                        cx.set_menus(crate::desktop::build_app_menus());
                    }
                }
                this.sync_reader_views(&state, cx);
                if !state.read(cx).pending_section_moves.is_empty() {
                    this.sync_section_state(cx);
                }
                let theme = cx.global::<ThemeTokens>();
                let theme_key = (theme.dark, theme.canvas, theme.foreground, theme.border);
                if this.last_synced_theme_key != Some(theme_key) {
                    this.last_synced_theme_key = Some(theme_key);
                    crate::sync_native_window_theme(theme);
                    #[cfg(not(target_arch = "wasm32"))]
                    if this.ely_initialized {
                        let tokens_copy = theme.clone();
                        sync_ely_theme(&tokens_copy, cx);
                    }
                }
                #[cfg(not(target_arch = "wasm32"))]
                {
                    let enabled = state.read(cx).ai_chat.enabled;
                    if enabled && this.chats.is_empty() {
                        this.ensure_chat_runtime(cx);
                        this.add_chat(false, cx);
                        this.ensure_chat_db_task(cx);
                    } else if !enabled && !this.chats.is_empty() {
                        this.chats.clear();
                        state.update(cx, |st, cx| st.close_all_chats(cx));
                        this.chat_db_task = None;
                        cx.notify();
                    }
                    this.follow_chat_places(cx);
                    // Off means gone: also the sidebar, and what it was reading aloud.
                    if !enabled {
                        this.stop_answer_reading(cx);
                        this.stop_assistant_reading(cx);
                    }
                    if !enabled && this.chat_sidebar.open {
                        this.chat_sidebar.open = false;
                        this.queued_chat_quotes.clear();
                        cx.notify();
                    }
                    let elastic = state.read(cx).elastic_scrolling;
                    for view in this.chats.iter().filter_map(|chat| chat.view.clone()) {
                        view.update(cx, |v, cx| v.set_elastic_scrolling(elastic, cx));
                    }
                    this.sync_chat_prompts(cx);
                    if enabled {
                        let sem_snap = {
                            let st = state.read(cx);
                            if st.semantic.enabled && !st.semantic.arena.is_empty() {
                                Some((
                                    st.semantic.endpoint_url.clone(),
                                    st.active_embedder_model_version(),
                                ))
                            } else {
                                None
                            }
                        };
                        if let Ok(mut g) = this.chat_semantic_snap.lock() {
                            *g = sem_snap;
                        }
                        for ctrl in this.chats.iter().map(|chat| &chat.ctrl) {
                            let st = state.read(cx);
                            ctrl.set_attachments_base_dir(st.attachments_base_dir.as_deref());
                            ctrl.set_plugin_host(st.plugin_host());
                            ctrl.set_local_server(st.local_server_access(), st.services_starting());
                        }
                        let items = state.update(cx, |st, _| st.take_pending_chat_items());
                        if !items.is_empty() {
                            this.attach_to_chat(&items, None, cx);
                        }
                        let incoming = state.update(cx, |st, _| st.take_pending_chat_quotes());
                        if !incoming.is_empty() {
                            this.queued_chat_quotes.extend(incoming);
                            if this.front_chat(cx).is_none() {
                                this.set_chat_sidebar_open(true, cx);
                            }
                            this.redraw_chats();
                            cx.notify();
                        }
                    }
                    this.sync_chat_context(cx);
                }
                #[cfg(not(target_arch = "wasm32"))]
                if state.update(cx, |st, _| st.take_pending_open_bib_picker()) {
                    this.open_bib_file_picker(cx);
                }
                let want_new_window = state.read(cx).pending_new_window_request
                    && state.update(cx, |st, _| st.take_pending_new_window_request());
                if want_new_window {
                    #[cfg(not(target_arch = "wasm32"))]
                    if !cfg!(test) && std::env::var_os("ZN_TEST_MODE").is_none() {
                        let (db_path, is_demo, theme) = {
                            let st = state.read(cx);
                            let raw_db = st.db_path.trim();
                            let db_opt = if raw_db.is_empty() || st.is_demo {
                                None
                            } else {
                                Some(raw_db.to_owned())
                            };
                            (db_opt, st.is_demo, cx.global::<ThemeTokens>().clone())
                        };
                        let state_err = state.clone();
                        cx.defer(move |cx| {
                            let report =
                                |state: Entity<AppState>, err: anyhow::Error, cx: &mut App| {
                                    let msg = format!("{err:#}");
                                    state.update(cx, |st, cx| {
                                        st.toast(
                                            zn_ui_theme::tr(zn_i18n::MsgId::AppToastOpenWindowErr),
                                            Some(msg),
                                            ToastKind::Error,
                                            cx,
                                        );
                                    });
                                };
                            let state_open = state_err.clone();
                            match open_secondary_main_window(
                                db_path,
                                is_demo,
                                theme,
                                cx,
                                move |opened, cx| {
                                    if let Err(err) = opened {
                                        report(state_open, err, cx);
                                    }
                                },
                            ) {
                                Ok(open) => open.detach(),
                                Err(err) => report(state_err, err, cx),
                            }
                        });
                    }
                    #[cfg(target_arch = "wasm32")]
                    {
                        state.update(cx, |st, cx| {
                            st.toast(
                                zn_ui_theme::tr(zn_i18n::MsgId::AppToastMultiWindowDesktop),
                                None,
                                ToastKind::Info,
                                cx,
                            );
                        });
                    }
                }
                #[cfg(not(target_arch = "wasm32"))]
                if state.read(cx).has_pending_reopen_window()
                    && let Some(saved_win) =
                        state.update(cx, |st, _| st.take_pending_reopen_window())
                {
                    let (db_path, is_demo, theme) = {
                        let st = state.read(cx);
                        let raw_db = st.db_path.trim();
                        let db_opt = if raw_db.is_empty() || st.is_demo {
                            None
                        } else {
                            Some(raw_db.to_owned())
                        };
                        (db_opt, st.is_demo, cx.global::<ThemeTokens>().clone())
                    };
                    let state_err = state.clone();
                    cx.defer(move |cx| {
                        let report =
                            |state: Entity<AppState>, err: anyhow::Error, cx: &mut App| {
                                let msg = format!("{err:#}");
                                state.update(cx, |st, cx| {
                                    st.toast(
                                        zn_ui_theme::tr(zn_i18n::MsgId::AppToastOpenWindowErr),
                                        Some(msg),
                                        ToastKind::Error,
                                        cx,
                                    );
                                });
                            };
                        let state_open = state_err.clone();
                        match crate::window_session::reopen_closed_window(
                            saved_win,
                            db_path,
                            is_demo,
                            theme,
                            cx,
                            move |opened, cx| {
                                if let Err(err) = opened {
                                    report(state_open, err, cx);
                                }
                            },
                        ) {
                            Ok(open) => open.detach(),
                            Err(err) => report(state_err, err, cx),
                        }
                    });
                }
                let drag = if state.read(cx).pending_drag_out.is_some() {
                    state.update(cx, |st, _| st.pending_drag_out.take())
                } else {
                    None
                };
                #[cfg(not(target_arch = "wasm32"))]
                if let Some((plain, html)) = drag {
                    start_after_app_borrow(cx, move || {
                        if let Err(err) =
                            crate::win_native::begin_ole_quick_copy_drag(&plain, &html)
                        {
                            log::warn!("zinc-gpui: drag out failed: {err}");
                        }
                    });
                }
                #[cfg(target_arch = "wasm32")]
                let _ = drag;
                cx.notify();
            })
        })
        .detach();

        let mut app = Self {
            state: state.clone(),
            top_bar,
            sidebar,
            items_pane,
            item_pane,
            section_panes: HashMap::new(),
            settings_view,
            overlay_host,
            reader_views: HashMap::new(),
            inactive_reader_lru: Vec::new(),
            evicted_reader_views: Vec::new(),
            retired_reader_views: Vec::new(),
            web_views: HashMap::new(),
            image_views: HashMap::new(),
            new_tab_views: HashMap::new(),
            note_tab_views: HashMap::new(),
            focus_handle: cx.focus_handle(),
            inspector_focus_handle: cx.focus_handle(),
            last_focused_slot: None,
            focus_lost: None,
            last_focused_reader_tab: None,
            drag_split: None,
            dragging_pane: None,
            dock_layout: DockLayoutState::new(is_demo),
            last_observed_left_open: initial_left_open,
            last_observed_right_open: initial_right_open,
            last_viewport_narrow: false,
            narrow_open_pane: None,
            widest_sidebar: SIDEBAR_MIN_W,
            widest_item_pane: ITEM_PANE_MIN_W,
            applied_shortcuts_revision: shortcuts_revision,
            applied_locale_generation: zn_i18n::active_generation(),
            last_reader_sync_key: None,
            last_synced_theme_key: None,
            #[cfg(not(target_arch = "wasm32"))]
            tray: None,
            #[cfg(not(target_arch = "wasm32"))]
            last_tray_ports: None,
            #[cfg(not(target_arch = "wasm32"))]
            tray_start_failed: false,
            #[cfg(not(target_arch = "wasm32"))]
            force_tray: false,
            #[cfg(not(target_arch = "wasm32"))]
            last_background_mode: None,
            #[cfg(not(target_arch = "wasm32"))]
            explicit_quit: None,
            close_request: None,
            startup_error: None,
            #[cfg(not(target_arch = "wasm32"))]
            offered_backup: None,
            work_strip: WorkStrip::default(),
            work_strip_redraw: None,
            #[cfg(not(target_arch = "wasm32"))]
            integration_dialog_window: None,
            #[cfg(not(target_arch = "wasm32"))]
            integration_dialog_opening: None,
            #[cfg(not(target_arch = "wasm32"))]
            integration_dialog_id: None,
            #[cfg(not(target_arch = "wasm32"))]
            integration_dialog_last_kind: None,
            #[cfg(not(target_arch = "wasm32"))]
            integration_dialog_close_after: None,
            #[cfg(not(target_arch = "wasm32"))]
            integration_dialog_pinned: false,
            #[cfg(not(target_arch = "wasm32"))]
            edge_cite_handle_window: None,
            #[cfg(not(target_arch = "wasm32"))]
            edge_cite_handle_opening: None,
            #[cfg(not(target_arch = "wasm32"))]
            edge_cite_sidebar_window: None,
            #[cfg(not(target_arch = "wasm32"))]
            edge_cite_sidebar_opening: None,
            #[cfg(not(target_arch = "wasm32"))]
            edge_cite_sidebar_last_width: None,
            #[cfg(not(target_arch = "wasm32"))]
            global_hotkey: None,
            #[cfg(not(target_arch = "wasm32"))]
            chat_sidebar: chat_sidebar::ChatSidebarHost::default(),
            #[cfg(not(target_arch = "wasm32"))]
            chats: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            research_chat: None,
            #[cfg(not(target_arch = "wasm32"))]
            last_focused_chat: None,
            #[cfg(not(target_arch = "wasm32"))]
            answer_reader: None,
            #[cfg(not(target_arch = "wasm32"))]
            queued_chat_quotes: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            chat_semantic_snap: std::sync::Arc::new(std::sync::Mutex::new(None)),
            #[cfg(not(target_arch = "wasm32"))]
            chat_pump_task: None,
            #[cfg(not(target_arch = "wasm32"))]
            chat_db_tx: None,
            #[cfg(not(target_arch = "wasm32"))]
            chat_db_rx: None,
            #[cfg(not(target_arch = "wasm32"))]
            chat_db_task: None,
            #[cfg(not(target_arch = "wasm32"))]
            ely_initialized: false,
            #[cfg(not(target_arch = "wasm32"))]
            chat_byline: None,
            chat_paper_library: None,
        };
        app.sync_reader_views(&state, cx);
        app.sync_section_state(cx);
        // Install desktop native rich-HTML + plain-text clipboard writer/reader for Universal Cite Picker.
        #[cfg(not(target_arch = "wasm32"))]
        state.update(cx, |st, _| {
            st.set_rich_clipboard_writer(std::sync::Arc::new(zn_clipboard::write_plain_and_html));
            st.set_rich_clipboard_reader(std::sync::Arc::new(zn_clipboard::read_plain_and_html));
            st.set_system_paste_fn(std::sync::Arc::new(crate::paste_into_previous_window));
            st.set_foreground_app_fn(std::sync::Arc::new(crate::foreground_app::foreground_app));
        });
        // The main window exists now: `main-window-load` for plugins, `app-shutdown` on quit,
        // and the plugin timer pump on the background executor (desktop plugins only).
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _span = TraceSpan::start("wire_plugin_lifecycle", "");
            state.update(cx, |st, cx| st.wire_plugin_lifecycle(cx));
        }
        #[cfg(not(target_arch = "wasm32"))]
        cx.on_app_quit(|this: &mut Self, cx| {
            hot_call(|| {
                this.flush_pending_edits(cx);
                zn_ui_reader::session_and_ops::flush_reader_sessions_now();
                this.state
                    .update(cx, |st, _| st.flush_standalone_bib_on_quit());
                this.close_edge_cite_windows(cx);
                this.close_integration_dialog_window(cx);
                this.shutdown_chats();
                this.stop_global_hotkey();
                this.stop_tray();
            });
            async {}
        })
        .detach();
        app
    }

    /// Keep the item pane and the window layout in step about item pane sections: carry out
    /// "move this section" requests from the item pane, tell the item pane which sections are
    /// shown in panels of their own and whether the layout is being customised.
    fn sync_section_state(&mut self, cx: &mut Context<Self>) {
        let moves = self
            .state
            .update(cx, |s, _| std::mem::take(&mut s.pending_section_moves));
        for (section, dest) in moves {
            match dest {
                SectionDestination::ItemPane => {
                    self.dock_layout.return_section(section);
                }
                SectionDestination::BelowItemList => {
                    self.dock_layout.dock_section_below_item_list(section);
                }
                SectionDestination::OwnColumn => {
                    self.dock_layout.dock_section_in_own_column(section);
                }
            }
        }
        let docked = self.dock_layout.section_slots();
        let editing = self.dock_layout.edit_mode;
        let dragging_over = cx.has_active_drag();
        self.state.update(cx, |s, cx| {
            let mut changed = false;
            if s.detached_sections != docked {
                s.detached_sections = docked;
                changed = true;
            }
            if s.layout_editing != editing {
                s.layout_editing = editing;
                changed = true;
            }
            if !dragging_over && s.dragging_section.is_some() {
                s.dragging_section = None;
                changed = true;
            }
            if changed {
                cx.notify();
            }
        });
        cx.notify();
    }

    fn sync_reader_views(&mut self, state: &Entity<AppState>, cx: &mut Context<Self>) {
        let sync_key = {
            use std::hash::{DefaultHasher, Hash, Hasher};
            let st = state.read(cx);
            let mut hasher = DefaultHasher::new();
            for tab in &st.reader_tabs {
                tab.id.hash(&mut hasher);
                tab.file_path.hash(&mut hasher);
                tab.content_type.hash(&mut hasher);
                #[cfg(not(target_arch = "wasm32"))]
                st.institutional_sign_in_url(&tab.id).hash(&mut hasher);
            }
            ReaderSyncKey {
                active_tab: st.active_tab.clone(),
                tab_split_pair: st
                    .tab_split
                    .as_ref()
                    .map(|s| (s.primary.clone(), s.secondary.clone())),
                reader_tabs_len: st.reader_tabs.len(),
                reader_tabs_hash: hasher.finish(),
                connector_port: st.service_status.connector_port,
                overlay_open: st.open_dialog.is_some() || st.open_menu.is_some(),
            }
        };
        if self.last_reader_sync_key.as_ref() == Some(&sync_key) {
            return;
        }
        self.last_reader_sync_key = Some(sync_key.clone());

        let tabs = state.read(cx).reader_tabs.clone();
        let active_tab = sync_key.active_tab;
        let tab_split_pair = sync_key.tab_split_pair;
        let connector_port = sync_key.connector_port;
        let overlay_open = sync_key.overlay_open;

        // Collect all currently visible reader IDs (active tab plus both split panes when split)
        // so neither split pane's view is hidden, evicted to LRU, or trimmed while on screen.
        let mut visible_reader_ids: Vec<String> = Vec::with_capacity(3);
        if let ActiveTab::Reader(id) = &active_tab {
            visible_reader_ids.push(id.clone());
        }
        if let Some((primary, secondary)) = &tab_split_pair {
            for tab in [primary, secondary] {
                if let ActiveTab::Reader(id) = tab
                    && !visible_reader_ids.iter().any(|existing| existing == id)
                {
                    visible_reader_ids.push(id.clone());
                }
            }
        }

        // Sync embedded views for saved pages, e-books and library sign-in (created lazily when
        // first shown so hidden restored tabs do not build WebViews until visited).
        let mut open_web_ids: HashSet<String> = HashSet::new();
        for tab in &tabs {
            #[cfg(not(target_arch = "wasm32"))]
            let sign_in_url = state
                .read(cx)
                .institutional_sign_in_url(&tab.id)
                .map(str::to_owned);
            #[cfg(target_arch = "wasm32")]
            let sign_in_url: Option<String> = None;
            if sign_in_url.is_none()
                && !is_web_tab_content_type(&tab.content_type, tab.file_path.as_deref())
            {
                continue;
            }
            open_web_ids.insert(tab.id.clone());
            let is_visible = visible_reader_ids.iter().any(|vid| vid == &tab.id);
            let recreate_sign_in = sign_in_url.as_deref().is_some_and(|url| {
                self.web_views
                    .get(&tab.id)
                    .is_some_and(|wv| wv.read(cx).target_url() != Some(url))
            });
            if recreate_sign_in && !is_visible {
                self.web_views.remove(&tab.id);
            } else if is_visible && (recreate_sign_in || !self.web_views.contains_key(&tab.id)) {
                let kind = if let Some(url) = sign_in_url {
                    let capture_pdf = !state.read(cx).is_standalone_sign_in_tab(&tab.id);
                    WebTabKind::InstitutionalSignIn {
                        title: tab.title.clone(),
                        url,
                        capture_pdf,
                    }
                } else if is_epub_attachment(&tab.content_type, tab.file_path.as_deref()) {
                    WebTabKind::Epub {
                        title: tab.title.clone(),
                        file_path: tab.file_path.clone().unwrap_or_default(),
                    }
                } else {
                    let url = state.read(cx).resolve_snapshot_url(&tab.id, &tab.item_key);
                    WebTabKind::Snapshot {
                        title: tab.title.clone(),
                        file_path: tab.file_path.clone(),
                        url,
                    }
                };
                let id = tab.id.clone();
                let st = state.clone();
                let wv = cx.new(|cx| WebTabView::new(id, kind, connector_port, st, cx));
                self.web_views.insert(tab.id.clone(), wv);
            }
        }
        self.web_views.retain(|k, _| open_web_ids.contains(k));

        // Image tabs (PNG, JPEG, GIF, TIFF, WebP, BMP, SVG) use the simple image viewer, created
        // lazily when first shown.
        let mut open_image_ids: HashSet<String> = HashSet::new();
        for tab in &tabs {
            if !open_web_ids.contains(&tab.id)
                && is_image_tab_content_type(&tab.content_type, tab.file_path.as_deref())
            {
                open_image_ids.insert(tab.id.clone());
                let is_visible = visible_reader_ids.iter().any(|vid| vid == &tab.id);
                if is_visible && !self.image_views.contains_key(&tab.id) {
                    let st = state.clone();
                    let (id, title, path) =
                        (tab.id.clone(), tab.title.clone(), tab.file_path.clone());
                    let iv = cx.new(|cx| ImageViewerView::new(id, title, path, st, cx));
                    self.image_views.insert(tab.id.clone(), iv);
                }
            }
        }
        self.image_views.retain(|k, _| open_image_ids.contains(k));

        // Ensure native child WebViews are ONLY visible when their tab is visible AND no popup/dialog is open.
        for (id, wv) in &self.web_views {
            let is_this_active = visible_reader_ids.iter().any(|vid| vid == id) && !overlay_open;
            wv.update(cx, |view, _cx| {
                view.set_active(is_this_active);
            });
        }

        // Keep up to `MAX_INACTIVE_PDF_LRU` (8) recently visited, still-open PDF tabs warm across
        // tab switches: trim only distant off-screen page bitmaps (`trim_inactive_tab_caches`),
        // keeping the currently visible spread, parsed `Arc<PdfDocumentData>`,
        // `DocumentIntelligence`, and `ReadingViewCache` intact so returning to a PDF tab paints
        // immediately with zero blank flash. Closed tabs are removed and fully released.
        let open_pdf_ids: HashSet<String> = tabs
            .iter()
            .filter(|t| !open_web_ids.contains(&t.id) && !open_image_ids.contains(&t.id))
            .map(|t| t.id.clone())
            .collect();

        // Release any cached inactive PDF view whose tab has been closed.
        let mut kept_lru = Vec::with_capacity(self.inactive_reader_lru.len());
        for (id, rv) in self.inactive_reader_lru.drain(..) {
            if open_pdf_ids.contains(&id) {
                kept_lru.push((id, rv));
            } else {
                #[cfg(not(target_arch = "wasm32"))]
                state.read(cx).set_plugin_pdf_selection(&id, None);
                self.retired_reader_views.push(rv);
            }
        }
        self.inactive_reader_lru = kept_lru;

        let visible_pdf_ids: Vec<String> = visible_reader_ids
            .into_iter()
            .filter(|id| !open_web_ids.contains(id) && !open_image_ids.contains(id))
            .collect();
        let retired_ids: Vec<String> = self
            .reader_views
            .keys()
            .filter(|k| !visible_pdf_ids.iter().any(|vid| vid == *k))
            .cloned()
            .collect();
        for retired_id in retired_ids {
            if let Some(rv) = self.reader_views.remove(&retired_id) {
                if open_pdf_ids.contains(&retired_id) {
                    rv.update(cx, |v, _cx| v.trim_inactive_tab_caches());
                    self.evicted_reader_views.push(rv.clone());
                    self.inactive_reader_lru.retain(|(id, _)| id != &retired_id);
                    self.inactive_reader_lru.push((retired_id, rv));
                    while self.inactive_reader_lru.len() > MAX_INACTIVE_PDF_LRU {
                        let (_id, oldest) = self.inactive_reader_lru.remove(0);
                        #[cfg(not(target_arch = "wasm32"))]
                        state.read(cx).set_plugin_pdf_selection(&_id, None);
                        self.retired_reader_views.push(oldest);
                    }
                } else {
                    #[cfg(not(target_arch = "wasm32"))]
                    state.read(cx).set_plugin_pdf_selection(&retired_id, None);
                    self.retired_reader_views.push(rv);
                }
            }
        }

        for active_id in &visible_pdf_ids {
            if !self.reader_views.contains_key(active_id) {
                if let Some(pos) = self
                    .inactive_reader_lru
                    .iter()
                    .position(|(id, _)| id == active_id)
                {
                    let (id, rv) = self.inactive_reader_lru.remove(pos);
                    zn_ui_theme::telemetry::trace_mark("pdf_tab_switch", &format!("warm {id}"));
                    self.reader_views.insert(id, rv);
                } else if let Some(tab) = tabs.iter().find(|t| t.id == *active_id) {
                    zn_ui_theme::telemetry::trace_mark(
                        "pdf_tab_switch",
                        &format!("cold {}", tab.id),
                    );
                    let st = state.clone();
                    let id = tab.id.clone();
                    let title = tab.title.clone();
                    let path = tab.file_path.clone();
                    let rv = cx.new(|cx| ReaderView::new(id.clone(), title, path, st, cx));
                    self.reader_views.insert(tab.id.clone(), rv);
                }
            }
        }
    }

    fn visible_pane_slots(&self, left_open: bool, right_open: bool) -> Vec<PaneSlot> {
        let mut out = Vec::with_capacity(3);
        for col in &self.dock_layout.columns {
            for stack in col {
                if let Some(active) = stack.active_visible(left_open, right_open) {
                    out.push(active);
                }
            }
        }
        out
    }

    fn focus_handle_for_slot(&self, slot: PaneSlot, cx: &App) -> FocusHandle {
        match slot {
            PaneSlot::Sidebar => self.sidebar.read(cx).focus_handle(cx),
            PaneSlot::ItemList => self.items_pane.read(cx).focus_handle(cx),
            PaneSlot::Inspector => self.inspector_focus_handle.clone(),
            PaneSlot::Section(_) => self.focus_handle.clone(),
        }
    }

    fn cycle_pane_focus(&mut self, reverse: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (is_library, has_overlay, left_open, right_open, sidebar_w, itempane_w, tab_split) = {
            let st = self.state.read(cx);
            (
                st.active_tab == ActiveTab::Library,
                st.open_dialog.is_some()
                    || st.open_menu.is_some()
                    || st.tabs_switcher_open
                    || st.pending_group_attachment_confirm.is_some(),
                st.left_open,
                st.right_open,
                st.sidebar_width,
                st.itempane_width,
                st.tab_split.clone(),
            )
        };
        if !is_library || has_overlay {
            return;
        }
        let viewport_w: f32 = window.viewport_size().width.into();
        let library_viewport_w = match &tab_split {
            Some(split) if split.orientation == SplitTabOrientation::Vertical => {
                let pane_fraction = if split.primary == ActiveTab::Library {
                    split.ratio
                } else if split.secondary == ActiveTab::Library {
                    1.0 - split.ratio
                } else {
                    1.0
                };
                viewport_w * pane_fraction
            }
            _ => viewport_w,
        };
        let responsive = compute_responsive_library_panes_with_override(
            library_viewport_w,
            left_open,
            right_open,
            sidebar_w,
            itempane_w,
            self.narrow_open_pane,
        );
        let (responsive, _) = self.make_room_for_chat(responsive, library_viewport_w, viewport_w);
        let visible = self.visible_pane_slots(responsive.left_open, responsive.right_open);
        if visible.is_empty() {
            return;
        }
        let current = visible
            .iter()
            .copied()
            .find(|&slot| {
                let fh = self.focus_handle_for_slot(slot, cx);
                fh.is_focused(window) || fh.contains_focused(window, cx)
            })
            .or(self.last_focused_slot);
        if let Some(target) = next_pane_slot(&visible, current, reverse) {
            let fh = self.focus_handle_for_slot(target, cx);
            window.focus(&fh, cx);
            self.last_focused_slot = Some(target);
            cx.notify();
        }
    }

    /// Open dialogs trap Tab/Enter/Escape and open popup menus take arrow keys, Home, End,
    /// Enter, Left and Right before anything else in the window sees them.
    fn on_capture_key_down(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.overlay_host.update(cx, |overlay, cx| {
            overlay.handle_dialog_key(&ev.keystroke, window, cx)
        }) {
            cx.stop_propagation();
            return;
        }
        if self.state.read(cx).open_menu.is_none() {
            return;
        }
        if self
            .overlay_host
            .update(cx, |overlay, cx| overlay.handle_menu_key(&ev.keystroke, cx))
        {
            cx.stop_propagation();
        }
    }

    /// Whether the keys belong to the AI Chat pane: the user clicked or tabbed into it.
    fn chat_has_keys(&self, window: &Window, cx: &App) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.visible_chats(cx).into_iter().any(|id| {
                let view = self.chat(id).and_then(|chat| chat.view.as_ref());
                view.is_some_and(|view| view.read(cx).pane_focus().contains_focused(window, cx))
            })
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (window, cx);
            false
        }
    }

    fn on_key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // The keys of the chat stay there: here only tabs and windows still answer. Nothing else
        // behind the chat (list, PDF, undo history) may react.
        if self.chat_has_keys(window, cx) {
            let handled = self
                .state
                .update(cx, |st, cx| st.handle_tab_and_window_key(&ev.keystroke, cx));
            if handled == GlobalKey::Handled {
                cx.stop_propagation();
            }
            return;
        }
        // Window-level shortcuts: tabs (Ctrl+Tab, Ctrl+W, Ctrl+1 to 9), the quick search box and
        // adding an item.
        match self
            .state
            .update(cx, |st, cx| st.handle_global_key(&ev.keystroke, cx))
        {
            GlobalKey::Handled => {
                cx.stop_propagation();
                return;
            }
            GlobalKey::FocusSearch => {
                self.items_pane
                    .update(cx, |pane, cx| pane.focus_search(window, cx));
                cx.stop_propagation();
                return;
            }
            GlobalKey::Ignored => {}
        }
        if let Some(reverse) = zn_ui_theme::is_tab_key(&ev.keystroke) {
            let text_input_focused = window
                .context_stack()
                .iter()
                .any(|c| c.contains("RichText"));
            if !text_input_focused {
                if reverse {
                    window.focus_prev(cx);
                } else {
                    window.focus_next(cx);
                }
                cx.stop_propagation();
                return;
            }
        }
        let (next_pane, previous_pane, undo_layout) = {
            let shortcuts = &self.state.read(cx).shortcuts;
            (
                shortcuts.matches("nav.next_pane", &ev.keystroke),
                shortcuts.matches("nav.previous_pane", &ev.keystroke),
                shortcuts.matches("layout.undo", &ev.keystroke),
            )
        };
        if next_pane || previous_pane {
            self.cycle_pane_focus(previous_pane, window, cx);
            cx.stop_propagation();
            return;
        }
        if undo_layout && self.dock_layout.edit_mode && self.dock_layout.can_undo() {
            self.undo_layout(cx);
            cx.stop_propagation();
            return;
        }
        let m = &ev.keystroke.modifiers;
        let typing = zn_ui_theme::is_typing(window);
        let has_accel = (m.control || m.platform) && !m.alt && !m.function;
        let is_global_undo = has_accel && !m.shift && ev.keystroke.key.eq_ignore_ascii_case("z");
        let is_global_redo = has_accel
            && ((!m.shift && ev.keystroke.key.eq_ignore_ascii_case("y"))
                || (m.shift && ev.keystroke.key.eq_ignore_ascii_case("z")));
        if is_global_undo || is_global_redo {
            let has_overlay = {
                let st = self.state.read(cx);
                st.open_dialog.is_some()
                    || st.open_menu.is_some()
                    || st.tabs_switcher_open
                    || st.pending_group_attachment_confirm.is_some()
            };
            if !has_overlay && !typing {
                let handled = self.state.update(cx, |st, cx| {
                    if is_global_undo {
                        st.undo(cx)
                    } else {
                        st.redo(cx)
                    }
                });
                if handled {
                    cx.stop_propagation();
                    return;
                }
            }
        }
        let active_tab = {
            let st = self.state.read(cx);
            if st.open_dialog.is_some()
                || st.open_menu.is_some()
                || st.tabs_switcher_open
                || st.pending_group_attachment_confirm.is_some()
            {
                return;
            }
            st.active_tab.clone()
        };
        let handled = match &active_tab {
            ActiveTab::Library => {
                !typing
                    && self
                        .items_pane
                        .update(cx, |pane, cx| pane.handle_library_key(&ev.keystroke, cx))
            }
            // A text box outside the document keeps the keys that type and move in it.
            ActiveTab::Reader(_)
                if typing && !(m.control || m.platform || ev.keystroke.key == "f3") =>
            {
                false
            }
            ActiveTab::Reader(id) => {
                if let Some(reader) = self.reader_views.get(id).cloned() {
                    reader.update(cx, |r, cx| r.handle_window_key_down(ev, window, cx))
                } else if let Some(image) = self.image_views.get(id).cloned() {
                    image.update(cx, |v, cx| v.on_key(ev, cx))
                } else {
                    false
                }
            }
            _ => false,
        };
        if handled {
            cx.stop_propagation();
        }
    }

    /// The element with the keyboard left the window (a closed dialog, tab or pane): give it
    /// back, or no shortcut would arrive until the next click.
    fn restore_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // After this update: an element focused just now counts once it has been drawn.
        cx.defer_in(window, |this, window, cx| {
            if this.focus_handle.contains_focused(window, cx) {
                return;
            }
            let list = match &this.state.read(cx).active_tab {
                ActiveTab::Library => Some(&this.items_pane),
                ActiveTab::NewTab(id) => this.new_tab_views.get(id),
                _ => None,
            };
            let target = list.map_or_else(|| this.focus_handle.clone(), |list| list.read(cx).focus_handle(cx));
            window.focus(&target, cx);
        });
    }

    fn apply_preset_effect(&mut self, effect: PresetPaneEffect, cx: &mut Context<Self>) {
        self.state.update(cx, |s, cx| {
            if let Some(left) = effect.left_open {
                s.left_open = left;
            }
            if let Some(right) = effect.right_open {
                s.right_open = right;
            }
            if let Some(sw) = effect.sidebar_width {
                s.sidebar_width = sw;
            }
            if let Some(iw) = effect.itempane_width {
                s.itempane_width = iw;
            }
            // Customising the layout (a preset or the reset) also puts every item pane section
            // back into the item pane, in the default order.
            s.item_section_order = ItemSection::DEFAULT_ORDER.to_vec();
            s.save_prefs_now();
            cx.notify();
        });
        self.sync_section_state(cx);
    }

    fn handle_pane_drop(
        &mut self,
        dragged: PaneSlot,
        target: DockDropTarget,
        cx: &mut Context<Self>,
    ) {
        self.dragging_pane = None;
        self.state.update(cx, |s, _| s.dragging_section = None);
        if self.dock_layout.apply_drop(dragged, target) {
            self.sync_section_state(cx);
            let label = dragged.label_tr();
            self.state.update(cx, |s, cx| {
                let undo = s.shortcuts.display("layout.undo");
                s.toast(
                    zn_i18n::tf(
                        zn_i18n::MsgId::AppToastMovedPane,
                        &[
                            ("label", zn_i18n::Arg::Text(label.as_ref())),
                            ("undo", zn_i18n::Arg::Ltr(&undo)),
                        ],
                    ),
                    None,
                    ToastKind::Info,
                    cx,
                );
            });
            cx.notify();
        }
    }

    fn undo_layout(&mut self, cx: &mut Context<Self>) {
        if self.dock_layout.undo() {
            self.sync_section_state(cx);
            cx.notify();
        }
    }

    fn move_pane_left(&mut self, slot: PaneSlot, cx: &mut Context<Self>) {
        if self.dock_layout.move_left(slot) {
            let label = slot.label_tr();
            self.state.update(cx, |s, cx| {
                let undo = s.shortcuts.display("layout.undo");
                s.toast(
                    zn_i18n::tf(
                        zn_i18n::MsgId::AppToastMovedPane,
                        &[
                            ("label", zn_i18n::Arg::Text(label.as_ref())),
                            ("undo", zn_i18n::Arg::Ltr(&undo)),
                        ],
                    ),
                    None,
                    ToastKind::Info,
                    cx,
                );
            });
            cx.notify();
        }
    }

    fn move_pane_right(&mut self, slot: PaneSlot, cx: &mut Context<Self>) {
        if self.dock_layout.move_right(slot) {
            let label = slot.label_tr();
            self.state.update(cx, |s, cx| {
                let undo = s.shortcuts.display("layout.undo");
                s.toast(
                    zn_i18n::tf(
                        zn_i18n::MsgId::AppToastMovedPane,
                        &[
                            ("label", zn_i18n::Arg::Text(label.as_ref())),
                            ("undo", zn_i18n::Arg::Ltr(&undo)),
                        ],
                    ),
                    None,
                    ToastKind::Info,
                    cx,
                );
            });
            cx.notify();
        }
    }

    fn set_pane_visible(&mut self, slot: PaneSlot, visible: bool, cx: &mut Context<Self>) {
        if slot.is_required() {
            return;
        }
        if let PaneSlot::Section(section) = slot {
            // Closing a section's panel puts the section back into the item pane.
            if !visible && self.dock_layout.return_section(section) {
                self.sync_section_state(cx);
            }
            return;
        }
        self.state.update(cx, |s, cx| {
            match slot {
                PaneSlot::Sidebar => s.left_open = visible,
                PaneSlot::Inspector => s.right_open = visible,
                PaneSlot::ItemList | PaneSlot::Section(_) => {}
            }
            s.save_prefs_now();
            cx.notify();
        });
    }

    fn toggle_layout_edit(&mut self, cx: &mut Context<Self>) {
        self.dock_layout.edit_mode = !self.dock_layout.edit_mode;
        self.dragging_pane = None;
        if self.dock_layout.edit_mode {
            self.state.update(cx, |s, cx| {
                s.active_tab = ActiveTab::Library;
                cx.notify();
            });
        }
        self.sync_section_state(cx);
        cx.notify();
    }

    fn on_open_settings(&mut self, _: &OpenSettings, _: &mut Window, cx: &mut Context<Self>) {
        self.state.update(cx, |s, cx| s.open_settings(None, cx));
    }

    fn on_toggle_sidebar(&mut self, _: &ToggleSidebar, _: &mut Window, cx: &mut Context<Self>) {
        self.state.update(cx, |s, cx| {
            s.left_open = !s.left_open;
            s.save_prefs_now();
            cx.notify();
        });
    }

    fn on_toggle_item_pane(&mut self, _: &ToggleItemPane, _: &mut Window, cx: &mut Context<Self>) {
        self.state.update(cx, |s, cx| {
            s.right_open = !s.right_open;
            s.save_prefs_now();
            cx.notify();
        });
    }

    fn on_toggle_chat_sidebar(
        &mut self,
        _: &ToggleChatSidebar,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        #[cfg(not(target_arch = "wasm32"))]
        self.toggle_chat_sidebar(cx);
        #[cfg(target_arch = "wasm32")]
        let _ = cx;
    }

    fn on_toggle_menubar(&mut self, _: &ToggleMenubar, _: &mut Window, cx: &mut Context<Self>) {
        self.state.update(cx, |s, cx| {
            s.show_menubar = !s.show_menubar;
            s.save_prefs_now();
            cx.notify();
        });
    }

    fn on_toggle_layout_edit(
        &mut self,
        _: &ToggleLayoutEdit,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_layout_edit(cx);
    }

    fn on_open_shortcut_help(
        &mut self,
        _: &OpenShortcutHelp,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.state.update(cx, |s, cx| {
            s.open_dialog = Some(ActiveDialog::ShortcutHelp);
            cx.notify();
        });
    }

    fn on_sync_now(&mut self, _: &SyncNow, _: &mut Window, cx: &mut Context<Self>) {
        self.state.update(cx, |s, cx| {
            s.run_menu_action(MenuAction::SyncNow, cx);
        });
    }

    fn on_open_sync_status(&mut self, _: &OpenSyncStatus, _: &mut Window, cx: &mut Context<Self>) {
        self.state.update(cx, |s, cx| {
            s.open_dialog = Some(ActiveDialog::SyncStatus);
            cx.notify();
        });
    }

    fn on_focus_sidebar(&mut self, _: &FocusSidebar, window: &mut Window, cx: &mut Context<Self>) {
        self.state.update(cx, |s, cx| {
            let library_shown = match &s.tab_split {
                Some(split) => {
                    split.primary == ActiveTab::Library || split.secondary == ActiveTab::Library
                }
                None => s.active_tab == ActiveTab::Library,
            };
            if !library_shown {
                let tab = s.active_library_tab_id.clone();
                s.activate_library_tab(tab.as_deref(), cx);
            }
            if !s.left_open {
                s.left_open = true;
                s.save_prefs_now();
                cx.notify();
            }
        });
        // A narrow window shows one side pane at a time: make it this one, and do not let the
        // next frame read the change above as a second toggle.
        if self.last_viewport_narrow {
            self.narrow_open_pane = Some(PaneSlot::Sidebar);
            self.last_observed_left_open = true;
        }
        let handle = self.focus_handle_for_slot(PaneSlot::Sidebar, cx);
        window.focus(&handle, cx);
        cx.notify();
    }

    fn on_new_note(&mut self, _: &NewNote, _: &mut Window, cx: &mut Context<Self>) {
        self.state.update(cx, |s, cx| {
            s.create_and_open_note_tab(None, None, cx);
        });
    }

    fn on_import_library(&mut self, _: &ImportLibrary, _: &mut Window, cx: &mut Context<Self>) {
        self.state.update(cx, |s, cx| {
            s.run_menu_action(MenuAction::OpenImportDialog, cx);
        });
    }

    fn on_import_clipboard(&mut self, _: &ImportClipboard, _: &mut Window, cx: &mut Context<Self>) {
        self.state.update(cx, |s, cx| {
            s.import_from_clipboard(cx);
        });
    }

    fn on_dismiss_overlay(&mut self, _: &DismissOverlay, _: &mut Window, cx: &mut Context<Self>) {
        #[cfg(not(target_arch = "wasm32"))]
        if self.state.update(cx, |st, cx| st.dismiss_plugin_ui(cx)) {
            return;
        }
        let closed_overlay = dismiss_overlay(&self.state, &self.overlay_host, cx);
        if !closed_overlay && self.dock_layout.edit_mode {
            self.dock_layout.edit_mode = false;
            self.sync_section_state(cx);
            self.dragging_pane = None;
            cx.notify();
            return;
        }
        if !closed_overlay {
            // Nothing app-wide to close: let Esc reach the focused view (a search box clears or
            // closes, the reader closes Find). This binding outranks every other Esc binding.
            cx.propagate();
        }
    }

    fn start_split_drag(
        &mut self,
        target: DragTarget,
        sign: f32,
        ev: &MouseDownEvent,
        cx: &mut Context<Self>,
    ) {
        let (chosen_w, start_w) = {
            let st = self.state.read(cx);
            match target {
                DragTarget::Sidebar => (st.sidebar_width, st.sidebar_width.min(self.widest_sidebar)),
                DragTarget::Inspector => (st.itempane_width, st.itempane_width.min(self.widest_item_pane)),
                #[cfg(not(target_arch = "wasm32"))]
                DragTarget::ChatSidebar => (self.chat_sidebar.width, self.chat_sidebar.width),
            }
        };
        self.drag_split = Some(DragSplit::LibraryColumn {
            target,
            sign,
            start_x: f32::from(ev.position.x),
            start_w,
            chosen_w,
        });
        cx.notify();
    }

    fn start_tab_split_drag(
        &mut self,
        orientation: SplitTabOrientation,
        start_ratio: f32,
        span: f32,
        ev: &MouseDownEvent,
        cx: &mut Context<Self>,
    ) {
        if ev.click_count >= 2 {
            self.state.update(cx, |s, cx| s.set_split_ratio(0.5, cx));
            return;
        }
        let start_pos = match orientation {
            SplitTabOrientation::Vertical => f32::from(ev.position.x),
            SplitTabOrientation::Horizontal => f32::from(ev.position.y),
        };
        self.drag_split = Some(DragSplit::TabSplit {
            orientation,
            start_pos,
            start_ratio,
            span: span.max(1.0),
        });
        cx.notify();
    }

    fn on_drag_move(&mut self, ev: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.drag_split else {
            return;
        };
        match drag {
            DragSplit::LibraryColumn {
                target,
                sign,
                start_x,
                start_w,
                chosen_w,
            } => {
                let dx = (f32::from(ev.position.x) - start_x) * sign;
                match target {
                    DragTarget::Sidebar => {
                        let next = (start_w + dx).clamp(SIDEBAR_MIN_W, self.widest_sidebar);
                        let next = chosen_width(chosen_w, dx, next, self.widest_sidebar);
                        self.state.update(cx, |s, cx| {
                            if (s.sidebar_width - next).abs() > 0.1 {
                                s.sidebar_width = next;
                                cx.notify();
                            }
                        });
                    }
                    DragTarget::Inspector => {
                        let next = (start_w + dx).clamp(ITEM_PANE_MIN_W, self.widest_item_pane);
                        let next = chosen_width(chosen_w, dx, next, self.widest_item_pane);
                        self.state.update(cx, |s, cx| {
                            if (s.itempane_width - next).abs() > 0.1 {
                                s.itempane_width = next;
                                cx.notify();
                            }
                        });
                    }
                    #[cfg(not(target_arch = "wasm32"))]
                    DragTarget::ChatSidebar => {
                        let next = chat_sidebar::clamp_chat_sidebar_width(start_w + dx);
                        if (self.chat_sidebar.width - next).abs() > 0.1 {
                            self.chat_sidebar.width = next;
                            cx.notify();
                        }
                    }
                }
            }
            DragSplit::TabSplit {
                orientation,
                start_pos,
                start_ratio,
                span,
            } => {
                let cur = match orientation {
                    SplitTabOrientation::Vertical => f32::from(ev.position.x),
                    SplitTabOrientation::Horizontal => f32::from(ev.position.y),
                };
                let next_ratio = start_ratio + (cur - start_pos) / span;
                self.state.update(cx, |s, cx| {
                    s.set_split_ratio(next_ratio, cx);
                });
            }
        }
    }

    fn on_drag_end(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(drag) = self.drag_split.take() {
            let save_layout_prefs = match drag {
                #[cfg(not(target_arch = "wasm32"))]
                DragSplit::LibraryColumn {
                    target: DragTarget::ChatSidebar,
                    ..
                } => false,
                DragSplit::LibraryColumn { .. } => true,
                DragSplit::TabSplit { .. } => false,
            };
            if save_layout_prefs {
                self.state.update(cx, |s, _cx| s.save_prefs_now());
            }
            cx.notify();
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn open_bib_file_picker(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(zn_ui_theme::tr(zn_i18n::MsgId::AppSelectBibFile)),
        });
        cx.spawn(
            async move |this: gpui::WeakEntity<Self>, cx: &mut gpui::AsyncApp| {
                if let Ok(Ok(Some(paths))) = rx.await
                    && let Some(path) = paths.into_iter().next()
                {
                    let _ = this.update(cx, |this, cx| {
                        let is_bib = path
                            .extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(|e| e.eq_ignore_ascii_case("bib"));
                        if !is_bib {
                            let path_str = path.display().to_string();
                            this.state.update(cx, |st, cx| {
                                st.toast(
                                    zn_ui_theme::tr(zn_i18n::MsgId::AppToastNotBibTitle),
                                    Some(zn_i18n::tf(
                                        zn_i18n::MsgId::AppToastNotBibDesc,
                                        &[("path", zn_i18n::Arg::Ltr(&path_str))],
                                    )),
                                    ToastKind::Error,
                                    cx,
                                );
                            });
                            return;
                        }
                        this.state.update(cx, |st, cx| {
                            let _ = st.open_bib_file(&path, cx);
                        });
                    });
                }
            },
        )
        .detach();
    }

    fn render_standalone_bib_banner(
        &self,
        status: &StandaloneBibStatus,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let bar_bg = mix_hsla(theme.primary, 0.07, theme.card);
        let dot_color = if status.dirty {
            theme.warning
        } else {
            theme.success_foreground
        };
        let save_variant = if status.dirty {
            ButtonVariant::Primary
        } else {
            ButtonVariant::Outline
        };

        div()
            .id("standalone-bib-banner")
            .flex()
            .flex_none()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(10.))
            .h(px(34.))
            .w_full()
            .px(px(12.))
            .bg(bar_bg)
            .border_b_1()
            .border_color(with_alpha(theme.primary, 0.22))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_none()
                            .rounded(px(theme.radius_sm))
                            .border_1()
                            .border_color(with_alpha(theme.primary, 0.28))
                            .bg(with_alpha(theme.primary, 0.14))
                            .px(px(6.))
                            .py(px(1.))
                            .text_size(px(10.5 * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.primary_deep)
                            .child(".bib"),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_size(px(12.5 * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(status.file_name.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(5.))
                            .child(div().size(px(6.)).rounded_full().bg(dot_color))
                            .child(
                                div()
                                    .text_size(px(11.5 * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .whitespace_nowrap()
                                    .child(status.last_status.clone()),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        button(
                            "standalone-bib-save-btn",
                            zn_ui_theme::tr(zn_i18n::MsgId::CommonSave),
                            Some("save"),
                            save_variant,
                            24.,
                            theme,
                        )
                        .on_click(cx.listener(
                            |this, _: &ClickEvent, _w, cx| {
                                this.state.update(cx, |s, cx| s.save_standalone_bib_now(cx));
                            },
                        )),
                    )
                    .child(
                        button(
                            "standalone-bib-close-btn",
                            zn_ui_theme::tr(zn_i18n::MsgId::AppReturnToLibrary),
                            Some("arrow-left"),
                            ButtonVariant::Outline,
                            24.,
                            theme,
                        )
                        .on_click(cx.listener(
                            |this, _: &ClickEvent, _w, cx| {
                                this.state.update(cx, |s, cx| {
                                    let _ = s.close_bib_file(cx);
                                });
                            },
                        )),
                    ),
            )
    }

    fn render_layout_edit_bar(
        &self,
        left_open: bool,
        right_open: bool,
        itempane_w: f32,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let active_preset = self
            .dock_layout
            .active_preset(left_open, right_open, itempane_w);
        let can_undo = self.dock_layout.can_undo();
        let pill_hover = with_alpha(theme.foreground, 0.06);
        let active_pill_bg = theme.primary;
        let active_pill_fg = theme.primary_foreground;
        let chip_bg = theme.card;
        let bar_bg = mix_hsla(theme.primary, 0.08, theme.card);
        let btn_hover = with_alpha(theme.foreground, 0.08);
        let done_hover = with_alpha(theme.primary, 0.88);

        let mut presets_row = div().flex().flex_wrap().items_center().gap(px(4.));

        for &preset in PaneLayoutPreset::ALL {
            let is_active = active_preset == Some(preset);
            let id: SharedString = format!("layout-preset-{}", preset.id()).into();
            presets_row = presets_row.child(
                div()
                    .id(id)
                    .flex()
                    .flex_none()
                    .h(px(24.))
                    .items_center()
                    .rounded_full()
                    .border_1()
                    .border_color(if is_active {
                        theme.primary
                    } else {
                        theme.border
                    })
                    .bg(if is_active { active_pill_bg } else { chip_bg })
                    .px(px(9.))
                    .cursor_pointer()
                    .when(!is_active, |d| d.hover(move |s| s.bg(pill_hover)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _w, cx| {
                        let effect = this.dock_layout.apply_preset(preset);
                        this.apply_preset_effect(effect, cx);
                    }))
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(if is_active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(if is_active {
                                active_pill_fg
                            } else {
                                theme.foreground
                            })
                            .whitespace_nowrap()
                            .child(preset.label_tr()),
                    ),
            );
        }

        // Hidden pane restore pills so users can easily bring back hidden panes while editing.
        let mut hidden_row = div().flex().flex_none().items_center().gap(px(4.));
        let mut has_hidden = false;
        for &slot in &PaneSlot::DEFAULT_ORDER {
            if !DockLayoutState::is_slot_visible(slot, left_open, right_open) {
                has_hidden = true;
                let id: SharedString = format!("layout-restore-{}", slot.id()).into();
                hidden_row = hidden_row.child(
                    div()
                        .id(id)
                        .flex()
                        .flex_none()
                        .h(px(24.))
                        .items_center()
                        .gap(px(4.))
                        .rounded_full()
                        .border_1()
                        .border_color(with_alpha(theme.primary, 0.30))
                        .bg(with_alpha(theme.primary, 0.12))
                        .px(px(9.))
                        .cursor_pointer()
                        .hover(move |s| s.bg(with_alpha(theme.primary, 0.20)))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _w, cx| {
                            this.set_pane_visible(slot, true, cx);
                        }))
                        .child(icon(slot.icon(), 11., theme.primary_deep))
                        .child(
                            div()
                                .text_size(px(11.5 * theme.scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.primary_deep)
                                .whitespace_nowrap()
                                .child(zn_ui_theme::tf(
                                    MsgId::AppLayoutShowSlot,
                                    &[("slot", zn_i18n::Arg::Text(slot.label_tr().as_ref()))],
                                )),
                        ),
                );
            }
        }

        div()
            .flex()
            .flex_none()
            .w_full()
            .px(px(12.))
            .pt(px(10.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .gap(px(7.))
                    .rounded(px(theme.radius_lg))
                    .border_1()
                    .border_color(with_alpha(theme.primary, 0.28))
                    .bg(bar_bg)
                    .px(px(12.))
                    .py(px(8.))
                    .shadow(theme.sm_shadow())
                    // Row 1: Instruction banner + Undo / Reset / Done
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(
                                div()
                                    .flex()
                                    .flex_1()
                                    .min_w_0()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(icon("layout-dashboard", 15., theme.primary_deep))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .text_size(px(12.5 * theme.scale))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme.primary_deep)
                                            .child(tr(MsgId::AppLayoutEditingBanner)),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_none()
                                    .items_center()
                                    .gap(px(6.))
                                    .when(can_undo, |row| {
                                        row.child(
                                            div()
                                                .id("layout-undo-btn")
                                                .flex()
                                                .h(px(26.))
                                                .items_center()
                                                .gap(px(4.))
                                                .rounded(px(theme.radius_md))
                                                .border_1()
                                                .border_color(with_alpha(theme.primary, 0.35))
                                                .bg(theme.card)
                                                .px(px(10.))
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(btn_hover))
                                                .on_click(cx.listener(
                                                    |this, _: &ClickEvent, _w, cx| {
                                                        this.undo_layout(cx);
                                                    },
                                                ))
                                                .child(
                                                    div()
                                                        .text_size(px(11.5 * theme.scale))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(theme.primary_deep)
                                                        .whitespace_nowrap()
                                                        .child(tr(MsgId::AppLayoutUndo)),
                                                ),
                                        )
                                    })
                                    .child(
                                        div()
                                            .id("layout-reset-btn")
                                            .flex()
                                            .h(px(26.))
                                            .items_center()
                                            .rounded(px(theme.radius_md))
                                            .border_1()
                                            .border_color(theme.border)
                                            .bg(theme.card)
                                            .px(px(10.))
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(btn_hover))
                                            .on_click(cx.listener(
                                                |this, _: &ClickEvent, _w, cx| {
                                                    let eff = this.dock_layout.reset();
                                                    this.apply_preset_effect(eff, cx);
                                                },
                                            ))
                                            .child(
                                                div()
                                                    .text_size(px(11.5 * theme.scale))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(theme.foreground)
                                                    .whitespace_nowrap()
                                                    .child(tr(MsgId::CommonReset)),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id("layout-done-btn")
                                            .flex()
                                            .h(px(26.))
                                            .items_center()
                                            .rounded(px(theme.radius_md))
                                            .bg(theme.primary)
                                            .px(px(12.))
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(done_hover))
                                            .on_click(cx.listener(
                                                |this, _: &ClickEvent, _w, cx| {
                                                    this.dock_layout.edit_mode = false;
                                                    this.dragging_pane = None;
                                                    this.sync_section_state(cx);
                                                    cx.notify();
                                                },
                                            ))
                                            .child(
                                                div()
                                                    .text_size(px(11.5 * theme.scale))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(theme.primary_foreground)
                                                    .whitespace_nowrap()
                                                    .child(tr(MsgId::AppLayoutDone)),
                                            ),
                                    ),
                            ),
                    )
                    // Row 2: Preset pills + hidden pane restore pills
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .text_size(px(11. * theme.scale))
                                            .text_color(theme.muted_foreground)
                                            .whitespace_nowrap()
                                            .child(tr(MsgId::AppLayoutPresets)),
                                    )
                                    .child(presets_row),
                            )
                            .when(has_hidden, |row| row.child(hidden_row)),
                    ),
            )
    }

    fn render_pane_content(&self, slot: PaneSlot, window: &Window) -> impl IntoElement + use<> {
        match slot {
            PaneSlot::Sidebar => div()
                .flex()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .size_full()
                .child(pane_view(&self.sidebar, window))
                .into_any_element(),
            PaneSlot::ItemList => div()
                .flex()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .size_full()
                .child(pane_view(&self.items_pane, window))
                .into_any_element(),
            PaneSlot::Inspector => div()
                .flex()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .size_full()
                .track_focus(&self.inspector_focus_handle)
                .child(pane_view(&self.item_pane, window))
                .into_any_element(),
            PaneSlot::Section(section) => {
                let panel = div().flex().flex_1().min_h_0().min_w_0().size_full();
                match self.section_panes.get(&section) {
                    Some(view) => panel.child(pane_view(view, window)).into_any_element(),
                    None => panel.into_any_element(),
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_drop_zone_band(
        &self,
        id: SharedString,
        label: String,
        target: DockDropTarget,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let base_bg = with_alpha(theme.primary, 0.06);
        let base_border = with_alpha(theme.primary, 0.32);
        let hover_bg = with_alpha(theme.primary, 0.22);
        let hover_border = theme.primary;
        let badge_bg = with_alpha(theme.primary, 0.90);
        let badge_fg = theme.primary_foreground;

        div()
            .id(id)
            .flex()
            .size_full()
            .items_center()
            .justify_center()
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(base_border)
            .bg(base_bg)
            .overflow_hidden()
            .drag_over::<DragPanePayload>(move |style, _payload, _window, _cx| {
                style.bg(hover_bg).border_2().border_color(hover_border)
            })
            .on_drop::<DragPanePayload>(cx.listener(
                move |this, payload: &DragPanePayload, _window, cx| {
                    this.handle_pane_drop(payload.slot, target, cx);
                },
            ))
            // Item pane sections are dragged with their own payload.
            .drag_over::<DragSectionPayload>(move |style, _payload, _window, _cx| {
                style.bg(hover_bg).border_2().border_color(hover_border)
            })
            .on_drop::<DragSectionPayload>(cx.listener(
                move |this, payload: &DragSectionPayload, _window, cx| {
                    this.handle_pane_drop(PaneSlot::Section(payload.section), target, cx);
                },
            ))
            .child(
                div()
                    .rounded(px(theme.radius_md))
                    .bg(badge_bg)
                    .px(px(8.))
                    .py(px(3.))
                    .shadow(theme.sm_shadow())
                    .child(
                        div()
                            .text_size(px(11. * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(badge_fg)
                            .whitespace_nowrap()
                            .child(label),
                    ),
            )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_pane_stack(
        &self,
        col_idx: usize,
        stack_idx: usize,
        stack: &PaneStack,
        visible_panes: &[PaneSlot],
        active_slot: PaneSlot,
        edit_mode: bool,
        dragging_pane: Option<PaneSlot>,
        theme: &ThemeTokens,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let show_edit_header = edit_mode;
        let show_normal_tabs = !edit_mode && visible_panes.len() >= 2;
        let is_being_dragged = dragging_pane == Some(active_slot);
        let edit_outline = with_alpha(theme.primary, 0.38);
        let header_bg = mix_hsla(theme.primary, 0.08, theme.card);
        let tab_hover = with_alpha(theme.foreground, 0.06);
        let btn_hover = with_alpha(theme.foreground, 0.08);
        let app_weak = cx.entity().downgrade();

        let alone_in_col = self
            .dock_layout
            .columns
            .get(col_idx)
            .is_some_and(|c| c.len() == 1 && c[0].panes.len() == 1);
        let can_move_left = !alone_in_col || col_idx > 0;
        let can_move_right = !alone_in_col || col_idx + 1 < self.dock_layout.columns.len();

        let header_el = if show_edit_header {
            let mut left_strip = div()
                .flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .items_center()
                .gap(px(4.));

            if visible_panes.len() == 1 {
                let slot = active_slot;
                let weak_drag = app_weak.clone();
                left_strip = left_strip.child(
                    pane_drag_source(
                        div()
                            .id(SharedString::from(format!(
                                "pane-drag-hdr-{col_idx}-{stack_idx}-{}",
                                slot.id()
                            )))
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .items_center()
                            .gap(px(5.))
                            .rounded(px(theme.radius_md))
                            .px(px(6.))
                            .cursor(CursorStyle::OpenHand)
                            .hover(move |s| s.bg(tab_hover)),
                        slot,
                        weak_drag,
                    )
                    .child(icon("grip-vertical", 14., theme.primary_deep))
                    .child(icon(slot.icon(), 12.5, theme.primary_deep))
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_size(px(12. * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(slot.label_tr()),
                    ),
                );
            } else {
                for &tab_slot in visible_panes {
                    let is_active = tab_slot == active_slot;
                    let weak_drag = app_weak.clone();
                    left_strip = left_strip.child(
                        pane_drag_source(
                            div()
                                .id(SharedString::from(format!(
                                    "pane-edit-tab-{col_idx}-{stack_idx}-{}",
                                    tab_slot.id()
                                )))
                                .flex()
                                .flex_none()
                                .h(px(24.))
                                .items_center()
                                .gap(px(4.))
                                .rounded(px(theme.radius_sm))
                                .px(px(7.))
                                .cursor(CursorStyle::OpenHand)
                                .when(is_active, |d| {
                                    d.bg(theme.card).border_b_2().border_color(theme.primary)
                                })
                                .when(!is_active, |d| d.hover(move |s| s.bg(tab_hover)))
                                .on_click(cx.listener(move |this, _: &ClickEvent, _w, cx| {
                                    if this
                                        .dock_layout
                                        .activate_stack_tab(col_idx, stack_idx, tab_slot)
                                    {
                                        cx.notify();
                                    }
                                })),
                            tab_slot,
                            weak_drag,
                        )
                        .child(icon(
                            "grip-vertical",
                            12.,
                            if is_active {
                                theme.primary_deep
                            } else {
                                theme.muted_foreground
                            },
                        ))
                        .child(icon(
                            tab_slot.icon(),
                            12.,
                            if is_active {
                                theme.primary_deep
                            } else {
                                theme.muted_foreground
                            },
                        ))
                        .child(
                            div()
                                .text_size(px(11.5 * theme.scale))
                                .font_weight(if is_active {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .text_color(if is_active {
                                    theme.foreground
                                } else {
                                    theme.muted_foreground
                                })
                                .whitespace_nowrap()
                                .child(tab_slot.label_tr()),
                        ),
                    );
                }
            }

            let mut quick_actions = div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(2.))
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "pane-hdr-left-{col_idx}-{stack_idx}"
                        )))
                        .flex()
                        .size(px(20.))
                        .items_center()
                        .justify_center()
                        .rounded(px(theme.radius_sm))
                        .when(can_move_left, |d| {
                            d.cursor_pointer().hover(move |s| s.bg(btn_hover)).on_click(
                                cx.listener(move |this, _: &ClickEvent, _w, cx| {
                                    this.move_pane_left(active_slot, cx);
                                }),
                            )
                        })
                        .when(!can_move_left, |d| d.opacity(0.30))
                        .child(
                            div()
                                .text_size(px(11.5 * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .child("←"),
                        ),
                )
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "pane-hdr-right-{col_idx}-{stack_idx}"
                        )))
                        .debug_selector(move || format!("pane-hdr-right-{col_idx}-{stack_idx}"))
                        .flex()
                        .size(px(20.))
                        .items_center()
                        .justify_center()
                        .rounded(px(theme.radius_sm))
                        .when(can_move_right, |d| {
                            d.cursor_pointer().hover(move |s| s.bg(btn_hover)).on_click(
                                cx.listener(move |this, _: &ClickEvent, _w, cx| {
                                    this.move_pane_right(active_slot, cx);
                                }),
                            )
                        })
                        .when(!can_move_right, |d| d.opacity(0.30))
                        .child(
                            div()
                                .text_size(px(11.5 * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .child("→"),
                        ),
                );

            if !active_slot.is_required() {
                quick_actions = quick_actions.child(
                    div()
                        .id(SharedString::from(format!(
                            "pane-hdr-hide-{col_idx}-{stack_idx}-{}",
                            active_slot.id()
                        )))
                        .flex()
                        .h(px(20.))
                        .items_center()
                        .rounded(px(theme.radius_sm))
                        .px(px(6.))
                        .bg(with_alpha(theme.muted, 0.85))
                        .cursor_pointer()
                        .hover(move |s| s.bg(btn_hover))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _w, cx| {
                            this.set_pane_visible(active_slot, false, cx);
                        }))
                        .child(
                            div()
                                .text_size(px(10.5 * theme.scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.muted_foreground)
                                .whitespace_nowrap()
                                .child(zn_ui_theme::tr(
                                    if matches!(active_slot, PaneSlot::Section(_)) {
                                        zn_i18n::MsgId::AppPaneBackToItemPane
                                    } else {
                                        zn_i18n::MsgId::BulkHide
                                    },
                                )),
                        ),
                );
            }

            Some(
                div()
                    .flex()
                    .flex_none()
                    .h(px(32.))
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(px(4.))
                    .px(px(6.))
                    .bg(header_bg)
                    .border_b_1()
                    .border_color(with_alpha(theme.primary, 0.22))
                    .child(left_strip)
                    .child(quick_actions)
                    .into_any_element(),
            )
        } else if show_normal_tabs {
            let mut tab_strip = div()
                .flex()
                .flex_none()
                .h(px(28.))
                .w_full()
                .items_center()
                .gap(px(2.))
                .px(px(8.))
                .bg(with_alpha(theme.muted, 0.40))
                .border_b_1()
                .border_color(theme.border_soft);

            for &tab_slot in visible_panes {
                let is_active = tab_slot == active_slot;
                tab_strip = tab_strip.child(
                    div()
                        .id(SharedString::from(format!(
                            "pane-stack-tab-{col_idx}-{stack_idx}-{}",
                            tab_slot.id()
                        )))
                        .flex()
                        .flex_none()
                        .h_full()
                        .items_center()
                        .gap(px(5.))
                        .px(px(8.))
                        .border_b_2()
                        .border_color(if is_active {
                            theme.primary
                        } else {
                            rgba(0x00000000).into()
                        })
                        .cursor_pointer()
                        .when(!is_active, |d| d.hover(move |s| s.bg(tab_hover)))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _w, cx| {
                            if this
                                .dock_layout
                                .activate_stack_tab(col_idx, stack_idx, tab_slot)
                            {
                                cx.notify();
                            }
                        }))
                        .child(icon(
                            tab_slot.icon(),
                            12.,
                            if is_active {
                                theme.foreground
                            } else {
                                theme.muted_foreground
                            },
                        ))
                        .child(
                            div()
                                .text_size(px(12. * theme.scale))
                                .font_weight(if is_active {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(if is_active {
                                    theme.foreground
                                } else {
                                    theme.muted_foreground
                                })
                                .whitespace_nowrap()
                                .child(tab_slot.label_tr()),
                        ),
                );
            }

            Some(tab_strip.into_any_element())
        } else {
            None
        };

        // Visual drop-target bands overlay rendered only while actively dragging a pane in edit mode.
        let drop_overlay =
            if edit_mode {
                dragging_pane.and_then(|dragged| {
                    // A section dragged over the item pane is dropped on the item pane's own
                    // sections (to reorder them or put the section back), so no bands cover it.
                    if matches!(dragged, PaneSlot::Section(_))
                        && stack.active == PaneSlot::Inspector
                    {
                        return None;
                    }
                    let top_target = DockDropTarget::SplitAbove {
                        col: col_idx,
                        stack: stack_idx,
                    };
                    let bottom_target = DockDropTarget::SplitBelow {
                        col: col_idx,
                        stack: stack_idx,
                    };
                    let left_target = DockDropTarget::BeforeColumn(col_idx);
                    let right_target = DockDropTarget::AfterColumn(col_idx);
                    let center_target = DockDropTarget::StackTab {
                        col: col_idx,
                        stack: stack_idx,
                    };

                    let can_top = self.dock_layout.can_apply_drop(dragged, top_target);
                    let can_bottom = self.dock_layout.can_apply_drop(dragged, bottom_target);
                    let can_left = self.dock_layout.can_apply_drop(dragged, left_target);
                    let can_right = self.dock_layout.can_apply_drop(dragged, right_target);
                    let can_center = self.dock_layout.can_apply_drop(dragged, center_target);

                    if !(can_top || can_bottom || can_left || can_right || can_center) {
                        return None;
                    }

                    let active_label_ss = stack.active.label_tr();
                    let active_label = active_label_ss.as_ref();

                    let top_band = can_top.then(|| {
                        div().flex().flex_none().h(px(46.)).w_full().child(
                            self.render_drop_zone_band(
                                SharedString::from(format!("drop-top-{col_idx}-{stack_idx}")),
                                zn_ui_theme::tr_args(
                                    zn_i18n::MsgId::AppDockPlaceAbove,
                                    &[("label", active_label)],
                                )
                                .to_string(),
                                top_target,
                                theme,
                                cx,
                            ),
                        )
                    });

                    let bottom_band = can_bottom.then(|| {
                        div().flex().flex_none().h(px(46.)).w_full().child(
                            self.render_drop_zone_band(
                                SharedString::from(format!("drop-bottom-{col_idx}-{stack_idx}")),
                                zn_ui_theme::tr_args(
                                    zn_i18n::MsgId::AppDockPlaceBelow,
                                    &[("label", active_label)],
                                )
                                .to_string(),
                                bottom_target,
                                theme,
                                cx,
                            ),
                        )
                    });

                    let left_band = can_left.then(|| {
                        div().flex().flex_none().w(px(86.)).h_full().child(
                            self.render_drop_zone_band(
                                SharedString::from(format!("drop-left-{col_idx}-{stack_idx}")),
                                zn_ui_theme::tr(zn_i18n::MsgId::AppDockMoveLeft).to_string(),
                                left_target,
                                theme,
                                cx,
                            ),
                        )
                    });

                    let center_band = can_center.then(|| {
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(self.render_drop_zone_band(
                                SharedString::from(format!("drop-center-{col_idx}-{stack_idx}")),
                                zn_ui_theme::tr_args(
                                    zn_i18n::MsgId::AppDockStackAsTab,
                                    &[("label", active_label)],
                                )
                                .to_string(),
                                center_target,
                                theme,
                                cx,
                            ))
                    });

                    let right_band = can_right.then(|| {
                        div().flex().flex_none().w(px(86.)).h_full().child(
                            self.render_drop_zone_band(
                                SharedString::from(format!("drop-right-{col_idx}-{stack_idx}")),
                                zn_ui_theme::tr(zn_i18n::MsgId::AppDockMoveRight).to_string(),
                                right_target,
                                theme,
                                cx,
                            ),
                        )
                    });

                    let middle_row = div()
                        .flex()
                        .flex_row()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .gap(px(4.))
                        .when_some(left_band, |row, el| row.child(el))
                        .when_some(center_band, |row, el| row.child(el))
                        .when(!can_center, |row| row.child(div().flex_1().min_w_0()))
                        .when_some(right_band, |row, el| row.child(el));

                    Some(
                        div()
                            .absolute()
                            .inset_0()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .p(px(4.))
                            .bg(with_alpha(theme.canvas, 0.42))
                            .when_some(top_band, |ov, el| ov.child(el))
                            .child(middle_row)
                            .when_some(bottom_band, |ov, el| ov.child(el)),
                    )
                })
            } else {
                None
            };

        let is_framed = edit_mode || show_normal_tabs;
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .w_full()
            .overflow_hidden()
            .when(edit_mode, |d| {
                d.rounded(px(theme.radius_panel))
                    .border_1()
                    .border_color(edit_outline)
            })
            .when(!edit_mode && show_normal_tabs, |d| {
                d.rounded(px(theme.radius_panel))
                    .border_1()
                    .border_color(theme.border_soft)
                    .bg(theme.card)
            })
            .when(is_being_dragged, |d| d.opacity(0.55))
            .when_some(header_el, |d, hdr| d.child(hdr))
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .w_full()
                    .when(is_framed, |d| d.overflow_hidden())
                    .child(self.render_pane_content(active_slot, window))
                    .when_some(drop_overlay, |d, ov| d.child(ov)),
            )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_status_bar(
        &self,
        total_items: i64,
        selected_count: usize,
        services_connected: bool,
        viewport_w: f32,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let hover_bg = with_alpha(theme.foreground, 0.06);
        let edit_mode = self.dock_layout.edit_mode;
        let (unread, tray_open) = {
            let st = self.state.read(cx);
            (st.unread_notifications, st.notification_tray_open)
        };

        let eff_w = if viewport_w.is_finite() && viewport_w > 0.0 {
            viewport_w / theme.scale.max(0.75)
        } else {
            1280.0
        };
        let show_layout_label = eff_w >= 640.0;
        let syncs: Vec<SyncActivity> = self.state.read(cx).sync_activities().collect();
        // Two syncs at a time need more room.
        let show_sync_label = eff_w >= if syncs.len() > 1 { 760.0 } else { 560.0 };
        let show_conn_label = eff_w >= 560.0;
        let tight = eff_w < 500.0;

        let count_text = if selected_count > 0 {
            tp(
                MsgId::StatusItemsSelected,
                total_items,
                &[
                    ("total", Arg::Int(total_items)),
                    ("selected", Arg::Int(selected_count as i64)),
                ],
            )
        } else {
            tp(
                MsgId::StatusItemsCount,
                total_items,
                &[("total", Arg::Int(total_items))],
            )
        };

        let conn_dot_color = if services_connected {
            theme.success_foreground
        } else {
            with_alpha(theme.muted_foreground, 0.45)
        };
        // This is about the server on this computer only, not the network or sync.
        let (conn_label, conn_hint) = if services_connected {
            (
                tr(MsgId::StatusConnectorReady),
                tr(MsgId::StatusConnectorReadyHint),
            )
        } else {
            (
                tr(MsgId::StatusConnectorUnavailable),
                tr(MsgId::StatusConnectorUnavailableHint),
            )
        };

        let mut conn_pill = div()
            .id("status-connector-pill")
            .debug_selector(|| "status-connector-pill".into())
            .flex_row_dir(theme.dir)
            .h(px(18.))
            .items_center()
            .gap(px(5.))
            .rounded_full()
            .px(px(if show_conn_label { 7. } else { 5. }))
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .tooltip(move |_window, cx| cx.new(|_| StatusTooltip(conn_hint.clone())).into())
            .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| {
                this.state.update(cx, |s, cx| {
                    s.open_settings(Some("integrations"), cx);
                });
            }))
            .child(div().size(px(6.)).rounded_full().bg(conn_dot_color));
        if show_conn_label {
            conn_pill = conn_pill.child(
                div()
                    .text_size(px(11. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .whitespace_nowrap()
                    .child(conn_label),
            );
        }

        let update_pill = self
            .work_strip
            .percent()
            .filter(|_| show_conn_label)
            .map(|percent| {
                let update_hint = tr(MsgId::StatusUpdatingLibraryHint);
                div()
                    .id("status-library-update")
                    .debug_selector(|| "status-library-update".into())
                    .px(px(7.))
                    .text_size(px(11. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .whitespace_nowrap()
                    .tooltip(move |_window, cx| {
                        cx.new(|_| StatusTooltip(update_hint.clone())).into()
                    })
                    .child(tf(
                        MsgId::StatusUpdatingLibrary,
                        &[("percent", Arg::Int(i64::from(percent)))],
                    ))
            });

        // One for each sync, and only while it works or has a problem.
        let sync_pills: Vec<_> = syncs.into_iter().map(|sync| {
            let (state_label, sync_color) = match sync.state {
                SyncActivityState::Running { percent: Some(percent) } => (
                    tf(
                        MsgId::StatusSyncingPercent,
                        &[("percent", Arg::Int(i64::from(percent)))],
                    ),
                    theme.primary_deep,
                ),
                SyncActivityState::Running { percent: None } => {
                    (tr(MsgId::StatusSyncing), theme.primary_deep)
                }
                SyncActivityState::Offline => (tr(MsgId::StatusOffline), theme.muted_foreground),
                SyncActivityState::Failed => (tr(MsgId::StatusSyncError), theme.destructive),
            };
            let (id, symbol, name) = match sync.partner {
                SyncPartner::LocalZotero => {
                    ("status-sync-local-pill", "database", tr(MsgId::StatusLocalZotero))
                }
                SyncPartner::ZoteroOrg => {
                    let settings = self.state.read(cx).zotero_sync_account().settings;
                    let webdav = settings.file_storage == SyncFileStorage::WebDav
                        && !settings.webdav_url.is_empty();
                    let name = if webdav { "zotero.org / WebDAV" } else { "zotero.org" };
                    ("status-sync-pill", "cloud", name.into())
                }
            };
            let sync_label = tf(
                MsgId::StatusSyncNamed,
                &[("name", Arg::Text(&name)), ("state", Arg::Text(&state_label))],
            );
            let mut pill = div()
                .id(id)
                .debug_selector(move || id.into())
                .flex_row_dir(theme.dir)
                .h(px(18.))
                .items_center()
                .gap(px(4.))
                .rounded_full()
                .px(px(if show_sync_label { 7. } else { 5. }))
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| {
                    this.state.update(cx, |s, cx| {
                        s.open_dialog = Some(ActiveDialog::SyncStatus);
                        cx.notify();
                    });
                }))
                .child(icon(symbol, 11., sync_color));
            // Without room for the text, pointing at the symbol says which sync it is.
            let line = match sync.detail {
                Some(detail) => tf(
                    MsgId::StatusSyncNamed,
                    &[("name", Arg::Text(&name)), ("state", Arg::Text(&detail))],
                ),
                None => sync_label.clone(),
            };
            pill = pill.tooltip(move |_window, cx| cx.new(|_| StatusTooltip(line.clone())).into());
            if show_sync_label {
                let drawn = sync_label.clone();
                pill = pill.child(
                    div()
                        .debug_selector(move || format!("status-sync: {drawn}"))
                        .text_size(px(11. * theme.scale))
                        .text_color(sync_color)
                        .whitespace_nowrap()
                        .child(sync_label),
                );
            }
            pill
        }).collect();

        // The message of the search index can be closed while it goes on.
        let index_pill = self.state.read(cx).fulltext_index_percent().map(|percent| {
            let line = SharedString::from(self.state.read(cx).fulltext_index_status().unwrap_or_default());
            let pill = div()
                .id("status-index-pill")
                .debug_selector(|| "status-index-pill".into())
                .flex_row_dir(theme.dir)
                .h(px(18.))
                .items_center()
                .gap(px(4.))
                .rounded_full()
                .px(px(if show_sync_label { 7. } else { 5. }))
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .tooltip(move |_window, cx| cx.new(|_| StatusTooltip(line.clone())).into())
                .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| {
                    this.state.update(cx, |s, cx| s.open_settings(Some("files"), cx));
                }))
                .child(icon("search", 11., theme.primary_deep));
            pill.when(show_sync_label, |pill| {
                pill.child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .text_color(theme.primary_deep)
                        .whitespace_nowrap()
                        .child(tf(MsgId::StatusIndexingPercent, &[("percent", Arg::Int(percent as i64))])),
                )
            })
        });

        // Said here too, because the scan window is rarely open.
        let watch_pill = self
            .state
            .read(cx)
            .cite_watch_status
            .stopped
            .clone()
            .map(|why| {
                let why = gpui::SharedString::from(why);
                div()
                    .id("status-citations-stopped")
                    .debug_selector(|| "status-citations-stopped".into())
                    .flex()
                    .h(px(18.))
                    .items_center()
                    .rounded_full()
                    .px(px(7.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .tooltip(move |_window, cx| cx.new(|_| StatusTooltip(why.clone())).into())
                    .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| {
                        this.state.update(cx, |s, cx| s.open_document_scanner(cx));
                    }))
                    .text_size(px(11. * theme.scale))
                    .text_color(theme.destructive)
                    .whitespace_nowrap()
                    .child(tr(MsgId::StatusCitationsStopped))
            });

        let mut layout_btn = div()
            .id("status-customize-layout")
            .flex_row_dir(theme.dir)
            .h(px(18.))
            .items_center()
            .gap(px(4.))
            .rounded(px(theme.radius_sm))
            .px(px(if show_layout_label { 6. } else { 5. }))
            .cursor_pointer()
            .when(edit_mode, |d| d.bg(with_alpha(theme.primary, 0.14)))
            .when(!edit_mode, |d| d.hover(move |s| s.bg(hover_bg)))
            .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| {
                this.toggle_layout_edit(cx);
            }))
            .child(icon(
                "layout-dashboard",
                11.,
                if edit_mode {
                    theme.primary_deep
                } else {
                    theme.muted_foreground
                },
            ));
        if show_layout_label {
            layout_btn = layout_btn.child(
                div()
                    .text_size(px(11. * theme.scale))
                    .font_weight(if edit_mode {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(if edit_mode {
                        theme.primary_deep
                    } else {
                        theme.muted_foreground
                    })
                    .whitespace_nowrap()
                    .child(tr(MsgId::StatusCustomizeLayout)),
            );
        }

        #[cfg(not(target_arch = "wasm32"))]
        let chat_toggle_btn = if self.state.read(cx).ai_chat.enabled {
            let chat_open = self.chat_sidebar.open;
            let chat_hint = tr(MsgId::StatusAiChatHint);
            let mut btn = div()
                .id("status-chat-toggle")
                .debug_selector(|| "status-chat-toggle".into())
                .flex_row_dir(theme.dir)
                .h(px(18.))
                .items_center()
                .gap(px(4.))
                .rounded(px(theme.radius_sm))
                .px(px(if show_layout_label { 6. } else { 5. }))
                .cursor_pointer()
                .when(chat_open, |d| d.bg(with_alpha(theme.primary, 0.14)))
                .when(!chat_open, |d| d.hover(move |s| s.bg(hover_bg)))
                .tooltip(move |_window, cx| {
                    cx.new(|_| StatusTooltip(chat_hint.clone())).into()
                })
                .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| {
                    this.toggle_chat_sidebar(cx);
                }))
                .on_drop::<DragTabPayload>(cx.listener(|this, payload: &DragTabPayload, _w, cx| {
                    this.drop_chat_in_sidebar(payload, cx);
                }))
                .child(icon(
                    "message-square-sparkle",
                    11.,
                    if chat_open {
                        theme.primary_deep
                    } else {
                        theme.muted_foreground
                    },
                ));
            if show_layout_label {
                btn = btn.child(
                    div()
                        .text_size(px(11. * theme.scale))
                        .font_weight(if chat_open {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if chat_open {
                            theme.primary_deep
                        } else {
                            theme.muted_foreground
                        })
                        .whitespace_nowrap()
                        .child(tr(MsgId::StatusAiChat)),
                );
            }
            Some(btn)
        } else {
            None
        };
        #[cfg(target_arch = "wasm32")]
        let chat_toggle_btn: Option<gpui::AnyElement> = None;

        div()
            .id("zinc-status-bar")
            .debug_selector(|| "zinc-status-bar".into())
            .flex_row_dir(theme.dir)
            .flex_none()
            .h(px(24.))
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .items_center()
            .justify_between()
            .border_t_1()
            .border_color(theme.border_soft)
            .bg(with_alpha(theme.muted, 0.45))
            .px(px(if tight { 8. } else { 12. }))
            .gap(px(if tight { 6. } else { 10. }))
            // Start: item count & selection summary
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .overflow_hidden()
                    .truncate()
                    .text_start(theme.dir)
                    .text_size(px(11. * theme.scale))
                    .text_color(theme.muted_foreground)
                    // With an id, screen readers get this text too.
                    .child(gpui::Text::new("status-item-count".into(), count_text)),
            )
            // End: Integrations status, active Sync state, Notifications, Customize Layout, Shortcut Help (?)
            .child(
                div()
                    .id("zinc-status-bar-right")
                    .debug_selector(|| "zinc-status-bar-right".into())
                    .flex_row_dir(theme.dir)
                    .flex_none()
                    .items_center()
                    .gap(px(if tight { 4. } else { 6. }))
                    .children(update_pill)
                    .child(conn_pill)
                    .children(sync_pills)
                    .children(index_pill)
                    .children(watch_pill)
                    // Notification bell: unread count, opens the tray of past toasts
                    .child(
                        div()
                            .id("status-notifications")
                            .flex()
                            .h(px(18.))
                            .items_center()
                            .gap(px(3.))
                            .rounded(px(theme.radius_sm))
                            .px(px(5.))
                            .cursor_pointer()
                            .when(tray_open, |d| d.bg(with_alpha(theme.primary, 0.14)))
                            .when(!tray_open, |d| d.hover(move |s| s.bg(hover_bg)))
                            .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| {
                                this.state
                                    .update(cx, |s, cx| s.toggle_notification_tray(cx));
                            }))
                            .child(icon(
                                "bell",
                                11.,
                                if unread > 0 {
                                    theme.primary_deep
                                } else {
                                    theme.muted_foreground
                                },
                            ))
                            .when(unread > 0, |d| {
                                d.child(
                                    div()
                                        .text_size(px(10. * theme.scale))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.primary_deep)
                                        .whitespace_nowrap()
                                        .child(if unread > 9 {
                                            "9+".to_owned()
                                        } else {
                                            unread.to_string()
                                        }),
                                )
                            }),
                    )
                    .children(chat_toggle_btn)
                    .child(layout_btn)
                    // Shortcut Help ("?") button
                    .child(
                        div()
                            .id("status-shortcut-help")
                            .flex()
                            .size(px(18.))
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .border_1()
                            .border_color(theme.border)
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover_bg))
                            .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| {
                                this.state.update(cx, |s, cx| {
                                    s.open_dialog = Some(ActiveDialog::ShortcutHelp);
                                    cx.notify();
                                });
                            }))
                            .child(
                                div()
                                    .text_size(px(10.5 * theme.scale))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.muted_foreground)
                                    .child("?"),
                            ),
                    ),
            )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_split_pane_header(
        &self,
        pane: SplitTabPane,
        tab: ActiveTab,
        orientation: SplitTabOrientation,
        is_focused: bool,
        tab_icon: &'static str,
        tab_title: SharedString,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let is_primary = pane == SplitTabPane::Primary;
        let fg = if is_focused {
            theme.foreground
        } else {
            theme.muted_foreground
        };
        let hover_bg = with_alpha(theme.foreground, 0.08);
        let muted_fg = theme.muted_foreground;
        let accent = if is_focused {
            theme.primary
        } else {
            Hsla::transparent_black()
        };
        let other_orientation = match orientation {
            SplitTabOrientation::Vertical => SplitTabOrientation::Horizontal,
            SplitTabOrientation::Horizontal => SplitTabOrientation::Vertical,
        };
        let swap_icon = match orientation {
            SplitTabOrientation::Vertical => "arrow-left-right",
            SplitTabOrientation::Horizontal => "arrow-up-down",
        };
        let flip_icon = match orientation {
            SplitTabOrientation::Vertical => "rows",
            SplitTabOrientation::Horizontal => "columns-2",
        };
        let close_selector: &'static str = if is_primary {
            "split-pane-close-primary"
        } else {
            "split-pane-close-secondary"
        };

        let mut actions = div()
            .flex()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(px(2.));
        if !is_primary {
            actions = actions
                .child(
                    div()
                        .id("split-pane-swap")
                        .debug_selector(|| "split-pane-swap".into())
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .w(px(20.))
                        .h(px(20.))
                        .rounded(px(theme.radius_sm))
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.state.update(cx, |st, cx| st.swap_split_panes(cx));
                        }))
                        .child(icon(swap_icon, 12., muted_fg)),
                )
                .child(
                    div()
                        .id("split-pane-flip")
                        .debug_selector(|| "split-pane-flip".into())
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .w(px(20.))
                        .h(px(20.))
                        .rounded(px(theme.radius_sm))
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.state.update(cx, |st, cx| {
                                st.toggle_or_set_split(other_orientation, None, cx);
                            });
                        }))
                        .child(icon(flip_icon, 12., muted_fg)),
                );
        }
        actions = actions.child(
            div()
                .id(close_selector)
                .debug_selector(move || close_selector.into())
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .w(px(20.))
                .h(px(20.))
                .rounded(px(theme.radius_sm))
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.state
                        .update(cx, |st, cx| st.close_split_pane(pane, cx));
                }))
                .child(icon("x", 12., muted_fg)),
        );

        let header_id: &'static str = if is_primary {
            "split-pane-header-primary"
        } else {
            "split-pane-header-secondary"
        };
        let drag_payload = DragTabPayload {
            tab,
            title: tab_title.clone(),
            icon: tab_icon,
            index: 0,
        };

        div()
            .id(header_id)
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .h(px(28.))
            .bg(theme.topbar)
            .border_b_1()
            .border_color(theme.border)
            .cursor(CursorStyle::OpenHand)
            .on_drag(
                drag_payload,
                |payload: &DragTabPayload, _pos, _window, cx| {
                    cx.new(|_| DragTabGhost {
                        title: payload.title.clone(),
                        icon: payload.icon,
                    })
                },
            )
            .child(div().w_full().h(px(2.)).flex_none().bg(accent))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .justify_between()
                    .gap(px(6.))
                    .px(px(8.))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(6.))
                            .child(icon(tab_icon, 13., fg))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .text_size(px(11.5 * theme.scale))
                                    .font_weight(if is_focused {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(fg)
                                    .child(tab_title),
                            ),
                    )
                    .child(actions),
            )
    }

    fn render_unsplit_tab_drop_zones(
        &self,
        active_tab: &ActiveTab,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let hover_bg = with_alpha(theme.primary, 0.16);
        let hover_border = theme.primary;
        let badge_bg = with_alpha(theme.primary, 0.92);
        let badge_fg = theme.primary_foreground;
        let active_for_left = active_tab.clone();
        let active_for_right = active_tab.clone();
        let active_for_top = active_tab.clone();
        let active_for_bottom = active_tab.clone();

        let make_pill = |label: SharedString| {
            div()
                .flex()
                .items_center()
                .gap(px(5.))
                .rounded_full()
                .bg(badge_bg)
                .px(px(12.))
                .py(px(5.))
                .text_size(px(12. * theme.scale))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(badge_fg)
                .shadow(theme.raised_shadow())
                .child(label)
        };

        let left_zone = div()
            .id("split-drop-left")
            .debug_selector(|| "split-drop-left".into())
            .absolute()
            .left_0()
            .top_0()
            .w(relative(0.28))
            .h_full()
            .flex()
            .items_center()
            .justify_center()
            .opacity(0.0)
            .drag_over::<DragTabPayload>(move |style, payload: &DragTabPayload, _w, _cx| {
                if payload.tab == active_for_left {
                    style
                } else {
                    style
                        .opacity(1.0)
                        .bg(hover_bg)
                        .border_2()
                        .border_color(hover_border)
                }
            })
            .on_drop::<DragTabPayload>(cx.listener(
                move |this, payload: &DragTabPayload, _w, cx| {
                    this.state.update(cx, |st, cx| {
                        if payload.tab == st.active_tab {
                            return;
                        }
                        st.toggle_or_set_split(
                            SplitTabOrientation::Vertical,
                            Some(payload.tab.clone()),
                            cx,
                        );
                        st.swap_split_panes(cx);
                    });
                },
            ))
            .child(make_pill(tr(MsgId::AppLayoutSplitLeft)));

        let right_zone = div()
            .id("split-drop-right")
            .debug_selector(|| "split-drop-right".into())
            .absolute()
            .right_0()
            .top_0()
            .w(relative(0.28))
            .h_full()
            .flex()
            .items_center()
            .justify_center()
            .opacity(0.0)
            .drag_over::<DragTabPayload>(move |style, payload: &DragTabPayload, _w, _cx| {
                if payload.tab == active_for_right {
                    style
                } else {
                    style
                        .opacity(1.0)
                        .bg(hover_bg)
                        .border_2()
                        .border_color(hover_border)
                }
            })
            .on_drop::<DragTabPayload>(cx.listener(
                move |this, payload: &DragTabPayload, _w, cx| {
                    this.state.update(cx, |st, cx| {
                        if payload.tab == st.active_tab {
                            return;
                        }
                        st.toggle_or_set_split(
                            SplitTabOrientation::Vertical,
                            Some(payload.tab.clone()),
                            cx,
                        );
                    });
                },
            ))
            .child(make_pill(tr(MsgId::AppLayoutSplitRight)));

        let top_zone = div()
            .id("split-drop-top")
            .debug_selector(|| "split-drop-top".into())
            .absolute()
            .top_0()
            .left_0()
            .w_full()
            .h(relative(0.24))
            .flex()
            .items_center()
            .justify_center()
            .opacity(0.0)
            .drag_over::<DragTabPayload>(move |style, payload: &DragTabPayload, _w, _cx| {
                if payload.tab == active_for_top {
                    style
                } else {
                    style
                        .opacity(1.0)
                        .bg(hover_bg)
                        .border_2()
                        .border_color(hover_border)
                }
            })
            .on_drop::<DragTabPayload>(cx.listener(
                move |this, payload: &DragTabPayload, _w, cx| {
                    this.state.update(cx, |st, cx| {
                        if payload.tab == st.active_tab {
                            return;
                        }
                        st.toggle_or_set_split(
                            SplitTabOrientation::Horizontal,
                            Some(payload.tab.clone()),
                            cx,
                        );
                        st.swap_split_panes(cx);
                    });
                },
            ))
            .child(make_pill(tr(MsgId::AppLayoutSplitTop)));

        let bottom_zone = div()
            .id("split-drop-bottom")
            .debug_selector(|| "split-drop-bottom".into())
            .absolute()
            .bottom_0()
            .left_0()
            .w_full()
            .h(relative(0.24))
            .flex()
            .items_center()
            .justify_center()
            .opacity(0.0)
            .drag_over::<DragTabPayload>(move |style, payload: &DragTabPayload, _w, _cx| {
                if payload.tab == active_for_bottom {
                    style
                } else {
                    style
                        .opacity(1.0)
                        .bg(hover_bg)
                        .border_2()
                        .border_color(hover_border)
                }
            })
            .on_drop::<DragTabPayload>(cx.listener(
                move |this, payload: &DragTabPayload, _w, cx| {
                    this.state.update(cx, |st, cx| {
                        if payload.tab == st.active_tab {
                            return;
                        }
                        st.toggle_or_set_split(
                            SplitTabOrientation::Horizontal,
                            Some(payload.tab.clone()),
                            cx,
                        );
                    });
                },
            ))
            .child(make_pill(tr(MsgId::AppLayoutSplitBottom)));

        div()
            .absolute()
            .inset_0()
            .child(left_zone)
            .child(right_zone)
            .child(top_zone)
            .child(bottom_zone)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_split_pane_drop_overlay(
        &self,
        pane: SplitTabPane,
        this_tab: ActiveTab,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let hover_bg = with_alpha(theme.primary, 0.16);
        let hover_border = theme.primary;
        let badge_bg = with_alpha(theme.primary, 0.92);
        let badge_fg = theme.primary_foreground;
        let selector: &'static str = match pane {
            SplitTabPane::Primary => "split-drop-primary",
            SplitTabPane::Secondary => "split-drop-secondary",
        };

        div()
            .id(selector)
            .debug_selector(move || selector.into())
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .opacity(0.0)
            .drag_over::<DragTabPayload>(move |style, payload: &DragTabPayload, _w, _cx| {
                if payload.tab == this_tab {
                    style
                } else {
                    style
                        .opacity(1.0)
                        .bg(hover_bg)
                        .border_2()
                        .border_color(hover_border)
                }
            })
            .on_drop::<DragTabPayload>(cx.listener(
                move |this, payload: &DragTabPayload, _w, cx| {
                    this.state.update(cx, |st, cx| {
                        let Some((primary, secondary)) = st
                            .tab_split
                            .as_ref()
                            .map(|s| (s.primary.clone(), s.secondary.clone()))
                        else {
                            return;
                        };
                        match pane {
                            SplitTabPane::Primary => {
                                if payload.tab == secondary {
                                    st.swap_split_panes(cx);
                                } else if payload.tab != primary {
                                    st.focus_split_pane(SplitTabPane::Primary, cx);
                                    st.select_tab(payload.tab.clone(), cx);
                                }
                            }
                            SplitTabPane::Secondary => {
                                if payload.tab == primary {
                                    st.swap_split_panes(cx);
                                } else if payload.tab != secondary {
                                    st.focus_split_pane(SplitTabPane::Secondary, cx);
                                    st.select_tab(payload.tab.clone(), cx);
                                }
                            }
                        }
                    });
                },
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .rounded_full()
                    .bg(badge_bg)
                    .px(px(12.))
                    .py(px(5.))
                    .text_size(px(12. * theme.scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(badge_fg)
                    .shadow(theme.raised_shadow())
                    .child(tr(MsgId::AppLayoutSwapOrReplace)),
            )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_split_container(
        &self,
        split: &TabSplitState,
        split_headers: Option<((&'static str, SharedString), (&'static str, SharedString))>,
        primary_el: AnyElement,
        secondary_el: AnyElement,
        viewport_w: f32,
        show_menubar: bool,
        show_tab_drop_zones: bool,
        window: &Window,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let orientation = split.orientation;
        let ratio = split.ratio.clamp(0.20, 0.80);
        let divider_px = 6.0;
        let usable_span = match orientation {
            SplitTabOrientation::Vertical => (viewport_w - divider_px).max(200.0),
            SplitTabOrientation::Horizontal => {
                let viewport_h: f32 = window.viewport_size().height.into();
                let topbar_h = zn_ui_chrome::top_bar_height(theme.scale, show_menubar);
                let status_h = 24.0;
                (viewport_h - topbar_h - status_h - divider_px).max(160.0)
            }
        };

        let ((primary_icon, primary_title), (secondary_icon, secondary_title)) = split_headers
            .unwrap_or_else(|| {
                (
                    ("file-text", zn_ui_theme::tr(zn_i18n::MsgId::AppTabGeneric)),
                    ("file-text", zn_ui_theme::tr(zn_i18n::MsgId::AppTabGeneric)),
                )
            });

        let primary_header = self.render_split_pane_header(
            SplitTabPane::Primary,
            split.primary.clone(),
            orientation,
            split.focused == SplitTabPane::Primary,
            primary_icon,
            primary_title,
            theme,
            cx,
        );
        let secondary_header = self.render_split_pane_header(
            SplitTabPane::Secondary,
            split.secondary.clone(),
            orientation,
            split.focused == SplitTabPane::Secondary,
            secondary_icon,
            secondary_title,
            theme,
            cx,
        );
        let primary_drop = show_tab_drop_zones.then(|| {
            self.render_split_pane_drop_overlay(
                SplitTabPane::Primary,
                split.primary.clone(),
                theme,
                cx,
            )
        });
        let secondary_drop = show_tab_drop_zones.then(|| {
            self.render_split_pane_drop_overlay(
                SplitTabPane::Secondary,
                split.secondary.clone(),
                theme,
                cx,
            )
        });

        let primary_base = div()
            .id("split-pane-primary")
            .debug_selector(|| "split-pane-primary".into())
            .relative()
            .flex()
            .flex_col()
            .overflow_hidden()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.state
                        .update(cx, |st, cx| st.focus_split_pane(SplitTabPane::Primary, cx));
                }),
            );
        let primary_pane = match orientation {
            SplitTabOrientation::Vertical => primary_base
                .flex_none()
                .w(px(usable_span * ratio))
                .h_full()
                .min_w_0()
                .min_h_0(),
            SplitTabOrientation::Horizontal => primary_base
                .flex_none()
                .h(px(usable_span * ratio))
                .w_full()
                .min_w_0()
                .min_h_0(),
        }
        .child(primary_header)
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .child(primary_el),
        )
        .when_some(primary_drop, |pane, overlay| pane.child(overlay));

        let secondary_base = div()
            .id("split-pane-secondary")
            .debug_selector(|| "split-pane-secondary".into())
            .relative()
            .flex()
            .flex_col()
            .overflow_hidden()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.state.update(cx, |st, cx| {
                        st.focus_split_pane(SplitTabPane::Secondary, cx)
                    });
                }),
            );
        let secondary_pane = match orientation {
            SplitTabOrientation::Vertical => secondary_base.flex_1().h_full().min_w_0().min_h_0(),
            SplitTabOrientation::Horizontal => secondary_base.flex_1().w_full().min_w_0().min_h_0(),
        }
        .child(secondary_header)
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .child(secondary_el),
        )
        .when_some(secondary_drop, |pane, overlay| pane.child(overlay));

        let divider_border = theme.border;
        let divider_primary = theme.primary;
        let divider = match orientation {
            SplitTabOrientation::Vertical => div()
                .id("split-tab-divider")
                .debug_selector(|| "split-tab-divider".into())
                .group("split-tab-divider")
                .flex()
                .flex_none()
                .w(px(divider_px))
                .h_full()
                .items_center()
                .justify_center()
                .cursor(CursorStyle::ResizeLeftRight)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, _w, cx| {
                        this.start_tab_split_drag(
                            SplitTabOrientation::Vertical,
                            ratio,
                            usable_span,
                            ev,
                            cx,
                        );
                    }),
                )
                .child(
                    div()
                        .w(px(1.))
                        .h_full()
                        .bg(divider_border)
                        .group_hover("split-tab-divider", move |s| {
                            s.w(px(2.)).bg(divider_primary)
                        }),
                ),
            SplitTabOrientation::Horizontal => div()
                .id("split-tab-divider")
                .debug_selector(|| "split-tab-divider".into())
                .group("split-tab-divider")
                .flex()
                .flex_none()
                .h(px(divider_px))
                .w_full()
                .items_center()
                .justify_center()
                .cursor(CursorStyle::ResizeUpDown)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, _w, cx| {
                        this.start_tab_split_drag(
                            SplitTabOrientation::Horizontal,
                            ratio,
                            usable_span,
                            ev,
                            cx,
                        );
                    }),
                )
                .child(
                    div()
                        .h(px(1.))
                        .w_full()
                        .bg(divider_border)
                        .group_hover("split-tab-divider", move |s| {
                            s.h(px(2.)).bg(divider_primary)
                        }),
                ),
        };

        let container = div()
            .id("split-tab-container")
            .debug_selector(|| "split-tab-container".into())
            .flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .size_full()
            .overflow_hidden();
        let container = match orientation {
            SplitTabOrientation::Vertical => container.flex_row(),
            SplitTabOrientation::Horizontal => container.flex_col(),
        };
        container
            .child(primary_pane)
            .child(divider)
            .child(secondary_pane)
            .into_any_element()
    }

    fn render_inner(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        if !self.evicted_reader_views.is_empty() {
            for rv in self.evicted_reader_views.drain(..) {
                rv.update(cx, |v, _cx| v.flush_pending_gpu_drops(window));
            }
        }
        if !self.retired_reader_views.is_empty() {
            for rv in self.retired_reader_views.drain(..) {
                rv.update(cx, |v, cx| v.release_gpu_textures(window, cx));
            }
        }
        if !cx.has_active_drag() && self.dragging_pane.is_some() {
            self.dragging_pane = None;
        }
        // A section dragged out of the item pane is reported through the shared state.
        let dragging_section = self.state.read(cx).dragging_section;
        if !cx.has_active_drag() && dragging_section.is_some() {
            self.state.update(cx, |s, _| s.dragging_section = None);
        }
        let dragging_pane = if cx.has_active_drag() {
            self.dragging_pane
                .or(dragging_section.map(PaneSlot::Section))
        } else {
            None
        };

        // One panel view per section shown on its own; panels of sections put back are dropped.
        let docked_sections = self.dock_layout.section_slots();
        for &section in &docked_sections {
            if !self.section_panes.contains_key(&section) {
                let st = self.state.clone();
                let view = cx.new(|cx| ItemPaneView::new_section(st, section, cx));
                self.section_panes.insert(section, view);
            }
        }
        self.section_panes.retain(|section, pane| {
            let docked = docked_sections.contains(section);
            if !docked {
                pane.update(cx, |pane, cx| pane.flush_pending_edits(cx));
            }
            docked
        });

        let theme = cx.global::<ThemeTokens>().clone();
        let still = cx.reduce_motion();
        let library_update = self.state.read(cx).library_update();
        self.work_strip_redraw = self.work_strip.update(library_update, still).map(|wait| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                let _ = this.update(cx, |_, cx| cx.notify());
            })
        });
        let work_strip = self.work_strip.render(still, &theme);
        let (
            active_tab,
            tab_split,
            split_headers,
            show_menubar,
            has_overlay,
            left_open,
            right_open,
            sidebar_w,
            itempane_w,
            total_items,
            selected_count,
            services_connected,
            standalone_bib,
        ) = {
            let st = self.state.read(cx);
            let split_headers = st.tab_split.as_ref().map(|s| {
                (
                    tab_icon_and_title(&s.primary, st),
                    tab_icon_and_title(&s.secondary, st),
                )
            });
            (
                st.active_tab.clone(),
                st.tab_split.clone(),
                split_headers,
                st.show_menubar,
                st.open_dialog.is_some()
                    || st.open_menu.is_some()
                    || st.tabs_switcher_open
                    || st.pending_group_attachment_confirm.is_some(),
                st.left_open,
                st.right_open,
                st.sidebar_width,
                st.itempane_width,
                st.total_items,
                st.selected_keys.len(),
                st.service_status.connector_running || st.service_status.mcp_enabled,
                st.standalone_bib_status(),
            )
        };

        let visible_tabs: Vec<ActiveTab> = match &tab_split {
            Some(split) => vec![split.primary.clone(), split.secondary.clone()],
            None => vec![active_tab.clone()],
        };
        let library_visible = visible_tabs.iter().any(|t| *t == ActiveTab::Library);

        let viewport_w: f32 = window.viewport_size().width.into();
        let library_viewport_w = match &tab_split {
            Some(split) if split.orientation == SplitTabOrientation::Vertical => {
                let pane_fraction = if split.primary == ActiveTab::Library {
                    split.ratio
                } else if split.secondary == ActiveTab::Library {
                    1.0 - split.ratio
                } else {
                    1.0
                };
                viewport_w * pane_fraction
            }
            _ => viewport_w,
        };
        let is_narrow = library_viewport_w.is_finite()
            && library_viewport_w > 0.0
            && library_viewport_w < NARROW_COLLAPSE_W;

        if is_narrow != self.last_viewport_narrow {
            self.last_viewport_narrow = is_narrow;
            self.narrow_open_pane = None;
        }

        let left_toggled = left_open != self.last_observed_left_open;
        let right_toggled = right_open != self.last_observed_right_open;
        self.last_observed_left_open = left_open;
        self.last_observed_right_open = right_open;

        if is_narrow {
            if left_toggled {
                self.narrow_open_pane = if self.narrow_open_pane == Some(PaneSlot::Sidebar) {
                    None
                } else {
                    Some(PaneSlot::Sidebar)
                };
            } else if right_toggled {
                self.narrow_open_pane = if self.narrow_open_pane == Some(PaneSlot::Inspector) {
                    None
                } else {
                    Some(PaneSlot::Inspector)
                };
            }
        }

        let responsive = compute_responsive_library_panes_with_override(
            library_viewport_w,
            left_open,
            right_open,
            sidebar_w,
            itempane_w,
            self.narrow_open_pane,
        );
        let before_chat = responsive;
        let (responsive, _) =
            self.make_room_for_chat(responsive, library_viewport_w, viewport_w);
        let eff_left_open = responsive.left_open;
        let eff_right_open = responsive.right_open;
        let eff_sidebar_w = responsive.sidebar_w;
        let eff_itempane_w = responsive.inspector_w;
        let center_min_w = responsive.center_min_w;

        let is_mobile = library_viewport_w.is_finite()
            && library_viewport_w > 0.0
            && library_viewport_w < 540.0;
        let edit_mode = self.dock_layout.edit_mode;
        // On phone-width viewports, show an explicitly toggled Sidebar or Inspector as a
        // full-height overlay drawer instead of crushing the item list to ~180px beside a 140px pane.
        let mobile_drawer_slot = if is_mobile && !edit_mode {
            if eff_left_open {
                Some(PaneSlot::Sidebar)
            } else if eff_right_open {
                Some(PaneSlot::Inspector)
            } else {
                None
            }
        } else {
            None
        };
        let inline_left_open = eff_left_open && mobile_drawer_slot != Some(PaneSlot::Sidebar);
        let inline_right_open = eff_right_open && mobile_drawer_slot != Some(PaneSlot::Inspector);

        let is_library = active_tab == ActiveTab::Library;

        // Sync New Tab and Full-Screen Note Tab views (lazy-create for ALL visible tabs, flush note edits on close).
        {
            let (open_new_ids, open_note_ids): (HashSet<String>, HashSet<String>) = {
                let st = self.state.read(cx);
                (
                    st.new_tabs.iter().cloned().collect(),
                    st.note_tabs.iter().map(|n| n.id.clone()).collect(),
                )
            };
            self.new_tab_views.retain(|k, _| open_new_ids.contains(k));
            let closed_notes: Vec<String> = self
                .note_tab_views
                .keys()
                .filter(|k| !open_note_ids.contains(*k))
                .cloned()
                .collect();
            for closed_id in closed_notes {
                if let Some(nv) = self.note_tab_views.remove(&closed_id) {
                    nv.update(cx, |v, cx| v.flush_pending(cx));
                }
            }
            for vtab in &visible_tabs {
                match vtab {
                    ActiveTab::NewTab(id) if !self.new_tab_views.contains_key(id) => {
                        let library = self.items_pane.clone();
                        let tab_id = id.clone();
                        let view = cx.new(|cx| ItemsPaneView::for_new_tab(tab_id, &library, window, cx));
                        self.new_tab_views.insert(id.clone(), view);
                    }
                    ActiveTab::Note(id) if !self.note_tab_views.contains_key(id) => {
                        let st = self.state.clone();
                        let note_id = id.clone();
                        let view = cx.new(|cx| NoteTabView::new(note_id, st, window, cx));
                        self.note_tab_views.insert(id.clone(), view);
                    }
                    _ => {}
                }
            }
        }
        let focused_reader = match &active_tab {
            ActiveTab::Reader(id)
                if !self.web_views.contains_key(id) && !self.image_views.contains_key(id) =>
            {
                self.reader_views.get(id).cloned()
            }
            _ => None,
        };
        match (&active_tab, focused_reader.as_ref()) {
            (ActiveTab::Reader(id), Some(rv)) => {
                if !has_overlay && self.last_focused_reader_tab.as_deref() != Some(id.as_str()) {
                    rv.update(cx, |r, cx| r.focus_reader(window, cx));
                    self.last_focused_reader_tab = Some(id.clone());
                }
            }
            _ => {
                self.last_focused_reader_tab = None;
            }
        }

        let handle_hover = with_alpha(theme.primary, 0.55);

        let mut library_row_opt: Option<AnyElement> = if library_visible {
            // Collect all visible columns and their visible vertical stacks.
            struct VisibleStack {
                stack_idx: usize,
                stack: PaneStack,
                visible_panes: Vec<PaneSlot>,
                active_slot: PaneSlot,
            }
            struct VisibleColumn {
                col_idx: usize,
                width_kind: ColumnWidthKind,
                is_pure_sidebar: bool,
                stacks: Vec<VisibleStack>,
            }

            let mut visible_cols: Vec<VisibleColumn> =
                Vec::with_capacity(self.dock_layout.columns.len());
            for (col_idx, col) in self.dock_layout.columns.iter().enumerate() {
                let mut stacks = Vec::new();
                for (stack_idx, st) in col.iter().enumerate() {
                    let vis = st.visible_panes(inline_left_open, inline_right_open);
                    if let Some(active_slot) =
                        st.active_visible(inline_left_open, inline_right_open)
                    {
                        stacks.push(VisibleStack {
                            stack_idx,
                            stack: st.clone(),
                            visible_panes: vis,
                            active_slot,
                        });
                    }
                }
                if let Some(width_kind) = column_width_kind(col, inline_left_open, inline_right_open) {
                    let is_pure_sidebar = width_kind == ColumnWidthKind::Sidebar
                        && stacks.len() == 1
                        && stacks[0].visible_panes.len() == 1;
                    visible_cols.push(VisibleColumn {
                        col_idx,
                        width_kind,
                        is_pure_sidebar,
                        stacks,
                    });
                }
            }

            let shape =
                ColumnsShape::of(&self.dock_layout, library_viewport_w, inline_left_open, inline_right_open);
            // What the chat leaves of these widths.
            let beside_chat = |sidebar_w, inspector_w| {
                let panes = ResponsiveLibraryPanes { sidebar_w, inspector_w, ..before_chat };
                self.make_room_for_chat(panes, library_viewport_w, viewport_w).0
            };
            // The widths the reader chose are kept for a larger window.
            let widest_sidebar = beside_chat(shape.widest_sidebar(), before_chat.inspector_w).sidebar_w;
            let eff_sidebar_w = eff_sidebar_w.min(widest_sidebar);
            let widest_item_pane = beside_chat(eff_sidebar_w, shape.widest_item_pane(eff_sidebar_w)).inspector_w;
            let eff_itempane_w = eff_itempane_w.min(widest_item_pane);
            (self.widest_sidebar, self.widest_item_pane) = (widest_sidebar, widest_item_pane);
            // The list is drawn after this and expects these widths. It does not know that the chat hides a pane.
            self.state.update(cx, |st, _| st.drawn_side_widths = Some((eff_sidebar_w, eff_itempane_w)));
            let hidden = if before_chat.right_open && !eff_right_open { eff_itempane_w + 12.0 } else { 0.0 };
            let beside = self.width_beside_library() - hidden;
            self.items_pane.update(cx, |pane, _| pane.set_width_beside(beside));

            let first_is_flush_sidebar =
                !edit_mode && visible_cols.first().is_some_and(|c| c.is_pure_sidebar);
            let last_is_flush_sidebar =
                !edit_mode && visible_cols.last().is_some_and(|c| c.is_pure_sidebar);

            let outer_pad = if is_mobile { 6. } else { 12. };
            let mut library_row = div()
                .relative()
                .flex_row_dir(theme.dir)
                .flex_1()
                .min_h_0()
                .w_full()
                .pt(px(outer_pad))
                .pb(px(outer_pad))
                .ps(theme.dir, px(if first_is_flush_sidebar {
                    0.
                } else {
                    outer_pad
                }))
                .pe(theme.dir, px(if last_is_flush_sidebar { 0. } else { outer_pad }));

            for (v_idx, vcol) in visible_cols.iter().enumerate() {
                if v_idx > 0 {
                    let prev_kind = visible_cols[v_idx - 1].width_kind;
                    let (target, sign) = match (prev_kind, vcol.width_kind) {
                        (ColumnWidthKind::Sidebar, _) => (DragTarget::Sidebar, 1.0),
                        (_, ColumnWidthKind::Sidebar) => (DragTarget::Sidebar, -1.0),
                        (ColumnWidthKind::Inspector, _) => (DragTarget::Inspector, 1.0),
                        (_, ColumnWidthKind::Inspector) => (DragTarget::Inspector, -1.0),
                        (ColumnWidthKind::Flex, ColumnWidthKind::Flex) => {
                            (DragTarget::Sidebar, 1.0)
                        }
                    };
                    let drag_sign = theme.dir.drag_delta_x(sign);
                    library_row = library_row.child(
                        div()
                            .id(("split-handle", v_idx))
                            .flex()
                            .flex_none()
                            .w(px(12.))
                            .h_full()
                            .items_center()
                            .justify_center()
                            .cursor(CursorStyle::ResizeLeftRight)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, ev: &MouseDownEvent, _w, cx| {
                                    this.start_split_drag(target, drag_sign, ev, cx);
                                }),
                            )
                            .child(
                                div()
                                    .w(px(2.))
                                    .h(px(36.))
                                    .rounded_full()
                                    .hover(move |s| s.bg(handle_hover)),
                            ),
                    );
                }

                let mut col_div = match vcol.width_kind {
                    ColumnWidthKind::Flex => div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w(px(center_min_w))
                        .min_h_0()
                        .h_full(),
                    ColumnWidthKind::Sidebar => div()
                        .flex()
                        .flex_col()
                        .flex_none()
                        .h_full()
                        .min_h_0()
                        .w(px(eff_sidebar_w))
                        .min_w(px(eff_sidebar_w.min(170.))),
                    ColumnWidthKind::Inspector => div()
                        .flex()
                        .flex_col()
                        .flex_none()
                        .h_full()
                        .min_h_0()
                        .w(px(eff_itempane_w))
                        .min_w(px(eff_itempane_w.min(260.))),
                };

                for (vs_idx, vstack) in vcol.stacks.iter().enumerate() {
                    if vs_idx > 0 {
                        col_div = col_div.child(
                            div()
                                .flex()
                                .flex_none()
                                .w_full()
                                .h(px(10.))
                                .items_center()
                                .px(px(6.))
                                .child(div().w_full().h(px(1.)).bg(theme.border_soft)),
                        );
                    }
                    col_div = col_div.child(self.render_pane_stack(
                        vcol.col_idx,
                        vstack.stack_idx,
                        &vstack.stack,
                        &vstack.visible_panes,
                        vstack.active_slot,
                        edit_mode,
                        dragging_pane,
                        &theme,
                        window,
                        cx,
                    ));
                }

                library_row = library_row.child(col_div);
            }

            // Mobile drawer overlay for Sidebar / Inspector when toggled open at < 540px.
            if let Some(drawer_slot) = mobile_drawer_slot {
                let is_left_drawer = drawer_slot == PaneSlot::Sidebar;
                let drawer_w = if is_left_drawer {
                    (library_viewport_w * 0.84).min(300.0).max(200.0)
                } else {
                    (library_viewport_w * 0.90).min(360.0).max(240.0)
                };
                let drawer_pane = match drawer_slot {
                    PaneSlot::Sidebar => div()
                        .id("mobile-drawer-sidebar")
                        .occlude()
                        .relative()
                        .flex()
                        .flex_col()
                        .h_full()
                        .w(px(drawer_w))
                        .bg(theme.card)
                        .border_e_1(theme.dir)
                        .border_color(theme.border)
                        .shadow(theme.raised_shadow())
                        .child(self.sidebar.clone()),
                    _ => div()
                        .id("mobile-drawer-inspector")
                        .occlude()
                        .relative()
                        .flex()
                        .flex_col()
                        .h_full()
                        .w(px(drawer_w))
                        .bg(theme.card)
                        .border_s_1(theme.dir)
                        .border_color(theme.border)
                        .shadow(theme.raised_shadow())
                        .child(self.item_pane.clone()),
                };
                let drawer_layer = div()
                    .id("mobile-pane-drawer-layer")
                    .absolute()
                    .inset_0()
                    .flex_row_dir(theme.dir)
                    .when(!is_left_drawer, |d| d.justify_end())
                    .child(
                        div()
                            .id("mobile-pane-drawer-backdrop")
                            .absolute()
                            .inset_0()
                            .bg(gpui::rgba(0x00000044))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.narrow_open_pane = None;
                                    cx.notify();
                                }),
                            ),
                    )
                    .child(drawer_pane);
                library_row = library_row.child(drawer_layer);
            }

            // Files dragged in from the desktop land anywhere in the library view. The selected
            // collection receives them, or the library root for any other view. Drop targets
            // inside (sidebar rows, the item list, the item pane) take the files first. The ring is
            // a light highlight so it does not stack up with theirs. It is not drawn while the files
            // are over the item pane, which attaches them to its paper.
            #[cfg(not(target_arch = "wasm32"))]
            let library_row = {
                let ring = theme.primary_line;
                let over_panes: Vec<_> = std::iter::once(&self.item_pane)
                    .chain(self.section_panes.values())
                    .map(|pane| pane.read(cx).file_drag_count())
                    .collect();
                let over_panes_move = over_panes.clone();
                library_row
                    .relative()
                    .on_drag_move::<gpui::ExternalPaths>(move |_, _, _| {
                        over_panes_move.iter().for_each(|over| over.set(0));
                    })
                    .on_drop::<gpui::ExternalPaths>(cx.listener(
                        |this, paths: &gpui::ExternalPaths, _window, cx| {
                            let files = paths.paths().to_vec();
                            this.state.update(cx, |st, cx| {
                                let collection = match &st.view {
                                    zn_ui_state::LibraryView::Collection(key) => Some(key.clone()),
                                    _ => None,
                                };
                                st.add_dropped_files(files, collection, cx);
                            });
                        },
                    ))
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .rounded(px(theme.radius_panel))
                            .drag_over::<gpui::ExternalPaths>(move |style, _paths, _window, _cx| {
                            if over_panes.iter().any(|over| over.get() > 0) {
                                return style;
                            }
                            style.border_2().border_color(ring)
                        }),
                    )
            };

            Some(library_row.into_any_element())
        } else {
            None
        };

        let standalone_bib_banner = if is_library {
            standalone_bib
                .as_ref()
                .map(|status| self.render_standalone_bib_banner(status, &theme, cx))
        } else {
            None
        };

        let edit_bar = if is_library && edit_mode {
            Some(self.render_layout_edit_bar(left_open, right_open, itempane_w, &theme, cx))
        } else {
            None
        };

        let status_bar = self.render_status_bar(
            total_items,
            selected_count,
            services_connected,
            viewport_w,
            &theme,
            cx,
        );

        let tab_drag_possible = cx.has_active_drag() && dragging_pane.is_none();

        #[cfg(not(target_arch = "wasm32"))]
        let mut chat_tabs: HashMap<u64, AnyElement> = {
            self.draw_chats(window, cx);
            self.focus_new_chat_tab(window, cx);
            // What plugins show waits as long as a chat asks something.
            let asks = self.visible_chats(cx).into_iter().any(|id| {
                let view = self.chat(id).and_then(|chat| chat.view.as_ref());
                view.is_some_and(|view| view.read(cx).waits_for_answer())
            });
            self.state.update(cx, |st, cx| st.set_chat_question_shown(asks, cx));
            let ids: Vec<u64> = visible_tabs
                .iter()
                .filter_map(|tab| match tab {
                    ActiveTab::Chat(id) => Some(*id),
                    _ => None,
                })
                .collect();
            ids.into_iter().map(|id| (id, self.render_chat_tab(id, &theme, cx))).collect()
        };
        let main_content: AnyElement = {
            let mut build_tab_body = |tab: &ActiveTab| -> AnyElement {
                match tab {
                    ActiveTab::Library => library_row_opt
                        .take()
                        .unwrap_or_else(|| div().flex_1().min_w_0().min_h_0().into_any_element()),
                    ActiveTab::Reader(id) => {
                        let mut d = div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .w_full()
                            .bg(theme.canvas);
                        if let Some(wv) = self.web_views.get(id).cloned() {
                            d = d.child(wv);
                        } else if let Some(iv) = self.image_views.get(id).cloned() {
                            d = d.child(iv);
                        } else if let Some(rv) = self.reader_views.get(id).cloned() {
                            d = d.child(rv);
                        }
                        d.into_any_element()
                    }
                    ActiveTab::NewTab(id) => {
                        let mut d = div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .w_full()
                            .bg(theme.canvas);
                        if let Some(ntv) = self.new_tab_views.get(id).cloned() {
                            d = d.child(ntv);
                        }
                        d.into_any_element()
                    }
                    ActiveTab::Note(id) => {
                        let mut d = div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .w_full()
                            .bg(theme.background);
                        if let Some(nv) = self.note_tab_views.get(id).cloned() {
                            d = d.child(nv);
                        }
                        d.into_any_element()
                    }
                    #[cfg(not(target_arch = "wasm32"))]
                    ActiveTab::Chat(id) => {
                        chat_tabs.remove(id).unwrap_or_else(|| div().flex_1().into_any_element())
                    }
                    #[cfg(target_arch = "wasm32")]
                    ActiveTab::Chat(_) => div().flex_1().into_any_element(),
                    ActiveTab::Settings => div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .w_full()
                        .bg(theme.background)
                        .child(self.settings_view.clone())
                        .into_any_element(),
                }
            };

            if let Some(split) = tab_split.as_ref() {
                let primary_el = build_tab_body(&split.primary);
                let secondary_el = build_tab_body(&split.secondary);
                drop(build_tab_body);
                self.render_split_container(
                    split,
                    split_headers,
                    primary_el,
                    secondary_el,
                    viewport_w,
                    show_menubar,
                    tab_drag_possible,
                    window,
                    &theme,
                    cx,
                )
            } else {
                build_tab_body(&active_tab)
            }
        };

        // Over the tab alone: a tab dropped on the chat sidebar is for the sidebar.
        let main_content = match tab_drag_possible && tab_split.is_none() {
            true => div()
                .debug_selector(|| "zinc-tab-area".into())
                .relative()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .w_full()
                .child(main_content)
                // A chat dropped between the zones opens as a tab.
                .on_drop::<DragTabPayload>(cx.listener(|this, payload: &DragTabPayload, _, cx| {
                    if matches!(payload.tab, ActiveTab::Chat(_)) {
                        this.state.update(cx, |st, cx| st.select_tab(payload.tab.clone(), cx));
                    }
                }))
                .child(self.render_unsplit_tab_drop_zones(&active_tab, &theme, cx))
                .into_any_element(),
            false => main_content,
        };

        // Choosing a library replaces the in-memory state, and the notice goes with it.
        if self.startup_error.is_some() && self.state.read(cx).db_path != ":memory:" {
            self.startup_error = None;
        }
        let startup_notice = self.startup_error.as_ref().map(|error| {
            Self::render_startup_error(
                error,
                #[cfg(not(target_arch = "wasm32"))]
                self.offered_backup.as_ref(),
                &theme,
                cx,
            )
        });

        #[cfg(not(target_arch = "wasm32"))]
        let main_content: AnyElement = if self.chat_sidebar.open {
            let chat_panel = self.render_chat_sidebar(&theme, cx);
            let chat_drag_sign = theme.dir.drag_delta_x(-1.0);
            let resize_handle = div()
                .id("chat-sidebar-resize-handle")
                .flex()
                .flex_none()
                .w(px(CHAT_HANDLE_W))
                .h_full()
                .items_center()
                .justify_center()
                .cursor(CursorStyle::ResizeLeftRight)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, _w, cx| {
                        this.start_split_drag(DragTarget::ChatSidebar, chat_drag_sign, ev, cx);
                    }),
                )
                .child(
                    div()
                        .w(px(2.))
                        .h(px(36.))
                        .rounded_full()
                        .hover(move |s| s.bg(handle_hover)),
                );
            div()
                .id("zinc-main-with-chat")
                .flex_row_dir(theme.dir)
                .flex_1()
                .min_w_0()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .h_full()
                        .child(main_content),
                )
                .child(resize_handle)
                .child(chat_panel)
                .into_any_element()
        } else {
            main_content
        };

        // Below the top bar, so the window can still be moved and closed.
        let main_area = div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .child(main_content)
            .when_some(startup_notice, |area, notice| area.child(notice))
            .children(work_strip);

        let close_request = self.close_request.clone();
        let root = div()
            .id("zinc-root")
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .bg(theme.canvas)
            .font_family(theme.font_sans.clone())
            .with_locale_fallbacks(&theme.font_fallbacks)
            .text_size(px(13. * theme.scale))
            .text_color(theme.foreground)
            .track_focus(&self.focus_handle)
            .key_context(ROOT_CONTEXT)
            .capture_key_down(cx.listener(Self::on_capture_key_down))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_action(cx.listener(Self::on_open_settings))
            .on_action(cx.listener(Self::on_toggle_sidebar))
            .on_action(cx.listener(Self::on_toggle_item_pane))
            .on_action(cx.listener(Self::on_toggle_chat_sidebar))
            .on_action(cx.listener(Self::on_toggle_menubar))
            .on_action(cx.listener(Self::on_toggle_layout_edit))
            .on_action(cx.listener(Self::on_open_shortcut_help))
            .on_action(cx.listener(Self::on_sync_now))
            .on_action(cx.listener(Self::on_open_sync_status))
            .on_action(cx.listener(Self::on_focus_sidebar))
            .on_action(cx.listener(Self::on_new_note))
            .on_action(cx.listener(Self::on_import_library))
            .on_action(cx.listener(Self::on_import_clipboard))
            .on_action(cx.listener(Self::on_dismiss_overlay))
            // The window's own close button (see `window_frame`). Not a `cx.listener`: the
            // should-close checks read this view.
            .on_action(move |_: &CloseWindow, window, cx| {
                if close_request
                    .as_ref()
                    .is_none_or(|should_close| should_close(window, cx))
                {
                    window.remove_window();
                }
            })
            .on_mouse_move(cx.listener(Self::on_drag_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_drag_end))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_drag_end))
            // Top bar (menubar + tab strip)
            .child(self.top_bar.clone())
            // Standalone .bib live-sync banner when viewing a .bib file directly
            .when_some(standalone_bib_banner, |root, bar| root.child(bar))
            // Floating Edit Layout banner when edit_mode is active
            .when_some(edit_bar, |root, bar| root.child(bar))
            // Active tab canvas (full-bleed single tab or 2-pane split tab view, with drag-to-split drop zones)
            .child(main_area)
            // Bottom 24px Quiet Paper Status & Activity Bar
            .child(status_bar)
            // Full-window transparent overlay layer when dragging a column or tab splitter
            .when_some(self.drag_split, |root, drag| {
                let cursor = match drag {
                    DragSplit::TabSplit {
                        orientation: SplitTabOrientation::Horizontal,
                        ..
                    } => CursorStyle::ResizeUpDown,
                    _ => CursorStyle::ResizeLeftRight,
                };
                root.child(
                    div()
                        .absolute()
                        .inset_0()
                        .bg(rgba(0x00000001))
                        .cursor(cursor),
                )
            })
            // Global overlays: popup menus, modal dialogs, toasts
            .child(self.overlay_host.clone());

        // Where the desktop draws no window frame (GNOME on Wayland): a border and resize edges.
        window_frame(root, true, window, &theme)
    }
}

impl ZincApp {
    /// Make the close button Zinc draws (when the desktop draws no title bar) run the same checks
    /// as the desktop's close button.
    pub fn set_close_request(&mut self, close_request: CloseRequest) {
        self.close_request = Some(close_request);
    }

    /// Save every edit still waiting for its save delay: the item pane, the panels of sections
    /// moved out of it, the note tabs, and the file name patterns of the settings.
    pub fn flush_pending_edits(&mut self, cx: &mut Context<Self>) {
        for pane in std::iter::once(&self.item_pane).chain(self.section_panes.values()) {
            pane.update(cx, |pane, cx| pane.flush_pending_edits(cx));
        }
        for note in self.note_tab_views.values() {
            note.update(cx, |note, cx| note.flush_pending(cx));
        }
        self.settings_view.update(cx, |settings, cx| settings.flush_pending_edits(cx));
    }

    /// Gives the keys to the list of papers, as a click on it does.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn focus_list(&self, window: &mut Window, cx: &mut App) {
        window.focus(&self.items_pane.read(cx).focus_handle(cx), cx);
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn list_has_focus(&self, window: &Window, cx: &App) -> bool {
        self.items_pane.read(cx).focus_handle(cx).is_focused(window)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn startup_error(&self) -> Option<&StartupError> {
        self.startup_error.as_ref()
    }

    /// Say why no library is shown, until the person chooses one.
    pub fn show_startup_error(
        &mut self,
        error: StartupError,
        #[cfg_attr(target_arch = "wasm32", allow(unused_variables))] cx: &App,
    ) {
        #[cfg(not(target_arch = "wasm32"))]
        if error.offer_backup {
            let copies = self.state.read(cx).library_copies(&error.path);
            self.offered_backup = copies.into_iter().next();
        }
        self.startup_error = Some(error);
    }

    fn choose_other_library(&mut self, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(zn_ui_theme::tr(zn_i18n::MsgId::AppChooseLibraryFile)),
        });
        let state = self.state.clone();
        cx.spawn(async move |_, cx| {
            if let Ok(Ok(Some(paths))) = picked.await
                && let Some(path) = paths.first()
            {
                // The app reports a library it cannot open in a message of its own.
                let _ = state.update(cx, |st, cx| {
                    st.open_first_run_library(&path.to_string_lossy(), cx)
                });
            }
        })
        .detach();
    }

    fn render_startup_error(
        error: &StartupError,
        #[cfg(not(target_arch = "wasm32"))] backup: Option<&zn_ui_state::LibraryCopyRow>,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let actions = div().flex().flex_wrap().justify_center().gap(px(8.)).child(
            button(
                "startup-error-choose",
                zn_ui_theme::tr(zn_i18n::MsgId::AppChooseAnotherLibrary),
                None,
                ButtonVariant::Primary,
                30.,
                theme,
            )
            .on_click(cx.listener(|this, _: &ClickEvent, _w, cx| this.choose_other_library(cx))),
        );
        #[cfg(not(target_arch = "wasm32"))]
        let actions = actions.children(backup.map(|copy| {
            let library = error.path.clone();
            let path = copy.path.clone();
            button(
                "startup-error-restore",
                zn_ui_theme::tf(
                    zn_i18n::MsgId::AppStartupRestoreBackup,
                    &[("date", zn_i18n::Arg::Ltr(&copy.made))],
                ),
                None,
                ButtonVariant::Outline,
                30.,
                theme,
            )
            .debug_selector(|| "startup-error-restore".into())
            .on_click(cx.listener(move |this, _: &ClickEvent, _w, cx| {
                this.state.update(cx, |state, cx| {
                    state.restore_library_copy(library.clone(), path.clone(), cx);
                });
            }))
        }));
        #[cfg(not(target_arch = "wasm32"))]
        let actions = actions.child(
            button(
                "startup-error-log",
                zn_ui_theme::tr(zn_i18n::MsgId::AppOpenLog),
                None,
                ButtonVariant::Outline,
                30.,
                theme,
            )
            .on_click(|_, _, cx| {
                cx.open_with_system(&zn_ui_theme::telemetry::log_file_path());
            }),
        );
        let line = |text: String| div().max_w(px(560.)).child(text);
        div()
            .id("startup-error")
            .debug_selector(|| "startup-error".into())
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(12.))
            .px(px(32.))
            .bg(theme.background)
            .child(
                div()
                    .text_size(px(18. * theme.scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(match error.title {
                        s if s == zn_i18n::MsgId::AppDesktopOpenError.english() => {
                            zn_ui_theme::tr(zn_i18n::MsgId::AppDesktopOpenError)
                        }
                        s if s == zn_i18n::MsgId::AppDesktopAlreadyOpen.english() => {
                            zn_ui_theme::tr(zn_i18n::MsgId::AppDesktopAlreadyOpen)
                        }
                        other => SharedString::from(other),
                    }),
            )
            .child(line(error.path.clone()).text_color(theme.muted_foreground))
            .child(line(error.reason.clone()))
            .child(actions)
    }
}

impl Focusable for ZincApp {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ZincApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.focus_lost.is_none() {
            self.focus_lost = Some(cx.on_focus_lost(window, Self::restore_focus));
        }
        hot_call(|| self.render_inner(window, cx))
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl ZincApp {
    /// Wire the shared explicit-quit flag so `TrayCommand::Quit` suppresses close-time handoff.
    pub fn set_explicit_quit_flag(&mut self, flag: Arc<AtomicBool>) {
        self.explicit_quit = Some(flag);
    }

    /// Hand an already-started tray handle (e.g. from `--tray` startup) to `ZincApp`.
    pub fn install_initial_tray(&mut self, tray: crate::tray::SystemTrayHandle, force_tray: bool) {
        if let Some(mut existing) = self.tray.take() {
            existing.stop();
        }
        self.tray = Some(tray);
        self.last_tray_ports = None;
        self.tray_start_failed = false;
        self.force_tray = force_tray;
    }

    /// Returns true if a platform system tray icon is currently active and able to restore Zinc.
    pub fn has_active_tray(&self) -> bool {
        self.tray
            .as_ref()
            .is_some_and(crate::tray::SystemTrayHandle::is_active)
    }

    /// Stop and remove the platform system tray icon, if running.
    pub fn stop_tray(&mut self) {
        if let Some(mut tray) = self.tray.take() {
            tray.stop();
        }
        self.last_tray_ports = None;
    }

    /// Stop the active global hotkey listener, if running.
    pub fn stop_global_hotkey(&mut self) {
        if let Some(mut hk) = self.global_hotkey.take() {
            hk.stop();
        }
    }

    /// Sync the system tray lifecycle, refresh its tooltip, drain pending tray commands, and
    /// bring the desktop window to the foreground when an external word processor requests a
    /// Citation Picker or Document Preferences dialog.
    /// Returns `true` when the standalone floating integration dialog window is open or an
    /// interactive word-processor dialog is pending, so the host poll loop uses a fast cadence.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn has_active_integration_dialog_window(&self, cx: &App) -> bool {
        self.integration_dialog_window.is_some()
            || self.integration_dialog_opening.is_some()
            || matches!(
                self.state.read(cx).open_dialog,
                Some(ActiveDialog::IntegrationDialog(_))
            )
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn close_integration_dialog_window(&mut self, cx: &mut Context<Self>) {
        self.integration_dialog_opening = None;
        if let Some(handle) = self.integration_dialog_window.take() {
            let _ = handle.update(cx, |_view, win, cx| {
                win.on_window_should_close(cx, |_, _| true);
                win.remove_window();
            });
        }
        self.integration_dialog_id = None;
        self.integration_dialog_last_kind = None;
        self.integration_dialog_close_after = None;
        self.integration_dialog_pinned = false;
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn close_edge_cite_windows(&mut self, cx: &mut Context<Self>) {
        self.edge_cite_handle_opening = None;
        self.edge_cite_sidebar_opening = None;
        if let Some(handle) = self.edge_cite_handle_window.take() {
            let _ = handle.update(cx, |_view, win, cx| {
                win.on_window_should_close(cx, |_, _| true);
                win.remove_window();
            });
        }
        if let Some(handle) = self.edge_cite_sidebar_window.take() {
            let _ = handle.update(cx, |_view, win, cx| {
                win.on_window_should_close(cx, |_, _| true);
                win.remove_window();
            });
        }
        self.edge_cite_sidebar_last_width = None;
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn sync_edge_cite_panel(&mut self, cx: &mut Context<Self>) {
        static AUTOMATION_OR_TEST: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let is_automation_or_test = *AUTOMATION_OR_TEST.get_or_init(|| {
            cfg!(test)
                || std::env::var_os("ZN_AUTOMATION").is_some()
                || std::env::var_os("ZN_TEST_MODE").is_some()
        });
        let (is_demo, edge_enabled, sidebar_open, sidebar_width) = {
            let st = self.state.read(cx);
            (
                st.is_demo,
                st.universal_picker_edge_tab_enabled,
                st.edge_cite_sidebar_open,
                st.edge_cite_sidebar_width,
            )
        };
        // The demo leaves no tab on the edge of the screen, but shows the sidebar when asked to.
        if (is_demo && !sidebar_open)
            || is_automation_or_test
            || !edge_enabled
            || crate::last_sync::is_waiting(cx)
        {
            self.close_edge_cite_windows(cx);
            return;
        }

        if sidebar_open {
            self.edge_cite_handle_opening = None;
            if let Some(handle) = self.edge_cite_handle_window.take() {
                let _ = handle.update(cx, |_view, win, cx| {
                    win.on_window_should_close(cx, |_, _| true);
                    win.remove_window();
                });
            }
            if let Some(handle) = self.edge_cite_sidebar_window {
                if handle.update(cx, |_, _, _| ()).is_ok() {
                    sync_edge_cite_sidebar_window_width(
                        &handle,
                        sidebar_width,
                        &mut self.edge_cite_sidebar_last_width,
                        cx,
                    );
                    return;
                }
                self.edge_cite_sidebar_window = None;
                self.edge_cite_sidebar_last_width = None;
                self.state
                    .update(cx, |st, cx| st.set_edge_cite_sidebar_open(false, cx));
                return;
            }
            if self.edge_cite_sidebar_opening.is_some() {
                return;
            }
            let app = cx.weak_entity();
            self.edge_cite_sidebar_opening = Some(open_edge_cite_sidebar_window(
                self.state.clone(),
                cx,
                move |opened, cx| {
                    let _ = app.update(cx, |app, _| {
                        app.edge_cite_sidebar_opening = None;
                        match opened {
                            Ok(handle) => {
                                app.edge_cite_sidebar_window = Some(handle);
                                app.edge_cite_sidebar_last_width =
                                    Some(clamp_edge_cite_sidebar_width(sidebar_width));
                            }
                            Err(err) => {
                                log::warn!(
                                    "zinc-gpui: failed to open docked edge citation sidebar: {err}"
                                );
                            }
                        }
                    });
                },
            ));
        } else {
            self.edge_cite_sidebar_opening = None;
            if let Some(handle) = self.edge_cite_sidebar_window.take() {
                let _ = handle.update(cx, |_view, win, cx| {
                    win.on_window_should_close(cx, |_, _| true);
                    win.remove_window();
                });
            }
            self.edge_cite_sidebar_last_width = None;
            if let Some(handle) = self.edge_cite_handle_window {
                if handle.update(cx, |_, _, _| ()).is_ok() {
                    return;
                }
                self.edge_cite_handle_window = None;
            }
            if self.edge_cite_handle_opening.is_some() {
                return;
            }
            let app = cx.weak_entity();
            self.edge_cite_handle_opening = Some(open_edge_cite_handle_window(
                self.state.clone(),
                cx,
                move |opened, cx| {
                    let _ = app.update(cx, |app, _| {
                        app.edge_cite_handle_opening = None;
                        match opened {
                            Ok(handle) => app.edge_cite_handle_window = Some(handle),
                            Err(err) => {
                                log::warn!(
                                    "zinc-gpui: failed to open docked edge citation handle: {err}"
                                );
                            }
                        }
                    });
                },
            ));
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn sync_integration_dialog_window(&mut self, cx: &mut Context<Self>) {
        if crate::last_sync::is_waiting(cx) {
            return;
        }
        let (pending, picker_pinned) = {
            let st = self.state.read(cx);
            let pending = match st.open_dialog.clone() {
                Some(ActiveDialog::IntegrationDialog(p)) => Some(p),
                _ => None,
            };
            (pending, st.universal_picker_pinned)
        };

        if let Some(pending) = pending {
            self.integration_dialog_close_after = None;
            // The dialog may have changed by the time the window exists; the next call, with
            // the window there, brings it up to date.
            if self.integration_dialog_opening.is_some() {
                return;
            }
            let want_pinned =
                pending.kind == zn_ui_state::UNIVERSAL_CITE_DIALOG_KIND && picker_pinned;
            let same_id = self.integration_dialog_id.as_deref() == Some(pending.id.as_str());
            let kind_changed =
                self.integration_dialog_last_kind.as_deref() != Some(pending.kind.as_str());
            let pin_changed = self.integration_dialog_pinned != want_pinned;

            let (editing_existing, is_note) = integration_dialog_payload_flags(&pending.payload);

            let mut reused_view: Option<Entity<IntegrationDialogView>> = None;
            if let Some(handle) = self.integration_dialog_window {
                if pin_changed && !cfg!(target_os = "windows") {
                    // On Linux (Wayland LayerShell vs Normal) and macOS (PopUp vs Normal),
                    // window kind is fixed at creation: seamlessly swap windows while keeping
                    // the active dialog and view state intact without cancelling.
                    reused_view = handle
                        .update(cx, |_view, win, cx| {
                            win.on_window_should_close(cx, |_, _| true);
                            win.remove_window();
                            cx.entity()
                        })
                        .ok();
                    self.integration_dialog_window = None;
                } else {
                    let updated = handle.update(cx, |view, win, cx| {
                        if !same_id {
                            let (_, w, h) = integration_dialog_window_spec(
                                &pending.kind,
                                editing_existing,
                                is_note,
                            );
                            let title = integration_dialog_window_title(
                                &pending.kind,
                                editing_existing,
                                is_note,
                            );
                            win.set_window_title(title.as_ref());
                            // The view sizes the Citation Manager's window itself.
                            if (kind_changed || pending.kind == "citation")
                                && pending.kind != zn_ui_state::UNIVERSAL_CITE_DIALOG_KIND
                            {
                                win.resize(gpui::size(px(w), px(h)));
                            }
                            let fh = view.input_focus_handle(cx);
                            win.focus(&fh, cx);
                            win.activate_window();
                            // On macOS, avoid `cx.activate(true)` when reusing the floating picker so
                            // the main library window stays behind; `win.activate_window()` focuses
                            // only this floating window.
                            #[cfg(not(target_os = "macos"))]
                            cx.activate(true);
                            cx.notify();
                        }
                    });
                    if updated.is_ok() {
                        if !same_id {
                            self.integration_dialog_id = Some(pending.id.clone());
                            self.integration_dialog_last_kind = Some(pending.kind.clone());
                            crate::win_native::force_show_and_lift_title("Zinc — ", false);
                            if want_pinned {
                                crate::win_native::set_window_topmost_by_title("Zinc — ", true);
                            }
                        } else if pin_changed {
                            crate::win_native::set_window_topmost_by_title("Zinc — ", want_pinned);
                        }
                        self.integration_dialog_pinned = want_pinned;
                        return;
                    }
                    // Window was closed externally — clear stale handle and reopen below.
                    self.integration_dialog_window = None;
                }
            }

            let app = cx.weak_entity();
            let state = self.state.clone();
            self.integration_dialog_opening = Some(open_integration_dialog_window_with_view(
                state,
                &pending.kind.clone(),
                None,
                reused_view,
                cx,
                move |opened, cx| {
                    let _ = app.update(cx, |app, _| {
                        app.integration_dialog_opening = None;
                        match opened {
                            Ok(handle) => {
                                app.integration_dialog_window = Some(handle);
                                app.integration_dialog_id = Some(pending.id);
                                app.integration_dialog_last_kind = Some(pending.kind);
                                app.integration_dialog_pinned = want_pinned;
                            }
                            Err(err) => {
                                log::warn!(
                                    "zinc-gpui: failed to open floating citation window: {err}"
                                );
                            }
                        }
                    });
                },
            ));
            return;
        }

        // No pending dialog — close the floating window after a brief grace period so chained
        // `prefs` → `citation` dialogs reuse the same window without flickering.
        if self.integration_dialog_window.is_some() || self.integration_dialog_opening.is_some() {
            let now = std::time::Instant::now();
            let grace_ms = if self.integration_dialog_last_kind.as_deref() == Some("prefs") {
                650
            } else {
                80
            };
            let deadline = *self
                .integration_dialog_close_after
                .get_or_insert_with(|| now + std::time::Duration::from_millis(grace_ms));
            if now >= deadline {
                self.close_integration_dialog_window(cx);
            }
        }
    }

    pub fn poll_desktop_integrations(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (is_demo, bg_mode, zotero_port_active, word_port_active) = {
            let st = self.state.read(cx);
            (
                st.is_demo,
                st.zotero_compat_settings().background_mode,
                st.service_status.zotero_port_state
                    == zn_engine_ctl::zotero_compat::ZoteroPortState::Active,
                st.service_status.word_processor_port_state
                    == zn_engine_ctl::zotero_compat::ZoteroPortState::Active,
            )
        };

        let is_automation = std::env::var("ZN_AUTOMATION").is_ok();
        let allow_tray = !is_demo && !is_automation;

        if self.last_background_mode != Some(bg_mode) {
            if self.last_background_mode
                == Some(zn_engine_ctl::zotero_compat::BackgroundServiceMode::SystemTray)
                && bg_mode != zn_engine_ctl::zotero_compat::BackgroundServiceMode::SystemTray
            {
                self.force_tray = false;
            }
            if bg_mode != zn_engine_ctl::zotero_compat::BackgroundServiceMode::SystemTray {
                self.tray_start_failed = false;
            }
            self.last_background_mode = Some(bg_mode);
        }

        let want_tray = allow_tray
            && (self.force_tray
                || bg_mode == zn_engine_ctl::zotero_compat::BackgroundServiceMode::SystemTray);

        if want_tray && self.tray.is_none() && !self.tray_start_failed {
            let initial_status = crate::tray::TrayStatus {
                zotero_port_active,
                word_port_active,
                tooltip: crate::tray::format_tray_tooltip(zotero_port_active, word_port_active),
            };
            let news = self.state.read(cx).window_news();
            match crate::tray::SystemTrayHandle::start(initial_status, news) {
                Ok(handle) => {
                    self.tray = Some(handle);
                    self.last_tray_ports = Some((zotero_port_active, word_port_active));
                }
                Err(err) => {
                    log::debug!("zinc-gpui: system tray unavailable ({err})");
                    self.tray_start_failed = true;
                }
            }
        } else if !want_tray && self.tray.is_some() {
            self.stop_tray();
        }

        if let Some(ref tray) = self.tray {
            let current_ports = (zotero_port_active, word_port_active);
            if self.last_tray_ports != Some(current_ports) {
                tray.update_status(crate::tray::TrayStatus {
                    zotero_port_active,
                    word_port_active,
                    tooltip: crate::tray::format_tray_tooltip(zotero_port_active, word_port_active),
                });
                self.last_tray_ports = Some(current_ports);
            }
        }

        let tray_commands = self
            .tray
            .as_ref()
            .map(crate::tray::SystemTrayHandle::drain_commands)
            .unwrap_or_default();
        for cmd in tray_commands {
            match cmd {
                crate::tray::TrayCommand::ShowWindow => {
                    Self::activate_desktop_window(window, cx);
                }
                crate::tray::TrayCommand::OpenCitePicker => {
                    // Open ONLY the standalone floating citation picker — never lift the main library window.
                    self.state
                        .update(cx, |s, cx| s.open_universal_cite_picker(cx));
                }
                crate::tray::TrayCommand::OpenSettings => {
                    Self::activate_desktop_window(window, cx);
                    self.state
                        .update(cx, |s, cx| s.open_settings(Some("integrations"), cx));
                }
                crate::tray::TrayCommand::Quit => {
                    if let Some(ref flag) = self.explicit_quit {
                        flag.store(true, Ordering::SeqCst);
                    }
                    self.close_edge_cite_windows(cx);
                    self.close_integration_dialog_window(cx);
                    self.stop_global_hotkey();
                    self.stop_tray();
                    cx.defer(crate::last_sync::quit);
                    return;
                }
            }
        }

        // Sync global hotkey listener for Universal Floating Citation Picker ("SmartCite Anywhere")
        if allow_tray {
            let (hk_enabled, hk_shortcut) = {
                let st = self.state.read(cx);
                (
                    st.universal_picker_hotkey_enabled,
                    st.universal_picker_hotkey.clone(),
                )
            };
            if hk_enabled {
                let need_restart = self
                    .global_hotkey
                    .as_ref()
                    .is_none_or(|h| h.shortcut() != hk_shortcut);
                if need_restart {
                    self.stop_global_hotkey();
                    self.global_hotkey = Some(crate::global_hotkey::GlobalHotkeyHandle::start(
                        &hk_shortcut,
                        self.state.read(cx).window_news(),
                    ));
                }
                if let Some(ref hk) = self.global_hotkey {
                    let status = hk.status();
                    let works = !matches!(
                        status,
                        crate::global_hotkey::GlobalHotkeyStatus::Unavailable { .. }
                            | crate::global_hotkey::GlobalHotkeyStatus::Limited { .. }
                    );
                    let status_text = status.display_summary();
                    if self.state.read(cx).universal_hotkey_status != status_text {
                        self.state
                            .update(cx, |s, cx| s.set_universal_hotkey_status(status_text, works, cx));
                    }
                    if hk.take_triggered() {
                        // Open ONLY the floating citation picker without lifting the main library window.
                        self.state
                            .update(cx, |s, cx| s.open_universal_cite_picker(cx));
                    }
                }
            } else {
                if self.global_hotkey.is_some() {
                    self.stop_global_hotkey();
                }
                let disabled = zn_i18n::t(zn_i18n::MsgId::FirstRunBadgeDisabled).to_string();
                if self.state.read(cx).universal_hotkey_status != disabled {
                    self.state.update(cx, |s, cx| {
                        s.set_universal_hotkey_status(disabled, true, cx)
                    });
                }
            }
        }

        // Interactive word-processor dialogs are hosted in their own compact floating OS window
        // by `sync_integration_dialog_window` (invoked outside `window.update` so `cx.open_window`
        // never re-enters an active main-window borrow), keeping the main library hidden/behind.
        if self.state.read(cx).pending_window_activate {
            let _ = self
                .state
                .update(cx, |s, _| s.take_pending_window_activate());
        }

        // "Open in Zinc" (browser connector, Word, a local API client) brings the library
        // window to the front, where the list already shows the revealed item.
        if self
            .state
            .update(cx, |s, _| s.take_pending_reveal_activate())
        {
            Self::activate_desktop_window(window, cx);
        }
    }

    fn activate_desktop_window(window: &mut Window, cx: &mut Context<Self>) {
        cx.activate(true);
        window.activate_window();
        crate::win_native::force_show_and_lift(false);
    }

    // -----------------------------------------------------------------------
    // Wave 2 desktop AI Chat sidebar host integration surface
    // -----------------------------------------------------------------------

    /// Returns whether the optional desktop AI Chat sidebar is currently open.
    pub fn is_chat_sidebar_open(&self) -> bool {
        self.chat_sidebar.open
    }

    /// Returns the current clamped width (logical px) of the AI Chat sidebar.
    pub fn chat_sidebar_width(&self) -> f32 {
        chat_sidebar::clamp_chat_sidebar_width(self.chat_sidebar.width)
    }

    /// Toggles visibility of the optional desktop AI Chat sidebar across Library and Reader.
    pub fn toggle_chat_sidebar(&mut self, cx: &mut Context<Self>) {
        self.set_chat_sidebar_open(!self.chat_sidebar.open, cx);
    }

    /// Explicitly opens or closes the desktop AI Chat sidebar. It does not open while AI Chat
    /// is off.
    pub fn set_chat_sidebar_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if open && !self.state.read(cx).ai_chat.enabled {
            return;
        }
        if self.chat_sidebar.open != open {
            self.chat_sidebar.open = open;
            if open {
                self.ensure_chat_runtime(cx);
                let shown = self.state.read(cx).chats.shown;
                let id = shown.unwrap_or_else(|| self.add_chat(false, cx));
                self.redraw_chats();
                self.ensure_chat_pump(cx);
                self.sync_chat_context(cx);
                self.resume_chat(id);
            } else {
                // Its Stop button goes with it.
                self.stop_answer_reading(cx);
            }
            cx.notify();
        }
    }

    /// Test hook: puts an answer into the chat.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn push_chat_answer_for_test(&mut self, id: &str, markdown: &str, cx: &mut Context<Self>) {
        if let Some(chat) = self.chats.first_mut() {
            chat.ctrl.push_answer_for_test(id, markdown);
            chat.dirty = true;
            cx.notify();
        }
    }

    /// Test hook: the chat's view, once it has been opened.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn chat_view_for_test(&self) -> Option<Entity<zn_chat_ui::ChatSidebarView>> {
        self.chats.first().and_then(|chat| chat.view.clone())
    }

    fn stop_answer_reading(&mut self, cx: &mut Context<Self>) {
        #[cfg(not(target_arch = "wasm32"))]
        for chat in &mut self.chats {
            chat.ctrl.stop_explaining();
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(reader) = &self.answer_reader {
            reader.update(cx, |r, cx| r.stop(cx));
        }
        #[cfg(target_arch = "wasm32")]
        let _ = cx;
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn answer_reader(&mut self, cx: &mut Context<Self>) -> Entity<crate::answer_reader::AnswerReader> {
        if let Some(reader) = &self.answer_reader {
            return reader.clone();
        }
        let state = self.state.clone();
        let reader = cx.new(|_| crate::answer_reader::AnswerReader::new(state));
        cx.observe(&reader, |app, reader, cx| {
            for view in app.chats.iter().filter_map(|chat| chat.view.clone()) {
                let status = reader
                    .read(cx)
                    .status()
                    .map(|(id, speech)| (id.to_owned(), speech));
                view.update(cx, |v, cx| {
                    let status = status.as_ref().map(|(id, speech)| (id.as_str(), speech.clone()));
                    v.set_answer_speech(status, cx);
                });
            }
        })
        .detach();
        self.answer_reader = Some(reader.clone());
        reader
    }

    /// Acts on what the chat asks about reading aloud. `false` for every other event, which is
    /// the controller's.
    #[cfg(not(target_arch = "wasm32"))]
    fn take_reading_event(
        &mut self,
        chat: u64,
        event: &zn_chat_ui::ChatSidebarEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        use zn_chat_ui::ChatSidebarEvent as Event;
        match event {
            Event::ReadAnswer { message_id } => {
                let options = self.state.read(cx).read_aloud.speech_options();
                let choice = self.answer_voice(cx);
                let pieces = self
                    .chat(chat)
                    .and_then(|chat| chat.view.as_ref())
                    .and_then(|v| v.read(cx).spoken_answer(message_id, &options));
                if let Some(pieces) = pieces {
                    let id = message_id.clone();
                    self.answer_reader(cx)
                        .update(cx, |r, cx| r.start(id, pieces, choice, cx));
                }
            }
            Event::ExplainAnswer { message_id } => {
                let answer = self
                    .chat(chat)
                    .and_then(|chat| chat.view.as_ref())
                    .and_then(|v| v.read(cx).answer_markdown(message_id).map(str::to_owned));
                if let Some(answer) = answer {
                    self.stop_answer_reading(cx);
                    let id = message_id.clone();
                    self.answer_reader(cx).update(cx, |r, cx| r.prepare(id, cx));
                    if let Some(chat) = self.chat_mut(chat) {
                        chat.ctrl.explain_answer(message_id.clone(), &answer);
                    }
                }
            }
            Event::PauseAnswer => {
                self.answer_reader(cx).update(cx, |r, cx| r.pause(cx));
            }
            Event::ResumeAnswer => {
                self.answer_reader(cx).update(cx, |r, cx| r.resume(cx));
            }
            Event::StopAnswer => self.stop_answer_reading(cx),
            Event::SetAnswerVoice { voice } => {
                let id = voice.id();
                self.state.update(cx, |st, cx| {
                    st.ai_chat.answer_voice = id.to_owned();
                    st.save_prefs_now();
                    cx.notify();
                });
                self.show_answer_voice(cx);
            }
            // These also end a paper the assistant started reading.
            Event::NewChat | Event::CancelTurn { .. } => {
                self.stop_answer_reading(cx);
                self.stop_assistant_reading(cx);
                return false;
            }
            _ => return false,
        }
        true
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn tell_chat_the_reading_voice(&mut self, cx: &mut Context<Self>) {
        // Loads the keys of online voices, and lists the voices, when not done yet.
        self.state
            .update(cx, |st, cx| st.refresh_read_aloud_voices(false, cx));
        let st = self.state.read(cx);
        let voice = match (st.read_aloud_voice(), st.paid_read_aloud_voice()) {
            (None, _) => zn_chat_broker::ReadingVoice::Missing(
                "Zinc has no voice yet. The user can set one up in Settings > Read Aloud."
                    .to_owned(),
            ),
            (Some(_), Some(name)) => zn_chat_broker::ReadingVoice::Paid(name),
            (Some(_), None) => zn_chat_broker::ReadingVoice::Free,
        };
        for chat in &mut self.chats {
            chat.ctrl.set_reading_voice(voice.clone());
        }
    }

    /// Opens a paper's PDF in Zinc and reads the passage the assistant was asked for.
    #[cfg(not(target_arch = "wasm32"))]
    fn read_paper_aloud(
        &mut self,
        reading: &zn_chat_broker::PaperReading,
        cx: &mut Context<Self>,
    ) {
        self.stop_answer_reading(cx);
        let (attachment, item) = (&reading.attachment_key, &reading.item_key);
        let title = self
            .state
            .read(cx)
            .items
            .iter()
            .find(|i| i.key == *item)
            .map_or_else(|| item.clone(), |i| i.title.clone());
        // In Zinc's own reader, also when PDFs open in another program.
        self.state.update(cx, |st, cx| {
            st.open_attachment_tab(attachment, &title, item, cx);
        });
        let state = self.state.clone();
        self.sync_reader_views(&state, cx);
        let tab = {
            let st = self.state.read(cx);
            st.reader_tabs
                .iter()
                .find(|t| t.id == *attachment)
                .map(|t| t.id.clone())
        };
        if let Some(reader) = tab.and_then(|id| self.reader_views.get(&id).cloned()) {
            let (start, end) = (reading.place.start, reading.place.end);
            reader.update(cx, |r, cx| r.read_passage(start, end, cx));
        }
    }

    fn stop_assistant_reading(&mut self, cx: &mut Context<Self>) {
        let readers: Vec<_> = self.reader_views.values().cloned().collect();
        for reader in readers {
            reader.update(cx, |r, cx| r.stop_assistant_reading(cx));
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn answer_voice(&self, cx: &App) -> zn_chat_ui::AnswerVoice {
        zn_chat_ui::AnswerVoice::from_id(&self.state.read(cx).ai_chat.answer_voice)
    }

    /// Tells the chat's settings which voice reads answers.
    #[cfg(not(target_arch = "wasm32"))]
    fn show_answer_voice(&mut self, cx: &mut Context<Self>) {
        let voice = self.answer_voice(cx);
        let server_ready = self
            .state
            .read(cx)
            .read_aloud
            .providers
            .ready()
            .contains(&zn_ui_state::read_aloud::ProviderKind::Compatible);
        for view in self.chats.iter().filter_map(|chat| chat.view.clone()) {
            view.update(cx, |v, cx| v.set_answer_voice(voice, server_ready, cx));
        }
    }

    /// Tells the chats on screen what is selected and open.
    fn sync_chat_context(&mut self, cx: &App) {
        let visible = self.visible_chats(cx);
        if visible.is_empty() {
            return;
        }
        let host_ctx = self.chat_context_snapshot(cx);
        let st = self.state.read(cx);
        let (col_key, col_name) = match &st.view {
            zn_ui_state::LibraryView::Collection(k) => {
                let name = st
                    .collections
                    .iter()
                    .find(|c| c.key == *k)
                    .map(|c| c.name.clone());
                (Some(k.clone()), name)
            }
            _ => (None, None),
        };
        // An open paper may belong to another library than the list.
        let open_paper = chat_sidebar::reading_tab(st)
            .and_then(|tab| st.reader_tabs.iter().find(|t| t.id == tab))
            .map(|t| t.item_key.as_str());
        let library = match open_paper {
            Some(key) if self.chat_paper_library.as_ref().is_some_and(|(k, _)| k == key) => {
                self.chat_paper_library.as_ref().map_or(st.library_id, |(_, library)| *library)
            }
            Some(key) => {
                let library = st
                    .db()
                    .query_rows(
                        "SELECT library_id FROM items WHERE key = ?",
                        &[zn_base::traits::SqlValue::Text(key.to_owned())],
                    )
                    .ok()
                    .and_then(|rows| rows.first().and_then(|r| r.get_i64("library_id")))
                    .unwrap_or(st.library_id);
                self.chat_paper_library = Some((key.to_owned(), library));
                library
            }
            None => st.library_id,
        };
        let group = (library != zn_chat_broker::USER_LIBRARY)
            .then(|| st.libraries.iter().find(|l| l.id == library))
            .flatten()
            .map(|l| l.name.as_str());
        for chat in self.chats.iter_mut().filter(|chat| visible.contains(&chat.id)) {
            chat.ctrl.set_library(library as u64, group);
            chat.ctrl.set_context(to_ui_chat_context(&host_ctx));
            chat.ctrl.set_active_collection(col_key.clone(), col_name.clone());
            chat.dirty = true;
        }
    }

    /// Tells the chat the reader's page and highlighted text. The reader does not announce
    /// these, so the chat's timer asks.
    fn sync_chat_reading(&mut self, cx: &App) {
        let visible = self.visible_chats(cx);
        let st = self.state.read(cx);
        let Some(tab_id) = chat_sidebar::reading_tab(st) else {
            return;
        };
        let (Some(reader), Some(tab)) = (
            self.reader_views.get(tab_id),
            st.reader_tabs.iter().find(|t| t.id == tab_id),
        ) else {
            return;
        };
        if self.chat_byline.as_ref().map(|(key, _)| key) != Some(&tab.item_key) {
            let byline = st
                .items
                .iter()
                .find(|i| i.key == tab.item_key)
                .and_then(short_byline);
            self.chat_byline = Some((tab.item_key.clone(), byline));
        }
        let (page, highlight) = reader.read(cx).looking_at();
        for chat in self.chats.iter_mut().filter(|chat| visible.contains(&chat.id)) {
            chat.ctrl.set_looking_at(
                Some(page),
                self.chat_byline.as_ref().and_then(|(_, b)| b.as_deref()),
                highlight.as_ref().map(|(page, text)| (*page, &**text)),
            );
        }
    }

    /// Attaches these items to the next question of a chat: this one, or the one in front. Opens
    /// the sidebar when there is none.
    fn attach_to_chat(&mut self, keys: &[String], chat: Option<u64>, cx: &mut Context<Self>) {
        let front = chat.or_else(|| self.front_chat(cx));
        if front.is_none() {
            self.set_chat_sidebar_open(true, cx);
        }
        let Some(id) = front.or_else(|| self.front_chat(cx)) else {
            return;
        };
        let st = self.state.read(cx);
        let mut papers = paper_refs(st, keys);
        if papers.len() < keys.len() {
            // Not in the list now, for example an attachment row: the key says which it is.
            let found: HashSet<&str> = papers.iter().map(|p| p.item_key.as_str()).collect();
            let missing: Vec<zn_chat_ui::SelectionItemRef> = keys
                .iter()
                .filter(|k| !found.contains(k.as_str()))
                .map(|key| zn_chat_ui::SelectionItemRef {
                    item_key: key.clone(),
                    title: key.clone(),
                    creators_summary: None,
                    year: None,
                })
                .collect();
            papers.extend(missing);
        }
        if let Some(chat) = self.chat_mut(id) {
            chat.ctrl.attach_papers(papers);
        }
        cx.notify();
    }

    fn pick_chat_files(&mut self, chat: u64, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(zn_ui_theme::tr(zn_i18n::MsgId::AppAttachLabel)),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = chosen.await else {
                return;
            };
            let _ = this.update(cx, |app, _| {
                if let Some(chat) = app.chat_mut(chat) {
                    chat.ctrl.attach_paths(paths);
                }
            });
        })
        .detach();
    }

    /// What all chats use: the way to the library, and the state of semantic search.
    fn ensure_chat_runtime(&mut self, cx: &mut Context<Self>) {
        if self.chat_db_tx.is_some() {
            return;
        }
        // One live DB executor forwarding closures to the foreground GPUI task.
        // The foreground polling task itself is only spawned once AI Chat is enabled.
        let (db_tx, db_rx) = std::sync::mpsc::channel();
        self.chat_db_tx = Some(db_tx);
        self.chat_db_rx = Some(std::sync::Arc::new(std::sync::Mutex::new(db_rx)));
        let st = self.state.read(cx);
        let initial = if st.semantic.enabled && !st.semantic.arena.is_empty() {
            Some((st.semantic.endpoint_url.clone(), st.active_embedder_model_version()))
        } else {
            None
        };
        if let Ok(mut g) = self.chat_semantic_snap.lock() {
            *g = initial;
        }
    }

    /// The controller of a new chat.
    /// When `ai_chat.enabled` is `false`, starts zero discovery, threads, processes, or sockets.
    fn new_chat_controller(
        &mut self,
        id: u64,
        cx: &mut Context<Self>,
    ) -> crate::chat_controller::ChatController {
        self.ensure_chat_runtime(cx);
        let (
            enabled,
            selected_agent_id,
            custom_agent,
            acknowledged_agents,
            search_folders,
            chosen_options,
            attachments_base_dir,
        ) = {
            let st = self.state.read(cx);
            let custom = st.ai_chat.custom_executable.as_ref().map(|exe| {
                crate::chat_controller::CustomAgentSetting {
                    name: st
                        .ai_chat
                        .custom_name
                        .clone()
                        .unwrap_or_else(|| {
                            zn_i18n::t(zn_i18n::MsgId::AppChatCustomAssistant).to_string()
                        }),
                    executable: exe.clone(),
                    args: st.ai_chat.custom_args.clone(),
                    env: st.ai_chat.custom_env.clone(),
                }
            });
            (
                st.ai_chat.enabled,
                st.ai_chat
                    .selected_agent_id
                    .clone()
                    .filter(|id| !matches!(id.as_str(), "gemini" | "gemini-cli")),
                custom,
                st.ai_chat.acknowledged_agents.clone(),
                st.ai_chat.search_folders.clone(),
                st.ai_chat.chosen_options.clone(),
                st.attachments_base_dir.clone(),
            )
        };

        // Dedicated empty working directory inside Zinc's app data dir (never the library folder).
        let workspace_dir = zn_ui_theme::platform::app_data_dir().join("ai-chat-workspace");
        let addons_dir = zn_ui_theme::platform::app_data_dir().join("ai-chat-addons");

        struct AppStateDbExecutor {
            tx: std::sync::Mutex<
                std::sync::mpsc::Sender<
                    Box<dyn FnOnce(&dyn zn_base::traits::SqlBackend) + Send + 'static>,
                >,
            >,
        }
        impl zn_chat_broker::LibraryExecutor for AppStateDbExecutor {
            fn with_backend(
                &self,
                f: Box<dyn FnOnce(&dyn zn_base::traits::SqlBackend) + Send + 'static>,
            ) {
                if let Ok(tx) = self.tx.lock() {
                    let _ = tx.send(f);
                }
            }
        }
        let db_tx = self.chat_db_tx.clone().expect("made by ensure_chat_runtime");
        let executor = std::sync::Arc::new(AppStateDbExecutor {
            tx: std::sync::Mutex::new(db_tx),
        });
        struct AppQueryEmbedder {
            snap: std::sync::Arc<std::sync::Mutex<Option<(String, String)>>>,
        }
        impl zn_chat_broker::QueryEmbedder for AppQueryEmbedder {
            fn embed_query(&self, text: &str) -> Option<(Vec<f32>, String)> {
                let (endpoint_url, model_version) = {
                    let g = self.snap.lock().ok()?;
                    g.clone()?
                };
                zn_ui_state::backend::semantic_search::embed_query_for_chat(
                    text,
                    &endpoint_url,
                    &model_version,
                )
            }
        }
        let query_embedder: std::sync::Arc<dyn zn_chat_broker::QueryEmbedder> =
            std::sync::Arc::new(AppQueryEmbedder {
                snap: std::sync::Arc::clone(&self.chat_semantic_snap),
            });
        let mut ctrl = crate::chat_controller::ChatController::new(
            crate::chat_controller::ChatControllerConfig {
                // A further chat does not look for the assistants again.
                enabled: enabled && self.chats.is_empty(),
                selected_agent_id,
                custom_agent,
                acknowledged_agents,
                search_folders,
                chosen_options,
                workspace_dir,
                addons_dir,
                addon_http: None,
                library_id: 1,
                attachments_base_dir,
                executor,
                library_db_path: self.state.read(cx).db_path_for_readonly(),
                discovery_override: None,
                custom_path_env: None,
                session_ttl_ms: None,
                connect_timeout_ms: None,
                query_embedder: Some(query_embedder),
                library_tools: None,
            },
        );
        let st = self.state.read(cx);
        ctrl.set_helper_model(st.ai_chat.helper_model.clone());
        ctrl.set_plugin_host(st.plugin_host());
        ctrl.set_local_server(st.local_server_access(), st.services_starting());
        ctrl.set_chat_id(id);
        if let Some(first) = self.chats.first() {
            ctrl.start_beside(&first.ctrl);
        }
        ctrl
    }

    fn ensure_chat_db_task(&mut self, cx: &mut Context<Self>) {
        if self.chat_db_task.is_some() {
            return;
        }
        let Some(db_rx) = self.chat_db_rx.clone() else {
            return;
        };
        let state_for_db = self.state.clone();
        let db_task = cx.spawn(async move |_this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(12))
                    .await;
                let mut batch = Vec::new();
                if let Ok(rx) = db_rx.lock() {
                    while let Ok(job) = rx.try_recv() {
                        batch.push(job);
                    }
                }
                if !batch.is_empty() {
                    let _ = state_for_db.update(cx, |st, _| {
                        for job in batch {
                            job(st.db());
                        }
                    });
                }
            }
        });
        self.chat_db_task = Some(db_task);
    }

    fn ensure_chat_pump(&mut self, cx: &mut Context<Self>) {
        if self.chat_pump_task.is_some() {
            return;
        }
        let task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(32))
                    .await;
                let keep_running = this
                    .update(cx, |app, cx| {
                        app.pump_chat_once(cx);
                        !app.chats.is_empty()
                    })
                    .unwrap_or(false);
                if !keep_running {
                    let _ = this.update(cx, |app, _| {
                        app.chat_pump_task = None;
                    });
                    break;
                }
            }
        });
        self.chat_pump_task = Some(task);
    }

    fn pump_chat_once(&mut self, cx: &mut Context<Self>) {
        self.sync_chat_reading(cx);
        for id in self.chats.iter().map(|chat| chat.id).collect::<Vec<_>>() {
            self.pump_chat(id, cx);
        }
    }

    fn pump_chat(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(chat) = self.chat(id) else {
            return;
        };
        let mut events = chat.view.as_ref().map(|v| v.read(cx).drain_events()).unwrap_or_default();
        events.retain(|ev| {
            !self.take_chats_event(id, &ev.event, cx) && !self.take_reading_event(id, &ev.event, cx)
        });
        // Said with each question what reading aloud would cost.
        if events
            .iter()
            .any(|ev| matches!(ev.event, zn_chat_ui::ChatSidebarEvent::SubmitPrompt { .. }))
        {
            self.tell_chat_the_reading_voice(cx);
        }
        // It may have been closed by one of them.
        let Some(chat) = self.chat_mut(id) else {
            return;
        };
        for ev in events {
            chat.ctrl.handle_event(ev);
        }
        let changed = chat.ctrl.poll();
        let actions = chat.ctrl.drain_host_actions();
        if changed {
            chat.dirty = true;
            let (title, asks) = (chat.ctrl.title(), chat.ctrl.waits_for_user());
            self.state.update(cx, |st, cx| st.set_chat_state(id, title, asks, cx));
            cx.notify();
        }
        for action in actions {
            match action {
                crate::chat_controller::HostAction::OpenCitation(target) => {
                    let _ = self.navigate_chat_citation(
                        &target.item_key,
                        target.locator.as_deref(),
                        cx,
                    );
                }
                crate::chat_controller::HostAction::CloseSidebar => {
                    self.set_chat_sidebar_open(false, cx);
                }
                crate::chat_controller::HostAction::PickFiles => self.pick_chat_files(id, cx),
                crate::chat_controller::HostAction::ReadExplanation { message_id, result } => {
                    let options = self.state.read(cx).read_aloud.speech_options();
                    let pieces =
                        result.map(|text| zn_chat_ui::speech::spoken_markdown(&text, &options));
                    let choice = self.answer_voice(cx);
                    self.answer_reader(cx)
                        .update(cx, |r, cx| r.prepared(&message_id, pieces, choice, cx));
                }
                crate::chat_controller::HostAction::ReadPaper(reading) => {
                    self.read_paper_aloud(&reading, cx);
                }
                crate::chat_controller::HostAction::LibraryCommitted => {
                    self.state
                        .update(cx, |st, cx| st.reload_after_chat_commit(cx));
                }
                crate::chat_controller::HostAction::PersistPrefs {
                    enabled,
                    selected_agent_id,
                    custom_agent,
                    acknowledged_agents,
                    search_folders,
                    chosen_options,
                    helper_model,
                } => {
                    let shared = crate::chat_controller::SharedSettings {
                        acknowledged_agents: acknowledged_agents.clone(),
                        search_folders: search_folders.clone(),
                        custom_agent: custom_agent.clone(),
                        chosen_options: chosen_options.clone(),
                        helper_model: helper_model.clone(),
                    };
                    for other in self.chats.iter_mut().filter(|chat| chat.id != id) {
                        other.ctrl.take_shared_settings(&shared);
                    }
                    self.state.update(cx, |st, cx| {
                        st.ai_chat.enabled = enabled;
                        st.ai_chat.selected_agent_id = selected_agent_id;
                        st.ai_chat.acknowledged_agents = acknowledged_agents;
                        st.ai_chat.search_folders = search_folders;
                        st.ai_chat.chosen_options = chosen_options;
                        st.ai_chat.helper_model = helper_model;
                        match custom_agent {
                            Some(c) => {
                                st.ai_chat.custom_name = Some(c.name);
                                st.ai_chat.custom_executable = Some(c.executable);
                                st.ai_chat.custom_args = c.args;
                                st.ai_chat.custom_env = c.env;
                            }
                            None => {
                                st.ai_chat.custom_name = None;
                                st.ai_chat.custom_executable = None;
                                st.ai_chat.custom_args.clear();
                                st.ai_chat.custom_env.clear();
                            }
                        }
                        st.save_prefs_now();
                        cx.notify();
                    });
                }
            }
        }
        // Keep the foreground DB task aligned with the enabled state regardless of whether AI
        // Chat was toggled from Settings or from the sidebar.
        if self.chats.iter().any(|chat| chat.ctrl.is_enabled()) {
            self.ensure_chat_db_task(cx);
        } else {
            self.chat_db_task = None;
        }
    }

    fn ensure_chat_view(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.chat(id).is_none_or(|chat| chat.view.is_some()) {
            return;
        }
        if !self.ely_initialized {
            self.ely_initialized = true;
            if let Err(err) = ely_core::init(cx) {
                log::error!("AI Chat UI init failed: {err}");
            }
            let tokens_copy = cx.global::<ThemeTokens>().clone();
            sync_ely_theme(&tokens_copy, cx);
        }
        let host_ctx = self.chat_context_snapshot(cx);
        let initial_snapshot = self
            .chat_mut(id)
            .map(|chat| {
                chat.ctrl.set_context(to_ui_chat_context(&host_ctx));
                chat.ctrl.snapshot()
            })
            .unwrap_or_default();
        let paste_dir = zn_ui_theme::platform::app_data_dir().join("ai-chat-pasted");
        remove_old_pasted_pictures(paste_dir.clone());
        let view = cx.new(|cx| {
            zn_chat_ui::ChatSidebarView::new(
                window,
                cx,
                zn_chat_ui::ChatSidebarConfig {
                    initial_snapshot,
                    paste_dir: Some(paste_dir),
                    ..Default::default()
                },
            )
        });
        let elastic = self.state.read(cx).elastic_scrolling;
        let drag = self.chat_dragging();
        view.update(cx, |v, cx| {
            v.set_elastic_scrolling(elastic, cx);
            v.set_drag_chat(drag);
        });
        if let Some(chat) = self.chat_mut(id) {
            chat.view = Some(view);
        }
        self.sync_chat_prompts(cx);
        self.ensure_chat_pump(cx);
    }

    /// Gives AI Chat the prompts plugins offer now.
    #[cfg(not(target_arch = "wasm32"))]
    fn sync_chat_prompts(&mut self, cx: &mut Context<Self>) {
        let offered = self.state.read(cx).plugin_chat_prompts();
        for chat in &mut self.chats {
            if let Some(view) = &chat.view
                && offered != chat.prompts
            {
                let shown = crate::chat_context::prompts_for_chat(&offered);
                view.update(cx, |v, cx| v.set_plugin_prompts(shown, cx));
                chat.prompts = offered.clone();
            }
        }
    }

    /// Brings the chats on screen up to date.
    fn draw_chats(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for id in self.visible_chats(cx) {
            self.ensure_chat_view(id, window, cx);
            self.draw_chat(id, window, cx);
        }
        self.show_chat_tabs(cx);
        // An answer that left its chat is not read on.
        let gone = self.answer_reader.as_ref().is_some_and(|r| {
            r.read(cx).status().is_some_and(|(id, _)| {
                let views = self.chats.iter().filter_map(|chat| chat.view.as_ref());
                !views.into_iter().any(|view| view.read(cx).has_message(id))
            })
        });
        if gone {
            self.stop_answer_reading(cx);
        }
    }

    fn draw_chat(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let is_front = self.front_chat(cx) == Some(id);
        let Some(chat) = self.chats.iter_mut().find(|chat| chat.id == id && chat.dirty) else {
            return;
        };
        let Some(view) = chat.view.clone() else {
            return;
        };
        chat.dirty = false;
        let ctrl = &mut chat.ctrl;
        let pending_quotes = match is_front {
            true => std::mem::take(&mut self.queued_chat_quotes),
            false => Vec::new(),
        };
        let snap = ctrl.snapshot();
        let mut quote_items = Vec::new();
        if !pending_quotes.is_empty() {
            let st_read = self.state.read(cx);
            for q in pending_quotes {
                let paper_title = st_read
                    .items
                    .iter()
                    .find(|it| it.key == q.item_key)
                    .map(|it| it.title.clone())
                    .unwrap_or_else(|| q.item_key.clone());
                let short_author = st_read
                    .items
                    .iter()
                    .find(|it| it.key == q.item_key)
                    .and_then(short_byline);
                let is_figure = q.kind == zn_ui_state::ChatQuoteKind::Figure;
                let loc = q
                    .locator
                    .clone()
                    .unwrap_or_else(|| format!("p={}", q.page + 1));
                let cite_uri = format!("cite:{}#{loc}", q.item_key);
                let short_label = match q.kind {
                    zn_ui_state::ChatQuoteKind::Figure => {
                        if let Some(f) = loc.strip_prefix("fig=") {
                            format!("Fig. {f}")
                        } else {
                            format!("Fig., p. {}", q.page_label)
                        }
                    }
                    zn_ui_state::ChatQuoteKind::Table => {
                        if let Some(t) = loc.strip_prefix("tbl=") {
                            format!("Table {t}")
                        } else {
                            format!("Table, p. {}", q.page_label)
                        }
                    }
                    _ => match short_author {
                        Some(a) => format!("{a}, p. {}", q.page_label),
                        None => format!("p. {}", q.page_label),
                    },
                };
                let out_of_scope = !ctrl.limit_allows(&q.item_key);
                ctrl.note_quoted_paper(&q.item_key, &paper_title);
                quote_items.push(zn_chat_ui::ChatQuoteItem {
                    cite_uri,
                    item_key: q.item_key,
                    locator: Some(loc),
                    short_label,
                    paper_title,
                    section: q.section,
                    page_label: Some(q.page_label),
                    text: q.text,
                    context_before: None,
                    context_after: None,
                    is_figure,
                    out_of_scope,
                });
            }
        }
        view.update(cx, |v, cx| {
            if let Err(err) = v.apply_snapshot(snap, window, cx) {
                log::error!("AI Chat snapshot rejected: {err}");
                v.set_status_banner(
                    Some(zn_ui_theme::tr(zn_i18n::MsgId::AppChatRefreshFailed).to_string()),
                    cx,
                );
            }
            if !quote_items.is_empty() {
                v.add_composer_quotes(quote_items, window, cx);
            }
            v.set_composer_quote_scope_membership(true, |key| ctrl.limit_allows(key), cx);
        });
        self.show_answer_voice(cx);
    }

    fn shutdown_chats(&mut self) {
        self.chat_pump_task = None;
        // Before the chat's threads are joined: one of them may wait for the library, which only
        // this thread could give it. Without a receiver its request fails at once.
        self.chat_db_task = None;
        self.chat_db_rx = None;
        self.chat_db_tx = None;
        for mut chat in self.chats.drain(..) {
            chat.ctrl.shutdown();
        }
    }

    /// Sets the sidebar width, clamped to `CHAT_SIDEBAR_MIN_W..=CHAT_SIDEBAR_MAX_W`.
    pub fn set_chat_sidebar_width(&mut self, width: f32, cx: &mut Context<Self>) {
        let clamped = chat_sidebar::clamp_chat_sidebar_width(width);
        if (self.chat_sidebar.width - clamped).abs() > 0.1 {
            self.chat_sidebar.width = clamped;
            cx.notify();
        }
    }

    /// Test hook: the theme the chat sidebar draws with. Tests have no asset files, so the chat's
    /// own start-up stops early there.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    pub fn init_chat_theme_for_test(cx: &mut App) {
        ely_core::theme::Theme::init(cx);
    }

    /// Test hook: the message box of the chat sidebar.
    #[doc(hidden)]
    pub fn focus_chat_composer_for_test(&self, window: &mut Window, cx: &mut App) -> bool {
        let Some(view) = self.chats.first().and_then(|chat| chat.view.as_ref()) else {
            return false;
        };
        view.update(cx, |view, cx| view.focus_composer(window, cx));
        true
    }

    /// Test hook: whether the keys belong to the chat pane.
    #[doc(hidden)]
    pub fn chat_has_keys_for_test(&self, window: &Window, cx: &App) -> bool {
        self.chat_has_keys(window, cx)
    }

    /// Test hook: lets the chat ask whether a change is allowed, or takes the question away.
    #[doc(hidden)]
    pub fn ask_in_chat_for_test(&mut self, asks: bool, cx: &mut Context<Self>) {
        if let Some(chat) = self.chats.first_mut() {
            chat.ctrl.ask_for_test(asks);
            chat.dirty = true;
            cx.notify();
        }
    }

    /// Test hook: what the message box of the chat sidebar holds.
    #[doc(hidden)]
    pub fn chat_composer_text_for_test(&self, cx: &App) -> Option<String> {
        let view = self.chats.first()?.view.as_ref()?;
        Some(view.read(cx).composer().read(cx).text().to_string())
    }

    /// Reads the current Zinc selection and active reader metadata without touching SQLite.
    pub fn chat_context_snapshot(&self, cx: &App) -> chat_sidebar::HostChatContext {
        let st = self.state.read(cx);
        let selected_items = paper_refs(st, &st.selected_keys)
            .into_iter()
            .map(|p| chat_sidebar::HostSelectionItem {
                item_key: p.item_key,
                title: p.title,
                creators_summary: p.creators_summary,
                year: p.year,
            })
            .collect();
        let active_reader = chat_sidebar::reading_tab(st)
            .and_then(|id| st.reader_tabs.iter().find(|tab| tab.id == id))
            .map(|tab| chat_sidebar::HostReaderContext {
                item_key: tab.item_key.clone(),
                tab_id: tab.id.clone(),
                title: tab.title.clone(),
            });
        chat_sidebar::HostChatContext {
            selected_items,
            active_reader,
        }
    }

    /// Navigates to a broker-approved citation target inside Zinc's Library/Reader.
    ///
    /// Strictly validates `item_key` (8-char uppercase ASCII alphanumeric) and
    /// optional `locator` (`L120`, `L120-L124`, `fig=2`, `fig=S1`, `tbl=1`, `p=4`).
    /// Never opens arbitrary URLs or paths.
    pub fn navigate_chat_citation(
        &mut self,
        item_key: &str,
        locator: Option<&str>,
        cx: &mut Context<Self>,
    ) -> bool {
        if !chat_sidebar::is_valid_zinc_item_key(item_key) {
            return false;
        }
        if let Some(loc) = locator
            && !zn_chat_ui::is_valid_citation_locator(loc)
        {
            return false;
        }
        // A citation names the paper, or one of its files when that is not the main one.
        let (kind, parent) = self
            .state
            .read(cx)
            .db()
            .query_rows(
                "SELECT item_type, parent_key FROM items WHERE key = ? AND deleted = 0",
                &[zn_base::traits::SqlValue::Text(item_key.to_owned())],
            )
            .ok()
            .and_then(|rows| rows.into_iter().next())
            .map(|r| {
                let parent = r.get_str("parent_key").filter(|p| !p.is_empty());
                (r.get_str("item_type").unwrap_or_default().to_owned(), parent.map(str::to_owned))
            })
            .unwrap_or_default();
        let (item_key, file) = match &parent {
            Some(paper) if kind == "attachment" => (paper.as_str(), Some(item_key.to_owned())),
            _ => (item_key, None),
        };
        let main = zn_chat_broker::main_file(self.state.read(cx).db(), item_key).ok().flatten();
        let wanted_tab = file.clone().or(main);
        let is_open = |tab: &zn_ui_state::ReaderTabInfo| match &wanted_tab {
            Some(key) => tab.id == *key,
            None => tab.item_key == item_key,
        };
        let page_0based = chat_sidebar::parse_page_locator(locator).ok().flatten();
        // Resolve full evidence (line range / figure / table) when the paper's text is at hand.
        // Otherwise the reader looks the line up in the background.
        let pdf_path = {
            let st = self.state.read(cx);
            st.reader_tabs
                .iter()
                .find(|tab| is_open(tab))
                .and_then(|tab| tab.file_path.clone())
        };
        let resolved_jump = match (pdf_path.as_deref(), locator) {
            (Some(path), Some(loc)) => {
                crate::chat_controller::cached_paper_markdown(std::path::Path::new(path))
                    .and_then(|cached| cached.1.resolve(loc))
                    .map(zn_ui_reader::ReaderJump::from_evidence)
            }
            _ => None,
        };
        let jump_key = file.as_deref().unwrap_or(item_key);
        let pending = match (&resolved_jump, page_0based) {
            (Some(jump), _) => jump.to_pending(jump_key),
            (None, Some(page)) => {
                zn_ui_state::PendingReaderJump::for_page(jump_key, page, locator.map(str::to_owned))
            }
            (None, None) => {
                zn_ui_state::PendingReaderJump::for_page(jump_key, 0, locator.map(str::to_owned))
            }
        };
        let open_att = locator.map(|_| file.clone().unwrap_or_else(|| "primary".to_owned()));
        // If the citation targets a child note (not in the top-level list), reveal its parent paper.
        let reveal_key = match &parent {
            Some(paper) if kind == "note" && locator.is_none() => paper.clone(),
            _ => item_key.to_owned(),
        };
        let revealed = self.state.update(cx, |s, cx| {
            if locator.is_some() {
                s.pending_reader_evidence_jump = Some(pending.clone());
            }
            s.reveal_item_when_loaded(&reveal_key, open_att, cx)
        });
        if locator.is_some() {
            let reader_view = {
                let st = self.state.read(cx);
                st.reader_tabs
                    .iter()
                    .find(|tab| is_open(tab))
                    .and_then(|tab| self.reader_views.get(&tab.id).cloned())
            };
            if let Some(rv) = reader_view {
                rv.update(cx, |r, cx| match resolved_jump {
                    Some(jump) => r.jump_to_evidence(jump, cx),
                    None => r.jump_to_locator(pending, cx),
                });
            }
        }
        revealed
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn sync_ely_theme(tokens: &ThemeTokens, cx: &mut App) {
    let mode = if tokens.dark {
        ely_core::theme::Mode::Dark
    } else {
        ely_core::theme::Mode::Light
    };
    let mut palette = match mode {
        ely_core::theme::Mode::Light => ely_core::theme::Palette::light(false),
        ely_core::theme::Mode::Dark => ely_core::theme::Palette::dark(false),
    };
    palette.bg = tokens.background;
    palette.surface = tokens.card;
    palette.sunken = tokens.muted;
    palette.overlay = tokens.popover;
    palette.hover = tokens.accent;
    palette.active = tokens.secondary;
    palette.border = tokens.border;
    palette.border_strong = tokens.input;
    palette.fg = tokens.foreground;
    palette.fg_muted = tokens.muted_foreground;
    palette.fg_subtle = tokens.muted_foreground;
    palette.accent = tokens.primary;
    palette.accent_hover = tokens.primary_deep;
    palette.on_accent = tokens.primary_foreground;
    palette.focus = tokens.ring;
    palette.link = tokens.primary;
    palette.selection = tokens.primary_soft;
    // Zinc's ThemeTokens.success / .warning are soft surface backgrounds;
    // the foreground tokens carry the crisp icon/dot colors in both modes.
    palette.success = tokens.success_foreground;
    palette.warning = tokens.warning_foreground;
    palette.danger = tokens.destructive;
    palette.info = tokens.primary;
    let tint = if tokens.dark { 0.16 } else { 0.10 };
    palette.success_subtle = tokens.success;
    palette.warning_subtle = tokens.warning;
    palette.danger_subtle = tokens.destructive.opacity(tint);
    palette.info_subtle = tokens.primary.opacity(tint);
    ely_core::theme::Theme::set_palette(mode, Some(palette), cx);
    ely_core::theme::Theme::set_mode_now(mode, cx);
}

/// The listed items among `keys`, in their order.
#[cfg(not(target_arch = "wasm32"))]
fn paper_refs(st: &AppState, keys: &[String]) -> Vec<zn_chat_ui::SelectionItemRef> {
    if keys.is_empty() {
        return Vec::new();
    }
    // One pass over the list: thousands of items can be selected.
    let wanted: HashSet<&str> = keys.iter().map(String::as_str).collect();
    let found: HashMap<&str, &zn_ui_state::ItemSummary> = st
        .items
        .iter()
        .filter(|item| wanted.contains(item.key.as_str()))
        .map(|item| (item.key.as_str(), item))
        .collect();
    keys.iter()
        .filter_map(|key| found.get(key.as_str()))
        .map(|item| zn_chat_ui::SelectionItemRef {
            item_key: item.key.clone(),
            title: item.title.clone(),
            creators_summary: (!item.creators_summary.is_empty())
                .then(|| item.creators_summary.clone()),
            year: item.year,
        })
        .collect()
}

/// "Vaswani 2017" for a paper with an author.
#[cfg(not(target_arch = "wasm32"))]
fn short_byline(item: &zn_ui_state::ItemSummary) -> Option<String> {
    let author = item
        .creators_summary
        .split([',', ';'])
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    Some(match item.year.filter(|&y| y > 0) {
        Some(year) => format!("{author} {year}"),
        None => author.to_owned(),
    })
}

/// Pictures pasted into the chat are kept for a day, so an assistant can still read them.
#[cfg(not(target_arch = "wasm32"))]
fn remove_old_pasted_pictures(dir: std::path::PathBuf) {
    const KEEP: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);
    std::thread::spawn(move || {
        let Ok(files) = std::fs::read_dir(dir) else {
            return;
        };
        for file in files.flatten() {
            let old = file
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|t| t.elapsed().is_ok_and(|age| age > KEEP));
            if old && let Err(e) = std::fs::remove_file(file.path()) {
                log::debug!("could not remove an old pasted picture: {e}");
            }
        }
    });
}

#[cfg(not(target_arch = "wasm32"))]
fn to_ui_chat_context(ctx: &chat_sidebar::HostChatContext) -> zn_chat_ui::ChatContextSnapshot {
    zn_chat_ui::ChatContextSnapshot {
        selected_items: ctx
            .selected_items
            .iter()
            .map(|item| zn_chat_ui::SelectionItemRef {
                item_key: item.item_key.clone(),
                title: item.title.clone(),
                creators_summary: item.creators_summary.clone(),
                year: item.year,
            })
            .collect(),
        active_reader: ctx
            .active_reader
            .as_ref()
            .map(|r| zn_chat_ui::ReaderContextRef {
                item_key: r.item_key.clone(),
                attachment_key: None,
                title: r.title.clone(),
                current_page: None,
                total_pages: None,
            }),
        include_in_prompt: true,
    }
}

/// A library pane that keeps its last drawing until its own view is notified, so that a change in
/// one pane does not draw the others again.
///
/// A pane therefore has to call `cx.notify()` for everything it shows: a field of `AppState` that
/// it reads while rendering must be in its `*ObserveSnapshot`.
///
/// GPUI collects the accessibility tree anew for each frame, and a view that keeps its drawing
/// adds nothing to it. While a screen reader is connected, every pane is drawn on every frame.
fn pane_view<V: Render>(view: &Entity<V>, window: &Window) -> gpui::AnyElement {
    if window.is_a11y_active() {
        return view.clone().into_any_element();
    }
    view.clone()
        .cached(gpui::StyleRefinement::default().size_full())
        .into_any_element()
}

/// Hooks for the headless UI tests (`zn-ui-tests`). Not compiled into the app.
#[cfg(feature = "test-support")]
impl ZincApp {
    /// The item list view (tests ask whether the quick search box has the keyboard).
    pub fn test_items_pane(&self) -> &Entity<ItemsPaneView> {
        &self.items_pane
    }

    /// The popup menu and dialog layer (tests read how far the open menu has scrolled).
    pub fn test_overlay_host(&self) -> &Entity<OverlayHostView> {
        &self.overlay_host
    }

    /// Turn "Customise layout" on or off, as the keyboard shortcut does.
    pub fn test_set_layout_edit(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.dock_layout.edit_mode != on {
            self.toggle_layout_edit(cx);
        }
    }

    /// Drop an item pane section on a layout target, as dropping it on a drop zone does.
    pub fn test_drop_section(
        &mut self,
        section: ItemSection,
        target: DockDropTarget,
        cx: &mut Context<Self>,
    ) {
        self.handle_pane_drop(PaneSlot::Section(section), target, cx);
    }

    /// The "Move to" menu's "Below the item list" choice.
    pub fn test_menu_move_section(
        &mut self,
        section: ItemSection,
        dest: SectionDestination,
        cx: &mut Context<Self>,
    ) {
        self.state
            .update(cx, |s, cx| s.request_section_move(section, dest, cx));
    }

    /// Same as pressing "Reset" in the layout bar.
    pub fn test_reset_layout(&mut self, cx: &mut Context<Self>) {
        let effect = self.dock_layout.reset();
        self.apply_preset_effect(effect, cx);
    }

    /// The panes in each column and stack, left to right and top to bottom.
    pub fn test_layout(&self) -> Vec<Vec<Vec<PaneSlot>>> {
        self.dock_layout
            .columns
            .iter()
            .map(|col| col.iter().map(|st| st.panes.clone()).collect())
            .collect()
    }

    /// The panel showing `section` on its own, when there is one.
    pub fn test_section_panel(&self, section: ItemSection) -> Option<Entity<ItemPaneView>> {
        self.section_panes.get(&section).cloned()
    }
}

const DESKTOP_FULL_W: f32 = 1050.0;
const NARROW_COLLAPSE_W: f32 = 760.0;
/// The least width of the item list beside the other panes. Below `DESKTOP_FULL_W`, and beside the AI Chat, it can be
/// less.
const LIST_MIN_W: f32 = 320.0;
const ITEM_PANE_MIN_W: f32 = 260.0;
const SIDEBAR_MIN_W: f32 = 170.0;
const SIDEBAR_MAX_W: f32 = 440.0;
/// The most that the item pane takes of the window.
const ITEM_PANE_MAX_PART: f32 = 0.6;

/// The width to keep after a divider was dragged by `dx` to `next`. `before`: the width chosen before the drag. It stays
/// after a click with a hand that is not quite still, and at the limit of a small window for a larger one.
fn chosen_width(before: f32, dx: f32, next: f32, widest: f32) -> f32 {
    const STILL: f32 = 3.0;
    if dx.abs() < STILL {
        before
    } else if next >= widest {
        before.max(next)
    } else {
        next
    }
}

/// The columns that share the window, apart from the AI Chat.
#[derive(Debug, Clone, Copy)]
struct ColumnsShape {
    window_w: f32,
    columns: usize,
    sidebars: usize,
    /// The columns as wide as the item pane: more than one when a section has a column of its own.
    item_panes: usize,
}

/// How the width of a column is found, or `None` when nothing in it is shown.
fn column_width_kind(column: &[PaneStack], left_open: bool, right_open: bool) -> Option<ColumnWidthKind> {
    column
        .iter()
        .flat_map(|stack| &stack.panes)
        .filter(|&&slot| DockLayoutState::is_slot_visible(slot, left_open, right_open))
        .map(|slot| match slot {
            PaneSlot::ItemList => ColumnWidthKind::Flex,
            PaneSlot::Inspector | PaneSlot::Section(_) => ColumnWidthKind::Inspector,
            PaneSlot::Sidebar => ColumnWidthKind::Sidebar,
        })
        .max()
}

impl ColumnsShape {
    fn of(layout: &DockLayoutState, window_w: f32, left_open: bool, right_open: bool) -> Self {
        let mut shape = Self { window_w, columns: 0, sidebars: 0, item_panes: 0 };
        for column in &layout.columns {
            match column_width_kind(column, left_open, right_open) {
                Some(ColumnWidthKind::Sidebar) => shape.sidebars += 1,
                Some(ColumnWidthKind::Inspector) => shape.item_panes += 1,
                Some(ColumnWidthKind::Flex) => {}
                None => continue,
            }
            shape.columns += 1;
        }
        shape
    }

    /// What the columns beside the list can take, so that the list keeps `LIST_MIN_W`.
    fn beside_the_list(&self) -> f32 {
        self.window_w - 24.0 - 12.0 * self.columns.saturating_sub(1) as f32 - LIST_MIN_W
    }

    /// The widest a sidebar can be: the item pane keeps its least width.
    fn widest_sidebar(&self) -> f32 {
        let room = self.beside_the_list() - ITEM_PANE_MIN_W * self.item_panes as f32;
        (room / self.sidebars.max(1) as f32).clamp(SIDEBAR_MIN_W, SIDEBAR_MAX_W)
    }

    /// The widest the item pane can be: `ITEM_PANE_MAX_PART` of the window, or what the sidebars leave.
    fn widest_item_pane(&self, sidebar_w: f32) -> f32 {
        let room = self.beside_the_list() - sidebar_w * self.sidebars as f32;
        ((self.window_w * ITEM_PANE_MAX_PART).min(room) / self.item_panes.max(1) as f32).max(ITEM_PANE_MIN_W)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct ResponsiveLibraryPanes {
    left_open: bool,
    right_open: bool,
    sidebar_w: f32,
    inspector_w: f32,
    center_min_w: f32,
}

impl ZincApp {
    /// The width of AI Chat, with its resize handle and the border of its drop zone.
    #[cfg(not(target_arch = "wasm32"))]
    fn width_beside_library(&self) -> f32 {
        if self.chat_sidebar.open {
            self.chat_sidebar_width() + CHAT_HANDLE_W + 2.
        } else {
            0.
        }
    }

    #[cfg(target_arch = "wasm32")]
    fn width_beside_library(&self) -> f32 {
        0.
    }

    /// [`make_room_beside`] for AI Chat. A narrow window has its own rules.
    fn make_room_for_chat(
        &self,
        panes: ResponsiveLibraryPanes,
        library_w: f32,
        window_w: f32,
    ) -> (ResponsiveLibraryPanes, f32) {
        let beside = self.width_beside_library();
        if beside <= 0. || !library_w.is_finite() || library_w < NARROW_COLLAPSE_W {
            return (panes, 0.);
        }
        // In a split view, both halves give up their part.
        make_room_beside(panes, library_w * (1. - beside / window_w), &self.dock_layout)
    }
}

/// Fits the panes of the library into `available_w`, so that nothing is cut off: the item pane
/// gets narrower, then the sidebar. The item pane is hidden before it is too narrow to read. A
/// section in a column of its own is as wide as the item pane, and stays.
/// Also returns the width that the panes gave up.
fn make_room_beside(
    mut panes: ResponsiveLibraryPanes,
    available_w: f32,
    layout: &DockLayoutState,
) -> (ResponsiveLibraryPanes, f32) {
    const MIN_CENTER_W: f32 = 280.;
    const COMFORTABLE_INSPECTOR_W: f32 = 320.;
    const MIN_INSPECTOR_W: f32 = 280.;
    const GAP: f32 = 12.;
    let shape = |p: &ResponsiveLibraryPanes| ColumnsShape::of(layout, available_w, p.left_open, p.right_open);
    let sides = |p: &ResponsiveLibraryPanes| {
        let shape = shape(p);
        GAP + shape.sidebars as f32 * (p.sidebar_w + GAP) + shape.item_panes as f32 * (p.inspector_w + GAP)
    };
    // What each of `columns` has to give up.
    let missing = |p: &ResponsiveLibraryPanes, columns: usize| {
        (sides(p) + MIN_CENTER_W - available_w).max(0.) / columns.max(1) as f32
    };
    let shrink = |width: f32, min: f32, by: f32| width - by.min((width - min).max(0.));
    let narrower = |mut p: ResponsiveLibraryPanes, min_inspector_w: f32| {
        let ColumnsShape { sidebars, item_panes, .. } = shape(&p);
        if item_panes > 0 {
            p.inspector_w = shrink(p.inspector_w, COMFORTABLE_INSPECTOR_W, missing(&p, item_panes));
        }
        if sidebars > 0 {
            p.sidebar_w = shrink(p.sidebar_w, SIDEBAR_MIN_W, missing(&p, sidebars));
        }
        if item_panes > 0 {
            p.inspector_w = shrink(p.inspector_w, min_inspector_w, missing(&p, item_panes));
        }
        p
    };

    let before = sides(&panes);
    panes.center_min_w = panes.center_min_w.min(MIN_CENTER_W);
    let without_item_pane = ResponsiveLibraryPanes { right_open: false, ..panes };
    if shape(&without_item_pane).item_panes < shape(&panes).item_panes {
        panes = narrower(panes, MIN_INSPECTOR_W);
        if missing(&panes, 1) > 0.5 {
            panes = narrower(without_item_pane, ITEM_PANE_MIN_W);
        }
    } else {
        panes = narrower(panes, ITEM_PANE_MIN_W);
    }
    let given = before - sides(&panes);
    (panes, given)
}

/// Clamp effective sidebar/inspector visibility and widths at narrower viewport widths (`< 1050px`)
/// so the center item list never clips its toolbar or card action buttons, while leaving full
/// desktop layouts (`>= 1050px`) completely untouched.
#[cfg_attr(not(test), allow(dead_code))]
fn compute_responsive_library_panes(
    viewport_w: f32,
    left_open: bool,
    right_open: bool,
    sidebar_w: f32,
    inspector_w: f32,
) -> ResponsiveLibraryPanes {
    compute_responsive_library_panes_with_override(
        viewport_w,
        left_open,
        right_open,
        sidebar_w,
        inspector_w,
        None,
    )
}

/// Responsive layout computation supporting an explicit single-pane session toggle while the
/// viewport is in narrow mode (`< 760px`), so both sidebars auto-collapse by default (e.g. `620px`
/// browser side pane) while still letting the user toggle one side pane open at a clamped width.
fn compute_responsive_library_panes_with_override(
    viewport_w: f32,
    left_open: bool,
    right_open: bool,
    sidebar_w: f32,
    inspector_w: f32,
    narrow_override: Option<PaneSlot>,
) -> ResponsiveLibraryPanes {
    const MIN_CENTER_W: f32 = 460.0;
    const MIN_SIDEBAR_W: f32 = 170.0;
    const MIN_INSPECTOR_W: f32 = 240.0;
    const NARROW_MAX_SIDE_W: f32 = 220.0;
    const NARROW_SIDE_RATIO: f32 = 0.36;
    const CHROME_OVERHEAD_3COL: f32 = 36.0;
    const CHROME_OVERHEAD_2COL: f32 = 24.0;

    if !viewport_w.is_finite() || viewport_w <= 0.0 || viewport_w >= DESKTOP_FULL_W {
        return ResponsiveLibraryPanes {
            left_open,
            right_open,
            sidebar_w,
            inspector_w,
            center_min_w: LIST_MIN_W,
        };
    }

    // Narrow viewports (< 760px, e.g. a 620px side pane): auto-collapse both secondary panes by
    // default so the center list gets the full viewport width without clipping toolbar/card actions.
    // If the user explicitly toggles one open while narrow, keep the other closed and clamp its
    // width to min(220px, 36% of viewport) so the center pane is never crushed.
    if viewport_w < NARROW_COLLAPSE_W {
        let max_side_w = (viewport_w * NARROW_SIDE_RATIO).min(NARROW_MAX_SIDE_W);
        let (eff_left, eff_right, eff_sw, eff_iw) = match narrow_override {
            Some(PaneSlot::Sidebar) => {
                (true, false, sidebar_w.min(max_side_w).max(0.0), inspector_w)
            }
            Some(PaneSlot::Inspector) => {
                (false, true, sidebar_w, inspector_w.min(max_side_w).max(0.0))
            }
            _ => (false, false, sidebar_w, inspector_w),
        };
        let center_min_w = if eff_left {
            ((viewport_w - CHROME_OVERHEAD_2COL - eff_sw).max(160.0)).min(280.0)
        } else if eff_right {
            ((viewport_w - CHROME_OVERHEAD_2COL - eff_iw).max(160.0)).min(280.0)
        } else {
            (viewport_w - 24.0).clamp(180.0, 280.0)
        };
        return ResponsiveLibraryPanes {
            left_open: eff_left,
            right_open: eff_right,
            sidebar_w: eff_sw,
            inspector_w: eff_iw,
            center_min_w,
        };
    }

    // Medium-narrow viewports (760px .. 1049px): shrink sidebar/inspector cleanly and hide the
    // inspector if needed so the center item list always retains >= 460px.
    let mut eff_left = left_open;
    let mut eff_right = right_open;
    let mut eff_sw = sidebar_w;
    // A width chosen in a larger window should not push the sidebar to its least width.
    let mut eff_iw = inspector_w.min(viewport_w * ITEM_PANE_MAX_PART);

    if eff_left && eff_right {
        let avail_for_sides = (viewport_w - CHROME_OVERHEAD_3COL - MIN_CENTER_W).max(0.0);
        if eff_sw + eff_iw > avail_for_sides {
            if avail_for_sides >= MIN_SIDEBAR_W + MIN_INSPECTOR_W {
                let total = (eff_sw + eff_iw).max(1.0);
                let ratio = avail_for_sides / total;
                eff_sw = (eff_sw * ratio).max(MIN_SIDEBAR_W);
                eff_iw = (avail_for_sides - eff_sw).max(MIN_INSPECTOR_W);
                eff_sw = (avail_for_sides - eff_iw).max(MIN_SIDEBAR_W);
            } else {
                eff_right = false;
            }
        }
    }

    if eff_left && !eff_right {
        let avail_for_left = (viewport_w - CHROME_OVERHEAD_2COL - MIN_CENTER_W).max(0.0);
        if avail_for_left < MIN_SIDEBAR_W {
            eff_left = false;
        } else if eff_sw > avail_for_left {
            eff_sw = avail_for_left.max(MIN_SIDEBAR_W);
        }
    } else if !eff_left && eff_right {
        let avail_for_right = (viewport_w - CHROME_OVERHEAD_2COL - MIN_CENTER_W).max(0.0);
        if avail_for_right < MIN_INSPECTOR_W {
            eff_right = false;
        } else if eff_iw > avail_for_right {
            eff_iw = avail_for_right.max(MIN_INSPECTOR_W);
        }
    }

    let center_min_w = 280.0_f32.min((viewport_w - 24.0).max(180.0));

    ResponsiveLibraryPanes {
        left_open: eff_left,
        right_open: eff_right,
        sidebar_w: eff_sw,
        inspector_w: eff_iw,
        center_min_w,
    }
}

fn next_pane_slot(
    visible: &[PaneSlot],
    current: Option<PaneSlot>,
    reverse: bool,
) -> Option<PaneSlot> {
    if visible.is_empty() {
        return None;
    }
    let idx = current.and_then(|c| visible.iter().position(|&s| s == c));
    let next_idx = match idx {
        Some(i) if reverse => (i + visible.len() - 1) % visible.len(),
        Some(i) => (i + 1) % visible.len(),
        None if reverse => visible.len() - 1,
        None => 0,
    };
    visible.get(next_idx).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panes_make_room_for_the_chat_without_cutting_anything_off() {
        let full = || compute_responsive_library_panes(1400.0, true, true, 240.0, 390.0);
        // The usual chat width: nothing changes.
        let (usual, given) = make_room_beside(full(), 1400.0 - 368.0, &DockLayoutState::default());
        assert_eq!(
            (usual.sidebar_w, usual.inspector_w, given),
            (240.0, 390.0, 0.0)
        );
        for chat in [368.0_f32, 450.0, 520.0, 598.0, 648.0] {
            for window in [1100.0_f32, 1280.0, 1400.0, 1900.0] {
                let available = window - chat;
                let (p, given) = make_room_beside(full(), available, &DockLayoutState::default());
                let right = if p.right_open {
                    p.inspector_w + 12.0
                } else {
                    0.0
                };
                let center = available - 12.0 - (p.sidebar_w + 12.0) - right;
                // In a tiny window, the list takes what the narrowest sidebar leaves.
                let tiny = !p.right_open && p.sidebar_w == 170.0;
                assert!(
                    center >= 279.5 || (tiny && center > 250.0),
                    "window {window}, chat {chat}: {center}"
                );
                assert!(p.left_open && p.sidebar_w >= 170.0 && p.sidebar_w <= 240.0);
                assert!(p.inspector_w >= 280.0 && given >= 0.0);
            }
        }
        // As in a 1400 px window with a wide chat: narrower, and still there.
        let (wide, given) = make_room_beside(full(), 1400.0 - 598.0, &DockLayoutState::default());
        assert!(wide.right_open && wide.sidebar_w == 170.0);
        assert!((wide.inspector_w - 316.0).abs() < 0.01 && (given - 144.0).abs() < 0.01);
        // Too little room for three: the item pane goes, and the sidebar keeps its width.
        let (tight, _) = make_room_beside(full(), 1100.0 - 560.0, &DockLayoutState::default());
        assert!(!tight.right_open && tight.sidebar_w == 236.0);
    }

    #[test]
    fn responsive_library_panes_preserves_desktop_and_protects_narrow_center_list() {
        // Desktop >= 1050px (e.g. 1280px): 100% untouched
        let desktop = compute_responsive_library_panes(1280.0, true, true, 240.0, 360.0);
        assert!(desktop.left_open && desktop.right_open);
        assert_eq!(desktop.sidebar_w, 240.0);
        assert_eq!(desktop.inspector_w, 360.0);
        assert_eq!(desktop.center_min_w, 320.0);

        // Medium-narrow with room for 3 columns (960px): shrinks side panes so center keeps >= 460px
        let med_3col = compute_responsive_library_panes(960.0, true, true, 240.0, 360.0);
        assert!(med_3col.left_open && med_3col.right_open);
        assert!(960.0 - 36.0 - med_3col.sidebar_w - med_3col.inspector_w >= 459.5);
        assert!(med_3col.sidebar_w >= 170.0 && med_3col.inspector_w >= 240.0);

        // Medium-narrow (820px): hides inspector so sidebar + center list retain >= 460px
        let med_820 = compute_responsive_library_panes(820.0, true, true, 240.0, 360.0);
        assert!(med_820.left_open && !med_820.right_open);
        assert!(820.0 - 24.0 - med_820.sidebar_w >= 460.0);

        // Narrow side pane (620px < 760px): auto-hides BOTH sidebar and inspector by default
        let narrow_620 = compute_responsive_library_panes(620.0, true, true, 245.0, 360.0);
        assert!(!narrow_620.left_open && !narrow_620.right_open);

        // Narrow side pane (620px) with explicit user sidebar toggle: keeps inspector closed and
        // clamps sidebar width to min(220, 620 * 0.36) = 220px
        let narrow_620_sidebar = compute_responsive_library_panes_with_override(
            620.0,
            true,
            true,
            245.0,
            360.0,
            Some(PaneSlot::Sidebar),
        );
        assert!(narrow_620_sidebar.left_open && !narrow_620_sidebar.right_open);
        assert!((narrow_620_sidebar.sidebar_w - 220.0).abs() < 0.01);

        // Narrow side pane (620px) with explicit user inspector toggle: keeps sidebar closed and
        // clamps inspector width to min(220, 620 * 0.36) = 220px
        let narrow_620_inspector = compute_responsive_library_panes_with_override(
            620.0,
            true,
            true,
            245.0,
            360.0,
            Some(PaneSlot::Inspector),
        );
        assert!(!narrow_620_inspector.left_open && narrow_620_inspector.right_open);
        assert!((narrow_620_inspector.inspector_w - 220.0).abs() < 0.01);

        // Very narrow viewport (440px): hides both by default, and clamps override to 36% (158.4px)
        let tiny = compute_responsive_library_panes(440.0, true, true, 240.0, 360.0);
        assert!(!tiny.left_open && !tiny.right_open);
        let tiny_sidebar = compute_responsive_library_panes_with_override(
            440.0,
            true,
            true,
            240.0,
            360.0,
            Some(PaneSlot::Sidebar),
        );
        assert!(tiny_sidebar.left_open && !tiny_sidebar.right_open);
        assert!((tiny_sidebar.sidebar_w - (440.0 * 0.36)).abs() < 0.01);
    }

    #[test]
    fn the_columns_always_fit_in_the_window() {
        let shape = |window_w: usize, item_panes| ColumnsShape {
            window_w: window_w as f32,
            columns: 2 + item_panes,
            sidebars: 1,
            item_panes,
        };
        for item_panes in 1..=2 {
            // From the smallest window in which every column can have its least width.
            let smallest = shape(0, item_panes);
            let least = SIDEBAR_MIN_W + ITEM_PANE_MIN_W * item_panes as f32 - smallest.beside_the_list();
            for window_w in (least.max(DESKTOP_FULL_W) as usize..=3500).step_by(10) {
                for chosen in (170..=440).step_by(10) {
                    let shape = shape(window_w, item_panes);
                    let sidebar = (chosen as f32).min(shape.widest_sidebar());
                    let item_pane = shape.widest_item_pane(sidebar);
                    let list = shape.beside_the_list() + LIST_MIN_W - sidebar - item_pane * item_panes as f32;
                    assert!(list >= LIST_MIN_W - 0.01, "{shape:?}, sidebar {sidebar}, item pane {item_pane}: {list}");
                    assert!(item_pane * item_panes as f32 <= (window_w as f32 * 0.6).max(520.0));
                }
            }
        }
        assert!((shape(3000, 1).widest_item_pane(245.0) - 1800.0).abs() < 0.01);
    }

    #[test]
    fn a_wide_item_pane_makes_room_for_the_chat() {
        let panes = compute_responsive_library_panes(3000.0, true, true, 240.0, 1800.0);
        let (beside_chat, given) = make_room_beside(panes, 3000.0 - 900.0, &DockLayoutState::default());
        assert!(beside_chat.right_open && beside_chat.sidebar_w == 240.0);
        assert_eq!(beside_chat.inspector_w, 1544.0);
        assert_eq!(given, 1800.0 - 1544.0, "nothing is hidden");
    }

    #[test]
    fn every_column_as_wide_as_the_item_pane_makes_room_for_the_chat() {
        let column = |slot| vec![PaneStack::single(slot)];
        let mut layout = DockLayoutState::default();
        layout.columns.push(column(PaneSlot::Section(ItemSection::Tags)));
        for sections in 1..=2 {
            for left_open in [true, false] {
                for right_open in [true, false] {
                    // From the smallest window in which the list, the sidebar and the sections fit.
                    for available in (766 + 272 * (sections - 1)..=3000).step_by(7) {
                        let available = available as f32;
                        let panes = compute_responsive_library_panes(3000.0, left_open, right_open, 244.0, 600.0);
                        let (p, given) = make_room_beside(panes, available, &layout);
                        let columns = sections as f32 + f32::from(u8::from(p.right_open));
                        let left = if p.left_open { p.sidebar_w + 12.0 } else { 0.0 };
                        let list = available - 12.0 - left - columns * (p.inspector_w + 12.0);
                        assert!(list >= 279.5, "{available}: {list} for the list, {p:?}");
                        assert!(p.left_open == left_open && (right_open || !p.right_open));
                        assert!(p.inspector_w >= 260.0 && p.sidebar_w >= 170.0 && given >= 0.0);
                    }
                }
            }
            layout.columns.push(column(PaneSlot::Section(ItemSection::Notes)));
        }
    }

    #[test]
    fn a_width_chosen_in_a_larger_window_is_kept() {
        assert_eq!(chosen_width(1800.0, 1.0, 668.0, 668.0), 1800.0, "a click on the divider");
        assert_eq!(chosen_width(1800.0, -1.0, 667.0, 668.0), 1800.0, "a click on the divider");
        assert_eq!(chosen_width(1800.0, 50.0, 668.0, 668.0), 1800.0, "at the limit");
        assert_eq!(chosen_width(1800.0, -68.0, 600.0, 668.0), 600.0);
        assert_eq!(chosen_width(500.0, 168.0, 668.0, 668.0), 668.0);
        let chosen = |item_pane| compute_responsive_library_panes(1049.0, true, true, 440.0, item_pane).sidebar_w;
        assert_eq!(chosen(1800.0), chosen(1049.0 * ITEM_PANE_MAX_PART), "the sidebar keeps its part");
    }

    /// The main view with the citation picker asked for, and no window open yet.
    #[cfg(not(target_arch = "wasm32"))]
    fn app_with_citation_picker(
        cx: &mut gpui::TestAppContext,
    ) -> (Entity<AppState>, Entity<ZincApp>) {
        let db = zn_db::db::rusqlite_backend::RusqliteBackend::open_library(":memory:")
            .expect("in-memory library");
        let app_state =
            AppState::open_with_backend(Box::new(db), ":memory:".to_owned(), true, false)
                .expect("app state");
        cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
        let state = cx.update(|cx| cx.new(|_| app_state));
        let app = cx.update(|cx| cx.new(|cx| ZincApp::new(state.clone(), cx)));
        state.update(cx, |st, cx| st.open_universal_cite_picker(cx));
        (state, app)
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[gpui::test]
    fn one_citation_picker_opens_however_often_it_is_asked_for_while_opening(
        cx: &mut gpui::TestAppContext,
    ) {
        let (state, app) = app_with_citation_picker(cx);
        cx.update(|cx| {
            app.update(cx, |app, cx| {
                app.sync_integration_dialog_window(cx);
                app.sync_integration_dialog_window(cx);
                assert!(app.has_active_integration_dialog_window(cx));
            });
            assert!(cx.windows().is_empty(), "the window does not exist yet");
        });
        cx.run_until_parked();
        app.update(cx, |app, cx| app.sync_integration_dialog_window(cx));
        cx.run_until_parked();
        let first = cx.update(|cx| cx.windows());
        assert_eq!(first.len(), 1);

        // Pinning replaces the window (on Windows it keeps it), again only once.
        state.update(cx, |st, _| st.universal_picker_pinned = true);
        cx.update(|cx| {
            app.update(cx, |app, cx| {
                app.sync_integration_dialog_window(cx);
                app.sync_integration_dialog_window(cx);
            });
        });
        cx.run_until_parked();
        let pinned = cx.update(|cx| cx.windows());
        assert_eq!(pinned.len(), 1);
        assert_eq!(pinned == first, cfg!(target_os = "windows"));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[gpui::test]
    fn a_citation_picker_closed_while_opening_never_appears(cx: &mut gpui::TestAppContext) {
        let (_state, app) = app_with_citation_picker(cx);
        cx.update(|cx| {
            app.update(cx, |app, cx| {
                app.sync_integration_dialog_window(cx);
                app.close_integration_dialog_window(cx);
            });
        });
        cx.run_until_parked();
        assert!(cx.update(|cx| cx.windows().is_empty()));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[gpui::test]
    fn drag_out_starts_only_after_the_app_borrow_is_released(cx: &mut gpui::TestAppContext) {
        let started = Rc::new(std::cell::Cell::new(false));
        cx.update(|cx| {
            let flag = started.clone();
            start_after_app_borrow(cx, move || flag.set(true));
            assert!(
                !started.get(),
                "a message loop started here would run with the app borrowed"
            );
        });
        cx.run_until_parked();
        assert!(started.get());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[gpui::test]
    fn escape_keeps_the_first_run_page_until_a_library_is_chosen(cx: &mut gpui::TestAppContext) {
        let db = zn_db::db::rusqlite_backend::RusqliteBackend::open_library(":memory:")
            .expect("in-memory library");
        let mut app_state =
            AppState::open_with_backend(Box::new(db), ":memory:".to_owned(), true, false)
                .expect("app state");
        app_state.open_dialog = Some(ActiveDialog::FirstRun);
        cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
        let state = cx.update(|cx| cx.new(|_| app_state));
        let host = cx.update(|cx| cx.new(|cx| OverlayHostView::new(state.clone(), cx)));

        assert!(cx.update(|cx| dismiss_overlay(&state, &host, cx)));
        assert!(cx.read(|cx| matches!(state.read(cx).open_dialog, Some(ActiveDialog::FirstRun))));

        state.update(cx, |st, _| {
            st.open_dialog = Some(ActiveDialog::ShortcutHelp)
        });
        assert!(cx.update(|cx| dismiss_overlay(&state, &host, cx)));
        assert!(cx.read(|cx| state.read(cx).open_dialog.is_none()));
        assert!(!cx.update(|cx| dismiss_overlay(&state, &host, cx)));
    }

    #[test]
    fn f6_pane_cycling_moves_forward_and_backward() {
        let slots = [PaneSlot::Sidebar, PaneSlot::ItemList, PaneSlot::Inspector];
        assert_eq!(next_pane_slot(&slots, None, false), Some(PaneSlot::Sidebar));
        assert_eq!(
            next_pane_slot(&slots, Some(PaneSlot::Sidebar), false),
            Some(PaneSlot::ItemList)
        );
        assert_eq!(
            next_pane_slot(&slots, Some(PaneSlot::ItemList), false),
            Some(PaneSlot::Inspector)
        );
        assert_eq!(
            next_pane_slot(&slots, Some(PaneSlot::Inspector), false),
            Some(PaneSlot::Sidebar)
        );
        assert_eq!(
            next_pane_slot(&slots, Some(PaneSlot::Sidebar), true),
            Some(PaneSlot::Inspector)
        );
        assert_eq!(
            next_pane_slot(&slots, Some(PaneSlot::ItemList), true),
            Some(PaneSlot::Sidebar)
        );
    }

    #[test]
    fn f6_pane_cycling_skips_hidden_panes() {
        let only_list = [PaneSlot::ItemList];
        assert_eq!(
            next_pane_slot(&only_list, Some(PaneSlot::Sidebar), false),
            Some(PaneSlot::ItemList)
        );
        assert_eq!(
            next_pane_slot(&only_list, Some(PaneSlot::ItemList), false),
            Some(PaneSlot::ItemList)
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn edge_cite_sidebar_bounds_clamps_width_and_anchors_right() {
        let work = gpui::Bounds::new(
            gpui::point(px(100.), px(20.)),
            gpui::size(px(1600.), px(900.)),
        );

        let narrow = edge_cite_sidebar_bounds(work, 200.0);
        assert_eq!(f32::from(narrow.size.width), 320.0);
        assert_eq!(f32::from(narrow.origin.x), 100.0 + (1600.0 - 320.0));

        let custom = edge_cite_sidebar_bounds(work, 520.0);
        assert_eq!(f32::from(custom.size.width), 520.0);
        assert_eq!(f32::from(custom.origin.x), 100.0 + (1600.0 - 520.0));

        let wide = edge_cite_sidebar_bounds(work, 999.0);
        assert_eq!(f32::from(wide.size.width), 720.0);
        assert_eq!(f32::from(wide.origin.x), 100.0 + (1600.0 - 720.0));

        let non_finite = edge_cite_sidebar_bounds(work, f32::NAN);
        assert_eq!(f32::from(non_finite.size.width), 380.0);
    }
}
