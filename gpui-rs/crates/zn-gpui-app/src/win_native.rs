//! Native Windows Win32 & OLE integration for Zinc GPUI (zero external crates).
//!
//! Provides:
//! - `apply_dwm_frame_theme`: Windows 10/11 dark titlebar + custom caption/text/border colors via `dwmapi.dll`.
//! - `apply_window_icon`: DPI-aware titlebar / taskbar / Alt-Tab window icon via `user32.dll`.
//! - `begin_ole_quick_copy_drag`: Native OLE `DoDragDrop` offering `CF_UNICODETEXT` + `CF_HTML`
//!   so users can drag Quick Copy citations directly into Word, Google Docs, or any editor.
//! - `force_show_and_lift`: Lifts the Zinc HWND above console launchers on startup.
//! - `set_window_topmost_by_title`: Pins or unpins a titled Zinc HWND in Win32 `HWND_TOPMOST`.
//!
//! On macOS and Linux, all platform hooks compile to warning-free no-op stubs.

/// Windows AppUserModelID stamped on Start Menu shortcuts by Velopack (`vpk pack --packId Zinc`).
pub const VELOPACK_AUMID: &str = "velopack.Zinc";

/// Convert `0xRRGGBB` into Win32 `COLORREF` (`0x00BBGGRR`).
#[inline]
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub const fn rgb_to_colorref(rgb: u32) -> u32 {
    let r = (rgb >> 16) & 0xFF;
    let g = (rgb >> 8) & 0xFF;
    let b = rgb & 0xFF;
    (b << 16) | (g << 8) | r
}

#[cfg(target_os = "windows")]
#[allow(
    unsafe_op_in_unsafe_fn,
    non_snake_case,
    dead_code,
    clippy::missing_safety_doc
)]
mod imp {
    use std::ffi::c_void;
    use std::path::PathBuf;
    use std::ptr::null_mut;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::{Mutex, OnceLock};

    use zn_clipboard::build_cf_html;

    use super::rgb_to_colorref;

    // -------------------------------------------------------------------------
    // Shared Win32 types & constants
    // -------------------------------------------------------------------------

    type Hresult = i32;
    type EnumWindowsProc = unsafe extern "system" fn(*mut c_void, isize) -> i32;

    const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
    const DWMWA_BORDER_COLOR: u32 = 34;
    const DWMWA_CAPTION_COLOR: u32 = 35;
    const DWMWA_TEXT_COLOR: u32 = 36;
    const DWMWA_EXTENDED_FRAME_BOUNDS: u32 = 9;

    const IMAGE_ICON: u32 = 1;
    const LR_LOADFROMFILE: u32 = 0x0010;
    const LR_SHARED: u32 = 0x8000;
    const SHCNE_ASSOCCHANGED: i32 = 0x0800_0000;
    const SHCNF_IDLIST: u32 = 0x0000;
    const GCLP_HICON: i32 = -14;
    const GCLP_HICONSM: i32 = -34;
    const WM_SETICON: u32 = 0x0080;
    const ICON_SMALL: usize = 0;
    const ICON_BIG: usize = 1;
    const SM_CXICON: i32 = 11;
    const SM_CXSMICON: i32 = 49;

    const SW_SHOW: i32 = 5;
    const SW_RESTORE: i32 = 9;
    const HWND_TOPMOST: *mut c_void = (-1isize) as *mut c_void;
    const HWND_NOTOPMOST: *mut c_void = (-2isize) as *mut c_void;
    const SWP_NOSIZE: u32 = 0x0001;
    const SWP_NOMOVE: u32 = 0x0002;
    const SWP_NOACTIVATE: u32 = 0x0010;

    // COM / OLE drag-and-drop constants (ported from gpui-ui/native/pdf/src/drag.rs)
    const S_OK: Hresult = 0;
    const E_NOINTERFACE: Hresult = 0x8000_4002_u32 as i32;
    const E_NOTIMPL: Hresult = 0x8000_4001_u32 as i32;
    const E_POINTER: Hresult = 0x8000_4003_u32 as i32;
    const E_OUTOFMEMORY: Hresult = 0x8007_000E_u32 as i32;
    const DV_E_FORMATETC: Hresult = 0x8004_0064_u32 as i32;
    const DV_E_TYMED: Hresult = 0x8004_0069_u32 as i32;
    const DV_E_DVASPECT: Hresult = 0x8004_0065_u32 as i32;
    const OLE_E_ADVISENOTSUPPORTED: Hresult = 0x8004_0003_u32 as i32;
    const DATA_S_SAMEFORMATETC: Hresult = 0x0004_0130;
    const DRAGDROP_S_DROP: Hresult = 0x0004_0100;
    const DRAGDROP_S_CANCEL: Hresult = 0x0004_0101;
    const DRAGDROP_S_USEDEFAULTCURSORS: Hresult = 0x0004_0102;

    const CF_UNICODETEXT: u16 = 13;
    const DVASPECT_CONTENT: u32 = 1;
    const TYMED_HGLOBAL: u32 = 1;
    const DATADIR_GET: u32 = 1;
    const DROPEFFECT_COPY: u32 = 1;
    const MK_LBUTTON: u32 = 1;
    const GMEM_MOVEABLE: u32 = 2;

    #[repr(C)]
    #[derive(Default)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, PartialEq, Eq)]
    struct Guid {
        d1: u32,
        d2: u16,
        d3: u16,
        d4: [u8; 8],
    }

    const fn guid(d1: u32, d2: u16, d3: u16, d4: [u8; 8]) -> Guid {
        Guid { d1, d2, d3, d4 }
    }

    const IID_IUNKNOWN: Guid = guid(0, 0, 0, [0xC0, 0, 0, 0, 0, 0, 0, 0x46]);
    const IID_IDATAOBJECT: Guid = guid(0x10e, 0, 0, [0xC0, 0, 0, 0, 0, 0, 0, 0x46]);
    const IID_IDROPSOURCE: Guid = guid(0x121, 0, 0, [0xC0, 0, 0, 0, 0, 0, 0, 0x46]);

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct FormatEtc {
        cf_format: u16,
        ptd: *mut c_void,
        aspect: u32,
        lindex: i32,
        tymed: u32,
    }

    #[repr(C)]
    struct StgMedium {
        tymed: u32,
        h_global: *mut c_void,
        punk_for_release: *mut c_void,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThreadId() -> u32;
        fn GetCurrentProcess() -> *mut c_void;
        fn GetPriorityClass(process: *mut c_void) -> u32;
        fn SetPriorityClass(process: *mut c_void, class: u32) -> i32;
        fn GetProcessTimes(
            process: *mut c_void,
            created: *mut u64,
            exited: *mut u64,
            kernel: *mut u64,
            user: *mut u64,
        ) -> i32;
        fn GetSystemTimeAsFileTime(now: *mut u64);
        fn GetModuleHandleW(module_name: *const u16) -> *mut c_void;
        fn GlobalAlloc(flags: u32, bytes: usize) -> *mut c_void;
        fn GlobalLock(mem: *mut c_void) -> *mut c_void;
        fn GlobalUnlock(mem: *mut c_void) -> i32;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn EnumThreadWindows(thread_id: u32, cb: EnumWindowsProc, lparam: isize) -> i32;
        fn GetWindowTextW(hwnd: *mut c_void, buf: *mut u16, max_count: i32) -> i32;
        fn ShowWindow(hwnd: *mut c_void, cmd: i32) -> i32;
        fn SetWindowPos(
            hwnd: *mut c_void,
            insert_after: *mut c_void,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            flags: u32,
        ) -> i32;
        fn BringWindowToTop(hwnd: *mut c_void) -> i32;
        fn GetWindowLongW(hwnd: *mut c_void, index: i32) -> i32;
        fn SetForegroundWindow(hwnd: *mut c_void) -> i32;
        fn AllowSetForegroundWindow(process_id: u32) -> i32;
        fn IsWindowVisible(hwnd: *mut c_void) -> i32;
        fn IsIconic(hwnd: *mut c_void) -> i32;
        fn IsZoomed(hwnd: *mut c_void) -> i32;
        fn GetWindowRect(hwnd: *mut c_void, rect: *mut Rect) -> i32;
        fn GetForegroundWindow() -> *mut c_void;
        fn LoadImageW(
            hinst: *mut c_void,
            name: *const u16,
            img_type: u32,
            cx: i32,
            cy: i32,
            fu_load: u32,
        ) -> *mut c_void;
        fn DestroyIcon(hicon: *mut c_void) -> i32;
        fn GetDpiForWindow(hwnd: *mut c_void) -> u32;
        fn GetSystemMetricsForDpi(n_index: i32, dpi: u32) -> i32;
        fn SetClassLongPtrW(hwnd: *mut c_void, n_index: i32, dw_new_long: isize) -> isize;
        fn SendMessageW(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> isize;
        fn RegisterClipboardFormatW(name: *const u16) -> u32;
    }

    #[link(name = "dwmapi")]
    unsafe extern "system" {
        fn DwmGetWindowAttribute(
            hwnd: *mut c_void,
            attribute: u32,
            value: *mut c_void,
            size: u32,
        ) -> i32;
        fn DwmSetWindowAttribute(
            hwnd: *mut c_void,
            dw_attribute: u32,
            pv_attribute: *const c_void,
            cb_attribute: u32,
        ) -> Hresult;
    }

    #[link(name = "ole32")]
    unsafe extern "system" {
        fn OleInitialize(reserved: *mut c_void) -> Hresult;
        fn OleUninitialize();
        fn DoDragDrop(
            data: *mut c_void,
            source: *mut c_void,
            ok_effects: u32,
            effect: *mut u32,
        ) -> Hresult;
    }

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SHCreateStdEnumFmtEtc(
            count: u32,
            formats: *const FormatEtc,
            out: *mut *mut c_void,
        ) -> Hresult;
        fn SetCurrentProcessExplicitAppUserModelID(app_id: *const u16) -> Hresult;
        fn SHChangeNotify(event_id: i32, flags: u32, item1: *const c_void, item2: *const c_void);
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    unsafe extern "system" fn enum_find_zinc_hwnd(hwnd: *mut c_void, lparam: isize) -> i32 {
        let mut buf = [0u16; 128];
        let len = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
        if len > 0 {
            let title = String::from_utf16_lossy(&buf[..len as usize]);
            if title == "Zinc" || title.starts_with("Zinc ") || title.starts_with("Zinc —") {
                *(lparam as *mut *mut c_void) = hwnd;
                return 0;
            }
        }
        1
    }

    struct TitleSearch<'a> {
        prefix: &'a str,
        found: *mut c_void,
    }

    unsafe extern "system" fn enum_find_hwnd_by_prefix(hwnd: *mut c_void, lparam: isize) -> i32 {
        let search = &mut *(lparam as *mut TitleSearch<'_>);
        let mut buf = [0u16; 128];
        let len = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
        if len > 0 {
            let title = String::from_utf16_lossy(&buf[..len as usize]);
            if title.starts_with(search.prefix) {
                search.found = hwnd;
                return 0;
            }
        }
        1
    }

    unsafe fn find_hwnd_by_title_prefix(prefix: &str) -> *mut c_void {
        let mut search = TitleSearch {
            prefix,
            found: null_mut(),
        };
        let tid = GetCurrentThreadId();
        EnumThreadWindows(
            tid,
            enum_find_hwnd_by_prefix,
            (&mut search as *mut TitleSearch<'_>) as isize,
        );
        search.found
    }

    unsafe extern "system" fn enum_collect_zinc_hwnds(hwnd: *mut c_void, lparam: isize) -> i32 {
        let mut buf = [0u16; 128];
        let len = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
        if len > 0 {
            let title = String::from_utf16_lossy(&buf[..len as usize]);
            if title == "Zinc" || title.starts_with("Zinc ") || title.starts_with("Zinc —") {
                let list = &mut *(lparam as *mut Vec<*mut c_void>);
                list.push(hwnd);
            }
        }
        1
    }

    unsafe fn find_all_zinc_hwnds() -> Vec<*mut c_void> {
        let mut list: Vec<*mut c_void> = Vec::new();
        let tid = GetCurrentThreadId();
        EnumThreadWindows(
            tid,
            enum_collect_zinc_hwnds,
            (&mut list as *mut Vec<*mut c_void>) as isize,
        );
        list
    }

    /// Locate the Zinc top-level HWND on the calling GUI thread via `EnumThreadWindows`.
    unsafe fn find_zinc_hwnd() -> *mut c_void {
        let mut hwnd: *mut c_void = null_mut();
        let tid = GetCurrentThreadId();
        EnumThreadWindows(
            tid,
            enum_find_zinc_hwnd,
            (&mut hwnd as *mut *mut c_void) as isize,
        );
        hwnd
    }

    // -------------------------------------------------------------------------
    // 1. DWM Frame Theme (Windows 10/11 titlebar + border colors)
    // -------------------------------------------------------------------------

    /// Last `(hwnd, dark, caption_rgb, text_rgb, border_rgb)` applied via DWM so repeated
    /// sync calls with unchanged theme tokens avoid 4 synchronous `DwmSetWindowAttribute` LPCs.
    static LAST_DWM_THEME: Mutex<Option<(usize, bool, u32, u32, u32)>> = Mutex::new(None);

    pub fn apply_dwm_frame_theme(dark: bool, caption_rgb: u32, text_rgb: u32, border_rgb: u32) {
        // SAFETY: Called on the GUI thread; `find_zinc_hwnd` returns null or a valid top-level
        // HWND on this thread, and every `DwmSetWindowAttribute` pointer points to a live `u32`.
        unsafe {
            let hwnd = find_zinc_hwnd();
            if hwnd.is_null() {
                return;
            }
            let key = (hwnd as usize, dark, caption_rgb, text_rgb, border_rgb);
            if let Ok(guard) = LAST_DWM_THEME.lock() {
                if *guard == Some(key) {
                    return;
                }
            }
            let put = |attr: u32, val: u32| {
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    attr,
                    (&val as *const u32) as *const c_void,
                    std::mem::size_of::<u32>() as u32,
                );
            };
            put(DWMWA_USE_IMMERSIVE_DARK_MODE, if dark { 1 } else { 0 });
            put(DWMWA_CAPTION_COLOR, rgb_to_colorref(caption_rgb));
            put(DWMWA_TEXT_COLOR, rgb_to_colorref(text_rgb));
            put(DWMWA_BORDER_COLOR, rgb_to_colorref(border_rgb));
            if let Ok(mut guard) = LAST_DWM_THEME.lock() {
                *guard = Some(key);
            }
        }
    }

    const NORMAL_PRIORITY_CLASS: u32 = 0x20;
    const ABOVE_NORMAL_PRIORITY_CLASS: u32 = 0x8000;
    static START_PRIORITY: AtomicBool = AtomicBool::new(false);

    /// Runs Zinc one priority step higher until [`end_start_priority`].
    ///
    /// Opening the first window makes the graphics driver start a thread per processor at the lowest
    /// priority. Windows lets one thread at a time start or load a DLL, so while other programs keep
    /// all processors busy, such a thread holds up our first thread for seconds. The step lifts the
    /// driver's threads to the level of those programs. A priority the user chose stays.
    pub fn begin_start_priority() {
        // SAFETY: Both calls take the pseudo handle of this process and touch no memory of ours.
        let raised = unsafe {
            GetPriorityClass(GetCurrentProcess()) == NORMAL_PRIORITY_CLASS
                && SetPriorityClass(GetCurrentProcess(), ABOVE_NORMAL_PRIORITY_CLASS) != 0
        };
        START_PRIORITY.store(raised, Ordering::Release);
    }

    /// Back to normal after [`begin_start_priority`]; later calls do nothing.
    pub fn end_start_priority() {
        if START_PRIORITY.swap(false, Ordering::AcqRel) {
            // SAFETY: Takes the pseudo handle of this process and touches no memory of ours.
            unsafe { SetPriorityClass(GetCurrentProcess(), NORMAL_PRIORITY_CLASS) };
        }
    }

    /// Milliseconds since Windows created this process, and the processor time all its threads used.
    ///
    /// Zinc's own clock starts only when its code runs. Loading the program and the virus check of
    /// it come before that. Little processor time in a long wait means that Zinc waited for
    /// something else, such as the disk.
    pub fn since_click() -> Option<(u64, u64)> {
        // A `FILETIME` is a count of 100 ns steps in two 4-byte halves, low half first.
        let (mut created, mut exited, mut kernel, mut user, mut now) = (0, 0, 0, 0, 0);
        // SAFETY: Takes the pseudo handle of this process. Each out pointer is a live 8-byte
        // integer, which has the size of a `FILETIME` and at least its alignment.
        let known = unsafe {
            GetSystemTimeAsFileTime(&mut now);
            GetProcessTimes(
                GetCurrentProcess(),
                &mut created,
                &mut exited,
                &mut kernel,
                &mut user,
            ) != 0
        };
        known.then(|| {
            (
                now.saturating_sub(created) / 10_000,
                (kernel + user) / 10_000,
            )
        })
    }

    /// The visible frame of the main window (x, y, width, height in physical pixels) and whether
    /// it is maximized. `None` without a main window on this thread, or while it is minimized.
    pub fn main_window_frame() -> Option<([i32; 4], bool)> {
        let mut rect = Rect::default();
        // SAFETY: Called on the GUI thread; the windows found belong to it, `buf` and `rect` are
        // live for the calls that fill them, and their sizes are passed along.
        unsafe {
            let hwnd = find_all_zinc_hwnds().into_iter().find(|&hwnd| {
                let mut buf = [0u16; 8];
                let len = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
                String::from_utf16_lossy(&buf[..len.max(0) as usize]) == "Zinc"
            })?;
            if IsIconic(hwnd) != 0 || IsWindowVisible(hwnd) == 0 {
                return None;
            }
            let result = DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                (&mut rect as *mut Rect).cast(),
                std::mem::size_of::<Rect>() as u32,
            );
            (result >= 0).then(|| {
                let size = [rect.right - rect.left, rect.bottom - rect.top];
                ([rect.left, rect.top, size[0], size[1]], IsZoomed(hwnd) != 0)
            })
        }
    }

    // -------------------------------------------------------------------------
    // 2. Window Icon (titlebar, taskbar, Alt-Tab)
    // -------------------------------------------------------------------------

    fn find_icon_path() -> Option<PathBuf> {
        let mut candidates = Vec::new();
        for root in zn_ui_theme::platform::vendor_search_roots() {
            candidates.push(root.join("icon.ico"));
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                candidates.push(dir.join("icon.ico"));
                candidates.push(dir.join("assets").join("icon.ico"));
            }
        }
        if let Some(manifest_dir) = option_env!("CARGO_MANIFEST_DIR").map(PathBuf::from) {
            if let Some(gpui_rs_root) = manifest_dir.parent().and_then(|p| p.parent()) {
                candidates.push(gpui_rs_root.join("assets").join("icon.ico"));
            }
        }
        if let Ok(cwd) = std::env::current_dir() {
            candidates.push(cwd.join("gpui-rs").join("assets").join("icon.ico"));
            candidates.push(cwd.join("assets").join("icon.ico"));
            candidates.push(cwd.join("icon.ico"));
        }
        candidates.into_iter().find(|p| p.is_file())
    }

    struct CachedIconPair {
        sm_cx: i32,
        big_cx: i32,
        small: isize,
        big: isize,
    }

    static CACHED_ICONS: OnceLock<Mutex<Vec<CachedIconPair>>> = OnceLock::new();

    unsafe fn cached_or_load_icons(
        wide_path: Option<&[u16]>,
        sm_cx: i32,
        big_cx: i32,
    ) -> Option<(isize, isize)> {
        let cache = CACHED_ICONS.get_or_init(|| Mutex::new(Vec::new()));
        if let Ok(guard) = cache.lock() {
            if let Some(entry) = guard
                .iter()
                .find(|entry| entry.sm_cx == sm_cx && entry.big_cx == big_cx)
            {
                return Some((entry.small, entry.big));
            }
        }

        let (mut small, mut big, mut owned) = (null_mut(), null_mut(), false);
        if let Some(path) = wide_path {
            small = LoadImageW(
                null_mut(),
                path.as_ptr(),
                IMAGE_ICON,
                sm_cx,
                sm_cx,
                LR_LOADFROMFILE,
            );
            big = LoadImageW(
                null_mut(),
                path.as_ptr(),
                IMAGE_ICON,
                big_cx,
                big_cx,
                LR_LOADFROMFILE,
            );
            if !small.is_null() && !big.is_null() {
                owned = true;
            } else {
                if !small.is_null() {
                    DestroyIcon(small);
                }
                if !big.is_null() {
                    DestroyIcon(big);
                }
                small = null_mut();
                big = null_mut();
            }
        }

        // Fall back to the embedded PE RT_GROUP_ICON resource (#1) if vendor/icon.ico is absent
        // or failed to load, so packaged and standalone executables never lose their icon.
        if small.is_null() || big.is_null() {
            let module = GetModuleHandleW(std::ptr::null());
            if !module.is_null() {
                small = LoadImageW(
                    module,
                    1usize as *const u16,
                    IMAGE_ICON,
                    sm_cx,
                    sm_cx,
                    LR_SHARED,
                );
                big = LoadImageW(
                    module,
                    1usize as *const u16,
                    IMAGE_ICON,
                    big_cx,
                    big_cx,
                    LR_SHARED,
                );
            }
        }

        if small.is_null() || big.is_null() {
            if owned {
                if !small.is_null() {
                    DestroyIcon(small);
                }
                if !big.is_null() {
                    DestroyIcon(big);
                }
            }
            return None;
        }

        let pair = (small as isize, big as isize);
        if let Ok(mut guard) = cache.lock() {
            if let Some(existing) = guard
                .iter()
                .find(|entry| entry.sm_cx == sm_cx && entry.big_cx == big_cx)
            {
                let res = (existing.small, existing.big);
                if owned {
                    DestroyIcon(small);
                    DestroyIcon(big);
                }
                return Some(res);
            }
            guard.push(CachedIconPair {
                sm_cx,
                big_cx,
                small: pair.0,
                big: pair.1,
            });
        }
        Some(pair)
    }

    pub fn set_process_app_user_model_id(aumid: &str) {
        if aumid.is_empty() {
            return;
        }
        let wide_id = wide(aumid);
        // SAFETY: `wide_id` is NUL-terminated UTF-16 and outlives the Win32 call.
        unsafe {
            let _ = SetCurrentProcessExplicitAppUserModelID(wide_id.as_ptr());
        }
    }

    pub fn notify_shell_icon_change() {
        // SAFETY: `SHChangeNotify` with `SHCNE_ASSOCCHANGED` + `SHCNF_IDLIST` and null pointers
        // is the documented way to ask Windows Explorer to refresh cached shortcut/executable icons.
        unsafe {
            SHChangeNotify(
                SHCNE_ASSOCCHANGED,
                SHCNF_IDLIST,
                std::ptr::null(),
                std::ptr::null(),
            );
        }
    }

    pub fn apply_window_icon() {
        let wide_path = find_icon_path().map(|p| wide(&p.to_string_lossy()));

        // SAFETY: Called on the GUI thread; `wide_path` is NUL-terminated UTF-16 when present,
        // every `hwnd` comes from `EnumThreadWindows`, and loaded `HICON` handles are cached for
        // the process lifetime so repeated calls never leak or destroy shared handles.
        unsafe {
            let hwnds = find_all_zinc_hwnds();
            if hwnds.is_empty() {
                return;
            }
            for hwnd in hwnds {
                let dpi = match GetDpiForWindow(hwnd) {
                    0 => 96,
                    d => d,
                };
                let sm_cx = match GetSystemMetricsForDpi(SM_CXSMICON, dpi) {
                    n if n > 0 => n,
                    _ => 16,
                };
                let big_cx = match GetSystemMetricsForDpi(SM_CXICON, dpi) {
                    n if n > 0 => n,
                    _ => 32,
                };

                let Some((small, big)) = cached_or_load_icons(wide_path.as_deref(), sm_cx, big_cx)
                else {
                    continue;
                };

                SetClassLongPtrW(hwnd, GCLP_HICON, big);
                SetClassLongPtrW(hwnd, GCLP_HICONSM, small);
                SendMessageW(hwnd, WM_SETICON, ICON_SMALL, small);
                SendMessageW(hwnd, WM_SETICON, ICON_BIG, big);
            }
        }
    }

    // -------------------------------------------------------------------------
    // 3. OLE Quick Copy Drag-Out (`CF_UNICODETEXT` + `CF_HTML`)
    // -------------------------------------------------------------------------

    unsafe fn global_with(bytes: &[u8]) -> Option<*mut c_void> {
        let mem = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1));
        if mem.is_null() {
            return None;
        }
        let dst = GlobalLock(mem);
        if dst.is_null() {
            return None;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst as *mut u8, bytes.len());
        GlobalUnlock(mem);
        Some(mem)
    }

    #[repr(C)]
    struct DataObjectVtbl {
        query_interface:
            unsafe extern "system" fn(*mut DataObject, *const Guid, *mut *mut c_void) -> Hresult,
        add_ref: unsafe extern "system" fn(*mut DataObject) -> u32,
        release: unsafe extern "system" fn(*mut DataObject) -> u32,
        get_data:
            unsafe extern "system" fn(*mut DataObject, *const FormatEtc, *mut StgMedium) -> Hresult,
        get_data_here:
            unsafe extern "system" fn(*mut DataObject, *const FormatEtc, *mut StgMedium) -> Hresult,
        query_get_data: unsafe extern "system" fn(*mut DataObject, *const FormatEtc) -> Hresult,
        get_canonical_format_etc:
            unsafe extern "system" fn(*mut DataObject, *const FormatEtc, *mut FormatEtc) -> Hresult,
        set_data: unsafe extern "system" fn(
            *mut DataObject,
            *const FormatEtc,
            *mut StgMedium,
            i32,
        ) -> Hresult,
        enum_format_etc:
            unsafe extern "system" fn(*mut DataObject, u32, *mut *mut c_void) -> Hresult,
        d_advise: unsafe extern "system" fn(
            *mut DataObject,
            *const FormatEtc,
            u32,
            *mut c_void,
            *mut u32,
        ) -> Hresult,
        d_unadvise: unsafe extern "system" fn(*mut DataObject, u32) -> Hresult,
        enum_d_advise: unsafe extern "system" fn(*mut DataObject, *mut *mut c_void) -> Hresult,
    }

    #[repr(C)]
    struct DataObject {
        vtbl: *const DataObjectVtbl,
        refs: AtomicU32,
        text: Vec<u8>,
        html: Vec<u8>,
        html_fmt: u16,
    }

    static DATA_VTBL: DataObjectVtbl = DataObjectVtbl {
        query_interface: do_query_interface,
        add_ref: do_add_ref,
        release: do_release,
        get_data: do_get_data,
        get_data_here: do_get_data_here,
        query_get_data: do_query_get_data,
        get_canonical_format_etc: do_get_canonical,
        set_data: do_set_data,
        enum_format_etc: do_enum_format_etc,
        d_advise: do_d_advise,
        d_unadvise: do_d_unadvise,
        enum_d_advise: do_enum_d_advise,
    };

    impl DataObject {
        unsafe fn create(text: &str, cf_html: &[u8]) -> *mut DataObject {
            let mut t = Vec::with_capacity(text.len() * 2 + 2);
            for u in text.encode_utf16().chain(Some(0)) {
                t.extend_from_slice(&u.to_le_bytes());
            }
            let mut h = cf_html.to_vec();
            if !h.is_empty() && h.last() != Some(&0) {
                h.push(0);
            }
            let html_fmt = RegisterClipboardFormatW(wide("HTML Format").as_ptr()) as u16;
            Box::into_raw(Box::new(DataObject {
                vtbl: &DATA_VTBL,
                refs: AtomicU32::new(1),
                text: t,
                html: h,
                html_fmt,
            }))
        }

        fn formats(&self) -> Vec<FormatEtc> {
            let mk = |cf| FormatEtc {
                cf_format: cf,
                ptd: null_mut(),
                aspect: DVASPECT_CONTENT,
                lindex: -1,
                tymed: TYMED_HGLOBAL,
            };
            let mut v = vec![mk(CF_UNICODETEXT)];
            if !self.html.is_empty() && self.html_fmt != 0 {
                v.push(mk(self.html_fmt));
            }
            v
        }

        fn payload(&self, fe: &FormatEtc) -> Result<&[u8], Hresult> {
            if fe.aspect != DVASPECT_CONTENT {
                return Err(DV_E_DVASPECT);
            }
            let known = fe.cf_format == CF_UNICODETEXT
                || (!self.html.is_empty() && self.html_fmt != 0 && fe.cf_format == self.html_fmt);
            if !known {
                return Err(DV_E_FORMATETC);
            }
            if fe.tymed & TYMED_HGLOBAL == 0 {
                return Err(DV_E_TYMED);
            }
            Ok(if fe.cf_format == CF_UNICODETEXT {
                &self.text
            } else {
                &self.html
            })
        }
    }

    unsafe extern "system" fn do_query_interface(
        this: *mut DataObject,
        iid: *const Guid,
        out: *mut *mut c_void,
    ) -> Hresult {
        if iid.is_null() || out.is_null() {
            return E_POINTER;
        }
        if *iid == IID_IUNKNOWN || *iid == IID_IDATAOBJECT {
            do_add_ref(this);
            *out = this as *mut c_void;
            S_OK
        } else {
            *out = null_mut();
            E_NOINTERFACE
        }
    }

    unsafe extern "system" fn do_add_ref(this: *mut DataObject) -> u32 {
        (*this).refs.fetch_add(1, Ordering::AcqRel) + 1
    }

    unsafe extern "system" fn do_release(this: *mut DataObject) -> u32 {
        let n = (*this).refs.fetch_sub(1, Ordering::AcqRel) - 1;
        if n == 0 {
            drop(Box::from_raw(this));
        }
        n
    }

    unsafe extern "system" fn do_get_data(
        this: *mut DataObject,
        fe: *const FormatEtc,
        medium: *mut StgMedium,
    ) -> Hresult {
        if fe.is_null() || medium.is_null() {
            return E_POINTER;
        }
        let bytes = match (*this).payload(&*fe) {
            Ok(b) => b,
            Err(e) => return e,
        };
        match global_with(bytes) {
            Some(h) => {
                *medium = StgMedium {
                    tymed: TYMED_HGLOBAL,
                    h_global: h,
                    punk_for_release: null_mut(),
                };
                S_OK
            }
            None => E_OUTOFMEMORY,
        }
    }

    unsafe extern "system" fn do_get_data_here(
        _: *mut DataObject,
        _: *const FormatEtc,
        _: *mut StgMedium,
    ) -> Hresult {
        E_NOTIMPL
    }

    unsafe extern "system" fn do_query_get_data(
        this: *mut DataObject,
        fe: *const FormatEtc,
    ) -> Hresult {
        if fe.is_null() {
            return E_POINTER;
        }
        match (*this).payload(&*fe) {
            Ok(_) => S_OK,
            Err(e) => e,
        }
    }

    unsafe extern "system" fn do_get_canonical(
        _: *mut DataObject,
        _: *const FormatEtc,
        out: *mut FormatEtc,
    ) -> Hresult {
        if !out.is_null() {
            (*out).ptd = null_mut();
        }
        DATA_S_SAMEFORMATETC
    }

    unsafe extern "system" fn do_set_data(
        _: *mut DataObject,
        _: *const FormatEtc,
        _: *mut StgMedium,
        _: i32,
    ) -> Hresult {
        E_NOTIMPL
    }

    unsafe extern "system" fn do_enum_format_etc(
        this: *mut DataObject,
        dir: u32,
        out: *mut *mut c_void,
    ) -> Hresult {
        if out.is_null() {
            return E_POINTER;
        }
        if dir != DATADIR_GET {
            return E_NOTIMPL;
        }
        let f = (*this).formats();
        SHCreateStdEnumFmtEtc(f.len() as u32, f.as_ptr(), out)
    }

    unsafe extern "system" fn do_d_advise(
        _: *mut DataObject,
        _: *const FormatEtc,
        _: u32,
        _: *mut c_void,
        _: *mut u32,
    ) -> Hresult {
        OLE_E_ADVISENOTSUPPORTED
    }

    unsafe extern "system" fn do_d_unadvise(_: *mut DataObject, _: u32) -> Hresult {
        OLE_E_ADVISENOTSUPPORTED
    }

    unsafe extern "system" fn do_enum_d_advise(_: *mut DataObject, _: *mut *mut c_void) -> Hresult {
        OLE_E_ADVISENOTSUPPORTED
    }

    #[repr(C)]
    struct DropSourceVtbl {
        query_interface:
            unsafe extern "system" fn(*mut DropSource, *const Guid, *mut *mut c_void) -> Hresult,
        add_ref: unsafe extern "system" fn(*mut DropSource) -> u32,
        release: unsafe extern "system" fn(*mut DropSource) -> u32,
        query_continue_drag: unsafe extern "system" fn(*mut DropSource, i32, u32) -> Hresult,
        give_feedback: unsafe extern "system" fn(*mut DropSource, u32) -> Hresult,
    }

    #[repr(C)]
    struct DropSource {
        vtbl: *const DropSourceVtbl,
        refs: AtomicU32,
    }

    static SOURCE_VTBL: DropSourceVtbl = DropSourceVtbl {
        query_interface: ds_query_interface,
        add_ref: ds_add_ref,
        release: ds_release,
        query_continue_drag: ds_query_continue_drag,
        give_feedback: ds_give_feedback,
    };

    impl DropSource {
        unsafe fn create() -> *mut DropSource {
            Box::into_raw(Box::new(DropSource {
                vtbl: &SOURCE_VTBL,
                refs: AtomicU32::new(1),
            }))
        }
    }

    unsafe extern "system" fn ds_query_interface(
        this: *mut DropSource,
        iid: *const Guid,
        out: *mut *mut c_void,
    ) -> Hresult {
        if iid.is_null() || out.is_null() {
            return E_POINTER;
        }
        if *iid == IID_IUNKNOWN || *iid == IID_IDROPSOURCE {
            ds_add_ref(this);
            *out = this as *mut c_void;
            S_OK
        } else {
            *out = null_mut();
            E_NOINTERFACE
        }
    }

    unsafe extern "system" fn ds_add_ref(this: *mut DropSource) -> u32 {
        (*this).refs.fetch_add(1, Ordering::AcqRel) + 1
    }

    unsafe extern "system" fn ds_release(this: *mut DropSource) -> u32 {
        let n = (*this).refs.fetch_sub(1, Ordering::AcqRel) - 1;
        if n == 0 {
            drop(Box::from_raw(this));
        }
        n
    }

    unsafe extern "system" fn ds_query_continue_drag(
        _: *mut DropSource,
        escape_pressed: i32,
        key_state: u32,
    ) -> Hresult {
        if escape_pressed != 0 {
            return DRAGDROP_S_CANCEL;
        }
        if key_state & MK_LBUTTON == 0 {
            DRAGDROP_S_DROP
        } else {
            S_OK
        }
    }

    unsafe extern "system" fn ds_give_feedback(_: *mut DropSource, _: u32) -> Hresult {
        DRAGDROP_S_USEDEFAULTCURSORS
    }

    /// Run a modal OLE `DoDragDrop` on the calling GUI thread offering `CF_UNICODETEXT` and
    /// (when `html_fragment` is non-empty) `CF_HTML`. Returns `Ok(true)` if dropped.
    pub fn begin_ole_quick_copy_drag(
        plain_text: &str,
        html_fragment: &str,
    ) -> Result<bool, String> {
        let cf_html = if html_fragment.is_empty() {
            Vec::new()
        } else if html_fragment.starts_with("Version:0.9\r\n") {
            html_fragment.as_bytes().to_vec()
        } else {
            build_cf_html(html_fragment)
        };

        // SAFETY: Called on the GUI STA thread; `OleInitialize`/`OleUninitialize` are paired,
        // COM pointers from `DataObject::create`/`DropSource::create` have refcount 1 and are
        // released after `DoDragDrop` returns.
        unsafe {
            let init = OleInitialize(null_mut());
            if init < 0 {
                return Err(format!(
                    "OleInitialize failed (0x{:08X}); calling thread is not an STA",
                    init as u32
                ));
            }

            let data = DataObject::create(plain_text, &cf_html);
            let source = DropSource::create();
            let mut effect = 0u32;
            let hr = DoDragDrop(
                data as *mut c_void,
                source as *mut c_void,
                DROPEFFECT_COPY,
                &mut effect,
            );
            do_release(data);
            ds_release(source);
            OleUninitialize();

            match hr {
                DRAGDROP_S_DROP => Ok(effect != 0),
                DRAGDROP_S_CANCEL => Ok(false),
                e => Err(format!("DoDragDrop failed (0x{:08X})", e as u32)),
            }
        }
    }

    // -------------------------------------------------------------------------
    // 4. Force Show & Lift HWND on Launch
    // -------------------------------------------------------------------------

    unsafe fn is_topmost(hwnd: *mut c_void) -> bool {
        const GWL_EXSTYLE: i32 = -20;
        const WS_EX_TOPMOST: i32 = 0x8;
        GetWindowLongW(hwnd, GWL_EXSTYLE) & WS_EX_TOPMOST != 0
    }

    unsafe fn lift_hwnd(hwnd: *mut c_void, log_status: bool) {
        if hwnd.is_null() {
            if log_status {
                eprintln!("[zinc-gpui] Warning: could not locate Win32 HWND on GUI thread");
            }
            return;
        }
        // SW_SHOWNORMAL would undo a restored maximized window; only un-minimize.
        let cmd = if IsIconic(hwnd) != 0 {
            SW_RESTORE
        } else {
            SW_SHOW
        };
        ShowWindow(hwnd, cmd);
        BringWindowToTop(hwnd);
        SetForegroundWindow(hwnd);
        // Windows can refuse the foreground. A short time on top of all windows then shows the window
        // without the focus. A window that is on top already was pinned by the user: leave it so.
        if GetForegroundWindow() != hwnd && !is_topmost(hwnd) {
            let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
            SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, flags);
            SetWindowPos(hwnd, HWND_NOTOPMOST, 0, 0, 0, 0, flags);
            if is_topmost(hwnd) {
                log::warn!("the window stayed on top of all windows after it was raised");
                SetWindowPos(hwnd, HWND_NOTOPMOST, 0, 0, 0, 0, flags);
            }
        }

        if log_status {
            let vis = IsWindowVisible(hwnd) != 0;
            let fg = GetForegroundWindow() == hwnd;
            let mut r = Rect::default();
            GetWindowRect(hwnd, &mut r);
            eprintln!(
                "[zinc-gpui] Win32 HWND={:?} visible={} foreground={} rect=({}, {}, {}, {})",
                hwnd, vis, fg, r.left, r.top, r.right, r.bottom
            );
        }
    }

    pub fn allow_foreground_handover() {
        /// `ASFW_ANY`: any process may take the foreground.
        const ANY_PROCESS: u32 = u32::MAX;
        // SAFETY: `AllowSetForegroundWindow` takes a process id and touches no memory of ours.
        // It fails when this process may not set the foreground itself, which changes nothing.
        unsafe {
            AllowSetForegroundWindow(ANY_PROCESS);
        }
    }

    pub fn force_show_and_lift(log_status: bool) {
        // SAFETY: Called on the GUI thread; `hwnd` is checked non-null before passing to Win32
        // windowing APIs, and `r` is a valid stack-allocated `Rect`.
        unsafe {
            let hwnd = find_zinc_hwnd();
            lift_hwnd(hwnd, log_status);
        }
    }

    pub fn force_show_and_lift_title(title_prefix: &str, log_status: bool) {
        // SAFETY: Called on the GUI thread; `hwnd` is checked non-null before passing to Win32
        // windowing APIs. Targets only a specific secondary window (e.g. `"Zinc — "`) so the
        // main Zinc desktop window is not lifted behind it.
        unsafe {
            let hwnd = find_hwnd_by_title_prefix(title_prefix);
            lift_hwnd(hwnd, log_status);
        }
    }

    pub fn set_window_topmost_by_title(title_prefix: &str, topmost: bool) {
        // SAFETY: Called on the GUI thread; `hwnd` is checked non-null before passing to
        // `SetWindowPos`, and `HWND_TOPMOST`/`HWND_NOTOPMOST` are standard Win32 sentinel values.
        unsafe {
            let hwnd = find_hwnd_by_title_prefix(title_prefix);
            if hwnd.is_null() {
                return;
            }
            let insert_after = if topmost {
                HWND_TOPMOST
            } else {
                HWND_NOTOPMOST
            };
            SetWindowPos(
                hwnd,
                insert_after,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }
}

#[cfg(not(target_os = "windows"))]
mod imp {
    pub fn apply_dwm_frame_theme(_dark: bool, _caption_rgb: u32, _text_rgb: u32, _border_rgb: u32) {
    }

    pub fn apply_window_icon() {}

    pub fn set_process_app_user_model_id(_aumid: &str) {}

    pub fn notify_shell_icon_change() {}

    pub fn begin_ole_quick_copy_drag(
        _plain_text: &str,
        _html_fragment: &str,
    ) -> Result<bool, String> {
        Ok(false)
    }

    pub fn allow_foreground_handover() {}

    pub fn force_show_and_lift(_log_status: bool) {}

    pub fn force_show_and_lift_title(_title_prefix: &str, _log_status: bool) {}

    pub fn set_window_topmost_by_title(_title_prefix: &str, _topmost: bool) {}
}

/// Apply Windows 10/11 DWM dark title bar and custom caption/text/border colors (`0xRRGGBB`).
pub fn apply_dwm_frame_theme(dark: bool, caption_rgb: u32, text_rgb: u32, border_rgb: u32) {
    imp::apply_dwm_frame_theme(dark, caption_rgb, text_rgb, border_rgb);
}

#[cfg(target_os = "windows")]
pub use imp::{begin_start_priority, end_start_priority, main_window_frame, since_click};

/// Apply the DPI-appropriate Zinc window icon (`icon.ico` or embedded PE resource #1) to all
/// Zinc windows on the calling GUI thread (titlebar, taskbar, Alt-Tab).
pub fn apply_window_icon() {
    imp::apply_window_icon();
}

/// Bind the current Windows process to an explicit AppUserModelID before creating windows so
/// Windows 11 taskbar grouping and Start Menu shortcuts (`velopack.Zinc`) resolve Zinc's icon.
pub fn set_process_app_user_model_id(aumid: &str) {
    imp::set_process_app_user_model_id(aumid);
}

/// Notify Windows Explorer (`SHChangeNotify(SHCNE_ASSOCCHANGED)`) to refresh cached executable
/// and Start Menu shortcut icons after an install or update.
pub fn notify_shell_icon_change() {
    imp::notify_shell_icon_change();
}

/// Let the Zinc that is already running come to the front when this second start asks it to:
/// Windows only lets the process the person just started hand that right over.
pub fn allow_foreground_handover() {
    imp::allow_foreground_handover();
}

/// Run a native Windows OLE Quick Copy drag-out offering `CF_UNICODETEXT` and `CF_HTML`.
pub fn begin_ole_quick_copy_drag(plain_text: &str, html_fragment: &str) -> Result<bool, String> {
    imp::begin_ole_quick_copy_drag(plain_text, html_fragment)
}

/// Force the Zinc window visible and lifted to the top of the Z-order on startup.
pub fn force_show_and_lift(log_status: bool) {
    imp::force_show_and_lift(log_status);
}

/// Lift only a Zinc window whose Win32 title begins with `title_prefix` (e.g. `"Zinc — "` for
/// standalone floating citation/preferences dialogs), leaving the main window untouched.
pub fn force_show_and_lift_title(title_prefix: &str, log_status: bool) {
    imp::force_show_and_lift_title(title_prefix, log_status);
}

/// Pin or unpin a Zinc window whose Win32 title begins with `title_prefix` in the Win32
/// always-on-top (`HWND_TOPMOST` / `HWND_NOTOPMOST`) Z-order band without stealing focus.
pub fn set_window_topmost_by_title(title_prefix: &str, topmost: bool) {
    imp::set_window_topmost_by_title(title_prefix, topmost);
}

#[cfg(test)]
mod tests {
    use super::rgb_to_colorref;

    #[cfg(windows)]
    #[test]
    fn since_click_counts_waiting_but_not_as_work() {
        let (wall, work) = super::since_click().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(200));
        let (later, more_work) = super::since_click().unwrap();
        assert!((180..60_000).contains(&(later - wall)), "{wall} {later}");
        assert!(more_work >= work && more_work - work < later - wall);
        assert!(
            later < 24 * 3_600_000,
            "the process is not that old: {later}"
        );
    }

    #[test]
    fn rgb_to_colorref_swaps_red_and_blue() {
        assert_eq!(rgb_to_colorref(0x123456), 0x00563412);
        assert_eq!(rgb_to_colorref(0x2F6FDC), 0x00DC6F2F);
        assert_eq!(rgb_to_colorref(0xFFFFFF), 0x00FFFFFF);
        assert_eq!(rgb_to_colorref(0x000000), 0x00000000);
    }
}
