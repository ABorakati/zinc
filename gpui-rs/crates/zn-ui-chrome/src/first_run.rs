//! The first-run page (`gpui-ui/src/firstrun/FirstRun.tsx`, `run.ts`): shown so a person
//! without a library can create one, open an existing library file, or import from Zotero,
//! instead of the app silently starting the sample library.
//!
//! The page fills the window over the empty session behind it and closes by itself once a
//! library opens (`AppState::open_dialog` becomes empty). Every choice saves the library in
//! the shared setting and opens it in this process; no restart is needed.

use gpui::{
    AnyElement, AsyncApp, Context, Div, FontWeight, IntoElement, InteractiveElement,
    ParentElement, PathPromptOptions, SharedString, Stateful, StatefulInteractiveElement, Styled,
    WeakEntity, div, px,
};
use zn_ui_state::backend::first_run;
use zn_ui_theme::{ThemeTokens, icon, with_alpha};

use crate::overlays::OverlayHostView;

/// One way to start: a bordered card with an icon, a title, a badge and one line of detail.
/// The whole card is the button (a filled box, so it has a hit area).
fn start_card(
    id: &'static str,
    icon_name: &'static str,
    title: SharedString,
    desc: SharedString,
    badge: SharedString,
    theme: &ThemeTokens,
) -> Stateful<Div> {
    let hover_bg = with_alpha(theme.foreground, 0.035);
    let hover_border = theme.primary_line;
    div()
        .id(id)
        .flex()
        .items_center()
        .gap(px(12.))
        .rounded(px(10.))
        .border_1()
        .border_color(theme.border)
        .bg(theme.popover)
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
                .child(icon(icon_name, 17., theme.primary_deep)),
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
                                .text_color(theme.popover_foreground)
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
}

/// The page drawn instead of the library while no library is configured.
pub(crate) fn render_first_run_page(
    host: &OverlayHostView,
    theme: &ThemeTokens,
    cx: &mut Context<OverlayHostView>,
) -> AnyElement {
    let is_demo = host.state.read(cx).is_demo;
    // Zotero is looked for once per render of the page (it shows only when there is no
    // library), so the import card can say whether it was found.
    let zotero = first_run::zotero_folder();
    let zotero_found = zotero.is_some();
    let (import_badge, import_desc) = match zotero.as_deref() {
        Some(dir) => (
            SharedString::from("Zotero Found"),
            SharedString::from(format!("Import the items in {dir} into a new library.")),
        ),
        None => (
            SharedString::from("Choose Folder"),
            SharedString::from("Import the items from a Zotero data folder into a new library."),
        ),
    };

    let create_card = start_card(
        "first-run-create",
        "file-plus",
        SharedString::from("Create a New Library"),
        SharedString::from("Start empty in your documents folder. Nothing existing is overwritten."),
        SharedString::from("Fresh Start"),
        theme,
    )
    .on_click(cx.listener(|this, _, _, cx| {
        let _ = this
            .state
            .update(cx, |st, cx| st.create_first_run_library(cx));
    }));

    let open_card = start_card(
        "first-run-open-existing",
        "folder-open",
        SharedString::from("Open an Existing Library…"),
        SharedString::from("Choose an existing Zinc library file to open."),
        SharedString::from("Existing Library"),
        theme,
    )
    .on_click(cx.listener(|this, _, _, cx| {
        this.browse_first_run_library_file(cx);
    }));

    let import_card = start_card(
        "first-run-import",
        "download",
        SharedString::from("Import from Zotero…"),
        import_desc,
        import_badge,
        theme,
    )
    .on_click(cx.listener(move |this, _, _, cx| {
        if zotero_found {
            let _ = this
                .state
                .update(cx, |st, cx| st.import_zotero_first_run(cx));
        } else {
            this.browse_first_run_zotero(cx);
        }
    }));

    let demo_card = start_card(
        "first-run-demo",
        "sparkles",
        SharedString::from("Explore the Demo Library"),
        SharedString::from("Try sample papers, notes, and PDF annotations without making a library."),
        SharedString::from(if is_demo { "Active" } else { "Quick Start" }),
        theme,
    )
    .on_click(cx.listener(|this, _, _, cx| {
        let _ = this
            .state
            .update(cx, |st, cx| st.open_first_run_demo(cx));
    }));

    div()
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .px(px(16.))
        .py(px(16.))
        .bg(theme.background)
        .font_family(theme.font_sans.clone())
        .child(
            div()
                .id("first-run-card")
                .flex()
                .flex_col()
                .gap(px(14.))
                .w_full()
                .max_w(px(520.))
                .max_h_full()
                .overflow_y_scroll()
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
                        .child(
                            div()
                                .text_size(px(22. * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .child("Welcome to Zinc"),
                        )
                        .child(
                            div()
                                .text_size(px(13. * theme.scale))
                                .line_height(px(18. * theme.scale))
                                .text_color(theme.muted_foreground)
                                .child("A fast, native Zotero-compatible reference manager. Choose how you would like to begin:"),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .w_full()
                        .child(create_card)
                        .child(open_card)
                        .child(import_card)
                        .child(demo_card),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            div()
                                .text_size(px(11.5 * theme.scale))
                                .text_color(theme.muted_foreground)
                                .child("Opening an existing library keeps a backup copy beside it."),
                        ),
                ),
        )
        .into_any_element()
}

impl OverlayHostView {
    /// "Open an Existing Library…": pick a library file, then open it as the library.
    pub(crate) fn browse_first_run_library_file(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Select an existing Zinc library file".into()),
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            if let Ok(Ok(Some(paths))) = rx.await {
                if let Some(path) = paths.into_iter().next() {
                    let _ = this.update(cx, |this, cx| {
                        let path = path.to_string_lossy().into_owned();
                        let _ = this
                            .state
                            .update(cx, |st, cx| st.open_first_run_library(&path, cx));
                    });
                }
            }
        })
        .detach();
    }

    /// "Import from Zotero…" when Zotero was not found: pick its data folder, then import.
    pub(crate) fn browse_first_run_zotero(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Select the Zotero data folder (it holds zotero.sqlite)".into()),
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            if let Ok(Ok(Some(paths))) = rx.await {
                if let Some(path) = paths.into_iter().next() {
                    let _ = this.update(cx, |this, cx| {
                        let dir = path.to_string_lossy().into_owned();
                        let _ = this
                            .state
                            .update(cx, |st, cx| st.import_zotero_first_run_from(&dir, cx));
                    });
                }
            }
        })
        .detach();
    }
}

