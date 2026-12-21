//! Where a popup menu goes and how tall it may be. A menu never runs off the window: when its
//! entries do not fit it gets the room on the side of the click that has more, and scrolls.
//! The same numbers drive the arrow-key highlight (`AppState::menu_navigate`).

use crate::types::PopupMenuItem;

/// Space kept free between a menu and the window edge.
pub const MENU_EDGE: f32 = 8.0;
/// Padding (4 + 4) and border (1 + 1) around the entries.
pub const MENU_CHROME: f32 = 10.0;
/// Vertical inset from a panel's top edge to its first entry (1px border + 4px padding).
pub const MENU_TOP_INSET: f32 = 5.0;
/// Horizontal overlap between a parent menu panel and its cascading submenu.
pub const SUBMENU_OVERLAP: f32 = 4.0;
/// The narrowest and widest a menu is drawn.
pub const MENU_MIN_WIDTH: f32 = 180.0;
pub const MENU_MAX_WIDTH: f32 = 380.0;
/// A menu shorter than this is not worth squeezing into a small corner: it takes the window instead.
const MIN_SCROLLING_HEIGHT: f32 = 160.0;

const ROW_HEIGHT: f32 = 30.0;
const SEPARATOR_HEIGHT: f32 = 9.0;
const HEADING_HEIGHT: f32 = 26.0;

/// A box that holds text: unchanged up to a `theme.scale` of 1.2 (a text size of about 16), then
/// growing with the text, as `grow` does in `zn-ui-chrome`.
fn grow(scale: f32, size: f32) -> f32 {
    size * (scale / 1.2).max(1.0)
}

/// Height of one entry as drawn at `scale` (`theme.scale`).
pub fn item_height(item: &PopupMenuItem, scale: f32) -> f32 {
    match item {
        PopupMenuItem::Separator => SEPARATOR_HEIGHT,
        PopupMenuItem::Heading(_) => grow(scale, HEADING_HEIGHT),
        PopupMenuItem::Action { .. } => grow(scale, ROW_HEIGHT),
    }
}

/// Height of the menu with every entry showing, border and padding included.
pub fn full_height(items: &[PopupMenuItem], scale: f32) -> f32 {
    MENU_CHROME
        + items
            .iter()
            .map(|item| item_height(item, scale))
            .sum::<f32>()
}

/// Where the menu goes: its top left corner and its outer size.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MenuPlacement {
    pub left: f32,
    pub top: f32,
    pub width: f32,
    /// Outer height. Never more than the window minus the edge space.
    pub height: f32,
    /// The entries are taller than `height`: the menu scrolls.
    pub scrolls: bool,
    /// The menu sits above the click point because there was more room there.
    pub opens_up: bool,
}

/// Place a menu opened at `(x, y)` in a window of `window` size.
///
/// - It fits below the point: it opens there.
/// - It fits above: it opens upward.
/// - It fits the window but neither side: it slides up or down until it fits.
/// - It is taller than the window: it takes the side with more room and scrolls.
pub fn place_menu(x: f32, y: f32, width: f32, full: f32, window: (f32, f32)) -> MenuPlacement {
    let (win_w, win_h) = window;
    let width = width.clamp(MENU_MIN_WIDTH, MENU_MAX_WIDTH);
    let left = x.clamp(MENU_EDGE, (win_w - width - MENU_EDGE).max(MENU_EDGE));
    let usable = (win_h - 2.0 * MENU_EDGE).max(0.0);
    // The click point, kept inside the window edge space.
    let y = y.clamp(MENU_EDGE, (win_h - MENU_EDGE).max(MENU_EDGE));
    let below = (win_h - y - MENU_EDGE).max(0.0);
    let above = (y - MENU_EDGE).max(0.0);

    let (top, height, opens_up) = if full <= below {
        (y, full, false)
    } else if full <= above {
        (y - full, full, true)
    } else if full <= usable {
        (y.clamp(MENU_EDGE, win_h - MENU_EDGE - full), full, false)
    } else {
        let side_up = above > below;
        let room = if side_up { above } else { below };
        if room < MIN_SCROLLING_HEIGHT.min(usable) {
            (MENU_EDGE, usable, false)
        } else if side_up {
            (MENU_EDGE, room, true)
        } else {
            (y, room, false)
        }
    };
    MenuPlacement {
        left,
        top,
        width,
        height,
        scrolls: full > height + 0.5,
        opens_up,
    }
}

/// Place a cascading popout submenu beside its `parent` panel, aligned with `anchor_y` (the top
/// edge of the parent row in window coordinates).
///
/// Opens to the right of `parent` when it fits, flips to the left when it would overflow the
/// right edge, and clamps/scrolls vertically inside the window edge space.
pub fn place_submenu(
    parent: MenuPlacement,
    anchor_y: f32,
    width: f32,
    full: f32,
    window: (f32, f32),
) -> MenuPlacement {
    let (win_w, win_h) = window;
    let width = width.clamp(MENU_MIN_WIDTH, MENU_MAX_WIDTH);
    let right_x = parent.left + parent.width - SUBMENU_OVERLAP;
    let left_x = parent.left - width + SUBMENU_OVERLAP;
    let fits_right = right_x + width <= win_w - MENU_EDGE + 0.5;
    let fits_left = left_x >= MENU_EDGE - 0.5;
    let left = if fits_right {
        right_x
    } else if fits_left {
        left_x
    } else {
        let room_right = (win_w - MENU_EDGE - right_x).max(0.0);
        let room_left = (parent.left + SUBMENU_OVERLAP - MENU_EDGE).max(0.0);
        let raw = if room_right >= room_left {
            right_x
        } else {
            left_x
        };
        raw.clamp(MENU_EDGE, (win_w - width - MENU_EDGE).max(MENU_EDGE))
    };

    let usable = (win_h - 2.0 * MENU_EDGE).max(0.0);
    let desired_top =
        (anchor_y - MENU_TOP_INSET).clamp(MENU_EDGE, (win_h - MENU_EDGE).max(MENU_EDGE));
    let (top, height, opens_up) = if full <= usable {
        let clamped_top = desired_top.min((win_h - MENU_EDGE - full).max(MENU_EDGE));
        (clamped_top, full, clamped_top + 0.5 < desired_top)
    } else {
        (MENU_EDGE, usable, false)
    };

    MenuPlacement {
        left,
        top,
        width,
        height,
        scrolls: full > height + 0.5,
        opens_up,
    }
}

/// The width a menu is drawn at, from its requested width and its longest entry.
pub fn menu_width(requested: f32, items: &[PopupMenuItem], scale: f32) -> f32 {
    let has_lead = items.iter().any(|it| match it {
        PopupMenuItem::Action {
            label,
            icon,
            checked,
            ..
        } => icon.is_some() || *checked || label.starts_with('‹'),
        _ => false,
    });
    let auto = items
        .iter()
        .map(|it| match it {
            PopupMenuItem::Action {
                label, shortcut, ..
            } => {
                let lead_w = if has_lead { 24.0 } else { 0.0 };
                let (display_label, trail_w) = if let Some(rest) = label.strip_prefix('‹') {
                    (rest.trim_start(), 0.0)
                } else if let Some(rest) = label.strip_suffix('›') {
                    (rest.trim_end(), 22.0)
                } else {
                    (label.as_str(), 0.0)
                };
                let label_w = display_label.chars().count() as f32 * 7.8 * scale;
                let sc_w = shortcut
                    .as_ref()
                    .map_or(0.0, |s| 18.0 + s.chars().count() as f32 * 6.8 * scale);
                lead_w + label_w + sc_w + trail_w + 38.0
            }
            PopupMenuItem::Heading(text) => text.chars().count() as f32 * 7.2 * scale + 24.0,
            PopupMenuItem::Separator => 0.0,
        })
        .fold(MENU_MIN_WIDTH, f32::max);
    requested.max(auto).clamp(MENU_MIN_WIDTH, MENU_MAX_WIDTH)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_grow_with_large_text_only() {
        let items = [
            PopupMenuItem::Heading("Sort".into()),
            PopupMenuItem::Separator,
        ];
        assert_eq!(full_height(&items, 1.0), MENU_CHROME + 26.0 + 9.0);
        // A 20px interface: text rows grow, the separator line does not.
        let scale = 20.0 / 13.0;
        assert_eq!(item_height(&items[0], scale), 26.0 * (scale / 1.2));
        assert_eq!(item_height(&items[1], scale), 9.0);
    }

    #[test]
    fn short_menu_opens_at_the_click() {
        let p = place_menu(100.0, 100.0, 220.0, 200.0, (800.0, 600.0));
        assert_eq!((p.top, p.height, p.scrolls, p.opens_up), (100.0, 200.0, false, false));
    }

    #[test]
    fn menu_opens_upward_when_only_the_top_has_room() {
        let p = place_menu(100.0, 500.0, 220.0, 300.0, (800.0, 600.0));
        assert!(p.opens_up && !p.scrolls);
        assert_eq!(p.top + p.height, 500.0);
    }

    #[test]
    fn tall_menu_never_exceeds_the_window_and_scrolls() {
        for win_h in [240.0, 400.0, 600.0, 900.0] {
            for y in [0.0, 10.0, win_h / 2.0, win_h - 5.0, win_h + 40.0] {
                let p = place_menu(10.0, y, 220.0, 1500.0, (800.0, win_h));
                assert!(p.height <= win_h - 2.0 * MENU_EDGE + 0.01, "height {} in {win_h}", p.height);
                assert!(p.top >= MENU_EDGE - 0.01, "top {} in {win_h}", p.top);
                assert!(p.top + p.height <= win_h - MENU_EDGE + 0.01, "bottom in {win_h} at {y}");
                assert!(p.scrolls);
            }
        }
    }

    #[test]
    fn medium_menu_slides_to_fit_without_scrolling() {
        let p = place_menu(10.0, 300.0, 220.0, 500.0, (800.0, 600.0));
        assert!(!p.scrolls);
        assert!(p.top >= MENU_EDGE && p.top + p.height <= 600.0 - MENU_EDGE);
    }

    #[test]
    fn menu_stays_inside_the_window_sideways() {
        let p = place_menu(790.0, 10.0, 400.0, 100.0, (800.0, 600.0));
        assert!(p.left + p.width <= 800.0 - MENU_EDGE + 0.01);
    }

    #[test]
    fn submenu_opens_to_the_right_aligned_with_parent_row() {
        let parent = place_menu(100.0, 100.0, 220.0, 240.0, (1000.0, 700.0));
        let sub = place_submenu(parent, 165.0, 200.0, 150.0, (1000.0, 700.0));
        assert_eq!(sub.left, parent.left + parent.width - SUBMENU_OVERLAP);
        assert_eq!(sub.top, 165.0 - MENU_TOP_INSET);
        assert!(!sub.scrolls);
    }

    #[test]
    fn submenu_flips_to_the_left_near_right_window_edge() {
        let parent = place_menu(620.0, 100.0, 220.0, 240.0, (860.0, 700.0));
        let sub = place_submenu(parent, 165.0, 200.0, 150.0, (860.0, 700.0));
        assert_eq!(sub.left, parent.left - sub.width + SUBMENU_OVERLAP);
        assert!(sub.left >= MENU_EDGE);
        assert!(sub.left + sub.width <= parent.left + SUBMENU_OVERLAP + 0.01);
    }

    #[test]
    fn tall_submenu_clamps_and_scrolls_inside_window() {
        let parent = place_menu(100.0, 100.0, 220.0, 240.0, (1000.0, 500.0));
        let sub = place_submenu(parent, 400.0, 200.0, 900.0, (1000.0, 500.0));
        assert!(sub.scrolls);
        assert_eq!(sub.top, MENU_EDGE);
        assert_eq!(sub.height, 500.0 - 2.0 * MENU_EDGE);
    }
}
