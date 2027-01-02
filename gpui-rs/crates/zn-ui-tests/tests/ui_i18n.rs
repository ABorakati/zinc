//! UI internationalisation, RTL layout mirroring, hard-coded string guard, and visual matrix
//! capture tests.
//!
//! Run the fast automated checks:
//!   cargo nextest run --offline --manifest-path gpui-rs/Cargo.toml -p zn-ui-tests -E 'binary(ui) & test(/^ui_i18n::/)'
//!
//! Capture the full visual verification matrix (English, Simplified Chinese, Arabic, and
//! lengthened pseudo-locale in light and dark themes across main window, Settings, dialog, and
//! context menu):
//!   ZN_SHOT_DIR=/tmp/zinc-i18n-shots cargo test --offline --manifest-path gpui-rs/Cargo.toml -p zn-ui-tests --test ui ui_i18n::capture_i18n_visual_matrix -- --ignored --nocapture

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{
    AnyWindowHandle, AppContext as _, HeadlessAppContext, TestAppContext, point, px, size,
};
use zn_gpui_app::ZincApp;
use zn_i18n::MsgId;
use zn_test_fixtures::{EnvIsolationGuard, TempLibraryFixture};
use zn_ui_state::{ActiveDialog, ActiveTab, AppState, MenuAction};
use zn_ui_theme::bidi::Dir;
use zn_ui_theme::{ThemeMode, ThemeTokens, ZincAssets, register_bundled_fonts, tr};

/// A file of the repository. A Windows checkout ends its lines with \r\n.
fn read_source(path: impl AsRef<Path>) -> std::io::Result<String> {
    std::fs::read_to_string(path).map(|text| text.replace("\r\n", "\n"))
}

const W: f32 = 1280.0;
const H: f32 = 800.0;

static LOCALE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct LocaleResetGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl LocaleResetGuard {
    fn enter() -> Self {
        let lock = LOCALE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        zn_i18n::set_locale_preference(None);
        zn_i18n::set_os_languages(Vec::new());
        Self { _lock: lock }
    }
}

impl Drop for LocaleResetGuard {
    fn drop(&mut self) {
        zn_i18n::set_locale_preference(None);
        zn_i18n::set_os_languages(Vec::new());
    }
}

#[gpui::test]
fn a_new_tab_page_follows_the_language_and_the_look(cx: &mut TestAppContext) {
    let _reset = LocaleResetGuard::enter();
    let fixture = TempLibraryFixture::empty("new-tab-language").expect("temp fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let app_state = AppState::open(None, true).expect("open demo library");
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let st = state.clone();
    let (page, vcx) =
        cx.add_window_view(move |window, cx| {
            let library = cx.new(|cx| zn_ui_list::ItemsPaneView::new(st, cx));
            zn_ui_list::ItemsPaneView::for_new_tab("tab".to_owned(), &library, window, cx)
        });
    vcx.simulate_resize(size(px(W), px(H)));
    let drawn = std::rc::Rc::new(std::cell::Cell::new(0));
    let count = drawn.clone();
    let _watch = vcx.update(|_, cx| cx.observe(&page, move |_, _| count.set(count.get() + 1)));
    let changes: [fn(&mut AppState, &mut gpui::Context<AppState>); 4] = [
        |st, cx| st.set_ui_locale(Some("zh-Hans".to_owned()), cx),
        |st, cx| { st.theme_mode = ThemeMode::Dark; st.apply_theme(cx); },
        |st, cx| { st.contrast_level = zn_ui_theme::ContrastLevel::High; st.apply_theme(cx); },
        |st, cx| { st.corner_style = zn_ui_theme::CornerStyle::Sharp; st.apply_theme(cx); },
    ];
    for (index, change) in changes.into_iter().enumerate() {
        drawn.set(0);
        state.update(vcx, change);
        vcx.run_until_parked();
        assert!(drawn.get() > 0, "change {index} draws the page again");
    }
    vcx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(vcx.debug_bounds("new-tab-count: 6 个条目").is_some(), "the number of items is in Chinese");
}

#[gpui::test]
fn runtime_locale_switch_updates_texts_and_mirrors_rtl_panes(cx: &mut TestAppContext) {
    let _reset = LocaleResetGuard::enter();
    let fixture = TempLibraryFixture::empty("ui-i18n-rtl").expect("temp fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));

    let mut app_state = AppState::open(None, true).expect("open demo library");
    app_state.left_open = true;
    app_state.right_open = true;
    app_state.reload_items_sync();
    cx.update(|cx| cx.set_global(app_state.build_theme_tokens()));
    let state = cx.update(|cx| cx.new(|_| app_state));
    let state_for_view = state.clone();
    let (_app, vcx) = cx.add_window_view(move |_, cx| ZincApp::new(state_for_view, cx));
    vcx.simulate_resize(size(px(W), px(H)));
    vcx.update(|_, cx| {
        state.update(cx, |st, cx| {
            if let Some(first_key) = st.items.first().map(|it| it.key.clone()) {
                st.select_item(first_key, 0, false, false, cx);
            }
        });
    });

    let draw = |vcx: &mut gpui::VisualTestContext| {
        vcx.update(|window, cx| {
            window.refresh();
            let clear = window.draw(cx);
            clear.clear(cx);
        });
        vcx.run_until_parked();
    };
    draw(vcx);

    // 1. Default test locale is always English + LTR regardless of OS environment.
    let (en_dir, en_file) = vcx.update(|_, cx| (cx.global::<ThemeTokens>().dir, tr(MsgId::MenuFile)));
    assert_eq!(en_dir, Dir::Ltr);
    assert_eq!(en_file.as_ref(), "File");

    let sb_ltr = vcx
        .debug_bounds("sidebar-below-sections")
        .expect("sidebar bounds in LTR");
    let list_ltr = vcx
        .debug_bounds("items-toolbar")
        .expect("list toolbar bounds in LTR");
    let ip_ltr = vcx
        .debug_bounds("ip-section-tabs")
        .expect("item pane bounds in LTR");
    assert!(
        sb_ltr.origin.x < list_ltr.origin.x && list_ltr.origin.x < ip_ltr.origin.x,
        "LTR pane order must be Sidebar < List < ItemPane: sb={:?} list={:?} ip={:?}",
        sb_ltr.origin.x,
        list_ltr.origin.x,
        ip_ltr.origin.x
    );

    // 2. Runtime switch to Simplified Chinese: LTR + SC font fallbacks + translated labels.
    vcx.update(|_, cx| {
        state.update(cx, |st, cx| {
            st.set_ui_locale(Some("zh-Hans".to_owned()), cx);
        });
    });
    draw(vcx);
    let (zh_dir, zh_file, zh_fallbacks) = vcx.update(|_, cx| {
        let t = cx.global::<ThemeTokens>();
        (t.dir, tr(MsgId::MenuFile), t.font_fallbacks.clone())
    });
    assert_eq!(zh_dir, Dir::Ltr);
    assert_eq!(zh_file.as_ref(), "文件");
    assert!(zh_fallbacks.is_some(), "zh-Hans must populate CJK SC fallbacks");

    // 3. Runtime switch to Arabic: RTL + panes mirrored geometrically (ItemPane < List < Sidebar).
    vcx.update(|_, cx| {
        state.update(cx, |st, cx| {
            st.set_ui_locale(Some("ar".to_owned()), cx);
        });
    });
    draw(vcx);
    let (ar_dir, ar_raw, ar_file) = vcx.update(|_, cx| {
        (
            cx.global::<ThemeTokens>().dir,
            zn_i18n::t(MsgId::MenuFile),
            tr(MsgId::MenuFile),
        )
    });
    assert_eq!(ar_dir, Dir::Rtl);
    assert_eq!(ar_raw.as_str(), "ملف");
    assert!(
        ar_file.starts_with('\u{2067}') && ar_file.ends_with('\u{2069}'),
        "RTL UI text must be RLI/PDI isolated: {ar_file:?}"
    );

    let sb = vcx
        .debug_bounds("sidebar-below-sections")
        .expect("sidebar bounds in RTL");
    let list = vcx
        .debug_bounds("items-toolbar")
        .expect("list toolbar bounds in RTL");
    let ip = vcx
        .debug_bounds("ip-section-tabs")
        .expect("item pane bounds in RTL");
    assert!(
        ip.origin.x < list.origin.x && list.origin.x < sb.origin.x,
        "RTL pane order must mirror to ItemPane < List < Sidebar: ip={:?} list={:?} sb={:?}",
        ip.origin.x,
        list.origin.x,
        sb.origin.x
    );

    // 4. Runtime switch to pseudo-locales (lengthened & RTL).
    vcx.update(|_, cx| {
        state.update(cx, |st, cx| {
            st.set_ui_locale(Some("qps-ploc".to_owned()), cx);
        });
    });
    draw(vcx);
    assert_eq!(
        vcx.update(|_, cx| cx.global::<ThemeTokens>().dir),
        Dir::Ltr
    );
    let pseudo_file = tr(MsgId::MenuFile);
    assert!(
        pseudo_file.starts_with('[') && pseudo_file.len() > "File".len(),
        "qps-ploc must bracket and lengthen strings: got {pseudo_file:?}"
    );

    vcx.update(|_, cx| {
        state.update(cx, |st, cx| {
            st.set_ui_locale(Some("qps-rtl".to_owned()), cx);
        });
    });
    draw(vcx);
    assert_eq!(
        vcx.update(|_, cx| cx.global::<ThemeTokens>().dir),
        Dir::Rtl
    );

    // 5. Switch back to English and verify LTR order restores cleanly.
    vcx.update(|_, cx| {
        state.update(cx, |st, cx| {
            st.set_ui_locale(Some("en".to_owned()), cx);
        });
    });
    draw(vcx);
    let (back_dir, back_file) =
        vcx.update(|_, cx| (cx.global::<ThemeTokens>().dir, tr(MsgId::MenuFile)));
    assert_eq!(back_dir, Dir::Ltr);
    assert_eq!(back_file.as_ref(), "File");
}

#[test]
fn english_state_open_ignores_host_os_locale_for_test_isolation() {
    let _reset = LocaleResetGuard::enter();
    zn_i18n::set_locale_preference(None);
    let st = AppState::open(None, true).expect("open demo state");
    assert_eq!(zn_i18n::active_locale().as_ref(), "en");
    assert_eq!(st.build_theme_tokens().dir, Dir::Ltr);
}

#[gpui::test]
fn default_language_is_english_on_non_english_os_and_explicit_choice_persists(
    cx: &mut TestAppContext,
) {
    let _reset = LocaleResetGuard::enter();
    let fixture = TempLibraryFixture::empty("ui-i18n-default-policy").expect("temp fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));

    struct ZNLocaleEnvGuard(Option<std::ffi::OsString>);
    impl ZNLocaleEnvGuard {
        fn set(val: &str) -> Self {
            let prev = std::env::var_os("ZN_LOCALE");
            unsafe {
                std::env::set_var("ZN_LOCALE", val);
            }
            Self(prev)
        }
        fn update(&self, val: &str) {
            unsafe {
                std::env::set_var("ZN_LOCALE", val);
            }
        }
    }
    impl Drop for ZNLocaleEnvGuard {
        fn drop(&mut self) {
            match &self.0 {
                Some(v) => unsafe { std::env::set_var("ZN_LOCALE", v) },
                None => unsafe { std::env::remove_var("ZN_LOCALE") },
            }
        }
    }

    // 1. Fresh install / upgrade from an older version (no `ui_locale` in prefs.json) on a
    //    Chinese system stays in English and LTR.
    let env_locale = ZNLocaleEnvGuard::set("zh-CN");
    let state = cx.update(|cx| {
        let st = AppState::open(Some(fixture.db_path.to_string_lossy().into_owned()), false)
            .expect("open temp library");
        cx.new(|_| st)
    });
    cx.update(|cx| {
        state.update(cx, |st, cx| {
            assert_eq!(st.ui_locale, None);
            st.init_ui_locale_from_os(cx);
        });
    });
    assert_eq!(zn_i18n::active_locale().as_ref(), "en");
    assert_eq!(zn_i18n::active_dir(), zn_i18n::TextDir::Ltr);
    assert_eq!(
        cx.update(|cx| state.read(cx).build_theme_tokens().dir),
        Dir::Ltr
    );
    assert_eq!(tr(MsgId::MenuFile).as_ref(), "File");

    // 2. No saved choice on an Arabic system also stays in English and LTR.
    env_locale.update("ar-SA");
    cx.update(|cx| {
        state.update(cx, |st, cx| {
            assert_eq!(st.ui_locale, None);
            st.init_ui_locale_from_os(cx);
        });
    });
    assert_eq!(zn_i18n::active_locale().as_ref(), "en");
    assert_eq!(zn_i18n::active_dir(), zn_i18n::TextDir::Ltr);
    assert_eq!(
        cx.update(|cx| state.read(cx).build_theme_tokens().dir),
        Dir::Ltr
    );

    // 3. Explicitly choosing `"system"` on a Chinese system activates Chinese and persists.
    env_locale.update("zh-CN");
    cx.update(|cx| {
        state.update(cx, |st, cx| {
            st.set_ui_locale(Some(zn_i18n::SYSTEM_LOCALE_PREF.to_owned()), cx);
        });
    });
    assert_eq!(
        cx.update(|cx| state.read(cx).ui_locale.as_deref().map(str::to_owned)),
        Some("system".to_owned())
    );
    assert_eq!(zn_i18n::active_locale().as_ref(), "zh-Hans");
    assert_eq!(tr(MsgId::MenuFile).as_ref(), "文件");

    // Simulate restart: reset global locale, reopen AppState from the same config dir, re-init.
    zn_i18n::set_locale_preference(None);
    zn_i18n::set_os_languages(Vec::new());
    let reopened_sys = cx.update(|cx| {
        let st = AppState::open(Some(fixture.db_path.to_string_lossy().into_owned()), false)
            .expect("reopen temp library after system choice");
        cx.new(|_| st)
    });
    cx.update(|cx| {
        reopened_sys.update(cx, |st, cx| {
            assert_eq!(st.ui_locale.as_deref(), Some("system"));
            st.init_ui_locale_from_os(cx);
        });
    });
    assert_eq!(zn_i18n::active_locale().as_ref(), "zh-Hans");
    assert_eq!(tr(MsgId::MenuFile).as_ref(), "文件");

    // 4. Explicitly choosing Arabic survives a restart even when the OS is English.
    env_locale.update("en-US");
    cx.update(|cx| {
        reopened_sys.update(cx, |st, cx| {
            st.set_ui_locale(Some("ar".to_owned()), cx);
        });
    });
    assert_eq!(zn_i18n::active_locale().as_ref(), "ar");
    assert_eq!(zn_i18n::active_dir(), zn_i18n::TextDir::Rtl);

    zn_i18n::set_locale_preference(None);
    zn_i18n::set_os_languages(Vec::new());
    let reopened_ar = cx.update(|cx| {
        let st = AppState::open(Some(fixture.db_path.to_string_lossy().into_owned()), false)
            .expect("reopen temp library after explicit ar choice");
        cx.new(|_| st)
    });
    cx.update(|cx| {
        reopened_ar.update(cx, |st, cx| {
            assert_eq!(st.ui_locale.as_deref(), Some("ar"));
            st.init_ui_locale_from_os(cx);
        });
    });
    assert_eq!(zn_i18n::active_locale().as_ref(), "ar");
    assert_eq!(zn_i18n::active_dir(), zn_i18n::TextDir::Rtl);
    assert_eq!(
        cx.update(|cx| reopened_ar.read(cx).build_theme_tokens().dir),
        Dir::Rtl
    );
}

/// Strips line comments (`//...`) outside of string literals from a single Rust source line.
fn strip_line_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut in_str = false;
    let mut esc = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if esc {
            esc = false;
            i += 1;
            continue;
        }
        if in_str {
            if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
        } else if b == b'"' {
            in_str = true;
        } else if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            return &line[..i];
        }
        i += 1;
    }
    line
}

/// Parses a double-quoted Rust string literal starting at `s` (which must begin with `"`).
/// Returns `(raw_inner_text, byte_index_after_closing_quote)`.
fn parse_rust_str_literal(s: &str) -> Option<(String, usize)> {
    let bytes = s.as_bytes();
    if bytes.first() != Some(&b'"') {
        return None;
    }
    let mut out = String::new();
    let mut i = 1;
    while i < bytes.len() {
        let ch = s[i..].chars().next()?;
        if ch == '\\' {
            i += 1;
            let next = s[i..].chars().next()?;
            match next {
                '"' => {
                    out.push('"');
                    i += 1;
                }
                '\\' => {
                    out.push('\\');
                    i += 1;
                }
                'n' => {
                    out.push('\n');
                    i += 1;
                }
                't' => {
                    out.push('\t');
                    i += 1;
                }
                'u' if s[i + 1..].starts_with('{') => {
                    let close = s[i + 2..].find('}')?;
                    let hex = &s[i + 2..i + 2 + close];
                    if let Ok(code) = u32::from_str_radix(hex, 16)
                        && let Some(c) = char::from_u32(code)
                    {
                        out.push(c);
                    }
                    i += 2 + close + 1;
                }
                other => {
                    out.push(other);
                    i += other.len_utf8();
                }
            }
        } else if ch == '"' {
            return Some((out, i + 1));
        } else {
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    None
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_lower_technical_id(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    let mut depth = 0usize;
    let mut has_outside = false;
    for b in s.bytes() {
        match b {
            b'{' => depth += 1,
            b'}' => depth = depth.saturating_sub(1),
            _ if depth > 0 => {}
            b if b.is_ascii_lowercase()
                || b.is_ascii_digit()
                || matches!(b, b'-' | b'_' | b'.' | b'/' | b':') =>
            {
                has_outside = true;
            }
            _ => return false,
        }
    }
    has_outside
}

/// Strips every `#[cfg(test)]` or `#[cfg(all(test, ...))]` item/module from Rust source code
/// while keeping any non-test production code that appears after an inline `#[cfg(test)] mod`
/// block (for example in `zn-ui-settings/src/view.rs` and `zn-gpui-app/src/desktop.rs`).
/// Replaces stripped bytes with matching `\n` counts so reported line numbers stay exact.
fn strip_cfg_test_items(source: &str) -> String {
    fn skip_raw_string(bytes: &[u8], i: usize) -> Option<usize> {
        if bytes.get(i) != Some(&b'r') {
            return None;
        }
        let mut j = i + 1;
        let mut hashes = 0usize;
        while bytes.get(j) == Some(&b'#') {
            hashes += 1;
            j += 1;
        }
        if bytes.get(j) != Some(&b'"') {
            return None;
        }
        j += 1;
        while j < bytes.len() {
            if bytes[j] == b'"' {
                let mut k = j + 1;
                let mut h = 0usize;
                while h < hashes && bytes.get(k) == Some(&b'#') {
                    h += 1;
                    k += 1;
                }
                if h == hashes {
                    return Some(k);
                }
            }
            j += 1;
        }
        Some(bytes.len())
    }

    fn skip_char_literal(bytes: &[u8], i: usize) -> Option<usize> {
        if bytes.get(i) != Some(&b'\'') {
            return None;
        }
        if bytes.get(i + 1) == Some(&b'\\') {
            // Escaped char literal like `'\''`, `'\\'`, `'\n'`, `'\u{...}'`
            let mut j = i + 2;
            while j < bytes.len() && bytes[j] != b'\'' && bytes[j] != b'\n' {
                j += 1;
            }
            if bytes.get(j) == Some(&b'\'') {
                return Some(j + 1);
            }
            return None;
        }
        // Single-char literal `'x'` (not a lifetime like `'a`)
        if i + 2 < bytes.len() && bytes[i + 1] != b'\n' && bytes[i + 1] != b'\'' {
            let mut j = i + 1;
            // Advance one UTF-8 char
            if bytes[j] < 0x80 {
                j += 1;
            } else {
                j += 1;
                while j < bytes.len() && (bytes[j] & 0xC0) == 0x80 {
                    j += 1;
                }
            }
            if bytes.get(j) == Some(&b'\'') {
                return Some(j + 1);
            }
        }
        None
    }

    fn skip_non_code_token(source: &str, bytes: &[u8], i: usize) -> Option<usize> {
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
            let mut j = i + 2;
            while j < bytes.len() && bytes[j] != b'\n' {
                j += 1;
            }
            return Some(j);
        }
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let mut j = i + 2;
            let mut depth = 1usize;
            while j < bytes.len() && depth > 0 {
                if bytes[j] == b'/' && bytes.get(j + 1) == Some(&b'*') {
                    depth += 1;
                    j += 2;
                } else if bytes[j] == b'*' && bytes.get(j + 1) == Some(&b'/') {
                    depth -= 1;
                    j += 2;
                } else {
                    j += 1;
                }
            }
            return Some(j);
        }
        if bytes[i] == b'"' {
            if let Some((_, adv)) = parse_rust_str_literal(&source[i..]) {
                return Some(i + adv);
            }
        }
        if bytes[i] == b'r' {
            let prev_ident = i > 0 && is_ident_char(bytes[i - 1]);
            if !prev_ident {
                if let Some(end) = skip_raw_string(bytes, i) {
                    return Some(end);
                }
            }
        }
        if bytes[i] == b'\'' {
            if let Some(end) = skip_char_literal(bytes, i) {
                return Some(end);
            }
        }
        None
    }

    fn is_cfg_test_attr(rest: &str) -> Option<usize> {
        if !rest.starts_with("#[cfg(") {
            return None;
        }
        let close = rest.find(")]")?;
        let inner = rest["#[cfg(".len()..close].trim();
        let is_test = inner == "test"
            || (inner.starts_with("all(")
                && inner.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                    .any(|tok| tok == "test")
                && !inner.contains("not(test)"));
        is_test.then_some(close + 2)
    }

    let bytes = source.as_bytes();
    let mut out = String::with_capacity(source.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if let Some(next) = skip_non_code_token(source, bytes, i) {
            out.push_str(&source[i..next]);
            i = next;
            continue;
        }
        if bytes[i] == b'#' {
            if let Some(attr_len) = is_cfg_test_attr(&source[i..]) {
                let start = i;
                let mut j = i + attr_len;
                // Advance past any following attributes, signature, and item body (`{ ... }` or `;`).
                while j < bytes.len() {
                    if let Some(next) = skip_non_code_token(source, bytes, j) {
                        j = next;
                        continue;
                    }
                    match bytes[j] {
                        b';' => {
                            j += 1;
                            break;
                        }
                        b'{' => {
                            let mut depth = 1usize;
                            j += 1;
                            while j < bytes.len() && depth > 0 {
                                if let Some(next) = skip_non_code_token(source, bytes, j) {
                                    j = next;
                                    continue;
                                }
                                match bytes[j] {
                                    b'{' => depth += 1,
                                    b'}' => depth -= 1,
                                    _ => {}
                                }
                                j += 1;
                            }
                            break;
                        }
                        _ => j += 1,
                    }
                }
                for _ in source[start..j].bytes().filter(|&b| b == b'\n') {
                    out.push('\n');
                }
                i = j;
                continue;
            }
        }
        let ch = source[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Scans non-test code of a UI Rust source file for hard-coded user-visible string literals in:
/// - `.child("...")`
/// - struct field labels/titles/headings/descriptions/subtitles/placeholders/prompts/tooltips/messages
/// - tooltip builders (`tooltip`, `text_tooltip`, `tag_tooltip`, `topbar_tooltip`, `toolbar_tooltip`,
///   `cite_settings_tooltip`, `Tooltip::text`)
/// - text input placeholders (`ZnTextInput::new`, `TextInput::new`, `set_placeholder`)
/// - accessibility labels (`aria_label`, `with_aria_label`, `(Role::..., ...)`)
/// - menu items (`PopupMenuItem::Heading`, `MenuItem::new`, `MenuItem::action`)
/// - dialog/badge/toast/UI helper builders (`render_input_dialog`, `render_question_dialog`,
///   `render_confirm_dialog`, `render_attachment_confirm_dialog`, `dialog_title`,
///   `dialog_description`, `dialog_field_label`, `status_badge`, `Badge::new`, `Alert::new`,
///   `push_toast`, `toast_info`, `toast_error`, `toast_success`, `.toast`, `setting_row`,
///   `setting_row_block`, `section_header`, `card_header`, `empty_panel_state`,
///   `empty_sidebar_state`, `popover_primary_btn`, `popover_outline_btn`, `compact_action_pill`,
///   `quiet_button`, `render_small_action_btn`, `wide_btn`, `tb_wide_btn`, `filter_chip`,
///   `text_line`, `note_line`, `error_line`, `preview_note`, `group_heading`, `oauth_step`,
///   `tabs_switcher_badge`, `update_notification_action_button`, `start_card`, `engine_card`,
///   `connector_card`, `integration_row`, `settings_section`, `settings_toggle_row`,
///   `render_status_card`, `render_port_status_row`, `render_toggle_row`, `watch_list`,
///   `name_field`)
/// - button helpers (`button(id, "...")`, `Button::new(id, "...")`)
fn scan_hardcoded_ui_literals(source: &str) -> Vec<(usize, &'static str, String)> {
    let stripped = strip_cfg_test_items(source);
    let mut non_test = String::with_capacity(stripped.len());
    for raw_line in stripped.lines() {
        non_test.push_str(strip_line_comment(raw_line));
        non_test.push('\n');
    }

    let mut hits = Vec::new();
    let bytes = non_test.as_bytes();
    let mut line_no = 1usize;
    let mut i = 0usize;

    let mut record = |line: usize, kind: &'static str, lit: String| {
        if lit.contains('\n') || !has_visible_alphabetic_prose(&lit) {
            return;
        }
        if matches!(kind, "menu" | "dialog_or_toast" | "helper") && is_lower_technical_id(&lit) {
            return;
        }
        hits.push((line, kind, lit));
    };

    /// Returns `true` when `lit` contains alphabetic characters outside `{placeholder}` braces
    /// (so format-only glue like `"{label}, {}"` is ignored while `"Step {}: {}"` or
    /// `"Delete tag \"{tag}\"?"` is flagged).
    fn has_visible_alphabetic_prose(lit: &str) -> bool {
        let mut depth = 0usize;
        for ch in lit.chars() {
            match ch {
                '{' => depth += 1,
                '}' => depth = depth.saturating_sub(1),
                c if depth == 0 && c.is_alphabetic() => return true,
                _ => {}
            }
        }
        false
    }

    /// Scans every string literal inside a balanced expression (for `aria_label(...)`,
    /// `with_aria_label(...)`, `(Role::..., ...)`, or UI text-drawing helper calls), skipping
    /// `tf`/`tp`/`tr_args` placeholder-name tuples and nested closure/debug-selector IDs.
    fn scan_expr_literals(
        expr: &str,
        start_line: usize,
        kind: &'static str,
        record: &mut impl FnMut(usize, &'static str, String),
    ) {
        let eb = expr.as_bytes();
        let mut k = 0usize;
        let mut cur_line = start_line;
        while k < eb.len() {
            if eb[k] == b'\n' {
                cur_line += 1;
                k += 1;
                continue;
            }
            if !expr.is_char_boundary(k) {
                k += 1;
                continue;
            }
            // Skip callback closures inside helper calls (e.g. `move |...| { ... }` or `cx.listener(...)`)
            // so we only inspect the helper's text arguments and don't double-report nested calls.
            if kind == "helper"
                && (expr[k..].starts_with("move |")
                    || expr[k..].starts_with("cx.listener(")
                    || expr[k..].starts_with(".on_click(")
                    || expr[k..].starts_with(".debug_selector("))
            {
                // Advance to next top-level comma or end of expr.
                let mut depth = 0i32;
                while k < eb.len() {
                    if eb[k] == b'\n' {
                        cur_line += 1;
                    } else if eb[k] == b'"' {
                        if let Some((_, adv)) = parse_rust_str_literal(&expr[k..]) {
                            cur_line += expr[k..k + adv].bytes().filter(|&b| b == b'\n').count();
                            k += adv;
                            continue;
                        }
                    } else if matches!(eb[k], b'(' | b'[' | b'{') {
                        depth += 1;
                    } else if matches!(eb[k], b')' | b']' | b'}') {
                        if depth == 0 {
                            break;
                        }
                        depth -= 1;
                    } else if eb[k] == b',' && depth == 0 {
                        break;
                    }
                    k += 1;
                }
                continue;
            }
            if eb[k] == b'"' {
                if let Some((lit, adv)) = parse_rust_str_literal(&expr[k..]) {
                    let lit_line = cur_line;
                    cur_line += expr[k..k + adv].bytes().filter(|&b| b == b'\n').count();
                    let after_lit = expr[k + adv..].trim_start();
                    // Skip placeholder key strings inside `("key", Arg::...)` or `("key", zn_i18n::Arg::...)`.
                    let is_i18n_arg_key = after_lit.strip_prefix(',').is_some_and(|rest| {
                        let r = rest.trim_start();
                        r.starts_with("Arg::") || r.starts_with("zn_i18n::Arg::")
                    });
                    if !is_i18n_arg_key {
                        record(lit_line, kind, lit);
                    }
                    k += adv;
                    continue;
                }
            }
            k += 1;
        }
    }

    /// Given `s` starting right after an opening `(`, returns the slice up to the matching `)`
    /// (respecting nested delimiters and string literals).
    fn slice_until_matching_paren(s: &str) -> Option<&str> {
        let sb = s.as_bytes();
        let mut depth = 0i32;
        let mut j = 0usize;
        while j < sb.len() {
            if !s.is_char_boundary(j) {
                j += 1;
                continue;
            }
            match sb[j] {
                b'"' => {
                    if let Some((_, adv)) = parse_rust_str_literal(&s[j..]) {
                        j += adv;
                        continue;
                    }
                }
                b'(' | b'[' | b'{' => depth += 1,
                b')' => {
                    if depth == 0 {
                        return Some(&s[..j]);
                    }
                    depth -= 1;
                }
                b']' | b'}' => {
                    depth -= 1;
                }
                _ => {}
            }
            j += 1;
        }
        None
    }

    // Single-argument sinks: `callee("...")`
    const SINGLE_ARG_SINKS: &[(&str, &str)] = &[
        (".child(", "child"),
        ("tooltip(", "tooltip"),
        ("text_tooltip(", "tooltip"),
        ("tag_tooltip(", "tooltip"),
        ("topbar_tooltip(", "tooltip"),
        ("toolbar_tooltip(", "tooltip"),
        ("cite_settings_tooltip(", "tooltip"),
        ("Tooltip::text(", "tooltip"),
        ("ZnTextInput::new(", "placeholder"),
        ("TextInput::new(", "placeholder"),
        ("set_placeholder(", "placeholder"),
        (".placeholder(", "placeholder"),
        ("PopupMenuItem::Heading(", "menu"),
        ("MenuItem::new(", "menu"),
        ("MenuItem::action(", "menu"),
        ("dialog_title(", "dialog_or_toast"),
        ("dialog_description(", "dialog_or_toast"),
        ("status_badge(", "dialog_or_toast"),
    ];

    // Full-expression UI helper sinks: every non-ID string literal passed directly to these
    // drawing helpers is checked (catches positional titles/bodies/buttons, `if/else`, `format!`).
    const HELPER_EXPR_SINKS: &[&str] = &[
        "render_input_dialog(",
        "render_question_dialog(",
        "render_confirm_dialog(",
        "render_attachment_confirm_dialog(",
        "dialog_field_label(",
        "tabs_switcher_badge(",
        "oauth_step(",
        "update_notification_action_button(",
        "Badge::new(",
        "Alert::new(",
        "compact_action_pill(",
        "empty_panel_state(",
        "empty_sidebar_state(",
        "popover_primary_btn(",
        "popover_outline_btn(",
        "setting_row(",
        "setting_row_block(",
        "section_header(",
        "card_header(",
        "quiet_button(",
        "render_small_action_btn(",
        "wide_btn(",
        "tb_wide_btn(",
        "settings_section(",
        "settings_toggle_row(",
        "filter_chip(",
        "group_heading(",
        "text_line(",
        "note_line(",
        "error_line(",
        "preview_note(",
        "render_status_card(",
        "render_port_status_row(",
        "render_toggle_row(",
        "start_card(",
        "engine_card(",
        "connector_card(",
        "integration_row(",
        "watch_list(",
        "name_field(",
        ".toast(",
        "WebSyncError::new(",
        "WebSyncError::failed(",
    ];

    // Full-expression accessibility sinks: `aria_label(<expr>)`, `with_aria_label(<expr>)`
    const ARIA_EXPR_SINKS: &[&str] = &["aria_label(", "with_aria_label("];

    // Two-argument sinks where the 2nd argument is the visible text: `callee(id, "...")`
    const SECOND_ARG_SINKS: &[(&str, &str)] = &[
        ("button(", "button"),
        ("Button::new(", "button"),
        ("push_toast(", "dialog_or_toast"),
        ("toast_info(", "dialog_or_toast"),
        ("toast_error(", "dialog_or_toast"),
        ("toast_success(", "dialog_or_toast"),
    ];

    // Struct fields holding visible text: `field: "..."` or `field: Some("...".into())`
    const FIELD_SINKS: &[&str] = &[
        "label:",
        "title:",
        "heading:",
        "description:",
        "subtitle:",
        "placeholder:",
        "prompt:",
        "tooltip:",
        "header:",
        "message:",
    ];

    while i < bytes.len() {
        if bytes[i] == b'\n' {
            line_no += 1;
            i += 1;
            continue;
        }
        // Skip string literals when scanning for call sites so we don't match inside strings.
        if bytes[i] == b'"' {
            if let Some((_, adv)) = parse_rust_str_literal(&non_test[i..]) {
                line_no += non_test[i..i + adv].bytes().filter(|&b| b == b'\n').count();
                i += adv;
                continue;
            }
        }

        if !non_test.is_char_boundary(i) {
            i += 1;
            continue;
        }
        let rest = &non_test[i..];
        let prev_ident = i > 0 && is_ident_char(bytes[i - 1]);

        let mut matched = false;

        // Accessibility expression sinks: `aria_label(<expr>)` / `with_aria_label(<expr>)`
        // (catches direct literals, `if ... { "..." } else { "..." }`, `format!("...")`, etc.)
        for &pat in ARIA_EXPR_SINKS {
            if prev_ident {
                continue;
            }
            if rest.starts_with(pat) {
                if let Some(expr) = slice_until_matching_paren(&rest[pat.len()..]) {
                    scan_expr_literals(expr, line_no, "aria", &mut record);
                }
                i += pat.len();
                matched = true;
                break;
            }
        }
        if matched {
            continue;
        }

        // UI helper expression sinks (skip function declarations `fn helper(...)`).
        let is_fn_decl = {
            let prefix = non_test[..i].trim_end();
            prefix.ends_with("fn")
                && prefix
                    .as_bytes()
                    .get(prefix.len().saturating_sub(3))
                    .is_none_or(|&b| !is_ident_char(b))
        };
        if !is_fn_decl {
            for &pat in HELPER_EXPR_SINKS {
                if !pat.starts_with('.') && prev_ident {
                    continue;
                }
                if rest.starts_with(pat) {
                    if let Some(expr) = slice_until_matching_paren(&rest[pat.len()..]) {
                        scan_expr_literals(expr, line_no, "helper", &mut record);
                    }
                    i += pat.len();
                    matched = true;
                    break;
                }
            }
        }
        if matched {
            continue;
        }

        // Accessibility role/label tuples: `(Role::Dialog, <expr>)`, `(gpui::Role::AlertDialog, <expr>)`, etc.
        if rest.starts_with('(') {
            let after_open = rest[1..].trim_start();
            if after_open.starts_with("Role::") || after_open.starts_with("gpui::Role::") {
                if let Some(inner) = slice_until_matching_paren(&rest[1..]) {
                    if let Some(comma) = inner.find(',') {
                        let label_expr = &inner[comma + 1..];
                        let comma_line =
                            line_no + inner[..comma].bytes().filter(|&b| b == b'\n').count();
                        scan_expr_literals(label_expr, comma_line, "a11y_role", &mut record);
                    }
                }
            }
        }

        for &(pat, kind) in SINGLE_ARG_SINKS {
            if !pat.starts_with('.') && prev_ident {
                continue;
            }
            if rest.starts_with(pat) {
                let after = rest[pat.len()..].trim_start();
                if let Some((lit, _)) = parse_rust_str_literal(after) {
                    record(line_no, kind, lit);
                }
                i += pat.len();
                matched = true;
                break;
            }
        }
        if matched {
            continue;
        }

        for &(pat, kind) in SECOND_ARG_SINKS {
            if prev_ident {
                continue;
            }
            if rest.starts_with(pat) {
                // Find the comma ending the 1st argument (respecting nested parens/strings).
                let after = &rest[pat.len()..];
                let mut depth = 0i32;
                let mut j = 0usize;
                let ab = after.as_bytes();
                let mut comma = None;
                while j < ab.len() {
                    if !after.is_char_boundary(j) {
                        j += 1;
                        continue;
                    }
                    match ab[j] {
                        b'"' => {
                            if let Some((_, adv)) = parse_rust_str_literal(&after[j..]) {
                                j += adv;
                                continue;
                            }
                        }
                        b'(' | b'[' | b'{' => depth += 1,
                        b')' | b']' | b'}' => {
                            if depth == 0 {
                                break;
                            }
                            depth -= 1;
                        }
                        b',' if depth == 0 => {
                            comma = Some(j);
                            break;
                        }
                        _ => {}
                    }
                    j += 1;
                }
                if let Some(cpos) = comma {
                    let arg2 = after[cpos + 1..].trim_start();
                    if let Some((lit, _)) = parse_rust_str_literal(arg2) {
                        record(line_no, kind, lit);
                    }
                }
                i += pat.len();
                matched = true;
                break;
            }
        }
        if matched {
            continue;
        }

        if !prev_ident {
            for &field in FIELD_SINKS {
                if rest.starts_with(field) {
                    let after = rest[field.len()..].trim_start();
                    let candidate = after
                        .strip_prefix("Some(")
                        .map(str::trim_start)
                        .unwrap_or(after);
                    if let Some((lit, _)) = parse_rust_str_literal(candidate) {
                        record(line_no, "field", lit);
                    }
                    i += field.len();
                    matched = true;
                    break;
                }
            }
            if matched {
                continue;
            }
        }

        i += 1;
    }

    hits
}

/// Guard against hard-coded English UI prose across ALL eight GPUI UI crates.
///
/// Every exception must be listed by exact literal text with a reason, and only proper names,
/// file/format/licence names, technical symbols/templates, sample fixture data, or internal IDs
/// may appear in the allowlist.
#[test]
fn hardcoded_ui_string_guard_cannot_grow() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates dir");

    let ui_crates = [
        "zn-ui-theme",
        "zn-ui-chrome",
        "zn-ui-settings",
        "zn-ui-state",
        "zn-ui-itempane",
        "zn-ui-list",
        "zn-gpui-app",
        "zn-ui-reader",
        "zn-chat-ui",
    ];

    // Static descriptor tables whose entries are translated by ID lookup in their respective
    // renderers (`setting_label_tr`/`setting_desc_tr`, `localized_column_label`,
    // `shortcut_command_label_tr`).
    let static_meta_tables = [
        "zn-ui-settings/src/sections.rs",
        "zn-ui-list/src/table.rs",
        "zn-ui-state/src/shortcuts.rs",
    ];

    // Strict allowlist by exact text with reason: ONLY proper names, format/licence/product names,
    // code/URL/pattern examples, sample paper titles, and internal technical identifiers.
    let allowlist: &[(&str, &str)] = &[
        // Product, organisation, and licence proper names
        ("Zinc", "Product proper name"),
        ("GitHub", "Service proper name"),
        ("Microsoft Word", "Product proper name"),
        ("DOI", "Standard identifier acronym"),
        ("Apache-2.0", "SPDX licence identifier"),
        ("Google Scholar Search", "Default Locate engine proper name"),
        ("Zotero Style Repository", "External repository proper name"),
        ("citeproc-js runtime", "Software component proper name"),
        ("Zinc Built-in HTML Metadata", "Built-in extractor identifier"),
        ("Zinc Built-in Webpage", "Built-in extractor identifier"),
        ("YouTube Video Extractor", "Example extractor identifier"),
        ("Broken Site Plugin", "Internal fallback extractor identifier"),
        ("Fallback Custom Extractor", "Internal fallback extractor identifier"),
        // Citation, bibliography, and file format names
        ("BibTeX", "File format proper name"),
        ("BibLaTeX", "File format proper name"),
        ("Better BibTeX", "Format/plugin proper name"),
        ("Better BibLaTeX", "Format/plugin proper name"),
        ("RIS", "File format proper name"),
        ("CSL JSON", "File format proper name"),
        ("Better CSL JSON", "Format proper name"),
        ("Better CSL YAML", "Format proper name"),
        ("Zotero RDF", "File format proper name"),
        ("MODS", "Metadata standard proper name"),
        ("CSV", "File format proper name"),
        ("EndNote XML", "File format proper name"),
        ("Refer/BibIX", "File format proper name"),
        ("TEI", "Standard proper name"),
        ("PDF", "File format acronym"),
        ("Full Text PDF", "Standard Zotero attachment title stored in library DB"),
        (".bib", "File extension badge"),
        ("MATH", "Math-block technical badge"),
        // Technical syntax, pattern, and example URL placeholders
        ("#rrggbb", "Hex colour syntax placeholder"),
        (r#"{{ creators max="1" }}/{{ year }}"#, "Folder name template example"),
        (
            r#"{{ year }} {{ authors max="1" }}{{ if authorsCount > 1 }}-{{ authors max="-1" }}{{ endif }}"#,
            "File name template example",
        ),
        ("%h.ezproxy.example.edu/%p", "EZproxy URL template example"),
        ("https://library.example.edu/openurl/", "OpenURL example address"),
        ("https://cloud.example.com/remote.php/dav/files/ada", "WebDAV example address"),
        ("https://example.org/opensearch.xml", "OpenSearch example URL"),
        // Sample academic reference / demo document preview fixtures (user-data examples)
        ("Patel et al., 2026 · ", "Appearance live preview sample author/year"),
        ("Journal of Open Science", "Appearance live preview sample journal name"),
        ("1. Abstract & Clinical Rationale", "Synthetic demo PDF outline heading"),
        ("1.1 Preoperative Optimization & Stratification", "Synthetic demo PDF outline heading"),
        ("2. Perioperative Care Pathway & Outcomes", "Synthetic demo PDF outline heading"),
        ("2.1 Hemodynamic & Analgesic Management", "Synthetic demo PDF outline heading"),
        ("3. Postoperative Recovery & Implementation", "Synthetic demo PDF outline heading"),
        ("References", "Document outline/section heading parser literal"),
        (
            "Opioid-Sparing Multimodal Analgesia in Major Hepatic Resection: A Randomized Trial",
            "Synthetic demo paper reference fixture title",
        ),
        (
            "Prehabilitation and Early Mobilization in Orthotopic Liver Transplantation Cohorts",
            "Synthetic demo paper reference fixture title",
        ),
        (
            "Comparative Effectiveness of Standardized Perioperative Care Pathways: A Stepped-Wedge Trial",
            "Synthetic demo paper reference fixture title",
        ),
        (
            "Machine-Learning Risk Stratification for Postoperative Complications in High-Volume Centres",
            "Synthetic demo paper reference fixture title",
        ),
        // Internal icon names, element IDs, CSL tokens, and GPU debug labels
        ("folder-open", "Icon name passed to icon helper"),
        ("ellipsis", "Icon name passed to icon helper"),
        ("toggle-rows", "Internal widget element ID"),
        ("apply-choice", "Internal widget element ID"),
        ("page", "CSL JSON locator token key"),
        ("zinc-pdf-gpu", "WGPU device debug label"),
        ("zinc-vello-pipeline-cache", "WGPU pipeline debug label"),
        ("zinc-pdf-gpu-target", "WGPU texture debug label"),
        ("zinc-pdf-gpu-staging", "WGPU buffer debug label"),
        ("zinc-pdf-gpu-readback", "WGPU buffer debug label"),
    ];

    fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    collect_rs_files(&p, out);
                } else if p.extension().and_then(|e| e.to_str()) == Some("rs") {
                    out.push(p);
                }
            }
        }
    }

    let mut violations = Vec::new();
    for krate in ui_crates {
        let mut files = Vec::new();
        collect_rs_files(&root.join(krate).join("src"), &mut files);
        files.sort();
        for path in files {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            if static_meta_tables.contains(&rel.as_str()) {
                continue;
            }
            let src = read_source(&path)
                .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
            for (line_no, kind, lit) in scan_hardcoded_ui_literals(&src) {
                if !allowlist.iter().any(|(allowed, _)| *allowed == lit) {
                    violations.push(format!("{rel}:{line_no} [{kind}] {lit:?}"));
                }
            }
        }
    }

    assert!(
        violations.is_empty(),
        "Found {} unallowlisted hard-coded UI string(s) across the 9 UI crates:\n{}",
        violations.len(),
        violations.join("\n")
    );
}

/// Verifies that the hard-coded UI string guard catches accessibility labels written as
/// `(Role::..., ...)` tuples, `aria_label(if ... { "..." } else { "..." })`, and
/// `aria_label(format!("..."))`, while ignoring `tr`/`tf` placeholder key names and
/// punctuation-only format glue.
#[test]
fn hardcoded_ui_string_guard_catches_accessibility_labels() {
    let sample = r#"
        fn demo(expanded: bool, name: &str) -> (Role, String) {
            let _a = div().aria_label(if expanded { "Collapse items" } else { "Expand items" });
            let _b = div().aria_label(format!("Step {}: {}", 1, name));
            let _c = div().aria_label(tf(MsgId::DialogA11yDeleteTag, &[("tag", Arg::Text(name))]));
            let _d = div().aria_label(format!("{name}, {}", tr(MsgId::ListChildNote)));
            match expanded {
                true => (Role::AlertDialog, format!("Delete \"{name}\"?")),
                false => (Role::Dialog, "Document Scanner".into()),
            }
        }
    "#;
    let hits = scan_hardcoded_ui_literals(sample);
    let found: Vec<(&str, &str)> = hits
        .iter()
        .map(|(_, kind, lit)| (*kind, lit.as_str()))
        .collect();
    assert!(found.contains(&("aria", "Collapse items")), "hits: {found:?}");
    assert!(found.contains(&("aria", "Expand items")), "hits: {found:?}");
    assert!(found.contains(&("aria", "Step {}: {}")), "hits: {found:?}");
    assert!(
        found.contains(&("a11y_role", "Delete \"{name}\"?")),
        "hits: {found:?}"
    );
    assert!(
        found.contains(&("a11y_role", "Document Scanner")),
        "hits: {found:?}"
    );
    assert!(
        !found.iter().any(|(_, lit)| *lit == "tag" || *lit == "{name}, {}"),
        "must not flag tf arg keys or format-only glue: {found:?}"
    );

    // Also verify helper-call sinks (dialogs, toasts, badges, setting rows) catch hard-coded prose
    // while ignoring lowercase kebab element IDs with format placeholders.
    let helper_sample = r#"
        fn helpers(st: &mut S, count: usize) {
            let _d = self.render_input_dialog("Rename file", Some("Enter a new name"), "Rename", theme, cx);
            let _q = self.render_question_dialog("Overwrite?", "This replaces your data.", "Continue", btn, theme, cb, cx);
            st.toast("Saved changes", Some(format!("Updated {count} items")), kind, cx);
            let _b = Badge::new("Beta");
            let _r = setting_row("Auto-sync", "Keep library up to date", false, ctrl, theme);
            let _ok = render_small_action_btn(format!("rp-ref-open-{count}"), tr(MsgId::CommonOpen));
        }
    "#;
    let helper_hits: Vec<(&str, &str)> = scan_hardcoded_ui_literals(helper_sample)
        .into_iter()
        .map(|(_, kind, lit)| (kind, Box::leak(lit.into_boxed_str()) as &str))
        .collect();
    for expected in [
        "Rename file",
        "Enter a new name",
        "Rename",
        "Overwrite?",
        "This replaces your data.",
        "Continue",
        "Saved changes",
        "Updated {count} items",
        "Beta",
        "Auto-sync",
        "Keep library up to date",
    ] {
        assert!(
            helper_hits.contains(&("helper", expected)),
            "helper sink guard must catch {expected:?}, got {helper_hits:?}"
        );
    }
    assert!(
        !helper_hits.iter().any(|(_, lit)| *lit == "rp-ref-open-{count}"),
        "must not flag lowercase element-id templates: {helper_hits:?}"
    );
}

/// Ensures every `MsgId` defined in `zn-i18n` is referenced at least once in non-test production
/// code across `gpui-rs/crates/` so dead/unused messages never accumulate in the catalogue or
/// translation packs.
#[test]
fn every_msg_id_is_used_in_production_ui() {
    use std::collections::HashSet;

    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates dir");

    fn collect_rs(dir: &Path, out: &mut Vec<PathBuf>) {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    collect_rs(&p, out);
                } else if p.extension().and_then(|e| e.to_str()) == Some("rs") {
                    out.push(p);
                }
            }
        }
    }

    let mut used_variants: HashSet<String> = HashSet::new();
    if let Ok(crates) = std::fs::read_dir(root) {
        for entry in crates.flatten() {
            let p = entry.path();
            if !p.is_dir() {
                continue;
            }
            let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name == "zn-i18n" || name == "zn-ui-tests" {
                continue;
            }
            let src_dir = p.join("src");
            if !src_dir.is_dir() {
                continue;
            }
            let mut files = Vec::new();
            collect_rs(&src_dir, &mut files);
            for file in files {
                let Ok(raw) = read_source(&file) else {
                    continue;
                };
                let stripped = strip_cfg_test_items(&raw);
                let body = stripped.as_str();

                let bytes = body.as_bytes();
                let mut i = 0usize;
                while let Some(pos) = body[i..].find("MsgId::") {
                    let start = i + pos + "MsgId::".len();
                    let mut end = start;
                    while end < bytes.len() && is_ident_char(bytes[end]) {
                        end += 1;
                    }
                    if end > start {
                        used_variants.insert(body[start..end].to_owned());
                    }
                    i = end;
                }
            }
        }
    }

    let mut unused = Vec::new();
    for &id in MsgId::ALL {
        let variant_name = format!("{id:?}");
        if !used_variants.contains(&variant_name) {
            unused.push(format!("{variant_name} ({})", id.key()));
        }
    }

    assert!(
        unused.is_empty(),
        "Found {} unused MsgId(s) not referenced in any production UI crate:\n{}",
        unused.len(),
        unused.join("\n")
    );
}

/// Security regression guard: every `MsgId` rendered on an approval, permission, pairing,
/// open-program, plugin install/uninstall, add-on install, custom-command, permanent-deletion,
/// or `danger: true` menu surface MUST be marked `SecurityClass::Critical` so that third-party
/// language packs can never rewrite or invert their meaning.
#[test]
fn security_surfaces_use_only_critical_messages() {
    use std::collections::HashMap;
    use zn_i18n::SecurityClass;

    let crates_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates dir");

    let variant_to_id: HashMap<String, MsgId> = MsgId::ALL
        .iter()
        .map(|&id| (format!("{id:?}"), id))
        .collect();

    fn strip_trailing_test_mod(raw: &str) -> String {
        strip_cfg_test_items(raw)
    }

    fn extract_braced_from<'a>(src: &'a str, marker: &str) -> Option<&'a str> {
        let start = src.find(marker)?;
        let bytes = src.as_bytes();
        // Find the opening `{` after the marker (skipping strings/comments).
        let mut i = start + marker.len();
        let mut open = None;
        while i < bytes.len() {
            match bytes[i] {
                b'{' => {
                    open = Some(i);
                    break;
                }
                b'"' => {
                    i += 1;
                    while i < bytes.len() {
                        if bytes[i] == b'\\' {
                            i += 2;
                            continue;
                        }
                        if bytes[i] == b'"' {
                            break;
                        }
                        i += 1;
                    }
                }
                _ => {}
            }
            i += 1;
        }
        let open = open?;
        let mut depth = 1usize;
        let mut j = open + 1;
        while j < bytes.len() && depth > 0 {
            match bytes[j] {
                b'/' if j + 1 < bytes.len() && bytes[j + 1] == b'/' => {
                    j += 2;
                    while j < bytes.len() && bytes[j] != b'\n' {
                        j += 1;
                    }
                }
                b'"' => {
                    j += 1;
                    while j < bytes.len() {
                        if bytes[j] == b'\\' {
                            j += 2;
                            continue;
                        }
                        if bytes[j] == b'"' {
                            break;
                        }
                        j += 1;
                    }
                }
                b'{' => depth += 1,
                b'}' => depth -= 1,
                _ => {}
            }
            j += 1;
        }
        Some(&src[start..j.min(src.len())])
    }

    fn extract_msg_ids(chunk: &str) -> Vec<String> {
        let bytes = chunk.as_bytes();
        let mut out = Vec::new();
        let mut i = 0usize;
        while let Some(pos) = chunk[i..].find("MsgId::") {
            let start = i + pos + "MsgId::".len();
            let mut end = start;
            while end < bytes.len()
                && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_')
            {
                end += 1;
            }
            if end > start {
                out.push(chunk[start..end].to_owned());
            }
            i = end;
        }
        out
    }

    let mut violations = Vec::new();
    let mut check_chunk = |surface: &str, chunk: &str| {
        for variant in extract_msg_ids(chunk) {
            let Some(&id) = variant_to_id.get(&variant) else {
                continue;
            };
            let spec = id.spec();
            if spec.security != SecurityClass::Critical {
                violations.push(format!(
                    "{surface}: MsgId::{variant} ({}) is {:?}, expected Critical",
                    spec.key, spec.security
                ));
            }
        }
    };

    // 1. Whole-file security prompt surfaces.
    for rel in [
        "zn-gpui-app/src/prompt_window.rs",
        "zn-gpui-app/src/question_words.rs",
        "zn-ui-chrome/src/question.rs",
        "zn-ui-chrome/src/overlays/plugin_install.rs",
        "zn-ui-chrome/src/overlays/trash_confirm_dialog.rs",
    ] {
        let raw = read_source(crates_root.join(rel))
            .unwrap_or_else(|e| panic!("failed to read {rel}: {e}"));
        let prod = strip_trailing_test_mod(&raw);
        check_chunk(rel, &prod);
    }

    // 2. Named security functions and dialog blocks.
    let named_blocks: &[(&str, &str)] = &[
        ("zn-ui-chrome/src/overlays.rs", "fn render_group_attachment_confirm("),
        ("zn-ui-chrome/src/overlays.rs", "fn render_confirm_dialog("),
        ("zn-ui-chrome/src/overlays.rs", "fn render_question_dialog("),
        ("zn-ui-chrome/src/overlays.rs", "fn render_attachment_confirm_dialog("),
        ("zn-ui-chrome/src/overlays.rs", "ActiveDialog::ConfirmFirstSync(partner) =>"),
        ("zn-ui-chrome/src/overlays/backup_dialog.rs", "fn render_backup_question("),
        ("zn-ui-chrome/src/overlays.rs", "ActiveDialog::ConfirmBulkEdit {"),
        ("zn-ui-chrome/src/overlays.rs", "ActiveDialog::ConfirmMoveAttachments {"),
        ("zn-ui-chrome/src/overlays.rs", "ActiveDialog::ConfirmConvertToStored { keys, summary } =>"),
        ("zn-ui-chrome/src/overlays.rs", "ActiveDialog::ConfirmEmptyTrash { count } =>"),
        ("zn-ui-chrome/src/overlays.rs", "ActiveDialog::Question(prompt) =>"),
        ("zn-ui-chrome/src/overlays.rs", "ActiveDialog::ConfirmDeleteCollection { key, name } =>"),
        ("zn-ui-chrome/src/overlays.rs", "ActiveDialog::ConfirmDeleteCollectionAndItems { key, name } =>"),
        ("zn-ui-chrome/src/overlays.rs", "ActiveDialog::ConfirmDeleteTag { tag } =>"),
        ("zn-ui-chrome/src/overlays.rs", "ActiveDialog::ConfirmDeleteSavedSearch { key, name } =>"),
        ("zn-ui-chrome/src/overlays.rs", "let mut actions_row = div().flex().items_center().gap(px(6.));\n                if confirming"),
        ("zn-ui-state/src/backend/web_sync.rs", "pub fn first_sync_warning("),
        ("zn-chat-ui/src/sidebar.rs", "fn render_addon_setup_panel("),
        ("zn-chat-ui/src/sidebar.rs", "fn render_custom_command_form("),
        ("zn-chat-ui/src/sidebar.rs", "fn render_privacy_notice("),
        ("zn-chat-ui/src/sidebar.rs", "fn render_pending_changes("),
        ("zn-chat-ui/src/sidebar.rs", "fn render_pending_permissions("),
        ("zn-chat-ui/src/sidebar.rs", "fn render_proposals_overlay("),
        ("zn-chat-ui/src/sidebar.rs", "if confirming_remove"),
        ("zn-ui-reader/src/reader_view.rs", "let page_op_prompt = self.pending_page_op.map(|op|"),
        ("zn-ui-settings/src/zotero_port_section.rs", "fn allowed_programs("),
        ("zn-ui-settings/src/view.rs", "let mut actions_row = div().flex().flex_row().items_center().gap(px(6.));\n            if confirming"),
    ];

    let mut file_cache: HashMap<&str, String> = HashMap::new();
    for &(rel, marker) in named_blocks {
        let raw = file_cache.entry(rel).or_insert_with(|| {
            read_source(crates_root.join(rel))
                .unwrap_or_else(|e| panic!("failed to read {rel}: {e}"))
        });
        let prod = strip_trailing_test_mod(raw);
        let chunk = extract_braced_from(&prod, marker).unwrap_or_else(|| {
            panic!("security surface marker not found in {rel}: {marker:?}")
        });
        check_chunk(&format!("{rel}::{marker}"), chunk);
    }

    // 3. Every `PopupMenuItem::Action { ... danger: true ... }` across all UI crates.
    fn collect_rs(dir: &Path, out: &mut Vec<PathBuf>) {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    collect_rs(&p, out);
                } else if p.extension().and_then(|e| e.to_str()) == Some("rs") {
                    out.push(p);
                }
            }
        }
    }
    let mut danger_menus_found = 0usize;
    for krate in [
        "zn-ui-chrome",
        "zn-ui-settings",
        "zn-ui-state",
        "zn-ui-itempane",
        "zn-ui-list",
        "zn-gpui-app",
        "zn-ui-reader",
        "zn-chat-ui",
    ] {
        let mut files = Vec::new();
        collect_rs(&crates_root.join(krate).join("src"), &mut files);
        for file in files {
            let Ok(raw) = read_source(&file) else {
                continue;
            };
            let prod = strip_trailing_test_mod(&raw);
            let mut offset = 0usize;
            while let Some(pos) = prod[offset..].find("PopupMenuItem::Action") {
                let abs = offset + pos;
                if let Some(block) = extract_braced_from(&prod[abs..], "PopupMenuItem::Action") {
                    if block.contains("danger: true") {
                        danger_menus_found += 1;
                        let rel = file.strip_prefix(crates_root).unwrap_or(&file);
                        check_chunk(&format!("{} (danger menu)", rel.display()), block);
                    }
                    offset = abs + block.len();
                } else {
                    offset = abs + "PopupMenuItem::Action".len();
                }
            }
        }
    }
    assert!(
        danger_menus_found >= 10,
        "expected to scan >=10 danger: true menu items, found {danger_menus_found}"
    );

    // 4. Standalone triggers/posture toggles/install buttons outside modal confirmation bodies.
    for id in [
        MsgId::ChatAllowSuggestedEdits,
        MsgId::ChatEnableAiChat,
        MsgId::ChatTurnOnAiChat,
        MsgId::ChatOffPrivacyNote,
        MsgId::ChatWhatAssistantCanRead,
        MsgId::ChatWholeLibrary,
        MsgId::ChatOnlyWhatIChoose,
        MsgId::ChatPrivacyNotice,
        MsgId::ChatResetNotice,
        MsgId::ChatNotInListAddByCmd,
        MsgId::ChromePluginUninstall,
        MsgId::ChromePluginReviewPermissions,
        MsgId::ChromeInstallPluginEllipsis,
        MsgId::ChromeChoosePluginArchive,
        MsgId::ChromeChooseFolderEllipsis,
        MsgId::SettingsInstallFileEllipsis,
        MsgId::SettingsInstallFolderEllipsis,
        MsgId::SettingsInstallExtractorPlugin,
        MsgId::SettingsRestartToUpdate,
        MsgId::SettingsDownloadUpdate,
        MsgId::SettingsInstallStyle,
        MsgId::ItemMenuDeletePermanently,
        MsgId::ItemMenuDeleteItemsPermanently,
        MsgId::ItemMenuMoveToTrash,
        MsgId::ItemMenuMoveItemsToTrash,
        MsgId::ReaderDeletePage,
        MsgId::ReaderPageOpConfirmRotate,
        MsgId::ReaderPageOpConfirmDelete,
        MsgId::SettingsRestoreAndRestart,
        MsgId::SettingsBackupTurnOn,
        MsgId::SettingsBackupRestorePrompt,
        MsgId::SettingsSyncHttpUnencryptedWarn,
        MsgId::SettingsZlWriteWarning,
        MsgId::DupPaneMergeBtn,
        MsgId::ChromeDupKeepVersionHelp,
        MsgId::AppChatSecretRefused,
        MsgId::AppChatPermissionChanged,
        MsgId::AppChatRunExternalTool,
        MsgId::ChatPermAskerDefault,
        MsgId::PlatformThisFile,
        MsgId::PlatformRefuseProgramOpen,
        MsgId::ChatAddonConsentNotice,
        MsgId::ChatAddonAndMore,
        MsgId::ChatAddonShowFewer,
        MsgId::ChatProposalAddNote,
        MsgId::ChatProposalKindAddTags,
        MsgId::ChatProposalKindRemoveTags,
        MsgId::ChatAsksFirst,
        MsgId::ChatAsksFirstTip,
        MsgId::FirstRunAiChatDesc,
        MsgId::SetRowIntegrationsMcpLbl,
        MsgId::SetRowIntegrationsMcpDesc,
        MsgId::SettingsPortEnableLocalApiDesc,
        MsgId::SettingsMcpWordAddinFollows,
        MsgId::SettingsMcpWordAddinOlder,
        MsgId::SettingsMcpWordAddinUnknown,
        MsgId::ToastSaveOtherAiAppsErr,
        MsgId::ToastRemoveProgramErr,
        MsgId::CommonDelete,
    ] {
        if id.spec().security != SecurityClass::Critical {
            violations.push(format!(
                "standalone security control: MsgId::{id:?} ({}) is {:?}, expected Critical",
                id.key(),
                id.spec().security
            ));
        }
    }

    assert!(
        violations.is_empty(),
        "Found {} non-Critical MsgId(s) on security/approval/install/deletion surfaces:\n{}",
        violations.len(),
        violations.join("\n")
    );
}

/// Minimal pure-Rust ZIP (STORED, method 0) writer so `.znplugin` archive tests work identically
/// on Windows, macOS, and Linux without external `zip` binaries or extra dev-dependencies.
fn write_stored_zip(dest: &Path, entries: &[(&str, &[u8])]) {
    fn crc32(data: &[u8]) -> u32 {
        let mut crc: u32 = 0xFFFF_FFFF;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }

    let mut out = Vec::<u8>::new();
    let mut central = Vec::<u8>::new();
    for &(name, bytes) in entries {
        let name_bytes = name.as_bytes();
        let crc = crc32(bytes);
        let len = bytes.len() as u32;
        let offset = out.len() as u32;

        // Local file header
        out.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&0u16.to_le_bytes()); // method: stored
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0u16.to_le_bytes()); // mod date
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(bytes);

        // Central directory header
        central.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&len.to_le_bytes());
        central.extend_from_slice(&len.to_le_bytes());
        central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name_bytes);
    }

    let cd_offset = out.len() as u32;
    let cd_size = central.len() as u32;
    let count = entries.len() as u16;
    out.extend_from_slice(&central);

    // End of central directory
    out.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());

    std::fs::write(dest, out).expect("write .znplugin zip");
}

fn extract_json_code_blocks(markdown: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut rest = markdown;
    while let Some(pos) = rest.find("```json\n") {
        let after = &rest[pos + "```json\n".len()..];
        let Some(end) = after.find("\n```") else {
            break;
        };
        blocks.push(after[..end].to_owned());
        rest = &after[end + 4..];
    }
    blocks
}

/// End-to-end verification of `docs/developer-guide/translating-zinc.md`: builds the exact
/// French `.znplugin` example from the guide, installs it through Zinc's real plugin installer
/// into a throwaway plugins directory, switches to it live without restarting, checks translations
/// and fallbacks, and uninstalls it cleanly.
#[gpui::test]
fn guide_example_language_pack_installs_and_switches_live(cx: &mut TestAppContext) {
    let _reset = LocaleResetGuard::enter();
    let fixture = TempLibraryFixture::empty("ui-i18n-guide-pack").expect("temp fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));

    let plugins_dir = fixture.dir.join("plugins");
    std::fs::create_dir_all(&plugins_dir).expect("mkdir plugins");
    struct PluginsDirGuard(Option<std::ffi::OsString>);
    let _plugins_env = {
        let prev = std::env::var_os("ZN_PLUGINS_DIR");
        unsafe {
            std::env::set_var("ZN_PLUGINS_DIR", &plugins_dir);
        }
        PluginsDirGuard(prev)
    };
    impl Drop for PluginsDirGuard {
        fn drop(&mut self) {
            zn_i18n::unregister_external_pack_by_plugin_id("lang-fr@example.org");
            match &self.0 {
                Some(v) => unsafe { std::env::set_var("ZN_PLUGINS_DIR", v) },
                None => unsafe { std::env::remove_var("ZN_PLUGINS_DIR") },
            }
        }
    }

    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .expect("repo root");
    let guide = read_source(repo_root.join("docs/developer-guide/translating-zinc.md"))
        .expect("read translating-zinc.md");
    let blocks = extract_json_code_blocks(&guide);
    assert!(
        blocks.len() >= 3,
        "translating-zinc.md must contain manifest, ui.json, and glossary JSON examples"
    );

    let archive_path = fixture.dir.join("lang-fr.znplugin");
    write_stored_zip(
        &archive_path,
        &[
            ("manifest.json", blocks[0].as_bytes()),
            ("locale/fr/ui.json", blocks[1].as_bytes()),
            ("locale/fr/glossary.json", blocks[2].as_bytes()),
        ],
    );

    let state = cx.update(|cx| {
        let st = AppState::open(Some(fixture.db_path.to_string_lossy().into_owned()), false)
            .expect("open throwaway library");
        cx.new(|_| st)
    });

    // Plan install through the real plugin installer and verify zero permissions requested.
    let plan = cx.update(|cx| {
        state
            .read(cx)
            .plan_plugin_install(&archive_path)
            .expect("plan_plugin_install on guide .znplugin")
    });
    assert_eq!(plan.id, "lang-fr@example.org");
    assert_eq!(plan.name, "French (Zinc UI)");
    assert!(!plan.needs_approval, "language pack must require no permissions");
    assert!(plan.required.is_empty());

    // Install through the real plugin installer and verify live registration with no restart.
    cx.update(|cx| {
        state.update(cx, |st, cx| {
            let installed_name = st
                .install_plugin_from_path(&archive_path, cx)
                .expect("install language pack");
            assert_eq!(installed_name, "French (Zinc UI)");
        });
    });

    let langs = zn_i18n::available_languages(false);
    assert!(
        langs.iter().any(|l| l.locale == "fr" && l.native_name == "Français"),
        "installed language pack must appear immediately in available_languages: {langs:?}"
    );

    // Switch live to French and verify translated keys, plurals, placeholders, and English fallback.
    cx.update(|cx| {
        state.update(cx, |st, cx| {
            st.set_ui_locale(Some("fr".to_owned()), cx);
        });
    });
    assert_eq!(zn_i18n::active_locale().as_ref(), "fr");
    assert_eq!(tr(MsgId::MenuFile).as_ref(), "Fichier");
    assert_eq!(tr(MsgId::SidebarMyLibrary).as_ref(), "Ma bibliothèque");
    assert_eq!(tr(MsgId::SidebarTrash).as_ref(), "Corbeille");
    assert_eq!(tr(MsgId::ToolbarSearchEllipsis).as_ref(), "Rechercher…");
    assert_eq!(tr(MsgId::SettingsLanguageLabel).as_ref(), "Langue");
    assert_eq!(
        zn_i18n::tp(
            MsgId::StatusItemsCount,
            1,
            &[("total", zn_i18n::Arg::Int(1))]
        ),
        "1 document"
    );
    assert_eq!(
        zn_i18n::tp(
            MsgId::StatusItemsCount,
            4,
            &[("total", zn_i18n::Arg::Int(4))]
        ),
        "4 documents"
    );
    // Untranslated keys fall back cleanly to English.
    assert_eq!(tr(MsgId::CommonCancel).as_ref(), "Cancel");

    // Uninstall live and verify `"fr"` is unloaded and active locale falls back to English.
    cx.update(|cx| {
        state.update(cx, |st, cx| {
            st.uninstall_plugin("lang-fr@example.org", cx)
                .expect("uninstall language pack");
        });
    });
    assert!(
        !zn_i18n::available_languages(false)
            .iter()
            .any(|l| l.locale == "fr"),
        "uninstalled language pack must disappear from available_languages"
    );
    assert_eq!(zn_i18n::active_locale().as_ref(), "en");
    assert_eq!(tr(MsgId::MenuFile).as_ref(), "File");
}

/// End-to-end test across simulated restarts covering:
/// 1. Disabled language packs stay off across restarts (both in `AppState::init_ui_locale_from_os`
///    and in `load_enabled_language_packs_from_dir` used by prompt/upgrade windows), and a folder
///    merely copied into `plugins/` never auto-enables.
/// 2. Disabling/removing the active pack falls back cleanly to English (or the built-in pack of
///    that language) without error and without forgetting `prefs.json`'s saved choice, so
///    re-enabling restores the user's chosen pack automatically.
/// 3. An external `zh-Hans` pack coexists with built-in `zh-Hans` without replacing or removing it.
#[gpui::test]
fn disabled_or_removed_language_pack_stays_off_across_restart_and_restores_on_reenable(
    cx: &mut TestAppContext,
) {
    let _reset = LocaleResetGuard::enter();
    let fixture = TempLibraryFixture::empty("ui-i18n-restart-pack").expect("temp fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));

    let plugins_dir = fixture.dir.join("plugins");
    std::fs::create_dir_all(&plugins_dir).expect("mkdir plugins");
    struct RestartPluginsGuard(Option<std::ffi::OsString>);
    let _plugins_env = {
        let prev = std::env::var_os("ZN_PLUGINS_DIR");
        unsafe {
            std::env::set_var("ZN_PLUGINS_DIR", &plugins_dir);
        }
        RestartPluginsGuard(prev)
    };
    impl Drop for RestartPluginsGuard {
        fn drop(&mut self) {
            zn_i18n::unregister_external_pack_by_plugin_id("lang-fr-restart@example.org");
            zn_i18n::unregister_external_pack_by_plugin_id("custom-zh-restart@example.org");
            zn_i18n::unregister_external_pack_by_plugin_id("copied-it-restart@example.org");
            match &self.0 {
                Some(v) => unsafe { std::env::set_var("ZN_PLUGINS_DIR", v) },
                None => unsafe { std::env::remove_var("ZN_PLUGINS_DIR") },
            }
        }
    }

    // Drop an unapproved copied-in folder straight into `plugins/` (never installed).
    let copied_it = plugins_dir.join("copied-it-restart");
    std::fs::create_dir_all(copied_it.join("locale/it")).expect("mkdir copied it");
    std::fs::write(
        copied_it.join("manifest.json"),
        r#"{
  "manifest_version": 1,
  "id": "copied-it-restart@example.org",
  "name": "Italian (Copied)",
  "version": "1.0.0",
  "zinc": { "api_version": "0.1" },
  "language_pack": {
    "locale": "it",
    "native_name": "Italiano",
    "catalog": "locale/it/ui.json"
  }
}"#,
    )
    .expect("write copied it manifest");
    std::fs::write(
        copied_it.join("locale/it/ui.json"),
        r#"{"locale":"it","messages":{"menu.file":"File IT"}}"#,
    )
    .expect("write copied it catalog");

    let fr_archive = fixture.dir.join("fr-restart.znplugin");
    write_stored_zip(
        &fr_archive,
        &[
            (
                "manifest.json",
                r#"{
  "manifest_version": 1,
  "id": "lang-fr-restart@example.org",
  "name": "French (Restart Test)",
  "version": "1.0.0",
  "zinc": { "api_version": "0.1" },
  "language_pack": {
    "locale": "fr",
    "native_name": "Français",
    "english_name": "French",
    "direction": "ltr",
    "catalog": "locale/fr/ui.json"
  }
}"#
                .as_bytes(),
            ),
            (
                "locale/fr/ui.json",
                r#"{"locale":"fr","messages":{"menu.file":"Fichier"}}"#.as_bytes(),
            ),
        ],
    );

    let zh_archive = fixture.dir.join("zh-restart.znplugin");
    write_stored_zip(
        &zh_archive,
        &[
            (
                "manifest.json",
                r#"{
  "manifest_version": 1,
  "id": "custom-zh-restart@example.org",
  "name": "Community Chinese",
  "version": "1.0.0",
  "zinc": { "api_version": "0.1" },
  "language_pack": {
    "locale": "zh-Hans",
    "native_name": "简体中文",
    "english_name": "Simplified Chinese",
    "direction": "ltr",
    "catalog": "locale/zh-Hans/ui.json"
  }
}"#
                .as_bytes(),
            ),
            (
                "locale/zh-Hans/ui.json",
                r#"{"locale":"zh-Hans","messages":{"menu.file":"社区文件"}}"#.as_bytes(),
            ),
        ],
    );

    // --- Session 1: install French pack, select it, then switch it OFF ---
    let state1 = cx.update(|cx| {
        let st = AppState::open(Some(fixture.db_path.to_string_lossy().into_owned()), false)
            .expect("open session 1");
        cx.new(|_| st)
    });
    cx.update(|cx| {
        state1.update(cx, |st, cx| {
            st.init_ui_locale_from_os(cx);
            assert!(
                !zn_i18n::available_languages(false)
                    .iter()
                    .any(|l| l.plugin_id.as_deref() == Some("copied-it-restart@example.org")),
                "copied-in folder must not auto-register on startup"
            );
            st.install_plugin_from_path(&fr_archive, cx)
                .expect("install fr pack");
            st.set_ui_locale(Some("fr:lang-fr-restart@example.org".to_owned()), cx);
        });
    });
    assert_eq!(zn_i18n::active_locale().as_ref(), "fr");
    assert_eq!(tr(MsgId::MenuFile).as_ref(), "Fichier");

    // Disable the French pack live: falls back to English + LTR, keeps saved choice in prefs.
    cx.update(|cx| {
        state1.update(cx, |st, cx| {
            st.toggle_plugin_enabled("lang-fr-restart@example.org", cx);
        });
    });
    assert_eq!(zn_i18n::active_locale().as_ref(), "en");
    assert_eq!(zn_i18n::active_dir(), zn_i18n::TextDir::Ltr);
    assert_eq!(tr(MsgId::MenuFile).as_ref(), "File");
    cx.update(|cx| {
        assert_eq!(
            state1.read(cx).ui_locale.as_deref(),
            Some("fr:lang-fr-restart@example.org"),
            "disabling the active pack must not forget the user's saved choice"
        );
    });

    // --- Session 2 (simulated restart): disabled pack stays OFF, prompt helper ignores it ---
    zn_i18n::unregister_external_pack_by_plugin_id("lang-fr-restart@example.org");
    assert_eq!(
        zn_wasm_runtime::plugins::load_enabled_language_packs_from_dir(&plugins_dir),
        0,
        "prompt/upgrade loader must not register disabled or copied packs"
    );
    let state2 = cx.update(|cx| {
        let st = AppState::open(Some(fixture.db_path.to_string_lossy().into_owned()), false)
            .expect("open session 2");
        cx.new(|_| st)
    });
    cx.update(|cx| {
        state2.update(cx, |st, cx| {
            st.init_ui_locale_from_os(cx);
        });
    });
    assert_eq!(zn_i18n::active_locale().as_ref(), "en");
    assert_eq!(zn_i18n::active_dir(), zn_i18n::TextDir::Ltr);
    assert!(
        !zn_i18n::available_languages(false)
            .iter()
            .any(|l| l.plugin_id.as_deref() == Some("lang-fr-restart@example.org")),
        "disabled French pack must not come back after restart"
    );
    cx.update(|cx| {
        assert_eq!(
            state2.read(cx).ui_locale.as_deref(),
            Some("fr:lang-fr-restart@example.org"),
            "saved choice must survive restart while the pack is disabled"
        );
    });

    // Re-enable the French pack: the remembered choice restores French immediately!
    cx.update(|cx| {
        state2.update(cx, |st, cx| {
            st.toggle_plugin_enabled("lang-fr-restart@example.org", cx);
        });
    });
    assert_eq!(zn_i18n::active_locale().as_ref(), "fr");
    assert_eq!(tr(MsgId::MenuFile).as_ref(), "Fichier");

    // --- External zh-Hans coexists with built-in zh-Hans and falls back to built-in across restart ---
    cx.update(|cx| {
        state2.update(cx, |st, cx| {
            st.install_plugin_from_path(&zh_archive, cx)
                .expect("install community zh-Hans");
            // Bare "zh-Hans" must keep meaning the built-in pack.
            st.set_ui_locale(Some("zh-Hans".to_owned()), cx);
        });
    });
    assert_eq!(
        zn_i18n::active_language_info().trust,
        zn_i18n::PackTrust::BuiltIn
    );
    assert_ne!(tr(MsgId::MenuFile).as_ref(), "社区文件");

    // Explicitly pick the external zh-Hans pack.
    cx.update(|cx| {
        state2.update(cx, |st, cx| {
            st.set_ui_locale(Some("zh-Hans:custom-zh-restart@example.org".to_owned()), cx);
        });
    });
    assert_eq!(tr(MsgId::MenuFile).as_ref(), "社区文件");

    // Disable external zh-Hans and restart: falls back to built-in zh-Hans (not English),
    // and keeps the user's choice so re-enabling restores external zh-Hans.
    cx.update(|cx| {
        state2.update(cx, |st, cx| {
            st.toggle_plugin_enabled("custom-zh-restart@example.org", cx);
        });
    });
    assert_eq!(zn_i18n::active_locale().as_ref(), "zh-Hans");
    assert_eq!(
        zn_i18n::active_language_info().trust,
        zn_i18n::PackTrust::BuiltIn
    );
    assert_ne!(tr(MsgId::MenuFile).as_ref(), "社区文件");

    let state3 = cx.update(|cx| {
        let st = AppState::open(Some(fixture.db_path.to_string_lossy().into_owned()), false)
            .expect("open session 3");
        cx.new(|_| st)
    });
    cx.update(|cx| {
        state3.update(cx, |st, cx| {
            st.init_ui_locale_from_os(cx);
        });
    });
    assert_eq!(zn_i18n::active_locale().as_ref(), "zh-Hans");
    assert_eq!(
        zn_i18n::active_language_info().trust,
        zn_i18n::PackTrust::BuiltIn
    );
    cx.update(|cx| {
        state3.update(cx, |st, cx| {
            st.toggle_plugin_enabled("custom-zh-restart@example.org", cx);
        });
    });
    assert_eq!(tr(MsgId::MenuFile).as_ref(), "社区文件");
}

#[test]
#[ignore]
fn capture_guide_language_pack_walkthrough() {
    let _reset = LocaleResetGuard::enter();
    let out_dir = std::env::var("ZN_PACK_SHOT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp/zinc-lang-pack-walkthrough/shots"));
    std::fs::create_dir_all(&out_dir).expect("create shot dir");

    let fixture = TempLibraryFixture::empty("ui-i18n-guide-shots").expect("temp fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));
    let plugins_dir = fixture.dir.join("plugins");
    std::fs::create_dir_all(&plugins_dir).expect("mkdir plugins");
    let prev_plugins = std::env::var_os("ZN_PLUGINS_DIR");
    unsafe {
        std::env::set_var("ZN_PLUGINS_DIR", &plugins_dir);
    }

    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .expect("repo root");
    let guide = read_source(repo_root.join("docs/developer-guide/translating-zinc.md"))
        .expect("read translating-zinc.md");
    let blocks = extract_json_code_blocks(&guide);
    let archive_path = fixture.dir.join("lang-fr.znplugin");
    write_stored_zip(
        &archive_path,
        &[
            ("manifest.json", blocks[0].as_bytes()),
            ("locale/fr/ui.json", blocks[1].as_bytes()),
            ("locale/fr/glossary.json", blocks[2].as_bytes()),
        ],
    );

    let text_system = gpui_platform::current_platform(true).text_system();
    let mut cx = HeadlessAppContext::with_platform(
        text_system,
        Arc::new(ZincAssets::discover()),
        || gpui_platform::current_headless_renderer(),
    );
    cx.update(|app| {
        register_bundled_fonts(app);
    });

    let mut app_state = AppState::open(None, true).expect("open throwaway demo library");
    app_state.theme_mode = ThemeMode::Light;
    app_state.left_open = true;
    app_state.right_open = true;
    app_state.reload_items_sync();
    if let Some(first_key) = app_state.items.first().map(|it| it.key.clone()) {
        app_state.primary_selected = Some(first_key.clone());
        app_state.selected_keys = vec![first_key];
    }

    let tokens = app_state.build_theme_tokens();
    cx.update(|app| app.set_global(tokens));
    let state = cx.update(|app| app.new(|_| app_state));

    // Install the guide's .znplugin pack through the real plugin installer.
    cx.update(|app| {
        state.update(app, |st, cx| {
            st.install_plugin_from_path(&archive_path, cx)
                .expect("install guide language pack");
        });
    });

    let state_for_view = state.clone();
    let window = cx
        .open_window(size(px(W), px(H)), move |_, app| {
            app.new(|cx| ZincApp::new(state_for_view, cx))
        })
        .expect("open offscreen window");
    let win: AnyWindowHandle = window.into();

    // Switch live to the installed French language pack.
    cx.update(|app| {
        state.update(app, |st, cx| {
            st.set_ui_locale(Some("fr".to_owned()), cx);
        });
    });

    // 1. Main window with installed French pack active (Ma bibliothèque, Corbeille, Rechercher…, documents).
    draw_and_save(&mut cx, win, &out_dir.join("01_main_fr.png"));

    // 2. Settings > Appearance showing Langue = Français.
    cx.update(|app| {
        state.update(app, |st, cx| {
            st.run_menu_action(MenuAction::OpenSettingsSection("appearance".into()), cx);
        });
    });
    draw_and_save(&mut cx, win, &out_dir.join("02_settings_appearance_fr.png"));

    // 3. Settings > Plugins showing French (Zinc UI) installed.
    cx.update(|app| {
        state.update(app, |st, cx| {
            st.run_menu_action(MenuAction::OpenSettingsSection("plugins".into()), cx);
        });
    });
    draw_and_save(&mut cx, win, &out_dir.join("03_settings_plugins_fr.png"));

    // Cleanup.
    zn_i18n::unregister_external_pack_by_plugin_id("lang-fr@example.org");
    match prev_plugins {
        Some(v) => unsafe { std::env::set_var("ZN_PLUGINS_DIR", v) },
        None => unsafe { std::env::remove_var("ZN_PLUGINS_DIR") },
    }
}

fn draw_and_save(cx: &mut HeadlessAppContext, win: AnyWindowHandle, path: &Path) {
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

#[test]
#[ignore]
fn capture_i18n_visual_matrix() {
    let _reset = LocaleResetGuard::enter();
    let out_dir = std::env::var("ZN_SHOT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp/zinc-i18n-shots"));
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
    if let Some(first_key) = app_state.items.first().map(|it| it.key.clone()) {
        app_state.primary_selected = Some(first_key.clone());
        app_state.selected_keys = vec![first_key];
    }

    let tokens = app_state.build_theme_tokens();
    cx.update(|app| app.set_global(tokens));
    let state = cx.update(|app| app.new(|_| app_state));

    let state_for_view = state.clone();
    let app_entity: std::rc::Rc<std::cell::RefCell<Option<gpui::Entity<ZincApp>>>> =
        std::rc::Rc::new(std::cell::RefCell::new(None));
    let app_slot = app_entity.clone();
    let window = cx
        .open_window(size(px(W), px(H)), move |_, app| {
            let view = app.new(|cx| ZincApp::new(state_for_view, cx));
            *app_slot.borrow_mut() = Some(view.clone());
            view
        })
        .expect("open offscreen window");
    let win: AnyWindowHandle = window.into();
    let app_view = app_entity
        .borrow()
        .clone()
        .expect("ZincApp entity captured");

    // Ensure first item detail is loaded before capturing, and locate a demo PDF attachment.
    let mut demo_reader_att: Option<(String, String, String)> = None;
    cx.update(|app| {
        state.update(app, |st, cx| {
            if let Some(first_key) = st.items.first().map(|it| it.key.clone()) {
                st.select_item(first_key.clone(), 0, false, false, cx);
                if let Some(detail) = st.selected_detail.as_ref()
                    && let Some(att) = detail
                        .children
                        .iter()
                        .find(|c| c.item_type == "attachment")
                {
                    let title = detail
                        .data
                        .get("title")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Paper")
                        .to_owned();
                    demo_reader_att = Some((att.key.clone(), title, first_key));
                }
            }
            // Enable AI Chat so we can toggle the AI Chat panel cleanly for shot 06.
            st.set_ai_chat_enabled(true, cx);
        });
    });
    cx.run_until_parked();

    let locales = ["en", "zh-Hans", "ar", "qps-ploc", "qps-rtl"];
    let themes = [("light", ThemeMode::Light), ("dark", ThemeMode::Dark)];

    for locale in locales {
        for (theme_name, mode) in themes {
            // Reset to clean Library tab + target locale & theme.
            cx.update(|app| {
                app_view.update(app, |view, cx| view.set_chat_sidebar_open(false, cx));
                state.update(app, |st, cx| {
                    st.open_dialog = None;
                    st.open_menu = None;
                    st.left_open = true;
                    st.right_open = true;
                    st.select_tab(ActiveTab::Library, cx);
                    st.theme_mode = mode;
                    st.set_ui_locale(Some(locale.to_owned()), cx);
                });
            });

            // 1. Main window
            draw_and_save(
                &mut cx,
                win,
                &out_dir.join(format!("{locale}_{theme_name}_01_main.png")),
            );

            // 2. Context menu (item context menu open over list)
            cx.update(|app| {
                state.update(app, |st, cx| {
                    if let Some(item) = st.items.first().cloned() {
                        let items = zn_ui_list::item_context_menu(st, &item);
                        let menu_x = if zn_i18n::is_rtl() { 520.0 } else { 420.0 };
                        st.open_popup_menu(point(px(menu_x), px(220.0)), 244.0, items, cx);
                    }
                });
            });
            draw_and_save(
                &mut cx,
                win,
                &out_dir.join(format!("{locale}_{theme_name}_02_menu.png")),
            );

            // 3. Dialog (Add Item by Identifier)
            cx.update(|app| {
                state.update(app, |st, cx| {
                    st.open_menu = None;
                    st.open_dialog = Some(ActiveDialog::AddByIdentifier);
                    cx.notify();
                });
            });
            draw_and_save(
                &mut cx,
                win,
                &out_dir.join(format!("{locale}_{theme_name}_03_dialog.png")),
            );

            // 4. Settings > Appearance (showing Language dropdown)
            cx.update(|app| {
                state.update(app, |st, cx| {
                    st.open_dialog = None;
                    st.run_menu_action(MenuAction::OpenSettingsSection("appearance".into()), cx);
                });
            });
            draw_and_save(
                &mut cx,
                win,
                &out_dir.join(format!("{locale}_{theme_name}_04_settings.png")),
            );

            // 5. Reader tab (demo PDF with sidebar + toolbar + upright LTR PDF pages)
            if let Some((att_key, title, item_key)) = demo_reader_att.as_ref() {
                cx.update(|app| {
                    state.update(app, |st, cx| {
                        st.open_attachment_tab(att_key, title, item_key, cx);
                    });
                });
                // Give PDF rasterizer an extra draw pass to populate the canvas.
                draw_and_save(
                    &mut cx,
                    win,
                    &out_dir.join(format!("{locale}_{theme_name}_05_reader.png")),
                );
            }

            // 6. AI Chat sidebar open beside Library
            cx.update(|app| {
                state.update(app, |st, cx| {
                    st.select_tab(ActiveTab::Library, cx);
                    st.right_open = false;
                    cx.notify();
                });
                app_view.update(app, |view, cx| view.set_chat_sidebar_open(true, cx));
            });
            draw_and_save(
                &mut cx,
                win,
                &out_dir.join(format!("{locale}_{theme_name}_06_chat.png")),
            );
        }
    }

    // Restore English cleanly.
    cx.update(|app| {
        app_view.update(app, |view, cx| view.set_chat_sidebar_open(false, cx));
        state.update(app, |st, cx| {
            st.set_ui_locale(Some("en".to_owned()), cx);
        });
    });
}

/// Systematic `qps-ploc` pseudo-locale verification across the main window, context menus,
/// every reachable `ActiveDialog`, every Settings section, empty states, toasts/notifications,
/// the PDF reader, and the AI Chat sidebar.
///
/// In `qps-ploc`, every translated message is wrapped in `[...]` with accented Latin letters
/// and lengthening padding. Any un-bracketed English UI label in menus, toasts, warnings, or
/// helper labels fails this test immediately, and drawing every dialog/settings surface verifies
/// that lengthened pseudo-locale strings never panic or break rendering.
#[gpui::test]
fn qps_ploc_renders_translated_surfaces_without_english_leaks(cx: &mut TestAppContext) {
    let _reset = LocaleResetGuard::enter();
    let fixture = TempLibraryFixture::empty("ui-i18n-qps-ploc").expect("temp fixture");
    let _env = EnvIsolationGuard::enter(Some(&fixture));

    fn assert_pseudo(surface: &str, text: &str) {
        let trimmed = text
            .trim()
            .trim_end_matches(" ›")
            .trim_end_matches(" ‹")
            .trim();
        assert!(
            trimmed.starts_with('[') && trimmed.ends_with(']'),
            "Expected qps-ploc bracketed translation on {surface}, got unlocalized English: {text:?}"
        );
    }

    let mut app_state = AppState::open(None, true).expect("open demo library");
    app_state.left_open = true;
    app_state.right_open = true;
    app_state.reload_items_sync();
    cx.update(|cx| {
        cx.set_global(app_state.build_theme_tokens());
        ZincApp::init_chat_theme_for_test(cx);
    });
    let state = cx.update(|cx| cx.new(|_| app_state));
    let state_for_view = state.clone();
    let (app_view, vcx) = cx.add_window_view(move |_, cx| ZincApp::new(state_for_view, cx));
    vcx.simulate_resize(size(px(W), px(H)));

    let draw = |vcx: &mut gpui::VisualTestContext| {
        vcx.update(|window, cx| {
            window.refresh();
            let clear = window.draw(cx);
            clear.clear(cx);
        });
        vcx.run_until_parked();
    };

    // Switch to lengthened pseudo-locale `qps-ploc` and select the first demo item.
    let mut demo_att: Option<(String, String, String)> = None;
    vcx.update(|_, cx| {
        state.update(cx, |st, cx| {
            st.set_ui_locale(Some("qps-ploc".to_owned()), cx);
            st.set_ai_chat_enabled(true, cx);
            if let Some(first_key) = st.items.first().map(|it| it.key.clone()) {
                st.select_item(first_key.clone(), 0, false, false, cx);
                if let Some(detail) = st.selected_detail.as_ref()
                    && let Some(att) = detail.children.iter().find(|c| c.item_type == "attachment")
                {
                    let title = detail
                        .data
                        .get("title")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Paper")
                        .to_owned();
                    demo_att = Some((att.key.clone(), title, first_key));
                }
            }
        });
    });
    draw(vcx);

    // 1. Item context menu & child attachment menu: every visible menu label/heading must be pseudo-localized.
    vcx.update(|_, cx| {
        let st = state.read(cx);
        if let Some(item) = st.items.first() {
            let menu = zn_ui_list::item_context_menu(st, item);
            assert!(!menu.is_empty(), "item context menu must not be empty");
            for entry in &menu {
                match entry {
                    zn_ui_state::PopupMenuItem::Heading(h) => {
                        assert_pseudo("item_context_menu heading", h);
                    }
                    zn_ui_state::PopupMenuItem::Action { label, .. } => {
                        // Skip dynamic user-data names (e.g. collection/tag names) only if none;
                        // top-level item menu actions are all UI strings.
                        if !label.is_empty() {
                            assert_pseudo("item_context_menu action", label);
                        }
                    }
                    _ => {}
                }
            }
        }
        // Check first-sync warning text for both partners.
        assert_pseudo(
            "first_sync_warning(ZoteroOrg)",
            &st.first_sync_warning(zn_ui_state::SyncPartner::ZoteroOrg),
        );
        assert_pseudo(
            "first_sync_warning(LocalZotero)",
            &st.first_sync_warning(zn_ui_state::SyncPartner::LocalZotero),
        );
    });

    // 2. Every reachable ActiveDialog renders cleanly in qps-ploc without panics.
    let dialogs: Vec<ActiveDialog> = vec![
        ActiveDialog::AddByIdentifier,
        ActiveDialog::ImportFile,
        ActiveDialog::ExportLibrary {
            scope: "library".into(),
        },
        ActiveDialog::SavedSearchBuilder,
        ActiveDialog::ShortcutHelp,
        ActiveDialog::WhatsNew,
        ActiveDialog::DiagnosticReport,
        ActiveDialog::FirstRun,
        ActiveDialog::SyncStatus,
        ActiveDialog::DocumentScanner,
        ActiveDialog::DuplicateMerge,
        ActiveDialog::PluginManager,
        ActiveDialog::ZoteroSignIn,
        ActiveDialog::ReferenceUpdates,
        ActiveDialog::NewCollection {
            parent_key: None,
            initial: String::new(),
        },
        ActiveDialog::RenameCollection {
            key: "COL1".into(),
            current: "Methods".into(),
        },
        ActiveDialog::NewItem {
            item_type: "journalArticle".into(),
        },
        ActiveDialog::TagColorPicker {
            tag: "important".into(),
        },
        ActiveDialog::RenameTag {
            tag: "important".into(),
        },
        ActiveDialog::MergeTag {
            tag: "important".into(),
        },
        ActiveDialog::CollectionStylePicker {
            key: "COL1".into(),
            tab: "colour".into(),
        },
        ActiveDialog::NewCollectionSection {
            assign_collection_key: None,
        },
        ActiveDialog::RenameCollectionSection {
            name: "Projects".into(),
        },
        ActiveDialog::ConfirmFirstSync(zn_ui_state::SyncPartner::ZoteroOrg),
        ActiveDialog::ConfirmFirstSync(zn_ui_state::SyncPartner::LocalZotero),
        ActiveDialog::ConfirmBackupChange(zn_ui_state::BackupQuestion::TurnOff { size: Some("1 MB".into()) }),
        ActiveDialog::ConfirmBackupChange(zn_ui_state::BackupQuestion::ExcludeCacheData),
        ActiveDialog::ConfirmEmptyTrash { count: 3 },
        ActiveDialog::ConfirmDeleteCollection {
            key: "COL1".into(),
            name: "Methods".into(),
        },
        ActiveDialog::ConfirmDeleteCollectionAndItems {
            key: "COL1".into(),
            name: "Methods".into(),
        },
        ActiveDialog::ConfirmDeleteTag {
            tag: "important".into(),
        },
        ActiveDialog::ConfirmDeleteSavedSearch {
            key: "SS1".into(),
            name: "Recent".into(),
        },
        ActiveDialog::EditAttachmentTitle {
            key: "ATT1".into(),
            current_title: "Paper.pdf".into(),
        },
        ActiveDialog::RenameAttachmentFile {
            keys: vec!["ATT1".into()],
            current_name: "Paper.pdf".into(),
        },
        ActiveDialog::ConfirmMoveAttachments {
            keys: vec!["ATT1".into()],
            target_dir: "/tmp/archive".into(),
            is_copy: false,
            agent_files: Some(false),
            summary: tr(MsgId::DialogA11yMoveFiles).to_string(),
        },
        ActiveDialog::ConfirmMoveAttachments {
            keys: vec!["ATT1".into()],
            target_dir: "/tmp/archive".into(),
            is_copy: true,
            agent_files: Some(true),
            summary: tr(MsgId::DialogA11yCopyFiles).to_string(),
        },
        ActiveDialog::ConfirmConvertToStored {
            keys: vec!["ATT1".into()],
            summary: tr(MsgId::ItemMenuConvertLinkedToStored).to_string(),
        },
        ActiveDialog::Question(zn_engine_ctl::PendingPrompt::ClientPairing(
            zn_engine_ctl::PendingClientPairing {
                id: "q-pair".into(),
                client_name: "Notes Tool".into(),
                origin: Some("chrome-extension://abc".into()),
            },
        )),
        ActiveDialog::Question(zn_engine_ctl::PendingPrompt::ProgramOpen(
            zn_engine_ctl::PendingProgramOpen {
                id: "q-open".into(),
                attachment_key: "ATT1".into(),
                title: "setup.sh".into(),
                path: "/tmp/setup.sh".into(),
            },
        )),
        ActiveDialog::Question(zn_engine_ctl::PendingPrompt::AssistantCommand(
            zn_engine_ctl::PendingAssistantCommand {
                id: "q-cmd".into(),
                title: "tag 2 papers".into(),
                details: vec![("Tags".into(), "review".into())],
            },
        )),
        ActiveDialog::Question(zn_engine_ctl::PendingPrompt::LibraryChange(
            zn_engine_ctl::PendingLibraryChange {
                id: "q-lib-0".into(),
                program: "Notes Tool".into(),
                origin: None,
                changes: Vec::new(),
            },
        )),
        ActiveDialog::Question(zn_engine_ctl::PendingPrompt::LibraryChange(
            zn_engine_ctl::PendingLibraryChange {
                id: "q-lib-2".into(),
                program: "curl/8".into(),
                origin: None,
                changes: vec!["add 1 item".into(), "tag 2 items".into()],
            },
        )),
    ];
    for dialog in dialogs {
        vcx.update(|_, cx| {
            state.update(cx, |st, cx| {
                st.open_dialog = Some(dialog);
                cx.notify();
            });
        });
        draw(vcx);
    }
    vcx.update(|_, cx| {
        state.update(cx, |st, cx| {
            st.open_dialog = None;
            cx.notify();
        });
    });

    // 3. Every Settings section renders cleanly in qps-ploc.
    let sections = [
        "appearance",
        "general",
        "sidebars",
        "layout",
        "reader",
        "read_aloud",
        "cite",
        "bbt",
        "sync",
        "files",
        "fulltext",
        "plugins",
        "ai",
        "integrations",
        "shortcuts",
        "updates",
        "advanced",
        "experimental",
        "about",
    ];
    for sec in sections {
        vcx.update(|_, cx| {
            state.update(cx, |st, cx| {
                st.run_menu_action(MenuAction::OpenSettingsSection(sec.into()), cx);
            });
        });
        draw(vcx);
    }

    // 4. Reader tab + right-panel & sidebar tab labels + annotation kind labels in qps-ploc.
    for tab in zn_ui_reader::RightPanelTab::ALL {
        assert_pseudo("RightPanelTab::label_tr", tab.label_tr().as_ref());
    }
    for tab in [
        zn_ui_reader::SidebarTab::Thumbnails,
        zn_ui_reader::SidebarTab::Outline,
        zn_ui_reader::SidebarTab::Annotations,
        zn_ui_reader::SidebarTab::FindResults,
        zn_ui_reader::SidebarTab::References,
        zn_ui_reader::SidebarTab::CitedBy,
        zn_ui_reader::SidebarTab::Figures,
        zn_ui_reader::SidebarTab::Info,
    ] {
        assert_pseudo("SidebarTab::label_tr", tab.label_tr().as_ref());
    }
    for kind in ["highlight", "underline", "note", "image", "ink", "other"] {
        assert_pseudo(
            "annotation_kind_label_tr",
            zn_ui_reader::annotation_popup::annotation_kind_label_tr(kind).as_ref(),
        );
    }
    for sample in zn_ui_state::CitePreviewSample::ALL_FIXED {
        assert_pseudo("CitePreviewSample::label_tr", sample.label_tr().as_ref());
    }
    for &(cid, _, _) in zn_ui_state::COLLECTION_PALETTE {
        assert_pseudo("palette_label_tr", zn_ui_state::palette_label_tr(cid).as_ref());
    }
    if let Some((att_key, title, item_key)) = demo_att {
        vcx.update(|_, cx| {
            state.update(cx, |st, cx| {
                st.open_attachment_tab(&att_key, &title, &item_key, cx);
            });
        });
        draw(vcx);
    }

    // 5. AI Chat sidebar + chat widget card messages in qps-ploc.
    vcx.update(|_, cx| {
        state.update(cx, |st, cx| {
            st.select_tab(ActiveTab::Library, cx);
            st.right_open = false;
            cx.notify();
        });
        app_view.update(cx, |view, cx| view.set_chat_sidebar_open(true, cx));
    });
    draw(vcx);
    for id in [
        MsgId::ChatWidgetBarChart,
        MsgId::ChatWidgetLineChart,
        MsgId::ChatWidgetScatterPlot,
        MsgId::ChatWidgetTabTable,
        MsgId::ChatWidgetPickOne,
        MsgId::ChatWidgetPickOneOrMore,
        MsgId::ChatWidgetChoiceReady,
        MsgId::ChatWidgetChoiceHint,
        MsgId::ChatWidgetUnitLabel,
        MsgId::ChatWidgetPaperCount,
        MsgId::ChatWidgetRowCount,
        MsgId::ChatWidgetPointCount,
    ] {
        let rendered = if id.spec().english_other.is_some() {
            zn_i18n::tp(id, 1, &[("count", zn_i18n::Arg::Int(1))])
        } else if id == MsgId::ChatWidgetUnitLabel {
            zn_i18n::tf(id, &[("unit", zn_i18n::Arg::Text("ms"))])
        } else {
            zn_i18n::t(id).to_string()
        };
        assert_pseudo(id.key(), &rendered);
    }

    // 6. Trigger representative toasts/notifications in qps-ploc and verify every toast is bracketed.
    vcx.update(|_, cx| {
        state.update(cx, |st, cx| {
            st.toasts.clear();
            st.selected_keys.clear();
            st.relate_selected_items(cx);
            st.unrelate_selected_items(cx);
            st.empty_trash(cx);
        });
    });
    vcx.update(|_, cx| {
        let st = state.read(cx);
        assert!(
            !st.toasts.is_empty(),
            "expected triggered actions to emit toasts"
        );
        for toast in &st.toasts {
            assert_pseudo("toast.title", &toast.title);
            if let Some(desc) = &toast.description {
                assert_pseudo("toast.description", desc);
            }
        }
    });

    // 6b. Helper-crate boundary display helpers in qps-ploc: Read Aloud, Advanced Search, and
    // ConnectorSetupNotice rendering.
    assert_pseudo(
        "read_aloud::provider_label(System)",
        zn_ui_state::read_aloud::provider_label(zn_ui_state::read_aloud::ProviderKind::System)
            .as_str(),
    );
    assert_pseudo(
        "read_aloud::provider_label(Compatible)",
        zn_ui_state::read_aloud::provider_label(zn_ui_state::read_aloud::ProviderKind::Compatible)
            .as_str(),
    );
    for missing in [
        zn_ui_state::read_aloud::MissingSetting::ApiKey,
        zn_ui_state::read_aloud::MissingSetting::AzureRegion,
        zn_ui_state::read_aloud::MissingSetting::ServerAddress,
    ] {
        assert_pseudo(
            "read_aloud::missing_setting_label",
            zn_ui_state::read_aloud::missing_setting_label(missing).as_str(),
        );
    }
    for tag in ["", "en-US", "en-GB", "zh-Hans-CN", "ar-EG", "fr"] {
        assert_pseudo(
            &format!("read_aloud::language_label({tag})"),
            &zn_ui_state::read_aloud::language_label(tag),
        );
    }
    for op in [
        "is", "isNot", "contains", "doesNotContain", "beginsWith", "isBefore", "isAfter",
        "isInTheLast", "isEmpty", "isNotEmpty", "isGreaterThan", "isLessThan",
    ] {
        assert_pseudo(
            &format!("saved_search_full::operator_label({op})"),
            zn_ui_state::backend::saved_search_full::operator_label(op).as_str(),
        );
    }
    for unit in zn_ui_state::backend::saved_search_full::PERIOD_UNITS {
        assert_pseudo(
            &format!("saved_search_full::period_unit_chip_label({unit})"),
            zn_ui_state::backend::saved_search_full::period_unit_chip_label(unit).as_str(),
        );
    }
    vcx.update(|_, cx| {
        state.update(cx, |st, cx| {
            st.connector_setup_notice = Some(zn_ui_state::ConnectorSetupNotice {
                word_missing: false,
                browser_missing: true,
                word_available: false,
                browser_available: true,
            });
            cx.notify();
        });
    });
    draw(vcx);
    vcx.update(|_, cx| {
        state.update(cx, |st, cx| {
            st.connector_setup_notice = None;
            cx.notify();
        });
    });

    // 7. Empty library & empty search states render cleanly in qps-ploc.
    vcx.update(|_, cx| {
        app_view.update(cx, |view, cx| view.set_chat_sidebar_open(false, cx));
        state.update(cx, |st, cx| {
            st.right_open = true;
            st.filter_query = "__no_such_item_qps_ploc_test__".to_owned();
            st.reload_items_sync();
            cx.notify();
        });
    });
    draw(vcx);

    // Restore English cleanly.
    vcx.update(|_, cx| {
        state.update(cx, |st, cx| {
            st.set_ui_locale(Some("en".to_owned()), cx);
        });
    });
}

/// Scans non-test UI source for direct calls to raw-English display functions/methods from
/// non-UI helper crates (`zn-engine-ctl`, `zn-tts`, `zn-updater`, `zn-services`, `zn-chat-*`,
/// `zn-wasm-runtime`, `zn-cite-runtime`, `zn-http-fetch`, `core/native/*`) passed into UI
/// drawing sinks or rendered directly.
///
/// Returns `(line_no, rule_name, snippet)` for every violation not explicitly allowlisted.
fn scan_helper_crate_ui_boundary(rel_path: &str, src: &str) -> Vec<(usize, &'static str, String)> {
    let non_test = src.split("#[cfg(test)]").next().unwrap_or(src);

    // Raw-English helper-crate functions/methods that MUST NOT be called directly in UI crates
    // (each has a structured enum/kind or UI-crate translation wrapper instead).
    // Format: (needle, rule_name, allowed_files)
    const BANNED_HELPER_TEXT_CALLS: &[(&str, &str, &[&str])] = &[
        ("notice.title(", "zn_engine_ctl::ConnectorSetupNotice::title", &[]),
        ("notice.description(", "zn_engine_ctl::ConnectorSetupNotice::description", &[]),
        (
            "zn_updater::update_install::manual_install_reason(",
            "zn_updater::manual_install_reason (use manual_install_reason_kind)",
            &[],
        ),
        (
            "confirm.accept_text(",
            "zn_wasm_runtime::ConfirmRequest::accept_text (fallback via MsgId::CommonOk)",
            &[],
        ),
        (
            "confirm.cancel_text(",
            "zn_wasm_runtime::ConfirmRequest::cancel_text (fallback via MsgId::CommonCancel)",
            &[],
        ),
        (
            "kind.label(",
            "zn_tts::ProviderKind::label (use zn_ui_state::read_aloud::provider_label)",
            &["zn-ui-state/src/read_aloud.rs"],
        ),
        (
            ".missing(",
            "zn_tts::ProviderSettings::missing (use missing_kind + missing_setting_label)",
            &[],
        ),
        (
            "entry.format_label(",
            "zn_cite_runtime::RepoStyleEntry::format_label (translate entry.format)",
            &[],
        ),
        (
            "entry.category_label(",
            "zn_cite_runtime::StyleCatalogEntry::category_label (translate entry.category)",
            &[],
        ),
        (
            "hk.status().summary(",
            "GlobalHotkeyStatus::summary (use display_summary)",
            &[],
        ),
        (
            "current.label(",
            "zn_services::WatchedFileAction::label (match enum in UI)",
            &[],
        ),
        (
            "preview.kind.label(",
            "zn_doc_cite::ScanDocumentKind::label (use zn_ui_state::scan_document_kind_label)",
            &[],
        ),
        (
            "fmt.label(",
            "zn_doc_cite::UniversalCiteFormat::label (use zn_ui_state::universal_cite_format_label)",
            &["zn-ui-state/src/lib.rs"],
        ),
        (
            "active_fmt.label(",
            "zn_doc_cite::UniversalCiteFormat::label (use zn_ui_state::universal_cite_format_label)",
            &[],
        ),
        (
            "zn_search::searches::catalogue::field_label",
            "zn_search::catalogue::field_label (use saved_search_full::field_label)",
            &["zn-ui-state/src/backend/saved_search_full.rs"],
        ),
        (
            "zn_search::searches::catalogue::operator_label",
            "zn_search::catalogue::operator_label (use saved_search_full::operator_label)",
            &[],
        ),
        (
            "zn_search::searches::catalogue::value_placeholder",
            "zn_search::catalogue::value_placeholder (use saved_search_full::value_placeholder)",
            &[],
        ),
        (
            "zn_chat_acp::policy::filter_auth_methods",
            "zn_chat_acp::policy::filter_auth_methods (returns English sentence)",
            &[],
        ),
        (
            "zn_chat_acp::policy::build_auth_guidance",
            "zn_chat_acp::policy::build_auth_guidance (returns English sentences)",
            &[],
        ),
        (
            "zn_cite_runtime::styles::citeproc_js_install_hint",
            "zn_cite_runtime::styles::citeproc_js_install_hint (returns English sentence)",
            &[],
        ),
        (
            "zn_sync::import::endnote::legacy_endnote_error_message",
            "zn_sync::legacy_endnote_error_message (returns English sentence)",
            &[],
        ),
        (
            "zn_connector::fulltext::service::source_label",
            "zn_connector::fulltext::service::source_label (returns English label)",
            &[],
        ),
    ];

    // Direct helper-crate path calls passed inside UI drawing sinks.
    const UI_DRAWING_SINKS: &[&str] = &[
        ".child(",
        "button(",
        "status_badge(",
        "setting_row(",
        "setting_row_block(",
        "dialog_title(",
        "dialog_description(",
        "text_line(",
        "note_line(",
        "error_line(",
        ".toast(",
        "Tooltip::text(",
        "aria_label(",
    ];
    const HELPER_CRATE_PREFIXES: &[&str] = &[
        "zn_engine_ctl::",
        "zn_tts::",
        "zn_updater::",
        "zn_services::",
        "zn_chat_acp::",
        "zn_chat_discovery::",
        "zn_chat_broker::",
        "zn_wasm_runtime::",
        "zn_cite_runtime::",
        "zn_doc_cite::",
        "zn_http_fetch::",
        "zn_plugin_sup::",
        "zn_sync::",
        "zn_search::",
        "zn_connector::",
        "zn_ops::",
        "zn_pdf::",
        "zn_ocr::",
        "zn_speech::",
        "zn_io::",
        "zn_zport::",
        "zn_bbt::",
    ];

    // Reviewed allowlist of helper-crate calls inside drawing sinks that return non-English data
    // (icons, versions, schema-localized names, config paths, or enum IDs), NOT English UI prose.
    const ALLOWED_SINK_HELPER_CALLS: &[(&str, &str)] = &[
        // Version numbers / channel identifiers (data, not translatable prose).
        ("zn_updater::updater::display_version", "app version number"),
        ("zn_updater::updater::build_version", "app build version number"),
        ("zn_updater::updater::installed_version", "installed version number"),
        ("zn_updater::updater::current_platform", "platform identifier"),
        // Schema-localized names (already driven by active locale).
        ("zn_base::schema_l10n::", "already locale-aware schema localization"),
        // Structured enum/constant values (not display prose).
        ("zn_tts::ProviderKind::", "enum discriminant"),
        ("zn_http_fetch::FullTextSource::", "enum discriminant"),
        ("zn_services::WatchedFileAction::", "enum discriminant"),
        ("zn_engine_ctl::", "non-prose config/command/prompt type"),
        ("zn_wasm_runtime::host_ui::", "plugin-supplied UI node or tone"),
        ("zn_wasm_runtime::UiIcon::", "icon name"),
    ];

    let mut findings = Vec::new();

    // Pass 1: check every non-comment line for banned raw-English helper calls.
    for (idx, line) in non_test.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with("//") {
            continue;
        }
        let code = trimmed.split("//").next().unwrap_or(trimmed);
        for &(needle, rule, allowed_files) in BANNED_HELPER_TEXT_CALLS {
            if allowed_files.contains(&rel_path) {
                continue;
            }
            if code.contains(needle) {
                findings.push((idx + 1, rule, trimmed.to_owned()));
            }
        }
    }

    // Pass 2: check UI drawing sinks for direct calls into helper crates that are not allowlisted.
    for (idx, line) in non_test.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with("//") {
            continue;
        }
        let code = trimmed.split("//").next().unwrap_or(trimmed);
        let has_sink = UI_DRAWING_SINKS.iter().any(|s| code.contains(s));
        if !has_sink {
            continue;
        }
        for &prefix in HELPER_CRATE_PREFIXES {
            if let Some(pos) = code.find(prefix) {
                let tail = &code[pos..];
                let allowed = ALLOWED_SINK_HELPER_CALLS
                    .iter()
                    .any(|(allow_pat, _)| tail.starts_with(allow_pat));
                if !allowed {
                    findings.push((
                        idx + 1,
                        "unreviewed helper-crate call inside UI drawing sink",
                        trimmed.to_owned(),
                    ));
                }
            }
        }
    }

    findings
}

#[test]
fn helper_crate_boundary_guard_catches_connector_notice_and_tts() {
    // Prove the guard catches the exact pre-fix connector start notice (`zn-engine-ctl`)
    // and Read Aloud provider/missing calls (`zn-tts`).
    let pre_fix_overlays = r#"
        div()
            .child(notice.title())
            .child(notice.description())
    "#;
    let overlay_hits = scan_helper_crate_ui_boundary("zn-ui-chrome/src/overlays.rs", pre_fix_overlays);
    assert!(
        overlay_hits
            .iter()
            .any(|(_, rule, _)| rule.contains("ConnectorSetupNotice::title")),
        "expected guard to catch notice.title(), got {overlay_hits:?}"
    );
    assert!(
        overlay_hits
            .iter()
            .any(|(_, rule, _)| rule.contains("ConnectorSetupNotice::description")),
        "expected guard to catch notice.description(), got {overlay_hits:?}"
    );

    let pre_fix_tts = r#"
        let label = kind.label();
        let badge = match saved.missing(kind) {
            Some(what) => status_badge(what, BadgeTone::Warning, theme),
            None => status_badge("Ready", BadgeTone::Success, theme),
        };
    "#;
    let tts_hits =
        scan_helper_crate_ui_boundary("zn-ui-settings/src/read_aloud_section.rs", pre_fix_tts);
    assert!(
        tts_hits
            .iter()
            .any(|(_, rule, _)| rule.contains("ProviderKind::label")),
        "expected guard to catch kind.label(), got {tts_hits:?}"
    );
    assert!(
        tts_hits
            .iter()
            .any(|(_, rule, _)| rule.contains("ProviderSettings::missing")),
        "expected guard to catch saved.missing(), got {tts_hits:?}"
    );

    let pre_fix_updater = r#"
        let reason = zn_updater::update_install::manual_install_reason(&manifest);
    "#;
    let updater_hits =
        scan_helper_crate_ui_boundary("zn-ui-settings/src/view.rs", pre_fix_updater);
    assert!(
        updater_hits
            .iter()
            .any(|(_, rule, _)| rule.contains("manual_install_reason")),
        "expected guard to catch manual_install_reason(), got {updater_hits:?}"
    );
}

#[test]
fn helper_crate_ui_text_boundary_guard() {
    let crates_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates dir");
    let ui_crates = [
        "zn-ui-chrome",
        "zn-ui-settings",
        "zn-ui-state",
        "zn-ui-itempane",
        "zn-ui-list",
        "zn-gpui-app",
        "zn-gpui-web",
        "zn-ui-reader",
        "zn-chat-ui",
        "zn-ui-theme",
    ];

    fn collect_rs(dir: &Path, out: &mut Vec<PathBuf>) {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    collect_rs(&p, out);
                } else if p.extension().and_then(|e| e.to_str()) == Some("rs") {
                    out.push(p);
                }
            }
        }
    }

    let mut violations = Vec::new();
    for krate in ui_crates {
        let mut files = Vec::new();
        collect_rs(&crates_root.join(krate).join("src"), &mut files);
        files.sort();
        for file in files {
            let rel = file
                .strip_prefix(crates_root)
                .unwrap_or(&file)
                .to_string_lossy()
                .replace('\\', "/");
            let Ok(src) = read_source(&file) else {
                continue;
            };
            for (line, rule, snippet) in scan_helper_crate_ui_boundary(&rel, &src) {
                violations.push(format!("{rel}:{line} [{rule}]: {snippet}"));
            }
        }
    }

    assert!(
        violations.is_empty(),
        "Found {} helper-crate UI text boundary violation(s):\n{}",
        violations.len(),
        violations.join("\n")
    );
}

#[test]
#[ignore]
fn capture_first_start_and_notice_shots() {
    let _reset = LocaleResetGuard::enter();
    let out_dir = std::env::var("ZN_SHOT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp/zinc-i18n-shots"));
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
    // Seed a representative system voice so Settings > Read Aloud shows translated
    // "System voices" and "English (US)" in both languages.
    app_state.read_aloud_voices.voices = vec![zn_ui_state::read_aloud::Voice::new(
        zn_ui_state::read_aloud::ProviderKind::System,
        "en-us",
        "English (America)",
        "en-US",
        "",
    )];
    app_state.read_aloud_voices.current = true;
    app_state.read_aloud.voice = "system:en-us".to_owned();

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

    for locale in ["zh-Hans", "ar"] {
        // 1. First start (ActiveDialog::FirstRun)
        cx.update(|app| {
            state.update(app, |st, cx| {
                st.select_tab(ActiveTab::Library, cx);
                st.connector_setup_notice = None;
                st.open_dialog = Some(ActiveDialog::FirstRun);
                st.set_ui_locale(Some(locale.to_owned()), cx);
            });
        });
        draw_and_save(
            &mut cx,
            win,
            &out_dir.join(format!("{locale}_first_start.png")),
        );

        // 2. Start notice (Zinc Browser Connector not installed banner)
        cx.update(|app| {
            state.update(app, |st, cx| {
                st.open_dialog = None;
                st.connector_setup_notice = Some(zn_ui_state::ConnectorSetupNotice {
                    word_missing: false,
                    browser_missing: true,
                    word_available: false,
                    browser_available: true,
                });
                cx.notify();
            });
        });
        draw_and_save(
            &mut cx,
            win,
            &out_dir.join(format!("{locale}_start_notice.png")),
        );

        // 3. Settings > Read Aloud (verifies "System voices" and "English (US)" translated)
        cx.update(|app| {
            state.update(app, |st, cx| {
                st.connector_setup_notice = None;
                st.run_menu_action(MenuAction::OpenSettingsSection("read_aloud".into()), cx);
            });
        });
        draw_and_save(
            &mut cx,
            win,
            &out_dir.join(format!("{locale}_read_aloud_settings.png")),
        );
    }
}

/// Every question Zinc asks before the assistant does something is worded in the user's
/// language, with names and values as they are. A new tool or argument of Zinc's that has no
/// translation fails here.
#[test]
fn the_questions_of_ai_chat_are_translated() {
    use zn_base::traits::SqlBackend as _;
    use zn_chat_broker::{Phrase, SpeechFrom, change_to_allow};
    use zn_gpui_app::question_words::say;

    let _reset = LocaleResetGuard::enter();
    let db = zn_db::db::rusqlite_backend::RusqliteBackend::open_library(":memory:").expect("db");
    // AI notes need a question only outside of Zinc or in a group.
    db.execute_batch(
        "INSERT INTO items(key, item_type, data, date_added, date_modified) VALUES('kept', 'attachment', '{}', '', '');
         INSERT INTO attachments(item_key, link_mode, path) VALUES('kept', 'linked_file', '/AGENTS.md');",
    )
    .expect("AI notes");
    let mut phrases = Vec::new();
    for def in zn_mcp::mcp::tools::builtin_tool_defs() {
        let def = serde_json::to_value(def).expect("a tool");
        let properties = def["inputSchema"]["properties"].as_object().cloned();
        let mut args: serde_json::Map<String, serde_json::Value> = properties
            .iter()
            .flat_map(|p| p.keys())
            .map(|name| (name.clone(), "kept".into()))
            .collect();
        if args.contains_key("fields") {
            let fields = serde_json::json!({ "title": "kept", "publicationTitle": true });
            args.insert("fields".to_owned(), fields);
        }
        let actions = def["inputSchema"]["properties"]["op"]["enum"].as_array();
        for action in actions.map_or_else(|| vec![serde_json::Value::Null], Clone::clone) {
            args.insert("op".to_owned(), action);
            if let Some((title, details)) = change_to_allow(&db, &def, &args.clone().into()) {
                phrases.push(title);
                phrases.extend(details.into_iter().flat_map(|(label, value)| [label, value]));
            }
        }
    }
    assert!(phrases.len() > 100, "the tools that change something: {}", phrases.len());
    phrases.extend([
        Phrase::LookAtPages { pages: 20, more: false },
        Phrase::LookAtPages { pages: 5, more: true },
        Phrase::ReadAloudOnline,
        Phrase::Paper,
        Phrase::Pages,
        Phrase::LookedAtSoFar,
        Phrase::LookedAtBy,
        Phrase::Cost,
        Phrase::TooMuch,
        Phrase::Later,
        Phrase::From,
        Phrase::Voice,
        Phrase::PageRange { first: 1, last: 20, total: 20 },
        Phrase::PageCount(60),
        Phrase::PictureCost { tokens: 36_000, own: true },
        Phrase::PictureCost { tokens: 36_000, own: false },
        Phrase::Room(20_000),
        Phrase::AsksAgain(60),
        Phrase::Place(SpeechFrom::Beginning),
        Phrase::Place(SpeechFrom::Section("kept".to_owned())),
        Phrase::Place(SpeechFrom::Page(3)),
        Phrase::Place(SpeechFrom::Lines(4, Some(7))),
        Phrase::Place(SpeechFrom::Paragraph("kept".to_owned())),
        Phrase::ProviderCharges,
        Phrase::More,
        Phrase::MoreDetails(2),
    ]);

    let english: Vec<String> = phrases.iter().map(say).collect();
    for (phrase, said) in phrases.iter().zip(&english) {
        if let Phrase::Tool { english, .. }
        | Phrase::Argument { english, .. }
        | Phrase::Field { english, .. } = phrase
        {
            assert_eq!(said, english, "English stays as it was");
        }
    }
    for language in ["zh-Hans", "ar"] {
        zn_i18n::set_locale_preference(Some(language));
        for (phrase, english) in phrases.iter().zip(&english) {
            let said = say(phrase);
            match phrase {
                Phrase::As(value) => assert_eq!(&said, value),
                _ => assert_ne!(&said, english, "{language}: {phrase:?}"),
            }
            if english.contains("kept") {
                assert!(said.contains("kept"), "{language}: {phrase:?} {said}");
            }
        }
    }
}
