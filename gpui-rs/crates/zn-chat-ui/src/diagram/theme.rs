//! Derives Mermaid colors, typography, and SVG post-fixes from Zinc's active theme.

use ely_core::theme::{ActiveTheme, Mix};
use gpui::{App, Hsla, SharedString};
use mermaid_rs_renderer::{DiagramKind, LayoutConfig, Theme as MermaidTheme};

/// Compact, hashable snapshot of the Zinc theme tokens that affect diagram pixels.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub struct DiagramPalette {
    pub dark: bool,
    pub font_family: SharedString,
    pub surface: u32,
    pub sunken: u32,
    pub overlay: u32,
    pub hover: u32,
    pub active: u32,
    pub border: u32,
    pub border_strong: u32,
    pub fg: u32,
    pub fg_muted: u32,
    pub fg_subtle: u32,
    pub accent: u32,
    pub on_accent: u32,
    pub warning: u32,
    pub warning_subtle: u32,
    pub chart: [u32; 8],
}

impl DiagramPalette {
    /// Reads Zinc's current light or dark colors and UI font from `cx.theme()`.
    pub fn from_app(cx: &App) -> Self {
        let theme = cx.theme();
        let c = &theme.colors;
        Self {
            dark: theme.is_dark(),
            font_family: sanitize_font_family(&theme.font_family),
            surface: hsla_to_rgb24(c.surface),
            sunken: hsla_to_rgb24(c.sunken),
            overlay: hsla_to_rgb24(c.overlay),
            hover: hsla_to_rgb24(c.hover),
            active: hsla_to_rgb24(c.active),
            border: hsla_to_rgb24(c.border),
            border_strong: hsla_to_rgb24(c.border_strong),
            fg: hsla_to_rgb24(c.fg),
            fg_muted: hsla_to_rgb24(c.fg_muted),
            fg_subtle: hsla_to_rgb24(c.fg_subtle),
            accent: hsla_to_rgb24(c.accent),
            on_accent: hsla_to_rgb24(c.on_accent),
            warning: hsla_to_rgb24(c.warning),
            warning_subtle: hsla_to_rgb24(c.warning_subtle),
            chart: c.chart.map(hsla_to_rgb24),
        }
    }

    /// Builds a `mermaid_rs_renderer::Theme` and `LayoutConfig` styled in Zinc's palette and font.
    pub fn build_options(&self) -> (MermaidTheme, LayoutConfig) {
        let surface = rgb24_to_hsla(self.surface);
        let sunken = rgb24_to_hsla(self.sunken);
        let overlay = rgb24_to_hsla(self.overlay);
        let hover = rgb24_to_hsla(self.hover);
        let active = rgb24_to_hsla(self.active);
        let border = rgb24_to_hsla(self.border);
        let border_strong = rgb24_to_hsla(self.border_strong);
        let fg = rgb24_to_hsla(self.fg);
        let fg_muted = rgb24_to_hsla(self.fg_muted);
        let accent = rgb24_to_hsla(self.accent);
        let on_accent = rgb24_to_hsla(self.on_accent);
        let warning = rgb24_to_hsla(self.warning);
        let warning_subtle = rgb24_to_hsla(self.warning_subtle);
        let chart = self.chart.map(rgb24_to_hsla);

        // Node fill stays calm and distinct from the card background in both modes.
        let node_fill = if self.dark {
            overlay.mix(&hover, 0.45)
        } else {
            surface.mix(&sunken, 0.72)
        };
        let secondary_fill = if self.dark {
            hover.mix(&active, 0.5)
        } else {
            sunken.mix(&active, 0.55)
        };
        let cluster_fill = if self.dark {
            surface.mix(&sunken, 0.65)
        } else {
            sunken
        };
        let line_color = fg_muted;
        let actor_line = border_strong;
        let note_border = warning.mix(&border_strong, 0.45);
        let activation_fill = if self.dark {
            surface.mix(&accent, 0.24)
        } else {
            surface.mix(&accent, 0.14)
        };
        let activation_border = accent.mix(&border_strong, 0.35);

        let pie_colors = self.derive_pie_colors(surface, &chart);
        let pie_section_ink = if self.dark {
            rgb24_hex(self.fg)
        } else {
            "#ffffff".to_owned()
        };

        let git_colors = std::array::from_fn(|i| hsla_hex(chart[i % chart.len()]));
        let git_inv_colors = std::array::from_fn(|_| hsla_hex(surface));
        let git_branch_label_colors = std::array::from_fn(|_| hsla_hex(on_accent));

        let font_stack = format!(
            "\"{}\", \"Inter\", \"IBM Plex Sans\", sans-serif",
            self.font_family
        );

        let mut theme = if self.dark {
            MermaidTheme::dark()
        } else {
            MermaidTheme::modern()
        };
        theme.font_family = font_stack;
        theme.font_size = 13.5;
        theme.background = hsla_hex(surface);
        theme.primary_color = hsla_hex(node_fill);
        theme.primary_text_color = hsla_hex(fg);
        theme.primary_border_color = hsla_hex(border_strong);
        theme.line_color = hsla_hex(line_color);
        theme.secondary_color = hsla_hex(secondary_fill);
        theme.tertiary_color = hsla_hex(cluster_fill);
        theme.edge_label_background = hsla_hex(surface);
        theme.cluster_background = hsla_hex(cluster_fill);
        theme.cluster_border = hsla_hex(border);
        theme.text_color = hsla_hex(fg);
        theme.sequence_actor_fill = hsla_hex(node_fill);
        theme.sequence_actor_border = hsla_hex(border_strong);
        theme.sequence_actor_line = hsla_hex(actor_line);
        theme.sequence_note_fill = hsla_hex(warning_subtle);
        theme.sequence_note_border = hsla_hex(note_border);
        theme.sequence_activation_fill = hsla_hex(activation_fill);
        theme.sequence_activation_border = hsla_hex(activation_border);
        theme.git_colors = git_colors;
        theme.git_inv_colors = git_inv_colors;
        theme.git_branch_label_colors = git_branch_label_colors;
        theme.git_commit_label_color = hsla_hex(fg);
        theme.git_commit_label_background = hsla_hex(node_fill);
        theme.git_tag_label_color = hsla_hex(fg);
        theme.git_tag_label_background = hsla_hex(secondary_fill);
        theme.git_tag_label_border = hsla_hex(border_strong);
        theme.pie_colors = pie_colors;
        theme.pie_title_text_size = 16.0;
        theme.pie_title_text_color = hsla_hex(fg);
        theme.pie_section_text_size = 12.5;
        theme.pie_section_text_color = pie_section_ink;
        theme.pie_legend_text_size = 13.0;
        theme.pie_legend_text_color = hsla_hex(fg);
        theme.pie_stroke_color = hsla_hex(surface);
        theme.pie_stroke_width = 1.5;
        theme.pie_outer_stroke_width = 1.2;
        theme.pie_outer_stroke_color = hsla_hex(border);
        theme.pie_opacity = 0.92;

        let mut layout = LayoutConfig::default();
        // Keep exact numeric SVG width and height so usvg never collapses 100% to 100 px.
        layout.mindmap.use_max_width = false;
        layout.pie.use_max_width = false;
        layout.gitgraph.use_max_width = false;
        layout.c4.use_max_width = false;

        // Style mind maps with Zinc's accent root and soft chart-tinted branches.
        let tint_amount = if self.dark { 0.24 } else { 0.14 };
        layout.mindmap.root_fill = Some(hsla_hex(accent));
        layout.mindmap.root_text = Some(hsla_hex(on_accent));
        layout.mindmap.section_colors = chart
            .iter()
            .take(6)
            .map(|hue| hsla_hex(surface.mix(hue, tint_amount)))
            .collect();
        layout.mindmap.section_label_colors = vec![hsla_hex(fg)];
        layout.mindmap.section_line_colors = chart
            .iter()
            .take(6)
            .map(|hue| hsla_hex(hue.mix(&border_strong, 0.35)))
            .collect();

        (theme, layout)
    }

    /// Harmonizes hardcoded colors emitted by `mermaid-rs-renderer` for timeline and gantt.
    pub fn harmonize_svg(&self, kind: DiagramKind, mut svg: String) -> String {
        let surface = rgb24_to_hsla(self.surface);
        let border = rgb24_to_hsla(self.border);
        let chart = self.chart.map(rgb24_to_hsla);

        match kind {
            DiagramKind::Timeline => {
                // Timeline boxes hardcode six light pastels that break contrast in dark mode.
                const HARDCODED: [&str; 6] = [
                    "#ECECFF", "#FFE6CC", "#D5E8D4", "#F8CECC", "#FFF2CC", "#E1D5E7",
                ];
                let tint = if self.dark { 0.24 } else { 0.14 };
                for (i, raw) in HARDCODED.iter().enumerate() {
                    let replacement = hsla_hex(surface.mix(&chart[i % chart.len()], tint));
                    svg = svg.replace(
                        &format!("fill=\"{raw}\""),
                        &format!("fill=\"{replacement}\""),
                    );
                }
            }
            DiagramKind::Gantt => {
                // Gantt grid lines hardcode light slate #E2E8F0.
                let grid = hsla_hex(border);
                svg = svg.replace("stroke=\"#E2E8F0\"", &format!("stroke=\"{grid}\""));
            }
            DiagramKind::Quadrant => {
                const HARDCODED: [&str; 4] = ["#ECECFF", "#f1f1ff", "#f6f6ff", "#fbfbff"];
                let tints = if self.dark {
                    [0.14_f32, 0.10, 0.06, 0.03]
                } else {
                    [0.10_f32, 0.07, 0.04, 0.02]
                };
                let accent = rgb24_to_hsla(self.accent);
                for (raw, t) in HARDCODED.iter().zip(tints) {
                    let replacement = hsla_hex(surface.mix(&accent, t));
                    svg = svg.replace(
                        &format!("fill=\"{raw}\""),
                        &format!("fill=\"{replacement}\""),
                    );
                }
            }
            _ => {}
        }
        svg
    }

    fn derive_pie_colors(&self, surface: Hsla, chart: &[Hsla; 8]) -> [String; 12] {
        std::array::from_fn(|i| {
            let base = chart[i % chart.len()];
            let color = if i < chart.len() {
                if self.dark {
                    base.mix(&surface, 0.18)
                } else {
                    base
                }
            } else {
                base.mix(&surface, 0.34)
            };
            hsla_hex(color)
        })
    }
}

fn sanitize_font_family(raw: &str) -> SharedString {
    let cleaned: String = raw
        .chars()
        .filter(|&c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'))
        .take(64)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "Inter".into()
    } else {
        trimmed.to_owned().into()
    }
}

fn hsla_to_rgb24(color: Hsla) -> u32 {
    let rgb = color.to_rgb();
    let ch = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
    (ch(rgb.r) << 16) | (ch(rgb.g) << 8) | ch(rgb.b)
}

fn rgb24_to_hsla(rgb24: u32) -> Hsla {
    gpui::rgb(rgb24).into()
}

fn rgb24_hex(rgb24: u32) -> String {
    format!("#{rgb24:06x}")
}

fn hsla_hex(color: Hsla) -> String {
    rgb24_hex(hsla_to_rgb24(color))
}
