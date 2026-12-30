//! Headless GPUI UI tests for PDF reader zoom anchoring, Ctrl+wheel zoom, trackpad
//! pinch-to-zoom, and thumbnail sidebar following (Issue #27 / PR #28 + pinch-to-zoom).

use std::fs;
use std::time::Duration;

use gpui::{
    div, point, px, size, AppContext as _, Context, Entity, Focusable as _, IntoElement,
    KeyDownEvent, Keystroke, Modifiers, ParentElement as _, PinchEvent, Render, ScrollDelta,
    ScrollEvent, Styled as _, TestAppContext, TouchPhase, VisualTestContext, Window,
};
use zn_gpui_app::ZincApp;
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};
use zn_ui_reader::ReaderView;
use zn_ui_state::{ActiveTab, AppState, ReaderTabInfo};

/// Build a valid multi-page US Letter PDF (`612 x 792` pt) with `pages` blank pages.
pub(super) fn make_multi_page_pdf(pages: usize) -> Vec<u8> {
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    let mut add = |out: &mut Vec<u8>, body: String| {
        offsets.push(out.len());
        out.extend_from_slice(body.as_bytes());
    };
    add(
        &mut out,
        "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_owned(),
    );
    let kids: Vec<String> = (0..pages).map(|i| format!("{} 0 R", 3 + i)).collect();
    add(
        &mut out,
        format!(
            "2 0 obj\n<< /Type /Pages /Kids [{}] /Count {pages} >>\nendobj\n",
            kids.join(" ")
        ),
    );
    for i in 0..pages {
        add(
            &mut out,
            format!(
                "{} 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>\nendobj\n",
                3 + i
            ),
        );
    }
    let xref = out.len();
    let mut tail = format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1);
    for offset in &offsets {
        tail.push_str(&format!("{offset:010} 00000 n \n"));
    }
    tail.push_str(&format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        offsets.len() + 1
    ));
    out.extend_from_slice(tail.as_bytes());
    out
}

struct ReaderRig<'a> {
    cx: &'a mut VisualTestContext,
    reader: Entity<ReaderView>,
    _fixture: TempLibraryFixture,
    _env: EnvIsolationGuard,
}

/// The window's pixel density in these tests. The GPUI test window defaults to 2.0, which makes
/// every page raster ~4x larger and the tests several times slower. Nothing here reads pixel
/// sizes (they check zoom, anchors, scroll and bounds in logical pixels), so 1.0 is enough;
/// `pdf_ctrl_plus_variants_and_unfocused_tab_zoom` keeps 2.0 so deep zoom at HiDPI still runs.
const FAST_SCALE_FACTOR: f32 = 1.0;
const HIDPI_SCALE_FACTOR: f32 = 2.0;

fn open_multi_page_reader<'a>(
    cx: &'a mut TestAppContext,
    label: &str,
    pages: usize,
    width: f32,
    height: f32,
) -> ReaderRig<'a> {
    open_multi_page_reader_at(cx, label, pages, width, height, FAST_SCALE_FACTOR)
}

fn open_multi_page_reader_at<'a>(
    cx: &'a mut TestAppContext,
    label: &str,
    pages: usize,
    width: f32,
    height: f32,
    scale_factor: f32,
) -> ReaderRig<'a> {
    let fixture = TempLibraryFixture::empty(label).expect("temp library fixture");
    let env = EnvIsolationGuard::enter(Some(&fixture));
    let pdf_path = fixture.dir.join(format!("{label}.pdf"));
    fs::write(&pdf_path, make_multi_page_pdf(pages)).expect("write synthetic multi-page PDF");

    cx.executor().allow_parking();
    let app_state = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open temp library");
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let pdf_str = pdf_path.to_string_lossy().into_owned();
    let (reader, vcx) = cx.add_window_view(move |_, cx| {
        ReaderView::new(
            format!("ATT_{label}"),
            "Multi-Page Test PDF".to_owned(),
            Some(pdf_str),
            state,
            cx,
        )
    });
    vcx.simulate_scale_factor_change(scale_factor);
    vcx.simulate_resize(size(px(width), px(height)));

    for _ in 0..50 {
        vcx.run_until_parked();
        if vcx.read(|cx| reader.read(cx).is_ready_for_test()) {
            break;
        }
        vcx.executor().advance_clock(Duration::from_millis(100));
    }
    assert!(
        vcx.read(|cx| reader.read(cx).is_ready_for_test()),
        "synthetic multi-page PDF should finish loading"
    );
    assert_eq!(
        vcx.read(|cx| reader.read(cx).page_count_for_test()),
        pages,
        "loaded PDF page count must match generated pages"
    );

    reader.update(vcx, |v, cx| {
        v.set_reading_view(false, cx);
        v.set_sidebar_open_for_test(false, cx);
    });

    let mut rig = ReaderRig {
        cx: vcx,
        reader,
        _fixture: fixture,
        _env: env,
    };
    rig.draw_frame();
    rig
}

impl ReaderRig<'_> {
    fn draw_frame(&mut self) {
        self.cx.update(|window, cx| {
            let clear = window.draw(cx);
            clear.clear(cx);
        });
        self.cx.run_until_parked();
    }

    fn force_draw_frame(&mut self) {
        self.cx.update(|window, cx| {
            window.refresh();
            let clear = window.draw(cx);
            clear.clear(cx);
        });
        self.cx.run_until_parked();
    }

    fn focus_reader(&mut self) {
        let reader = self.reader.clone();
        self.cx.update(|window, cx| {
            reader.update(cx, |r, cx| r.focus_for_test(window, cx));
        });
    }

    fn zoom(&self) -> f32 {
        self.cx
            .read(|cx| self.reader.read(cx).effective_zoom_for_test())
    }

    fn zoom_mode(&self) -> &'static str {
        self.cx.read(|cx| self.reader.read(cx).zoom_mode_for_test())
    }

    fn anchor(&self, window_y: Option<f32>) -> (usize, f32) {
        self.cx
            .read(|cx| self.reader.read(cx).canvas_anchor_for_test(window_y))
            .expect("canvas layout should produce a document anchor")
    }

    fn scroll_to_mid_document(&mut self, target_page: usize, extra_px: f32) {
        let top = self
            .cx
            .read(|cx| self.reader.read(cx).page_scroll_top_for_test(target_page))
            .expect("target page should exist in canvas layout");
        self.reader.update(self.cx, |v, cx| {
            v.set_canvas_scroll_y_for_test(top + extra_px, cx)
        });
        self.draw_frame();
        self.cx.update(|window, cx| {
            window.simulate_next_frame(cx);
        });
        self.draw_frame();
    }

    fn click_selector(&mut self, selector: &'static str) {
        let bounds = self
            .cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("expected toolbar element `{selector}` to be rendered"));
        self.cx
            .simulate_click(bounds.center(), Modifiers::default());
        self.draw_frame();
    }
}

#[gpui::test]
fn pdf_zoom_buttons_and_keys_keep_reading_position(cx: &mut TestAppContext) {
    let mut r = open_multi_page_reader(cx, "zoom-buttons-and-keys", 16, 1200.0, 800.0);
    assert_eq!(r.zoom_mode(), "fit-width");

    // Scroll to the middle of the document and record the spot at viewport centre.
    r.scroll_to_mid_document(6, 220.0);
    let zoom_initial = r.zoom();
    let (anchor_page, anchor_frac) = r.anchor(None);
    assert!(
        (5..=9).contains(&anchor_page),
        "expected mid-document anchor page, got {anchor_page}"
    );

    // 1. Toolbar zoom-in button increases zoom without jumping away from the reading spot.
    r.click_selector("reader-zoom-in");
    let zoom_after_btn_in = r.zoom();
    assert_eq!(r.zoom_mode(), "custom");
    assert!(
        zoom_after_btn_in > zoom_initial * 1.10,
        "zoom-in button must increase zoom ({zoom_initial} -> {zoom_after_btn_in})"
    );
    let (p, f) = r.anchor(None);
    assert_eq!(p, anchor_page, "zoom-in button must stay on the same page");
    assert!(
        (f - anchor_frac).abs() < 0.05,
        "zoom-in button drifted within page: {anchor_frac} -> {f}"
    );

    // 2. Keyboard Ctrl+= zooms in further and keeps the reading spot anchored.
    r.focus_reader();
    r.cx.simulate_keystrokes("ctrl-=");
    r.draw_frame();
    let zoom_after_key_in = r.zoom();
    assert!(
        zoom_after_key_in > zoom_after_btn_in * 1.10,
        "Ctrl+= must increase zoom ({zoom_after_btn_in} -> {zoom_after_key_in})"
    );
    let (p, f) = r.anchor(None);
    assert_eq!(p, anchor_page, "Ctrl+= must stay on the same page");
    assert!(
        (f - anchor_frac).abs() < 0.05,
        "Ctrl+= drifted within page: {anchor_frac} -> {f}"
    );

    // 3. Keyboard Ctrl+- zooms out and keeps the reading spot anchored.
    r.cx.simulate_keystrokes("ctrl--");
    r.draw_frame();
    let zoom_after_key_out = r.zoom();
    assert!(
        zoom_after_key_out < zoom_after_key_in * 0.95,
        "Ctrl+- must decrease zoom ({zoom_after_key_in} -> {zoom_after_key_out})"
    );
    let (p, f) = r.anchor(None);
    assert_eq!(p, anchor_page, "Ctrl+- must stay on the same page");
    assert!(
        (f - anchor_frac).abs() < 0.05,
        "Ctrl+- drifted within page: {anchor_frac} -> {f}"
    );

    // 4. Toolbar zoom-out button zooms out again and keeps the reading spot anchored.
    r.click_selector("reader-zoom-out");
    let zoom_after_btn_out = r.zoom();
    assert!(
        zoom_after_btn_out < zoom_after_key_out * 0.95,
        "zoom-out button must decrease zoom ({zoom_after_key_out} -> {zoom_after_btn_out})"
    );
    let (p, f) = r.anchor(None);
    assert_eq!(p, anchor_page, "zoom-out button must stay on the same page");
    assert!(
        (f - anchor_frac).abs() < 0.05,
        "zoom-out button drifted within page: {anchor_frac} -> {f}"
    );

    // 5. Switching Custom -> Fit Width keeps the reading spot, and resizing the window in Fit
    //    Width rescales while preserving the reading spot.
    r.click_selector("reader-fit-toggle");
    assert_eq!(r.zoom_mode(), "fit-width");
    let zoom_wide = r.zoom();
    let (p, f) = r.anchor(None);
    assert_eq!(
        p, anchor_page,
        "returning to Fit Width must keep the same page"
    );
    assert!(
        (f - anchor_frac).abs() < 0.05,
        "returning to Fit Width drifted within page: {anchor_frac} -> {f}"
    );

    r.cx.simulate_resize(size(px(900.0), px(800.0)));
    r.force_draw_frame();
    let zoom_narrow = r.zoom();
    assert!(
        zoom_narrow < zoom_wide * 0.85,
        "narrowing window in Fit Width must reduce zoom ({zoom_wide} -> {zoom_narrow})"
    );
    let (p, f) = r.anchor(None);
    assert_eq!(p, anchor_page, "Fit Width resize must keep the same page");
    assert!(
        (f - anchor_frac).abs() < 0.06,
        "Fit Width resize drifted within page: {anchor_frac} -> {f}"
    );

    // 6. Toggling Fit Width -> Fit Page shows the middle page from its top.
    r.click_selector("reader-fit-toggle");
    assert_eq!(r.zoom_mode(), "fit-page");
    let cur_page = r.cx.read(|cx| r.reader.read(cx).current_page_for_test());
    assert_eq!(
        cur_page, anchor_page,
        "Fit Page must centre on the middle display page"
    );
    let expected_top =
        r.cx.read(|cx| r.reader.read(cx).page_scroll_top_for_test(anchor_page))
            .expect("anchor page top in Fit Page")
            - 16.0;
    let actual_y =
        r.cx.read(|cx| r.reader.read(cx).canvas_scroll_offset_for_test().1);
    assert!(
        (actual_y - expected_top.max(0.0)).abs() < 8.0,
        "Fit Page should align top of page {anchor_page}: expected ~{expected_top}, got {actual_y}"
    );
}

/// The reader with another pane at its right, like AI Chat or a second split pane.
struct ReaderBeside {
    reader: Entity<ReaderView>,
    other_width: f32,
}

impl Render for ReaderBeside {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .size_full()
            .child(div().flex_1().min_w_0().h_full().child(self.reader.clone()))
            .child(div().flex_none().h_full().w(px(self.other_width)))
    }
}

/// Beside another pane "Fit width" fits the reader's own width, not the window's.
#[gpui::test]
fn pdf_fit_width_follows_the_readers_own_pane(cx: &mut TestAppContext) {
    let mut r = open_multi_page_reader(cx, "fitpane", 3, 1400.0, 900.0);
    assert_eq!(r.zoom_mode(), "fit-width");
    let whole_window = r.zoom();
    let reader = r.reader.clone();
    let root = r.cx.update(|window, cx| {
        window.replace_root(cx, |_, _| ReaderBeside {
            reader,
            other_width: 400.0,
        })
    });
    let settle = |r: &mut ReaderRig<'_>| {
        for _ in 0..2 {
            r.force_draw_frame();
            r.cx.update(|window, cx| {
                window.simulate_next_frame(cx);
            });
            r.cx.run_until_parked();
        }
    };
    settle(&mut r);
    let beside_chat = r.zoom();
    let page_w = 612.0 * 96.0 / 72.0;
    assert!(
        beside_chat < whole_window && page_w * beside_chat <= 1000.0,
        "page must fit a 1000 px pane: zoom {beside_chat}, was {whole_window}"
    );
    root.update(r.cx, |v, cx| {
        v.other_width = 0.0;
        cx.notify();
    });
    settle(&mut r);
    assert_eq!(
        r.zoom(),
        whole_window,
        "closing the other pane restores the zoom"
    );
}

#[gpui::test]
fn pdf_ctrl_wheel_zooms_around_pointer_in_correct_direction_without_scrolling(
    cx: &mut TestAppContext,
) {
    let mut r = open_multi_page_reader(cx, "ctrl-wheel-zoom", 16, 1200.0, 800.0);
    r.scroll_to_mid_document(6, 180.0);

    let canvas_bounds =
        r.cx.read(|cx| r.reader.read(cx).canvas_scroll_bounds_for_test());
    // Aim away from the viewport centre to verify pointer-anchored zoom.
    let pointer = point(
        canvas_bounds.center().x,
        canvas_bounds.origin.y + canvas_bounds.size.height * 0.25,
    );
    let pointer_y = f32::from(pointer.y);

    let zoom_0 = r.zoom();
    let (anchor_page, anchor_frac) = r.anchor(Some(pointer_y));

    // Positive wheel line delta (turned away from user) zooms IN around the pointer.
    r.cx.simulate_event(ScrollEvent {
        position: pointer,
        delta: ScrollDelta::Lines(point(0.0, 1.0)),
        modifiers: Modifiers::control(),
        ..Default::default()
    });
    r.draw_frame();

    let zoom_1 = r.zoom();
    assert_eq!(r.zoom_mode(), "custom");
    assert!(
        (zoom_1 / zoom_0 - 1.1).abs() < 0.02,
        "positive Ctrl+wheel notch must zoom in by ~1.1x ({zoom_0} -> {zoom_1})"
    );
    let (p1, f1) = r.anchor(Some(pointer_y));
    assert_eq!(
        p1, anchor_page,
        "Ctrl+wheel zoom-in must not scroll to another page"
    );
    assert!(
        (f1 - anchor_frac).abs() < 0.04,
        "spot under pointer drifted on Ctrl+wheel zoom-in: {anchor_frac} -> {f1}"
    );

    // Negative wheel line delta (turned toward user) zooms OUT back to the prior zoom.
    r.cx.simulate_event(ScrollEvent {
        position: pointer,
        delta: ScrollDelta::Lines(point(0.0, -1.0)),
        modifiers: Modifiers::control(),
        ..Default::default()
    });
    r.draw_frame();

    let zoom_2 = r.zoom();
    assert!(
        (zoom_2 - zoom_0).abs() < 0.03,
        "negative Ctrl+wheel notch must zoom back out ({zoom_1} -> {zoom_2}, expected ~{zoom_0})"
    );
    let (p2, f2) = r.anchor(Some(pointer_y));
    assert_eq!(
        p2, anchor_page,
        "Ctrl+wheel zoom-out must stay anchored on the same page"
    );
    assert!(
        (f2 - anchor_frac).abs() < 0.04,
        "spot under pointer drifted on Ctrl+wheel zoom-out: {anchor_frac} -> {f2}"
    );

    // Small touchpad pixel delta zooms proportionally by much less than a 10% wheel notch.
    r.cx.simulate_event(ScrollEvent {
        position: pointer,
        delta: ScrollDelta::Pixels(point(px(0.0), px(4.0))),
        modifiers: Modifiers::control(),
        ..Default::default()
    });
    r.draw_frame();

    let zoom_3 = r.zoom();
    let ratio = zoom_3 / zoom_2;
    assert!(
        ratio > 1.003 && ratio < 1.03,
        "4px Ctrl+touchpad scroll must zoom proportionally (~1%), got ratio {ratio:.4} ({zoom_2} -> {zoom_3})"
    );
}

#[gpui::test]
fn pdf_pinch_to_zoom_zooms_around_pointer(cx: &mut TestAppContext) {
    let mut r = open_multi_page_reader(cx, "pinch-to-zoom", 16, 1200.0, 800.0);
    r.scroll_to_mid_document(6, 200.0);

    let canvas_bounds =
        r.cx.read(|cx| r.reader.read(cx).canvas_scroll_bounds_for_test());
    let pointer = point(
        canvas_bounds.center().x,
        canvas_bounds.origin.y + canvas_bounds.size.height * 0.30,
    );
    let pointer_y = f32::from(pointer.y);

    let zoom_0 = r.zoom();
    let (anchor_page, anchor_frac) = r.anchor(Some(pointer_y));

    // Started phase carries delta 0.0 and must not alter zoom or mode.
    r.cx.simulate_event(PinchEvent {
        position: pointer,
        delta: 0.0,
        modifiers: Modifiers::none(),
        phase: TouchPhase::Started,
    });
    r.draw_frame();
    assert!((r.zoom() - zoom_0).abs() < 1e-4);
    assert_eq!(r.zoom_mode(), "fit-width");

    // Pinch-out (positive delta 0.25) zooms in by exp(0.25) around the pinch centre.
    r.cx.simulate_event(PinchEvent {
        position: pointer,
        delta: 0.25,
        modifiers: Modifiers::none(),
        phase: TouchPhase::Moved,
    });
    r.draw_frame();

    let zoom_1 = r.zoom();
    let expected_factor = 0.25_f32.exp();
    assert_eq!(r.zoom_mode(), "custom");
    assert!(
        (zoom_1 / zoom_0 - expected_factor).abs() < 0.03,
        "pinch delta +0.25 should scale zoom by ~{expected_factor:.3} ({zoom_0} -> {zoom_1})"
    );
    let (p1, f1) = r.anchor(Some(pointer_y));
    assert_eq!(
        p1, anchor_page,
        "pinch-in must keep the same page under the pinch centre"
    );
    assert!(
        (f1 - anchor_frac).abs() < 0.04,
        "spot under pinch centre drifted on zoom-in: {anchor_frac} -> {f1}"
    );

    // Opposite pinch (delta -0.25) returns zoom cleanly to the prior scale.
    r.cx.simulate_event(PinchEvent {
        position: pointer,
        delta: -0.25,
        modifiers: Modifiers::none(),
        phase: TouchPhase::Moved,
    });
    r.draw_frame();

    let zoom_2 = r.zoom();
    assert!(
        (zoom_2 - zoom_0).abs() < 0.03,
        "opposite pinch delta -0.25 should restore prior zoom ({zoom_1} -> {zoom_2}, expected ~{zoom_0})"
    );
    let (p2, f2) = r.anchor(Some(pointer_y));
    assert_eq!(
        p2, anchor_page,
        "opposite pinch must keep the same page under the pinch centre"
    );
    assert!(
        (f2 - anchor_frac).abs() < 0.04,
        "spot under pinch centre drifted on zoom-out: {anchor_frac} -> {f2}"
    );

    // Ended phase must leave zoom untouched.
    r.cx.simulate_event(PinchEvent {
        position: pointer,
        delta: 0.0,
        modifiers: Modifiers::none(),
        phase: TouchPhase::Ended,
    });
    r.draw_frame();
    assert!((r.zoom() - zoom_2).abs() < 1e-4);
}

#[gpui::test]
fn pdf_thumbnails_follow_scrolled_page_and_respect_manual_scroll(cx: &mut TestAppContext) {
    // Use a modest window height so 16 page thumbnails clearly overflow the thumbnail sidebar.
    let mut r = open_multi_page_reader(cx, "thumbs-follow-scroll", 16, 1200.0, 560.0);

    r.reader
        .update(r.cx, |v, cx| v.open_thumbnails_for_test(cx));
    r.draw_frame();

    assert_eq!(r.cx.read(|cx| r.reader.read(cx).current_page_for_test()), 0);
    assert!(
        r.cx.read(|cx| r.reader.read(cx).thumbs_scroll_offset_for_test()) < 1.0,
        "thumbnails should start at the top on page 1"
    );

    // Scroll the PDF canvas down to page 12 (0-based index 11).
    let page_11_top =
        r.cx.read(|cx| r.reader.read(cx).page_scroll_top_for_test(11))
            .expect("page 11 should exist in canvas geometry");
    r.reader.update(r.cx, |v, cx| {
        v.set_canvas_scroll_y_for_test(page_11_top, cx)
    });

    // First frame detects the new page in render_pdf_canvas and schedules a follow-up frame via
    // `on_next_frame` so the toolbar and thumbnails (drawn earlier in the same render) catch up.
    r.draw_frame();
    let page_after_scroll = r.cx.read(|cx| r.reader.read(cx).current_page_for_test());
    assert!(
        page_after_scroll >= 10,
        "scrolling canvas to page 12 should update current_page (got {page_after_scroll})"
    );

    let next_frame_callbacks = r.cx.update(|window, cx| window.simulate_next_frame(cx));
    assert!(
        next_frame_callbacks >= 1,
        "page change during render must schedule an on_next_frame redraw for toolbar & thumbnails"
    );
    r.draw_frame();

    let thumbs_scroll =
        r.cx.read(|cx| r.reader.read(cx).thumbs_scroll_offset_for_test());
    assert!(
        thumbs_scroll > 100.0,
        "thumbnail list must scroll down to keep page {} in view (got scroll {thumbs_scroll})",
        page_after_scroll + 1
    );

    // Manually scrolling the thumbnail list back to the top without changing current_page must be
    // respected on subsequent frames.
    r.reader
        .update(r.cx, |v, cx| v.set_thumbs_scroll_y_for_test(0.0, cx));
    r.force_draw_frame();

    let thumbs_after_manual =
        r.cx.read(|cx| r.reader.read(cx).thumbs_scroll_offset_for_test());
    assert!(
        thumbs_after_manual < 1.0,
        "manual thumbnail scroll must not be snapped back while current_page is unchanged (got {thumbs_after_manual})"
    );
}

#[gpui::test]
fn pdf_ctrl_plus_variants_and_unfocused_tab_zoom(cx: &mut TestAppContext) {
    // 1. Direct ReaderView: Ctrl++, Ctrl+add (Linux XKB KP_Add), Ctrl+equal, Ctrl+-,
    //    Ctrl+subtract (KP_Subtract), and international key_char fallback all zoom PDF cleanly.
    let mut r = open_multi_page_reader_at(
        cx,
        "ctrl-plus-variants",
        6,
        1200.0,
        800.0,
        HIDPI_SCALE_FACTOR,
    );
    r.focus_reader();

    let z0 = r.zoom();
    r.cx.simulate_keystrokes("ctrl-+");
    r.draw_frame();
    let z1 = r.zoom();
    assert!(z1 > z0 * 1.10, "Ctrl++ must zoom in ({z0} -> {z1})");

    r.cx.simulate_keystrokes("ctrl-add");
    r.draw_frame();
    let z2 = r.zoom();
    assert!(
        z2 > z1 * 1.10,
        "Ctrl+add (numpad plus on Wayland/X11) must zoom in ({z1} -> {z2})"
    );

    r.cx.simulate_keystrokes("ctrl-equal");
    r.draw_frame();
    let z3 = r.zoom();
    assert!(z3 > z2 * 1.10, "Ctrl+equal must zoom in ({z2} -> {z3})");

    r.cx.simulate_keystrokes("ctrl--");
    r.draw_frame();
    let z4 = r.zoom();
    assert!(z4 < z3 * 0.95, "Ctrl+- must zoom out ({z3} -> {z4})");

    r.cx.simulate_keystrokes("ctrl-subtract");
    r.draw_frame();
    let z5 = r.zoom();
    assert!(
        z5 < z4 * 0.95,
        "Ctrl+subtract (numpad minus on Wayland/X11) must zoom out ({z4} -> {z5})"
    );

    // International keyboard layout fallback: `key` is layout-specific while `key_char` is "+".
    let intl_ev = KeyDownEvent {
        keystroke: Keystroke {
            modifiers: Modifiers::control(),
            key: "bracketright".to_owned(),
            key_char: Some("+".to_owned()),
        },
        is_held: false,
        prefer_character_input: false,
    };
    let reader_ent = r.reader.clone();
    let handled = r.cx.update(|window, cx| {
        reader_ent.update(cx, |v, cx| v.handle_window_key_down(&intl_ev, window, cx))
    });
    assert!(handled, "Ctrl with key_char='+' fallback must be handled");
    r.draw_frame();
    let z6 = r.zoom();
    assert!(
        z6 > z5 * 1.10,
        "key_char='+' fallback must zoom in ({z5} -> {z6})"
    );

    drop(r);

    // 2. Full ZincApp window: opening a PDF tab lets Ctrl+= / Ctrl++ / Ctrl+add zoom
    //    immediately without clicking inside the page, even when focus stays on ZincApp root.
    let fixture = TempLibraryFixture::empty("unfocused-tab-zoom").expect("temp library fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let pdf_path = fixture.dir.join("unfocused-tab.pdf");
    fs::write(&pdf_path, make_multi_page_pdf(4)).expect("write synthetic PDF");

    cx.executor().allow_parking();
    let app_state = AppState::open(Some(fixture.db_path_str().unwrap().to_owned()), false)
        .expect("open temp library");
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let state_for_app = state.clone();
    let (app, vcx) = cx.add_window_view(move |_, cx| ZincApp::new(state_for_app, cx));
    vcx.simulate_resize(size(px(1200.0), px(800.0)));

    let draw_app = |vcx: &mut VisualTestContext| {
        vcx.update(|window, cx| {
            window.refresh();
            let clear = window.draw(cx);
            clear.clear(cx);
        });
        vcx.run_until_parked();
    };

    // Start focused on ZincApp root in Library view, then switch to a PDF tab.
    vcx.update(|window, cx| {
        let fh = app.read(cx).focus_handle(cx);
        window.focus(&fh, cx);
    });
    draw_app(vcx);

    let pdf_str = pdf_path.to_string_lossy().into_owned();
    state.update(vcx, |st, cx| {
        st.reader_tabs.push(ReaderTabInfo {
            id: "TAB_UNFOCUSED_ZOOM".to_owned(),
            item_key: "ITEM_UNFOCUSED_ZOOM".to_owned(),
            title: "Unfocused Tab Test PDF".to_owned(),
            file_path: Some(pdf_str),
            content_type: "application/pdf".to_owned(),
        });
        st.active_tab = ActiveTab::Reader("TAB_UNFOCUSED_ZOOM".to_owned());
        cx.notify();
    });
    draw_app(vcx);

    let active_reader = vcx
        .read(|cx| app.read(cx).active_reader_for_test(cx))
        .expect("ZincApp should mount ReaderView for active PDF tab");

    for _ in 0..50 {
        vcx.run_until_parked();
        if vcx.read(|cx| active_reader.read(cx).is_ready_for_test()) {
            break;
        }
        vcx.executor().advance_clock(Duration::from_millis(100));
    }
    assert!(
        vcx.read(|cx| active_reader.read(cx).is_ready_for_test()),
        "tab ReaderView should finish loading"
    );
    draw_app(vcx);

    // Without clicking inside the page: Ctrl+= zooms in immediately.
    let app_z0 = vcx.read(|cx| active_reader.read(cx).effective_zoom_for_test());
    vcx.simulate_keystrokes("ctrl-=");
    draw_app(vcx);
    let app_z1 = vcx.read(|cx| active_reader.read(cx).effective_zoom_for_test());
    assert!(
        app_z1 > app_z0 * 1.10,
        "Ctrl+= immediately after opening PDF tab must zoom in ({app_z0} -> {app_z1})"
    );

    // Explicitly move focus back to ZincApp root (reader is unfocused) and press Ctrl++ and Ctrl+add.
    vcx.update(|window, cx| {
        let fh = app.read(cx).focus_handle(cx);
        window.focus(&fh, cx);
    });
    vcx.simulate_keystrokes("ctrl-+");
    draw_app(vcx);
    let app_z2 = vcx.read(|cx| active_reader.read(cx).effective_zoom_for_test());
    assert!(
        app_z2 > app_z1 * 1.10,
        "Ctrl++ forwarded from unfocused ZincApp root must zoom active reader ({app_z1} -> {app_z2})"
    );

    vcx.simulate_keystrokes("ctrl-add");
    draw_app(vcx);
    let app_z3 = vcx.read(|cx| active_reader.read(cx).effective_zoom_for_test());
    assert!(
        app_z3 > app_z2 * 1.10,
        "Ctrl+add forwarded from unfocused ZincApp root must zoom active reader ({app_z2} -> {app_z3})"
    );
}

#[gpui::test]
fn reading_view_lightbox_zoom_with_buttons_keys_wheel_and_pinch(cx: &mut TestAppContext) {
    let mut r = open_multi_page_reader(cx, "reading-lightbox-zoom", 6, 1200.0, 800.0);
    r.reader.update(r.cx, |v, cx| v.set_reading_view(true, cx));
    r.draw_frame();

    // --- Part A: Image Figure lightbox ---
    r.reader.update(r.cx, |v, cx| {
        v.open_image_lightbox_for_test(
            "Figure 1".to_owned(),
            "Sample figure caption for zoom test.".to_owned(),
            0,
            800,
            500,
            cx,
        );
    });
    r.draw_frame();
    assert!(r
        .cx
        .read(|cx| r.reader.read(cx).reading_lightbox_open_for_test()));
    assert_eq!(
        r.cx.read(|cx| r.reader.read(cx).lightbox_zoom_for_test()),
        None,
        "figure lightbox should start in Fit mode (None)"
    );

    // Header buttons: zoom-in -> zoom-out -> reset readout.
    r.click_selector("reading-lightbox-zoom-in");
    let lb_z1 =
        r.cx.read(|cx| r.reader.read(cx).lightbox_zoom_for_test())
            .expect("zoom-in button must set explicit lightbox zoom");
    assert!(
        lb_z1 > 1.05,
        "zoom-in button should zoom > 1.0, got {lb_z1}"
    );

    r.click_selector("reading-lightbox-zoom-out");
    let lb_z2 =
        r.cx.read(|cx| r.reader.read(cx).lightbox_zoom_for_test())
            .expect("zoom-out button must keep explicit lightbox zoom");
    assert!(
        lb_z2 < lb_z1 * 0.95,
        "zoom-out button must reduce lightbox zoom ({lb_z1} -> {lb_z2})"
    );

    r.click_selector("reading-lightbox-zoom-readout");
    assert_eq!(
        r.cx.read(|cx| r.reader.read(cx).lightbox_zoom_for_test()),
        None,
        "clicking lightbox zoom readout must reset to Fit (None)"
    );

    // Keyboard shortcuts: Ctrl++, Ctrl+add, Ctrl+-, Ctrl+0.
    r.focus_reader();
    r.cx.simulate_keystrokes("ctrl-+");
    r.draw_frame();
    let lb_k1 =
        r.cx.read(|cx| r.reader.read(cx).lightbox_zoom_for_test())
            .expect("Ctrl++ must zoom open lightbox");
    assert!(lb_k1 > 1.05, "Ctrl++ must zoom lightbox > 1.0, got {lb_k1}");

    r.cx.simulate_keystrokes("ctrl-add");
    r.draw_frame();
    let lb_k2 =
        r.cx.read(|cx| r.reader.read(cx).lightbox_zoom_for_test())
            .expect("Ctrl+add must zoom open lightbox");
    assert!(
        lb_k2 > lb_k1 * 1.10,
        "Ctrl+add must zoom lightbox further ({lb_k1} -> {lb_k2})"
    );

    r.cx.simulate_keystrokes("ctrl--");
    r.draw_frame();
    let lb_k3 =
        r.cx.read(|cx| r.reader.read(cx).lightbox_zoom_for_test())
            .expect("Ctrl+- must zoom out open lightbox");
    assert!(
        lb_k3 < lb_k2 * 0.95,
        "Ctrl+- must decrease lightbox zoom ({lb_k2} -> {lb_k3})"
    );

    r.cx.simulate_keystrokes("ctrl-0");
    r.draw_frame();
    assert_eq!(
        r.cx.read(|cx| r.reader.read(cx).lightbox_zoom_for_test()),
        None,
        "Ctrl+0 must reset lightbox zoom to Fit"
    );

    // Ctrl+wheel and trackpad PinchEvent over reading-lightbox-panel.
    let panel_bounds =
        r.cx.debug_bounds("reading-lightbox-panel")
            .expect("reading-lightbox-panel should be rendered");
    let panel_center = panel_bounds.center();

    r.cx.simulate_event(ScrollEvent {
        position: panel_center,
        delta: ScrollDelta::Lines(point(0.0, 1.0)),
        modifiers: Modifiers::control(),
        ..Default::default()
    });
    r.draw_frame();
    let lb_w1 =
        r.cx.read(|cx| r.reader.read(cx).lightbox_zoom_for_test())
            .expect("Ctrl+wheel over lightbox panel must zoom in");
    assert!(
        lb_w1 > 1.05,
        "positive Ctrl+wheel must zoom lightbox in, got {lb_w1}"
    );

    r.cx.simulate_event(PinchEvent {
        position: panel_center,
        delta: 0.25,
        modifiers: Modifiers::none(),
        phase: TouchPhase::Moved,
    });
    r.draw_frame();
    let lb_p1 =
        r.cx.read(|cx| r.reader.read(cx).lightbox_zoom_for_test())
            .expect("PinchEvent over lightbox panel must zoom in");
    assert!(
        lb_p1 > lb_w1 * 1.15,
        "pinch delta +0.25 must zoom lightbox further ({lb_w1} -> {lb_p1})"
    );

    // --- Part B: Structured Table lightbox ---
    r.reader.update(r.cx, |v, cx| {
        v.open_table_lightbox_for_test(
            "Table 1".to_owned(),
            "Baseline characteristics across cohorts.".to_owned(),
            1,
            vec!["Metric".into(), "Cohort A".into(), "Cohort B".into()],
            vec![
                vec!["Sensitivity".into(), "94.2%".into(), "91.8%".into()],
                vec!["Specificity".into(), "96.1%".into(), "93.5%".into()],
            ],
            cx,
        );
    });
    r.draw_frame();
    assert_eq!(
        r.cx.read(|cx| r.reader.read(cx).lightbox_zoom_for_test()),
        None,
        "structured table lightbox should start in Fit mode (None)"
    );

    r.click_selector("reading-lightbox-zoom-in");
    let tbl_z1 =
        r.cx.read(|cx| r.reader.read(cx).lightbox_zoom_for_test())
            .expect("zoom-in button must zoom structured table lightbox");
    assert!(tbl_z1 > 1.05, "table lightbox zoom-in should exceed 1.0");

    let tbl_panel_bounds =
        r.cx.debug_bounds("reading-lightbox-panel")
            .expect("table reading-lightbox-panel should be rendered");
    r.cx.simulate_event(PinchEvent {
        position: tbl_panel_bounds.center(),
        delta: 0.25,
        modifiers: Modifiers::none(),
        phase: TouchPhase::Moved,
    });
    r.draw_frame();
    let tbl_z2 =
        r.cx.read(|cx| r.reader.read(cx).lightbox_zoom_for_test())
            .expect("pinch must zoom structured table lightbox");
    assert!(
        tbl_z2 > tbl_z1 * 1.15,
        "pinch must scale table lightbox further ({tbl_z1} -> {tbl_z2})"
    );

    r.focus_reader();
    r.cx.simulate_keystrokes("ctrl-0");
    r.draw_frame();
    assert_eq!(
        r.cx.read(|cx| r.reader.read(cx).lightbox_zoom_for_test()),
        None,
        "Ctrl+0 must reset structured table lightbox zoom"
    );

    // Close lightbox via Escape.
    r.cx.simulate_keystrokes("escape");
    r.draw_frame();
    assert!(
        !r.cx
            .read(|cx| r.reader.read(cx).reading_lightbox_open_for_test()),
        "Escape must close the open lightbox"
    );

    // --- Part C: Reading View itself (lightbox closed) ---
    let fs0 =
        r.cx.read(|cx| r.reader.read(cx).reading_font_size_for_test());
    r.focus_reader();
    r.cx.simulate_keystrokes("ctrl-+");
    r.draw_frame();
    let fs1 =
        r.cx.read(|cx| r.reader.read(cx).reading_font_size_for_test());
    assert!(
        fs1 > fs0 + 0.5,
        "Ctrl++ in Reading View must increase font/figure scale ({fs0} -> {fs1})"
    );

    let rv_bounds =
        r.cx.debug_bounds("reader-reading-pane")
            .expect("reader-reading-pane should be rendered");
    r.cx.simulate_event(PinchEvent {
        position: rv_bounds.center(),
        delta: 0.20,
        modifiers: Modifiers::none(),
        phase: TouchPhase::Moved,
    });
    r.draw_frame();
    let fs2 =
        r.cx.read(|cx| r.reader.read(cx).reading_font_size_for_test());
    assert!(
        fs2 > fs1 + 0.5,
        "PinchEvent in Reading View must increase font/figure scale ({fs1} -> {fs2})"
    );

    r.click_selector("reader-zoom-in");
    let fs3 =
        r.cx.read(|cx| r.reader.read(cx).reading_font_size_for_test());
    assert!(
        fs3 > fs2 + 0.5,
        "toolbar reader-zoom-in in Reading View must increase scale ({fs2} -> {fs3})"
    );

    r.focus_reader();
    r.cx.simulate_keystrokes("ctrl-0");
    r.draw_frame();
    let fs_reset =
        r.cx.read(|cx| r.reader.read(cx).reading_font_size_for_test());
    assert!(
        (fs_reset - 17.0).abs() < 0.05,
        "Ctrl+0 in Reading View must reset to default 17px, got {fs_reset}"
    );
}

fn assert_primary_toolbar_no_overlap(r: &mut ReaderRig<'_>, label: &str) {
    let primary =
        r.cx.debug_bounds("reader-toolbar-primary")
            .unwrap_or_else(|| panic!("{label}: reader-toolbar-primary must render"));
    let left =
        r.cx.debug_bounds("reader-toolbar-left")
            .unwrap_or_else(|| panic!("{label}: reader-toolbar-left must render"));
    let center =
        r.cx.debug_bounds("reader-toolbar-center")
            .unwrap_or_else(|| panic!("{label}: reader-toolbar-center must render"));
    let right =
        r.cx.debug_bounds("reader-toolbar-right")
            .unwrap_or_else(|| panic!("{label}: reader-toolbar-right must render"));

    let eps = 0.5_f32;
    assert!(
        f32::from(left.left()) >= f32::from(primary.left()) - eps,
        "{label}: left_group clipped past primary left ({left:?} vs {primary:?})"
    );
    assert!(
        f32::from(right.right()) <= f32::from(primary.right()) + eps,
        "{label}: right_group clipped past primary right ({right:?} vs {primary:?})"
    );
    assert!(
        f32::from(left.right()) <= f32::from(center.left()) + eps,
        "{label}: left_group overlapped center_group ({left:?} vs {center:?})"
    );
    assert!(
        f32::from(center.right()) <= f32::from(right.left()) + eps,
        "{label}: center_group overlapped right_group ({center:?} vs {right:?})"
    );

    // Every rendered center control must stay strictly inside center_group and never touch Print.
    let print_bounds = r.cx.debug_bounds("reader-print-btn");
    for sel in [
        "reader-zoom-out",
        "reader-zoom-readout",
        "reader-zoom-in",
        "reader-fit-toggle",
        "reader-tool-ink",
        "reader-tool-color",
    ] {
        if let Some(b) = r.cx.debug_bounds(sel) {
            let in_primary_row = (f32::from(b.top()) - f32::from(primary.top())).abs()
                < f32::from(primary.size.height);
            if in_primary_row {
                assert!(
                    f32::from(b.left()) >= f32::from(center.left()) - eps
                        && f32::from(b.right()) <= f32::from(center.right()) + eps,
                    "{label}: primary control `{sel}` overflowed center_group ({b:?} vs {center:?})"
                );
                if let Some(pb) = print_bounds {
                    let print_in_primary = (f32::from(pb.top()) - f32::from(primary.top())).abs()
                        < f32::from(primary.size.height);
                    if print_in_primary {
                        assert!(
                            f32::from(b.right()) <= f32::from(pb.left()) + eps,
                            "{label}: `{sel}` ({b:?}) overlapped reader-print-btn ({pb:?})"
                        );
                    }
                }
            }
        }
    }
}

#[gpui::test]
fn reader_toolbar_responsive_overflow_avoids_overlap_across_widths(cx: &mut TestAppContext) {
    let mut r = open_multi_page_reader(cx, "toolbar-overflow", 8, 1500.0, 800.0);

    // 1. Wide (1500px): all controls inline, no overflow tray, inline Find when open.
    assert!(
        r.cx.debug_bounds("reader-narrow-tools-toggle").is_none(),
        "1500px wide toolbar must not show overflow toggle"
    );
    assert!(
        r.cx.debug_bounds("reader-toolbar-secondary").is_none(),
        "1500px wide toolbar must not show secondary tray"
    );
    assert!(
        r.cx.debug_bounds("reader-find-dropdown").is_none(),
        "Find drop-down must be absent when Find is closed"
    );
    assert_primary_toolbar_no_overlap(&mut r, "1500px find=closed");

    r.reader
        .update(r.cx, |v, cx| v.set_find_open_for_test(true, cx));
    r.draw_frame();
    assert!(
        r.cx.debug_bounds("reader-find-inline").is_some(),
        "1500px with Find open should keep Find bar inline"
    );
    assert!(
        r.cx.debug_bounds("reader-find-dropdown-field").is_none(),
        "1500px with Find open must not drop the Find field down"
    );
    assert!(
        r.cx.debug_bounds("reader-narrow-tools-toggle").is_none(),
        "1500px with Find open must not show overflow toggle"
    );
    assert_primary_toolbar_no_overlap(&mut r, "1500px find=open");

    // 2. Medium (1120px with Find open): Tier 2 drops the Find field down from its button
    //    so all tools remain on the primary row without collision.
    r.cx.simulate_resize(size(px(1120.0), px(800.0)));
    r.force_draw_frame();
    assert!(
        r.cx.debug_bounds("reader-find-dropdown-field").is_some(),
        "1120px with Find open must drop the Find field down from its button"
    );
    assert!(
        r.cx.debug_bounds("reader-find-inline").is_none(),
        "1120px with Find open must not render inline Find bar"
    );
    assert!(
        r.cx.debug_bounds("reader-narrow-tools-toggle").is_none(),
        "1120px with Find dropped down should fit all tools in compact mode without overflow toggle"
    );
    assert_primary_toolbar_no_overlap(&mut r, "1120px find=open");

    // 3. Medium (960px with Find open): Tier 2 Find drop-down + Tier 3a overflow toggle.
    r.cx.simulate_resize(size(px(960.0), px(800.0)));
    r.force_draw_frame();
    assert!(
        r.cx.debug_bounds("reader-find-dropdown-field").is_some(),
        "960px with Find open must drop the Find field down"
    );
    assert!(
        r.cx.debug_bounds("reader-narrow-tools-toggle").is_some(),
        "960px must render reader-narrow-tools-toggle for overflowed secondary tools"
    );
    assert!(
        r.cx.debug_bounds("reader-toolbar-secondary").is_none(),
        "reader-toolbar-secondary must start closed before clicking overflow toggle"
    );
    assert!(
        r.cx.debug_bounds("reader-tool-ink").is_some(),
        "960px should keep annotation tools on primary row"
    );
    assert_primary_toolbar_no_overlap(&mut r, "960px find=open tray=closed");

    // Clicking the overflow toggle reveals reader-toolbar-secondary with overflowed tools.
    r.click_selector("reader-narrow-tools-toggle");
    let sec_960 = r
        .cx
        .debug_bounds("reader-toolbar-secondary")
        .expect("clicking reader-narrow-tools-toggle at 960px must open reader-toolbar-secondary");
    assert!(
        f32::from(sec_960.right()) <= 960.5,
        "reader-toolbar-secondary at 960px must stay within viewport ({sec_960:?})"
    );
    assert!(
        r.cx.debug_bounds("reader-print-btn").is_some()
            && r.cx.debug_bounds("reader-rotate-ccw").is_some(),
        "overflowed secondary tools must be accessible inside reader-toolbar-secondary"
    );
    assert_primary_toolbar_no_overlap(&mut r, "960px find=open tray=open");

    // Clicking again closes the tray.
    r.click_selector("reader-narrow-tools-toggle");
    assert!(
        r.cx.debug_bounds("reader-toolbar-secondary").is_none(),
        "clicking reader-narrow-tools-toggle a second time must close reader-toolbar-secondary"
    );

    // 4. Narrow (600px with Find open): Find drop-down + overflow toggle housing secondary & annotation tools.
    r.cx.simulate_resize(size(px(600.0), px(800.0)));
    r.force_draw_frame();
    assert!(
        r.cx.debug_bounds("reader-find-dropdown-field").is_some(),
        "600px with Find open must drop the Find field down"
    );
    assert!(
        r.cx.debug_bounds("reader-narrow-tools-toggle").is_some(),
        "600px must render reader-narrow-tools-toggle"
    );
    assert!(
        r.cx.debug_bounds("reader-tool-ink").is_none(),
        "600px should move annotation tools into the overflow tray"
    );
    assert_primary_toolbar_no_overlap(&mut r, "600px find=open tray=closed");

    r.click_selector("reader-narrow-tools-toggle");
    let sec_600 = r
        .cx
        .debug_bounds("reader-toolbar-secondary")
        .expect("clicking reader-narrow-tools-toggle at 600px must open reader-toolbar-secondary");
    assert!(
        f32::from(sec_600.right()) <= 600.5,
        "reader-toolbar-secondary at 600px must wrap cleanly within viewport ({sec_600:?})"
    );
    assert!(
        r.cx.debug_bounds("reader-tool-ink").is_some()
            && r.cx.debug_bounds("reader-print-btn").is_some(),
        "annotation tools and Print must appear inside reader-toolbar-secondary at 600px"
    );
    assert_primary_toolbar_no_overlap(&mut r, "600px find=open tray=open");

    // Widening back to 1500px cleanly dismisses overflow tray and restores inline Find.
    r.cx.simulate_resize(size(px(1500.0), px(800.0)));
    r.force_draw_frame();
    assert!(
        r.cx.debug_bounds("reader-toolbar-secondary").is_none(),
        "widening back to 1500px must close reader-toolbar-secondary"
    );
    assert!(
        r.cx.debug_bounds("reader-find-inline").is_some(),
        "widening back to 1500px must restore inline Find"
    );
    assert_primary_toolbar_no_overlap(&mut r, "1500px restored");
}

#[gpui::test]
fn pdf_thumbnails_sweep_and_rapid_page_jumps_coalesce_without_dropping_scroll(
    cx: &mut TestAppContext,
) {
    // 24-page PDF in a 600px-tall viewport so thumbnails span multiple viewport heights and
    // sweeping / rapid jumps exercise bounded thumbnail workers and coalesced redraw timers.
    let mut r = open_multi_page_reader(cx, "thumbs-sweep-and-coalesce", 24, 1200.0, 600.0);

    r.reader
        .update(r.cx, |v, cx| v.open_thumbnails_for_test(cx));
    r.draw_frame();
    assert!(
        r.cx.read(|cx| r.reader.read(cx).sidebar_open_for_test()),
        "thumbnail sidebar must be open"
    );
    assert_eq!(
        r.cx.read(|cx| r.reader.read(cx).sidebar_tab_id_for_test()),
        "thumbnails",
        "active sidebar tab must be thumbnails"
    );

    let settle = |r: &mut ReaderRig<'_>, rounds: usize| {
        for _ in 0..rounds {
            r.cx.executor().advance_clock(Duration::from_millis(50));
            r.cx.run_until_parked();
            r.cx.update(|window, cx| {
                let _ = window.simulate_next_frame(cx);
            });
            r.draw_frame();
        }
    };

    // Allow initial visible thumbnails around page 0 to rasterize and coalesce cleanly.
    settle(&mut r, 8);
    assert_eq!(r.cx.read(|cx| r.reader.read(cx).current_page_for_test()), 0);
    assert!(
        r.cx.read(|cx| r.reader.read(cx).thumbs_scroll_offset_for_test()) < 1.0,
        "thumbnails should remain at the top on page 1 after initial settle"
    );

    // 1. Sweep downward through the document while the thumbnail sidebar is open.
    //    Background thumbnail completions and coalesced redraws must never drop or reset scroll.
    let mut prev_thumbs_scroll = 0.0_f32;
    for target_page in [2usize, 5, 9, 13, 17, 21] {
        let page_top =
            r.cx.read(|cx| r.reader.read(cx).page_scroll_top_for_test(target_page))
                .unwrap_or_else(|| panic!("page {target_page} should exist in canvas layout"));
        let desired_y = page_top + 40.0;

        r.reader
            .update(r.cx, |v, cx| v.set_canvas_scroll_y_for_test(desired_y, cx));
        r.draw_frame();
        r.cx.update(|window, cx| {
            let _ = window.simulate_next_frame(cx);
        });
        r.draw_frame();

        // Drain background thumbnail workers and any 40ms coalesced notifications.
        settle(&mut r, 6);

        let actual_y =
            r.cx.read(|cx| r.reader.read(cx).canvas_scroll_offset_for_test().1);
        assert!(
            (actual_y - desired_y).abs() < 2.0,
            "thumbnail sweep to page {target_page} dropped canvas scroll ({desired_y} -> {actual_y})"
        );
        let cur_page = r.cx.read(|cx| r.reader.read(cx).current_page_for_test());
        assert!(
            (target_page.saturating_sub(1)..=(target_page + 1).min(23)).contains(&cur_page),
            "expected current_page near {target_page} during sweep, got {cur_page}"
        );
        let thumbs_y =
            r.cx.read(|cx| r.reader.read(cx).thumbs_scroll_offset_for_test());
        assert!(
            thumbs_y + 1.0 >= prev_thumbs_scroll,
            "thumbnail sidebar scroll regressed during downward sweep ({prev_thumbs_scroll} -> {thumbs_y})"
        );
        prev_thumbs_scroll = thumbs_y;
    }
    assert!(
        prev_thumbs_scroll > 200.0,
        "sweeping to page 22 must scroll the thumbnail sidebar far down (got {prev_thumbs_scroll})"
    );

    // 2. Rapid page-jump storm across distant pages faster than the 40ms coalescing window.
    //    Queued thumbnail work must coalesce cleanly without panicking, and land on the final page.
    let final_page = 18usize;
    for jump_page in [0usize, 22, 4, 19, 1, 23, 7, 15, 3, final_page] {
        r.reader.update(r.cx, |v, cx| v.go_to_page(jump_page, cx));
        r.cx.executor().advance_clock(Duration::from_millis(5));
        r.draw_frame();
    }

    // Drain all coalesced timers and bounded thumbnail workers after the burst.
    settle(&mut r, 12);

    assert_eq!(
        r.cx.read(|cx| r.reader.read(cx).current_page_for_test()),
        final_page,
        "rapid page-jump burst must settle on final target page {final_page}"
    );
    assert_eq!(
        r.cx.read(|cx| r.reader.read(cx).pending_scroll_target_for_test()),
        None,
        "pending_scroll_target must be consumed after settling"
    );
    let (anchor_page, _) = r.anchor(None);
    assert_eq!(
        anchor_page, final_page,
        "viewport anchor must stay on final page {final_page} after jump storm"
    );
    let settled_canvas_y =
        r.cx.read(|cx| r.reader.read(cx).canvas_scroll_offset_for_test().1);
    let settled_thumbs_y =
        r.cx.read(|cx| r.reader.read(cx).thumbs_scroll_offset_for_test());
    assert!(
        settled_thumbs_y > 100.0,
        "thumbnail sidebar must follow final page {final_page} (got scroll {settled_thumbs_y})"
    );

    // Subsequent coalesced redraw frames must not perturb the settled scroll positions.
    for _ in 0..4 {
        r.cx.executor().advance_clock(Duration::from_millis(60));
        r.cx.run_until_parked();
        r.force_draw_frame();
    }
    let later_canvas_y =
        r.cx.read(|cx| r.reader.read(cx).canvas_scroll_offset_for_test().1);
    let later_thumbs_y =
        r.cx.read(|cx| r.reader.read(cx).thumbs_scroll_offset_for_test());
    assert!(
        (later_canvas_y - settled_canvas_y).abs() < 1.0,
        "canvas scroll drifted after thumbnail burst settled ({settled_canvas_y} -> {later_canvas_y})"
    );
    assert!(
        (later_thumbs_y - settled_thumbs_y).abs() < 1.0,
        "thumbnail sidebar scroll drifted after burst settled ({settled_thumbs_y} -> {later_thumbs_y})"
    );

    // 3. Jumping back to page 0 returns both canvas and thumbnail sidebar cleanly to the top.
    r.reader.update(r.cx, |v, cx| v.go_to_page(0, cx));
    settle(&mut r, 8);
    assert_eq!(r.cx.read(|cx| r.reader.read(cx).current_page_for_test()), 0);
    assert!(
        r.cx.read(|cx| r.reader.read(cx).canvas_scroll_offset_for_test().1) < 24.0,
        "jumping back to page 0 should return canvas near the top"
    );
    assert!(
        r.cx.read(|cx| r.reader.read(cx).thumbs_scroll_offset_for_test()) < 10.0,
        "jumping back to page 0 should return thumbnail sidebar near the top"
    );
}

/// `(left, top, right, bottom)` in device pixels of every full-size (512 px) page tile that the
/// last frame painted. The pages of the test PDF are blank, so their tiles are plain rectangles.
fn painted_page_tiles(r: &mut ReaderRig<'_>) -> Vec<[f32; 4]> {
    r.cx.update(|window, _| {
        window
            .painted_quads()
            .iter()
            .map(|q| {
                let b = q.bounds;
                [b.left(), b.top(), b.right(), b.bottom()].map(|edge| edge.as_f32())
            })
            .filter(|[x0, y0, x1, y1]| {
                (x1 - x0 - 512.0).abs() <= 2.0 && (y1 - y0 - 512.0).abs() <= 2.0
            })
            .collect()
    })
}

/// A gap between two tiles shows the coarser page bitmap below them as a thin line through the text.
#[gpui::test]
fn pdf_page_tiles_meet_without_gaps_while_the_window_is_resized(cx: &mut TestAppContext) {
    let mut r = open_multi_page_reader_at(cx, "tile-gaps", 1, 1340.0, 1000.0, 1.2);

    for step in 0..24 {
        let width = 1340.0 + step as f32;
        r.cx.simulate_resize(size(px(width), px(1000.0)));

        // The tiles are drawn on worker threads, so wait for them in real time.
        let mut tiles = Vec::new();
        for _ in 0..400 {
            r.force_draw_frame();
            tiles = painted_page_tiles(&mut r);
            if tiles.len() >= 6 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
            r.cx.executor().advance_clock(Duration::from_millis(16));
        }
        assert!(tiles.len() >= 6, "width {width}: only {} tiles painted", tiles.len());

        for a in &tiles {
            for b in &tiles {
                if a[0] == b[0] && (b[1] - a[3]).abs() < 100.0 {
                    assert_eq!(a[3], b[1], "width {width}: gap or overlap between tile rows");
                }
                if a[1] == b[1] && (b[0] - a[2]).abs() < 100.0 {
                    assert_eq!(a[2], b[0], "width {width}: gap or overlap between tile columns");
                }
            }
        }
    }
}
