//! Import formats and plain-language hints for the import dialog.

use gpui::{Context, FontWeight, IntoElement, ParentElement, Styled, div, px};
use zn_ui_theme::{ButtonVariant, ThemeTokens, button};

use crate::overlays::OverlayHostView;
pub(crate) const IMPORT_FORMATS: &[(&str, &str)] = &[
    ("auto", "Auto-detect"),
    ("bibtex", "BibTeX"),
    ("biblatex", "BibLaTeX"),
    ("ris", "RIS"),
    ("csljson", "CSL JSON"),
    ("better-csl-json", "Better CSL JSON"),
    ("rdf", "Zotero RDF"),
    ("mods", "MODS"),
    ("endnote-xml", "EndNote XML"),
    ("refer-endnote", "Refer / EndNote"),
    ("pubmed-xml", "PubMed XML"),
    ("medline", "MEDLINE"),
    ("csv", "CSV"),
    ("sqlite", "Zotero Library"),
    ("mendeley", "Mendeley Desktop"),
];

pub(crate) fn import_placeholder_for_format(format: &str) -> gpui::SharedString {
    use zn_i18n::MsgId;
    zn_ui_theme::tr(match format {
        "bibtex" | "biblatex" => MsgId::ImportPhBibtex,
        "ris" => MsgId::ImportPhRis,
        "csljson" | "better-csl-json" => MsgId::ImportPhCslJson,
        "rdf" => MsgId::ImportPhRdf,
        "mods" => MsgId::ImportPhMods,
        "endnote-xml" => MsgId::ImportPhEndnoteXml,
        "refer-endnote" => MsgId::ImportPhReferEndnote,
        "pubmed-xml" => MsgId::ImportPhPubmedXml,
        "medline" => MsgId::ImportPhMedline,
        "csv" => MsgId::ImportPhCsv,
        "sqlite" => MsgId::ImportPhZoteroLib,
        "mendeley" => MsgId::ImportPhMendeleyLib,
        _ => MsgId::ImportPhRefFile,
    })
}

pub(crate) fn duplicate_policy_control(
    view: &OverlayHostView,
    theme: &ThemeTokens,
    cx: &mut Context<OverlayHostView>,
) -> impl IntoElement {
    let import_duplicates = view.import_duplicates;
    div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(
            div()
                .text_size(px(11.5 * theme.scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.muted_foreground)
                .child(zn_ui_theme::tr(zn_i18n::MsgId::ChromeImportDuplicatePolicy)),
        )
        .child(
            div()
                .flex()
                .gap(px(6.))
                .child(
                    button(
                        "import-duplicates-skip",
                        zn_ui_theme::tr(zn_i18n::MsgId::ChromeSkipItBtn),
                        None,
                        if import_duplicates {
                            ButtonVariant::Outline
                        } else {
                            ButtonVariant::Primary
                        },
                        28.,
                        theme,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.import_duplicates = false;
                        cx.notify();
                    })),
                )
                .child(
                    button(
                        "import-duplicates-keep",
                        zn_ui_theme::tr(zn_i18n::MsgId::ChromeImportAnywayBtn),
                        None,
                        if import_duplicates {
                            ButtonVariant::Primary
                        } else {
                            ButtonVariant::Outline
                        },
                        28.,
                        theme,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.import_duplicates = true;
                        cx.notify();
                    })),
                ),
        )
}
