//! The Export dialog and its catalogue: every format the old app offered, plus the
//! options that change what travels with the items. The whole dialog lives in this
//! module as its own view; the overlay host only keeps the open entity.

use std::path::{Path, PathBuf};

use gpui::prelude::*;
use gpui::{
    AnyElement, AsyncApp, Context, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, StatefulInteractiveElement, Styled, WeakEntity, Window, div, px,
};
use zn_ui_state::{AppState, ExportFullRequest, ExportScope};
use zn_ui_theme::{
    ButtonVariant, TextInputEvent, ThemeTokens, ZnTextInput, button, toggle_switch, with_alpha,
};

use crate::overlays::OverlayHostView;

/// One entry in the Export dialog's format list.
#[derive(Debug, Clone, Copy)]
pub struct ExportFormatChoice {
    pub id: &'static str,
    pub label: &'static str,
    pub hint: &'static str,
    pub ext: &'static str,
}

/// Every format the old app exported, in the order its dialog listed them.
///
/// Zotero's JavaScript export translators are added at the bottom when the built-in
/// formats end; the translator ids are fixed because the translators ship with Zotero.
pub const EXPORT_FORMATS: &[ExportFormatChoice] = &[
    ExportFormatChoice {
        id: "bibtex",
        label: "BibTeX",
        hint: ".bib, for LaTeX",
        ext: "bib",
    },
    ExportFormatChoice {
        id: "biblatex",
        label: "BibLaTeX",
        hint: ".bib, for biblatex",
        ext: "bib",
    },
    ExportFormatChoice {
        id: "betterbibtex",
        label: "Better BibTeX",
        hint: ".bib, citation keys included",
        ext: "bib",
    },
    ExportFormatChoice {
        id: "betterbiblatex",
        label: "Better BibLaTeX",
        hint: ".bib, biblatex fields and citation keys",
        ext: "bib",
    },
    ExportFormatChoice {
        id: "ris",
        label: "RIS",
        hint: ".ris, EndNote / Mendeley / Zotero",
        ext: "ris",
    },
    ExportFormatChoice {
        id: "csljson",
        label: "CSL JSON",
        hint: ".json, for citation processors",
        ext: "json",
    },
    ExportFormatChoice {
        id: "bettercsljson",
        label: "Better CSL JSON",
        hint: ".json, CSL with Better BibTeX citation keys",
        ext: "json",
    },
    ExportFormatChoice {
        id: "bettercslyaml",
        label: "Better CSL YAML",
        hint: ".yml, CSL YAML with citation keys",
        ext: "yml",
    },
    ExportFormatChoice {
        id: "rdf",
        label: "Zotero RDF",
        hint: ".rdf, items, notes and collection tree",
        ext: "rdf",
    },
    ExportFormatChoice {
        id: "mods",
        label: "MODS",
        hint: ".xml, library catalogue format",
        ext: "xml",
    },
    ExportFormatChoice {
        id: "csv",
        label: "CSV",
        hint: ".csv, spreadsheet columns as Zotero",
        ext: "csv",
    },
    ExportFormatChoice {
        id: "endnotexml",
        label: "EndNote XML",
        hint: ".xml, EndNote records",
        ext: "xml",
    },
    ExportFormatChoice {
        id: "refer",
        label: "Refer/BibIX",
        hint: ".txt, Refer records",
        ext: "txt",
    },
    ExportFormatChoice {
        id: "tei",
        label: "TEI",
        hint: ".xml, TEI P5",
        ext: "xml",
    },
];

/// Zotero JavaScript export translators that are not built into `zn-io`.
pub fn translator_id_for(id: &str) -> Option<&'static str> {
    match id {
        "endnotexml" => Some("eb7059a4-35ec-4961-a915-3cf58eb9784b"),
        "refer" => Some("881f60f2-0802-411a-9228-ce5f47b64c7d"),
        "tei" => Some("032ae9b7-ab90-9205-a479-baf81f49184a"),
        _ => None,
    }
}

/// The choice for `id`, if it is in the dialog's list.
pub fn format_choice(id: &str) -> Option<&'static ExportFormatChoice> {
    EXPORT_FORMATS.iter().find(|choice| choice.id == id)
}

/// The file extension a format writes (`bib`, `ris`, `json`, …).
pub fn extension_for(id: &str) -> &'static str {
    format_choice(id).map(|choice| choice.ext).unwrap_or("bib")
}

/// A safe file name the folder picker starts with.
pub fn suggested_filename(id: &str) -> String {
    format!("library.{}", extension_for(id))
}

/// The dialog's title for its scope.
pub fn dialog_title(scope: &str) -> gpui::SharedString {
    if scope_is_selection(scope) {
        zn_ui_theme::tr(zn_i18n::MsgId::ExportTitleItems)
    } else if scope.starts_with("collection:") || scope.starts_with("collection ") {
        zn_ui_theme::tr(zn_i18n::MsgId::ExportTitleCollection)
    } else {
        zn_ui_theme::tr(zn_i18n::MsgId::ChromeExportTitle)
    }
}

/// What the dialog says it will export.
pub fn scope_description(scope: &str) -> String {
    if scope == "library" || scope == "Current library" {
        return zn_ui_theme::tr(zn_i18n::MsgId::ExportScopeWholeLib).to_string();
    }
    if let Some(rest) = scope.strip_prefix("collection:") {
        let name = rest.split_once(':').map(|(_, name)| name).unwrap_or(rest);
        return zn_ui_theme::tf(
            zn_i18n::MsgId::ExportScopeColSubcols,
            &[("name", zn_i18n::Arg::Text(name))],
        )
        .to_string();
    }
    if let Some(rest) = scope.strip_prefix("selected:") {
        let count = rest.parse::<usize>().unwrap_or(0);
        return zn_ui_theme::tr_plural(
            zn_i18n::MsgId::ExportScopeSelected,
            count as u64,
            &[("count", zn_i18n::Arg::Int(count as i64))],
        )
        .to_string();
    }
    if scope.ends_with("selected items") {
        return scope.to_owned();
    }
    if scope.starts_with("collection ") {
        return zn_ui_theme::tf(
            zn_i18n::MsgId::ExportScopeAndSubcols,
            &[("scope", zn_i18n::Arg::Text(scope))],
        )
        .to_string();
    }
    scope.to_owned()
}

/// Zotero RDF is the one format that copies attachment files into `files/<n>/`.
pub fn offers_files(id: &str) -> bool {
    id == "rdf"
}

/// Better BibTeX / BibLaTeX can write non-ASCII as LaTeX commands.
pub fn offers_ascii(id: &str) -> bool {
    matches!(id, "betterbibtex" | "betterbiblatex")
}

/// Every built-in format can carry child notes; the exporters that cannot write
/// notes simply ignore them, as the old dialog did.
pub fn offers_notes(_id: &str) -> bool {
    true
}

/// Parse the scope marker the menus store in `ActiveDialog::ExportLibrary`.
///
/// The old app distinguished a hand-picked selection from a collection subtree and
/// the whole library; the menu action and the item pane write those markers.
pub fn scope_is_selection(scope: &str) -> bool {
    scope.starts_with("selected:") || scope.ends_with("selected items")
}

/// The collection key carried by a `collection:<key>:<name>` marker.
pub fn collection_key_from_scope(scope: &str) -> Option<&str> {
    scope
        .strip_prefix("collection:")
        .and_then(|rest| rest.split_once(':').map(|(key, _)| key))
}

#[cfg(test)]
fn item_word(count: usize) -> &'static str {
    if count == 1 { "item" } else { "items" }
}

/// The Export dialog as its own view, opened by the overlay host.
pub struct ExportFullDialog {
    state: Entity<AppState>,
    scope: String,
    format: String,
    notes: bool,
    files: bool,
    ascii: bool,
    path_input: Entity<ZnTextInput>,
}

/// Show (or reuse) the Export view for `scope`. The only call the overlay host makes.
pub fn show(
    slot: &mut Option<(String, Entity<ExportFullDialog>)>,
    state: &Entity<AppState>,
    scope: &str,
    cx: &mut Context<OverlayHostView>,
) -> AnyElement {
    if slot
        .as_ref()
        .is_none_or(|(open_scope, _)| open_scope != scope)
    {
        let dialog = cx.new(|cx| ExportFullDialog::new(state.clone(), scope.to_owned(), cx));
        *slot = Some((scope.to_owned(), dialog));
    }
    slot.as_ref()
        .expect("dialog was just created")
        .1
        .clone()
        .into_any_element()
}

/// Ask the open dialog to export. The overlay host calls this on Enter / Export.
pub fn submit(
    slot: &Option<(String, Entity<ExportFullDialog>)>,
    cx: &mut Context<OverlayHostView>,
) {
    if let Some((_, dialog)) = slot {
        dialog.update(cx, |dialog, cx| dialog.submit(cx));
    }
}

impl ExportFullDialog {
    fn new(state: Entity<AppState>, scope: String, cx: &mut Context<Self>) -> Self {
        let format = "bibtex".to_owned();
        let suggested = format!("zinc-export.{}", extension_for(&format));
        let path_input = cx.new(|cx| {
            ZnTextInput::new(suggested.as_str(), cx)
                .with_bordered()
                .with_font_size(13.)
        });
        cx.subscribe(
            &path_input,
            |this, _input, event: &TextInputEvent, cx| {
                zn_ui_theme::hot_call(|| match event {
                    TextInputEvent::Submit(_) => this.submit(cx),
                    TextInputEvent::Cancel => this.close(cx),
                    TextInputEvent::Changed(_) => cx.notify(),
                })
            },
        )
        .detach();
        Self {
            state,
            scope,
            format,
            notes: false,
            files: true,
            ascii: false,
            path_input,
        }
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        let state = self.state.clone();
        state.update(cx, |st, cx| {
            st.open_dialog = None;
            cx.notify();
        });
    }

    fn set_format(&mut self, format: &'static str, cx: &mut Context<Self>) {
        self.format = format.to_owned();
        let current = self.path_input.read(cx).text().trim().to_owned();
        if current.is_empty() || current.starts_with("zinc-export.") {
            let ext = extension_for(format);
            self.path_input.update(cx, |input, cx| {
                input.set_text(format!("zinc-export.{ext}"), cx);
            });
        }
        cx.notify();
    }

    fn browse(&mut self, cx: &mut Context<Self>) {
        let suggested = suggested_filename(&self.format);
        let rx = cx.prompt_for_new_path(Path::new("."), Some(suggested.as_str()));
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            if let Ok(Ok(Some(path))) = rx.await {
                let _ = this.update(cx, |this, cx| {
                    let text = path.to_string_lossy().into_owned();
                    this.path_input.update(cx, |input, cx| {
                        input.set_text(text, cx);
                    });
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn export_scope(&self, cx: &Context<Self>) -> ExportScope {
        let st = self.state.read(cx);
        if let Some(key) = collection_key_from_scope(&self.scope) {
            ExportScope::Collection(key.to_owned())
        } else if scope_is_selection(&self.scope) && !st.selected_keys.is_empty() {
            ExportScope::Selected(st.selected_keys.clone())
        } else {
            ExportScope::Library(st.library_id)
        }
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        let text = self.path_input.read(cx).text().trim().to_owned();
        let dest = if text.is_empty() {
            PathBuf::from(format!("zinc-export.{}", extension_for(&self.format)))
        } else {
            PathBuf::from(text)
        };
        let format = self.format.clone();
        let ascii = offers_ascii(&format).then_some(self.ascii);
        let req = ExportFullRequest {
            dest_path: dest,
            format: format.clone(),
            scope: self.export_scope(cx),
            include_notes: self.notes,
            include_files: self.files,
            ascii,
            translator_id: translator_id_for(&format).map(str::to_owned),
        };
        self.state
            .update(cx, |st, cx| st.export_full_to_path_async(req, cx));
    }

    fn format_pills(&self, theme: &ThemeTokens, cx: &mut Context<Self>) -> AnyElement {
        let hover_border = with_alpha(theme.primary, 0.5);
        let mut grid = div().flex().flex_wrap().gap(px(6.)).w_full();
        for (idx, choice) in EXPORT_FORMATS.iter().enumerate() {
            let active = self.format == choice.id;
            let fg = if active {
                theme.primary_deep
            } else {
                theme.secondary_foreground
            };
            grid = grid.child(
                div()
                    .id(("export-full-fmt", idx))
                    .flex()
                    .h(px(crate::grow(theme.scale, 28.)))
                    .flex_none()
                    .items_center()
                    .rounded(px(theme.radius_md))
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
                        this.set_format(choice.id, cx);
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
                            .child(choice.label),
                    ),
            );
        }
        grid.into_any_element()
    }

    fn option_row(
        id: &'static str,
        label: impl Into<gpui::SharedString>,
        checked: bool,
        theme: &ThemeTokens,
        cx: &mut Context<Self>,
        on_click: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        div()
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.foreground)
                    .child(label.into()),
            )
            .child(
                toggle_switch(id, checked, theme)
                    .on_click(cx.listener(move |this, _, _, cx| on_click(this, cx))),
            )
            .into_any_element()
    }
}

impl Render for ExportFullDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<ThemeTokens>().clone();
        let pills = self.format_pills(&theme, cx);
        let mut options = div().flex().flex_col().gap(px(8.)).w_full();
        if offers_notes(&self.format) {
            options = options.child(Self::option_row(
                "dialog-export-notes",
                zn_ui_theme::tr(zn_i18n::MsgId::SetRowBbtNotesLbl),
                self.notes,
                &theme,
                cx,
                |this, cx| {
                    this.notes = !this.notes;
                    cx.notify();
                },
            ));
        }
        if offers_files(&self.format) {
            options = options.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(Self::option_row(
                        "dialog-export-files",
                        zn_ui_theme::tr(zn_i18n::MsgId::ExportOptFiles),
                        self.files,
                        &theme,
                        cx,
                        |this, cx| {
                            this.files = !this.files;
                            cx.notify();
                        },
                    ))
                    .child(
                        div()
                            .text_size(px(11. * theme.scale))
                            .text_color(theme.muted_foreground)
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeExportRdfFilesHint)),
                    ),
            );
        }
        if offers_ascii(&self.format) {
            options = options.child(Self::option_row(
                "dialog-export-ascii",
                zn_ui_theme::tr(zn_i18n::MsgId::ExportOptAscii),
                self.ascii,
                &theme,
                cx,
                |this, cx| {
                    this.ascii = !this.ascii;
                    cx.notify();
                },
            ));
        }

        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(
                div()
                    .text_size(px(15. * theme.scale))
                    .font_weight(FontWeight::BOLD)
                    .text_color(theme.foreground)
                    .child(dialog_title(&self.scope)),
            )
            .child(
                div()
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .child(zn_ui_theme::tf(
                        zn_i18n::MsgId::ExportSaveDesc,
                        &[("scope", zn_i18n::Arg::Text(&scope_description(&self.scope)))],
                    )),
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
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeFormat)),
                    )
                    .child(pills),
            )
            .child(options)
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
                            .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeDestinationPath)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .w_full()
                            .child(div().flex_1().min_w_0().child(self.path_input.clone()))
                            .child(
                                button(
                                    "dialog-export-browse",
                                    zn_ui_theme::tr(zn_i18n::MsgId::ChromeBrowseEllipsis),
                                    Some("folder-open"),
                                    ButtonVariant::Outline,
                                    30.,
                                    &theme,
                                )
                                .on_click(cx.listener(|this, _, _, cx| this.browse(cx))),
                            ),
                    ),
            )
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        button(
                            "dialog-export-cancel",
                            zn_ui_theme::tr(zn_i18n::MsgId::CommonCancel),
                            None,
                            ButtonVariant::Outline,
                            30.,
                            &theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                    )
                    .child(
                        button(
                            "dialog-export-submit",
                            zn_ui_theme::tr(zn_i18n::MsgId::DialogExportTitle),
                            Some("download"),
                            ButtonVariant::Primary,
                            30.,
                            &theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.submit(cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_old_format_has_a_hint_and_extension() {
        for id in [
            "bibtex",
            "biblatex",
            "betterbibtex",
            "betterbiblatex",
            "bettercsljson",
            "bettercslyaml",
            "ris",
            "csljson",
            "csv",
            "rdf",
            "mods",
            "endnotexml",
            "refer",
            "tei",
        ] {
            let choice = format_choice(id).unwrap_or_else(|| panic!("missing {id}"));
            assert!(!choice.label.is_empty());
            assert!(!choice.hint.is_empty());
            assert!(!choice.ext.is_empty());
        }
    }

    #[test]
    fn scope_wording_names_the_collection_and_its_subcollections() {
        assert_eq!(
            scope_description("collection:COL1:Clinical AI"),
            "the collection \"Clinical AI\" and its subcollections"
        );
        assert_eq!(scope_description("library"), "the whole library");
        assert_eq!(scope_description("selected:2"), "2 selected items");
    }

    #[test]
    fn scope_markers_round_trip() {
        assert!(scope_is_selection("selected:3"));
        assert_eq!(
            collection_key_from_scope("collection:COL1:Clinical AI"),
            Some("COL1")
        );
        assert_eq!(collection_key_from_scope("library"), None);
    }
}
