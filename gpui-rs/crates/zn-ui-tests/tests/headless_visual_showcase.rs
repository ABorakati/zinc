//! Offscreen headless GPU (`WgpuHeadlessRenderer`) visual showcase capture for screenshots & GIFs.
//!
//! Run manually with:
//! `ZN_SHOT_DIR=/tmp/zinc-shots cargo test --manifest-path gpui-rs/Cargo.toml -p zn-ui-tests --test ui headless_visual_showcase -- --ignored --nocapture`

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AnyWindowHandle, AppContext as _, HeadlessAppContext, Modifiers, Pixels, PlatformInput, Point,
    ScrollDelta, ScrollEvent, ScrollSource, TouchPhase, point, px, size,
};
use zn_gpui_app::ZincApp;
use zn_ui_state::{
    ActiveTab, AppState, MenuAction, QuickSearchMode, SplitTabOrientation, SplitTabPane,
};
use zn_ui_theme::{ThemeMode, ZincAssets, register_bundled_fonts};

const W: f32 = 1280.0;
const H: f32 = 800.0;

fn draw_and_save(
    cx: &mut HeadlessAppContext,
    win: AnyWindowHandle,
    path: &Path,
) {
    cx.run_until_parked();
    let _ = cx.update_window(win, |_, window, app| {
        window.refresh();
        let _ = window.draw(app);
    });
    cx.run_until_parked();
    let _ = cx.update_window(win, |_, window, app| {
        window.refresh();
        let _ = window.draw(app);
    });
    let img = cx
        .capture_screenshot(win)
        .unwrap_or_else(|e| panic!("capture_screenshot failed for {}: {e:?}", path.display()));
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    img.save(path)
        .unwrap_or_else(|e| panic!("failed to save {}: {e}", path.display()));
}

fn scroll_at(
    cx: &mut HeadlessAppContext,
    win: AnyWindowHandle,
    position: Point<Pixels>,
    dy: f32,
) {
    let _ = cx.update_window(win, |_, window, app| {
        window.dispatch_event(
            PlatformInput::Scroll(ScrollEvent {
                position,
                delta: ScrollDelta::Pixels(point(px(0.0), px(dy))),
                modifiers: Modifiers::default(),
                touch_phase: TouchPhase::Moved,
                source: ScrollSource::Pointer,
            }),
            app,
        );
    });
    cx.advance_clock(Duration::from_millis(16));
    cx.run_until_parked();
}

#[test]
#[ignore]
fn capture_headless_screenshots_and_gif_frames() {
    let out_dir = std::env::var("ZN_SHOT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp/zinc-showcase"));
    std::fs::create_dir_all(&out_dir).expect("create out dir");

    let text_system = gpui_platform::current_platform(true).text_system();
    let mut cx = HeadlessAppContext::with_platform(
        text_system,
        Arc::new(ZincAssets::discover()),
        || gpui_platform::current_headless_renderer(),
    );

    cx.update(|app| {
        register_bundled_fonts(app);
    });

    let mut app_state = AppState::open(None, true).expect("open demo library");
    app_state.theme_mode = ThemeMode::Light;
    app_state.left_open = true;
    app_state.right_open = true;
    app_state.reload_items_sync();

    let tokens = app_state.build_theme_tokens();
    cx.update(|app| app.set_global(tokens));
    let state = cx.update(|app| app.new(|_| app_state));

    let state_for_view = state.clone();
    let window = cx
        .open_window(size(px(W), px(H)), move |_, app| {
            app.new(|cx| ZincApp::new(state_for_view, cx))
        })
        .expect("open offscreen window");
    let win: AnyWindowHandle = window.into();

    // Warm up layout & fonts.
    draw_and_save(&mut cx, win, &out_dir.join("00-library-initial.png"));

    // --- GIF 3: Sidebar open/close reflow (Library view) ---
    let sb_dir = out_dir.join("frames_sidebar");
    let _ = std::fs::create_dir_all(&sb_dir);
    let sb_states = [
        (true, true),
        (false, true),
        (false, false),
        (true, false),
        (true, true),
    ];
    for (idx, (left, right)) in sb_states.iter().enumerate() {
        cx.update(|app| {
            state.update(app, |st, cx| {
                st.left_open = *left;
                st.right_open = *right;
                cx.notify();
            });
        });
        draw_and_save(&mut cx, win, &sb_dir.join(format!("frame_{idx:02}.png")));
    }

    // --- Screenshot 3: What's New modal showing v0.7.0 changelog ---
    cx.update(|app| {
        state.update(app, |st, cx| {
            st.run_menu_action(MenuAction::OpenWhatsNew, cx);
        });
    });
    draw_and_save(&mut cx, win, &out_dir.join("03-whats-new-070.png"));
    cx.update(|app| {
        state.update(app, |st, cx| {
            st.open_dialog = None;
            cx.notify();
        });
    });

    // --- Open a New Tab (simplified Library Card View + regular search options) ---
    let nt_id = cx.update(|app| state.update(app, |st, cx| st.open_new_tab(cx)));
    draw_and_save(&mut cx, win, &out_dir.join("01-new-tab-cards.png"));

    // --- GIF 1: New Tab smooth scrolling + scope switching + search options dropdown ---
    let nt_dir = out_dir.join("frames_newtab");
    let _ = std::fs::create_dir_all(&nt_dir);
    let mut nt_frame = 0usize;
    draw_and_save(&mut cx, win, &nt_dir.join(format!("frame_{nt_frame:02}.png")));
    nt_frame += 1;

    // Smooth scroll down in steps on the card list area.
    let list_center = point(px(W * 0.5), px(H * 0.62));
    for _ in 0..8 {
        scroll_at(&mut cx, win, list_center, -68.0);
        draw_and_save(&mut cx, win, &nt_dir.join(format!("frame_{nt_frame:02}.png")));
        nt_frame += 1;
    }
    // Smooth scroll back up.
    for _ in 0..8 {
        scroll_at(&mut cx, win, list_center, 68.0);
        draw_and_save(&mut cx, win, &nt_dir.join(format!("frame_{nt_frame:02}.png")));
        nt_frame += 1;
    }

    // Open the Quick Search Mode dropdown on New Tab page.
    cx.update(|app| {
        state.update(app, |st, cx| {
            let items = zn_ui_list::quick_search_mode_menu(st);
            st.open_popup_menu(point(px(28.0), px(146.0)), 236.0, items, cx);
        });
    });
    draw_and_save(&mut cx, win, &out_dir.join("02-new-tab-search-options.png"));
    for _ in 0..4 {
        draw_and_save(&mut cx, win, &nt_dir.join(format!("frame_{nt_frame:02}.png")));
        nt_frame += 1;
    }
    // Close popup menu and filter by Everything search mode.
    cx.update(|app| {
        state.update(app, |st, cx| {
            st.open_menu = None;
            st.set_qmode(QuickSearchMode::Everything, cx);
            st.set_filter_query("transformer".into(), cx);
        });
    });
    for _ in 0..4 {
        draw_and_save(&mut cx, win, &nt_dir.join(format!("frame_{nt_frame:02}.png")));
        nt_frame += 1;
    }
    cx.update(|app| {
        state.update(app, |st, cx| {
            st.set_filter_query(String::new(), cx);
            st.set_qmode(QuickSearchMode::TitleCreatorYear, cx);
        });
    });

    // --- Open a full-screen Note tab + Settings tab so we can showcase Movable Library Tab & Split View ---
    let note_key = cx.update(|app| {
        state.update(app, |st, cx| {
            st.create_and_open_note_tab(Some("Synthesis Notes"), None, cx)
        })
    });
    cx.update(|app| {
        state.update(app, |st, cx| {
            st.open_settings(None, cx);
            st.select_tab(ActiveTab::Library, cx);
        });
    });

    // --- GIF 2: Movable Library Tab + Vertical & Horizontal 2-Pane Split View + Resizing + Swapping ---
    let sp_dir = out_dir.join("frames_split");
    let _ = std::fs::create_dir_all(&sp_dir);
    let mut sp_frame = 0usize;

    // Frame: initial tab order (Library first)
    draw_and_save(&mut cx, win, &sp_dir.join(format!("frame_{sp_frame:02}.png")));
    sp_frame += 1;

    // Move Library tab after NewTab, then after Note!
    cx.update(|app| {
        state.update(app, |st, cx| {
            st.reorder_tab(&ActiveTab::Library, &ActiveTab::NewTab(nt_id.clone()), true, cx);
        });
    });
    draw_and_save(&mut cx, win, &sp_dir.join(format!("frame_{sp_frame:02}.png")));
    sp_frame += 1;

    if let Some(ref nk) = note_key {
        cx.update(|app| {
            state.update(app, |st, cx| {
                st.reorder_tab(&ActiveTab::Library, &ActiveTab::Note(nk.clone()), true, cx);
            });
        });
    }
    draw_and_save(&mut cx, win, &out_dir.join("06-moved-library-tab.png"));
    draw_and_save(&mut cx, win, &sp_dir.join(format!("frame_{sp_frame:02}.png")));
    sp_frame += 1;

    // Vertical (side-by-side) split: Library + NewTab (or Note)
    let companion = note_key
        .as_ref()
        .map(|k| ActiveTab::Note(k.clone()))
        .unwrap_or_else(|| ActiveTab::NewTab(nt_id.clone()));
    cx.update(|app| {
        state.update(app, |st, cx| {
            st.select_tab(ActiveTab::Library, cx);
            st.toggle_or_set_split(SplitTabOrientation::Vertical, Some(companion.clone()), cx);
        });
    });
    draw_and_save(&mut cx, win, &out_dir.join("04-split-vertical.png"));
    draw_and_save(&mut cx, win, &sp_dir.join(format!("frame_{sp_frame:02}.png")));
    sp_frame += 1;

    // Smoothly resize vertical split divider: 0.50 -> 0.36 -> 0.64 -> 0.50
    for ratio in [0.43f32, 0.36, 0.45, 0.56, 0.64, 0.55, 0.50] {
        cx.update(|app| {
            state.update(app, |st, cx| {
                st.set_split_ratio(ratio, cx);
            });
        });
        draw_and_save(&mut cx, win, &sp_dir.join(format!("frame_{sp_frame:02}.png")));
        sp_frame += 1;
    }

    // Swap panes
    cx.update(|app| {
        state.update(app, |st, cx| {
            st.swap_split_panes(cx);
        });
    });
    draw_and_save(&mut cx, win, &sp_dir.join(format!("frame_{sp_frame:02}.png")));
    sp_frame += 1;

    // Flip to Horizontal (top & bottom) split, put NewTab in bottom pane
    cx.update(|app| {
        state.update(app, |st, cx| {
            st.toggle_or_set_split(SplitTabOrientation::Horizontal, None, cx);
            st.focus_split_pane(SplitTabPane::Secondary, cx);
            st.select_tab(ActiveTab::NewTab(nt_id.clone()), cx);
        });
    });
    draw_and_save(&mut cx, win, &out_dir.join("05-split-horizontal.png"));
    draw_and_save(&mut cx, win, &sp_dir.join(format!("frame_{sp_frame:02}.png")));
    sp_frame += 1;

    // Resize horizontal split divider: 0.50 -> 0.35 -> 0.65 -> 0.50
    for ratio in [0.40f32, 0.35, 0.50, 0.65, 0.50] {
        cx.update(|app| {
            state.update(app, |st, cx| {
                st.set_split_ratio(ratio, cx);
            });
        });
        draw_and_save(&mut cx, win, &sp_dir.join(format!("frame_{sp_frame:02}.png")));
        sp_frame += 1;
    }

    // Close split cleanly
    cx.update(|app| {
        state.update(app, |st, cx| {
            st.close_tab_split(cx);
        });
    });
    draw_and_save(&mut cx, win, &sp_dir.join(format!("frame_{sp_frame:02}.png")));

    println!("Showcase frames saved to {}", out_dir.display());
}
