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

pub(crate) fn import_placeholder_for_format(format: &str) -> &'static str {
    match format {
        "bibtex" | "biblatex" => "Path to a BibTeX or BibLaTeX file",
        "ris" => "Path to a RIS file",
        "csljson" | "better-csl-json" => "Path to a CSL JSON file",
        "rdf" => "Path to a Zotero RDF file",
        "mods" => "Path to a MODS XML file",
        "endnote-xml" => "Path to an EndNote XML file",
        "refer-endnote" => "Path to a Refer or EndNote file",
        "pubmed-xml" => "Path to a PubMed XML file",
        "medline" => "Path to a MEDLINE file",
        "csv" => "Path to a CSV file",
        "sqlite" => "Path to a Zotero library file",
        "mendeley" => "Path to a Mendeley Desktop library",
        _ => "Path to a reference file",
    }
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
                .child("When a duplicate is found"),
        )
        .child(
            div()
                .flex()
                .gap(px(6.))
                .child(
                    button(
                        "import-duplicates-skip",
                        "Skip it",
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
                        "Import anyway",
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
