//! Standalone preview window for `zn_chat_ui::diagram::diagram`.
//!
//! Usage:
//!   preview_diagram [all|flow|seq|struct|plan|ideas|wide|controls] [--dark] [--width 360] [--height 900]

use ely_core::theme::{ActiveTheme, Mode, Palette, TextSize, Theme};
use gpui::{
    App, AppContext as _, Bounds, Context, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, WindowBounds, WindowOptions, div, px,
    rgb, size,
};
use zn_chat_ui::diagram::diagram;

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

struct Sample {
    title: &'static str,
    source: &'static str,
}

const FLOWCHART: Sample = Sample {
    title: "Flowchart",
    source: "flowchart TD\n  A[Search databases] --> B{Relevant?}\n  B -->|Yes| C[Full-text review]\n  B -->|No| D[Exclude]\n  C --> E[Extract metrics]",
};

const WIDE_FLOWCHART: Sample = Sample {
    title: "Wide flowchart (scrolls at narrow width)",
    source: "flowchart LR\n  A[Import PDFs] --> B[Extract text] --> C[Chunk passages] --> D[Index terms] --> E[Rank matches] --> F[Cite pages] --> G[Verify quotes]",
};

const SEQUENCE: Sample = Sample {
    title: "Sequence",
    source: "sequenceDiagram\n  participant Reader\n  participant Assistant\n  participant Library\n  Reader->>Assistant: Compare cohorts\n  Assistant->>Library: Fetch methods\n  Note over Assistant,Library: Local index only\n  Library-->>Assistant: Sample sizes\n  Assistant-->>Reader: Summary with citations",
};

const STATE: Sample = Sample {
    title: "State",
    source: "stateDiagram-v2\n  [*] --> Imported\n  Imported --> Indexed\n  Indexed --> Reviewed\n  Reviewed --> [*]",
};

const CLASS: Sample = Sample {
    title: "Class",
    source: "classDiagram\n  class Paper {\n    +String title\n    +int year\n    +cite()\n  }\n  class Note {\n    +String body\n  }\n  Paper \"1\" --> \"*\" Note : has",
};

const ER: Sample = Sample {
    title: "Entity relationship",
    source: "erDiagram\n  PAPER ||--o{ AUTHOR : written_by\n  PAPER {\n    string key PK\n    string title\n  }\n  AUTHOR {\n    string name\n  }",
};

const TIMELINE: Sample = Sample {
    title: "Timeline",
    source: "timeline\n  title Systematic review\n  2024 : Protocol registered\n  2025 : Screening complete\n  2026 : Manuscript submitted",
};

const MINDMAP: Sample = Sample {
    title: "Mind map",
    source: "mindmap\n  root((Pathology AI))\n    Data\n      Whole slide\n      Stain norm\n    Evaluation\n      Weighted kappa\n      External cohort",
};

const PIE: Sample = Sample {
    title: "Pie chart",
    source: "pie showData\n  title Included studies\n  \"Trials\" : 18\n  \"Cohorts\" : 42\n  \"Reviews\" : 15",
};

const GANTT: Sample = Sample {
    title: "Gantt schedule",
    source: "gantt\n  title Review schedule\n  dateFormat YYYY-MM-DD\n  section Search\n  Queries :a1, 2026-01-01, 10d\n  section Screen\n  Dual review :after a1, 14d",
};

fn samples_for(state: &str) -> Vec<Sample> {
    match state {
        "flow" => vec![FLOWCHART, WIDE_FLOWCHART],
        "seq" => vec![SEQUENCE, STATE],
        "struct" => vec![CLASS, ER],
        "plan" => vec![TIMELINE, GANTT],
        "ideas" => vec![MINDMAP, PIE],
        "page1" => vec![FLOWCHART, SEQUENCE],
        "page2" => vec![STATE, CLASS],
        "page3" => vec![ER, TIMELINE],
        "page4" => vec![MINDMAP, PIE, GANTT],
        "wide" => vec![WIDE_FLOWCHART, FLOWCHART, TIMELINE],
        _ => vec![
            FLOWCHART, SEQUENCE, STATE, CLASS, ER, TIMELINE, MINDMAP, PIE, GANTT,
        ],
    }
}

struct DiagramPreview {
    samples: Vec<Sample>,
    scroll: ScrollHandle,
}

impl Render for DiagramPreview {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors.clone();
        let label_size = theme.text_size(TextSize::Xs);

        let mut list = div()
            .w_full()
            .min_w_0()
            .p(px(12.))
            .flex()
            .flex_col()
            .gap(px(12.));

        for (ix, sample) in self.samples.iter().enumerate() {
            let id = SharedString::from(format!("preview-diag-{ix}"));
            let item = diagram(id, sample.source, cx).unwrap_or_else(|| {
                div()
                    .p(px(8.))
                    .rounded(px(6.))
                    .bg(colors.sunken)
                    .text_size(label_size)
                    .text_color(colors.fg_muted)
                    .child(sample.source)
                    .into_any_element()
            });
            list = list.child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_size(label_size)
                            .text_color(colors.fg_muted)
                            .child(sample.title),
                    )
                    .child(item),
            );
        }

        div()
            .id("diagram-preview-root")
            .size_full()
            .bg(colors.bg)
            .text_color(colors.fg)
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(list)
    }
}

fn main() {
    let mut state = "all".to_owned();
    let mut dark = false;
    let mut width_px = 360.0_f32;
    let mut height_px = 900.0_f32;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--dark" => dark = true,
            "--width" => {
                if let Some(v) = args.next()
                    && let Ok(n) = v.parse::<f32>()
                {
                    width_px = n.clamp(240.0, 1200.0);
                }
            }
            "--height" => {
                if let Some(v) = args.next()
                    && let Ok(n) = v.parse::<f32>()
                {
                    height_px = n.clamp(320.0, 1600.0);
                }
            }
            other if !other.starts_with('-') => state = other.to_owned(),
            _ => {}
        }
    }

    let samples = samples_for(&state);
    let title = format!(
        "Zinc Diagram Preview ({state}, {})",
        if dark { "dark" } else { "light" }
    );

    gpui_platform::application()
        .with_assets(ely_core::Assets)
        .run(move |cx: &mut App| {
            if let Err(err) = ely_core::init(cx) {
                eprintln!("preview_diagram: ely_core::init error: {err}");
            }
            apply_zinc_palette(dark, cx);
            let bounds = Bounds::centered(
                None,
                size(Pixels::from(width_px), Pixels::from(height_px)),
                cx,
            );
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
                move |_, cx| {
                    cx.new(|_| DiagramPreview {
                        samples,
                        scroll: ScrollHandle::new(),
                    })
                },
            );
            cx.spawn(async move |_| {
                if let Err(err) = opened.await {
                    eprintln!("preview_diagram: open_window error: {err:#}");
                }
            })
            .detach();
        });
}
