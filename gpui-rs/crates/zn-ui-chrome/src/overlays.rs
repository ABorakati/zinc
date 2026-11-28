use std::path::{Path, PathBuf};

use gpui::{
    AppContext, AsyncApp, ClipboardItem, Context, Entity, Focusable, FontWeight, Hsla,
    InteractiveElement, IntoElement, MouseButton, ParentElement, PathPromptOptions, Render,
    SharedString, StatefulInteractiveElement, Styled, WeakEntity, Window, div, px, rgb, rgba,
};
use zn_ui_state::{
    ActiveDialog, ActiveTab, AppState, COLLECTION_ICONS, COLLECTION_PALETTE, CardDensity,
    ConflictResolution, MenuAction, OpenMenu, PopupMenuItem, SavedSearchCondition, SyncState,
    ToastKind, ToastMessage, ViewMode, palette_hex,
};
use zn_ui_theme::{
    ButtonVariant, TextInputEvent, ThemeTokens, WhenExt, ZnTextInput, button,
    collection_folder_color, divider, hot_call, icon, item_type_icon, mix_hsla, parse_hex_color,
    toggle_switch, with_alpha,
};

use crate::RemoveTagColorTarget;

/// Quiet Paper / Zotero 9-color tag swatch palette.
const TAG_PALETTE: &[(&str, &str)] = &[
    ("Red", "#FF6666"),
    ("Orange", "#FF8C19"),
    ("Gray", "#999999"),
    ("Green", "#5FB236"),
    ("Teal", "#009980"),
    ("Blue", "#2EA8E5"),
    ("Navy", "#576DD9"),
    ("Purple", "#A28AE5"),
    ("Plum", "#A6507B"),
];

const NEW_ITEM_TYPES: &[(&str, &str)] = &[
    ("journalArticle", "Journal Article"),
    ("book", "Book"),
    ("bookSection", "Book Section"),
    ("conferencePaper", "Conference Paper"),
    ("webpage", "Web Page"),
    ("preprint", "Preprint"),
    ("thesis", "Thesis"),
    ("report", "Report"),
];

const IMPORT_FORMATS: &[(&str, &str)] = &[
    ("auto", "Auto"),
    ("bibtex", "BibTeX"),
    ("ris", "RIS"),
    ("csljson", "CSL-JSON"),
    ("sqlite", "Zotero Library"),
    ("mendeley", "Mendeley Desktop"),
];

const ZOTERO_OAUTH_KEY_URL: &str =
    "https://www.zotero.org/settings/keys/new?name=Zinc&library_access=1&notes_access=1&write_access=1&all_groups=write";

const SYNC_CONFLICT_POLICIES: &[(&str, &str, &str)] = &[
    (
        "ask",
        "Ask",
        "Prompt before overwriting when both local and cloud items changed.",
    ),
    (
        "local",
        "Keep Local",
        "Prefer your local Zinc edits whenever a sync conflict occurs.",
    ),
    (
        "remote",
        "Keep Remote",
        "Prefer the Zotero cloud version whenever a sync conflict occurs.",
    ),
    (
        "both",
        "Keep Both",
        "Preserve both conflicting revisions as separate library copies.",
    ),
];

const EXPORT_FORMATS: &[(&str, &str, &str)] = &[
    ("bibtex", "BibTeX", "bib"),
    ("betterbibtex", "Better BibTeX", "bib"),
    ("ris", "RIS", "ris"),
    ("csljson", "CSL-JSON", "json"),
    ("csv", "CSV", "csv"),
];

const SEARCH_FIELDS: &[(&str, &str)] = &[
    ("title", "Title"),
    ("creator", "Creator"),
    ("tag", "Tag"),
    ("year", "Year"),
    ("publicationTitle", "Publication"),
    ("itemType", "Item Type"),
    ("DOI", "DOI"),
    ("abstractNote", "Abstract"),
    ("extra", "Extra"),
];

const SEARCH_OPERATORS: &[(&str, &str)] = &[
    ("contains", "contains"),
    ("doesNotContain", "does not contain"),
    ("is", "is"),
    ("isNot", "is not"),
    ("startsWith", "starts with"),
    ("greaterThan", "greater than"),
    ("lessThan", "less than"),
];

struct SearchConditionRow {
    field: String,
    operator: String,
    input: Entity<ZnTextInput>,
}

pub struct OverlayHostView {
    state: Entity<AppState>,
    dialog_input: Entity<ZnTextInput>,
    secondary_input: Entity<ZnTextInput>,
    tertiary_input: Entity<ZnTextInput>,
    last_dialog_tag: Option<String>,
    needs_input_focus: bool,
    new_item_type: String,
    import_format: String,
    pending_import_format: Option<String>,
    export_format: String,
    search_match_all: bool,
    search_edit_key: Option<String>,
    search_rows: Vec<SearchConditionRow>,
    search_expanded_picker: Option<(usize, bool)>,
    col_style_tab: String,
    selected_dup_group: usize,
    selected_dup_master: Option<String>,
    zotero_oauth_started: bool,
    sync_conflict_policy: String,
    sync_last_time: Option<String>,
}

impl OverlayHostView {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let dialog_input = cx.new(|cx| ZnTextInput::new("", cx).with_bordered().with_font_size(13.));
        let secondary_input =
            cx.new(|cx| ZnTextInput::new("", cx).with_bordered().with_font_size(13.));
        let tertiary_input =
            cx.new(|cx| ZnTextInput::new("", cx).with_bordered().with_font_size(13.));

        cx.observe(&state, |this, state_entity, cx| {
            let (dialog, dup_first_master, zotero_user, webdav_url) = {
                let st = state_entity.read(cx);
                (
                    st.open_dialog.clone(),
                    st.duplicate_groups
                        .first()
                        .and_then(|g| g.keys.first().cloned()),
                    st.service_status
                        .zotero_username
                        .clone()
                        .unwrap_or_default(),
                    st.service_status.webdav_url.clone().unwrap_or_default(),
                )
            };
            let tag = dialog.as_ref().map(dialog_identity_tag);
            if this.last_dialog_tag != tag {
                this.last_dialog_tag = tag;
                match dialog {
                    Some(ActiveDialog::NewCollection { initial, .. }) => {
                        this.dialog_input.update(cx, |inp, cx| {
                            inp.set_placeholder("Collection name", cx);
                            inp.set_text(initial, cx);
                        });
                        this.needs_input_focus = true;
                    }
                    Some(ActiveDialog::RenameCollection { current, .. }) => {
                        this.dialog_input.update(cx, |inp, cx| {
                            inp.set_placeholder("Collection name", cx);
                            inp.set_text(current, cx);
                        });
                        this.needs_input_focus = true;
                    }
                    Some(ActiveDialog::NewItem { item_type }) => {
                        this.new_item_type = item_type;
                        this.dialog_input.update(cx, |inp, cx| {
                            inp.set_placeholder("Item title", cx);
                            inp.set_text("", cx);
                        });
                        this.needs_input_focus = true;
                    }
                    Some(ActiveDialog::AddByIdentifier) => {
                        this.dialog_input.update(cx, |inp, cx| {
                            inp.set_placeholder("10.1038/…, ISBN, PMID, or arXiv:2301.00001", cx);
                            inp.set_text("", cx);
                        });
                        this.needs_input_focus = true;
                    }
                    Some(ActiveDialog::ImportFile) => {
                        let fmt = this
                            .pending_import_format
                            .take()
                            .unwrap_or_else(|| "auto".into());
                        let placeholder = import_placeholder_for_format(&fmt);
                        this.import_format = fmt;
                        this.dialog_input.update(cx, |inp, cx| {
                            inp.set_placeholder(placeholder, cx);
                            inp.set_text("", cx);
                        });
                        this.needs_input_focus = true;
                    }
                    Some(ActiveDialog::ExportLibrary { .. }) => {
                        this.export_format = "bibtex".into();
                        this.dialog_input.update(cx, |inp, cx| {
                            inp.set_placeholder("Destination path (e.g. zinc-export.bib)", cx);
                            inp.set_text("zinc-export.bib", cx);
                        });
                        this.needs_input_focus = true;
                    }
                    Some(ActiveDialog::SavedSearchBuilder) => {
                        this.search_edit_key = None;
                        this.search_match_all = true;
                        this.search_expanded_picker = None;
                        this.search_rows = vec![this.make_search_row("title", "contains", "", cx)];
                        this.dialog_input.update(cx, |inp, cx| {
                            inp.set_placeholder("Saved search name", cx);
                            inp.set_text("", cx);
                        });
                        this.needs_input_focus = true;
                    }
                    Some(ActiveDialog::EditSavedSearch { key }) => {
                        let def_opt = state_entity.read(cx).saved_search_def(&key).cloned();
                        this.search_edit_key = Some(key);
                        this.search_expanded_picker = None;
                        if let Some(def) = def_opt {
                            this.search_match_all = def.match_all;
                            this.search_rows = if def.conditions.is_empty() {
                                vec![this.make_search_row("title", "contains", "", cx)]
                            } else {
                                def.conditions
                                    .iter()
                                    .map(|c| this.make_search_row(&c.field, &c.operator, &c.value, cx))
                                    .collect()
                            };
                            this.dialog_input.update(cx, |inp, cx| {
                                inp.set_placeholder("Saved search name", cx);
                                inp.set_text(def.name, cx);
                            });
                        } else {
                            this.search_match_all = true;
                            this.search_rows = vec![this.make_search_row("title", "contains", "", cx)];
                            this.dialog_input.update(cx, |inp, cx| {
                                inp.set_placeholder("Saved search name", cx);
                                inp.set_text("", cx);
                            });
                        }
                        this.needs_input_focus = true;
                    }
                    Some(ActiveDialog::RenameSavedSearch { current, .. }) => {
                        this.dialog_input.update(cx, |inp, cx| {
                            inp.set_placeholder("Saved search name", cx);
                            inp.set_text(current, cx);
                        });
                        this.needs_input_focus = true;
                    }
                    Some(ActiveDialog::RenameTag { tag }) => {
                        this.dialog_input.update(cx, |inp, cx| {
                            inp.set_placeholder("New tag name", cx);
                            inp.set_text(tag, cx);
                        });
                        this.needs_input_focus = true;
                    }
                    Some(ActiveDialog::MergeTag { .. }) => {
                        this.dialog_input.update(cx, |inp, cx| {
                            inp.set_placeholder("Target tag name", cx);
                            inp.set_text("", cx);
                        });
                        this.needs_input_focus = true;
                    }
                    Some(ActiveDialog::CollectionStylePicker { tab, .. }) => {
                        this.col_style_tab = if tab.is_empty() { "color".into() } else { tab };
                        this.needs_input_focus = false;
                    }
                    Some(ActiveDialog::NewCollectionSection { .. }) => {
                        this.dialog_input.update(cx, |inp, cx| {
                            inp.set_placeholder("Section name", cx);
                            inp.set_text("", cx);
                        });
                        this.needs_input_focus = true;
                    }
                    Some(ActiveDialog::RenameCollectionSection { name }) => {
                        this.dialog_input.update(cx, |inp, cx| {
                            inp.set_placeholder("Section name", cx);
                            inp.set_text(name, cx);
                        });
                        this.needs_input_focus = true;
                    }
                    Some(ActiveDialog::DuplicateMerge) => {
                        this.selected_dup_group = 0;
                        this.selected_dup_master = dup_first_master;
                        this.needs_input_focus = false;
                    }
                    Some(ActiveDialog::PluginManager) => {
                        this.needs_input_focus = false;
                    }
                    Some(ActiveDialog::ZoteroSignIn) => {
                        this.zotero_oauth_started = false;
                        this.dialog_input.update(cx, |inp, cx| {
                            inp.set_placeholder("Zotero API key (from zotero.org/settings/keys)", cx);
                            inp.set_text("", cx);
                        });
                        this.secondary_input.update(cx, |inp, cx| {
                            inp.set_placeholder("Zotero username or user ID", cx);
                            inp.set_text(zotero_user, cx);
                        });
                        this.tertiary_input.update(cx, |inp, cx| {
                            inp.set_placeholder("https://webdav.example.com/zotero/ (optional)", cx);
                            inp.set_text(webdav_url, cx);
                        });
                        this.needs_input_focus = true;
                    }
                    _ => {
                        this.needs_input_focus = false;
                    }
                }
            }
            cx.notify();
        })
        .detach();

        cx.subscribe(
            &dialog_input,
            |this, _input, event: &TextInputEvent, cx| match event {
                TextInputEvent::Submit(_) => this.submit_active_dialog(cx),
                TextInputEvent::Cancel => this.close_dialog(cx),
                TextInputEvent::Changed(_) => cx.notify(),
            },
        )
        .detach();

        cx.subscribe(
            &secondary_input,
            |this, _input, event: &TextInputEvent, cx| match event {
                TextInputEvent::Submit(_) => this.submit_active_dialog(cx),
                TextInputEvent::Cancel => this.close_dialog(cx),
                TextInputEvent::Changed(_) => cx.notify(),
            },
        )
        .detach();

        cx.subscribe(
            &tertiary_input,
            |this, _input, event: &TextInputEvent, cx| match event {
                TextInputEvent::Submit(_) => this.submit_active_dialog(cx),
                TextInputEvent::Cancel => this.close_dialog(cx),
                TextInputEvent::Changed(_) => cx.notify(),
            },
        )
        .detach();

        Self {
            state,
            dialog_input,
            secondary_input,
            tertiary_input,
            last_dialog_tag: None,
            needs_input_focus: false,
            new_item_type: "journalArticle".into(),
            import_format: "auto".into(),
            pending_import_format: None,
            export_format: "bibtex".into(),
            search_match_all: true,
            search_edit_key: None,
            search_rows: Vec::new(),
            search_expanded_picker: None,
            col_style_tab: "color".into(),
            selected_dup_group: 0,
            selected_dup_master: None,
            zotero_oauth_started: false,
            sync_conflict_policy: "ask".into(),
            sync_last_time: None,
        }
    }

    fn make_search_row(
        &self,
        field: &str,
        operator: &str,
        value: &str,
        cx: &mut Context<Self>,
    ) -> SearchConditionRow {
        let val = value.to_owned();
        let input = cx.new(move |cx| {
            let mut inp = ZnTextInput::new("Match value…", cx)
                .with_bordered()
                .with_font_size(12.5);
            if !val.is_empty() {
                inp.set_text(val, cx);
            }
            inp
        });
        cx.subscribe(
            &input,
            |this, _inp, event: &TextInputEvent, cx| match event {
                TextInputEvent::Submit(_) => this.submit_active_dialog(cx),
                TextInputEvent::Cancel => this.close_dialog(cx),
                TextInputEvent::Changed(_) => cx.notify(),
            },
        )
        .detach();
        SearchConditionRow {
            field: field.to_owned(),
            operator: operator.to_owned(),
            input,
        }
    }

    fn current_search_conditions(&self, cx: &Context<Self>) -> Vec<SavedSearchCondition> {
        self.search_rows
            .iter()
            .map(|r| SavedSearchCondition {
                field: r.field.clone(),
                operator: r.operator.clone(),
                value: r.input.read(cx).text().trim().to_owned(),
            })
            .collect()
    }

    fn close_dialog(&mut self, cx: &mut Context<Self>) {
        self.state.update(cx, |st, cx| {
            st.open_dialog = None;
            cx.notify();
        });
    }

    fn browse_import_file(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Select file to import".into()),
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            if let Ok(Ok(Some(paths))) = rx.await {
                if let Some(path) = paths.into_iter().next() {
                    let _ = this.update(cx, |this, cx| {
                        let path_str = path.to_string_lossy().into_owned();
                        let detected = detect_import_format_from_path(&path, &this.import_format);
                        this.import_format = detected.to_owned();
                        let ph = import_placeholder_for_format(detected);
                        this.dialog_input.update(cx, |inp, cx| {
                            inp.set_placeholder(ph, cx);
                            inp.set_text(path_str, cx);
                        });
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    fn browse_export_path(&mut self, cx: &mut Context<Self>) {
        let current = self.dialog_input.read(cx).text().trim().to_owned();
        let initial_dir = default_export_dir(&current);
        let suggested = export_suggested_filename(&self.export_format);
        let rx = cx.prompt_for_new_path(&initial_dir, Some(suggested));
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            if let Ok(Ok(Some(path))) = rx.await {
                let _ = this.update(cx, |this, cx| {
                    let path_str = path.to_string_lossy().into_owned();
                    this.dialog_input.update(cx, |inp, cx| {
                        inp.set_text(path_str, cx);
                    });
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn browse_first_run_library(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Select an existing Zinc or Zotero library file".into()),
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            if let Ok(Ok(Some(paths))) = rx.await {
                if let Some(path) = paths.into_iter().next() {
                    let _ = this.update(cx, |this, cx| {
                        let path_str = path.to_string_lossy().into_owned();
                        let detected = detect_import_format_from_path(&path, "sqlite");
                        let backend_fmt = match detected {
                            "sqlite" => "zotero_sqlite",
                            other => other,
                        };
                        this.state.update(cx, |st, cx| {
                            st.open_dialog = None;
                            st.import_from_path(&path_str, backend_fmt, cx);
                        });
                    });
                }
            }
        })
        .detach();
    }

    fn submit_active_dialog(&mut self, cx: &mut Context<Self>) {
        let dialog = self.state.read(cx).open_dialog.clone();
        let text = self.dialog_input.read(cx).text().trim().to_owned();

        match dialog {
            Some(ActiveDialog::NewCollection { parent_key, .. }) => {
                if text.is_empty() {
                    return;
                }
                self.state.update(cx, |st, cx| {
                    st.open_dialog = None;
                    st.create_new_collection(&text, parent_key.as_deref(), cx);
                });
            }
            Some(ActiveDialog::RenameCollection { key, current }) => {
                self.state.update(cx, |st, cx| {
                    st.open_dialog = None;
                    if !text.is_empty() && text != current {
                        st.rename_collection(&key, &text, cx);
                    } else {
                        cx.notify();
                    }
                });
            }
            Some(ActiveDialog::NewItem { .. }) => {
                let ty = self.new_item_type.clone();
                self.state.update(cx, |st, cx| {
                    st.open_dialog = None;
                    st.create_new_item(&ty, &text, cx);
                });
            }
            Some(ActiveDialog::AddByIdentifier) => {
                if text.is_empty() {
                    return;
                }
                self.state.update(cx, |st, cx| {
                    st.open_dialog = None;
                    st.add_by_identifier_live(&text, cx);
                });
            }
            Some(ActiveDialog::ImportFile) => {
                if text.is_empty() {
                    self.state.update(cx, |st, cx| {
                        st.toast(
                            "Enter a file path to import",
                            Some(
                                "Supports BibTeX, RIS, CSL-JSON, Zotero, and Mendeley Desktop."
                                    .into(),
                            ),
                            ToastKind::Error,
                            cx,
                        );
                    });
                    return;
                }
                let raw_fmt = self.import_format.clone();
                let resolved_path = resolve_import_path(&text, &raw_fmt);
                let backend_fmt = match raw_fmt.as_str() {
                    "sqlite" => "zotero_sqlite",
                    other => other,
                };
                if raw_fmt == "mendeley" && !std::path::Path::new(&resolved_path).is_file() {
                    self.state.update(cx, |st, cx| {
                        st.toast(
                            "Mendeley Desktop library not found",
                            Some(format!(
                                "Checked {resolved_path}. Select your Mendeley Desktop library file."
                            )),
                            ToastKind::Error,
                            cx,
                        );
                    });
                    return;
                }
                self.state.update(cx, |st, cx| {
                    st.open_dialog = None;
                    st.import_from_path(&resolved_path, backend_fmt, cx);
                });
            }
            Some(ActiveDialog::ExportLibrary { .. }) => {
                let dest = if text.is_empty() {
                    let ext = EXPORT_FORMATS
                        .iter()
                        .find(|(id, _, _)| *id == self.export_format)
                        .map(|(_, _, e)| *e)
                        .unwrap_or("bib");
                    format!("zinc-export.{ext}")
                } else {
                    text
                };
                let fmt = self.export_format.clone();
                self.state.update(cx, |st, cx| {
                    st.open_dialog = None;
                    st.export_to_path(&dest, &fmt, cx);
                });
            }
            Some(ActiveDialog::SavedSearchBuilder) | Some(ActiveDialog::EditSavedSearch { .. }) => {
                let conds = self.current_search_conditions(cx);
                let edit_key = self.search_edit_key.clone();
                let match_all = self.search_match_all;
                let name = if text.is_empty() {
                    conds
                        .iter()
                        .find(|c| !c.value.is_empty())
                        .map(|c| format!("{} {} {}", search_field_label(&c.field), search_op_label(&c.operator), c.value))
                        .unwrap_or_else(|| "Untitled Saved Search".to_owned())
                } else {
                    text
                };
                self.state.update(cx, |st, cx| {
                    st.open_dialog = None;
                    st.save_saved_search(edit_key.as_deref(), &name, match_all, conds, cx);
                });
            }
            Some(ActiveDialog::RenameSavedSearch { key, current }) => {
                self.state.update(cx, |st, cx| {
                    st.open_dialog = None;
                    if !text.is_empty() && text != current {
                        st.rename_saved_search(&key, &text, cx);
                    } else {
                        cx.notify();
                    }
                });
            }
            Some(ActiveDialog::RenameTag { tag }) => {
                self.state.update(cx, |st, cx| {
                    st.open_dialog = None;
                    if !text.is_empty() && text != tag {
                        st.rename_tag(&tag, &text, cx);
                    } else {
                        cx.notify();
                    }
                });
            }
            Some(ActiveDialog::MergeTag { tag }) => {
                if text.is_empty() || text == tag {
                    self.state.update(cx, |st, cx| {
                        st.toast("Enter a different target tag name", None, ToastKind::Error, cx);
                    });
                    return;
                }
                self.state.update(cx, |st, cx| {
                    st.open_dialog = None;
                    st.merge_tag(&tag, &text, cx);
                });
            }
            Some(ActiveDialog::NewCollectionSection {
                assign_collection_key,
            }) => {
                if text.is_empty() {
                    return;
                }
                self.state.update(cx, |st, cx| {
                    st.open_dialog = None;
                    st.create_collection_section(&text, assign_collection_key.as_deref(), cx);
                });
            }
            Some(ActiveDialog::RenameCollectionSection { name }) => {
                self.state.update(cx, |st, cx| {
                    st.open_dialog = None;
                    if !text.is_empty() && text != name {
                        st.rename_collection_section(&name, &text, cx);
                    } else {
                        cx.notify();
                    }
                });
            }
            Some(ActiveDialog::ZoteroSignIn) => {
                let api_key = text;
                let username = self.secondary_input.read(cx).text().trim().to_owned();
                let webdav = self.tertiary_input.read(cx).text().trim().to_owned();
                if api_key.is_empty() && username.is_empty() {
                    self.state.update(cx, |st, cx| {
                        st.toast(
                            "Enter a Zotero API key or username",
                            None,
                            ToastKind::Error,
                            cx,
                        );
                    });
                    return;
                }
                self.state.update(cx, |st, cx| {
                    st.open_dialog = None;
                    if !username.is_empty() {
                        st.service_status.zotero_username = Some(username.clone());
                    } else {
                        st.service_status.zotero_username = Some("Zotero API".into());
                    }
                    st.service_status.webdav_url = if webdav.is_empty() {
                        None
                    } else {
                        Some(webdav.clone())
                    };
                    st.sync_status = SyncState::Synced("Connected".into());
                    let desc = if webdav.is_empty() {
                        st.service_status.zotero_username.clone()
                    } else {
                        Some(format!(
                            "{} · WebDAV configured",
                            st.service_status
                                .zotero_username
                                .as_deref()
                                .unwrap_or("Zotero")
                        ))
                    };
                    st.toast("Connected to Zotero", desc, ToastKind::Success, cx);
                });
            }
            _ => {}
        }
    }

    fn execute_menu_item(&mut self, label: String, action: MenuAction, cx: &mut Context<Self>) {
        if matches!(action, MenuAction::Noop) {
            match label.as_str() {
                "Remove colour" => {
                    let target = cx
                        .try_global::<RemoveTagColorTarget>()
                        .and_then(|g| g.0.clone());
                    self.state.update(cx, |st, cx| {
                        st.open_menu = None;
                        if let Some(tag) = target {
                            st.set_tag_color(&tag, None, cx);
                        } else {
                            cx.notify();
                        }
                    });
                    return;
                }
                "Library" => {
                    self.state.update(cx, |st, cx| {
                        st.open_menu = None;
                        st.active_tab = ActiveTab::Library;
                        cx.notify();
                    });
                    return;
                }
                "List view" => {
                    self.state.update(cx, |st, cx| {
                        st.open_menu = None;
                        st.set_view_mode(ViewMode::Cards, cx);
                    });
                    return;
                }
                "Classic table" => {
                    self.state.update(cx, |st, cx| {
                        st.open_menu = None;
                        st.set_view_mode(ViewMode::Table, cx);
                    });
                    return;
                }
                "Customize Cards…" => {
                    self.state.update(cx, |st, cx| {
                        st.open_menu = None;
                        st.open_dialog = Some(ActiveDialog::CustomizeCards);
                        cx.notify();
                    });
                    return;
                }
                _ => {}
            }
        }

        self.state.update(cx, |st, cx| {
            st.run_menu_action(action, cx);
        });
    }

    fn render_inner(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        if self.needs_input_focus {
            self.needs_input_focus = false;
            let fh = self.dialog_input.read(cx).focus_handle(cx);
            window.focus(&fh);
        }

        let theme = cx.global::<ThemeTokens>().clone();

        let (open_menu, open_dialog, toasts) = {
            let st = self.state.read(cx);
            (
                st.open_menu.clone(),
                st.open_dialog.clone(),
                st.toasts.clone(),
            )
        };

        if open_menu.is_none() && open_dialog.is_none() && toasts.is_empty() {
            return div();
        }

        let mut root = div()
            .absolute()
            .inset_0()
            .font_family(theme.font_sans.clone());

        if let Some(menu) = open_menu {
            root = root.child(self.render_popup_menu(&menu, &theme, window, cx));
        }

        if let Some(dialog) = open_dialog {
            root = root.child(self.render_dialog(&dialog, &theme, cx));
        }

        if !toasts.is_empty() {
            root = root.child(self.render_toasts(&toasts, &theme, cx));
        }

        root
    }

    fn render_popup_menu(
        &self,
        menu: &OpenMenu,
        theme: &ThemeTokens,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let vp = window.viewport_size();
        let has_lead = menu.items.iter().any(|it| match it {
            PopupMenuItem::Action { icon, checked, .. } => icon.is_some() || *checked,
            _ => false,
        });
        let auto_w: f32 = menu
            .items
            .iter()
            .map(|it| match it {
                PopupMenuItem::Action {
                    label, shortcut, ..
                } => {
                    let lead_w = if has_lead { 24.0 } else { 0.0 };
                    let label_w = label.chars().count() as f32 * 7.8 * theme.scale;
                    let sc_w = shortcut.as_ref().map_or(0.0, |s| {
                        18.0 + s.chars().count() as f32 * 6.8 * theme.scale
                    });
                    lead_w + label_w + sc_w + 38.0
                }
                PopupMenuItem::Heading(text) => {
                    text.chars().count() as f32 * 7.2 * theme.scale + 24.0
                }
                PopupMenuItem::Separator => 0.0,
            })
            .fold(180.0f32, f32::max);
        let menu_w = menu.width.max(auto_w).clamp(180.0, 380.0);
        let est_h: f32 = 10.0
            + menu
                .items
                .iter()
                .map(|it| match it {
                    PopupMenuItem::Separator => 9.0,
                    PopupMenuItem::Heading(_) => 26.0,
                    PopupMenuItem::Action { .. } => 30.0,
                })
                .sum::<f32>();

        let max_x = (f32::from(vp.width) - menu_w - 8.0).max(8.0);
        let max_y = (f32::from(vp.height) - est_h.min(480.0) - 8.0).max(8.0);
        let left = f32::from(menu.position.x).clamp(8.0, max_x);
        let top = f32::from(menu.position.y).clamp(8.0, max_y);

        let mut panel = div()
            .id("overlay-menu-panel")
            .occlude()
            .absolute()
            .left(px(left))
            .top(px(top))
            .w(px(menu_w))
            .max_h(px(480.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .rounded(px(8.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .p(px(4.))
            .shadow(theme.raised_shadow())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation());

        let accent = theme.accent;
        let destructive = theme.destructive;

        for (idx, item) in menu.items.iter().enumerate() {
            match item {
                PopupMenuItem::Separator => {
                    panel = panel.child(
                        div()
                            .my(px(4.))
                            .h(px(1.))
                            .w_full()
                            .flex_none()
                            .bg(theme.border),
                    );
                }
                PopupMenuItem::Heading(text) => {
                    panel = panel.child(
                        div().flex().flex_none().px(px(8.)).py(px(4.)).child(
                            div()
                                .text_size(px(11. * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.muted_foreground)
                                .child(text.clone()),
                        ),
                    );
                }
                PopupMenuItem::Action {
                    label,
                    icon: icon_name,
                    shortcut,
                    checked,
                    danger,
                    disabled,
                    action,
                } => {
                    let fg = if *danger {
                        theme.destructive
                    } else {
                        theme.popover_foreground
                    };
                    let hover_bg = if *danger {
                        with_alpha(destructive, 0.12)
                    } else {
                        accent
                    };

                    let mut row = div()
                        .id(("overlay-menu-item", idx))
                        .flex()
                        .flex_none()
                        .w_full()
                        .items_center()
                        .gap(px(8.))
                        .rounded(px(5.))
                        .px(px(8.))
                        .py(px(6.))
                        .when(!*disabled, |d| {
                            d.cursor_pointer().hover(move |s| s.bg(hover_bg))
                        })
                        .when(*disabled, |d| d.opacity(0.45));

                    if !*disabled {
                        let act = action.clone();
                        let lbl = label.clone();
                        row = row.on_click(cx.listener(move |this, _, _, cx| {
                            // Never let closing the menu propagate or steal focus back from
                            // a newly opened dialog input or inline editor.
                            cx.stop_propagation();
                            this.execute_menu_item(lbl.clone(), act.clone(), cx);
                        }));
                    }

                    if has_lead {
                        let mut lead = div()
                            .flex()
                            .size(px(14.))
                            .flex_none()
                            .items_center()
                            .justify_center();
                        if *checked {
                            lead = lead.child(icon("check", 14., fg));
                        } else if let Some(ic) = icon_name {
                            let ic_color = if *danger {
                                theme.destructive
                            } else {
                                theme.muted_foreground
                            };
                            lead = lead.child(icon(ic, 14., ic_color));
                        }
                        row = row.child(lead);
                    }

                    row = row.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(13. * theme.scale))
                            .text_color(fg)
                            .child(label.clone()),
                    );

                    if let Some(sc) = shortcut {
                        row = row.child(
                            div()
                                .ml(px(16.))
                                .flex_none()
                                .text_size(px(11.5 * theme.scale))
                                .text_color(with_alpha(fg, 0.6))
                                .whitespace_nowrap()
                                .child(sc.clone()),
                        );
                    }

                    panel = panel.child(row);
                }
            }
        }

        div()
            .absolute()
            .inset_0()
            .child(
                div()
                    .id("overlay-menu-backdrop")
                    .absolute()
                    .inset_0()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.state.update(cx, |st, cx| st.close_menu(cx));
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.state.update(cx, |st, cx| st.close_menu(cx));
                        }),
                    ),
            )
            .child(panel)
    }

    fn render_dialog(
        &self,
        dialog: &ActiveDialog,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let card_w = match dialog {
            ActiveDialog::TagColorPicker { .. } => 360.,
            ActiveDialog::CustomizeCards => 400.,
            ActiveDialog::MergeTag { .. } => 430.,
            ActiveDialog::NewItem { .. } | ActiveDialog::AddByIdentifier => 440.,
            ActiveDialog::ImportFile
            | ActiveDialog::ExportLibrary { .. }
            | ActiveDialog::CollectionStylePicker { .. } => 480.,
            ActiveDialog::ZoteroSignIn | ActiveDialog::SyncStatus => 490.,
            ActiveDialog::ShortcutHelp
            | ActiveDialog::DiagnosticReport
            | ActiveDialog::FirstRun => 520.,
            ActiveDialog::DuplicateMerge | ActiveDialog::PluginManager => 540.,
            ActiveDialog::SavedSearchBuilder | ActiveDialog::EditSavedSearch { .. } => 600.,
            _ => 400.,
        };

        let card_body = match dialog {
            ActiveDialog::NewCollection { parent_key, .. } => {
                let title = if parent_key.is_some() {
                    "New Subcollection"
                } else {
                    "New Collection"
                };
                self.render_input_dialog(
                    title,
                    Some("Enter a name for the new collection."),
                    "Create",
                    theme,
                    cx,
                )
                .into_any_element()
            }
            ActiveDialog::RenameCollection { .. } => self
                .render_input_dialog("Rename Collection", None, "Rename", theme, cx)
                .into_any_element(),
            ActiveDialog::NewItem { .. } => {
                self.render_new_item_dialog(theme, cx).into_any_element()
            }
            ActiveDialog::AddByIdentifier => self
                .render_add_by_identifier_dialog(theme, cx)
                .into_any_element(),
            ActiveDialog::TagColorPicker { tag } => self
                .render_tag_color_picker(tag, theme, cx)
                .into_any_element(),
            ActiveDialog::ConfirmEmptyTrash { count } => {
                let n = *count;
                let body = format!(
                    "{n} {} will be deleted permanently. This cannot be undone.",
                    if n == 1 { "item" } else { "items" }
                );
                self.render_confirm_dialog(
                    "Empty Trash?",
                    body,
                    "Empty Trash",
                    theme,
                    cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |st, cx| {
                            st.open_dialog = None;
                            st.empty_trash(cx);
                        });
                    }),
                    cx,
                )
                .into_any_element()
            }
            ActiveDialog::ConfirmDeleteCollection { key, name } => {
                let key = key.clone();
                self.render_confirm_dialog(
                    &format!("Delete collection \"{name}\"?"),
                    "The items inside are kept in your library; only the collection is removed."
                        .into(),
                    "Delete",
                    theme,
                    cx.listener(move |this, _, _, cx| {
                        let k = key.clone();
                        this.state.update(cx, |st, cx| {
                            st.open_dialog = None;
                            st.delete_collection(&k, cx);
                        });
                    }),
                    cx,
                )
                .into_any_element()
            }
            ActiveDialog::ConfirmDeleteTag { tag } => {
                let tag_name = tag.clone();
                self.render_confirm_dialog(
                    &format!("Delete tag \"{tag}\"?"),
                    "The tag will be removed from all matching items in your library.".into(),
                    "Delete Tag",
                    theme,
                    cx.listener(move |this, _, _, cx| {
                        let t = tag_name.clone();
                        this.state.update(cx, |st, cx| {
                            st.open_dialog = None;
                            st.delete_tag(&t, cx);
                        });
                    }),
                    cx,
                )
                .into_any_element()
            }
            ActiveDialog::ConfirmDeleteCollectionAndItems { key, name } => {
                let key = key.clone();
                self.render_confirm_dialog(
                    &format!("Delete collection \"{name}\" and items?"),
                    "The collection, its subcollections, and all items inside will be moved to Trash."
                        .into(),
                    "Delete Collection & Items",
                    theme,
                    cx.listener(move |this, _, _, cx| {
                        let k = key.clone();
                        this.state.update(cx, |st, cx| {
                            st.open_dialog = None;
                            st.delete_collection_and_items(&k, cx);
                        });
                    }),
                    cx,
                )
                .into_any_element()
            }
            ActiveDialog::CustomizeCards => {
                self.render_customize_cards_dialog(theme, cx).into_any_element()
            }
            ActiveDialog::ImportFile => self.render_import_dialog(theme, cx).into_any_element(),
            ActiveDialog::ExportLibrary { scope } => self
                .render_export_dialog(scope, theme, cx)
                .into_any_element(),
            ActiveDialog::SavedSearchBuilder => self
                .render_saved_search_builder_dialog(None, theme, cx)
                .into_any_element(),
            ActiveDialog::EditSavedSearch { key } => self
                .render_saved_search_builder_dialog(Some(key), theme, cx)
                .into_any_element(),
            ActiveDialog::RenameSavedSearch { .. } => self
                .render_input_dialog("Rename Saved Search", None, "Rename", theme, cx)
                .into_any_element(),
            ActiveDialog::RenameTag { tag } => self
                .render_input_dialog(
                    &format!("Rename tag \"{tag}\""),
                    Some("Updates all items carrying this tag in the current library."),
                    "Rename Tag",
                    theme,
                    cx,
                )
                .into_any_element(),
            ActiveDialog::MergeTag { tag } => self
                .render_merge_tag_dialog(tag, theme, cx)
                .into_any_element(),
            ActiveDialog::CollectionStylePicker { key, .. } => self
                .render_collection_style_picker_dialog(key, theme, cx)
                .into_any_element(),
            ActiveDialog::NewCollectionSection { .. } => self
                .render_input_dialog(
                    "New Collection Section",
                    Some("Organise top-level collections into collapsible sidebar sections."),
                    "Create Section",
                    theme,
                    cx,
                )
                .into_any_element(),
            ActiveDialog::RenameCollectionSection { name } => self
                .render_input_dialog(
                    &format!("Rename section \"{name}\""),
                    None,
                    "Rename",
                    theme,
                    cx,
                )
                .into_any_element(),
            ActiveDialog::ShortcutHelp => self
                .render_shortcut_help_dialog(theme, cx)
                .into_any_element(),
            ActiveDialog::DiagnosticReport => self
                .render_diagnostic_report_dialog(theme, cx)
                .into_any_element(),
            ActiveDialog::FirstRun => self.render_first_run_dialog(theme, cx).into_any_element(),
            ActiveDialog::SyncStatus => self
                .render_sync_status_dialog(theme, cx)
                .into_any_element(),
            ActiveDialog::DuplicateMerge => self
                .render_duplicate_merge_dialog(theme, cx)
                .into_any_element(),
            ActiveDialog::PluginManager => self
                .render_plugin_manager_dialog(theme, cx)
                .into_any_element(),
            ActiveDialog::ZoteroSignIn => self
                .render_zotero_sign_in_dialog(theme, cx)
                .into_any_element(),
        };

        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            // Dimmed click-away backdrop
            .child(
                div()
                    .id("overlay-dialog-backdrop")
                    .absolute()
                    .inset_0()
                    .bg(rgba(0x00000044))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.close_dialog(cx);
                        }),
                    ),
            )
            // Centered modal card
            .child(
                div()
                    .id("overlay-dialog-card")
                    .occlude()
                    .relative()
                    .flex()
                    .flex_col()
                    .w(px(card_w))
                    .max_w(px(640.))
                    .rounded(px(12.))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.popover)
                    .p(px(20.))
                    .shadow(theme.raised_shadow())
                    .child(card_body),
            )
    }

    fn render_input_dialog(
        &self,
        title: &str,
        description: Option<&str>,
        confirm_label: &str,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut col = div().flex().flex_col().gap(px(12.)).w_full();

        col = col.child(dialog_title(title, theme));
        if let Some(desc) = description {
            col = col.child(dialog_description(desc, theme));
        }

        col = col.child(self.dialog_input.clone()).child(
            div()
                .mt(px(4.))
                .flex()
                .items_center()
                .justify_end()
                .gap(px(8.))
                .child(
                    button(
                        "dialog-cancel-btn",
                        "Cancel",
                        None,
                        ButtonVariant::Outline,
                        30.,
                        theme,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                )
                .child(
                    button(
                        "dialog-confirm-btn",
                        confirm_label.to_owned(),
                        None,
                        ButtonVariant::Primary,
                        30.,
                        theme,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.submit_active_dialog(cx))),
                ),
        );

        col
    }

    fn render_new_item_dialog(
        &self,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let hover_border = with_alpha(theme.primary, 0.5);
        let mut pills = div().flex().flex_wrap().gap(px(6.)).w_full();

        for (idx, &(ty, label)) in NEW_ITEM_TYPES.iter().enumerate() {
            let active = self.new_item_type == ty;
            let fg = if active {
                theme.primary_deep
            } else {
                theme.secondary_foreground
            };

            pills = pills.child(
                div()
                    .id(("new-item-type", idx))
                    .flex()
                    .h(px(28.))
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    .rounded(px(7.))
                    .border_1()
                    .px(px(10.))
                    .cursor_pointer()
                    .when(active, |d| {
                        d.bg(theme.primary_tint).border_color(theme.primary_line)
                    })
                    .when(!active, |d| {
                        d.bg(theme.background)
                            .border_color(theme.border)
                            .hover(move |s| s.border_color(hover_border))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.new_item_type = ty.to_owned();
                        cx.notify();
                    }))
                    .child(icon(item_type_icon(ty), 13., fg))
                    .child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .font_weight(if active {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(fg)
                            .whitespace_nowrap()
                            .child(label),
                    ),
            );
        }

        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title("New Item", theme))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground)
                            .child("Item Type"),
                    )
                    .child(pills),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground)
                            .child("Title"),
                    )
                    .child(self.dialog_input.clone()),
            )
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        button(
                            "dialog-new-item-cancel",
                            "Cancel",
                            None,
                            ButtonVariant::Outline,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                    )
                    .child(
                        button(
                            "dialog-new-item-create",
                            "Create Item",
                            None,
                            ButtonVariant::Primary,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.submit_active_dialog(cx))),
                    ),
            )
    }

    fn render_tag_color_picker(
        &self,
        tag: &str,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let current_color = self
            .state
            .read(cx)
            .tag_colors
            .get(tag)
            .map(|c| c.color.to_ascii_lowercase());
        let has_current = current_color.is_some();
        let accent = theme.accent;

        let mut grid = div().flex().flex_wrap().gap(px(8.)).w_full();
        for (idx, &(name, hex)) in TAG_PALETTE.iter().enumerate() {
            let selected = current_color.as_deref() == Some(&hex.to_ascii_lowercase());
            let swatch_color = parse_hex_color(hex).unwrap_or(theme.primary);
            let tag_clone = tag.to_owned();

            grid = grid.child(
                div()
                    .id(("tag-swatch", idx))
                    .flex()
                    .w(px(92.))
                    .flex_col()
                    .items_center()
                    .gap(px(4.))
                    .rounded(px(8.))
                    .border_1()
                    .py(px(8.))
                    .cursor_pointer()
                    .when(selected, |d| d.border_color(theme.primary).bg(theme.primary_soft))
                    .when(!selected, |d| {
                        d.border_color(Hsla::transparent_black())
                            .hover(move |s| s.bg(accent))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let t = tag_clone.clone();
                        this.state.update(cx, |st, cx| {
                            st.open_dialog = None;
                            st.set_tag_color_at_slot(&t, Some(hex), Some(idx + 1), cx);
                        });
                    }))
                    .child(div().size(px(22.)).rounded_full().bg(swatch_color))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .child(
                                div()
                                    .text_size(px(12. * theme.scale))
                                    .text_color(theme.secondary_foreground)
                                    .child(name),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5 * theme.scale))
                                    .font_family(theme.font_mono.clone())
                                    .text_color(theme.muted_foreground)
                                    .child(format!("{}", idx + 1)),
                            ),
                    ),
            );
        }

        let tag_for_remove = tag.to_owned();
        let mut footer = div()
            .mt(px(4.))
            .flex()
            .items_center()
            .justify_end()
            .gap(px(8.));

        if has_current {
            footer = footer.child(
                button(
                    "dialog-tag-color-remove",
                    "Remove colour",
                    None,
                    ButtonVariant::Outline,
                    30.,
                    theme,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    let t = tag_for_remove.clone();
                    this.state.update(cx, |st, cx| {
                        st.open_dialog = None;
                        st.set_tag_color(&t, None, cx);
                    });
                })),
            );
        }

        footer = footer.child(
            button(
                "dialog-tag-color-cancel",
                "Cancel",
                None,
                ButtonVariant::Outline,
                30.,
                theme,
            )
            .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
        );

        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title(&format!("Colour for \"{tag}\""), theme))
            .child(grid)
            .child(footer)
    }

    fn render_confirm_dialog(
        &self,
        title: &str,
        body: String,
        confirm_label: &str,
        theme: &ThemeTokens,
        on_confirm: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title(title, theme))
            .child(dialog_description(&body, theme))
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        button(
                            "dialog-confirm-cancel",
                            "Cancel",
                            None,
                            ButtonVariant::Outline,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                    )
                    .child(
                        button(
                            "dialog-confirm-danger",
                            confirm_label.to_owned(),
                            None,
                            ButtonVariant::Danger,
                            30.,
                            theme,
                        )
                        .on_click(on_confirm),
                    ),
            )
    }

    fn render_customize_cards_dialog(
        &self,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (
            density,
            show_star,
            show_tags,
            show_venue,
            show_abstract,
            show_doi,
            show_citekey,
            show_icons,
            show_actions,
            show_unread,
        ) = {
            let st = self.state.read(cx);
            (
                st.card_density,
                st.show_card_star,
                st.show_card_tags,
                st.show_card_venue,
                st.show_card_abstract,
                st.show_card_doi,
                st.show_card_citekey,
                st.show_card_icons,
                st.show_card_actions,
                st.show_unread_dots,
            )
        };

        let hover_bg = with_alpha(theme.foreground, 0.05);

        let density_row = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .child(
                div()
                    .text_size(px(13. * theme.scale))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.popover_foreground)
                    .child("Card density"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .rounded(px(8.))
                    .bg(theme.muted)
                    .p(px(2.))
                    .child(
                        div()
                            .id("density-comfortable")
                            .flex()
                            .h(px(26.))
                            .items_center()
                            .rounded(px(6.))
                            .px(px(10.))
                            .cursor_pointer()
                            .when(density == CardDensity::Comfortable, |d| {
                                d.bg(theme.background).shadow(theme.sm_shadow())
                            })
                            .when(density != CardDensity::Comfortable, |d| {
                                d.hover(move |s| s.bg(hover_bg))
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.update(cx, |st, cx| {
                                    st.card_density = CardDensity::Comfortable;
                                    st.save_prefs_now();
                                    cx.notify();
                                });
                            }))
                            .child(
                                div()
                                    .text_size(px(12. * theme.scale))
                                    .font_weight(if density == CardDensity::Comfortable {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(theme.foreground)
                                    .child("Comfortable"),
                            ),
                    )
                    .child(
                        div()
                            .id("density-compact")
                            .flex()
                            .h(px(26.))
                            .items_center()
                            .rounded(px(6.))
                            .px(px(10.))
                            .cursor_pointer()
                            .when(density == CardDensity::Compact, |d| {
                                d.bg(theme.background).shadow(theme.sm_shadow())
                            })
                            .when(density != CardDensity::Compact, |d| {
                                d.hover(move |s| s.bg(hover_bg))
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.update(cx, |st, cx| {
                                    st.card_density = CardDensity::Compact;
                                    st.save_prefs_now();
                                    cx.notify();
                                });
                            }))
                            .child(
                                div()
                                    .text_size(px(12. * theme.scale))
                                    .font_weight(if density == CardDensity::Compact {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(theme.foreground)
                                    .child("Compact"),
                            ),
                    ),
            );

        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .w_full()
            .child(dialog_title("Customise Cards", theme))
            .child(density_row)
            .child(divider(theme))
            .child(customize_toggle_row(
                "card-opt-star",
                "Show star toggle",
                show_star,
                theme,
                cx.listener(|this, _, _, cx| {
                    this.state.update(cx, |st, cx| {
                        st.show_card_star = !st.show_card_star;
                        st.save_prefs_now();
                        cx.notify();
                    });
                }),
            ))
            .child(customize_toggle_row(
                "card-opt-tags",
                "Show tag badges",
                show_tags,
                theme,
                cx.listener(|this, _, _, cx| {
                    this.state.update(cx, |st, cx| {
                        st.show_card_tags = !st.show_card_tags;
                        st.save_prefs_now();
                        cx.notify();
                    });
                }),
            ))
            .child(customize_toggle_row(
                "card-opt-venue",
                "Show venue / publication",
                show_venue,
                theme,
                cx.listener(|this, _, _, cx| {
                    this.state.update(cx, |st, cx| {
                        st.show_card_venue = !st.show_card_venue;
                        st.save_prefs_now();
                        cx.notify();
                    });
                }),
            ))
            .child(customize_toggle_row(
                "card-opt-abstract",
                "Show abstract snippet",
                show_abstract,
                theme,
                cx.listener(|this, _, _, cx| {
                    this.state.update(cx, |st, cx| {
                        st.show_card_abstract = !st.show_card_abstract;
                        st.save_prefs_now();
                        cx.notify();
                    });
                }),
            ))
            .child(customize_toggle_row(
                "card-opt-doi",
                "Show DOI",
                show_doi,
                theme,
                cx.listener(|this, _, _, cx| {
                    this.state.update(cx, |st, cx| {
                        st.show_card_doi = !st.show_card_doi;
                        st.save_prefs_now();
                        cx.notify();
                    });
                }),
            ))
            .child(customize_toggle_row(
                "card-opt-citekey",
                "Show citation key",
                show_citekey,
                theme,
                cx.listener(|this, _, _, cx| {
                    this.state.update(cx, |st, cx| {
                        st.show_card_citekey = !st.show_card_citekey;
                        st.save_prefs_now();
                        cx.notify();
                    });
                }),
            ))
            .child(customize_toggle_row(
                "card-opt-icons",
                "Show item type & attachment icons",
                show_icons,
                theme,
                cx.listener(|this, _, _, cx| {
                    this.state.update(cx, |st, cx| {
                        st.show_card_icons = !st.show_card_icons;
                        st.save_prefs_now();
                        cx.notify();
                    });
                }),
            ))
            .child(customize_toggle_row(
                "card-opt-actions",
                "Show hover quick actions",
                show_actions,
                theme,
                cx.listener(|this, _, _, cx| {
                    this.state.update(cx, |st, cx| {
                        st.show_card_actions = !st.show_card_actions;
                        st.save_prefs_now();
                        cx.notify();
                    });
                }),
            ))
            .child(customize_toggle_row(
                "card-opt-unread",
                "Show unread dots",
                show_unread,
                theme,
                cx.listener(|this, _, _, cx| {
                    this.state.update(cx, |st, cx| {
                        st.show_unread_dots = !st.show_unread_dots;
                        st.save_prefs_now();
                        cx.notify();
                    });
                }),
            ))
            .child(divider(theme))
            .child(
                div()
                    .mt(px(2.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        button(
                            "dialog-customize-reset",
                            "Reset Defaults",
                            None,
                            ButtonVariant::Ghost,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.state.update(cx, |st, cx| {
                                st.reset_card_defaults(cx);
                            });
                        })),
                    )
                    .child(
                        button(
                            "dialog-customize-done",
                            "Done",
                            None,
                            ButtonVariant::Primary,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                    ),
            )
    }

    fn render_add_by_identifier_dialog(
        &self,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let draft = self.dialog_input.read(cx).text().trim().to_owned();
        let (status_badge_label, status_detail, is_detected) = detect_identifier_status(&draft);

        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title("Add Item by Identifier", theme))
            .child(dialog_description(
                "Supports DOI, ISBN, PMID, arXiv ID — resolves via Crossref/OpenAlex/arXiv",
                theme,
            ))
            .child(self.dialog_input.clone())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .rounded(px(7.))
                    .border_1()
                    .border_color(if is_detected {
                        theme.primary_line
                    } else {
                        theme.border_soft
                    })
                    .bg(if is_detected {
                        theme.primary_tint
                    } else {
                        theme.muted
                    })
                    .px(px(10.))
                    .py(px(7.))
                    .child(icon(
                        if is_detected {
                            "wand-sparkles"
                        } else {
                            "info"
                        },
                        13.,
                        if is_detected {
                            theme.primary
                        } else {
                            theme.muted_foreground
                        },
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(1.))
                            .child(
                                div()
                                    .text_size(px(11.5 * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if is_detected {
                                        theme.primary_deep
                                    } else {
                                        theme.foreground
                                    })
                                    .child(status_badge_label),
                            )
                            .child(
                                div()
                                    .text_size(px(11. * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child(status_detail),
                            ),
                    ),
            )
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        button(
                            "dialog-id-cancel",
                            "Cancel",
                            None,
                            ButtonVariant::Outline,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                    )
                    .child(
                        button(
                            "dialog-id-confirm",
                            "Look Up & Add",
                            Some("wand-sparkles"),
                            ButtonVariant::Primary,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.submit_active_dialog(cx))),
                    ),
            )
    }

    fn render_import_dialog(
        &self,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let hover_border = with_alpha(theme.primary, 0.5);
        let mut pills = div().flex().flex_wrap().gap(px(6.)).w_full();

        for (idx, &(fmt_id, label)) in IMPORT_FORMATS.iter().enumerate() {
            let active = self.import_format == fmt_id;
            let fg = if active {
                theme.primary_deep
            } else {
                theme.secondary_foreground
            };

            pills = pills.child(
                div()
                    .id(("import-fmt", idx))
                    .flex()
                    .h(px(28.))
                    .flex_none()
                    .items_center()
                    .rounded(px(7.))
                    .border_1()
                    .px(px(10.))
                    .cursor_pointer()
                    .when(active, |d| {
                        d.bg(theme.primary_tint).border_color(theme.primary_line)
                    })
                    .when(!active, |d| {
                        d.bg(theme.background)
                            .border_color(theme.border)
                            .hover(move |s| s.border_color(hover_border))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.import_format = fmt_id.to_owned();
                        let ph = import_placeholder_for_format(fmt_id);
                        this.dialog_input.update(cx, |inp, cx| {
                            inp.set_placeholder(ph, cx);
                        });
                        cx.notify();
                    }))
                    .child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .font_weight(if active {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(fg)
                            .whitespace_nowrap()
                            .child(label),
                    ),
            );
        }

        let is_mendeley = self.import_format == "mendeley";

        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title("Import References", theme))
            .child(dialog_description(
                "Import papers from BibTeX, RIS, CSL-JSON, Zotero, or Mendeley Desktop.",
                theme,
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(5.))
                    .w_full()
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground)
                            .child("Source file path"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .w_full()
                            .child(div().flex_1().min_w_0().child(self.dialog_input.clone()))
                            .child(
                                button(
                                    "dialog-import-browse",
                                    "Browse…",
                                    Some("folder-open"),
                                    ButtonVariant::Outline,
                                    30.,
                                    theme,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.browse_import_file(cx);
                                })),
                            ),
                    ),
            )
            .when(is_mendeley, |col| {
                col.child(
                    div()
                        .flex()
                        .items_start()
                        .gap(px(8.))
                        .rounded(px(7.))
                        .border_1()
                        .border_color(theme.primary_line)
                        .bg(theme.primary_soft)
                        .px(px(10.))
                        .py(px(7.))
                        .child(icon("info", 13., theme.primary_deep))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .text_size(px(11.5 * theme.scale))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.primary_deep)
                                        .child("Mendeley Desktop library location"),
                                )
                                .child(
                                    div()
                                        .text_size(px(11. * theme.scale))
                                        .font_family(theme.font_mono.clone())
                                        .text_color(theme.secondary_foreground)
                                        .child(mendeley_location_hint()),
                                ),
                        ),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground)
                            .child("Format"),
                    )
                    .child(pills),
            )
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        button(
                            "dialog-import-cancel",
                            "Cancel",
                            None,
                            ButtonVariant::Outline,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                    )
                    .child(
                        button(
                            "dialog-import-submit",
                            "Import",
                            Some("upload"),
                            ButtonVariant::Primary,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.submit_active_dialog(cx))),
                    ),
            )
    }

    fn render_export_dialog(
        &self,
        scope: &str,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let hover_border = with_alpha(theme.primary, 0.5);
        let mut pills = div().flex().flex_wrap().gap(px(6.)).w_full();

        for (idx, &(fmt_id, label, ext)) in EXPORT_FORMATS.iter().enumerate() {
            let active = self.export_format == fmt_id;
            let fg = if active {
                theme.primary_deep
            } else {
                theme.secondary_foreground
            };

            pills = pills.child(
                div()
                    .id(("export-fmt", idx))
                    .flex()
                    .h(px(28.))
                    .flex_none()
                    .items_center()
                    .rounded(px(7.))
                    .border_1()
                    .px(px(10.))
                    .cursor_pointer()
                    .when(active, |d| {
                        d.bg(theme.primary_tint).border_color(theme.primary_line)
                    })
                    .when(!active, |d| {
                        d.bg(theme.background)
                            .border_color(theme.border)
                            .hover(move |s| s.border_color(hover_border))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.export_format = fmt_id.to_owned();
                        let cur = this.dialog_input.read(cx).text().trim().to_owned();
                        if cur.is_empty() || cur.starts_with("zinc-export.") {
                            this.dialog_input.update(cx, |inp, cx| {
                                inp.set_text(format!("zinc-export.{ext}"), cx);
                            });
                        }
                        cx.notify();
                    }))
                    .child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .font_weight(if active {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(fg)
                            .whitespace_nowrap()
                            .child(label),
                    ),
            );
        }

        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title("Export Library", theme))
            .child(dialog_description(
                &format!("Export {scope} to a standard bibliographic interchange format."),
                theme,
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground)
                            .child("Format"),
                    )
                    .child(pills),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(5.))
                    .w_full()
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground)
                            .child("Destination path"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .w_full()
                            .child(div().flex_1().min_w_0().child(self.dialog_input.clone()))
                            .child(
                                button(
                                    "dialog-export-browse",
                                    "Browse…",
                                    Some("folder-open"),
                                    ButtonVariant::Outline,
                                    30.,
                                    theme,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.browse_export_path(cx);
                                })),
                            ),
                    ),
            )
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        button(
                            "dialog-export-cancel",
                            "Cancel",
                            None,
                            ButtonVariant::Outline,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                    )
                    .child(
                        button(
                            "dialog-export-submit",
                            "Export",
                            Some("download"),
                            ButtonVariant::Primary,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.submit_active_dialog(cx))),
                    ),
            )
    }

    fn render_saved_search_builder_dialog(
        &self,
        edit_key: Option<&str>,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let hover_bg = with_alpha(theme.foreground, 0.05);
        let hover_border = with_alpha(theme.primary, 0.5);
        let is_edit = edit_key.is_some();

        let current_conds = self.current_search_conditions(cx);
        let active_count = current_conds
            .iter()
            .filter(|c| !c.value.trim().is_empty())
            .count();
        let preview_matches = self
            .state
            .read(cx)
            .preview_saved_search_count(self.search_match_all, &current_conds);

        let match_row = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(px(12.5 * theme.scale))
                            .text_color(theme.popover_foreground)
                            .child("Match"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(2.))
                            .rounded(px(7.))
                            .bg(theme.muted)
                            .p(px(2.))
                            .child(
                                div()
                                    .id("ss-match-all")
                                    .flex()
                                    .h(px(24.))
                                    .items_center()
                                    .rounded(px(5.))
                                    .px(px(10.))
                                    .cursor_pointer()
                                    .when(self.search_match_all, |d| {
                                        d.bg(theme.background).shadow(theme.sm_shadow())
                                    })
                                    .when(!self.search_match_all, |d| {
                                        d.hover(move |s| s.bg(hover_bg))
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.search_match_all = true;
                                        cx.notify();
                                    }))
                                    .child(
                                        div()
                                            .text_size(px(12. * theme.scale))
                                            .font_weight(if self.search_match_all {
                                                FontWeight::MEDIUM
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(theme.foreground)
                                            .child("ALL"),
                                    ),
                            )
                            .child(
                                div()
                                    .id("ss-match-any")
                                    .flex()
                                    .h(px(24.))
                                    .items_center()
                                    .rounded(px(5.))
                                    .px(px(10.))
                                    .cursor_pointer()
                                    .when(!self.search_match_all, |d| {
                                        d.bg(theme.background).shadow(theme.sm_shadow())
                                    })
                                    .when(self.search_match_all, |d| {
                                        d.hover(move |s| s.bg(hover_bg))
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.search_match_all = false;
                                        cx.notify();
                                    }))
                                    .child(
                                        div()
                                            .text_size(px(12. * theme.scale))
                                            .font_weight(if !self.search_match_all {
                                                FontWeight::MEDIUM
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(theme.foreground)
                                            .child("ANY"),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(12.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child("of the following conditions:"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .rounded_full()
                    .border_1()
                    .border_color(if active_count > 0 {
                        theme.primary_line
                    } else {
                        theme.border_soft
                    })
                    .bg(if active_count > 0 {
                        theme.primary_tint
                    } else {
                        theme.muted
                    })
                    .px(px(9.))
                    .py(px(2.))
                    .child(icon(
                        "search",
                        11.,
                        if active_count > 0 {
                            theme.primary
                        } else {
                            theme.muted_foreground
                        },
                    ))
                    .child(
                        div()
                            .text_size(px(11. * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if active_count > 0 {
                                theme.primary_deep
                            } else {
                                theme.muted_foreground
                            })
                            .whitespace_nowrap()
                            .child(if active_count == 0 {
                                "Enter a value to preview".to_owned()
                            } else if preview_matches == 1 {
                                "1 matching item".to_owned()
                            } else {
                                format!("{preview_matches} matching items")
                            }),
                    ),
            );

        let mut rows_list = div()
            .id("ss-rows-scroll")
            .flex()
            .flex_col()
            .gap(px(6.))
            .max_h(px(260.))
            .overflow_y_scroll();

        let row_count = self.search_rows.len();
        for (idx, row) in self.search_rows.iter().enumerate() {
            let field_open = self.search_expanded_picker == Some((idx, true));
            let op_open = self.search_expanded_picker == Some((idx, false));
            let mut row_block = div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .rounded(px(8.))
                .border_1()
                .border_color(theme.border)
                .bg(theme.muted)
                .p(px(8.));

            let controls = div()
                .flex()
                .items_center()
                .gap(px(6.))
                .w_full()
                // Field selector pill
                .child(
                    div()
                        .id(("ss-row-field-btn", idx))
                        .flex()
                        .h(px(30.))
                        .w(px(116.))
                        .flex_none()
                        .items_center()
                        .justify_between()
                        .gap(px(4.))
                        .rounded(px(6.))
                        .border_1()
                        .px(px(8.))
                        .cursor_pointer()
                        .when(field_open, |d| {
                            d.bg(theme.primary_tint).border_color(theme.primary_line)
                        })
                        .when(!field_open, |d| {
                            d.bg(theme.background)
                                .border_color(theme.input)
                                .hover(move |s| s.border_color(hover_border))
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.search_expanded_picker = if this.search_expanded_picker == Some((idx, true)) {
                                None
                            } else {
                                Some((idx, true))
                            };
                            cx.notify();
                        }))
                        .child(
                            div()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(px(12. * theme.scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.foreground)
                                .child(search_field_label(&row.field)),
                        )
                        .child(icon("chevron-down", 12., theme.muted_foreground)),
                )
                // Operator selector pill
                .child(
                    div()
                        .id(("ss-row-op-btn", idx))
                        .flex()
                        .h(px(30.))
                        .w(px(126.))
                        .flex_none()
                        .items_center()
                        .justify_between()
                        .gap(px(4.))
                        .rounded(px(6.))
                        .border_1()
                        .px(px(8.))
                        .cursor_pointer()
                        .when(op_open, |d| {
                            d.bg(theme.primary_tint).border_color(theme.primary_line)
                        })
                        .when(!op_open, |d| {
                            d.bg(theme.background)
                                .border_color(theme.input)
                                .hover(move |s| s.border_color(hover_border))
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.search_expanded_picker = if this.search_expanded_picker == Some((idx, false)) {
                                None
                            } else {
                                Some((idx, false))
                            };
                            cx.notify();
                        }))
                        .child(
                            div()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(px(12. * theme.scale))
                                .text_color(theme.foreground)
                                .child(search_op_label(&row.operator)),
                        )
                        .child(icon("chevron-down", 12., theme.muted_foreground)),
                )
                // Value text input
                .child(div().flex_1().min_w_0().child(row.input.clone()))
                // Remove row button
                .child(
                    div()
                        .id(("ss-row-rm", idx))
                        .flex()
                        .size(px(28.))
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .rounded(px(6.))
                        .border_1()
                        .border_color(theme.input)
                        .bg(theme.background)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.search_expanded_picker = None;
                            if this.search_rows.len() > 1 {
                                this.search_rows.remove(idx);
                            } else if let Some(first) = this.search_rows.first_mut() {
                                first.field = "title".into();
                                first.operator = "contains".into();
                                first.input.update(cx, |inp, cx| inp.set_text("", cx));
                            }
                            cx.notify();
                        }))
                        .child(icon(
                            "minus",
                            13.,
                            if row_count > 1 {
                                theme.foreground
                            } else {
                                theme.muted_foreground
                            },
                        )),
                );

            row_block = row_block.child(controls);

            // Inline field picker chips when expanded
            if field_open {
                let mut fchips = div().flex().flex_wrap().gap(px(4.)).w_full();
                for (fidx, &(fid, flabel)) in SEARCH_FIELDS.iter().enumerate() {
                    let active = row.field == fid;
                    fchips = fchips.child(
                        div()
                            .id(("ss-fpick", idx * 32 + fidx))
                            .flex()
                            .h(px(24.))
                            .items_center()
                            .rounded(px(5.))
                            .border_1()
                            .px(px(8.))
                            .cursor_pointer()
                            .when(active, |d| {
                                d.bg(theme.primary_tint).border_color(theme.primary_line)
                            })
                            .when(!active, |d| {
                                d.bg(theme.background)
                                    .border_color(theme.border)
                                    .hover(move |s| s.border_color(hover_border))
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(r) = this.search_rows.get_mut(idx) {
                                    r.field = fid.to_owned();
                                }
                                this.search_expanded_picker = None;
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .text_size(px(11.5 * theme.scale))
                                    .font_weight(if active {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(if active {
                                        theme.primary_deep
                                    } else {
                                        theme.secondary_foreground
                                    })
                                    .child(flabel),
                            ),
                    );
                }
                row_block = row_block.child(fchips);
            }

            // Inline operator picker chips when expanded
            if op_open {
                let mut ochips = div().flex().flex_wrap().gap(px(4.)).w_full();
                for (oidx, &(oid, olabel)) in SEARCH_OPERATORS.iter().enumerate() {
                    let active = row.operator == oid;
                    ochips = ochips.child(
                        div()
                            .id(("ss-opick", idx * 32 + oidx))
                            .flex()
                            .h(px(24.))
                            .items_center()
                            .rounded(px(5.))
                            .border_1()
                            .px(px(8.))
                            .cursor_pointer()
                            .when(active, |d| {
                                d.bg(theme.primary_tint).border_color(theme.primary_line)
                            })
                            .when(!active, |d| {
                                d.bg(theme.background)
                                    .border_color(theme.border)
                                    .hover(move |s| s.border_color(hover_border))
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(r) = this.search_rows.get_mut(idx) {
                                    r.operator = oid.to_owned();
                                }
                                this.search_expanded_picker = None;
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .text_size(px(11.5 * theme.scale))
                                    .font_weight(if active {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(if active {
                                        theme.primary_deep
                                    } else {
                                        theme.secondary_foreground
                                    })
                                    .child(olabel),
                            ),
                    );
                }
                row_block = row_block.child(ochips);
            }

            rows_list = rows_list.child(row_block);
        }

        let mut footer = div()
            .mt(px(4.))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(
                button(
                    "dialog-ss-add-cond",
                    "Add condition",
                    Some("plus"),
                    ButtonVariant::Outline,
                    28.,
                    theme,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    let next = this.make_search_row("title", "contains", "", cx);
                    this.search_rows.push(next);
                    this.search_expanded_picker = None;
                    cx.notify();
                })),
            );

        let mut right_btns = div().flex().items_center().gap(px(8.)).child(
            button(
                "dialog-ss-cancel",
                "Cancel",
                None,
                ButtonVariant::Outline,
                30.,
                theme,
            )
            .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
        );

        if is_edit {
            right_btns = right_btns.child(
                button(
                    "dialog-ss-save-new",
                    "Save as New",
                    None,
                    ButtonVariant::Outline,
                    30.,
                    theme,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    let conds = this.current_search_conditions(cx);
                    let match_all = this.search_match_all;
                    let text = this.dialog_input.read(cx).text().trim().to_owned();
                    let name = if text.is_empty() {
                        "Untitled Saved Search".to_owned()
                    } else {
                        text
                    };
                    this.state.update(cx, |st, cx| {
                        st.open_dialog = None;
                        st.save_saved_search(None, &name, match_all, conds, cx);
                    });
                })),
            );
        }

        right_btns = right_btns.child(
            button(
                "dialog-ss-create",
                if is_edit {
                    "Save Changes"
                } else {
                    "Create Saved Search"
                },
                Some("search"),
                ButtonVariant::Primary,
                30.,
                theme,
            )
            .on_click(cx.listener(|this, _, _, cx| this.submit_active_dialog(cx))),
        );

        footer = footer.child(right_btns);

        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title(
                if is_edit {
                    "Edit Saved Search"
                } else {
                    "New Saved Search"
                },
                theme,
            ))
            .child(dialog_field_label("Name", theme, self.dialog_input.clone()))
            .child(match_row)
            .child(rows_list)
            .child(footer)
    }

    fn render_collection_style_picker_dialog(
        &self,
        key: &str,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (col_name, style, sections, is_nested) = {
            let st = self.state.read(cx);
            let col = st.collections.iter().find(|c| c.key == key);
            (
                col.map(|c| c.name.clone())
                    .unwrap_or_else(|| "Collection".into()),
                st.collection_styles.style_of(key),
                st.collection_styles.sections.clone(),
                col.is_some_and(|c| c.parent_key.is_some()),
            )
        };

        let preview_icon = style.icon.as_deref().unwrap_or("folder-filled");
        let preview_tint = if let Some(hex) = style.color.as_deref().and_then(palette_hex) {
            let base = parse_hex_color(hex)
                .unwrap_or_else(|| collection_folder_color(key, theme.dark));
            if theme.dark {
                mix_hsla(base, 0.25, rgb(0xFFFFFF).into())
            } else {
                base
            }
        } else {
            collection_folder_color(key, theme.dark)
        };

        let hover_bg = with_alpha(theme.foreground, 0.05);
        let accent = theme.accent;
        let tabs: &[(&str, &str)] = if is_nested {
            &[("color", "Colour"), ("icon", "Icon")]
        } else {
            &[("color", "Colour"), ("icon", "Icon"), ("section", "Section")]
        };

        let mut tab_bar = div()
            .flex()
            .items_center()
            .gap(px(2.))
            .rounded(px(8.))
            .bg(theme.muted)
            .p(px(2.))
            .w_full();
        for (tidx, &(tid, tlabel)) in tabs.iter().enumerate() {
            let active = self.col_style_tab == tid;
            tab_bar = tab_bar.child(
                div()
                    .id(("col-style-tab", tidx))
                    .flex()
                    .flex_1()
                    .h(px(26.))
                    .items_center()
                    .justify_center()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .when(active, |d| d.bg(theme.background).shadow(theme.sm_shadow()))
                    .when(!active, |d| d.hover(move |s| s.bg(hover_bg)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.col_style_tab = tid.to_owned();
                        cx.notify();
                    }))
                    .child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .font_weight(if active {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(theme.foreground)
                            .child(tlabel),
                    ),
            );
        }

        let body = match self.col_style_tab.as_str() {
            "icon" => {
                let mut grid = div()
                    .id("col-icon-grid")
                    .flex()
                    .flex_wrap()
                    .gap(px(6.))
                    .max_h(px(240.))
                    .overflow_y_scroll();

                // Default folder option
                let default_sel = style.icon.is_none();
                let k_def = key.to_owned();
                grid = grid.child(
                    div()
                        .id("col-icon-default")
                        .flex()
                        .size(px(40.))
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .rounded(px(8.))
                        .border_1()
                        .cursor_pointer()
                        .when(default_sel, |d| {
                            d.bg(theme.primary_tint).border_color(theme.primary)
                        })
                        .when(!default_sel, |d| {
                            d.border_color(theme.border_soft)
                                .bg(theme.background)
                                .hover(move |s| s.bg(accent))
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let k = k_def.clone();
                            this.state.update(cx, |st, cx| {
                                st.set_collection_icon(&k, None, cx);
                            });
                        }))
                        .child(icon("folder-filled", 18., preview_tint)),
                );

                for (idx, &ic_name) in COLLECTION_ICONS.iter().enumerate() {
                    let selected = style.icon.as_deref() == Some(ic_name);
                    let k_ic = key.to_owned();
                    grid = grid.child(
                        div()
                            .id(("col-icon-opt", idx))
                            .flex()
                            .size(px(40.))
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .rounded(px(8.))
                            .border_1()
                            .cursor_pointer()
                            .when(selected, |d| {
                                d.bg(theme.primary_tint).border_color(theme.primary)
                            })
                            .when(!selected, |d| {
                                d.border_color(theme.border_soft)
                                    .bg(theme.background)
                                    .hover(move |s| s.bg(accent))
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let k = k_ic.clone();
                                this.state.update(cx, |st, cx| {
                                    st.set_collection_icon(&k, Some(ic_name), cx);
                                });
                            }))
                            .child(icon(ic_name, 17., preview_tint)),
                    );
                }
                grid.into_any_element()
            }
            "section" if !is_nested => {
                let mut list = div().flex().flex_col().gap(px(5.)).w_full();
                let none_sel = style.section.is_none();
                let k_none = key.to_owned();
                list = list.child(
                    div()
                        .id("col-sec-none")
                        .flex()
                        .items_center()
                        .justify_between()
                        .rounded(px(7.))
                        .border_1()
                        .px(px(10.))
                        .py(px(7.))
                        .cursor_pointer()
                        .when(none_sel, |d| {
                            d.bg(theme.primary_tint).border_color(theme.primary_line)
                        })
                        .when(!none_sel, |d| {
                            d.bg(theme.background)
                                .border_color(theme.border_soft)
                                .hover(move |s| s.bg(hover_bg))
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let k = k_none.clone();
                            this.state.update(cx, |st, cx| {
                                st.set_collection_section(&k, None, cx);
                            });
                        }))
                        .child(
                            div()
                                .text_size(px(12.5 * theme.scale))
                                .text_color(theme.foreground)
                                .child("None (Default Collections)"),
                        )
                        .when(none_sel, |d| d.child(icon("check", 14., theme.primary))),
                );

                for (idx, sec) in sections.iter().enumerate() {
                    let selected = style.section.as_deref() == Some(sec.as_str());
                    let k_sec = key.to_owned();
                    let s_name = sec.clone();
                    list = list.child(
                        div()
                            .id(("col-sec-opt", idx))
                            .flex()
                            .items_center()
                            .justify_between()
                            .rounded(px(7.))
                            .border_1()
                            .px(px(10.))
                            .py(px(7.))
                            .cursor_pointer()
                            .when(selected, |d| {
                                d.bg(theme.primary_tint).border_color(theme.primary_line)
                            })
                            .when(!selected, |d| {
                                d.bg(theme.background)
                                    .border_color(theme.border_soft)
                                    .hover(move |s| s.bg(hover_bg))
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let k = k_sec.clone();
                                let s = s_name.clone();
                                this.state.update(cx, |st, cx| {
                                    st.set_collection_section(&k, Some(&s), cx);
                                });
                            }))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(icon("folder-tree", 13., theme.muted_foreground))
                                    .child(
                                        div()
                                            .text_size(px(12.5 * theme.scale))
                                            .text_color(theme.foreground)
                                            .child(sec.clone()),
                                    ),
                            )
                            .when(selected, |d| d.child(icon("check", 14., theme.primary))),
                    );
                }

                let k_new_sec = key.to_owned();
                list = list.child(
                    div().mt(px(4.)).child(
                        button(
                            "col-sec-new-btn",
                            "New Section…",
                            Some("folder-plus"),
                            ButtonVariant::Outline,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let k = k_new_sec.clone();
                            this.state.update(cx, |st, cx| {
                                st.open_dialog = Some(ActiveDialog::NewCollectionSection {
                                    assign_collection_key: Some(k),
                                });
                                cx.notify();
                            });
                        })),
                    ),
                );
                list.into_any_element()
            }
            _ => {
                // Colour tab: 8 exact Quiet Paper palette colors + Default
                let mut grid = div().flex().flex_wrap().gap(px(8.)).w_full();
                for (idx, &(cid, cname, hex)) in COLLECTION_PALETTE.iter().enumerate() {
                    let selected = style.color.as_deref() == Some(cid);
                    let sw = parse_hex_color(hex).unwrap_or(theme.primary);
                    let k_col = key.to_owned();
                    grid = grid.child(
                        div()
                            .id(("col-pal-swatch", idx))
                            .flex()
                            .w(px(98.))
                            .flex_col()
                            .items_center()
                            .gap(px(4.))
                            .rounded(px(8.))
                            .border_1()
                            .py(px(8.))
                            .cursor_pointer()
                            .when(selected, |d| {
                                d.border_color(theme.primary).bg(theme.primary_soft)
                            })
                            .when(!selected, |d| {
                                d.border_color(theme.border_soft)
                                    .bg(theme.background)
                                    .hover(move |s| s.bg(accent))
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let k = k_col.clone();
                                this.state.update(cx, |st, cx| {
                                    st.set_collection_color(&k, Some(cid), cx);
                                });
                            }))
                            .child(div().size(px(22.)).rounded_full().bg(sw))
                            .child(
                                div()
                                    .text_size(px(12. * theme.scale))
                                    .text_color(theme.secondary_foreground)
                                    .child(cname),
                            ),
                    );
                }

                // Default swatch
                let def_sel = style.color.is_none();
                let k_def = key.to_owned();
                let auto_tint = collection_folder_color(key, theme.dark);
                grid = grid.child(
                    div()
                        .id("col-pal-default")
                        .flex()
                        .w(px(98.))
                        .flex_col()
                        .items_center()
                        .gap(px(4.))
                        .rounded(px(8.))
                        .border_1()
                        .py(px(8.))
                        .cursor_pointer()
                        .when(def_sel, |d| {
                            d.border_color(theme.primary).bg(theme.primary_soft)
                        })
                        .when(!def_sel, |d| {
                            d.border_color(theme.border_soft)
                                .bg(theme.background)
                                .hover(move |s| s.bg(accent))
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let k = k_def.clone();
                            this.state.update(cx, |st, cx| {
                                st.set_collection_color(&k, None, cx);
                            });
                        }))
                        .child(
                            div()
                                .flex()
                                .size(px(22.))
                                .items_center()
                                .justify_center()
                                .rounded_full()
                                .border_1()
                                .border_color(theme.border)
                                .child(icon("folder-filled", 13., auto_tint)),
                        )
                        .child(
                            div()
                                .text_size(px(12. * theme.scale))
                                .text_color(theme.secondary_foreground)
                                .child("Default"),
                        ),
                );
                grid.into_any_element()
            }
        };

        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title("Collection Appearance", theme))
            // Live preview chip
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(theme.border_soft)
                    .bg(theme.canvas)
                    .px(px(12.))
                    .py(px(8.))
                    .child(icon(preview_icon, 16., preview_tint))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(13. * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .child(col_name),
                    ),
            )
            .child(tab_bar)
            .child(body)
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .justify_end()
                    .child(
                        button(
                            "dialog-col-style-done",
                            "Done",
                            None,
                            ButtonVariant::Primary,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                    ),
            )
    }

    fn render_merge_tag_dialog(
        &self,
        tag: &str,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let candidates: Vec<String> = {
            let st = self.state.read(cx);
            let q = self.dialog_input.read(cx).text().trim().to_ascii_lowercase();
            st.tags
                .iter()
                .map(|t| t.tag.clone())
                .filter(|t| t != tag && (q.is_empty() || t.to_ascii_lowercase().contains(&q)))
                .take(16)
                .collect()
        };

        let hover_border = with_alpha(theme.primary, 0.5);
        let mut chips = div().flex().flex_wrap().gap(px(5.)).w_full();
        for (idx, cand) in candidates.iter().enumerate() {
            let target_val = cand.clone();
            chips = chips.child(
                div()
                    .id(("merge-tag-cand", idx))
                    .flex()
                    .h(px(24.))
                    .items_center()
                    .rounded_full()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.background)
                    .px(px(9.))
                    .cursor_pointer()
                    .hover(move |s| s.border_color(hover_border))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let v = target_val.clone();
                        this.dialog_input.update(cx, |inp, cx| inp.set_text(v, cx));
                        cx.notify();
                    }))
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.secondary_foreground)
                            .child(cand.clone()),
                    ),
            );
        }

        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title(&format!("Merge tag \"{tag}\""), theme))
            .child(dialog_description(
                "All items with this tag will receive the target tag, and the original tag will be removed.",
                theme,
            ))
            .child(dialog_field_label("Target tag", theme, self.dialog_input.clone()))
            .when(!candidates.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(5.))
                        .child(
                            div()
                                .text_size(px(11. * theme.scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.muted_foreground)
                                .child("Existing tags"),
                        )
                        .child(chips),
                )
            })
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        button(
                            "dialog-merge-tag-cancel",
                            "Cancel",
                            None,
                            ButtonVariant::Outline,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                    )
                    .child(
                        button(
                            "dialog-merge-tag-confirm",
                            "Merge Tags",
                            Some("git-merge"),
                            ButtonVariant::Primary,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.submit_active_dialog(cx))),
                    ),
            )
    }

    fn render_shortcut_help_dialog(
        &self,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        const GROUPS: &[(&str, &[(&str, &str)])] = &[
            (
                "Library & Search",
                &[
                    ("Ctrl+F", "Focus quick search"),
                    ("Ctrl+Shift+F", "Advanced / Saved search"),
                    ("Ctrl+N", "New item"),
                    ("Ctrl+Shift+N", "Add by identifier (DOI/ISBN)"),
                    ("1 – 9", "Toggle coloured tag slots 1–9"),
                    ("Delete", "Move selected items to Trash"),
                ],
            ),
            (
                "Citations & View",
                &[
                    ("Ctrl+Shift+C", "Copy citation"),
                    ("Ctrl+Shift+B", "Copy bibliography"),
                    ("Ctrl+,", "Open Settings"),
                    ("Ctrl+B", "Toggle left sidebar"),
                    ("Ctrl+I", "Toggle item pane"),
                    ("F6 / Shift+F6", "Cycle focus across panes"),
                    ("Esc", "Close menus & dialogs"),
                ],
            ),
        ];

        let mut cols = div().flex().gap(px(16.)).w_full();
        for &(group_title, rows) in GROUPS {
            let mut col = div().flex().flex_col().flex_1().min_w_0().gap(px(6.)).child(
                div()
                    .text_size(px(11. * theme.scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.muted_foreground)
                    .child(group_title.to_uppercase()),
            );
            for &(keys, desc) in rows {
                col = col.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .rounded(px(6.))
                        .bg(theme.muted)
                        .px(px(8.))
                        .py(px(5.))
                        .child(
                            div()
                                .text_size(px(12. * theme.scale))
                                .text_color(theme.foreground)
                                .child(desc),
                        )
                        .child(
                            div()
                                .flex_none()
                                .rounded(px(4.))
                                .border_1()
                                .border_color(theme.border)
                                .bg(theme.background)
                                .px(px(6.))
                                .py(px(1.))
                                .text_size(px(10.5 * theme.scale))
                                .font_family(theme.font_mono.clone())
                                .text_color(theme.secondary_foreground)
                                .child(keys),
                        ),
                );
            }
            cols = cols.child(col);
        }

        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title("Keyboard Shortcuts", theme))
            .child(cols)
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .justify_end()
                    .child(
                        button(
                            "dialog-shortcuts-done",
                            "Close",
                            None,
                            ButtonVariant::Primary,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                    ),
            )
    }

    fn render_diagnostic_report_dialog(
        &self,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let rows: Vec<(&'static str, String)> = {
            let st = self.state.read(cx);
            let sync_summary = match &st.sync_status {
                SyncState::Idle => "Ready".into(),
                SyncState::Syncing => "Syncing…".into(),
                SyncState::Synced(msg) if !msg.trim().is_empty() => msg.clone(),
                SyncState::Synced(_) => "Up to date".into(),
                SyncState::Error(_) => "Sync error".into(),
            };
            vec![
                (
                    "Library file",
                    if st.is_demo {
                        "Sample library".into()
                    } else {
                        st.db_path.clone()
                    },
                ),
                (
                    "Library mode",
                    if st.is_demo {
                        "Demo library".into()
                    } else {
                        "Local library".into()
                    },
                ),
                ("Items", st.total_items.to_string()),
                ("Collections", st.collections.len().to_string()),
                ("Saved searches", st.saved_searches.len().to_string()),
                (
                    "Tags",
                    if st.tags_loaded {
                        st.tags.len().to_string()
                    } else {
                        "Loaded on demand".into()
                    },
                ),
                ("Sync", sync_summary),
                (
                    "Integrations",
                    if st.service_status.connector_running || st.service_status.mcp_enabled {
                        "Connected".into()
                    } else {
                        "Offline".into()
                    },
                ),
                ("Citation formatting", st.cite_engine.label().to_owned()),
                ("Plugins", format!("{} installed", st.plugins.plugins.len())),
            ]
        };

        let log_path = zn_ui_theme::telemetry::log_file_path();
        let log_dir_path = zn_ui_theme::telemetry::log_dir();
        let recent_logs = zn_ui_theme::telemetry::read_recent_logs(25);
        let last_crash = zn_ui_theme::telemetry::read_last_crash();

        let mut rows = rows;
        rows.push(("Log file", log_path.to_string_lossy().into_owned()));
        if last_crash.is_some() {
            rows.push(("Previous crash log", "Saved (included in copied report)".into()));
        }

        let mut plain_report = rows
            .iter()
            .map(|(k, v)| format!("{k}: {v}"))
            .collect::<Vec<_>>()
            .join("\n");
        if let Some(ref crash) = last_crash {
            plain_report.push_str("\n\n--- Last Crash Log ---\n");
            plain_report.push_str(crash);
        }
        if !recent_logs.is_empty() {
            plain_report.push_str("\n\n--- Recent Activity Log ---\n");
            plain_report.push_str(&recent_logs);
        }

        let mut table = div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .rounded(px(8.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.muted)
            .p(px(10.));

        for (k, v) in &rows {
            table = table.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(12. * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground)
                            .child(*k),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(12. * theme.scale))
                            .font_family(theme.font_mono.clone())
                            .text_color(theme.foreground)
                            .child(v.clone()),
                    ),
            );
        }

        let log_preview_text = if recent_logs.is_empty() {
            "No recent log entries recorded yet.".to_owned()
        } else {
            recent_logs
        };

        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title("Diagnostic Report", theme))
            .child(dialog_description(
                "Summary of your library, connection status, and recent local activity log.",
                theme,
            ))
            .child(table)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.muted_foreground)
                            .child("Recent log entries (saved locally only)"),
                    )
                    .child(
                        div()
                            .max_h(px(130.))
                            .overflow_hidden()
                            .rounded(px(8.))
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.canvas)
                            .p(px(8.))
                            .text_size(px(10.5 * theme.scale))
                            .font_family(theme.font_mono.clone())
                            .text_color(theme.muted_foreground)
                            .child(log_preview_text),
                    ),
            )
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        button(
                            "dialog-diag-open-logs",
                            "Open Logs Folder",
                            Some("folder-open"),
                            ButtonVariant::Ghost,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let target = if log_path.is_file() {
                                log_path.clone()
                            } else {
                                let _ = std::fs::create_dir_all(&log_dir_path);
                                log_dir_path.clone()
                            };
                            if let Err(err) = zn_ui_theme::platform::reveal_in_file_manager(&target) {
                                this.state.update(cx, |st, cx| {
                                    st.toast(
                                        "Could not open logs folder",
                                        Some(err),
                                        ToastKind::Error,
                                        cx,
                                    );
                                });
                            }
                        })),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                button(
                                    "dialog-diag-copy",
                                    "Copy Report",
                                    Some("copy"),
                                    ButtonVariant::Outline,
                                    30.,
                                    theme,
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        plain_report.clone(),
                                    ));
                                    this.state.update(cx, |st, cx| {
                                        st.toast(
                                            "Copied diagnostic report",
                                            None,
                                            ToastKind::Success,
                                            cx,
                                        );
                                    });
                                })),
                            )
                            .child(
                                button(
                                    "dialog-diag-close",
                                    "Close",
                                    None,
                                    ButtonVariant::Primary,
                                    30.,
                                    theme,
                                )
                                .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                            ),
                    ),
            )
    }

    fn render_first_run_dialog(
        &self,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let hover_bg = with_alpha(theme.foreground, 0.035);
        let hover_border = theme.primary_line;
        let is_demo = self.state.read(cx).is_demo;

        let card_base = |id: &'static str,
                         ic: &'static str,
                         title: &'static str,
                         desc: &'static str,
                         badge: &'static str| {
            div()
                .id(id)
                .flex()
                .items_center()
                .gap(px(12.))
                .rounded(px(10.))
                .border_1()
                .border_color(theme.border)
                .bg(theme.background)
                .p(px(13.))
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg).border_color(hover_border))
                .child(
                    div()
                        .flex()
                        .size(px(36.))
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .rounded(px(8.))
                        .bg(theme.primary_soft)
                        .border_1()
                        .border_color(theme.primary_line)
                        .child(icon(ic, 17., theme.primary_deep)),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .gap(px(3.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .text_size(px(13. * theme.scale))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.foreground)
                                        .child(title),
                                )
                                .child(
                                    div()
                                        .rounded_full()
                                        .bg(theme.muted)
                                        .px(px(6.))
                                        .py(px(1.))
                                        .text_size(px(10. * theme.scale))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.muted_foreground)
                                        .child(badge),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(12. * theme.scale))
                                .line_height(px(16. * theme.scale))
                                .text_color(theme.muted_foreground)
                                .child(desc),
                        ),
                )
                .child(icon("chevron-right", 15., theme.muted_foreground))
        };

        let open_existing_card = card_base(
            "first-run-open-existing",
            "folder-open",
            "Open Existing Library…",
            "Choose an existing Zinc or Zotero library file.",
            "Existing Library",
        )
        .on_click(cx.listener(|this, _, _, cx| {
            this.browse_first_run_library(cx);
        }));

        let import_card = card_base(
            "first-run-import",
            "upload",
            "Import from Zotero / Mendeley",
            "Import papers from BibTeX, RIS, CSL-JSON, Zotero, or Mendeley Desktop.",
            "Migration",
        )
        .on_click(cx.listener(|this, _, _, cx| {
            this.pending_import_format = Some("mendeley".into());
            this.state.update(cx, |st, cx| {
                st.open_dialog = Some(ActiveDialog::ImportFile);
                cx.notify();
            });
        }));

        let explore_demo_card = card_base(
            "first-run-demo",
            "sparkles",
            "Explore Demo Library",
            "Try the Quiet Paper reading room with sample papers, rich notes, PDF annotations, and citations.",
            if is_demo { "Active" } else { "Quick Start" },
        )
        .on_click(cx.listener(|this, _, _, cx| {
            this.state.update(cx, |st, cx| {
                st.open_dialog = None;
                st.active_tab = ActiveTab::Library;
                st.toast(
                    "Ready to explore",
                    Some("Browse sample papers, rich notes, and PDF annotations.".into()),
                    ToastKind::Info,
                    cx,
                );
            });
        }));

        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .w_full()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(5.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .rounded_full()
                                    .bg(theme.primary_soft)
                                    .border_1()
                                    .border_color(theme.primary_line)
                                    .px(px(8.))
                                    .py(px(2.))
                                    .text_size(px(10. * theme.scale))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.primary_deep)
                                    .child("QUIET PAPER · FIRST-RUN SETUP"),
                            ),
                    )
                    .child(dialog_title("Welcome to Zinc", theme))
                    .child(dialog_description(
                        "A fast, native Zotero-compatible reference manager. Choose how you would like to begin:",
                        theme,
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .w_full()
                    .child(open_existing_card)
                    .child(import_card)
                    .child(explore_demo_card),
            )
            .child(
                div()
                    .mt(px(2.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        button(
                            "dialog-first-run-oauth",
                            "Sign in to Zotero…",
                            Some("cloud"),
                            ButtonVariant::Ghost,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.state.update(cx, |st, cx| {
                                st.open_dialog = Some(ActiveDialog::ZoteroSignIn);
                                cx.notify();
                            });
                        })),
                    )
                    .child(
                        button(
                            "dialog-first-run-continue",
                            "Continue to Library",
                            None,
                            ButtonVariant::Primary,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                    ),
            )
    }

    fn render_sync_status_dialog(
        &self,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (sync_state, username, webdav, sync_conflicts) = {
            let st = self.state.read(cx);
            (
                st.sync_status.clone(),
                st.service_status.zotero_username.clone(),
                st.service_status.webdav_url.clone(),
                st.sync_conflicts.clone(),
            )
        };

        let (state_icon, state_color, badge_bg, badge_label, state_text, error_conflict) =
            match &sync_state {
                SyncState::Idle => (
                    "cloud",
                    theme.muted_foreground,
                    theme.muted,
                    "Idle",
                    "Ready to sync with Zotero cloud".to_owned(),
                    false,
                ),
                SyncState::Syncing => (
                    "refresh-cw",
                    theme.primary_deep,
                    theme.primary_soft,
                    "Syncing",
                    "Synchronizing library changes…".to_owned(),
                    false,
                ),
                SyncState::Synced(msg) => (
                    "circle-check",
                    theme.success_foreground,
                    theme.success,
                    "Synced",
                    if msg.is_empty() {
                        "Library is up to date".to_owned()
                    } else {
                        msg.clone()
                    },
                    false,
                ),
                SyncState::Error(err) => (
                    "circle-alert",
                    theme.destructive,
                    theme.error,
                    "Error",
                    format!("Sync error: {err}"),
                    err.to_ascii_lowercase().contains("conflict"),
                ),
            };
        let conflict_count = if !sync_conflicts.is_empty() {
            sync_conflicts.len()
        } else if error_conflict {
            1
        } else {
            0
        };
        let has_conflict = conflict_count > 0;

        let last_sync_display = self.sync_last_time.clone().unwrap_or_else(|| match &sync_state {
            SyncState::Synced(msg) if !msg.trim().is_empty() => msg.clone(),
            SyncState::Synced(_) => "Just now".into(),
            SyncState::Syncing => "In progress…".into(),
            SyncState::Error(_) => "Failed on last attempt".into(),
            SyncState::Idle => "Not yet synced this session".into(),
        });

        let active_policy = self.sync_conflict_policy.as_str();
        let active_policy_desc = SYNC_CONFLICT_POLICIES
            .iter()
            .find(|(id, _, _)| *id == active_policy)
            .map(|(_, _, d)| *d)
            .unwrap_or("Choose how Zinc resolves conflicting local and remote edits.");

        let hover_border = with_alpha(theme.primary, 0.5);
        let mut policy_pills = div().flex().flex_wrap().gap(px(6.)).w_full();
        for (idx, &(pol_id, pol_label, _)) in SYNC_CONFLICT_POLICIES.iter().enumerate() {
            let selected = active_policy == pol_id;
            let fg = if selected {
                theme.primary_deep
            } else {
                theme.secondary_foreground
            };
            policy_pills = policy_pills.child(
                div()
                    .id(("sync-conflict-policy", idx))
                    .flex()
                    .h(px(27.))
                    .flex_none()
                    .items_center()
                    .rounded(px(7.))
                    .border_1()
                    .px(px(10.))
                    .cursor_pointer()
                    .when(selected, |d| {
                        d.bg(theme.primary_tint).border_color(theme.primary_line)
                    })
                    .when(!selected, |d| {
                        d.bg(theme.background)
                            .border_color(theme.border)
                            .hover(move |s| s.border_color(hover_border))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.sync_conflict_policy = pol_id.to_owned();
                        this.state.update(cx, |st, cx| {
                            st.toast(
                                format!("Conflict policy: {pol_label}"),
                                None,
                                ToastKind::Info,
                                cx,
                            );
                        });
                        cx.notify();
                    }))
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .font_weight(if selected {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(fg)
                            .whitespace_nowrap()
                            .child(pol_label),
                    ),
            );
        }

        let conflict_body = if !sync_conflicts.is_empty() {
            let mut list = div()
                .id("sync-conflicts-scroll")
                .flex()
                .flex_col()
                .gap(px(8.))
                .max_h(px(210.))
                .overflow_y_scroll();

            for (idx, conflict) in sync_conflicts.iter().enumerate() {
                let cid_local = conflict.id.clone();
                let cid_remote = conflict.id.clone();
                let cid_both = conflict.id.clone();
                let meta_line = if !conflict.local_modified.is_empty()
                    || !conflict.remote_modified.is_empty()
                {
                    format!(
                        "Key {} · local {} vs remote {}",
                        conflict.item_key,
                        if conflict.local_modified.is_empty() {
                            "—"
                        } else {
                            &conflict.local_modified
                        },
                        if conflict.remote_modified.is_empty() {
                            "—"
                        } else {
                            &conflict.remote_modified
                        }
                    )
                } else {
                    format!("Item key {}", conflict.item_key)
                };

                list = list.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .rounded(px(7.))
                        .border_1()
                        .border_color(with_alpha(theme.destructive, 0.4))
                        .bg(theme.error)
                        .p(px(10.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(icon("circle-alert", 14., theme.destructive))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_size(px(12. * theme.scale))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.destructive)
                                        .child(conflict.title.clone()),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(11. * theme.scale))
                                .font_family(theme.font_mono.clone())
                                .text_color(theme.secondary_foreground)
                                .child(meta_line),
                        )
                        .when(!conflict.diff_summary.is_empty(), |card| {
                            card.child(
                                div()
                                    .text_size(px(11.5 * theme.scale))
                                    .text_color(theme.foreground)
                                    .child(conflict.diff_summary.clone()),
                            )
                        })
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap(px(6.))
                                .child(
                                    button(
                                        ("dialog-sync-resolve-local", idx),
                                        "Keep Local",
                                        None,
                                        ButtonVariant::Outline,
                                        26.,
                                        theme,
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let id = cid_local.clone();
                                        this.sync_last_time = Some("Just now".into());
                                        this.state.update(cx, |st, cx| {
                                            st.resolve_sync_conflict(
                                                &id,
                                                ConflictResolution::KeepLocal,
                                                cx,
                                            );
                                        });
                                    })),
                                )
                                .child(
                                    button(
                                        ("dialog-sync-resolve-remote", idx),
                                        "Keep Remote",
                                        None,
                                        ButtonVariant::Outline,
                                        26.,
                                        theme,
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let id = cid_remote.clone();
                                        this.sync_last_time = Some("Just now".into());
                                        this.state.update(cx, |st, cx| {
                                            st.resolve_sync_conflict(
                                                &id,
                                                ConflictResolution::KeepRemote,
                                                cx,
                                            );
                                        });
                                    })),
                                )
                                .child(
                                    button(
                                        ("dialog-sync-resolve-both", idx),
                                        "Keep Both",
                                        None,
                                        ButtonVariant::Outline,
                                        26.,
                                        theme,
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let id = cid_both.clone();
                                        this.sync_last_time = Some("Just now".into());
                                        this.state.update(cx, |st, cx| {
                                            st.resolve_sync_conflict(
                                                &id,
                                                ConflictResolution::KeepBoth,
                                                cx,
                                            );
                                        });
                                    })),
                                ),
                        ),
                );
            }
            list.into_any_element()
        } else if has_conflict {
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .rounded(px(7.))
                .border_1()
                .border_color(with_alpha(theme.destructive, 0.4))
                .bg(theme.error)
                .p(px(10.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(icon("circle-alert", 14., theme.destructive))
                        .child(
                            div()
                                .text_size(px(12. * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.destructive)
                                .child("Unresolved sync conflict detected"),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(6.))
                        .child(
                            button(
                                "dialog-sync-resolve-local-fallback",
                                "Keep Local",
                                None,
                                ButtonVariant::Outline,
                                26.,
                                theme,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.sync_conflict_policy = "local".into();
                                this.sync_last_time = Some("Just now".into());
                                this.state.update(cx, |st, cx| {
                                    st.sync_status = SyncState::Synced("Resolved (Keep Local)".into());
                                    st.toast(
                                        "Conflict resolved",
                                        Some("Kept local version and queued sync.".into()),
                                        ToastKind::Success,
                                        cx,
                                    );
                                });
                            })),
                        )
                        .child(
                            button(
                                "dialog-sync-resolve-remote-fallback",
                                "Keep Remote",
                                None,
                                ButtonVariant::Outline,
                                26.,
                                theme,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.sync_conflict_policy = "remote".into();
                                this.sync_last_time = Some("Just now".into());
                                this.state.update(cx, |st, cx| {
                                    st.sync_status = SyncState::Synced("Resolved (Keep Remote)".into());
                                    st.toast(
                                        "Conflict resolved",
                                        Some("Applied remote cloud version.".into()),
                                        ToastKind::Success,
                                        cx,
                                    );
                                });
                            })),
                        )
                        .child(
                            button(
                                "dialog-sync-resolve-both-fallback",
                                "Keep Both",
                                None,
                                ButtonVariant::Outline,
                                26.,
                                theme,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.sync_conflict_policy = "both".into();
                                this.sync_last_time = Some("Just now".into());
                                this.state.update(cx, |st, cx| {
                                    st.sync_status = SyncState::Synced("Resolved (Keep Both)".into());
                                    st.toast(
                                        "Conflict resolved",
                                        Some("Preserved both local and remote revisions.".into()),
                                        ToastKind::Success,
                                        cx,
                                    );
                                });
                            })),
                        ),
                )
                .into_any_element()
        } else {
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .rounded(px(7.))
                .border_1()
                .border_color(theme.border_soft)
                .bg(theme.background)
                .px(px(10.))
                .py(px(8.))
                .child(icon("circle-check", 14., theme.success_foreground))
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child("No active conflicts. Selected policy applies automatically on next sync."),
                )
                .into_any_element()
        };

        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(dialog_title("Sync Status & Conflicts", theme))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(5.))
                            .rounded_full()
                            .bg(badge_bg)
                            .px(px(9.))
                            .py(px(2.))
                            .child(icon(state_icon, 12., state_color))
                            .child(
                                div()
                                    .text_size(px(11. * theme.scale))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(state_color)
                                    .child(badge_label),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(7.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.muted)
                    .p(px(12.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(icon(state_icon, 15., state_color))
                            .child(
                                div()
                                    .text_size(px(12.5 * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.foreground)
                                    .child(state_text),
                            ),
                    )
                    .child(divider(theme))
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(12. * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child("Last synced"),
                            )
                            .child(
                                div()
                                    .text_size(px(12. * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.foreground)
                                    .child(last_sync_display),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(12. * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child("Zotero account"),
                            )
                            .child(
                                div()
                                    .text_size(px(12. * theme.scale))
                                    .text_color(theme.foreground)
                                    .child(username.unwrap_or_else(|| "Not connected".into())),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(12. * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child("WebDAV storage"),
                            )
                            .child(
                                div()
                                    .text_size(px(12. * theme.scale))
                                    .text_color(theme.foreground)
                                    .child(webdav.unwrap_or_else(|| "Not configured".into())),
                            ),
                    ),
            )
            // Conflict Resolution policy & status
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(theme.border_soft)
                    .bg(theme.card)
                    .p(px(12.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(11. * theme.scale))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.muted_foreground)
                                    .child("CONFLICT RESOLUTION"),
                            )
                            .child(
                                div()
                                    .rounded_full()
                                    .bg(if has_conflict {
                                        theme.error
                                    } else {
                                        theme.muted
                                    })
                                    .px(px(7.))
                                    .py(px(1.))
                                    .text_size(px(10.5 * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if has_conflict {
                                        theme.destructive
                                    } else {
                                        theme.muted_foreground
                                    })
                                    .child(if conflict_count == 1 {
                                        "1 conflict".to_owned()
                                    } else {
                                        format!("{conflict_count} conflicts")
                                    }),
                            ),
                    )
                    .child(policy_pills)
                    .child(
                        div()
                            .text_size(px(11.5 * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(active_policy_desc),
                    )
                    .child(conflict_body),
            )
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        button(
                            "dialog-sync-account",
                            "Account Settings…",
                            Some("key-round"),
                            ButtonVariant::Outline,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.state.update(cx, |st, cx| {
                                st.open_dialog = Some(ActiveDialog::ZoteroSignIn);
                                cx.notify();
                            });
                        })),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                button(
                                    "dialog-sync-close",
                                    "Close",
                                    None,
                                    ButtonVariant::Ghost,
                                    30.,
                                    theme,
                                )
                                .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                            )
                            .child(
                                button(
                                    "dialog-sync-now",
                                    "Sync Now",
                                    Some("refresh-cw"),
                                    ButtonVariant::Primary,
                                    30.,
                                    theme,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.sync_last_time = Some("Just now".into());
                                    this.state.update(cx, |st, cx| {
                                        st.run_menu_action(MenuAction::SyncNow, cx);
                                    });
                                    cx.notify();
                                })),
                            ),
                    ),
            )
    }

    fn render_duplicate_merge_dialog(
        &self,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (groups, item_titles) = {
            let st = self.state.read(cx);
            let titles: std::collections::HashMap<String, (String, String)> = st
                .items
                .iter()
                .map(|it| {
                    let meta = format!(
                        "{}{}",
                        it.creators_summary,
                        it.year
                            .map(|y| format!(" ({y})"))
                            .unwrap_or_default()
                    );
                    (it.key.clone(), (it.title.clone(), meta))
                })
                .collect();
            (st.duplicate_groups.clone(), titles)
        };

        let mut col = div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title("Merge Duplicate Items", theme))
            .child(dialog_description(
                "Choose a duplicate set and pick the master item to keep. Other items in the set are moved to Trash.",
                theme,
            ));

        if groups.is_empty() {
            col = col.child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(6.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(theme.border_soft)
                    .bg(theme.muted)
                    .py(px(24.))
                    .px(px(16.))
                    .child(icon("circle-check", 22., theme.success_foreground))
                    .child(
                        div()
                            .text_size(px(13. * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .child("No duplicate sets detected"),
                    )
                    .child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child("Your library has no pending duplicate items to merge."),
                    ),
            );
            return col.child(
                div()
                    .mt(px(4.))
                    .flex()
                    .justify_end()
                    .child(
                        button(
                            "dialog-dup-close-empty",
                            "Close",
                            None,
                            ButtonVariant::Primary,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                    ),
            );
        }

        let active_idx = self.selected_dup_group.min(groups.len() - 1);
        let active_group = &groups[active_idx];
        let active_master = self
            .selected_dup_master
            .clone()
            .filter(|m| active_group.keys.iter().any(|k| k == m))
            .or_else(|| active_group.keys.first().cloned())
            .unwrap_or_default();

        let hover_bg = with_alpha(theme.foreground, 0.04);
        let mut group_list = div()
            .id("dup-groups-scroll")
            .flex()
            .flex_col()
            .gap(px(4.))
            .max_h(px(148.))
            .overflow_y_scroll();

        for (idx, grp) in groups.iter().enumerate() {
            let selected = idx == active_idx;
            let first_key = grp.keys.first().cloned();
            group_list = group_list.child(
                div()
                    .id(("dup-group-row", idx))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .rounded(px(7.))
                    .border_1()
                    .px(px(10.))
                    .py(px(7.))
                    .cursor_pointer()
                    .when(selected, |d| {
                        d.bg(theme.primary_tint).border_color(theme.primary_line)
                    })
                    .when(!selected, |d| {
                        d.bg(theme.background)
                            .border_color(theme.border_soft)
                            .hover(move |s| s.bg(hover_bg))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected_dup_group = idx;
                        this.selected_dup_master = first_key.clone();
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(12.5 * theme.scale))
                            .font_weight(if selected {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(theme.foreground)
                            .child(grp.title.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .rounded_full()
                                    .bg(theme.muted)
                                    .px(px(7.))
                                    .py(px(2.))
                                    .text_size(px(10.5 * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child(grp.reason.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(11. * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.muted_foreground)
                                    .child(format!("{} items", grp.keys.len())),
                            ),
                    ),
            );
        }

        let mut master_list = div().flex().flex_col().gap(px(6.)).w_full();
        for (kidx, key) in active_group.keys.iter().enumerate() {
            let is_master = *key == active_master;
            let key_click = key.clone();
            let (title, meta) = item_titles
                .get(key)
                .cloned()
                .unwrap_or_else(|| (active_group.title.clone(), format!("Item key {key}")));

            master_list = master_list.child(
                div()
                    .id(("dup-master-opt", kidx))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .rounded(px(7.))
                    .border_1()
                    .px(px(10.))
                    .py(px(8.))
                    .cursor_pointer()
                    .when(is_master, |d| {
                        d.bg(theme.primary_tint).border_color(theme.primary_line)
                    })
                    .when(!is_master, |d| {
                        d.bg(theme.background)
                            .border_color(theme.border)
                            .hover(move |s| s.bg(hover_bg))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected_dup_master = Some(key_click.clone());
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                div()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_size(px(12.5 * theme.scale))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.foreground)
                                    .child(title),
                            )
                            .child(
                                div()
                                    .text_size(px(11. * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child(if meta.trim().is_empty() {
                                        format!("Key: {key}")
                                    } else {
                                        format!("{meta} · {key}")
                                    }),
                            ),
                    )
                    .child(if is_master {
                        div()
                            .flex_none()
                            .rounded_full()
                            .bg(theme.primary)
                            .px(px(8.))
                            .py(px(2.))
                            .text_size(px(10.5 * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.primary_foreground)
                            .child("Master")
                            .into_any_element()
                    } else {
                        div()
                            .flex_none()
                            .text_size(px(11. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child("Merge")
                            .into_any_element()
                    }),
            );
        }

        let merge_master = active_master.clone();
        let merge_keys = active_group.keys.clone();
        let merge_group_id = active_group.id.clone();

        col.child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.muted_foreground)
                        .child(format!("DETECTED SETS ({})", groups.len())),
                )
                .child(group_list),
        )
        .child(divider(theme))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    div()
                        .text_size(px(11.5 * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.muted_foreground)
                        .child("CHOOSE MASTER ITEM"),
                )
                .child(master_list),
        )
        .child(
            div()
                .mt(px(4.))
                .flex()
                .items_center()
                .justify_end()
                .gap(px(8.))
                .child(
                    button(
                        "dialog-dup-cancel",
                        "Close",
                        None,
                        ButtonVariant::Outline,
                        30.,
                        theme,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                )
                .child(
                    button(
                        "dialog-dup-merge",
                        "Merge selected set",
                        Some("copy"),
                        ButtonVariant::Primary,
                        30.,
                        theme,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let master = merge_master.clone();
                        let keys = merge_keys.clone();
                        let gid = merge_group_id.clone();
                        this.state.update(cx, |st, cx| {
                            st.merge_duplicates_keep(&master, &keys, cx);
                            st.duplicate_groups.retain(|g| g.id != gid);
                            cx.notify();
                        });
                        this.selected_dup_group = 0;
                        this.selected_dup_master = None;
                        cx.notify();
                    })),
                ),
        )
    }

    fn render_plugin_manager_dialog(
        &self,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let plugins = self.state.read(cx).plugins.plugins.clone();

        let mut list = div()
            .id("plugin-manager-scroll")
            .flex()
            .flex_col()
            .gap(px(8.))
            .max_h(px(340.))
            .overflow_y_scroll();

        if plugins.is_empty() {
            list = list.child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(6.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(theme.border_soft)
                    .bg(theme.muted)
                    .py(px(24.))
                    .px(px(16.))
                    .child(icon("puzzle", 22., theme.muted_foreground))
                    .child(
                        div()
                            .text_size(px(13. * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .child("No plugins installed"),
                    )
                    .child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child("Add plugin files to your plugins folder to extend Zinc."),
                    ),
            );
        } else {
            for (idx, plugin) in plugins.iter().enumerate() {
                let plugin_id = plugin.id.clone();
                let header_left = div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .min_w_0()
                    .flex_1()
                    .child(
                        div()
                            .text_size(px(13. * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(plugin.name.clone()),
                    )
                    .child(
                        div()
                            .rounded_full()
                            .bg(theme.muted)
                            .px(px(6.))
                            .py(px(1.))
                            .text_size(px(10.5 * theme.scale))
                            .font_family(theme.font_mono.clone())
                            .text_color(theme.muted_foreground)
                            .child(format!("v{}", plugin.version)),
                    )
                    .child(
                        div()
                            .rounded_full()
                            .bg(theme.primary_tint)
                            .border_1()
                            .border_color(theme.primary_line)
                            .px(px(6.))
                            .py(px(1.))
                            .text_size(px(10. * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.primary_deep)
                            .whitespace_nowrap()
                            .child("Installed"),
                    );

                let mut perms = div().flex().flex_wrap().gap(px(4.)).w_full();
                for perm in &plugin.permissions {
                    perms = perms.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(3.))
                            .rounded_full()
                            .border_1()
                            .border_color(theme.border_soft)
                            .bg(theme.muted)
                            .px(px(7.))
                            .py(px(1.))
                            .child(icon("shield", 10., theme.muted_foreground))
                            .child(
                                div()
                                    .text_size(px(10.5 * theme.scale))
                                    .text_color(theme.secondary_foreground)
                                    .child(perm.clone()),
                            ),
                    );
                }

                let mut card = div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.background)
                    .p(px(12.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(10.))
                            .child(header_left)
                            .child(
                                toggle_switch(("dialog-plugin-toggle", idx), plugin.enabled, theme)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let pid = plugin_id.clone();
                                        this.state.update(cx, |st, cx| {
                                            st.toggle_plugin_enabled(&pid, cx);
                                        });
                                    })),
                            ),
                    );

                if !plugin.description.is_empty() {
                    card = card.child(
                        div()
                            .text_size(px(12. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(plugin.description.clone()),
                    );
                }
                if !plugin.permissions.is_empty() {
                    card = card.child(perms);
                }

                list = list.child(card);
            }
        }

        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(dialog_title("Plugins", theme))
                    .child(
                        div()
                            .rounded_full()
                            .bg(theme.success)
                            .px(px(8.))
                            .py(px(2.))
                            .text_size(px(11. * theme.scale))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.success_foreground)
                            .child("Sandboxed"),
                    ),
            )
            .child(dialog_description(
                "Plugins run in an isolated sandbox and only access the permissions listed below.",
                theme,
            ))
            .child(list)
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .items_center()
                    .justify_end()
                    .child(
                        button(
                            "dialog-plugins-done",
                            "Done",
                            None,
                            ButtonVariant::Primary,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                    ),
            )
    }

    fn render_zotero_sign_in_dialog(
        &self,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (oauth_listening, oauth_received) = {
            let st = self.state.read(cx);
            (
                st.oauth_callback_url.is_some(),
                st.oauth_last_payload.is_some(),
            )
        };
        let oauth_started = self.zotero_oauth_started || oauth_listening || oauth_received;

        let oauth_step = |num: &'static str, text: &'static str| {
            div()
                .flex()
                .items_start()
                .gap(px(7.))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .size(px(16.))
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .bg(theme.primary_tint)
                        .text_size(px(10. * theme.scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.primary_deep)
                        .child(num),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(11.5 * theme.scale))
                        .line_height(px(16. * theme.scale))
                        .text_color(theme.secondary_foreground)
                        .child(text),
                )
        };

        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(dialog_title("Sign in to Zotero", theme))
            .child(dialog_description(
                "Authorize Zinc in your browser to create a scoped Zotero sync key, or enter credentials manually.",
                theme,
            ))
            // Primary Browser OAuth Helper Card
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(9.))
                    .rounded(px(9.))
                    .border_1()
                    .border_color(theme.primary_line)
                    .bg(theme.primary_soft)
                    .p(px(12.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(
                                button(
                                    "dialog-zotero-oauth-btn",
                                    "Sign in via Browser (OAuth)",
                                    Some("external-link"),
                                    ButtonVariant::Primary,
                                    32.,
                                    theme,
                                )
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.zotero_oauth_started = true;
                                    let fh = this.dialog_input.read(cx).focus_handle(cx);
                                    window.focus(&fh);
                                    this.state.update(cx, |st, cx| {
                                        st.start_zotero_oauth(cx);
                                    });
                                    cx.notify();
                                })),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(
                                        button(
                                            "dialog-zotero-key-page-btn",
                                            "API Keys Page",
                                            Some("key-round"),
                                            ButtonVariant::Ghost,
                                            26.,
                                            theme,
                                        )
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            match open_browser_url(ZOTERO_OAUTH_KEY_URL) {
                                                Ok(()) => {
                                                    let fh = this.dialog_input.read(cx).focus_handle(cx);
                                                    window.focus(&fh);
                                                    this.state.update(cx, |st, cx| {
                                                        st.toast(
                                                            "Opened Zotero API key page",
                                                            Some("Generate a key and paste it below.".into()),
                                                            ToastKind::Info,
                                                            cx,
                                                        );
                                                    });
                                                }
                                                Err(e) => {
                                                    this.state.update(cx, |st, cx| {
                                                        st.toast(
                                                            "Could not open system browser",
                                                            Some(e),
                                                            ToastKind::Error,
                                                            cx,
                                                        );
                                                    });
                                                }
                                            }
                                        })),
                                    )
                                    .when(oauth_started, |row| {
                                        row.child(
                                            div()
                                                .flex()
                                                .flex_none()
                                                .items_center()
                                                .gap(px(4.))
                                                .rounded_full()
                                                .bg(theme.background)
                                                .border_1()
                                                .border_color(theme.primary_line)
                                                .px(px(8.))
                                                .py(px(2.))
                                                .child(icon("circle-check", 11., theme.primary_deep))
                                                .child(
                                                    div()
                                                        .text_size(px(10.5 * theme.scale))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(theme.primary_deep)
                                                        .child(if oauth_received {
                                                            "Authorized"
                                                        } else if oauth_listening {
                                                            "Listening…"
                                                        } else {
                                                            "Browser opened"
                                                        }),
                                                ),
                                        )
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(oauth_step(
                                "1",
                                "Sign in on zotero.org and review the pre-filled Zinc library & notes permissions.",
                            ))
                            .child(oauth_step(
                                "2",
                                "Click Save Key on Zotero to generate your private API key.",
                            ))
                            .child(oauth_step(
                                "3",
                                "Paste the key and your User ID below, then click Connect & Sync.",
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_1().h(px(1.)).bg(theme.border_soft))
                    .child(
                        div()
                            .text_size(px(10. * theme.scale))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.muted_foreground)
                            .child("API KEY & WEBDAV CREDENTIALS"),
                    )
                    .child(div().flex_1().h(px(1.)).bg(theme.border_soft)),
            )
            .child(dialog_field_label(
                "Zotero API Key",
                theme,
                self.dialog_input.clone(),
            ))
            .child(dialog_field_label(
                "Zotero Username / User ID",
                theme,
                self.secondary_input.clone(),
            ))
            .child(dialog_field_label(
                "WebDAV URL (optional)",
                theme,
                self.tertiary_input.clone(),
            ))
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        button(
                            "dialog-zotero-cancel",
                            "Cancel",
                            None,
                            ButtonVariant::Outline,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.close_dialog(cx))),
                    )
                    .child(
                        button(
                            "dialog-zotero-connect",
                            "Connect & Sync",
                            Some("refresh-cw"),
                            ButtonVariant::Primary,
                            30.,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.submit_active_dialog(cx))),
                    ),
            )
    }

    fn render_toasts(
        &self,
        toasts: &[ToastMessage],
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut stack = div()
            .absolute()
            .bottom(px(16.))
            .right(px(16.))
            .flex()
            .flex_col()
            .gap(px(8.))
            .max_w(px(360.));

        for toast in toasts {
            let (ic_name, ic_color, border_color): (&'static str, Hsla, Hsla) = match toast.kind {
                ToastKind::Info => ("info", theme.primary, theme.border),
                ToastKind::Success => ("circle-check", theme.success_foreground, theme.border),
                ToastKind::Error => (
                    "circle-alert",
                    theme.destructive,
                    with_alpha(theme.destructive, 0.45),
                ),
            };
            let toast_id = toast.id;

            let mut text_col = div().flex().flex_col().flex_1().min_w_0().gap(px(2.)).child(
                div()
                    .text_size(px(13. * theme.scale))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.popover_foreground)
                    .child(toast.title.clone()),
            );

            if let Some(ref desc) = toast.description {
                text_col = text_col.child(
                    div()
                        .text_size(px(12. * theme.scale))
                        .text_color(theme.muted_foreground)
                        .child(desc.clone()),
                );
            }

            stack = stack.child(
                div()
                    .id(("overlay-toast", toast_id as usize))
                    .occlude()
                    .flex()
                    .min_w(px(240.))
                    .items_start()
                    .gap(px(10.))
                    .rounded(px(10.))
                    .border_1()
                    .border_color(border_color)
                    .bg(theme.popover)
                    .px(px(14.))
                    .py(px(10.))
                    .shadow(theme.raised_shadow())
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.state.update(cx, |st, cx| {
                            st.dismiss_toast(toast_id, cx);
                        });
                    }))
                    .child(div().mt(px(1.)).flex_none().child(icon(ic_name, 16., ic_color)))
                    .child(text_col)
                    .child(
                        div()
                            .mt(px(2.))
                            .flex_none()
                            .child(icon("x", 12., theme.muted_foreground)),
                    ),
            );
        }

        stack
    }
}

impl Render for OverlayHostView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        hot_call(|| self.render_inner(window, cx))
    }
}

fn dialog_title(title: &str, theme: &ThemeTokens) -> impl IntoElement {
    div()
        .text_size(px(15. * theme.scale))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme.popover_foreground)
        .child(SharedString::from(title.to_owned()))
}

fn dialog_description(desc: &str, theme: &ThemeTokens) -> impl IntoElement {
    div()
        .text_size(px(13. * theme.scale))
        .text_color(theme.muted_foreground)
        .child(SharedString::from(desc.to_owned()))
}

fn dialog_field_label(
    label: &str,
    theme: &ThemeTokens,
    input: Entity<ZnTextInput>,
) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap(px(5.))
        .w_full()
        .child(
            div()
                .text_size(px(11.5 * theme.scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.muted_foreground)
                .child(SharedString::from(label.to_owned())),
        )
        .child(input)
}

fn customize_toggle_row(
    id: &'static str,
    label: &'static str,
    checked: bool,
    theme: &ThemeTokens,
    on_toggle: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.))
        .child(
            div()
                .text_size(px(13. * theme.scale))
                .text_color(theme.popover_foreground)
                .child(label),
        )
        .child(toggle_switch(id, checked, theme).on_click(on_toggle))
}

fn search_field_label(field: &str) -> &'static str {
    SEARCH_FIELDS
        .iter()
        .find(|(id, _)| *id == field)
        .map(|(_, label)| *label)
        .unwrap_or("Field")
}

fn search_op_label(op: &str) -> &'static str {
    SEARCH_OPERATORS
        .iter()
        .find(|(id, _)| *id == op)
        .map(|(_, label)| *label)
        .unwrap_or("contains")
}

fn dialog_identity_tag(dialog: &ActiveDialog) -> String {
    match dialog {
        ActiveDialog::NewCollection { parent_key, .. } => format!("new-col:{parent_key:?}"),
        ActiveDialog::RenameCollection { key, .. } => format!("rename-col:{key}"),
        ActiveDialog::NewItem { item_type } => format!("new-item:{item_type}"),
        ActiveDialog::AddByIdentifier => "add-id".into(),
        ActiveDialog::TagColorPicker { tag } => format!("tag-color:{tag}"),
        ActiveDialog::ConfirmEmptyTrash { count } => format!("empty-trash:{count}"),
        ActiveDialog::ConfirmDeleteCollection { key, .. } => format!("del-col:{key}"),
        ActiveDialog::ConfirmDeleteCollectionAndItems { key, .. } => {
            format!("del-col-items:{key}")
        }
        ActiveDialog::ConfirmDeleteTag { tag } => format!("del-tag:{tag}"),
        ActiveDialog::CustomizeCards => "customize-cards".into(),
        ActiveDialog::ImportFile => "import-file".into(),
        ActiveDialog::ExportLibrary { scope } => format!("export-lib:{scope}"),
        ActiveDialog::SavedSearchBuilder => "saved-search-builder".into(),
        ActiveDialog::EditSavedSearch { key } => format!("edit-saved-search:{key}"),
        ActiveDialog::RenameSavedSearch { key, .. } => format!("rename-saved-search:{key}"),
        ActiveDialog::RenameTag { tag } => format!("rename-tag:{tag}"),
        ActiveDialog::MergeTag { tag } => format!("merge-tag:{tag}"),
        ActiveDialog::CollectionStylePicker { key, tab } => format!("col-style:{key}:{tab}"),
        ActiveDialog::NewCollectionSection {
            assign_collection_key,
        } => format!("new-col-sec:{assign_collection_key:?}"),
        ActiveDialog::RenameCollectionSection { name } => format!("rename-col-sec:{name}"),
        ActiveDialog::ShortcutHelp => "shortcut-help".into(),
        ActiveDialog::DiagnosticReport => "diagnostic-report".into(),
        ActiveDialog::FirstRun => "first-run".into(),
        ActiveDialog::SyncStatus => "sync-status".into(),
        ActiveDialog::DuplicateMerge => "duplicate-merge".into(),
        ActiveDialog::PluginManager => "plugin-manager".into(),
        ActiveDialog::ZoteroSignIn => "zotero-sign-in".into(),
    }
}

fn detect_identifier_status(raw: &str) -> (&'static str, &'static str, bool) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (
            "Ready for lookup",
            "Enter a DOI, ISBN, PMID, or arXiv ID to fetch structured metadata.",
            false,
        );
    }
    let lower = trimmed.to_ascii_lowercase();
    let stripped: String = trimmed
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    let is_isbn = (stripped.len() == 10 || stripped.len() == 13)
        && stripped
            .chars()
            .all(|c| c.is_ascii_digit() || c == 'X' || c == 'x');
    if lower.starts_with("10.") || lower.contains("doi.org/") || lower.starts_with("doi:") {
        (
            "Detected DOI",
            "Will resolve full metadata via Crossref and OpenAlex.",
            true,
        )
    } else if lower.starts_with("arxiv:") || is_bare_arxiv_id(trimmed) {
        (
            "Detected arXiv ID",
            "Will resolve preprint metadata via the arXiv API.",
            true,
        )
    } else if is_isbn {
        (
            "Detected ISBN",
            "Will resolve book metadata via Open Library / Crossref.",
            true,
        )
    } else if lower.starts_with("pmid:")
        || ((6..=9).contains(&trimmed.len()) && trimmed.chars().all(|c| c.is_ascii_digit()))
    {
        (
            "Detected PMID",
            "Will resolve biomedical metadata via PubMed / Crossref.",
            true,
        )
    } else {
        (
            "Custom identifier",
            "Will attempt resolution via Crossref, OpenAlex, and arXiv.",
            true,
        )
    }
}

fn is_bare_arxiv_id(s: &str) -> bool {
    let Some((left, right)) = s.split_once('.') else {
        return false;
    };
    left.len() == 4
        && left.chars().all(|c| c.is_ascii_digit())
        && (4..=5).contains(&right.len())
        && right.chars().all(|c| c.is_ascii_digit())
}

#[allow(dead_code)]
fn parse_identifier_seed(raw: &str) -> (&'static str, String) {
    let trimmed = raw.trim();
    let stripped: String = trimmed
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    let is_isbn = (stripped.len() == 10 || stripped.len() == 13)
        && stripped
            .chars()
            .all(|c| c.is_ascii_digit() || c == 'X' || c == 'x');
    if is_isbn {
        ("book", format!("ISBN {trimmed}"))
    } else if trimmed.starts_with("10.") || trimmed.to_ascii_lowercase().contains("doi.org/") {
        ("journalArticle", format!("DOI {trimmed}"))
    } else if trimmed.to_ascii_lowercase().starts_with("arxiv:") {
        ("preprint", trimmed.to_owned())
    } else {
        ("journalArticle", trimmed.to_owned())
    }
}

fn mendeley_location_hint() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        r"%LOCALAPPDATA%\Mendeley Ltd\Mendeley Desktop\*.sqlite"
    }
    #[cfg(target_os = "macos")]
    {
        "~/Library/Application Support/Mendeley Desktop/*.sqlite"
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        "~/.local/share/data/Mendeley Ltd/Mendeley Desktop/*.sqlite"
    }
}

fn import_placeholder_for_format(fmt: &str) -> &'static str {
    match fmt {
        "mendeley" => mendeley_location_hint(),
        "sqlite" => "Path to your Zotero library file (zotero.sqlite)",
        "bibtex" => "Path to references.bib",
        "ris" => "Path to references.ris",
        "csljson" => "Path to library.json (CSL-JSON)",
        _ => "Path to a .bib, .ris, .json, Zotero, or Mendeley Desktop file",
    }
}

fn detect_import_format_from_path(path: &Path, current_fmt: &str) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    let fname = path
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "bib" | "bibtex" => "bibtex",
        "ris" => "ris",
        "json" | "csljson" => "csljson",
        "sqlite" | "db" => {
            if fname.contains("mendeley") || current_fmt == "mendeley" {
                "mendeley"
            } else {
                "sqlite"
            }
        }
        _ => "auto",
    }
}

fn export_suggested_filename(fmt: &str) -> &'static str {
    match fmt {
        "bibtex" | "betterbibtex" => "library.bib",
        "ris" => "library.ris",
        "csljson" => "library.json",
        "csv" => "library.csv",
        _ => "library.bib",
    }
}

fn default_export_dir(current_text: &str) -> PathBuf {
    let trimmed = current_text.trim().trim_matches('"');
    if !trimmed.is_empty() {
        let p = PathBuf::from(trimmed);
        if p.is_dir() {
            return p;
        }
        if let Some(parent) = p.parent() {
            if parent.is_dir() {
                return parent.to_path_buf();
            }
        }
    }
    #[cfg(target_os = "windows")]
    if let Ok(profile) = std::env::var("USERPROFILE") {
        let trimmed = profile.trim();
        if !trimmed.is_empty() {
            let docs = PathBuf::from(trimmed).join("Documents");
            if docs.is_dir() {
                return docs;
            }
            return PathBuf::from(trimmed);
        }
    }
    #[cfg(not(target_os = "windows"))]
    if let Ok(home) = std::env::var("HOME") {
        let trimmed = home.trim();
        if !trimmed.is_empty() {
            let docs = PathBuf::from(trimmed).join("Documents");
            if docs.is_dir() {
                return docs;
            }
            return PathBuf::from(trimmed);
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn resolve_import_path(raw: &str, format: &str) -> String {
    let mut expanded = raw.trim().trim_matches('"').to_owned();
    if expanded.contains("%LOCALAPPDATA%") {
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            expanded = expanded.replace("%LOCALAPPDATA%", &local);
        }
    }
    if expanded.contains("%APPDATA%") {
        if let Ok(appdata) = std::env::var("APPDATA") {
            expanded = expanded.replace("%APPDATA%", &appdata);
        }
    }
    if expanded.contains("%USERPROFILE%") {
        if let Ok(profile) = std::env::var("USERPROFILE") {
            expanded = expanded.replace("%USERPROFILE%", &profile);
        }
    }
    if expanded.contains("$HOME") {
        if let Ok(home) = std::env::var("HOME") {
            expanded = expanded.replace("$HOME", &home);
        }
    }
    if let Some(rest) = expanded.strip_prefix("~/").or_else(|| expanded.strip_prefix(r"~\")) {
        let home_opt = std::env::var("HOME")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| std::env::var("USERPROFILE").ok().filter(|s| !s.trim().is_empty()));
        if let Some(home) = home_opt {
            expanded = PathBuf::from(home).join(rest).to_string_lossy().into_owned();
        }
    }
    if format == "mendeley" && (expanded.contains('*') || std::path::Path::new(&expanded).is_dir()) {
        let dir = if expanded.contains('*') {
            std::path::Path::new(&expanded)
                .parent()
                .map(std::path::Path::to_path_buf)
        } else {
            Some(std::path::PathBuf::from(&expanded))
        };
        if let Some(dir_path) = dir {
            if let Ok(entries) = std::fs::read_dir(&dir_path) {
                let mut candidates: Vec<std::path::PathBuf> = entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| {
                        p.is_file()
                            && p.extension()
                                .and_then(|e| e.to_str())
                                .is_some_and(|e| e.eq_ignore_ascii_case("sqlite"))
                    })
                    .collect();
                candidates.sort();
                if let Some(first) = candidates.into_iter().next() {
                    return first.to_string_lossy().into_owned();
                }
            }
        }
    }
    expanded
}

fn open_browser_url(url: &str) -> Result<(), String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err("Empty URL".into());
    }
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("cmd")
            .args(["/C", "start", "", trimmed])
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(trimmed)
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(trimmed)
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_import_format_from_path_matches_extensions() {
        assert_eq!(
            detect_import_format_from_path(Path::new("refs.bib"), "auto"),
            "bibtex"
        );
        assert_eq!(
            detect_import_format_from_path(Path::new("refs.ris"), "auto"),
            "ris"
        );
        assert_eq!(
            detect_import_format_from_path(Path::new("library.json"), "auto"),
            "csljson"
        );
        assert_eq!(
            detect_import_format_from_path(Path::new("zotero.sqlite"), "auto"),
            "sqlite"
        );
        assert_eq!(
            detect_import_format_from_path(
                Path::new("alice@www.mendeley.com.sqlite"),
                "auto"
            ),
            "mendeley"
        );
        assert_eq!(
            detect_import_format_from_path(Path::new("backup.sqlite"), "mendeley"),
            "mendeley"
        );
    }

    #[test]
    fn export_suggested_filename_matches_format() {
        assert_eq!(export_suggested_filename("bibtex"), "library.bib");
        assert_eq!(export_suggested_filename("betterbibtex"), "library.bib");
        assert_eq!(export_suggested_filename("ris"), "library.ris");
        assert_eq!(export_suggested_filename("csljson"), "library.json");
        assert_eq!(export_suggested_filename("csv"), "library.csv");
    }
}
