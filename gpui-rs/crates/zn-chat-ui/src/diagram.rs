//! Diagrams in an answer, drawn safely with `mermaid-rs-renderer`, `usvg`, and `resvg`.

mod render;
mod safety;
mod theme;
mod ui;

use gpui::{AnyElement, App, IntoElement as _, SharedString};

/// Draws a finished ```mermaid block. `None` when it cannot be drawn: the caller then shows the
/// source as a code block.
pub fn diagram(id: SharedString, source: &str, cx: &App) -> Option<AnyElement> {
    let _ = cx;
    let meta = safety::validate_cached(source).ok()?;
    let raw: SharedString = source.to_owned().into();
    Some(ui::DiagramCard::new(id, meta, raw).into_any_element())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use gpui::{Pixels, Size, rgb};
    use mermaid_rs_renderer::DiagramKind;

    use super::diagram;
    use super::render::{
        CachedDiagram, DiagramCache, MAX_CONCURRENT_DRAWS, RenderKey, bounded_raster_dimensions,
        measure_pool_concurrency_for_test, rasterize_svg, render_to_pixmap, render_to_svg,
        run_with_timeout_for_test,
    };
    use super::safety::{
        MAX_NODES, MAX_RASTER_PIXELS, MAX_RASTER_SIDE_PX, MAX_SOURCE_BYTES, MAX_SOURCE_LINES,
        RejectReason, validate_and_summarize,
    };
    use super::theme::DiagramPalette;
    use super::ui::{MIN_READABLE_SCALE, fit_diagram_size};

    fn test_palette(dark: bool) -> DiagramPalette {
        let px = |hex: u32| hex;
        if dark {
            DiagramPalette {
                dark: true,
                font_family: "Inter".into(),
                surface: px(0x1E232C),
                sunken: px(0x12151A),
                overlay: px(0x232934),
                hover: px(0x272F3C),
                active: px(0x2D3645),
                border: px(0x2E3543),
                border_strong: px(0x3B4456),
                fg: px(0xE8ECF2),
                fg_muted: px(0x9BA4B5),
                fg_subtle: px(0x8B95A7),
                accent: px(0x5B93EC),
                on_accent: px(0x0E1624),
                warning: px(0xE8C76A),
                warning_subtle: px(0x3D3219),
                chart: [
                    0x5182C1, 0x009589, 0xAA732B, 0xB8636B, 0x8572BB, 0x539156, 0xB66946, 0x138DB1,
                ],
            }
        } else {
            DiagramPalette {
                dark: false,
                font_family: "Inter".into(),
                surface: px(0xFFFFFF),
                sunken: px(0xF3F5F8),
                overlay: px(0xFFFFFF),
                hover: px(0xF1F4F9),
                active: px(0xE8EDF5),
                border: px(0xE2E6ED),
                border_strong: px(0xC9D1DE),
                fg: px(0x1A1F29),
                fg_muted: px(0x5B6475),
                fg_subtle: px(0x636C7E),
                accent: px(0x2F6FDC),
                on_accent: px(0xFFFFFF),
                warning: px(0x805B10),
                warning_subtle: px(0xFAF2D8),
                chart: [
                    0x5182C1, 0x009589, 0xAA732B, 0xB8636B, 0x8572BB, 0x539156, 0xB66946, 0x138DB1,
                ],
            }
        }
    }

    const COMMON_KINDS: &[(&str, DiagramKind, &str)] = &[
        (
            "flowchart",
            DiagramKind::Flowchart,
            "flowchart LR\n  A[Screen titles] --> B{Eligible?}\n  B -->|Yes| C[Extract data]\n  B -->|No| D[Exclude]",
        ),
        (
            "sequence",
            DiagramKind::Sequence,
            "sequenceDiagram\n  Reader->>Assistant: Summarize methods\n  Assistant->>Library: Read paper\n  Library-->>Assistant: Cohort details\n  Assistant-->>Reader: Answer with citation",
        ),
        (
            "state",
            DiagramKind::State,
            "stateDiagram-v2\n  [*] --> Imported\n  Imported --> Indexed\n  Indexed --> Reviewed\n  Reviewed --> [*]",
        ),
        (
            "class",
            DiagramKind::Class,
            "classDiagram\n  class Paper {\n    +String title\n    +int year\n  }\n  class Note {\n    +String body\n  }\n  Paper \"1\" --> \"*\" Note : has",
        ),
        (
            "er",
            DiagramKind::Er,
            "erDiagram\n  PAPER ||--o{ AUTHOR : written_by\n  PAPER {\n    string key PK\n    string title\n  }\n  AUTHOR {\n    string name\n  }",
        ),
        (
            "timeline",
            DiagramKind::Timeline,
            "timeline\n  title Review milestones\n  2024 : Protocol registered\n  2025 : Screening complete\n  2026 : Synthesis published",
        ),
        (
            "mindmap",
            DiagramKind::Mindmap,
            "mindmap\n  root((Pathology AI))\n    Data\n      Whole slide\n      Stain norm\n    Evaluation\n      Kappa\n      External cohort",
        ),
        (
            "pie",
            DiagramKind::Pie,
            "pie showData\n  title Study designs\n  \"Trials\" : 18\n  \"Cohorts\" : 42\n  \"Reviews\" : 15",
        ),
        (
            "gantt",
            DiagramKind::Gantt,
            "gantt\n  title Review schedule\n  dateFormat YYYY-MM-DD\n  section Search\n  Database queries :a1, 2026-01-01, 10d\n  section Screen\n  Dual review :after a1, 14d",
        ),
    ];

    #[test]
    fn draws_all_common_kinds_in_light_and_dark_at_200_percent() {
        for dark in [false, true] {
            let palette = test_palette(dark);
            for (name, expected_kind, src) in COMMON_KINDS {
                let meta = validate_and_summarize(src)
                    .unwrap_or_else(|e| panic!("{name} failed validation: {e:?}"));
                assert_eq!(meta.kind, *expected_kind, "{name} kind mismatch");
                assert!(
                    !meta.accessible_label.contains("Mermaid"),
                    "{name} label leaked jargon: {}",
                    meta.accessible_label
                );

                let pix_1x = render_to_pixmap(&meta.sanitized_source, &palette, 1.0)
                    .unwrap_or_else(|()| panic!("{name} failed 1x render (dark={dark})"));
                let pix_2x = render_to_pixmap(&meta.sanitized_source, &palette, 2.0)
                    .unwrap_or_else(|()| panic!("{name} failed 2x render (dark={dark})"));

                assert!(pix_1x.pixmap.width() > 20 && pix_1x.pixmap.height() > 20);
                assert!(
                    pix_2x.pixmap.width() > pix_1x.pixmap.width()
                        || pix_2x.pixmap.width() == MAX_RASTER_SIDE_PX,
                    "{name} should be sharper at 200% scaling"
                );
            }
        }
    }

    #[test]
    fn dark_timeline_and_gantt_replace_hardcoded_light_colors() {
        let dark = test_palette(true);
        let (timeline_svg, _) =
            render_to_svg(COMMON_KINDS[5].2, &dark).expect("timeline renders in dark");
        assert!(
            !timeline_svg.contains("fill=\"#ECECFF\""),
            "timeline kept bright pastel in dark mode"
        );
        let (gantt_svg, _) = render_to_svg(COMMON_KINDS[8].2, &dark).expect("gantt renders");
        assert!(
            !gantt_svg.contains("stroke=\"#E2E8F0\""),
            "gantt kept light slate grid in dark mode"
        );
    }

    #[test]
    fn rejects_empty_broken_and_unfinished_inputs() {
        let cases = [
            "",
            "   \n\t  ",
            "flowchart LR",
            "flowchart LR\n  A -->",
            "flowchart LR\n  subgraph Unclosed\n  A --> B",
            "flowchart LR\n  A[\"Unclosed quote",
            "sequenceDiagram\n  Alice->>",
            "pie\n  title Empty pie",
            "not a valid diagram at all {{{",
        ];
        for src in cases {
            assert!(
                validate_and_summarize(src).is_err(),
                "expected rejection for: {src:?}"
            );
        }
    }

    #[test]
    fn rejects_inputs_over_byte_line_node_edge_and_subgraph_limits() {
        let over_bytes = format!("flowchart LR\n  A[{}] --> B", "x".repeat(MAX_SOURCE_BYTES));
        assert_eq!(
            validate_and_summarize(&over_bytes),
            Err(RejectReason::TooLargeBytes)
        );

        let mut over_lines = String::from("flowchart TD\n");
        for i in 0..=MAX_SOURCE_LINES {
            over_lines.push_str(&format!("  %% line {i}\n"));
        }
        over_lines.push_str("  A --> B\n");
        assert_eq!(
            validate_and_summarize(&over_lines),
            Err(RejectReason::TooManyLines)
        );

        let mut over_nodes = String::from("flowchart LR\n");
        for i in 0..=MAX_NODES {
            over_nodes.push_str(&format!("  N{i}[N{i}]\n"));
        }
        assert_eq!(
            validate_and_summarize(&over_nodes),
            Err(RejectReason::TooManyNodes)
        );

        let mut over_edges = String::from("flowchart LR\n");
        for i in 0..165 {
            over_edges.push_str(&format!("  N{} --> N{}\n", i % 15, (i + 1) % 15));
        }
        assert_eq!(
            validate_and_summarize(&over_edges),
            Err(RejectReason::TooManyEdges)
        );

        let mut over_subgraphs = String::from("flowchart TD\n");
        for i in 0..26 {
            over_subgraphs.push_str(&format!("  subgraph S{i}\n  N{i}\n  end\n"));
        }
        assert_eq!(
            validate_and_summarize(&over_subgraphs),
            Err(RejectReason::TooManySubgraphs)
        );
    }

    #[test]
    fn hostile_svg_image_loads_are_blocked_for_both_files_and_data_uris() {
        let tmp = std::env::temp_dir().join("zn-diagram-secret-probe.png");
        // Write a tiny valid red 1x1 PNG to disk; usvg must refuse to read it.
        let mut probe_pix = resvg::tiny_skia::Pixmap::new(1, 1).unwrap();
        probe_pix.fill(resvg::tiny_skia::Color::from_rgba8(255, 0, 0, 255));
        let png_bytes = probe_pix.encode_png().unwrap();
        std::fs::write(&tmp, &png_bytes).unwrap();

        let file_href = tmp.to_string_lossy().replace('\\', "/");
        let svg_file = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="16" height="16">
              <rect width="16" height="16" fill="\#ffffff"/>
              <image width="16" height="16" xlink:href="{file_href}"/>
            </svg>"#
        )
        .replace(r"\#", "#");
        let out_file = rasterize_svg(&svg_file, "Inter", 1.0).expect("rasterizes safely");
        let _ = std::fs::remove_file(&tmp);
        // Every pixel must remain white, proving the red file was not loaded.
        assert!(
            out_file
                .pixmap
                .pixels()
                .iter()
                .all(|p| p.red() == 255 && p.green() == 255 && p.blue() == 255),
            "usvg loaded a local file image"
        );

        // Also verify data: URI images are blocked (valid base64 1x1 red PNG).
        let svg_data = r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="16" height="16">
          <rect width="16" height="16" fill="#ffffff"/>
          <image width="16" height="16" xlink:href="data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg=="/>
        </svg>"##;
        let out_data = rasterize_svg(svg_data, "Inter", 1.0).expect("rasterizes safely");
        assert!(
            out_data
                .pixmap
                .pixels()
                .iter()
                .all(|p| p.red() == 255 && p.green() == 255 && p.blue() == 255),
            "usvg loaded a data URI image"
        );
    }

    #[test]
    fn hostile_mermaid_with_bidi_script_and_click_is_sanitized() {
        let hostile = "flowchart LR\n  A[\u{202E}Evil<script>alert(1)</script>] --> B[Safe]\n  click A \"https://evil.example/steal\" \"tip\"";
        let meta = validate_and_summarize(hostile).expect("sanitized diagram still valid");
        assert!(!meta.sanitized_source.contains('\u{202E}'));
        assert!(!meta.accessible_label.contains('\u{202E}'));
        let pix = render_to_pixmap(&meta.sanitized_source, &test_palette(false), 1.0)
            .expect("rasterizes safely");
        assert!(pix.pixmap.width() > 0 && pix.pixmap.height() > 0);
    }

    #[test]
    fn rejects_absurd_svg_picture_sizes_and_caps_raster_budget() {
        let huge_svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="99999" height="99999"><rect width="10" height="10"/></svg>"#;
        assert!(rasterize_svg(huge_svg, "Inter", 1.0).is_err());

        let (w, h) = bounded_raster_dimensions(3600.0, 2400.0, 2.0).expect("bounded");
        assert!(w <= MAX_RASTER_SIDE_PX && h <= MAX_RASTER_SIDE_PX);
        assert!((w as u64) * (h as u64) <= MAX_RASTER_PIXELS);
    }

    #[test]
    fn fits_pane_width_and_switches_to_horizontal_scroll_when_too_wide() {
        let small = fit_diagram_size(320.0, 160.0, 400.0);
        assert!(!small.scrolls_horizontally);
        assert_eq!(small.draw_width, 320.0);
        assert_eq!(small.draw_height, 160.0);

        let medium = fit_diagram_size(360.0, 180.0, 260.0);
        assert!(!medium.scrolls_horizontally);
        assert!((medium.draw_width - 260.0).abs() < 0.01);
        assert!((medium.draw_height - 130.0).abs() < 0.01);

        let wide = fit_diagram_size(1100.0, 220.0, 240.0);
        assert!(wide.scrolls_horizontally);
        assert!((wide.draw_width - 1100.0 * MIN_READABLE_SCALE).abs() < 0.5);
        assert!((wide.draw_height - 220.0 * MIN_READABLE_SCALE).abs() < 0.5);
    }

    #[test]
    fn accessible_label_uses_diagram_words_without_jargon() {
        let meta = validate_and_summarize(COMMON_KINDS[0].2).expect("valid");
        assert!(meta.accessible_label.starts_with("Flowchart:"));
        assert!(meta.accessible_label.contains("Screen titles"));
        assert!(meta.accessible_label.contains("Extract data"));
    }

    #[test]
    fn byte_bounded_cache_evicts_and_separates_by_source_palette_and_scale() {
        let cache = DiagramCache::with_max_bytes(2048);
        let light = test_palette(false);
        let dark = test_palette(true);
        let k1 = RenderKey {
            source: Arc::from("flowchart LR\n A-->B"),
            palette: light.clone(),
            scale_hundredths: 100,
        };
        let k2 = RenderKey {
            source: Arc::from("flowchart LR\n A-->B"),
            palette: dark,
            scale_hundredths: 100,
        };
        let k3 = RenderKey {
            source: Arc::from("flowchart LR\n A-->B"),
            palette: light,
            scale_hundredths: 200,
        };

        cache.insert(k1.clone(), CachedDiagram::Failed);
        cache.insert(k2.clone(), CachedDiagram::TimedOut);
        assert!(matches!(cache.get(&k1), Some(CachedDiagram::Failed)));
        assert!(matches!(cache.get(&k2), Some(CachedDiagram::TimedOut)));
        assert!(cache.get(&k3).is_none());

        // Inserting entries that exceed the byte limit must keep total weight bounded.
        for i in 0..40 {
            let key = RenderKey {
                source: Arc::from(format!("flowchart LR\n N{i}-->M{i}")),
                palette: test_palette(false),
                scale_hundredths: 100,
            };
            cache.insert(key, CachedDiagram::Failed);
        }
        assert!(cache.weight() <= 2048);
        let _ = (Size::<Pixels>::default(), rgb(0xFFFFFF));
    }

    #[test]
    fn background_pool_caps_concurrent_drawings_at_two() {
        let peak = measure_pool_concurrency_for_test(6, Duration::from_millis(25));
        assert!((1..=MAX_CONCURRENT_DRAWS).contains(&peak));
    }

    #[test]
    fn slow_drawing_times_out_in_favour_of_source() {
        let outcome =
            run_with_timeout_for_test(Duration::from_millis(250), Duration::from_millis(30));
        assert!(matches!(outcome, CachedDiagram::TimedOut));
    }

    #[gpui::test]
    fn diagram_entry_returns_some_for_valid_and_none_for_invalid_or_over_limit(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            let _ = ely_core::init(cx);
            assert!(diagram("ok".into(), COMMON_KINDS[0].2, cx).is_some());
            assert!(diagram("broken".into(), "flowchart LR\n  A -->", cx).is_none());
            assert!(diagram("empty".into(), "   ", cx).is_none());
            let too_big = format!("flowchart LR\n  A[{}] --> B", "a".repeat(MAX_SOURCE_BYTES));
            assert!(diagram("big".into(), &too_big, cx).is_none());
        });
    }
}
