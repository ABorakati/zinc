use std::cell::RefCell;
use std::rc::Rc;

use gpui::{
    Context, FontWeight, IntoElement, ParentElement, Render, Styled, Window, div, px,
};
use zn_ui_state::{AppState, DragItemsPayload};
use zn_ui_theme::{ThemeTokens, icon, mix_hsla, with_alpha};

/// Per-view hover/press arming state for multi-item drags.
///
/// GPUI's `.on_drag(value, ...)` takes `DragItemsPayload` eagerly at render time, and drop
/// targets expect `DragItemsPayload` directly. When many items are selected, cloning
/// `st.selected_keys` into every visible row on every render frame is O(visible * N).
/// Instead, only the single hovered or pressed row arms the full multi-selection payload;
/// all other visible rows allocate only their own single key.
#[derive(Clone, Default)]
pub(crate) struct MultiDragArm(Rc<RefCell<MultiDragArmInner>>);

#[derive(Default)]
struct MultiDragArmInner {
    hovered_key: Option<String>,
    pressed_key: Option<String>,
}

impl MultiDragArm {
    /// Whether `key` is currently armed to carry the full multi-selection drag payload.
    pub(crate) fn is_armed(&self, key: &str) -> bool {
        let inner = self.0.borrow();
        inner.hovered_key.as_deref() == Some(key) || inner.pressed_key.as_deref() == Some(key)
    }

    /// Update the hovered multi-selected row. Returns `true` when hover newly armed `key` so
    /// the caller can refresh the window before a drag begins.
    pub(crate) fn set_hovered(&self, key: &str, hovered: bool) -> bool {
        let mut inner = self.0.borrow_mut();
        if hovered {
            inner.pressed_key = None;
            if inner.hovered_key.as_deref() == Some(key) {
                return false;
            }
            inner.hovered_key = Some(key.to_owned());
            true
        } else {
            if inner.hovered_key.as_deref() == Some(key) {
                inner.hovered_key = None;
            }
            false
        }
    }

    /// Arm `key` on left mouse-down so drags started without a prior hover still carry
    /// the full multi-selection payload once repainted.
    pub(crate) fn set_pressed(&self, key: &str) {
        self.0.borrow_mut().pressed_key = Some(key.to_owned());
    }

    /// Clear any pressed arm once a click or drag starts.
    pub(crate) fn clear_pressed(&self) {
        self.0.borrow_mut().pressed_key = None;
    }

    /// Clear all armed state when multi-selection is no longer active.
    pub(crate) fn clear(&self) {
        let mut inner = self.0.borrow_mut();
        if inner.hovered_key.is_some() || inner.pressed_key.is_some() {
            inner.hovered_key = None;
            inner.pressed_key = None;
        }
    }
}

/// Build a GPUI drag payload for a visible item row without cloning `st.selected_keys`
/// into every visible row on every render frame. The drag ghost label is formatted lazily
/// inside the `.on_drag` callback via [`DragGhostView::for_drag`].
pub(crate) fn build_row_drag_payload(
    st: &AppState,
    item_key: &str,
    selected: bool,
    arm: &MultiDragArm,
) -> DragItemsPayload {
    let keys = if selected && st.selected_keys.len() > 1 && arm.is_armed(item_key) {
        st.selected_keys.clone()
    } else {
        vec![item_key.to_owned()]
    };
    DragItemsPayload {
        keys,
        label: String::new(),
    }
}

fn format_drag_label(count: usize, title: Option<&str>) -> String {
    use zn_i18n::{Arg, MsgId};
    if count > 1 {
        zn_ui_theme::tp(MsgId::ListDragItems, count as i64, &[("count", Arg::Int(count as i64))]).to_string()
    } else {
        let trimmed = title.unwrap_or("").trim();
        if trimmed.is_empty() {
            zn_ui_theme::tp(MsgId::ListDragItems, 1, &[("count", Arg::Int(1))]).to_string()
        } else if trimmed.chars().count() > 42 {
            let mut s: String = trimmed.chars().take(41).collect();
            s.push('…');
            s
        } else {
            trimmed.to_owned()
        }
    }
}

/// Crisp Quiet Paper floating drag-ghost pill rendered under the cursor during item drags.
pub struct DragGhostView {
    pub count: usize,
    pub label: String,
    pub quick_copy: bool,
}

impl DragGhostView {
    /// Construct the drag ghost lazily once a drag actually starts, resolving the single-item
    /// title on demand instead of formatting labels for every visible row on every frame.
    pub(crate) fn for_drag(
        payload: &DragItemsPayload,
        st: &AppState,
        item_index: usize,
        item_key: &str,
        quick_copy: bool,
    ) -> Self {
        let count = payload.keys.len().max(1);
        let label = if !payload.label.is_empty() {
            payload.label.clone()
        } else if count > 1 {
            format_drag_label(count, None)
        } else {
            let title = st
                .items
                .get(item_index)
                .filter(|it| it.key == item_key)
                .or_else(|| st.items.iter().find(|it| it.key == item_key))
                .map(|it| it.title.as_str());
            format_drag_label(1, title)
        };
        Self {
            count,
            label,
            quick_copy,
        }
    }
}

impl Render for DragGhostView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<ThemeTokens>();
        let count_line = if self.quick_copy {
            zn_ui_theme::tp(
                zn_i18n::MsgId::ListQuickCopyItems,
                self.count as i64,
                &[("count", zn_i18n::Arg::Int(self.count as i64))],
            )
        } else {
            zn_ui_theme::tp(
                zn_i18n::MsgId::ListDragItems,
                self.count as i64,
                &[("count", zn_i18n::Arg::Int(self.count as i64))],
            )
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
            .border_1().border_color(with_alpha(theme.foreground, 0.42))
            .bg(mix_hsla(theme.foreground, 0.08, theme.card))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multi_drag_arm_tracks_hover_press_and_clear() {
        let arm = MultiDragArm::default();
        assert!(!arm.is_armed("A"));

        assert!(arm.set_hovered("A", true));
        assert!(!arm.set_hovered("A", true), "redundant hover does not re-notify");
        assert!(arm.is_armed("A"));
        assert!(!arm.is_armed("B"));

        // Press keeps "A" armed even if hover leaves during pointer motion.
        arm.set_pressed("A");
        assert!(!arm.set_hovered("A", false));
        assert!(arm.is_armed("A"));

        arm.clear_pressed();
        assert!(!arm.is_armed("A"));

        arm.set_hovered("B", true);
        assert!(arm.is_armed("B"));
        arm.clear();
        assert!(!arm.is_armed("B"));
    }

    #[test]
    fn format_drag_label_handles_counts_empty_and_truncation() {
        assert_eq!(format_drag_label(5, None), "Dragging 5 items");
        assert_eq!(format_drag_label(1, None), "Dragging 1 item");
        assert_eq!(format_drag_label(1, Some("   ")), "Dragging 1 item");
        assert_eq!(format_drag_label(1, Some("Short title")), "Short title");
        let long = "A".repeat(60);
        let formatted = format_drag_label(1, Some(&long));
        assert!(formatted.ends_with('…'));
        assert_eq!(formatted.chars().count(), 42);
    }
}
