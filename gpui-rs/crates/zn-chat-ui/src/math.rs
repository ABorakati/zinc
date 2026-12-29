//! LaTeX formulas in an answer.

mod cache;
mod raster;
mod safety;
mod view;

use ely_core::theme::ActiveTheme;
use gpui::{AnyElement, App, Hsla, IntoElement as _, Pixels, SharedString};

use self::cache::get_or_prepare;
use self::safety::a11y_label;
use self::view::{DisplayMathView, InlineMathElement};

/// A formula on its own line (`$$...$$`). `None` when it cannot be drawn: the caller then shows
/// the source.
pub fn display(id: SharedString, tex: &str, color: Hsla, cx: &App) -> Option<AnyElement> {
    let bg = cx.theme().colors.bg;
    let prepared = get_or_prepare(tex, true, color, bg)?;
    let label = a11y_label(tex);
    Some(
        DisplayMathView::new(
            id,
            SharedString::from(tex.to_owned()),
            label,
            prepared,
            color,
            bg,
        )
        .into_any_element(),
    )
}

/// A formula inside a sentence (`$...$`), to place in a row of words of `text_size` whose lines
/// are `line_height` high, so that both stand on the same baseline.
pub fn inline(
    id: SharedString,
    tex: &str,
    text_size: Pixels,
    line_height: Pixels,
    color: Hsla,
    cx: &App,
) -> Option<AnyElement> {
    let bg = cx.theme().colors.bg;
    let prepared = get_or_prepare(tex, false, color, bg)?;
    let label = a11y_label(tex);
    Some(
        InlineMathElement::new(
            id,
            SharedString::from(tex.to_owned()),
            label,
            prepared,
            text_size,
            line_height,
            color,
            bg,
        )
        .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Instant;

    use gpui::{
        AppContext as _, Context, Element as _, Hsla, IntoElement, ParentElement as _, Render,
        SharedString, Styled as _, TestAppContext, Window, div, px, rgb,
    };

    use super::cache::{
        RASTER_CACHE_BYTES, clear_caches_for_test, get_or_prepare, insert_rasterized,
        make_raster_key, raster_cache_weight, should_rasterize_sync,
        test_eviction_respects_byte_limit,
    };
    use super::raster::{
        MAX_RASTER_DIM_PX, MAX_RASTER_PIXELS, parse_svg_hardened, prepare_formula,
        rasterize_prepared,
    };
    use super::safety::{
        MAX_TEX_BYTES, a11y_label, contrast_ratio, hsla_to_ratex_color, prepare_source,
    };
    use super::view::{inline_box_geometry, text_baseline_from_top};
    use super::{display, inline};

    fn dark_bg() -> Hsla {
        rgb(0x16191F).into()
    }

    fn dark_fg() -> Hsla {
        rgb(0xE8ECF2).into()
    }

    fn light_bg() -> Hsla {
        rgb(0xFFFFFF).into()
    }

    fn light_fg() -> Hsla {
        rgb(0x1A1F29).into()
    }

    #[test]
    fn coverage_common_assistant_formulas_prepare_and_rasterize() {
        let renderer = gpui::SvgRenderer::new(Arc::new(()));
        let cases = [
            // Inline staples
            (false, r"x_i"),
            (false, r"x^2"),
            (false, r"\frac{a+b}{c}"),
            (false, r"\sum_{i=1}^n \alpha_i"),
            (false, r"H_2O"),
            (false, r"\ce{H2O}"),
            // Greek and accents
            (
                false,
                r"\alpha + \beta = \gamma, \hat{\theta}, \tilde{y}, \vec{v}, \dot{x}, \overline{z}",
            ),
            // Text inside formulas
            (false, r"x \in \mathbb{R} \text{ for all } i \ge 1"),
            (false, r"\mbox{if } n > 0 \label{eq:pos}"),
            // Chemistry
            (true, r"\ce{6CO2 + 6H2O ->[h\nu] C6H12O6 + 6O2}"),
            (false, r"\ce{SO4^{2-} + Ba^{2+} -> BaSO4 v}"),
            // Matrices
            (
                true,
                r"A = \begin{pmatrix} \cos\theta & -\sin\theta \\ \sin\theta & \cos\theta \end{pmatrix}",
            ),
            (
                true,
                r"\det \begin{bmatrix} a & b \\ c & d \end{bmatrix} = ad - bc",
            ),
            // Cases
            (
                true,
                r"f(x) = \begin{cases} x^2 & \text{if } x \ge 0 \\ -x & \text{if } x < 0 \end{cases}",
            ),
            // Aligned equations and assistant environments
            (
                true,
                r"\begin{aligned} \nabla \cdot \mathbf{E} &= \frac{\rho}{\varepsilon_0} \\ \nabla \times \mathbf{B} &= \mu_0 \mathbf{J} \end{aligned}",
            ),
            (
                true,
                r"\begin{eqnarray*} y &=& mx + b \\ z &=& y^2 \end{eqnarray*}",
            ),
            (
                true,
                r"\begin{multline*} a + b + c \\ + d + e \end{multline*}",
            ),
            // Integrals, norms, delimiters, cancel, boxed
            (true, r"\int_{-\infty}^{\infty} e^{-x^2}\,dx = \sqrt{\pi}"),
            (
                true,
                r"\boxed{\mathcal{L}(\theta) = \mathbb{E}_{x \sim p}\left[\|f_\theta(x) - y\|_2^2\right]}",
            ),
        ];

        for (is_display, tex) in cases {
            let prepared = prepare_formula(tex, is_display, light_fg(), light_bg())
                .unwrap_or_else(|| panic!("expected valid formula to prepare: {tex}"));
            assert!(prepared.width_em > 0.0, "zero width for {tex}");
            assert!(
                prepared.height_em + prepared.depth_em > 0.0,
                "zero height for {tex}"
            );

            for scale in [1.0_f32, 1.5, 2.0] {
                let raster = rasterize_prepared(&prepared, 15.0, scale, renderer.clone())
                    .unwrap_or_else(|| panic!("failed rasterizing {tex} at {scale}x"));
                assert!(raster.logical_width > 0.0);
                assert!(raster.logical_height > 0.0);
                assert!(
                    raster.baseline_from_top > 0.0
                        && raster.baseline_from_top <= raster.logical_height,
                    "baseline out of range for {tex}: {} vs {}",
                    raster.baseline_from_top,
                    raster.logical_height
                );
            }
        }
    }

    #[test]
    fn broken_and_unfinished_inputs_return_none() {
        let bad = [
            "",
            "   \n\t  ",
            r"\frac{a+b",
            r"\sqrt{x",
            r"\begin{pmatrix} a & b",
            r"\left( x + y",
            r"\unknowncommandfoo{x}",
            r"a + }",
            r"x^",
            r"\ce{",
        ];
        for tex in bad {
            assert!(
                prepare_formula(tex, false, light_fg(), light_bg()).is_none(),
                "expected invalid/unfinished input to return None: {tex:?}"
            );
        }
    }

    #[test]
    fn safety_limits_and_hostile_inputs_are_rejected_or_neutralized() {
        // Input over byte limit rejected before parsing.
        let oversized = "x+".repeat(MAX_TEX_BYTES);
        assert!(prepare_source(&oversized).is_err());
        assert!(prepare_formula(&oversized, false, light_fg(), light_bg()).is_none());

        // Recursive macro bomb does not hang or panic.
        let macro_bomb = r"\def\a{\a\a}\a";
        assert!(prepare_formula(macro_bomb, false, light_fg(), light_bg()).is_none());

        let macro_exp =
            r"\def\a{xxxx}\def\b{\a\a\a\a}\def\c{\b\b\b\b}\def\d{\c\c\c\c}\def\e{\d\d\d\d}\e";
        assert!(prepare_formula(macro_exp, false, light_fg(), light_bg()).is_none());

        // Huge \rule, \kern, \raisebox, and giant array rejected before layout.
        for huge in [
            r"\rule{10000em}{10000em}",
            r"\rule{1000in}{1em}",
            r"\rule[-500em]{1em}{1em}",
            r"x\kern{5000em}y",
            r"\raisebox{5000em}{x}",
            r"\begin{matrix} a \\[5000em] b \end{matrix}",
        ] {
            assert!(
                prepare_formula(huge, true, light_fg(), light_bg()).is_none(),
                "expected huge box input to be rejected: {huge}"
            );
        }

        // Giant array over cell limit rejected before layout.
        let row = vec!["x"; 30].join(" & ");
        let giant_matrix = format!(
            r"\begin{{matrix}} {} \end{{matrix}}",
            vec![row; 30].join(r" \\ ")
        );
        assert!(prepare_formula(&giant_matrix, true, light_fg(), light_bg()).is_none());

        // \href, \url, \htmlStyle, and \includegraphics are neutralized without error or effect.
        let href_plain = prepare_formula(
            r"\href{https://evil.example}{x+1}",
            false,
            light_fg(),
            light_bg(),
        )
        .expect("href body should still render as plain math");
        let bare = prepare_formula(r"x+1", false, light_fg(), light_bg()).unwrap();
        assert!((href_plain.width_em - bare.width_em).abs() < 0.05);
        assert_eq!(href_plain.item_count, bare.item_count);

        let html_style = prepare_formula(
            r"\htmlStyle{font-size:200em;color:red}{x}",
            false,
            light_fg(),
            light_bg(),
        )
        .expect("htmlStyle should be stripped");
        let bare_x = prepare_formula(r"x", false, light_fg(), light_bg()).unwrap();
        assert!((html_style.width_em - bare_x.width_em).abs() < 0.05);

        if let Some(inc) = prepare_formula(
            r"\includegraphics[width=10em]{C:/Windows/win.ini}",
            false,
            light_fg(),
            light_bg(),
        ) {
            assert_eq!(inc.item_count, 0);
        }

        // usvg must refuse both local files and data URIs.
        let temp_png = std::env::temp_dir().join("zinc-math-usvg-probe.png");
        std::fs::write(&temp_png, b"\x89PNG\r\n\x1a\n").unwrap();
        let probe_svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="40"><image href="{}" x="0" y="0" width="40" height="40"/><image href="https://example.invalid/a.png" x="0" y="0" width="40" height="40"/><image href="data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8/5+hHgAHggJ/PchI7wAAAABJRU5ErkJggg==" x="0" y="0" width="40" height="40"/></svg>"#,
            temp_png.display()
        );
        let tree = parse_svg_hardened(probe_svg.as_bytes()).expect("svg parses");
        assert!(
            tree.root().children().is_empty(),
            "usvg must not resolve file, URL, or data images"
        );
        let _ = std::fs::remove_file(&temp_png);

        // Oversized raster bitmap rejected before Pixmap allocation.
        let wide = prepare_formula(
            "x+".repeat(60).trim_end_matches('+'),
            true,
            light_fg(),
            light_bg(),
        )
        .expect("valid wide formula");
        let renderer = gpui::SvgRenderer::new(Arc::new(()));
        let too_big = rasterize_prepared(&wide, 200.0, 2.0, renderer);
        assert!(
            too_big.is_none(),
            "raster dimensions exceeding {MAX_RASTER_DIM_PX}px or {MAX_RASTER_PIXELS}px must be rejected"
        );
    }

    #[test]
    fn black_color_in_source_stays_visible_on_dark_theme() {
        let prepared = prepare_formula(r"\color{black} E = mc^2", true, dark_fg(), dark_bg())
            .expect("color black formula prepares");
        let bg = hsla_to_ratex_color(dark_bg());
        assert!(!prepared.display_list.items.is_empty());
        for item in &prepared.display_list.items {
            let color = match item {
                ratex_types::display_item::DisplayItem::GlyphPath { color, .. }
                | ratex_types::display_item::DisplayItem::Line { color, .. }
                | ratex_types::display_item::DisplayItem::Path { color, .. } => *color,
                ratex_types::display_item::DisplayItem::Rect { .. } => continue,
            };
            let ratio = contrast_ratio(color, bg);
            assert!(
                ratio >= 4.5,
                "explicit \\color{{black}} on dark must remain readable, got contrast {ratio:.2}"
            );
        }
    }

    #[test]
    fn baseline_geometry_matches_words_and_expands_tall_lines_without_overlap() {
        let line_height = 20.0_f32;
        let text_baseline = 14.2_f32;
        let text_offset_from_mid = text_baseline - line_height * 0.5;

        let renderer = gpui::SvgRenderer::new(Arc::new(()));
        let formulas = [
            r"x_i",
            r"x^2",
            r"\frac{a+b}{c}",
            r"\sum_{i=1}^n",
            r"H_2O",
            r"\ce{H2O}",
        ];
        for scale in [1.0_f32, 1.5, 2.0] {
            for tex in formulas {
                let prepared = prepare_formula(tex, false, light_fg(), light_bg()).unwrap();
                let raster = rasterize_prepared(&prepared, 15.0, scale, renderer.clone()).unwrap();
                let (box_h, box_base) = inline_box_geometry(
                    line_height,
                    text_baseline,
                    raster.baseline_from_top,
                    raster.below_baseline,
                );
                // Under items_center(), midpoint-to-baseline delta must match surrounding text.
                let formula_offset_from_mid = box_base - box_h * 0.5;
                assert!(
                    (formula_offset_from_mid - text_offset_from_mid).abs() < 1e-4,
                    "{tex} at {scale}x drifted from text baseline"
                );
                // Formula ink must stay completely inside its allocated box height (zero overlap).
                assert!(box_base >= raster.baseline_from_top - 1e-4);
                assert!(box_h - box_base >= raster.below_baseline - 1e-4);
            }
        }
    }

    #[test]
    fn byte_bounded_cache_evicts_over_budget_and_sync_threshold_is_fast() {
        clear_caches_for_test();
        let renderer = gpui::SvgRenderer::new(Arc::new(()));

        // Measure small inline formulas (warm cache) to confirm sync rasterization stays well under 2 ms.
        let small = [r"x_i", r"x^2", r"H_2O", r"\ce{H2O}", r"\frac{a+b}{c}"];
        let warmup = prepare_formula(r"x", false, light_fg(), light_bg()).unwrap();
        let _ = rasterize_prepared(&warmup, 15.0, 1.0, renderer.clone());

        let mut max_small_us = 0u128;
        for tex in small {
            let p = prepare_formula(tex, false, light_fg(), light_bg()).unwrap();
            assert!(
                should_rasterize_sync(&p, 15.0, 1.0),
                "{tex} should qualify for sync rasterization"
            );
            // The best of several: other tests share the processor.
            let us = (0..10)
                .map(|_| {
                    let t0 = Instant::now();
                    let r = rasterize_prepared(&p, 15.0, 1.0, renderer.clone()).unwrap();
                    assert!(r.byte_size > 0);
                    t0.elapsed().as_micros()
                })
                .min()
                .unwrap();
            max_small_us = max_small_us.max(us);
        }
        assert!(
            max_small_us < 2_000,
            "small formula rasterization took {max_small_us} us (expected well under 2 ms; adjust sync threshold if exceeded)"
        );
        // Verify 100%, 150%, 200% scaling produces strictly increasing device pixels.
        let p_frac = prepare_formula(r"\frac{a+b}{c}", false, light_fg(), light_bg()).unwrap();
        let r100 = rasterize_prepared(&p_frac, 15.0, 1.0, renderer.clone()).unwrap();
        let r150 = rasterize_prepared(&p_frac, 15.0, 1.5, renderer.clone()).unwrap();
        let r200 = rasterize_prepared(&p_frac, 15.0, 2.0, renderer.clone()).unwrap();
        assert!(r100.image.size(0).width.0 < r150.image.size(0).width.0);
        assert!(r150.image.size(0).width.0 < r200.image.size(0).width.0);
        assert!((r100.logical_width - r200.logical_width).abs() < 1.5);
        assert!((r100.baseline_from_top - r200.baseline_from_top).abs() < 1.0);

        // Large display matrix must go to background rather than blocking the UI thread.
        let large = prepare_formula(
            r"\begin{pmatrix} a_{11} & a_{12} & a_{13} & a_{14} \\ a_{21} & a_{22} & a_{23} & a_{24} \\ a_{31} & a_{32} & a_{33} & a_{34} \\ a_{41} & a_{42} & a_{43} & a_{44} \end{pmatrix}",
            true,
            light_fg(),
            light_bg(),
        )
        .unwrap();
        assert!(!should_rasterize_sync(&large, 17.0, 2.0));

        // Verify byte weight accounting stays within RASTER_CACHE_BYTES.
        let prepared = get_or_prepare(r"\frac{a+b}{c}", false, light_fg(), light_bg()).unwrap();
        let raster = Arc::new(rasterize_prepared(&prepared, 15.0, 1.0, renderer).unwrap());
        let key = make_raster_key(
            SharedString::from(r"\frac{a+b}{c}"),
            false,
            light_fg(),
            light_bg(),
            15.0,
            1.0,
        );
        insert_rasterized(key, raster.clone());
        assert!(raster_cache_weight() > 0);
        assert!(raster_cache_weight() <= RASTER_CACHE_BYTES);

        // Verify byte-bounded eviction actually evicts old entries when over budget.
        let mut many = Vec::new();
        for i in 0..24u32 {
            let k = make_raster_key(
                SharedString::from(format!("f-{i}")),
                false,
                light_fg(),
                light_bg(),
                15.0,
                1.0,
            );
            many.push((k, raster.clone()));
        }
        let budget = (raster.byte_size as u64).saturating_mul(4).max(1024);
        let (kept, weight) = test_eviction_respects_byte_limit(many, budget);
        assert!(kept < 24, "cache must evict entries beyond byte budget");
        assert!(
            weight <= budget,
            "cache weight {weight} exceeded budget {budget}"
        );
    }

    #[test]
    fn screen_reader_label_strips_control_chars_and_keeps_source() {
        let label = a11y_label("  \\frac{a+b}{c}\u{202E}\u{0000}\n  + x_i ");
        assert_eq!(label.as_ref(), r"\frac{a+b}{c} + x_i");
    }

    struct MathTestView;

    impl Render for MathTestView {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let fg = light_fg();
            let text_size = px(13.0);
            let line_height = px(20.0);
            let _base = text_baseline_from_top(text_size, line_height, window);
            div()
                .w(px(280.0))
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .child("Let ")
                        .children(inline(
                            "m-xi".into(),
                            r"x_i",
                            text_size,
                            line_height,
                            fg,
                            cx,
                        ))
                        .child(" and ")
                        .children(inline(
                            "m-frac".into(),
                            r"\frac{a+b}{c}",
                            text_size,
                            line_height,
                            fg,
                            cx,
                        )),
                )
                .children(display(
                    "m-disp".into(),
                    r"\int_{-\infty}^{\infty} e^{-x^2}\,dx = \sqrt{\pi}",
                    fg,
                    cx,
                ))
        }
    }

    #[gpui::test]
    fn gpui_inline_and_display_render_and_expose_math_role(cx: &mut TestAppContext) {
        cx.update(ely_core::init_for_tests);
        let window = cx.add_window(|_, _| MathTestView);
        for scale in [1.0_f32, 1.5, 2.0] {
            cx.simulate_window_scale_factor_change(window.into(), scale);
            cx.update_window(window.into(), |_, window, cx| {
                let _ = window.draw(cx);
            })
            .unwrap();
            cx.run_until_parked();
            cx.update_window(window.into(), |_, window, cx| {
                let _ = window.draw(cx);
            })
            .unwrap();
        }

        // Verify role and label directly on the inline element.
        cx.update(|cx| {
            assert!(display("bad-d".into(), r"\frac{1", light_fg(), cx).is_none());
            assert!(
                inline(
                    "bad-i".into(),
                    r"\frac{1",
                    px(13.0),
                    px(20.0),
                    light_fg(),
                    cx
                )
                .is_none()
            );

            let el = super::view::InlineMathElement::new(
                "role-test".into(),
                "x^2".into(),
                a11y_label("x^2"),
                prepare_formula("x^2", false, light_fg(), light_bg())
                    .map(Arc::new)
                    .unwrap(),
                px(13.0),
                px(20.0),
                light_fg(),
                light_bg(),
            );
            assert_eq!(el.a11y_role(), Some(gpui::Role::Math));
            let mut node = gpui::accesskit::Node::new(gpui::Role::Math);
            el.write_a11y_info(&mut node);
            assert_eq!(node.label(), Some("x^2"));
        });
    }

    #[gpui::test]
    fn wide_display_formula_scrolls_horizontally_at_280px(cx: &mut TestAppContext) {
        cx.update(ely_core::init_for_tests);
        struct WideMathView {
            width: f32,
            wide_handle: gpui::ScrollHandle,
            short_handle: gpui::ScrollHandle,
        }
        impl Render for WideMathView {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                let bg = light_bg();
                let fg = light_fg();
                let wide_tex = r"\mathcal{L}(\theta) = -\frac{1}{N}\sum_{i=1}^{N}\sum_{c=1}^{C} y_{i,c}\log\frac{\exp(z_{i,c}(\theta))}{\sum_{k=1}^{C}\exp(z_{i,k}(\theta))} + \frac{\lambda}{2}\|\theta\|_2^2";
                let short_tex = r"E = mc^2";
                let wide_prep = get_or_prepare(wide_tex, true, fg, bg).unwrap();
                let short_prep = get_or_prepare(short_tex, true, fg, bg).unwrap();
                div()
                    .w(px(self.width))
                    .child(
                        super::view::DisplayMathView::new(
                            "wide-eq".into(),
                            wide_tex.into(),
                            a11y_label(wide_tex),
                            wide_prep,
                            fg,
                            bg,
                        )
                        .with_test_scroll_handle(self.wide_handle.clone()),
                    )
                    .child(
                        super::view::DisplayMathView::new(
                            "short-eq".into(),
                            short_tex.into(),
                            a11y_label(short_tex),
                            short_prep,
                            fg,
                            bg,
                        )
                        .with_test_scroll_handle(self.short_handle.clone()),
                    )
            }
        }

        let wide_handle = gpui::ScrollHandle::new();
        let short_handle = gpui::ScrollHandle::new();
        let wide_chk = wide_handle.clone();
        let short_chk = short_handle.clone();
        let window = cx.add_window(move |_, _| WideMathView {
            width: 280.0,
            wide_handle,
            short_handle,
        });
        cx.update_window(window.into(), |_, window, cx| {
            let _ = window.draw(cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, cx| {
            let _ = window.draw(cx);
            let wide_max = wide_chk.max_offset().x;
            let short_max = short_chk.max_offset().x;
            assert!(
                wide_max > px(50.0),
                "wide formula at 280px must scroll horizontally, got max_offset.x={wide_max:?}"
            );
            assert!(
                short_max <= px(1.0),
                "short formula at 280px should not overflow, got max_offset.x={short_max:?}"
            );
            wide_chk.set_offset(gpui::point(px(-40.0), px(0.0)));
            let _ = window.draw(cx);
            assert!(
                wide_chk.offset().x <= px(-39.0),
                "horizontal scroll offset must stick, got {:?}",
                wide_chk.offset().x
            );
        })
        .unwrap();
    }
}
