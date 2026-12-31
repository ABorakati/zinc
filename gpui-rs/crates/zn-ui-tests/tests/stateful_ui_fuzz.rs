//! General stateful whole-app GPUI UI property fuzzer with automatic shrinking.
//!
//! Drives the full real `ZincApp` (top bar, sidebar, items list, item pane, reader tabs,
//! settings, overlays, popup menus, dialogs, layout editor, viewport resizing, and keyboard
//! shortcuts) inside a headless GPUI `VisualTestContext` backed by an isolated temporary SQLite
//! library (`TempLibraryFixture::seeded`), checking whole-app invariants after every step and
//! full GPUI frame draw.
//!
//! When any randomized sequence triggers a panic or invariant violation, the harness
//! automatically invokes `zn_ui_tests::prop_shrink::shrink_sequence` (Zeller's `ddmin` +
//! per-action argument shrinking) on fresh `ZincApp` instances to produce a minimal reproducer.
//!
//! Environment knobs:
//! - `ZN_UI_FUZZ_RUNS`: number of randomized whole-app sequences (default `8`)
//! - `ZN_UI_FUZZ_STEPS`: steps per sequence (default `28`)
//! - `ZN_UI_FUZZ_SEED`: explicit `u64` seed (decimal or `0x...` hex) or `random`
//! - `ZN_UI_FUZZ_CASE`: optional single case index to replay directly

use std::collections::{HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::Duration;

use gpui::{
    AppContext as _, Entity, Focusable, TestAppContext, VisualTestContext, point, px, size,
};
use serde_json::json;
use zn_gpui_app::ZincApp;
use zn_ui_state::{
    ActiveDialog, ActiveTab, AppState, GroupBy, LibraryView, MenuAction, PopupMenuItem,
    QuickSearchMode, ViewMode,
};
use zn_ui_tests::prop_shrink::{
    PropRng, ShrinkConfig, Shrinkable, format_shrunk_failure, resolve_case, resolve_runs,
    resolve_seed, shrink_sequence,
};
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture, seed_keys};
use zn_ui_theme::ThemeTokens;
use zn_ui_theme::tokens::ThemeMode;

const DEFAULT_SEED: u64 = 0x5A49_4E43_5549_0001;
const DEFAULT_RUNS: usize = 8;
const DEFAULT_STEPS: usize = 28;

const SETTINGS_SECTIONS: &[&str] = &[
    "appearance",
    "general",
    "sidebars",
    "layout",
    "reader",
    "read_aloud",
    "cite",
    "bbt",
    "sync",
    "files",
    "fulltext",
    "plugins",
    "ai",
    "integrations",
    "shortcuts",
    "updates",
    "advanced",
    "experimental",
    "about",
];

const EDITABLE_FIELDS: &[&str] = &[
    "title",
    "publicationTitle",
    "date",
    "DOI",
    "url",
    "abstractNote",
    "language",
    "volume",
    "pages",
];

const ITEM_TYPES: &[&str] = &[
    "journalArticle",
    "book",
    "conferencePaper",
    "preprint",
    "report",
    "webpage",
];

const CREATOR_TYPES: &[&str] = &["author", "editor", "contributor", "translator"];

const SAMPLE_TEXTS: &[&str] = &[
    "",
    "a",
    "Randomized Trial 2026",
    "التشخيص الطبي بالذكاء الاصطناعي",
    "מחקר קליני חדשני",
    "Müller & Østergaard — <script>alert(1)</script>",
    "10.1000/fuzz.2026.01",
    "https://example.org/paper?x=1&y=2",
    "A very long scholarly title spanning multiple lines with punctuation, numbers (12345), and Unicode — αβγδ",
];

const SAMPLE_TAGS: &[&str] = &[
    "Key Paper",
    "Methodology",
    "FuzzTag",
    "RTL-وسم",
    "Review",
    "To Read",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LibraryViewChoice {
    MyLibrary,
    Unfiled,
    Publications,
    Trash,
    Duplicates,
    Collection(usize),
    SavedSearch(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DialogKind {
    NewCollection,
    NewItem,
    AddByIdentifier,
    CustomizeCards,
    ImportFile,
    ExportLibrary,
    SavedSearchBuilder,
    DuplicateMerge,
    PluginManager,
    ShortcutHelp,
    WhatsNew,
    DiagnosticReport,
    FirstRun,
    SyncStatus,
    ReferenceUpdates,
    DocumentScanner,
    TagColorPicker,
}

impl DialogKind {
    const ALL: &'static [Self] = &[
        Self::NewCollection,
        Self::NewItem,
        Self::AddByIdentifier,
        Self::CustomizeCards,
        Self::ImportFile,
        Self::ExportLibrary,
        Self::SavedSearchBuilder,
        Self::DuplicateMerge,
        Self::PluginManager,
        Self::ShortcutHelp,
        Self::WhatsNew,
        Self::DiagnosticReport,
        Self::FirstRun,
        Self::SyncStatus,
        Self::ReferenceUpdates,
        Self::DocumentScanner,
        Self::TagColorPicker,
    ];

    fn into_active_dialog(self) -> ActiveDialog {
        match self {
            Self::NewCollection => ActiveDialog::NewCollection {
                parent_key: None,
                initial: String::new(),
            },
            Self::NewItem => ActiveDialog::NewItem {
                item_type: "journalArticle".into(),
            },
            Self::AddByIdentifier => ActiveDialog::AddByIdentifier,
            Self::CustomizeCards => ActiveDialog::CustomizeCards,
            Self::ImportFile => ActiveDialog::ImportFile,
            Self::ExportLibrary => ActiveDialog::ExportLibrary {
                scope: "library".into(),
            },
            Self::SavedSearchBuilder => ActiveDialog::SavedSearchBuilder,
            Self::DuplicateMerge => ActiveDialog::DuplicateMerge,
            Self::PluginManager => ActiveDialog::PluginManager,
            Self::ShortcutHelp => ActiveDialog::ShortcutHelp,
            Self::WhatsNew => ActiveDialog::WhatsNew,
            Self::DiagnosticReport => ActiveDialog::DiagnosticReport,
            Self::FirstRun => ActiveDialog::FirstRun,
            Self::SyncStatus => ActiveDialog::SyncStatus,
            Self::ReferenceUpdates => ActiveDialog::ReferenceUpdates,
            Self::DocumentScanner => ActiveDialog::DocumentScanner,
            Self::TagColorPicker => ActiveDialog::TagColorPicker {
                tag: "Key Paper".into(),
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SafeMenuAction {
    ToggleLeftSidebar,
    ToggleRightPane,
    ToggleMenubar,
    SetThemeLight,
    SetThemeDark,
    SetThemeSystem,
    OpenCustomizeCards,
    OpenSavedSearchBuilder,
    OpenDuplicateMerge,
    OpenPluginManager,
    OpenImportDialog,
    OpenExportDialog,
    OpenShortcutHelp,
    OpenWhatsNew,
    OpenDiagnosticReport,
    OpenSyncStatus,
    OpenDocumentScanner,
    RebuildSearchIndex,
    DuplicateSelected,
    ToggleStarSelected,
    RefreshSelectedCitekey,
}

impl SafeMenuAction {
    const ALL: &'static [Self] = &[
        Self::ToggleLeftSidebar,
        Self::ToggleRightPane,
        Self::ToggleMenubar,
        Self::SetThemeLight,
        Self::SetThemeDark,
        Self::SetThemeSystem,
        Self::OpenCustomizeCards,
        Self::OpenSavedSearchBuilder,
        Self::OpenDuplicateMerge,
        Self::OpenPluginManager,
        Self::OpenImportDialog,
        Self::OpenExportDialog,
        Self::OpenShortcutHelp,
        Self::OpenWhatsNew,
        Self::OpenDiagnosticReport,
        Self::OpenSyncStatus,
        Self::OpenDocumentScanner,
        Self::RebuildSearchIndex,
        Self::DuplicateSelected,
        Self::ToggleStarSelected,
        Self::RefreshSelectedCitekey,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeystrokeKind {
    Escape,
    Down,
    Up,
    Tab,
    Enter,
}

impl KeystrokeKind {
    const ALL: &'static [Self] = &[
        Self::Escape,
        Self::Down,
        Self::Up,
        Self::Tab,
        Self::Enter,
    ];

    fn as_str(self) -> &'static str {
        match self {
            Self::Escape => "escape",
            Self::Down => "down",
            Self::Up => "up",
            Self::Tab => "tab",
            Self::Enter => "enter",
        }
    }
}

/// A single whole-app UI interaction driven against `ZincApp`.
#[derive(Debug, Clone, PartialEq)]
enum UiAction {
    // Sidebar & navigation
    SetLibraryView(LibraryViewChoice),
    CreateCollection {
        name: String,
        under_existing: bool,
    },
    DeleteCollection(usize),
    TogglePinCollection(usize),
    ToggleLeftSidebar,
    ToggleRightPane,
    ToggleTagsSection,

    // Items list, selection, search, grouping & view modes
    SelectItem {
        index: usize,
        multi: bool,
        range: bool,
    },
    ToggleSelectAll,
    SetViewMode(ViewMode),
    SetGroupBy(GroupBy),
    SetSearchQuery {
        query: String,
        mode: QuickSearchMode,
    },
    ToggleTagFilter(usize),
    ToggleStar(usize),
    ToggleRead(usize),
    ToggleItemChildren(usize),
    CreateItem {
        item_type: String,
        title: String,
    },
    CreateChildNote(usize),
    MoveSelectedToTrash,
    RestoreSelectedFromTrash,

    // Item pane editing
    EditSelectedField {
        field: String,
        value: String,
    },
    AddTagToSelected(String),
    RemoveTagFromSelected(usize),
    AddSelectedToCollection(usize),
    ChangeSelectedCreatorType {
        creator_idx: usize,
        creator_type: String,
    },

    // Menus & dialogs & notifications
    OpenPopupMenu {
        x: f32,
        y: f32,
    },
    RunMenuAction(SafeMenuAction),
    CloseMenu,
    OpenDialog(DialogKind),
    CloseDialog,
    ToggleNotificationTray,

    // Settings & theme
    OpenSettings(usize),
    CloseSettings,
    SetThemeMode(ThemeMode),

    // Reader tabs
    OpenPdfTab,
    SwitchToLibraryTab,
    CloseActiveReaderTab,

    // Layout editor, viewport & keyboard
    SetLayoutEdit(bool),
    ResetLayout,
    ResizeViewport {
        width: u32,
        height: u32,
    },
    SendKeystroke(KeystrokeKind),
}

impl Shrinkable for UiAction {
    fn shrink(&self) -> Vec<Self> {
        match self {
            Self::CreateCollection {
                name,
                under_existing,
            } => {
                let mut out = Vec::new();
                if *under_existing {
                    out.push(Self::CreateCollection {
                        name: name.clone(),
                        under_existing: false,
                    });
                }
                for s in name.shrink() {
                    if !s.is_empty() {
                        out.push(Self::CreateCollection {
                            name: s,
                            under_existing: *under_existing,
                        });
                    }
                }
                out
            }
            Self::SetSearchQuery { query, mode } => {
                let mut out = Vec::new();
                for s in query.shrink() {
                    out.push(Self::SetSearchQuery {
                        query: s,
                        mode: *mode,
                    });
                }
                if *mode != QuickSearchMode::TitleCreatorYear {
                    out.push(Self::SetSearchQuery {
                        query: query.clone(),
                        mode: QuickSearchMode::TitleCreatorYear,
                    });
                }
                out
            }
            Self::CreateItem { item_type, title } => {
                let mut out = Vec::new();
                if item_type != "journalArticle" {
                    out.push(Self::CreateItem {
                        item_type: "journalArticle".into(),
                        title: title.clone(),
                    });
                }
                for s in title.shrink() {
                    out.push(Self::CreateItem {
                        item_type: item_type.clone(),
                        title: s,
                    });
                }
                out
            }
            Self::EditSelectedField { field, value } => value
                .shrink()
                .into_iter()
                .map(|v| Self::EditSelectedField {
                    field: field.clone(),
                    value: v,
                })
                .collect(),
            Self::AddTagToSelected(tag) => tag
                .shrink()
                .into_iter()
                .filter(|s| !s.is_empty())
                .map(Self::AddTagToSelected)
                .collect(),
            Self::SelectItem {
                index,
                multi,
                range,
            } => {
                let mut out = Vec::new();
                if *multi || *range {
                    out.push(Self::SelectItem {
                        index: *index,
                        multi: false,
                        range: false,
                    });
                }
                if *index > 0 {
                    out.push(Self::SelectItem {
                        index: 0,
                        multi: *multi,
                        range: *range,
                    });
                }
                out
            }
            Self::OpenSettings(idx) if *idx > 0 => vec![Self::OpenSettings(0)],
            Self::ResizeViewport { width, height } if (*width, *height) != (1280, 800) => {
                vec![Self::ResizeViewport {
                    width: 1280,
                    height: 800,
                }]
            }
            _ => Vec::new(),
        }
    }
}

fn gen_action(rng: &mut PropRng) -> UiAction {
    match rng.gen_usize(38) {
        0 => {
            let view = match rng.gen_usize(7) {
                0 => LibraryViewChoice::MyLibrary,
                1 => LibraryViewChoice::Unfiled,
                2 => LibraryViewChoice::Publications,
                3 => LibraryViewChoice::Trash,
                4 => LibraryViewChoice::Duplicates,
                5 => LibraryViewChoice::Collection(rng.gen_usize(6)),
                _ => LibraryViewChoice::SavedSearch(rng.gen_usize(3)),
            };
            UiAction::SetLibraryView(view)
        }
        1 => UiAction::CreateCollection {
            name: format!("FuzzCol-{}", rng.gen_usize(999)),
            under_existing: rng.gen_bool(),
        },
        2 => UiAction::DeleteCollection(rng.gen_usize(6)),
        3 => UiAction::TogglePinCollection(rng.gen_usize(6)),
        4 => UiAction::ToggleLeftSidebar,
        5 => UiAction::ToggleRightPane,
        6 => UiAction::ToggleTagsSection,
        7 | 8 => UiAction::SelectItem {
            index: rng.gen_usize(12),
            multi: rng.gen_usize(4) == 0,
            range: rng.gen_usize(5) == 0,
        },
        9 => UiAction::ToggleSelectAll,
        10 => UiAction::SetViewMode(if rng.gen_bool() {
            ViewMode::Cards
        } else {
            ViewMode::Table
        }),
        11 => UiAction::SetGroupBy(*rng.choose(GroupBy::ALL)),
        12 | 13 => UiAction::SetSearchQuery {
            query: (*rng.choose(SAMPLE_TEXTS)).to_owned(),
            mode: *rng.choose(QuickSearchMode::ALL),
        },
        14 => UiAction::ToggleTagFilter(rng.gen_usize(6)),
        15 => UiAction::ToggleStar(rng.gen_usize(10)),
        16 => UiAction::ToggleRead(rng.gen_usize(10)),
        17 => UiAction::ToggleItemChildren(rng.gen_usize(10)),
        18 => UiAction::CreateItem {
            item_type: (*rng.choose(ITEM_TYPES)).to_owned(),
            title: (*rng.choose(SAMPLE_TEXTS)).to_owned(),
        },
        19 => UiAction::CreateChildNote(rng.gen_usize(10)),
        20 => UiAction::MoveSelectedToTrash,
        21 => UiAction::RestoreSelectedFromTrash,
        22 | 23 => UiAction::EditSelectedField {
            field: (*rng.choose(EDITABLE_FIELDS)).to_owned(),
            value: (*rng.choose(SAMPLE_TEXTS)).to_owned(),
        },
        24 => UiAction::AddTagToSelected((*rng.choose(SAMPLE_TAGS)).to_owned()),
        25 => UiAction::RemoveTagFromSelected(rng.gen_usize(4)),
        26 => UiAction::AddSelectedToCollection(rng.gen_usize(6)),
        27 => UiAction::ChangeSelectedCreatorType {
            creator_idx: rng.gen_usize(3),
            creator_type: (*rng.choose(CREATOR_TYPES)).to_owned(),
        },
        28 => UiAction::OpenPopupMenu {
            x: rng.gen_range_f32(20.0, 900.0),
            y: rng.gen_range_f32(20.0, 650.0),
        },
        29 | 30 => UiAction::RunMenuAction(*rng.choose(SafeMenuAction::ALL)),
        31 => UiAction::CloseMenu,
        32 => UiAction::OpenDialog(*rng.choose(DialogKind::ALL)),
        33 => UiAction::CloseDialog,
        34 => UiAction::ToggleNotificationTray,
        35 => {
            if rng.gen_bool() {
                UiAction::OpenSettings(rng.gen_usize(SETTINGS_SECTIONS.len()))
            } else {
                UiAction::CloseSettings
            }
        }
        36 => match rng.gen_usize(5) {
            0 => UiAction::SetThemeMode(match rng.gen_usize(3) {
                0 => ThemeMode::Light,
                1 => ThemeMode::Dark,
                _ => ThemeMode::System,
            }),
            1 => UiAction::OpenPdfTab,
            2 => UiAction::SwitchToLibraryTab,
            3 => UiAction::CloseActiveReaderTab,
            _ => {
                if rng.gen_bool() {
                    UiAction::SetLayoutEdit(rng.gen_bool())
                } else {
                    UiAction::ResetLayout
                }
            }
        },
        _ => {
            if rng.gen_bool() {
                let widths = [420u32, 640, 780, 1024, 1280, 1600, 1920];
                let heights = [520u32, 640, 800, 960, 1080];
                UiAction::ResizeViewport {
                    width: *rng.choose(&widths),
                    height: *rng.choose(&heights),
                }
            } else {
                UiAction::SendKeystroke(*rng.choose(KeystrokeKind::ALL))
            }
        }
    }
}

fn gen_sequence(rng: &mut PropRng, steps: usize) -> Vec<UiAction> {
    (0..steps).map(|_| gen_action(rng)).collect()
}

struct FuzzRig<'a> {
    cx: &'a mut VisualTestContext,
    app: Entity<ZincApp>,
    state: Entity<AppState>,
    _fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

fn open_fuzz_rig<'a>(cx: &'a mut TestAppContext, label: &str) -> FuzzRig<'a> {
    let fixture = TempLibraryFixture::seeded(label).expect("seeded temp fixture");
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let app_state = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open seeded temp library");
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st = state.clone();
    let (app, vcx) = cx.add_window_view(move |_, cx| ZincApp::new(st, cx));
    vcx.simulate_resize(size(px(1280.0), px(800.0)));
    let mut rig = FuzzRig {
        cx: vcx,
        app,
        state,
        _fixture: fixture,
        _env: env,
    };
    let app_clone = rig.app.clone();
    rig.cx.update(|window, cx| {
        let handle = app_clone.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
    });
    rig.draw_frame();
    rig
}

impl FuzzRig<'_> {
    fn close(self) {
        self.cx.update(|window, _| {
            window.remove_window();
        });
        self.cx.run_until_parked();
    }

    fn draw_frame(&mut self) {
        self.cx.executor().advance_clock(Duration::from_millis(16));
        self.cx.run_until_parked();
        self.cx.update(|window, cx| {
            window.refresh();
            let clear = window.draw(cx);
            clear.clear(cx);
        });
        self.cx.run_until_parked();
    }

    fn apply_action(&mut self, action: &UiAction) {
        match action {
            UiAction::SetLibraryView(choice) => {
                self.state.update(self.cx, |s, cx| {
                    let view = match *choice {
                        LibraryViewChoice::MyLibrary => LibraryView::MyLibrary,
                        LibraryViewChoice::Unfiled => LibraryView::Unfiled,
                        LibraryViewChoice::Publications => LibraryView::Publications,
                        LibraryViewChoice::Trash => LibraryView::Trash,
                        LibraryViewChoice::Duplicates => LibraryView::Duplicates,
                        LibraryViewChoice::Collection(idx) => {
                            if s.collections.is_empty() {
                                LibraryView::MyLibrary
                            } else {
                                LibraryView::Collection(
                                    s.collections[idx % s.collections.len()].key.clone(),
                                )
                            }
                        }
                        LibraryViewChoice::SavedSearch(idx) => {
                            if s.saved_searches.is_empty() {
                                LibraryView::MyLibrary
                            } else {
                                LibraryView::SavedSearch(
                                    s.saved_searches[idx % s.saved_searches.len()].key.clone(),
                                )
                            }
                        }
                    };
                    s.set_view(view, cx);
                });
            }
            UiAction::CreateCollection {
                name,
                under_existing,
            } => {
                self.state.update(self.cx, |s, cx| {
                    let parent = if *under_existing && !s.collections.is_empty() {
                        Some(s.collections[0].key.clone())
                    } else {
                        None
                    };
                    s.create_new_collection(name, parent.as_deref(), cx);
                });
            }
            UiAction::DeleteCollection(idx) => {
                self.state.update(self.cx, |s, cx| {
                    if !s.collections.is_empty() {
                        let key = s.collections[*idx % s.collections.len()].key.clone();
                        s.delete_collection(&key, cx);
                    }
                });
            }
            UiAction::TogglePinCollection(idx) => {
                self.state.update(self.cx, |s, cx| {
                    if !s.collections.is_empty() {
                        let key = s.collections[*idx % s.collections.len()].key.clone();
                        s.toggle_pin_collection(&key, cx);
                    }
                });
            }
            UiAction::ToggleLeftSidebar => {
                self.state.update(self.cx, |s, cx| {
                    s.run_menu_action(MenuAction::ToggleLeftSidebar, cx);
                });
            }
            UiAction::ToggleRightPane => {
                self.state.update(self.cx, |s, cx| {
                    s.run_menu_action(MenuAction::ToggleRightPane, cx);
                });
            }
            UiAction::ToggleTagsSection => {
                self.state.update(self.cx, |s, cx| {
                    let next = !s.tags_section_open;
                    s.set_tags_section_open(next, cx);
                });
            }
            UiAction::SelectItem {
                index,
                multi,
                range,
            } => {
                self.state.update(self.cx, |s, cx| {
                    if !s.items.is_empty() {
                        let i = *index % s.items.len();
                        let key = s.items[i].key.clone();
                        s.select_item(key, i, *multi, *range, cx);
                    }
                });
            }
            UiAction::ToggleSelectAll => {
                self.state.update(self.cx, |s, cx| {
                    s.toggle_select_all_items(cx);
                });
            }
            UiAction::SetViewMode(mode) => {
                self.state.update(self.cx, |s, cx| {
                    s.set_view_mode(*mode, cx);
                });
            }
            UiAction::SetGroupBy(group_by) => {
                self.state.update(self.cx, |s, cx| {
                    s.set_group_by(*group_by, cx);
                });
            }
            UiAction::SetSearchQuery { query, mode } => {
                self.state.update(self.cx, |s, cx| {
                    s.set_qmode(*mode, cx);
                    s.set_filter_query(query.clone(), cx);
                });
                // Advance past search debounce so async/debounced queries settle too.
                self.cx
                    .executor()
                    .advance_clock(Duration::from_millis(200));
            }
            UiAction::ToggleTagFilter(idx) => {
                self.state.update(self.cx, |s, cx| {
                    if !s.tags.is_empty() {
                        let tag = s.tags[*idx % s.tags.len()].tag.clone();
                        s.toggle_tag_filter(&tag, cx);
                    }
                });
            }
            UiAction::ToggleStar(idx) => {
                self.state.update(self.cx, |s, cx| {
                    if !s.items.is_empty() {
                        let key = s.items[*idx % s.items.len()].key.clone();
                        s.toggle_star(&key, cx);
                    }
                });
            }
            UiAction::ToggleRead(idx) => {
                self.state.update(self.cx, |s, cx| {
                    if !s.items.is_empty() {
                        let key = s.items[*idx % s.items.len()].key.clone();
                        s.toggle_read(&[key], cx);
                    }
                });
            }
            UiAction::ToggleItemChildren(idx) => {
                self.state.update(self.cx, |s, cx| {
                    if !s.items.is_empty() {
                        let key = s.items[*idx % s.items.len()].key.clone();
                        s.toggle_item_children(&key, cx);
                    }
                });
            }
            UiAction::CreateItem { item_type, title } => {
                self.state.update(self.cx, |s, cx| {
                    s.create_new_item(item_type, title, cx);
                });
            }
            UiAction::CreateChildNote(idx) => {
                self.state.update(self.cx, |s, cx| {
                    if !s.items.is_empty() {
                        let key = s.items[*idx % s.items.len()].key.clone();
                        s.create_child_note(&key, cx);
                    }
                });
            }
            UiAction::MoveSelectedToTrash => {
                self.state.update(self.cx, |s, cx| {
                    if !s.selected_keys.is_empty() {
                        let keys = s.selected_keys.clone();
                        s.set_items_deleted(&keys, true, cx);
                    }
                });
            }
            UiAction::RestoreSelectedFromTrash => {
                self.state.update(self.cx, |s, cx| {
                    if !s.selected_keys.is_empty() {
                        let keys = s.selected_keys.clone();
                        s.set_items_deleted(&keys, false, cx);
                    }
                });
            }
            UiAction::EditSelectedField { field, value } => {
                self.state.update(self.cx, |s, cx| {
                    if let Some(key) = s.primary_selected.clone() {
                        s.patch_item_field(&key, field, json!(value), cx);
                    }
                });
            }
            UiAction::AddTagToSelected(tag) => {
                self.state.update(self.cx, |s, cx| {
                    if let Some(key) = s.primary_selected.clone() {
                        s.add_tag_to_item(&key, tag, cx);
                    }
                });
            }
            UiAction::RemoveTagFromSelected(idx) => {
                self.state.update(self.cx, |s, cx| {
                    if let (Some(key), Some(detail)) =
                        (s.primary_selected.clone(), s.selected_detail.as_ref())
                    {
                        if !detail.tags.is_empty() {
                            let tag = detail.tags[*idx % detail.tags.len()].tag.clone();
                            s.remove_tag_from_item(&key, &tag, cx);
                        }
                    }
                });
            }
            UiAction::AddSelectedToCollection(idx) => {
                self.state.update(self.cx, |s, cx| {
                    if !s.collections.is_empty() && !s.selected_keys.is_empty() {
                        let col = s.collections[*idx % s.collections.len()].key.clone();
                        let keys = s.selected_keys.clone();
                        s.add_items_to_collection(&keys, &col, cx);
                    }
                });
            }
            UiAction::ChangeSelectedCreatorType {
                creator_idx,
                creator_type,
            } => {
                self.state.update(self.cx, |s, cx| {
                    if let (Some(key), Some(detail)) =
                        (s.primary_selected.clone(), s.selected_detail.as_ref())
                    {
                        let count = detail
                            .data
                            .get("creators")
                            .and_then(|v| v.as_array())
                            .map(|a| a.len())
                            .unwrap_or(0);
                        if count > 0 {
                            let idx = *creator_idx % count;
                            s.set_creator_type(&key, idx, creator_type, cx);
                        }
                    }
                });
            }
            UiAction::OpenPopupMenu { x, y } => {
                self.state.update(self.cx, |s, cx| {
                    let items = vec![
                        PopupMenuItem::Heading("Quick Actions".into()),
                        PopupMenuItem::Action {
                            label: "Toggle Sidebar".into(),
                            icon: None,
                            shortcut: None,
                            checked: s.left_open,
                            danger: false,
                            disabled: false,
                            action: MenuAction::ToggleLeftSidebar,
                        },
                        PopupMenuItem::Separator,
                        PopupMenuItem::Action {
                            label: "Customise List View".into(),
                            icon: None,
                            shortcut: None,
                            checked: false,
                            danger: false,
                            disabled: false,
                            action: MenuAction::OpenCustomizeCards,
                        },
                    ];
                    s.open_popup_menu(point(px(*x), px(*y)), 220.0, items, cx);
                });
            }
            UiAction::RunMenuAction(safe) => {
                self.state.update(self.cx, |s, cx| {
                    let selected_key = s.primary_selected.clone();
                    let selected_keys = s.selected_keys.clone();
                    let menu_action = match safe {
                        SafeMenuAction::ToggleLeftSidebar => MenuAction::ToggleLeftSidebar,
                        SafeMenuAction::ToggleRightPane => MenuAction::ToggleRightPane,
                        SafeMenuAction::ToggleMenubar => MenuAction::ToggleMenubar,
                        SafeMenuAction::SetThemeLight => MenuAction::SetThemeMode(ThemeMode::Light),
                        SafeMenuAction::SetThemeDark => MenuAction::SetThemeMode(ThemeMode::Dark),
                        SafeMenuAction::SetThemeSystem => {
                            MenuAction::SetThemeMode(ThemeMode::System)
                        }
                        SafeMenuAction::OpenCustomizeCards => MenuAction::OpenCustomizeCards,
                        SafeMenuAction::OpenSavedSearchBuilder => {
                            MenuAction::OpenSavedSearchBuilder
                        }
                        SafeMenuAction::OpenDuplicateMerge => MenuAction::OpenDuplicateMerge,
                        SafeMenuAction::OpenPluginManager => MenuAction::OpenPluginManager,
                        SafeMenuAction::OpenImportDialog => MenuAction::OpenImportDialog,
                        SafeMenuAction::OpenExportDialog => MenuAction::OpenExportDialog,
                        SafeMenuAction::OpenShortcutHelp => MenuAction::OpenShortcutHelp,
                        SafeMenuAction::OpenWhatsNew => MenuAction::OpenWhatsNew,
                        SafeMenuAction::OpenDiagnosticReport => MenuAction::OpenDiagnosticReport,
                        SafeMenuAction::OpenSyncStatus => MenuAction::OpenSyncStatus,
                        SafeMenuAction::OpenDocumentScanner => MenuAction::OpenDocumentScanner,
                        SafeMenuAction::RebuildSearchIndex => MenuAction::RebuildSearchIndex,
                        SafeMenuAction::DuplicateSelected => {
                            if selected_keys.is_empty() {
                                MenuAction::Noop
                            } else {
                                MenuAction::DuplicateItems(selected_keys)
                            }
                        }
                        SafeMenuAction::ToggleStarSelected => match selected_key {
                            Some(k) => MenuAction::ToggleStar(k),
                            None => MenuAction::Noop,
                        },
                        SafeMenuAction::RefreshSelectedCitekey => {
                            if selected_keys.is_empty() {
                                MenuAction::Noop
                            } else {
                                MenuAction::RefreshCitationKeys(selected_keys)
                            }
                        }
                    };
                    s.run_menu_action(menu_action, cx);
                });
            }
            UiAction::CloseMenu => {
                self.state.update(self.cx, |s, cx| s.close_menu(cx));
            }
            UiAction::OpenDialog(kind) => {
                self.state.update(self.cx, |s, cx| {
                    s.open_dialog = Some(kind.into_active_dialog());
                    cx.notify();
                });
            }
            UiAction::CloseDialog => {
                self.state.update(self.cx, |s, cx| {
                    s.open_dialog = None;
                    cx.notify();
                });
            }
            UiAction::ToggleNotificationTray => {
                self.state
                    .update(self.cx, |s, cx| s.toggle_notification_tray(cx));
            }
            UiAction::OpenSettings(idx) => {
                let sec = SETTINGS_SECTIONS[*idx % SETTINGS_SECTIONS.len()];
                self.state
                    .update(self.cx, |s, cx| s.open_settings(Some(sec), cx));
            }
            UiAction::CloseSettings => {
                self.state.update(self.cx, |s, cx| s.close_settings(cx));
            }
            UiAction::SetThemeMode(mode) => {
                self.state.update(self.cx, |s, cx| {
                    s.run_menu_action(MenuAction::SetThemeMode(*mode), cx);
                });
            }
            UiAction::OpenPdfTab => {
                self.state.update(self.cx, |s, cx| {
                    s.open_attachment_tab(
                        seed_keys::ATT_LANCET_PDF,
                        "Lancet PDF",
                        seed_keys::ITEM_LANCET,
                        cx,
                    );
                });
            }
            UiAction::SwitchToLibraryTab => {
                self.state.update(self.cx, |s, cx| {
                    s.active_tab = ActiveTab::Library;
                    cx.notify();
                });
            }
            UiAction::CloseActiveReaderTab => {
                self.state.update(self.cx, |s, cx| {
                    if let ActiveTab::Reader(id) = s.active_tab.clone() {
                        s.close_reader_tab(&id, cx);
                    }
                });
            }
            UiAction::SetLayoutEdit(on) => {
                let app = self.app.clone();
                self.cx.update(|_, cx| {
                    app.update(cx, |a, cx| a.test_set_layout_edit(*on, cx));
                });
            }
            UiAction::ResetLayout => {
                let app = self.app.clone();
                self.cx.update(|_, cx| {
                    app.update(cx, |a, cx| a.test_reset_layout(cx));
                });
            }
            UiAction::ResizeViewport { width, height } => {
                self.cx
                    .simulate_resize(size(px(*width as f32), px(*height as f32)));
            }
            UiAction::SendKeystroke(key) => {
                self.cx.simulate_keystrokes(key.as_str());
            }
        }
    }

    fn check_invariants(&self, step_idx: usize, last_action: Option<&UiAction>) -> Result<(), String> {
        let state_check = self.state.read_with(self.cx, |s, cx| -> Result<(), String> {
            // 1. Active reader tab must exist in `reader_tabs`.
            if let ActiveTab::Reader(ref id) = s.active_tab {
                if !s.reader_tabs.iter().any(|t| &t.id == id) {
                    return Err(format!(
                        "step {step_idx} ({last_action:?}): active_tab is Reader({id:?}) but no matching entry in reader_tabs"
                    ));
                }
            }

            // 2. No duplicate reader tab IDs.
            let mut seen_tabs = HashSet::with_capacity(s.reader_tabs.len());
            for tab in &s.reader_tabs {
                if !seen_tabs.insert(tab.id.as_str()) {
                    return Err(format!(
                        "step {step_idx} ({last_action:?}): duplicate reader_tab id {:?}",
                        tab.id
                    ));
                }
            }

            // 3. No duplicate item keys in visible list.
            let mut seen_items = HashSet::with_capacity(s.items.len());
            for item in &s.items {
                if !seen_items.insert(item.key.as_str()) {
                    return Err(format!(
                        "step {step_idx} ({last_action:?}): duplicate item key {:?} in visible list",
                        item.key
                    ));
                }
            }

            // 4. No duplicate collection keys.
            let mut seen_cols = HashSet::with_capacity(s.collections.len());
            for col in &s.collections {
                if !seen_cols.insert(col.key.as_str()) {
                    return Err(format!(
                        "step {step_idx} ({last_action:?}): duplicate collection key {:?}",
                        col.key
                    ));
                }
            }

            // 5. Layout widths and font size must stay finite & positive.
            if !s.sidebar_width.is_finite() || s.sidebar_width <= 0.0 {
                return Err(format!(
                    "step {step_idx} ({last_action:?}): invalid sidebar_width {}",
                    s.sidebar_width
                ));
            }
            if !s.itempane_width.is_finite() || s.itempane_width <= 0.0 {
                return Err(format!(
                    "step {step_idx} ({last_action:?}): invalid itempane_width {}",
                    s.itempane_width
                ));
            }
            if !s.base_font_size.is_finite() || s.base_font_size <= 0.0 {
                return Err(format!(
                    "step {step_idx} ({last_action:?}): invalid base_font_size {}",
                    s.base_font_size
                ));
            }

            // 6. Global ThemeTokens must remain valid & finite.
            if let Some(tokens) = cx.try_global::<ThemeTokens>() {
                if !tokens.radius_sm.is_finite()
                    || !tokens.radius_md.is_finite()
                    || !tokens.radius_lg.is_finite()
                    || !tokens.radius_panel.is_finite()
                {
                    return Err(format!(
                        "step {step_idx} ({last_action:?}): non-finite ThemeTokens metrics"
                    ));
                }
            }

            Ok(())
        });
        state_check?;

        // 7. Dock layout structure must have no empty columns, no empty stacks, and no duplicate panes.
        let layout = self.app.read_with(self.cx, |a, _| a.test_layout());
        if layout.is_empty() {
            return Err(format!(
                "step {step_idx} ({last_action:?}): ZincApp dock layout has zero columns"
            ));
        }
        let mut seen_panes = HashSet::new();
        for (ci, col) in layout.iter().enumerate() {
            if col.is_empty() {
                return Err(format!(
                    "step {step_idx} ({last_action:?}): dock column {ci} is empty"
                ));
            }
            for (si, stack) in col.iter().enumerate() {
                if stack.is_empty() {
                    return Err(format!(
                        "step {step_idx} ({last_action:?}): dock stack ({ci},{si}) is empty"
                    ));
                }
                for pane in stack {
                    if !seen_panes.insert(*pane) {
                        return Err(format!(
                            "step {step_idx} ({last_action:?}): duplicate PaneSlot {pane:?} in dock layout"
                        ));
                    }
                }
            }
        }

        Ok(())
    }
}

/// Wrap a shrink predicate so a candidate sequence that was already evaluated is not run again.
///
/// Every evaluation builds a whole `ZincApp`, and `shrink_sequence` proposes the same candidate
/// many times (e.g. the same chunk or element shrink after an earlier step was accepted). The
/// predicate is deterministic for a given sequence, so replaying the stored outcome gives the
/// shrinker exactly the answers it would have got; it still counts each proposal against its
/// evaluation budget, so the reduced sequence and report are unchanged.
fn memoised_check<T: std::fmt::Debug>(
    mut check: impl FnMut(&[T]) -> Result<(), String>,
) -> impl FnMut(&[T]) -> Result<(), String> {
    let mut seen: HashMap<String, Result<(), String>> = HashMap::new();
    move |cand| {
        let key = format!("{cand:?}");
        if let Some(outcome) = seen.get(&key) {
            return outcome.clone();
        }
        let outcome = check(cand);
        seen.insert(key, outcome.clone());
        outcome
    }
}

fn run_sequence_on_app(
    cx: &mut TestAppContext,
    label: &str,
    actions: &[UiAction],
    extra_check: &mut dyn FnMut(&FuzzRig<'_>, usize, Option<&UiAction>) -> Result<(), String>,
) -> Result<(), String> {
    let trace = std::env::var("ZN_UI_FUZZ_TRACE").is_ok_and(|v| v == "1");
    let outcome = catch_unwind(AssertUnwindSafe(|| -> Result<(), String> {
        let mut rig = open_fuzz_rig(cx, label);
        let res = (|| -> Result<(), String> {
            rig.check_invariants(0, None)?;
            extra_check(&rig, 0, None)?;
            for (i, action) in actions.iter().enumerate() {
                if trace {
                    eprintln!("[trace] {label} step {}/{}: {action:?}", i + 1, actions.len());
                }
                rig.apply_action(action);
                rig.draw_frame();
                rig.check_invariants(i + 1, Some(action))?;
                extra_check(&rig, i + 1, Some(action))?;
            }
            Ok(())
        })();
        rig.close();
        res
    }));

    match outcome {
        Ok(res) => res,
        Err(payload) => {
            let msg = if let Some(s) = payload.downcast_ref::<&str>() {
                (*s).to_owned()
            } else if let Some(s) = payload.downcast_ref::<String>() {
                s.clone()
            } else {
                "non-string panic payload".to_owned()
            };
            Err(format!("panic during UI sequence: {msg}"))
        }
    }
}

#[gpui::test]
fn stateful_whole_app_ui_fuzz_with_shrinking(cx: &mut TestAppContext) {
    let seed = resolve_seed("ZN_UI_FUZZ_SEED", DEFAULT_SEED);
    let runs = resolve_runs("ZN_UI_FUZZ_RUNS", DEFAULT_RUNS);
    let steps = resolve_runs("ZN_UI_FUZZ_STEPS", DEFAULT_STEPS);
    let only_case = resolve_case("ZN_UI_FUZZ_CASE");

    let indices: Vec<usize> = match only_case {
        Some(i) => vec![i],
        None => (0..runs).collect(),
    };

    for case_idx in indices {
        let mut rng = PropRng::for_case(seed, case_idx);
        let actions = gen_sequence(&mut rng, steps);
        let label = format!("stateful-ui-fuzz-{case_idx}");

        if let Err(initial_err) =
            run_sequence_on_app(cx, &label, &actions, &mut |_, _, _| Ok(()))
        {
            let shrink_cfg = ShrinkConfig {
                max_evals: 48,
                max_passes: 4,
            };
            let mut shrink_idx = 0usize;
            let report = shrink_sequence(&actions, initial_err, shrink_cfg, memoised_check(|cand: &[UiAction]| {
                shrink_idx += 1;
                let shrink_label = format!("stateful-ui-shrink-{case_idx}-{shrink_idx}");
                run_sequence_on_app(cx, &shrink_label, cand, &mut |_, _, _| Ok(()))
            }));
            let banner = format_shrunk_failure(
                "stateful_whole_app_ui_fuzz_with_shrinking",
                seed,
                case_idx,
                "ZN_UI_FUZZ_SEED",
                "ZN_UI_FUZZ_CASE",
                &report,
            );
            panic!("{banner}");
        }
    }
}

#[gpui::test]
fn stateful_ui_shrinker_minimizes_real_gpui_failure(cx: &mut TestAppContext) {
    // End-to-end verification that automatic shrinking works on real `ZincApp` sequences:
    // bury a synthetic invariant violation ("settings open while a modal dialog is also open")
    // inside a 16-step randomized whole-app GPUI sequence, and assert the shrinker reduces it
    // to a minimal 2-step sequence (`OpenSettings(0)` + `OpenDialog(...)`).
    let mut rng = PropRng::new(0x5A49_4E43_5348_524B);
    let mut actions = Vec::with_capacity(16);
    for i in 0..16 {
        match i {
            4 => actions.push(UiAction::OpenSettings(5)),
            11 => actions.push(UiAction::OpenDialog(DialogKind::ShortcutHelp)),
            _ => {
                // Keep unrelated noise actions from accidentally closing settings/dialog.
                let noise = match rng.gen_usize(5) {
                    0 => UiAction::ToggleLeftSidebar,
                    1 => UiAction::ToggleRightPane,
                    2 => UiAction::SetViewMode(ViewMode::Table),
                    3 => UiAction::SetGroupBy(GroupBy::Year),
                    _ => UiAction::SelectItem {
                        index: 0,
                        multi: false,
                        range: false,
                    },
                };
                actions.push(noise);
            }
        }
    }

    let synthetic_invariant =
        |rig: &FuzzRig<'_>, _step: usize, _act: Option<&UiAction>| -> Result<(), String> {
            let clash = rig
                .state
                .read_with(rig.cx, |s, _| s.settings_open && s.open_dialog.is_some());
            if clash {
                Err("synthetic invariant: settings and dialog open simultaneously".into())
            } else {
                Ok(())
            }
        };

    let initial_err = run_sequence_on_app(
        cx,
        "shrink-proof-init",
        &actions,
        &mut |rig, step, act| synthetic_invariant(rig, step, act),
    )
    .expect_err("synthetic invariant must fail on the 16-step sequence");

    let mut eval_n = 0usize;
    let report = shrink_sequence(
        &actions,
        initial_err,
        ShrinkConfig {
            max_evals: 60,
            max_passes: 4,
        },
        memoised_check(|cand: &[UiAction]| {
            eval_n += 1;
            let label = format!("shrink-proof-{eval_n}");
            run_sequence_on_app(cx, &label, cand, &mut |rig, step, act| {
                synthetic_invariant(rig, step, act)
            })
        }),
    );

    assert_eq!(
        report.minimal,
        vec![
            UiAction::OpenSettings(0),
            UiAction::OpenDialog(DialogKind::ShortcutHelp),
        ],
        "expected shrinker to minimize 16-step GPUI sequence to [OpenSettings(0), OpenDialog(ShortcutHelp)], got {:?}",
        report.minimal
    );
    assert_eq!(report.original_len, 16);
    assert_eq!(report.steps_removed, 14);
    assert!(
        report.element_shrinks >= 1,
        "expected OpenSettings(5) to shrink to OpenSettings(0)"
    );
}
