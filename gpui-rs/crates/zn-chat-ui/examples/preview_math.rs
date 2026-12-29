//! Standalone visual preview for `zn_chat_ui::math` (`display` and `inline`).
//!
//! Usage:
//!   preview_math [all|baseline|display|scales] [--dark] [--width 360] [--height 900]

use ely_core::theme::{ActiveTheme, Mode, Palette, Radius, TextSize, Theme};
use gpui::{
    App, AppContext as _, Bounds, Context, IntoElement, ParentElement as _, Pixels, Render,
    SharedString, Styled as _, Window, WindowBounds, WindowOptions, div,
    prelude::FluentBuilder as _, px, rgb, size,
};
use zn_chat_ui::math;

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

enum InlinePart<'a> {
    Words(&'a str),
    Math(&'a str),
}

struct PreviewMathView {
    state: String,
}

impl PreviewMathView {
    fn render_paragraph(
        &self,
        prefix: &str,
        parts: &[InlinePart<'_>],
        text_size: Pixels,
        line_height: Pixels,
        cx: &App,
    ) -> impl IntoElement {
        let fg = cx.theme().colors.fg;
        let mut row = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap_x(px(0.))
            .gap_y(px(2.));

        let mut math_idx = 0usize;
        for part in parts {
            match part {
                InlinePart::Words(text) => {
                    for word in text.split_whitespace() {
                        row = row.child(
                            div()
                                .pr(px(3.5))
                                .text_size(text_size)
                                .line_height(line_height)
                                .text_color(fg)
                                .child(word.to_owned()),
                        );
                    }
                }
                InlinePart::Math(tex) => {
                    math_idx += 1;
                    let id = SharedString::from(format!("{prefix}-m-{math_idx}"));
                    if let Some(el) = math::inline(id, tex, text_size, line_height, fg, cx) {
                        row = row.child(div().pr(px(3.5)).child(el));
                    } else {
                        row = row.child(
                            div()
                                .pr(px(3.5))
                                .text_size(text_size)
                                .line_height(line_height)
                                .text_color(cx.theme().colors.fg_muted)
                                .child((*tex).to_owned()),
                        );
                    }
                }
            }
        }
        row
    }

    fn render_display_block(&self, id: &str, tex: &str, cx: &App) -> impl IntoElement {
        let colors = cx.theme().colors.clone();
        let el = math::display(SharedString::from(id.to_owned()), tex, colors.fg, cx);
        div()
            .w_full()
            .min_w_0()
            .rounded(cx.theme().radius(Radius::Md))
            .bg(colors.sunken.opacity(0.45))
            .when_some(el, |d, formula| d.child(formula))
    }

    fn section_label(title: &str, cx: &App) -> impl IntoElement {
        div()
            .text_size(cx.theme().text_size(TextSize::Xs))
            .text_color(cx.theme().colors.fg_muted)
            .child(title.to_owned())
    }
}

impl Render for PreviewMathView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors.clone();
        let rem = window.rem_size();
        let body_size = theme.text_size(TextSize::Base).to_pixels(rem);
        let body_line = px((body_size.as_f32() * 1.54).round());

        let mut content = div().w_full().min_w_0().flex().flex_col().gap(px(12.));

        match self.state.as_str() {
            "baseline" => {
                // Tight inline samples for zoomed-in baseline inspection across all 5 staples.
                let samples = [
                    (
                        "Subscript",
                        vec![
                            InlinePart::Words("Value x matches"),
                            InlinePart::Math(r"x_i"),
                            InlinePart::Words("and follows cleanly on one line."),
                        ],
                    ),
                    (
                        "Superscript",
                        vec![
                            InlinePart::Words("Square x matches"),
                            InlinePart::Math(r"x^2"),
                            InlinePart::Words("with neighboring words."),
                        ],
                    ),
                    (
                        "Fraction",
                        vec![
                            InlinePart::Words("Ratio before"),
                            InlinePart::Math(r"\frac{a+b}{c}"),
                            InlinePart::Words(
                                "and after without crowding the next line of words below it.",
                            ),
                        ],
                    ),
                    (
                        "Sum",
                        vec![
                            InlinePart::Words("Series before"),
                            InlinePart::Math(r"\sum_{i=1}^n \alpha_i"),
                            InlinePart::Words(
                                "and text continuing right beside it on the baseline.",
                            ),
                        ],
                    ),
                    (
                        "Chemistry",
                        vec![
                            InlinePart::Words("Water"),
                            InlinePart::Math(r"H_2O"),
                            InlinePart::Words("and"),
                            InlinePart::Math(r"\ce{H2O}"),
                            InlinePart::Words("with black"),
                            InlinePart::Math(r"\color{black} k_B T"),
                            InlinePart::Words("stay crisp."),
                        ],
                    ),
                ];

                for (idx, (label, parts)) in samples.iter().enumerate() {
                    content =
                        content
                            .child(Self::section_label(label, cx))
                            .child(self.render_paragraph(
                                &format!("base-{idx}"),
                                parts,
                                body_size,
                                body_line,
                                cx,
                            ));
                }

                // Multi-line paragraph mixing tall and short formulas to prove zero line overlap.
                content = content
                    .child(Self::section_label("Mixed paragraph", cx))
                    .child(self.render_paragraph(
                        "base-mix",
                        &[
                            InlinePart::Words("Given observations"),
                            InlinePart::Math(r"x_i"),
                            InlinePart::Words("with variance"),
                            InlinePart::Math(r"x^2"),
                            InlinePart::Words("the normalized score"),
                            InlinePart::Math(r"\frac{a+b}{c}"),
                            InlinePart::Words("accumulates across"),
                            InlinePart::Math(r"\sum_{i=1}^n"),
                            InlinePart::Words("samples in"),
                            InlinePart::Math(r"\ce{H2O}"),
                            InlinePart::Words(
                                "solution while keeping each line separated from the next.",
                            ),
                        ],
                        body_size,
                        body_line,
                        cx,
                    ));
            }
            "scales" => {
                // Optical sizing and baseline alignment at 100%, 150%, and 200% sizes.
                for (tag, sz, lh) in [
                    ("100% (13 px)", px(13.0), px(20.0)),
                    ("150% (19.5 px)", px(19.5), px(30.0)),
                    ("200% (26 px)", px(26.0), px(40.0)),
                ] {
                    content =
                        content
                            .child(Self::section_label(tag, cx))
                            .child(self.render_paragraph(
                                tag,
                                &[
                                    InlinePart::Words("Base x"),
                                    InlinePart::Math(r"x_i"),
                                    InlinePart::Math(r"x^2"),
                                    InlinePart::Math(r"\frac{a+b}{c}"),
                                    InlinePart::Math(r"\sum_{i=1}^n"),
                                    InlinePart::Math(r"\ce{H2O}"),
                                    InlinePart::Words("end."),
                                ],
                                sz,
                                lh,
                                cx,
                            ));
                }
            }
            "display" => {
                let blocks = [
                    (
                        "Gaussian integral",
                        "d-int",
                        r"\int_{-\infty}^{\infty} e^{-x^2}\,dx = \sqrt{\pi}",
                    ),
                    (
                        "Rotation matrix",
                        "d-mat",
                        r"R(\theta) = \begin{pmatrix} \cos\theta & -\sin\theta \\ \sin\theta & \cos\theta \end{pmatrix}",
                    ),
                    (
                        "Cases",
                        "d-cases",
                        r"f(x) = \begin{cases} x^2 & \text{if } x \ge 0 \\ -x & \text{if } x < 0 \end{cases}",
                    ),
                    (
                        "Aligned equations",
                        "d-align",
                        r"\begin{aligned} \nabla \cdot \mathbf{E} &= \frac{\rho}{\varepsilon_0} \\ \nabla \times \mathbf{B} &= \mu_0 \mathbf{J} + \mu_0 \varepsilon_0 \frac{\partial \mathbf{E}}{\partial t} \end{aligned}",
                    ),
                    (
                        "Chemistry",
                        "d-chem",
                        r"\ce{6CO2 + 6H2O ->[h\nu] C6H12O6 + 6O2}",
                    ),
                    (
                        "Explicit black source",
                        "d-black",
                        r"\color{black} E = mc^2 + \color{blue} p^2 c^2",
                    ),
                    (
                        "Long equation (scrolls horizontally)",
                        "d-long",
                        r"\mathcal{L}(\theta) = -\frac{1}{N}\sum_{i=1}^{N}\sum_{c=1}^{C} y_{i,c}\log\frac{\exp(z_{i,c}(\theta))}{\sum_{k=1}^{C}\exp(z_{i,k}(\theta))} + \frac{\lambda}{2}\|\theta\|_2^2",
                    ),
                ];
                for (title, id, tex) in blocks {
                    content = content
                        .child(Self::section_label(title, cx))
                        .child(self.render_display_block(id, tex, cx));
                }
            }
            _ => {
                // Default "all" view: inline paragraph + display formulas + wide equation.
                content = content
                    .child(Self::section_label("Inline in prose", cx))
                    .child(self.render_paragraph(
                        "all-inline",
                        &[
                            InlinePart::Words("For each term"),
                            InlinePart::Math(r"x_i"),
                            InlinePart::Words("with quadratic weight"),
                            InlinePart::Math(r"x^2"),
                            InlinePart::Words("the ratio"),
                            InlinePart::Math(r"\frac{a+b}{c}"),
                            InlinePart::Words("enters the sum"),
                            InlinePart::Math(r"\sum_{i=1}^n \hat{\theta}_i"),
                            InlinePart::Words("in aqueous"),
                            InlinePart::Math(r"\ce{H2O}"),
                            InlinePart::Words("where"),
                            InlinePart::Math(r"\color{black} \alpha + \beta = \gamma"),
                            InlinePart::Words("remains legible on every surface."),
                        ],
                        body_size,
                        body_line,
                        cx,
                    ))
                    .child(Self::section_label("Aligned and cases", cx))
                    .child(self.render_display_block(
                        "all-cases",
                        r"f(x) = \begin{cases} x^2 & \text{if } x \ge 0 \\ -x & \text{if } x < 0 \end{cases}",
                        cx,
                    ))
                    .child(self.render_display_block(
                        "all-align",
                        r"\begin{aligned} \nabla \cdot \mathbf{E} &= \frac{\rho}{\varepsilon_0} \\ \nabla \times \mathbf{B} &= \mu_0 \mathbf{J} + \mu_0 \varepsilon_0 \frac{\partial \mathbf{E}}{\partial t} \end{aligned}",
                        cx,
                    ))
                    .child(Self::section_label("Matrix and chemistry", cx))
                    .child(self.render_display_block(
                        "all-mat",
                        r"A = \begin{pmatrix} \cos\theta & -\sin\theta \\ \sin\theta & \cos\theta \end{pmatrix}, \quad \ce{6CO2 + 6H2O ->[h\nu] C6H12O6 + 6O2}",
                        cx,
                    ))
                    .child(Self::section_label("Long equation (scrolls at 280 px)", cx))
                    .child(self.render_display_block(
                        "all-long",
                        r"\mathcal{L}(\theta) = -\frac{1}{N}\sum_{i=1}^{N}\sum_{c=1}^{C} y_{i,c}\log\frac{\exp(z_{i,c}(\theta))}{\sum_{k=1}^{C}\exp(z_{i,k}(\theta))} + \frac{\lambda}{2}\|\theta\|_2^2",
                        cx,
                    ))
                    .child(Self::section_label("Explicit black source", cx))
                    .child(self.render_display_block(
                        "all-black",
                        r"\color{black} \int_{-\infty}^{\infty} e^{-x^2}\,dx = \sqrt{\pi}",
                        cx,
                    ));
            }
        }

        div()
            .size_full()
            .bg(colors.bg)
            .text_color(colors.fg)
            .p(px(14.))
            .child(content)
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
        "Zinc Math Preview ({state}, {})",
        if dark { "dark" } else { "light" }
    );

    gpui_platform::application()
        .with_assets(ely_core::Assets)
        .run(move |cx: &mut App| {
            if let Err(err) = ely_core::init(cx) {
                eprintln!("preview_math: ely_core::init error: {err}");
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
                move |_, cx| cx.new(|_| PreviewMathView { state }),
            );
            cx.spawn(async move |_| {
                if let Err(err) = opened.await {
                    eprintln!("preview_math: open_window error: {err:#}");
                }
            })
            .detach();
        });
}
