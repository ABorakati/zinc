//! Standalone preview window for ```zinc-ui interactive widgets.
//!
//! Usage:
//!   preview_widgets [all|papers|table|charts|choices] [--dark] [--width 360]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use ely_core::theme::{ActiveTheme as _, Mode, Palette, Radius, TextSize, Theme};
use gpui::{
    App, AppContext as _, Bounds, Context, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Window, WindowBounds, WindowOptions, div, prelude::FluentBuilder as _, rgb, size,
};
use zn_chat_ui::widgets::{WidgetHost, widget};
use zn_chat_ui::{ChatSidebarEvent, CitationKind, CitationPreview, TrustedCitations};

fn apply_zinc_palette(dark: bool, cx: &mut App) {
    let mode = if dark { Mode::Dark } else { Mode::Light };
    let mut p = if dark {
        Palette::dark(false)
    } else {
        Palette::light(false)
    };
    if dark {
        p.bg = rgb(0x16191F).into();
        p.surface = rgb(0x1E232C).into();
        p.sunken = rgb(0x12151A).into();
        p.overlay = rgb(0x232934).into();
        p.hover = rgb(0x272F3C).into();
        p.active = rgb(0x2D3645).into();
        p.border = rgb(0x2E3543).into();
        p.border_strong = rgb(0x3B4456).into();
        p.fg = rgb(0xE8ECF2).into();
        p.fg_muted = rgb(0x9BA4B5).into();
        p.fg_subtle = rgb(0x8B95A7).into();
        p.accent = rgb(0x5B93EC).into();
        p.accent_hover = rgb(0xA9C4F0).into();
        p.on_accent = rgb(0x0E1624).into();
        p.focus = rgb(0x5B93EC).into();
        p.link = rgb(0x5B93EC).into();
        p.success = rgb(0x74D498).into();
        p.warning = rgb(0xE8C76A).into();
        p.danger = rgb(0xE56B60).into();
        p.success_subtle = rgb(0x1B3B28).into();
        p.warning_subtle = rgb(0x3D3219).into();
    } else {
        p.bg = rgb(0xFFFFFF).into();
        p.surface = rgb(0xFFFFFF).into();
        p.sunken = rgb(0xF3F5F8).into();
        p.overlay = rgb(0xFFFFFF).into();
        p.hover = rgb(0xF1F4F9).into();
        p.active = rgb(0xE8EDF5).into();
        p.border = rgb(0xE2E6ED).into();
        p.border_strong = rgb(0xC9D1DE).into();
        p.fg = rgb(0x1A1F29).into();
        p.fg_muted = rgb(0x5B6475).into();
        p.fg_subtle = rgb(0x636C7E).into();
        p.accent = rgb(0x2F6FDC).into();
        p.accent_hover = rgb(0x1D467F).into();
        p.on_accent = rgb(0xFFFFFF).into();
        p.focus = rgb(0x2F6FDC).into();
        p.link = rgb(0x2F6FDC).into();
        p.success = rgb(0x1F6B3B).into();
        p.warning = rgb(0x805B10).into();
        p.danger = rgb(0xC6352E).into();
        p.success_subtle = rgb(0xE7F6EC).into();
        p.warning_subtle = rgb(0xFAF2D8).into();
    }
    Theme::set_palette(mode, Some(p), cx);
    Theme::set_mode_now(mode, cx);
}

const SAMPLE_PAPERS: &str = r#"{
    "type": "papers",
    "title": "Key pathology studies",
    "items": [
        {"key": "SY002ED3", "note": "1,240 whole-slide images; transformer achieves 0.94 AUC."},
        {"cite": "cite:OTHR9999#p=7", "note": "External cohort across three hospitals; checks staining shift."},
        {"key": "UNTR0000", "note": "Untrusted key that must be left out."}
    ]
}"#;

const SAMPLE_TABLE: &str = r#"{
    "type": "table",
    "title": "Model comparison across cohorts",
    "columns": ["Model", "Patients", "AUC", "Kappa", "Source"],
    "rows": [
        ["ViT-Large", "1,240", "94.2%", 0.91, "[Table 2](cite:SY002ED3#tbl=2)"],
        ["ResNet-50", 1240, "88.5%", 0.82, "[Table 2](cite:SY002ED3#tbl=2)"],
        ["ConvNeXt", 620, "91.8%", 0.87, "[p. 7](cite:OTHR9999#p=7)"],
        ["Swin-Base", 620, "92.4%", 0.89, "[p. 7](cite:OTHR9999#p=7)"],
        ["DenseNet", 410, "85.1%", 0.78, "[p. 4](cite:VASW2017#p=4)"],
        ["EfficientNet", 410, "87.9%", 0.81, "[p. 4](cite:VASW2017#p=4)"],
        ["PathFormer", 950, "93.1%", 0.90, "[Table 2](cite:SY002ED3#tbl=2)"],
        ["Baseline CNN", 200, "79.4%", 0.71, "[p. 4](cite:VASW2017#p=4)"]
    ]
}"#;

const SAMPLE_BAR_CHART: &str = r#"{
    "type": "chart",
    "kind": "bar",
    "title": "Validation AUC by model",
    "unit": "%",
    "xLabel": "Architecture",
    "yLabel": "AUC",
    "labels": ["ViT-Large", "Swin-Base", "ConvNeXt", "ResNet-50"],
    "series": [
        {"name": "Internal", "values": [94.2, 92.4, 91.8, 88.5]},
        {"name": "External", "values": [91.5, 90.1, 89.0, 84.2]}
    ]
}"#;

const SAMPLE_LINE_CHART: &str = r#"{
    "type": "chart",
    "kind": "line",
    "title": "Publications by year",
    "unit": "papers",
    "labels": ["2021", "2022", "2023", "2024", "2025", "2026"],
    "series": [
        {"name": "Transformers", "values": [4, 11, 24, 41, 58, 72]},
        {"name": "CNNs", "values": [38, 42, 39, 34, 28, 22]}
    ]
}"#;

const SAMPLE_PIE_CHART: &str = r#"{
    "type": "chart",
    "kind": "pie",
    "title": "Study designs in scope",
    "unit": "papers",
    "slices": [
        {"label": "Retrospective cohort", "value": 18},
        {"label": "Prospective trial", "value": 7},
        {"label": "External validation", "value": 9},
        {"label": "Case series", "value": 4}
    ]
}"#;

const SAMPLE_SCATTER_CHART: &str = r#"{
    "type": "chart",
    "kind": "scatter",
    "title": "Cohort size vs. validation AUC",
    "xLabel": "Patients",
    "yLabel": "AUC",
    "unit": "%",
    "series": [
        {"name": "Transformers", "points": [[200, 86.0], [450, 90.4], [620, 92.4], [1240, 94.2]]},
        {"name": "CNNs", "points": [[200, 79.4], [410, 85.1], [620, 87.2], [1240, 88.5]]}
    ]
}"#;

const SAMPLE_CHOICES_SINGLE: &str = r#"{
    "type": "choices",
    "question": "Which follow-up analysis would help most?",
    "multiple": false,
    "options": [
        {"label": "Compare external validation cohorts", "detail": "Staining protocols and hospital sites"},
        {"label": "Check inter-pathologist agreement", "detail": "Weighted kappa and confidence intervals"},
        {"label": "List study limitations"}
    ]
}"#;

const SAMPLE_CHOICES_MULTI: &str = r#"{
    "type": "choices",
    "question": "Which fields should be included in the summary table?",
    "multiple": true,
    "options": [
        "Sample size",
        "Scanner vendor",
        "Staining normalization",
        "Confidence intervals"
    ]
}"#;

fn build_host(last_event: Arc<Mutex<String>>, draft_reply: Arc<Mutex<String>>) -> WidgetHost {
    let mut previews = BTreeMap::new();
    previews.insert(
        "cite:SY002ED3".to_owned(),
        CitationPreview {
            kind: CitationKind::Paper,
            short_label: "Chen 2026".to_owned(),
            paper_title: "Automated grading of histopathological slides using transformers"
                .to_owned(),
            section: Some("Chen D, Das M, 2026".to_owned()),
            page_label: None,
            quote: None,
        },
    );
    previews.insert(
        "cite:SY002ED3#tbl=2".to_owned(),
        CitationPreview {
            kind: CitationKind::Table,
            short_label: "Table 2".to_owned(),
            paper_title: "Automated grading of histopathological slides using transformers"
                .to_owned(),
            section: Some("Results".to_owned()),
            page_label: Some("p. 5".to_owned()),
            quote: Some("ViT-Large reached 94.2% AUC (kappa 0.91) on 1,240 slides.".to_owned()),
        },
    );
    previews.insert(
        "cite:OTHR9999".to_owned(),
        CitationPreview {
            kind: CitationKind::Paper,
            short_label: "Patel 2025".to_owned(),
            paper_title: "External cohort validation of digital pathology models".to_owned(),
            section: Some("Patel R, Kim S, 2025".to_owned()),
            page_label: None,
            quote: None,
        },
    );
    previews.insert(
        "cite:OTHR9999#p=7".to_owned(),
        CitationPreview {
            kind: CitationKind::Page,
            short_label: "Patel 2025, p. 7".to_owned(),
            paper_title: "External cohort validation of digital pathology models".to_owned(),
            section: Some("Discussion".to_owned()),
            page_label: Some("p. 7".to_owned()),
            quote: Some("External staining shifted calibration slightly across sites.".to_owned()),
        },
    );
    previews.insert(
        "cite:VASW2017".to_owned(),
        CitationPreview {
            kind: CitationKind::Paper,
            short_label: "Lee 2024".to_owned(),
            paper_title: "Baseline convolutional networks for whole-slide grading".to_owned(),
            section: Some("Lee H, Ortiz P, 2024".to_owned()),
            page_label: None,
            quote: None,
        },
    );
    previews.insert(
        "cite:VASW2017#p=4".to_owned(),
        CitationPreview {
            kind: CitationKind::Page,
            short_label: "Lee 2024, p. 4".to_owned(),
            paper_title: "Baseline convolutional networks for whole-slide grading".to_owned(),
            section: Some("Results".to_owned()),
            page_label: Some("p. 4".to_owned()),
            quote: None,
        },
    );

    WidgetHost {
        trusted: Arc::new(TrustedCitations::from_keys([
            "SY002ED3", "OTHR9999", "VASW2017",
        ])),
        previews: Arc::new(previews),
        emit: Arc::new(move |ev, _| {
            let text = match ev {
                ChatSidebarEvent::OpenCitation { target } => {
                    format!("Opened {}", target.canonical_uri())
                }
                other => format!("{other:?}"),
            };
            *last_event.lock().unwrap() = text;
        }),
        reply: Arc::new(move |txt, _| {
            *draft_reply.lock().unwrap() = txt;
        }),
    }
}

struct PreviewWidgetsView {
    state: String,
    host: WidgetHost,
    last_event: Arc<Mutex<String>>,
    draft_reply: Arc<Mutex<String>>,
}

impl Render for PreviewWidgetsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors.clone();

        let blocks: Vec<(&str, &str)> = match self.state.as_str() {
            "papers" => vec![("papers", SAMPLE_PAPERS)],
            "table" => vec![("table", SAMPLE_TABLE)],
            "charts" => vec![("bar", SAMPLE_BAR_CHART), ("line", SAMPLE_LINE_CHART)],
            "charts2" => vec![("pie", SAMPLE_PIE_CHART), ("scatter", SAMPLE_SCATTER_CHART)],
            "choices" => vec![
                ("choices-single", SAMPLE_CHOICES_SINGLE),
                ("choices-multi", SAMPLE_CHOICES_MULTI),
            ],
            _ => vec![
                ("papers", SAMPLE_PAPERS),
                ("table", SAMPLE_TABLE),
                ("bar", SAMPLE_BAR_CHART),
                ("choices-single", SAMPLE_CHOICES_SINGLE),
            ],
        };

        let last_event = self.last_event.lock().unwrap().clone();
        let draft_reply = self.draft_reply.lock().unwrap().clone();

        div()
            .id("preview-widgets-root")
            .size_full()
            .bg(colors.bg)
            .flex()
            .flex_col()
            .child(
                div()
                    .id("preview-widgets-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .children(blocks.into_iter().filter_map(|(name, src)| {
                        widget(
                            SharedString::from(format!("prev-{name}")),
                            src,
                            &self.host,
                            cx,
                        )
                    })),
            )
            .child(
                div()
                    .w_full()
                    .px_3()
                    .py_2()
                    .border_t_1()
                    .border_color(colors.border)
                    .bg(colors.sunken)
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .px_2p5()
                            .py_1p5()
                            .rounded(theme.radius(Radius::Md))
                            .border_1()
                            .border_color(colors.border)
                            .bg(colors.surface)
                            .text_size(theme.text_size(TextSize::Xs))
                            .text_color(if draft_reply.is_empty() {
                                colors.fg_subtle
                            } else {
                                colors.fg
                            })
                            .child(if draft_reply.is_empty() {
                                "Message box (empty)".to_owned()
                            } else {
                                format!("Message box: {draft_reply}")
                            }),
                    )
                    .when(!last_event.is_empty(), |el| {
                        el.child(
                            div()
                                .text_size(theme.text_size(TextSize::Xs))
                                .text_color(colors.fg_muted)
                                .child(last_event),
                        )
                    }),
            )
    }
}

fn main() {
    let mut state = "all".to_owned();
    let mut dark = false;
    let mut width_px: f32 = 360.0;
    let mut height_px: f32 = 860.0;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--dark" => dark = true,
            "--width" => {
                if let Some(v) = args.next()
                    && let Ok(n) = v.parse::<f32>()
                {
                    width_px = n.clamp(240.0, 960.0);
                }
            }
            "--height" => {
                if let Some(v) = args.next()
                    && let Ok(n) = v.parse::<f32>()
                {
                    height_px = n.clamp(320.0, 1400.0);
                }
            }
            other if !other.starts_with('-') => state = other.to_owned(),
            _ => {}
        }
    }

    let title = format!(
        "Zinc Widgets Preview ({state}, {}, {}px)",
        if dark { "dark" } else { "light" },
        width_px as i32
    );

    gpui_platform::application()
        .with_assets(ely_core::Assets)
        .run(move |cx: &mut App| {
            if let Err(err) = ely_core::init(cx) {
                eprintln!("preview_widgets: ely_core::init error: {err}");
            }
            apply_zinc_palette(dark, cx);
            let bounds = Bounds::centered(
                None,
                size(Pixels::from(width_px), Pixels::from(height_px)),
                cx,
            );
            let last_event = Arc::new(Mutex::new(String::new()));
            let draft_reply = Arc::new(Mutex::new(String::new()));
            let host = build_host(last_event.clone(), draft_reply.clone());

            let opened = cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: Some(gpui::TitlebarOptions {
                        title: Some(title.into()),
                        ..Default::default()
                    }),
                    show: true,
                    focus: false,
                    ..Default::default()
                },
                move |_window, cx| {
                    cx.new(|_| PreviewWidgetsView {
                        state,
                        host,
                        last_event,
                        draft_reply,
                    })
                },
            );
            cx.spawn(async move |_| {
                if let Err(err) = opened.await {
                    eprintln!("preview_widgets: open_window error: {err:#}");
                }
            })
            .detach();
        });
}
