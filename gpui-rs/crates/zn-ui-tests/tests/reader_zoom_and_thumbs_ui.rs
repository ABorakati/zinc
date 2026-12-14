//! Headless GPUI UI tests for PDF reader zoom anchoring, Ctrl+wheel zoom, trackpad
//! pinch-to-zoom, and thumbnail sidebar following (Issue #27 / PR #28 + pinch-to-zoom).

use std::fs;
use std::time::Duration;

use gpui::{
    AppContext as _, Entity, Modifiers, PinchEvent, ScrollDelta, ScrollEvent, TestAppContext,
    TouchPhase, VisualTestContext, point, px, size,
};
use zn_ui_reader::ReaderView;
use zn_ui_state::AppState;
use zn_ui_tests::{EnvIsolationGuard, TempLibraryFixture};

/// Build a valid multi-page US Letter PDF (`612 x 792` pt) with `pages` blank pages.
fn make_multi_page_pdf(pages: usize) -> Vec<u8> {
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

fn open_multi_page_reader<'a>(
    cx: &'a mut TestAppContext,
    label: &str,
    pages: usize,
    width: f32,
    height: f32,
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
