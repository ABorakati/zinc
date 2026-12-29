//! Guided 5-step first-run onboarding wizard:
//! 1. **Library & Import** — create a new library, open an existing Zinc library, import from
//!    Zotero, import from EndNote / Mendeley / Citavi / Papers 3 / BibTeX / RIS / CSV, or explore
//!    the demo library.
//! 2. **Citation Engine** — choose between built-in `citeproc-rs` (Recommended), optional
//!    `citeproc-js` (with inline one-click Download / Remove), or `Hayagriva` quick preview.
//! 3. **Browser & Word Processor Connectors** — set up the Zinc Browser Connector / official
//!    Zotero Connector (`:23119`), Microsoft Word add-in (Windows), LibreOffice Writer &
//!    WordCraft (`:23116`), and the Floating Citation Picker for LaTeX / Markdown / RTF.
//! 4. **AI (Optional)** — turn AI Chat on or off (off unless chosen), and add the `zinc`
//!    terminal command or the skill for other AI assistants.
//! 5. **Sync & Sign In (Optional)** — connect a Zotero.org account (via browser OAuth or API
//!    key) or stay 100% local and open the library.
//!
//! Choosing or importing a library in Step 1 opens it in-process immediately (saving it in the
//! shared library setting with zero restart needed), then advances through Steps 2–5. Users can
//! skip directly into the library from Steps 2–4 at any time.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, AsyncApp, Context, Div, FontWeight, IntoElement, InteractiveElement,
    ParentElement, PathPromptOptions, Role, SharedString, Stateful, StatefulInteractiveElement,
    Styled, WeakEntity, div, px,
};
use zn_engine_ctl::ai_skill::AiSkill;
use zn_engine_ctl::terminal_command::TerminalCommand;
use zn_ui_state::backend::first_run;
#[cfg(not(target_arch = "wasm32"))]
use zn_ui_state::CiteprocJsSource;
use zn_ui_state::{ActiveDialog, CiteEngine, ToastKind, ZOTERO_KEYS_URL, ZoteroPortState};
use zn_ui_theme::{ButtonVariant, ThemeTokens, button, focus_ring_shadows, icon, with_alpha};

use crate::overlays::{OverlayHostView, open_browser_url};

/// Published Zinc releases URL for downloading the browser extension.
#[cfg(target_arch = "wasm32")]
const ZINC_RELEASES_URL: &str = "https://github.com/ABorakati/zinc/releases/latest";

/// The 5 steps of the first-run onboarding wizard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirstRunStep {
    Library,
    CitationEngine,
    Connectors,
    Ai,
    Sync,
}

impl FirstRunStep {
    /// 1-based step index for display ("Step X of 5").
    pub const fn number(self) -> usize {
        match self {
            Self::Library => 1,
            Self::CitationEngine => 2,
            Self::Connectors => 3,
            Self::Ai => 4,
            Self::Sync => 5,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Library => "Library",
            Self::CitationEngine => "Citations",
            Self::Connectors => "Connectors",
            Self::Ai => "AI",
            Self::Sync => "Sync",
        }
    }

    pub const fn debug_id(self) -> &'static str {
        match self {
            Self::Library => "first-run-step-library",
            Self::CitationEngine => "first-run-step-citations",
            Self::Connectors => "first-run-step-connectors",
            Self::Ai => "first-run-step-ai",
            Self::Sync => "first-run-step-sync",
        }
    }

    const ALL: [Self; 5] = [
        Self::Library,
        Self::CitationEngine,
        Self::Connectors,
        Self::Ai,
        Self::Sync,
    ];
}

#[derive(Clone, Copy)]
enum PillTone {
    Neutral,
    Primary,
    Success,
    Warning,
}

fn status_pill(label: impl Into<SharedString>, tone: PillTone, theme: &ThemeTokens) -> Div {
    let (bg, fg, border) = match tone {
        PillTone::Neutral => (theme.muted, theme.muted_foreground, theme.border),
        PillTone::Primary => (theme.primary_soft, theme.primary_deep, theme.primary_line),
        PillTone::Success => (
            theme.success,
            theme.success_foreground,
            with_alpha(theme.success_foreground, 0.28),
        ),
        PillTone::Warning => (
            theme.warning,
            theme.warning_foreground,
            with_alpha(theme.warning_foreground, 0.28),
        ),
    };
    div()
        .rounded_full()
        .bg(bg)
        .border_1()
        .border_color(border)
        .px(px(7.))
        .py(px(1.5))
        .text_size(px(10. * theme.scale))
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .child(label.into())
}

/// One action card on Step 1: a bordered button with an icon, title, badge, and one-line detail.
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
    let ring = focus_ring_shadows(theme);
    let a11y_label = format!("{title}. {desc}");
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .tab_index(0)
        .role(Role::Button)
        .aria_label(a11y_label)
        .flex()
        .items_center()
        .gap(px(12.))
        .rounded(px(theme.radius_lg))
        .border_1()
        .border_color(theme.border)
        .bg(theme.popover)
        .p(px(12.))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg).border_color(hover_border))
        .focus_visible(move |s| s.shadow(ring))
        .child(
            div()
                .flex()
                .size(px(36.))
                .flex_none()
                .items_center()
                .justify_center()
                .rounded(px(theme.radius_md))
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
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .text_size(px(13. * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.popover_foreground)
                                .child(title),
                        )
                        .child(status_pill(badge, PillTone::Neutral, theme)),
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

/// Top 5-step progress strip. Once a library is open (Steps 2–5), users can click between Steps 2–5.
fn render_stepper(
    current: FirstRunStep,
    library_ready: bool,
    theme: &ThemeTokens,
    cx: &mut Context<OverlayHostView>,
) -> Div {
    let mut row = div().flex().items_center().gap(px(6.)).w_full();
    for step in FirstRunStep::ALL {
        let is_active = step == current;
        let is_done = step.number() < current.number();
        let can_jump = library_ready && step != FirstRunStep::Library && !is_active;
        let (bg, border, fg) = if is_active {
            (theme.primary_soft, theme.primary_line, theme.primary_deep)
        } else if is_done {
            (
                theme.success,
                with_alpha(theme.success_foreground, 0.28),
                theme.success_foreground,
            )
        } else {
            (theme.muted, theme.border, theme.muted_foreground)
        };
        let step_id = step.debug_id();
        let step_ring = focus_ring_shadows(theme);
        let pill = div()
            .id(step_id)
            .debug_selector(move || step_id.to_owned())
            .flex_1()
            .flex()
            .items_center()
            .justify_center()
            .gap(px(5.))
            .rounded(px(theme.radius_md))
            .border_1()
            .border_color(border)
            .bg(bg)
            .px(px(8.))
            .py(px(5.))
            .text_size(px(11. * theme.scale))
            .font_weight(if is_active {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::MEDIUM
            })
            .text_color(fg)
            .when(can_jump, |d| {
                d.tab_index(0)
                    .role(Role::Button)
                    .aria_label(format!("Step {}: {}", step.number(), step.label()))
                    .focus_visible(move |s| s.shadow(step_ring))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.go_to_first_run_step(step, cx);
                    }))
            })
            .child(if is_done {
                icon("check", 12., fg).into_any_element()
            } else {
                div().child(format!("{}.", step.number())).into_any_element()
            })
            .child(step.label());
        row = row.child(pill);
    }
    row
}

/// The guided first-run onboarding wizard drawn when no library is configured.
pub(crate) fn render_first_run_page(
    host: &OverlayHostView,
    theme: &ThemeTokens,
    cx: &mut Context<OverlayHostView>,
) -> AnyElement {
    let step = host.first_run_step;
    let library_ready = step != FirstRunStep::Library;

    let (heading, subtitle): (&'static str, SharedString) = match step {
        FirstRunStep::Library => (
            "Welcome to Zinc",
            SharedString::from(
                "A fast, native Zotero-compatible reference manager. Choose how you would like to begin:",
            ),
        ),
        FirstRunStep::CitationEngine => (
            "Choose Your Citation Engine",
            SharedString::from(
                "Zinc formats citations locally with zero cloud lag. You can switch engines anytime in Settings → Cite.",
            ),
        ),
        FirstRunStep::Connectors => (
            "Connect Your Browser & Word Processors",
            SharedString::from(
                "Save papers in one click from the web and insert live Zotero-compatible citations while you write.",
            ),
        ),
        FirstRunStep::Ai => (
            "Use AI With Your Papers (Optional)",
            SharedString::from(
                "Zinc works fully without AI. Everything here is off until you turn it on.",
            ),
        ),
        FirstRunStep::Sync => (
            "Sign In & Sync (Optional)",
            SharedString::from(
                "Zinc works 100% offline with local SQLite files. Optionally link your Zotero.org account to sync across devices.",
            ),
        ),
    };

    let body = match step {
        FirstRunStep::Library => render_step_library(host, theme, cx),
        FirstRunStep::CitationEngine => render_step_citation_engine(host, theme, cx),
        FirstRunStep::Connectors => render_step_connectors(host, theme, cx),
        FirstRunStep::Ai => render_step_ai(host, theme, cx),
        FirstRunStep::Sync => render_step_sync(host, theme, cx),
    };

    let footer = render_footer(host, step, theme, cx);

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
                .debug_selector(|| "first-run-card".to_owned())
                .track_focus(&host.dialog_focus_handle)
                .tab_group()
                .role(Role::Dialog)
                .aria_label(heading)
                .on_key_down(cx.listener(OverlayHostView::on_dialog_key_down))
                .flex()
                .flex_col()
                .gap(px(14.))
                .w_full()
                .max_w(px(crate::grow(theme.scale, 580.)))
                .max_h_full()
                .overflow_y_scroll()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(7.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .debug_selector(|| "first-run-badge".to_owned())
                                        .rounded_full()
                                        .bg(theme.primary_soft)
                                        .border_1()
                                        .border_color(theme.primary_line)
                                        .px(px(8.))
                                        .py(px(2.))
                                        .text_size(px(10. * theme.scale))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.primary_deep)
                                        .child("FIRST-RUN SETUP"),
                                )
                                .child(
                                    div()
                                        .text_size(px(11. * theme.scale))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.muted_foreground)
                                        .child(format!("Step {} of 5", step.number())),
                                ),
                        )
                        .child(render_stepper(step, library_ready, theme, cx))
                        .child(
                            div()
                                .pt(px(2.))
                                .text_size(px(21. * theme.scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .child(heading),
                        )
                        .child(
                            div()
                                .text_size(px(12.5 * theme.scale))
                                .line_height(px(18. * theme.scale))
                                .text_color(theme.muted_foreground)
                                .child(subtitle),
                        ),
                )
                .child(body)
                .child(footer),
        )
        .into_any_element()
}

fn render_step_library(
    host: &OverlayHostView,
    theme: &ThemeTokens,
    cx: &mut Context<OverlayHostView>,
) -> Div {
    let is_demo = host.state.read(cx).is_demo;
    let zotero = first_run::zotero_folder();
    let zotero_found = zotero.is_some();
    let (import_badge, import_desc) = match zotero.as_deref() {
        Some(dir) => (
            SharedString::from("Zotero Found"),
            SharedString::from(format!("Import items, collections, and PDFs from {dir}.")),
        ),
        None => (
            SharedString::from("Choose Folder"),
            SharedString::from(
                "Import items, collections, and PDFs from a Zotero data folder.",
            ),
        ),
    };

    let create_card = start_card(
        "first-run-create",
        "file-plus",
        SharedString::from("Create a New Library"),
        SharedString::from(
            "Start empty in your documents folder. Nothing existing is overwritten.",
        ),
        SharedString::from("Fresh Start"),
        theme,
    )
    .on_click(cx.listener(|this, _, _, cx| {
        this.first_run_create_library(cx);
    }));

    let open_card = start_card(
        "first-run-open-existing",
        "folder-open",
        SharedString::from("Open an Existing Zinc Library…"),
        SharedString::from(
            "Choose an existing Zinc library file. A backup copy is kept beside it.",
        ),
        SharedString::from("Existing Library"),
        theme,
    )
    .on_click(cx.listener(|this, _, _, cx| {
        this.browse_first_run_library_file(cx);
    }));

    let import_zotero_card = start_card(
        "first-run-import",
        "download",
        SharedString::from("Import from Zotero…"),
        import_desc,
        import_badge,
        theme,
    )
    .on_click(cx.listener(move |this, _, _, cx| {
        if zotero_found {
            this.first_run_import_detected_zotero(cx);
        } else {
            this.browse_first_run_zotero(cx);
        }
    }));

    let import_other_card = start_card(
        "first-run-import-other",
        "upload",
        SharedString::from("Import from EndNote, Mendeley, Citavi, Papers 3, or BibTeX / RIS…"),
        SharedString::from(
            "Creates a new library and auto-imports .enl, .enlx, .sqlite, .ctv6, .papers3, .bib, .ris, .enw, or .csv.",
        ),
        SharedString::from("15 Formats"),
        theme,
    )
    .on_click(cx.listener(|this, _, _, cx| {
        this.browse_first_run_other_import(cx);
    }));

    let demo_card = start_card(
        "first-run-demo",
        "sparkles",
        SharedString::from("Explore the Demo Library"),
        SharedString::from(
            "Try sample papers, notes, and PDF annotations without creating a library on disk.",
        ),
        SharedString::from(if is_demo { "Active" } else { "Quick Start" }),
        theme,
    )
    .on_click(cx.listener(|this, _, _, cx| {
        let _ = this.state.update(cx, |st, cx| st.open_first_run_demo(cx));
    }));

    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .w_full()
        .child(create_card)
        .child(open_card)
        .child(import_zotero_card)
        .child(import_other_card)
        .child(demo_card)
}

fn render_step_citation_engine(
    host: &OverlayHostView,
    theme: &ThemeTokens,
    cx: &mut Context<OverlayHostView>,
) -> Div {
    let (active_engine, citeproc_status, installing, install_error) = {
        let st = host.state.read(cx);
        (
            st.cite_engine,
            st.citeproc_js_status(),
            st.citeproc_js_installing,
            st.citeproc_js_error.clone(),
        )
    };
    let citeproc_installed = citeproc_status.installed;
    // Some computers have no citeproc-js build to download. The browser edition loads its own.
    let no_download = !cfg!(target_arch = "wasm32")
        && !citeproc_installed
        && !zn_ui_state::citeproc_js_download_available();
    #[cfg(not(target_arch = "wasm32"))]
    let citeproc_removable = citeproc_status.source == CiteprocJsSource::UserVendor;
    let citeproc_badge: (SharedString, PillTone) = if installing {
        (SharedString::from("Downloading…"), PillTone::Warning)
    } else if citeproc_installed {
        let ver = citeproc_status
            .version
            .as_deref()
            .map(|v| format!("Installed · {v}"))
            .unwrap_or_else(|| "Installed".to_owned());
        (SharedString::from(ver), PillTone::Success)
    } else if no_download {
        (SharedString::from("Not available"), PillTone::Neutral)
    } else {
        (
            SharedString::from("Optional Download (~195 KB)"),
            PillTone::Neutral,
        )
    };

    let engine_card = |id: &'static str,
                       icon_name: &'static str,
                       title: &'static str,
                       badge_text: SharedString,
                       badge_tone: PillTone,
                       desc: &'static str,
                       selected: bool,
                       enabled: bool,
                       engine: CiteEngine,
                       extra_row: Option<Div>| {
        let border = if selected {
            theme.primary
        } else {
            theme.border
        };
        let bg = if selected {
            theme.primary_soft
        } else {
            theme.popover
        };
        let hover_bg = if selected {
            theme.primary_soft
        } else {
            with_alpha(theme.foreground, 0.035)
        };
        let mut card = div()
            .id(id)
            .debug_selector(move || id.to_owned())
            .flex()
            .flex_col()
            .gap(px(8.))
            .rounded(px(theme.radius_lg))
            .border_1()
            .border_color(border)
            .bg(bg)
            .p(px(12.))
            .when(enabled, |d| {
                d.cursor_pointer()
                    .hover(move |s| s.bg(hover_bg).border_color(theme.primary_line))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.state
                            .update(cx, |st, cx| st.set_cite_engine(engine, cx));
                    }))
            })
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex()
                            .size(px(34.))
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .rounded(px(theme.radius_md))
                            .bg(if selected {
                                theme.primary_tint
                            } else {
                                theme.muted
                            })
                            .child(icon(
                                icon_name,
                                16.,
                                if selected {
                                    theme.primary_deep
                                } else {
                                    theme.muted_foreground
                                },
                            )),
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
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .text_size(px(13. * theme.scale))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.foreground)
                                            .child(title),
                                    )
                                    .child(status_pill(badge_text, badge_tone, theme)),
                            )
                            .child(
                                div()
                                    .text_size(px(12. * theme.scale))
                                    .line_height(px(16. * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child(desc),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .size(px(18.))
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .border_1()
                            .border_color(if selected { theme.primary } else { theme.border })
                            .bg(if selected {
                                theme.primary
                            } else {
                                theme.background
                            })
                            .when(selected, |d| {
                                d.child(icon("check", 11., theme.primary_foreground))
                            }),
                    ),
            );
        if let Some(extra) = extra_row {
            card = card.child(extra);
        }
        card
    };

    // Inline Download / Remove controls for optional citeproc-js on desktop.
    let mut citeproc_controls = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(8.))
        .pl(px(44.));
    #[cfg(not(target_arch = "wasm32"))]
    {
        if !citeproc_installed && !no_download {
            let dl_label = if installing {
                "Downloading citeproc-js…"
            } else {
                "Download & enable citeproc-js"
            };
            citeproc_controls = citeproc_controls.child(
                button(
                    "first-run-citeproc-download",
                    dl_label,
                    Some("download"),
                    ButtonVariant::Outline,
                    26.,
                    theme,
                )
                .debug_selector(|| "first-run-citeproc-download".to_owned())
                .when(installing, |d| d.opacity(0.55))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !installing {
                        this.state
                            .update(cx, |st, cx| st.install_optional_citeproc_js(true, cx));
                    }
                })),
            );
        } else if citeproc_removable {
            citeproc_controls = citeproc_controls.child(
                button(
                    "first-run-citeproc-remove",
                    "Remove",
                    Some("trash-2"),
                    ButtonVariant::Outline,
                    26.,
                    theme,
                )
                .debug_selector(|| "first-run-citeproc-remove".to_owned())
                .when(installing, |d| d.opacity(0.55))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !installing {
                        this.state
                            .update(cx, |st, cx| st.remove_optional_citeproc_js(cx));
                    }
                })),
            );
        }
    }
    if let Some(err) = install_error {
        citeproc_controls = citeproc_controls.child(
            div()
                .text_size(px(11. * theme.scale))
                .text_color(theme.destructive)
                .child(err),
        );
    }

    let citeproc_extra = if !cfg!(target_arch = "wasm32") && !no_download {
        Some(citeproc_controls)
    } else {
        None
    };

    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .w_full()
        .child(engine_card(
            "first-run-engine-citeproc-rs",
            "zap",
            "citeproc-rs (Recommended)",
            SharedString::from("Built-in · Fast · Default"),
            PillTone::Primary,
            "Native Rust CSL processor — up to 40× faster than Zotero's JS engine, 97.8% identical across 2,867 official styles, and works offline in every word processor.",
            active_engine == CiteEngine::CiteprocRs,
            true,
            CiteEngine::CiteprocRs,
            None,
        ))
        .child(engine_card(
            "first-run-engine-citeproc-js",
            "book-open",
            "Zotero's Formatter (citeproc-js)",
            citeproc_badge.0,
            citeproc_badge.1,
            if no_download {
                "There is no citeproc-js download for this type of computer yet. Zinc uses its built-in formatter."
            } else {
                "Optional official citeproc-js engine for 100% byte-for-byte parity with Zotero's quirks. Downloaded on demand into your user folder — never bundled."
            },
            active_engine == CiteEngine::Citeproc,
            citeproc_installed,
            CiteEngine::Citeproc,
            citeproc_extra,
        ))
        .child(engine_card(
            "first-run-engine-hayagriva",
            "sparkles",
            "Quick Preview (Hayagriva)",
            SharedString::from("Built-in · Instant"),
            PillTone::Neutral,
            "Ultra-fast built-in Rust preview formatter for browsing styles in the app. Word and LibreOffice documents continue using citeproc-rs.",
            active_engine == CiteEngine::Hayagriva,
            true,
            CiteEngine::Hayagriva,
            None,
        ))
}

fn connector_card(
    id: &'static str,
    icon_name: &'static str,
    title: &'static str,
    badge_text: impl Into<SharedString>,
    badge_tone: PillTone,
    desc: impl Into<SharedString>,
    actions: Option<Div>,
    theme: &ThemeTokens,
) -> Stateful<Div> {
    let mut card = div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .flex()
        .flex_col()
        .gap(px(8.))
        .rounded(px(theme.radius_lg))
        .border_1()
        .border_color(theme.border)
        .bg(theme.popover)
        .p(px(12.))
        .child(
            div()
                .flex()
                .items_start()
                .gap(px(10.))
                .child(
                    div()
                        .flex()
                        .size(px(34.))
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .rounded(px(theme.radius_md))
                        .bg(theme.primary_soft)
                        .border_1()
                        .border_color(theme.primary_line)
                        .child(icon(icon_name, 16., theme.primary_deep)),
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
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .text_size(px(13. * theme.scale))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.foreground)
                                        .child(title),
                                )
                                .child(status_pill(badge_text, badge_tone, theme)),
                        )
                        .child(
                            div()
                                .text_size(px(12. * theme.scale))
                                .line_height(px(16. * theme.scale))
                                .text_color(theme.muted_foreground)
                                .child(desc.into()),
                        ),
                ),
        );
    if let Some(act) = actions {
        card = card.child(act);
    }
    card
}

fn render_step_connectors(
    host: &OverlayHostView,
    theme: &ThemeTokens,
    cx: &mut Context<OverlayHostView>,
) -> Div {
    #[cfg_attr(target_arch = "wasm32", allow(unused_variables))]
    let (int_status, busy, zotero_port, wp_port) = {
        let st = host.state.read(cx);
        (
            st.integrations_status.clone(),
            st.integrations_busy.clone(),
            st.service_status.zotero_port_state,
            st.service_status.word_processor_port_state,
        )
    };
    let any_busy = busy.is_some();
    #[cfg(not(target_arch = "wasm32"))]
    let busy_chrome = busy.as_deref() == Some("chrome");
    let busy_word = busy.as_deref() == Some("word");

    // 1. Web Browser Connector
    let (browser_badge, browser_tone): (SharedString, PillTone) = if cfg!(target_arch = "wasm32") {
        (SharedString::from("Desktop App"), PillTone::Neutral)
    } else if int_status.chrome.host_installed {
        (SharedString::from("Helper Installed"), PillTone::Success)
    } else if zotero_port == ZoteroPortState::Active {
        (SharedString::from("Port :23119 Active"), PillTone::Primary)
    } else if int_status.chrome.available {
        (SharedString::from("Ready to Install"), PillTone::Warning)
    } else {
        (SharedString::from("Extension Ready"), PillTone::Neutral)
    };

    let mut browser_actions = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(8.))
        .pl(px(44.));
    #[cfg(not(target_arch = "wasm32"))]
    {
        if int_status.chrome.available {
            let label = if busy_chrome {
                "Installing…"
            } else if int_status.chrome.host_installed {
                "Reinstall Browser Helper"
            } else {
                "Install Browser Helper"
            };
            let variant = if int_status.chrome.host_installed {
                ButtonVariant::Outline
            } else {
                ButtonVariant::Primary
            };
            browser_actions = browser_actions.child(
                button(
                    "first-run-install-browser",
                    label,
                    Some("download"),
                    variant,
                    26.,
                    theme,
                )
                .debug_selector(|| "first-run-install-browser".to_owned())
                .when(any_busy, |d| d.opacity(0.55))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !any_busy {
                        this.state
                            .update(cx, |st, cx| st.run_browser_connector_action(true, cx));
                    }
                })),
            );
        }
    }
    browser_actions = browser_actions.child(
        button(
            "first-run-get-extension",
            "Get Zinc Extension",
            Some("external-link"),
            ButtonVariant::Outline,
            26.,
            theme,
        )
        .debug_selector(|| "first-run-get-extension".to_owned())
        .on_click(cx.listener(|this, _, _, cx| {
            this.state.update(cx, |st, cx| st.get_browser_extension(cx));
        })),
    );

    // 2. Microsoft Word
    let (word_badge, word_tone, word_desc, word_actions): (
        SharedString,
        PillTone,
        SharedString,
        Option<Div>,
    ) = if cfg!(target_os = "windows") {
        let (b, t) = if int_status.word.installed {
            (SharedString::from("Installed"), PillTone::Success)
        } else if int_status.word.word_running {
            (SharedString::from("Close Word First"), PillTone::Warning)
        } else if int_status.word.available {
            (SharedString::from("Ready to Install"), PillTone::Primary)
        } else {
            (SharedString::from("Not Installed"), PillTone::Neutral)
        };
        let can_click = !any_busy && int_status.word.available && !int_status.word.word_running;
        let label = if busy_word {
            "Installing…"
        } else if int_status.word.installed {
            "Reinstall Word Add-in"
        } else {
            "Install Microsoft Word Add-in"
        };
        let row = div().flex().items_center().gap(px(8.)).pl(px(44.)).child(
            button(
                "first-run-install-word",
                label,
                Some("download"),
                if int_status.word.installed {
                    ButtonVariant::Outline
                } else {
                    ButtonVariant::Primary
                },
                26.,
                theme,
            )
            .debug_selector(|| "first-run-install-word".to_owned())
            .when(!can_click, |d| d.opacity(0.55))
            .on_click(cx.listener(move |this, _, _, cx| {
                if can_click {
                    this.state
                        .update(cx, |st, cx| st.run_word_addin_action(true, cx));
                }
            })),
        );
        (
            b,
            t,
            SharedString::from(
                "Adds a native Zinc tab to Microsoft Word's ribbon for fast, Zotero-compatible citations and bibliographies.",
            ),
            Some(row),
        )
    } else {
        (
            SharedString::from("LibreOffice / Picker"),
            PillTone::Neutral,
            SharedString::from(
                "The native Microsoft Word COM add-in is Windows-only. On macOS & Linux, cite directly in LibreOffice/WordCraft or via the Floating Citation Picker.",
            ),
            None,
        )
    };

    // 3. LibreOffice Writer & WordCraft
    let (lo_badge, lo_tone): (SharedString, PillTone) = match wp_port {
        ZoteroPortState::Active => (SharedString::from("Active on :23116"), PillTone::Success),
        ZoteroPortState::BusyByOther => (
            SharedString::from("Port :23116 in use by Zotero"),
            PillTone::Warning,
        ),
        ZoteroPortState::Disabled => (SharedString::from("Disabled"), PillTone::Neutral),
        ZoteroPortState::Offline => (SharedString::from("Ready on :23116"), PillTone::Primary),
    };

    // 4. Right-Edge Citation Sidebar & Universal Citation Picker (Word, LibreOffice, Google Docs, LaTeX, Markdown, Notepad)
    let (picker_hotkey, edge_tab_enabled) = {
        let st = host.state.read(cx);
        let hk = if st.universal_picker_hotkey.trim().is_empty() {
            if zn_ui_theme::tokens::is_macos_platform() {
                "Cmd+Shift+Y".to_owned()
            } else {
                "Ctrl+Alt+K".to_owned()
            }
        } else {
            st.universal_picker_hotkey.clone()
        };
        (hk, st.universal_picker_edge_tab_enabled)
    };
    let (edge_badge, edge_tone): (SharedString, PillTone) = if edge_tab_enabled {
        (SharedString::from("Sidebar Enabled"), PillTone::Success)
    } else {
        (SharedString::from(picker_hotkey.clone()), PillTone::Primary)
    };
    let mut universal_actions = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(8.))
        .pl(px(44.));
    #[cfg(not(target_arch = "wasm32"))]
    {
        let next_enabled = !edge_tab_enabled;
        universal_actions = universal_actions.child(
            button(
                "first-run-toggle-edge-sidebar",
                if edge_tab_enabled {
                    "Hide Citation Manager Sidebar"
                } else {
                    "Enable Citation Manager Sidebar"
                },
                Some("panel-right"),
                if edge_tab_enabled {
                    ButtonVariant::Outline
                } else {
                    ButtonVariant::Primary
                },
                26.,
                theme,
            )
            .debug_selector(|| "first-run-toggle-edge-sidebar".to_owned())
            .on_click(cx.listener(move |this, _, _, cx| {
                this.state.update(cx, |st, cx| {
                    st.set_universal_picker_edge_tab_enabled(next_enabled, cx);
                });
            })),
        );
    }
    #[cfg(target_arch = "wasm32")]
    {
        universal_actions = universal_actions.child(
            button(
                "first-run-download-citation-manager",
                "Download Citation Manager",
                Some("download"),
                ButtonVariant::Primary,
                26.,
                theme,
            )
            .debug_selector(|| "first-run-download-citation-manager".to_owned())
            .on_click(move |_, _, cx| {
                cx.open_url(ZINC_RELEASES_URL);
            }),
        );
    }


    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .w_full()
        .child(connector_card(
            "first-run-connector-browser",
            "globe",
            "Web Browser Connector (Chrome, Edge & Firefox)",
            browser_badge,
            browser_tone,
            "Save papers, webpages, and PDFs into your Zinc library in one click. Works with Zinc Desktop, Background Host, or Web-only Browser Library.",
            Some(browser_actions),
            theme,
        ))
        .child(connector_card(
            "first-run-connector-universal",
            "panel-right",
            "Zinc Citation Manager (Sidebar & Quick Search)",
            edge_badge,
            edge_tone,
            format!(
                "Pin the right-edge Citation Manager sidebar or press {picker_hotkey} anywhere to insert and refresh citations in Word, LibreOffice, Google Docs, Word for the Web, Notepad, LaTeX, or Markdown."
            ),
            Some(universal_actions),
            theme,
        ))
        .child(connector_card(
            "first-run-connector-word",
            "file-text",
            "Microsoft Word",
            word_badge,
            word_tone,
            word_desc,
            word_actions,
            theme,
        ))
        .child(connector_card(
            "first-run-connector-libreoffice",
            "file-pen",
            "LibreOffice Writer & WordCraft",
            lo_badge,
            lo_tone,
            "Connects automatically over port 23116 with the official Zotero LibreOffice plugin and WordCraft — or scan .docx/.odt files directly with Watch-on-Save.",
            None,
            theme,
        ))
}

/// Step 4: turn AI Chat on or off, and add the tools for other assistants.
fn render_step_ai(
    host: &OverlayHostView,
    theme: &ThemeTokens,
    cx: &mut Context<OverlayHostView>,
) -> Div {
    #[cfg_attr(target_arch = "wasm32", allow(unused_variables))]
    let (chat_on, any_busy, terminal, skill) = {
        let st = host.state.read(cx);
        (
            st.ai_chat.enabled,
            st.integrations_busy.is_some(),
            st.terminal_command,
            st.ai_skill,
        )
    };

    #[cfg(target_arch = "wasm32")]
    let (chat_badge, chat_tone, chat_actions) = ("Desktop App", PillTone::Neutral, None);
    #[cfg(not(target_arch = "wasm32"))]
    let (chat_badge, chat_tone, chat_actions) = {
        let (badge, tone, label, variant) = if chat_on {
            ("On", PillTone::Success, "Turn Off AI Chat", ButtonVariant::Outline)
        } else {
            ("Off", PillTone::Neutral, "Turn On AI Chat", ButtonVariant::Primary)
        };
        let toggle = button(
            "first-run-ai-chat",
            label,
            Some("message-square-sparkle"),
            variant,
            26.,
            theme,
        )
        .debug_selector(|| "first-run-ai-chat".to_owned())
        .on_click(cx.listener(move |this, _, _, cx| {
            this.state
                .update(cx, |st, cx| st.set_ai_chat_enabled(!chat_on, cx));
        }));
        (badge, tone, Some(div().flex().pl(px(44.)).child(toggle)))
    };

    // Other AI assistants, and the same tools in a terminal
    #[cfg(target_arch = "wasm32")]
    let ai_actions: Option<Div> = None;
    #[cfg(not(target_arch = "wasm32"))]
    let ai_actions =
        (terminal != TerminalCommand::Unavailable || skill != AiSkill::Unavailable).then(|| {
            let mut row = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .pl(px(44.));
            if terminal != TerminalCommand::Unavailable {
                let on = terminal == TerminalCommand::On;
                row = row.child(
                    button(
                        "first-run-terminal-command",
                        if on {
                            "Remove the zinc Command"
                        } else {
                            "Add the zinc Command"
                        },
                        Some("terminal"),
                        ButtonVariant::Outline,
                        26.,
                        theme,
                    )
                    .debug_selector(|| "first-run-terminal-command".to_owned())
                    .when(any_busy, |d| d.opacity(0.55))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.state
                            .update(cx, |st, cx| st.set_terminal_command(!on, cx));
                    })),
                );
            }
            if skill != AiSkill::Unavailable {
                let on = skill == AiSkill::On;
                row = row.child(
                    button(
                        "first-run-ai-skill",
                        if on {
                            "Remove AI Skill"
                        } else {
                            "Add AI Skill"
                        },
                        Some("sparkles"),
                        ButtonVariant::Outline,
                        26.,
                        theme,
                    )
                    .debug_selector(|| "first-run-ai-skill".to_owned())
                    .when(any_busy, |d| d.opacity(0.55))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.state.update(cx, |st, cx| st.set_ai_skill(!on, cx));
                    })),
                );
            }
            row
        });
    let (ai_badge, ai_tone) = match (terminal == TerminalCommand::On, skill == AiSkill::On) {
        (true, true) => ("Command & Skill Added", PillTone::Success),
        (true, false) => ("Command Added", PillTone::Success),
        (false, true) => ("Skill Added", PillTone::Success),
        (false, false) => ("Optional", PillTone::Neutral),
    };

    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .w_full()
        .child(connector_card(
            "first-run-connector-ai-chat",
            "message-square-sparkle",
            "AI Chat",
            chat_badge,
            chat_tone,
            "Ask about your papers in a sidebar, with links to the exact lines. It uses Claude Code, Codex or Antigravity with the sign-in you already have. The text of the papers and notes you choose goes to that provider, and changes to your library need your approval. You can turn it on or off later in Settings > Integrations.",
            chat_actions,
            theme,
        ))
        .child(connector_card(
            "first-run-connector-ai",
            "terminal",
            "AI Assistants & Command Line",
            ai_badge,
            ai_tone,
            "Let Claude, ChatGPT or another assistant work with your library in Settings > Integrations > AI Tools. You can also add the zinc command for a terminal, or add a skill that teaches assistants how to use it.",
            ai_actions,
            theme,
        ))
}

fn render_step_sync(
    host: &OverlayHostView,
    theme: &ThemeTokens,
    cx: &mut Context<OverlayHostView>,
) -> Div {
    let (zotero_user, oauth_listening) = {
        let st = host.state.read(cx);
        (
            st.service_status.zotero_username.clone(),
            st.oauth_callback_url.is_some(),
        )
    };
    let zotero_folder_found = first_run::zotero_folder().is_some();
    let has_key_input = !host.dialog_input.read(cx).text().trim().is_empty();

    let (sync_badge, sync_tone): (SharedString, PillTone) = match zotero_user.as_deref() {
        Some(user) => (
            SharedString::from(format!("Connected as {user}")),
            PillTone::Success,
        ),
        None => (SharedString::from("Optional"), PillTone::Neutral),
    };

    let mut zotero_body = div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .pl(px(44.));

    if zotero_user.is_none() {
        zotero_body = zotero_body
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        button(
                            "first-run-zotero-oauth",
                            if oauth_listening {
                                "Waiting for Browser…"
                            } else {
                                "Sign in via Browser (OAuth)"
                            },
                            Some("external-link"),
                            ButtonVariant::Primary,
                            26.,
                            theme,
                        )
                        .debug_selector(|| "first-run-zotero-oauth".to_owned())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.zotero_oauth_started = true;
                            this.state.update(cx, |st, cx| {
                                st.start_zotero_oauth(cx);
                            });
                            cx.notify();
                        })),
                    )
                    .child(
                        button(
                            "first-run-zotero-keys",
                            "Create API Key",
                            Some("key"),
                            ButtonVariant::Outline,
                            26.,
                            theme,
                        )
                        .debug_selector(|| "first-run-zotero-keys".to_owned())
                        .on_click(cx.listener(|this, _, _, cx| {
                            let _ = open_browser_url(ZOTERO_KEYS_URL, cx);
                            this.state.update(cx, |st, cx| {
                                st.toast(
                                    "Opened Zotero API keys page",
                                    Some(ZOTERO_KEYS_URL.to_owned()),
                                    ToastKind::Info,
                                    cx,
                                );
                            });
                        })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .w_full()
                    .child(div().flex_1().min_w_0().child(host.dialog_input.clone()))
                    .child(
                        button(
                            "first-run-zotero-connect",
                            "Connect",
                            Some("check"),
                            if has_key_input {
                                ButtonVariant::Primary
                            } else {
                                ButtonVariant::Outline
                            },
                            28.,
                            theme,
                        )
                        .debug_selector(|| "first-run-zotero-connect".to_owned())
                        .when(!has_key_input, |d| d.opacity(0.6))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.submit_first_run_zotero_key(cx);
                        })),
                    ),
            );
    }

    let local_desc = if zotero_folder_found {
        "Keep your library, PDFs, and notes strictly on this device. A local Zotero data folder was also detected — you can enable two-way local sync or WebDAV anytime in Settings → Sync."
    } else {
        "Keep your library, PDFs, and notes strictly on this device. You can enable Zotero Cloud, Local Zotero sync, or WebDAV anytime in Settings → Sync."
    };

    div()
        .flex()
        .flex_col()
        .gap(px(10.))
        .w_full()
        .child(connector_card(
            "first-run-sync-zotero",
            "cloud",
            "Zotero.org Cloud Sync",
            sync_badge,
            sync_tone,
            "Sync items, collections, tags, notes, and PDF annotations with your Zotero.org account.",
            Some(zotero_body),
            theme,
        ))
        .child(connector_card(
            "first-run-sync-local",
            "hard-drive",
            "Stay 100% Local",
            "Private · Offline",
            PillTone::Primary,
            local_desc,
            None,
            theme,
        ))
}

fn render_footer(
    host: &OverlayHostView,
    step: FirstRunStep,
    theme: &ThemeTokens,
    cx: &mut Context<OverlayHostView>,
) -> Div {
    match step {
        FirstRunStep::Library => div()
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
        FirstRunStep::CitationEngine => div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .pt(px(2.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        button(
                            "first-run-back",
                            "Back",
                            Some("arrow-left"),
                            ButtonVariant::Ghost,
                            30.,
                            theme,
                        )
                        .debug_selector(|| "first-run-back".to_owned())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.go_to_first_run_step(FirstRunStep::Library, cx);
                        })),
                    )
                    .child(
                        button(
                            "first-run-skip",
                            "Skip & open library",
                            None,
                            ButtonVariant::Ghost,
                            30.,
                            theme,
                        )
                        .debug_selector(|| "first-run-skip".to_owned())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.finish_first_run_wizard(cx);
                        })),
                    ),
            )
            .child(
                button(
                    "first-run-next",
                    "Next: Connectors",
                    Some("arrow-right"),
                    ButtonVariant::Primary,
                    30.,
                    theme,
                )
                .debug_selector(|| "first-run-next".to_owned())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.go_to_first_run_step(FirstRunStep::Connectors, cx);
                })),
            ),
        FirstRunStep::Connectors => div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .pt(px(2.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        button(
                            "first-run-back",
                            "Back",
                            Some("arrow-left"),
                            ButtonVariant::Ghost,
                            30.,
                            theme,
                        )
                        .debug_selector(|| "first-run-back".to_owned())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.go_to_first_run_step(FirstRunStep::CitationEngine, cx);
                        })),
                    )
                    .child(
                        button(
                            "first-run-skip",
                            "Skip & open library",
                            None,
                            ButtonVariant::Ghost,
                            30.,
                            theme,
                        )
                        .debug_selector(|| "first-run-skip".to_owned())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.finish_first_run_wizard(cx);
                        })),
                    ),
            )
            .child(
                button(
                    "first-run-next",
                    "Next: AI",
                    Some("arrow-right"),
                    ButtonVariant::Primary,
                    30.,
                    theme,
                )
                .debug_selector(|| "first-run-next".to_owned())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.go_to_first_run_step(FirstRunStep::Ai, cx);
                })),
            ),
        FirstRunStep::Ai => div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .pt(px(2.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        button(
                            "first-run-back",
                            "Back",
                            Some("arrow-left"),
                            ButtonVariant::Ghost,
                            30.,
                            theme,
                        )
                        .debug_selector(|| "first-run-back".to_owned())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.go_to_first_run_step(FirstRunStep::Connectors, cx);
                        })),
                    )
                    .child(
                        button(
                            "first-run-skip",
                            "Skip & open library",
                            None,
                            ButtonVariant::Ghost,
                            30.,
                            theme,
                        )
                        .debug_selector(|| "first-run-skip".to_owned())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.finish_first_run_wizard(cx);
                        })),
                    ),
            )
            .child(
                button(
                    "first-run-next",
                    "Next: Sync & Sign In",
                    Some("arrow-right"),
                    ButtonVariant::Primary,
                    30.,
                    theme,
                )
                .debug_selector(|| "first-run-next".to_owned())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.go_to_first_run_step(FirstRunStep::Sync, cx);
                })),
            ),
        FirstRunStep::Sync => {
            let summary = host.first_run_library_summary.clone();
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .pt(px(2.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            button(
                                "first-run-back",
                                "Back",
                                Some("arrow-left"),
                                ButtonVariant::Ghost,
                                30.,
                                theme,
                            )
                            .debug_selector(|| "first-run-back".to_owned())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.go_to_first_run_step(FirstRunStep::Ai, cx);
                            })),
                        )
                        .when_some(summary, |d, _| {
                            d.child(
                                div()
                                    .text_size(px(11. * theme.scale))
                                    .text_color(theme.muted_foreground)
                                    .child("Library ready"),
                            )
                        }),
                )
                .child(
                    button(
                        "first-run-finish",
                        "Finish & Open Library",
                        Some("check"),
                        ButtonVariant::Primary,
                        30.,
                        theme,
                    )
                    .debug_selector(|| "first-run-finish".to_owned())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.finish_first_run_wizard(cx);
                    })),
                )
        }
    }
}

impl OverlayHostView {
    /// Keep the wizard open after Step 1 creates/opens/imports a library and advance to Step 2.
    fn advance_after_library_ready(&mut self, opened_path: String, cx: &mut Context<Self>) {
        self.first_run_library_summary = Some(opened_path);
        self.first_run_step = FirstRunStep::CitationEngine;
        self.last_dialog_tag = Some("first-run".into());
        self.state.update(cx, |st, cx| {
            st.open_dialog = Some(ActiveDialog::FirstRun);
            st.refresh_integrations_status(false, cx);
            cx.notify();
        });
        cx.notify();
    }

    pub(crate) fn go_to_first_run_step(&mut self, step: FirstRunStep, cx: &mut Context<Self>) {
        self.first_run_step = step;
        if matches!(step, FirstRunStep::Connectors | FirstRunStep::Ai) {
            self.state.update(cx, |st, cx| {
                st.refresh_integrations_status(false, cx);
            });
        }
        cx.notify();
    }

    pub(crate) fn finish_first_run_wizard(&mut self, cx: &mut Context<Self>) {
        self.first_run_step = FirstRunStep::Library;
        self.first_run_library_summary = None;
        self.state.update(cx, |st, cx| {
            st.open_dialog = None;
            st.refresh_integrations_status(true, cx);
            cx.notify();
        });
        cx.notify();
    }

    pub(crate) fn first_run_create_library(&mut self, cx: &mut Context<Self>) {
        let res = self
            .state
            .update(cx, |st, cx| st.create_first_run_library(cx));
        if let Ok(opened) = res {
            self.advance_after_library_ready(opened, cx);
        }
    }

    pub(crate) fn first_run_import_detected_zotero(&mut self, cx: &mut Context<Self>) {
        let res = self
            .state
            .update(cx, |st, cx| st.import_zotero_first_run(cx));
        if let Ok(opened) = res {
            self.advance_after_library_ready(opened, cx);
        }
    }

    pub(crate) fn submit_first_run_zotero_key(&mut self, cx: &mut Context<Self>) {
        let api_key = self.dialog_input.read(cx).text().trim().to_owned();
        if api_key.is_empty() {
            self.state.update(cx, |st, cx| {
                st.toast(
                    "Enter your Zotero API key",
                    Some("Create a key at zotero.org/settings/keys and paste it here.".into()),
                    ToastKind::Error,
                    cx,
                );
            });
            return;
        }
        self.dialog_input.update(cx, |inp, cx| inp.set_text("", cx));
        self.state.update(cx, |st, cx| {
            st.connect_zotero_sync_account(api_key, false, cx);
            cx.notify();
        });
    }

    /// "Open an Existing Zinc Library…": pick a library file, then open it and advance to Step 2.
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
                        let res = this
                            .state
                            .update(cx, |st, cx| st.open_first_run_library(&path, cx));
                        if let Ok(opened) = res {
                            this.advance_after_library_ready(opened, cx);
                        }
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
                        let res = this
                            .state
                            .update(cx, |st, cx| st.import_zotero_first_run_from(&dir, cx));
                        if let Ok(opened) = res {
                            this.advance_after_library_ready(opened, cx);
                        }
                    });
                }
            }
        })
        .detach();
    }

    /// "Import from EndNote, Mendeley, Citavi, Papers 3, or BibTeX / RIS…": pick a library or
    /// reference export file, create a fresh Zinc library, auto-import it, and advance to Step 2.
    pub(crate) fn browse_first_run_other_import(&mut self, cx: &mut Context<Self>) {
        let allow_dirs = cx.can_select_mixed_files_and_dirs();
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: allow_dirs,
            multiple: false,
            prompt: Some(
                "Select a reference file or library (.enl, .enlx, .sqlite, .ctv6, .papers3, .bib, .ris, .enw, .csv)".into(),
            ),
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            if let Ok(Ok(Some(paths))) = rx.await {
                if let Some(path) = paths.into_iter().next() {
                    let _ = this.update(cx, |this, cx| {
                        let file = path.to_string_lossy().into_owned();
                        let res = this.state.update(cx, |st, cx| {
                            st.import_reference_file_first_run(&file, cx)
                        });
                        if let Ok(opened) = res {
                            this.advance_after_library_ready(opened, cx);
                        }
                    });
                }
            }
        })
        .detach();
    }
}
