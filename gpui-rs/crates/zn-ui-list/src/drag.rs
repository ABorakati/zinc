use gpui::{
    Context, FontWeight, IntoElement, ParentElement, Render, Styled, Window, div, px,
};
use zn_ui_state::{AppState, DragItemsPayload, ItemSummary};
use zn_ui_theme::{ThemeTokens, icon, mix_hsla, with_alpha};

/// Build a GPUI drag payload for an item (dragging the full multi-selection when
/// the dragged item is already part of a multi-item selection).
pub fn build_drag_payload(st: &AppState, item: &ItemSummary) -> DragItemsPayload {
    let keys = if st.is_selected(&item.key) && st.selected_keys.len() > 1 {
        st.selected_keys.clone()
    } else {
        vec![item.key.clone()]
    };
    let label = if keys.len() > 1 {
        format!("Dragging {} items", keys.len())
    } else {
        let trimmed = item.title.trim();
        if trimmed.is_empty() {
            "Dragging 1 item".to_owned()
        } else if trimmed.chars().count() > 42 {
            let mut s: String = trimmed.chars().take(41).collect();
            s.push('…');
            s
        } else {
            trimmed.to_owned()
        }
    };
    DragItemsPayload { keys, label }
}

/// Crisp Quiet Paper floating drag-ghost pill rendered under the cursor during item drags.
pub struct DragGhostView {
    pub count: usize,
    pub label: String,
    pub quick_copy: bool,
}

impl DragGhostView {
    pub fn new(payload: &DragItemsPayload, quick_copy: bool) -> Self {
        Self {
            count: payload.keys.len().max(1),
            label: payload.label.clone(),
            quick_copy,
        }
    }
}

impl Render for DragGhostView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<ThemeTokens>();
        let count_line = if self.quick_copy {
            if self.count == 1 {
                "Quick Copy 1 item".to_owned()
            } else {
                format!("Quick Copy {} items", self.count)
            }
        } else if self.count == 1 {
            "Dragging 1 item".to_owned()
        } else {
            format!("Dragging {} items", self.count)
        };

        let icon_name = if self.quick_copy {
            "quote"
        } else {
            "grip-vertical"
        };

        let mut pill = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .max_w(px(300.))
            .rounded_full()
            .border_1()
            .border_color(with_alpha(theme.primary, 0.42))
            .bg(mix_hsla(theme.primary, 0.08, theme.card))
            .px(px(12.))
            .py(px(6.))
            .shadow(theme.raised_shadow())
            .font_family(theme.font_sans.clone())
            .child(icon(icon_name, 14., theme.primary))
            .child(
                div()
                    .flex_none()
                    .text_size(px(12.5 * theme.scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.foreground)
                    .whitespace_nowrap()
                    .child(count_line),
            );

        if self.count == 1 && !self.label.is_empty() && self.label != "Dragging 1 item" {
            pill = pill.child(
                div()
                    .min_w_0()
                    .max_w(px(170.))
                    .text_size(px(12. * theme.scale))
                    .text_color(theme.muted_foreground)
                    .truncate()
                    .child(self.label.clone()),
            );
        }

        pill
    }
}
