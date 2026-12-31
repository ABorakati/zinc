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

#[test]
#[ignore]
fn capture_zotero_10_11_showcase() {
    use serde_json::json;
    use zn_engine_ctl::PendingIntegrationDialog;
    use zn_ui_state::{ActiveDialog, LibraryView, PendingExternalAttachment};

    let out_dir = std::env::var("ZN_SHOT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp/zinc-z10-11-showcase"));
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

    // Warm up layout
    draw_and_save(&mut cx, win, &out_dir.join("_warmup.png"));

    // 1. Fixed What's New v0.7.0 crisp green Added badge
    cx.update(|app| {
        state.update(app, |st, cx| {
            st.run_menu_action(MenuAction::OpenWhatsNew, cx);
        });
    });
    draw_and_save(&mut cx, win, &out_dir.join("z01-whats-new-fixed-badge.png"));
    cx.update(|app| {
        state.update(app, |st, cx| {
            st.open_dialog = None;
            cx.notify();
        });
    });

    // --- GIF 2: Multi-collection select -> Structured Quick-Search -> Advanced Search -> Batch Edit ---
    let flow_dir = out_dir.join("frames_z10_flow");
    let _ = std::fs::create_dir_all(&flow_dir);
    let mut ff = 0usize;

    // Frame: Multi-collection selection in sidebar + Batch Edit across 3 selected items
    cx.update(|app| {
        state.update(app, |st, cx| {
            let col_keys: Vec<String> = st.collections.iter().take(2).map(|c| c.key.clone()).collect();
            if col_keys.len() >= 2 {
                st.toggle_select_view(st.library_id, LibraryView::Collection(col_keys[0].clone()), cx);
                st.toggle_select_view(st.library_id, LibraryView::Collection(col_keys[1].clone()), cx);
            }
            let keys: Vec<String> = st.items.iter().take(3).map(|i| i.key.clone()).collect();
            if keys.len() >= 2 {
                st.selected_keys = keys.clone();
                st.primary_selected = keys.first().cloned();
                cx.notify();
            }
        });
    });
    draw_and_save(&mut cx, win, &out_dir.join("z04-batch-edit-and-multi-select.png"));
    draw_and_save(&mut cx, win, &flow_dir.join(format!("frame_{ff:02}.png")));
    ff += 1;

    // Clear multi-select, enter structured quick-search query
    cx.update(|app| {
        state.update(app, |st, cx| {
            st.clear_multi_view_selection(cx);
            st.set_filter_query(r#"by:smith after:2024 and tag:"Key Paper""#.into(), cx);
        });
    });
    draw_and_save(&mut cx, win, &out_dir.join("z02-structured-quick-search.png"));
    draw_and_save(&mut cx, win, &flow_dir.join(format!("frame_{ff:02}.png")));
    ff += 1;

    // Open redesigned Advanced Search (pre-populated from structured quick-search!)
    cx.update(|app| {
        state.update(app, |st, cx| {
            st.run_menu_action(MenuAction::OpenSavedSearchBuilder, cx);
        });
    });
    draw_and_save(&mut cx, win, &out_dir.join("z03-advanced-search-nested.png"));
    draw_and_save(&mut cx, win, &flow_dir.join(format!("frame_{ff:02}.png")));
    ff += 1;

    // Dismiss Advanced Search & clear search
    cx.update(|app| {
        state.update(app, |st, cx| {
            st.open_dialog = None;
            st.set_filter_query(String::new(), cx);
            cx.notify();
        });
    });
    draw_and_save(&mut cx, win, &flow_dir.join(format!("frame_{ff:02}.png")));

    // --- GIF 1: Pin Tab -> Extra Library Tab -> Close Tab -> Searchable Tabs Switcher -> Reopen ---
    let tabs_dir = out_dir.join("frames_z11_tabs");
    let _ = std::fs::create_dir_all(&tabs_dir);
    let mut tf = 0usize;

    let note_key = cx.update(|app| {
        state.update(app, |st, cx| {
            let nk = st.create_and_open_note_tab(Some("Literature Synthesis"), None, cx);
            let _nt = st.open_new_tab(cx);
            let col_opt = st.collections.first().map(|c| (st.library_id, LibraryView::Collection(c.key.clone())));
            st.run_menu_action(MenuAction::NewLibraryTab(col_opt), cx);
            st.select_tab(ActiveTab::Library, cx);
            nk
        })
    });
    draw_and_save(&mut cx, win, &tabs_dir.join(format!("frame_{tf:02}.png")));
    tf += 1;

    // Pin the Note tab & close the New Tab so closed_tab_history has a recently closed entry
    cx.update(|app| {
        state.update(app, |st, cx| {
            if let Some(ref nk) = note_key {
                st.toggle_pin_tab(&ActiveTab::Note(nk.clone()), cx);
            }
            if let Some(nt) = st.new_tabs.first().cloned() {
                st.close_new_tab(&nt, cx);
            }
        });
    });
    draw_and_save(&mut cx, win, &tabs_dir.join(format!("frame_{tf:02}.png")));
    tf += 1;

    // Open Searchable Tabs Switcher modal (Ctrl+;)
    cx.update(|app| {
        state.update(app, |st, cx| {
            st.open_tabs_switcher(cx);
        });
    });
    draw_and_save(&mut cx, win, &out_dir.join("z05-tabs-switcher-and-pinned.png"));
    draw_and_save(&mut cx, win, &tabs_dir.join(format!("frame_{tf:02}.png")));
    tf += 1;

    // Close switcher & reopen closed tab (Ctrl+Shift+T)
    cx.update(|app| {
        state.update(app, |st, cx| {
            st.close_tabs_switcher(cx);
            st.reopen_closed_tab(cx);
        });
    });
    draw_and_save(&mut cx, win, &tabs_dir.join(format!("frame_{tf:02}.png")));

    // 6. Storage Quota Banner + Group-Library External Attachment Confirmation security dialog
    cx.update(|app| {
        state.update(app, |st, cx| {
            st.select_tab(ActiveTab::Library, cx);
            st.set_storage_quota_exceeded(
                Some("Zotero Storage quota exceeded (HTTP 413). Metadata continues syncing.".into()),
                cx,
            );
            st.pending_group_attachment_confirm = Some(PendingExternalAttachment {
                path: "/tmp/shared_protocol.docx".into(),
                filename: "shared_protocol.docx".into(),
                library_name: "Clinical AI Working Group".into(),
                app: None,
            });
            cx.notify();
        });
    });
    draw_and_save(&mut cx, win, &out_dir.join("z06-storage-quota-and-group-confirm.png"));
    cx.update(|app| {
        state.update(app, |st, cx| {
            st.cancel_pending_external_attachment(cx);
            st.dismiss_storage_quota_banner(cx);
        });
    });

    // 7. Upgraded Citation Dialog (standalone floating window: mode tabs, open-doc page locator suggestion & live Citation Preview)
    cx.update(|app| {
        state.update(app, |st, cx| {
            let first_item = st.items.first().cloned();
            if let Some(item) = first_item {
                st.set_reader_item_page_label(&item.key, "14");
                st.open_dialog = Some(ActiveDialog::IntegrationDialog(PendingIntegrationDialog {
                    id: "showcase-cite-1".into(),
                    secret: "demo".into(),
                    kind: "citation".into(),
                    payload: json!({
                        "items": [{
                            "key": item.key,
                            "title": item.title,
                            "creators": item.creators_summary,
                            "year": item.year,
                            "prefix": "see",
                            "locator": "14",
                            "label": "page"
                        }],
                        "citedKeys": [item.key],
                        "style": "apa"
                    }),
                }));
                cx.notify();
            }
        });
    });
    let state_for_cite = state.clone();
    let cite_win = cx
        .open_window(size(px(600.0), px(580.0)), move |_, app| {
            app.new(|cx| zn_ui_chrome::IntegrationDialogView::new(state_for_cite, true, cx))
        })
        .expect("open headless citation dialog window");
    draw_and_save(
        &mut cx,
        cite_win.into(),
        &out_dir.join("z07-citation-dialog-preview.png"),
    );

    println!("Zotero 10/11 showcase saved to {}", out_dir.display());
}

#[test]
#[ignore]
fn capture_endnote_mendeley_showcase() {
    use zn_base::traits::SqlValue;
    use zn_ui_itempane::{ItemPaneView, RelatedSubTab};

    let out_dir = std::env::var("ZN_SHOT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp/zinc-endnote-mendeley-showcase"));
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

    // Seed a multi-page `\x0c`-delimited fulltext PDF entry on the first demo item's PDF so FTS
    // resolves the exact matching attachment & page 3.
    if let Some((parent_key, att_key)) = app_state.items.first().and_then(|it| {
        it.primary_attachment
            .as_ref()
            .map(|p| (it.key.clone(), p.key.clone()))
    }) {
        let _ = app_state.db().execute(
            "INSERT INTO fulltext(attachment_key, content, source, indexed_at)
             VALUES(?1, ?2, 'hayro-pages', '2026-12-21T00:00:00Z')
             ON CONFLICT(attachment_key) DO UPDATE SET content = excluded.content",
            &[
                SqlValue::Text(att_key),
                SqlValue::Text(
                    "Page one background introduction.\x0cPage two study design and cohort.\x0cPage three randomized hepatobiliary recovery outcomes achieved p < 0.001."
                        .into(),
                ),
            ],
        );
        let _ = zn_search::search::fts::index_item(&*app_state.db(), &parent_key);
    }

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

    let gif_dir = out_dir.join("frames_em");
    let _ = std::fs::create_dir_all(&gif_dir);
    let mut gf = 0usize;

    // Warm up
    draw_and_save(&mut cx, win, &out_dir.join("_warmup.png"));

    // 1. Exact Matching PDF & Page in Full-Text Search (p. 3 badge!)
    cx.update(|app| {
        state.update(app, |st, cx| {
            st.set_qmode(QuickSearchMode::Fulltext, cx);
            st.set_filter_query("hepatobiliary".into(), cx);
        });
    });
    draw_and_save(&mut cx, win, &out_dir.join("e01-fts-exact-page-hit.png"));
    draw_and_save(&mut cx, win, &gif_dir.join(format!("frame_{gf:02}.png")));
    gf += 1;

    // Clear FTS search back to normal library view
    cx.update(|app| {
        state.update(app, |st, cx| {
            st.set_qmode(QuickSearchMode::TitleCreatorYear, cx);
            st.set_filter_query(String::new(), cx);
        });
    });

    // 2. Cite from PDF -> Quote + Citation in Word (toast + prefilled Universal Citation Manager)
    cx.update(|app| {
        state.update(app, |st, cx| {
            if let Some(item) = st.items.first().cloned() {
                st.cite_quote_in_word(
                    &item.key,
                    "Enhanced recovery protocols reduced postoperative hospital stay by 2.4 days without increasing readmissions.",
                    Some("3".into()),
                    cx,
                );
            }
        });
    });
    draw_and_save(&mut cx, win, &gif_dir.join(format!("frame_{gf:02}.png")));
    gf += 1;

    let state_for_cite = state.clone();
    let cite_win = cx
        .open_window(size(px(600.0), px(660.0)), move |_, app| {
            app.new(|cx| zn_ui_chrome::IntegrationDialogView::new(state_for_cite, true, cx))
        })
        .expect("open headless citation dialog window");
    draw_and_save(
        &mut cx,
        cite_win.into(),
        &out_dir.join("e02-cite-quote-dialog.png"),
    );

    // Dismiss integration dialog
    cx.update(|app| {
        state.update(app, |st, cx| {
            st.open_dialog = None;
            cx.notify();
        });
    });

    // 3. Item Pane Related section: Cited By & Related Records (single-section panel so Related is front and center)
    let state_for_rel = state.clone();
    let rel_win = cx
        .open_window(size(px(440.0), px(640.0)), move |_, app| {
            app.new(|cx| ItemPaneView::new_section(state_for_rel, zn_ui_state::ItemSection::Related, cx))
        })
        .expect("open headless related section window");

    // 3a. Cited By tab in Item Pane Related section
    let _ = cx.update_window(rel_win.into(), |view, _win, app| {
        if let Ok(ip) = view.downcast::<ItemPaneView>() {
            ip.update(app, |pane, cx| {
                pane.set_related_tab(RelatedSubTab::CitedBy, cx);
            });
        }
    });
    draw_and_save(&mut cx, rel_win.into(), &out_dir.join("e03-itempane-cited-by.png"));

    // 3b. Related Records tab in Item Pane Related section
    let _ = cx.update_window(rel_win.into(), |view, _win, app| {
        if let Ok(ip) = view.downcast::<ItemPaneView>() {
            ip.update(app, |pane, cx| {
                pane.set_related_tab(RelatedSubTab::RelatedRecords, cx);
            });
        }
    });
    draw_and_save(
        &mut cx,
        rel_win.into(),
        &out_dir.join("e04-itempane-related-records.png"),
    );

    // 4. Author Auto-Suggest in Item Pane Info section (Add Creator -> typing "s" suggests authors!)
    let state_for_ip = state.clone();
    let ip_win = cx
        .open_window(size(px(440.0), px(640.0)), move |_, app| {
            app.new(|cx| ItemPaneView::new(state_for_ip, cx))
        })
        .expect("open headless itempane window");
    cx.update(|app| {
        state.update(app, |st, cx| {
            st.active_itempane_section = "info".into();
            cx.notify();
        });
    });
    let _ = cx.update_window(ip_win.into(), |view, win, app| {
        if let Ok(ip) = view.downcast::<ItemPaneView>() {
            ip.update(app, |pane, cx| {
                pane.test_begin_creator_edit(None, false, win, cx);
                pane.test_set_creator_inputs("s", "", cx);
            });
        }
    });
    draw_and_save(
        &mut cx,
        ip_win.into(),
        &out_dir.join("e05-itempane-author-autosuggest.png"),
    );
    let _ = gf;

    println!("EndNote/Mendeley showcase saved to {}", out_dir.display());
}

#[test]
#[ignore]
fn capture_semantic_search_showcase() {
    use std::time::Instant;
    use zn_search::semantic::simd::{ChunkMeta, VectorArena};
    use zn_ui_itempane::{ItemPaneView, RelatedSubTab};
    use zn_ui_settings::SettingsView;

    let out_dir = std::env::var("ZN_SHOT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp/zinc-semantic-showcase"));
    std::fs::create_dir_all(&out_dir).expect("create out dir");

    // Quick SIMD + multi-threaded arena throughput sanity check (10,000 x 256-dim i8 vectors)
    let mut bench_arena = VectorArena::with_capacity(10_000);
    let mut seed = 0x517cc1b727220a95u64;
    for i in 0..10_000usize {
        let mut v = [0i8; 256];
        for lane in &mut v {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            *lane = ((seed >> 56) as i8).clamp(-127, 127);
        }
        bench_arena.push(
            ChunkMeta {
                item_key: format!("K{i:06}"),
                chunk_index: 0,
                attachment_key: None,
                page_num: None,
            },
            &v,
        );
    }
    let query = [42i8; 256];
    let t0 = Instant::now();
    let top = bench_arena.score_query(&query, -1.0, 20);
    let elapsed_us = t0.elapsed().as_micros();
    println!("BENCH_10K_256D_SCAN_US={elapsed_us} top_len={}", top.len());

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
    app_state.init_semantic_index();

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

    draw_and_save(&mut cx, win, &out_dir.join("_warmup.png"));

    // 1. Semantic & Hybrid Search results with relevance bars
    cx.update(|app| {
        state.update(app, |st, cx| {
            st.set_qmode(QuickSearchMode::Semantic, cx);
            st.set_filter_query("liver transplantation perioperative surgery".into(), cx);
        });
    });
    draw_and_save(&mut cx, win, &out_dir.join("s01-semantic-hybrid-search.png"));

    // 2. Item Pane Related -> Similar in Library tab (< 1ms local 256-dim SIMD)
    let state_for_rel = state.clone();
    let rel_win = cx
        .open_window(size(px(440.0), px(640.0)), move |_, app| {
            app.new(|cx| {
                ItemPaneView::new_section(state_for_rel, zn_ui_state::ItemSection::Related, cx)
            })
        })
        .expect("open headless related section window");
    let _ = cx.update_window(rel_win.into(), |view, _win, app| {
        if let Ok(ip) = view.downcast::<ItemPaneView>() {
            ip.update(app, |pane, cx| {
                pane.set_related_tab(RelatedSubTab::Similar, cx);
            });
        }
    });
    draw_and_save(
        &mut cx,
        rel_win.into(),
        &out_dir.join("s02-itempane-similar-in-library.png"),
    );

    // 3. Settings -> AI
    cx.update(|app| {
        state.update(app, |st, cx| {
            st.settings_section = "ai".into();
            cx.notify();
        });
    });
    let state_for_set = state.clone();
    let set_win = cx
        .open_window(size(px(960.0), px(740.0)), move |_, app| {
            app.new(|cx| SettingsView::new(state_for_set, cx))
        })
        .expect("open headless settings window");
    draw_and_save(
        &mut cx,
        set_win.into(),
        &out_dir.join("s03-settings-semantic-search.png"),
    );

    println!("Semantic showcase saved to {}", out_dir.display());
}

#[test]
#[ignore]
fn capture_v080_docs_screenshots() {
    const DOC_W: f32 = 1400.0;
    const DOC_H: f32 = 857.0;

    let out_dir = std::env::var("ZN_SHOT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("../docs/screenshots"));
    std::fs::create_dir_all(&out_dir).expect("create docs/screenshots dir");

    let text_system = gpui_platform::current_platform(true).text_system();
    let mut cx = HeadlessAppContext::with_platform(
        text_system,
        Arc::new(ZincAssets::discover()),
        || gpui_platform::current_headless_renderer(),
    );
    cx.update(|app| {
        register_bundled_fonts(app);
    });

    for (mode, suffix) in [(ThemeMode::Light, "light"), (ThemeMode::Dark, "dark")] {
        let mut app_state = AppState::open(None, true).expect("open demo library");
        app_state.theme_mode = mode;
        app_state.left_open = true;
        app_state.right_open = true;
        app_state.reload_items_sync();
        app_state.init_semantic_index();

        let tokens = app_state.build_theme_tokens();
        cx.update(|app| app.set_global(tokens));
        let state = cx.update(|app| app.new(|_| app_state));

        let state_for_view = state.clone();
        let window = cx
            .open_window(size(px(DOC_W), px(DOC_H)), move |_, app| {
                app.new(|cx| ZincApp::new(state_for_view, cx))
            })
            .expect("open offscreen docs window");
        let win: AnyWindowHandle = window.into();

        // Warmup frame
        draw_and_save(&mut cx, win, &out_dir.join("_warmup_v080.png"));

        // 1. Semantic & Hybrid Search results in the Library view
        cx.update(|app| {
            state.update(app, |st, cx| {
                st.select_tab(ActiveTab::Library, cx);
                st.set_qmode(QuickSearchMode::Semantic, cx);
                st.set_filter_query("liver transplantation perioperative surgery".into(), cx);
            });
        });
        draw_and_save(
            &mut cx,
            win,
            &out_dir.join(format!("semantic-hybrid-search-{suffix}.png")),
        );

        // 2. Simplified Card-view New Tab page with full library search options
        cx.update(|app| {
            state.update(app, |st, cx| {
                st.set_filter_query(String::new(), cx);
                st.set_qmode(QuickSearchMode::TitleCreatorYear, cx);
                st.open_new_tab(cx);
            });
        });
        draw_and_save(
            &mut cx,
            win,
            &out_dir.join(format!("new-tab-launcher-{suffix}.png")),
        );

        // 3. 2-Pane Split Tab View (Library + PDF Reader side-by-side)
        let mut opened_att: Option<String> = None;
        cx.update(|app| {
            state.update(app, |st, cx| {
                if let ActiveTab::NewTab(id) = st.active_tab.clone() {
                    st.close_new_tab(&id, cx);
                }
                st.select_tab(ActiveTab::Library, cx);
                if let Some(detail) = st.selected_detail.as_ref() {
                    if let Some(att) = detail.children.iter().find(|c| c.item_type == "attachment") {
                        let ak = att.key.clone();
                        let title = detail
                            .data
                            .get("title")
                            .and_then(|v| v.as_str())
                            .unwrap_or("Paper")
                            .to_owned();
                        let ik = st.primary_selected.clone().unwrap_or_default();
                        st.open_attachment_tab(&ak, &title, &ik, cx);
                        opened_att = Some(ak);
                    }
                }
                let reader_tab = st.active_tab.clone();
                st.select_tab(ActiveTab::Library, cx);
                st.left_open = false;
                st.right_open = false;
                st.toggle_or_set_split(SplitTabOrientation::Vertical, Some(reader_tab), cx);
                st.set_split_ratio(0.45, cx);
                cx.notify();
            });
        });
        draw_and_save(
            &mut cx,
            win,
            &out_dir.join(format!("split-tab-view-{suffix}.png")),
        );

        // 4. Settings -> AI
        cx.update(|app| {
            state.update(app, |st, cx| {
                st.close_tab_split(cx);
                if let Some(ak) = opened_att.as_deref() {
                    st.close_reader_tab(ak, cx);
                }
                st.left_open = true;
                st.right_open = true;
                st.open_settings(Some("ai"), cx);
            });
        });
        // Past the connection details, which show paths of this computer.
        cx.run_until_parked();
        scroll_at(&mut cx, win, point(px(900.0), px(500.0)), -4000.0);
        draw_and_save(
            &mut cx,
            win,
            &out_dir.join(format!("settings-ai-{suffix}.png")),
        );

        let _ = std::fs::remove_file(out_dir.join("_warmup_v080.png"));
    }

    println!("v0.8.0 docs screenshots saved to {}", out_dir.display());
}
