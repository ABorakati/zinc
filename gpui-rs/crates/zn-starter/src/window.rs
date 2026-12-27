//! Loads `zinc_app.dll` on the first thread and, when that is slow, shows a
//! plain window from a second thread.

use std::cell::Cell;
use std::ffi::{OsString, c_void};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, GENERIC_EXECUTE, GENERIC_READ, HWND, INVALID_HANDLE_VALUE, LPARAM, LRESULT, RECT,
    WAIT_OBJECT_0, WPARAM,
};
use windows_sys::Win32::Graphics::Dwm::{
    DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DwmSetWindowAttribute,
};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CLEARTYPE_QUALITY, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW,
    CreateSolidBrush, DEFAULT_CHARSET, DT_CENTER, DT_NOPREFIX, DT_SINGLELINE, DeleteDC,
    DeleteObject, DrawTextW, EndPaint, EnumDisplayMonitors, FillRect, GetMonitorInfoW, HDC,
    HMONITOR, MONITORINFO, PAINTSTRUCT, SRCCOPY, SelectObject, SetBkMode, SetTextColor,
    TRANSPARENT, UpdateWindow,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_DELETE, FILE_SHARE_READ, OPEN_EXISTING,
};
use windows_sys::Win32::System::LibraryLoader::{
    GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
    LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LoadLibraryExW,
};
use windows_sys::Win32::System::Memory::{CreateFileMappingW, PAGE_EXECUTE_READ, SEC_IMAGE};
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows_sys::Win32::System::Threading::{CreateEventW, GetCurrentThreadId, SetEvent};
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DI_NORMAL, DefWindowProcW, DestroyIcon, DestroyWindow, DispatchMessageW,
    DrawIconEx, EnumThreadWindows, GetClientRect, GetSystemMetrics, HICON, IDC_APPSTARTING,
    IMAGE_ICON, IsWindowVisible, LoadCursorW, LoadImageW, MB_ICONERROR, MB_SETFOREGROUND, MSG,
    MessageBoxW, MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, QS_ALLINPUT, RegisterClassExW,
    SM_CXICON, SM_CXSMICON, SW_HIDE, SW_SHOW, ShowWindow, TranslateMessage, WM_CLOSE,
    WM_ERASEBKGND, WM_PAINT, WNDCLASSEXW, WS_EX_APPWINDOW, WS_POPUP,
};
use windows_sys::w;
use zn_starter::{HINT_FILE, Hint, place};

/// A normal start loads the DLL in about 10 ms, so a load that still runs after
/// this long is being scanned, and there will be nothing to see for a while.
const SHOW_IF_LOADING: Duration = Duration::from_millis(150);
/// A quick start has its window after about 0.35 s. Later than this, the app
/// itself is slow and the user needs to see that the click worked.
const SHOW_IF_NO_PICTURE: Duration = Duration::from_millis(500);
/// Never leave this window up for good if the app fails to report a picture.
const GIVE_UP: Duration = Duration::from_secs(30);

/// Resource id of the icon in `zinc-starter.rc`.
const ICON_ID: *const u16 = std::ptr::without_provenance(1);

/// Manual-reset event: close the window for good. Never closed, because the app
/// may report its first picture from any thread at any time.
static DONE: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static LOADED: AtomicBool = AtomicBool::new(false);

type ZincMain = unsafe extern "C" fn(extern "C" fn());

thread_local! {
    /// Background and text colour of the window thread's window, as 0xRRGGBB.
    static COLORS: Cell<(u32, u32)> = const { Cell::new((0, 0)) };
}

pub fn run() -> ExitCode {
    let background_mode = std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg.as_encoded_bytes().starts_with(b"-"));
    if !background_mode {
        start_window_thread();
    }
    match load() {
        Ok(zinc_main) => {
            LOADED.store(true, Ordering::Release);
            // SAFETY: `zinc_main` has this signature by contract with the DLL,
            // which stays loaded for the life of the process.
            unsafe { zinc_main(close_window) };
            ExitCode::SUCCESS
        }
        Err(error) => {
            close_window();
            report(&error, background_mode);
            ExitCode::FAILURE
        }
    }
}

extern "C" fn close_window() {
    let done = DONE.load(Ordering::Acquire);
    if !done.is_null() {
        // SAFETY: a non-null `DONE` is an event handle that is never closed.
        unsafe { SetEvent(done) };
    }
}

fn start_window_thread() {
    // SAFETY: no security attributes and no name are passed.
    let done = unsafe { CreateEventW(null(), 1, 0, null()) };
    if done.is_null() {
        return;
    }
    DONE.store(done, Ordering::Release);
    // SAFETY: only reads the id of the calling thread.
    let app_thread = unsafe { GetCurrentThreadId() };
    // Zinc starts fine without the window, so a failed spawn is not an error.
    std::thread::Builder::new()
        .spawn(move || window_thread(app_thread))
        .ok();
}

fn load() -> std::io::Result<ZincMain> {
    let path = wide(std::env::current_exe()?.with_file_name("zinc_app.dll"));
    scan_outside_the_loader(&path);
    // SAFETY: `path` is a null-terminated absolute path.
    let library = unsafe {
        LoadLibraryExW(
            path.as_ptr(),
            null_mut(),
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
        )
    };
    if library.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `library` is a loaded module and the name is null-terminated.
    let symbol = unsafe { GetProcAddress(library, c"zinc_main".as_ptr().cast()) };
    let Some(symbol) = symbol else {
        return Err(std::io::Error::last_os_error());
    };
    // SAFETY: `zinc_main` is exported with the `ZincMain` signature by contract.
    Ok(unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, ZincMain>(symbol) })
}

/// Makes Defender scan the DLL before `LoadLibraryExW` does.
///
/// While the loader waits for a scan inside `LoadLibraryExW`, other threads
/// cannot start, load a DLL or create a window, so the window thread would be
/// stuck until the scan ends. Asking for an image mapping here gets the same
/// scan without holding the loader. Failures are left to `LoadLibraryExW`.
fn scan_outside_the_loader(path: &[u16]) {
    // SAFETY: `path` is null-terminated; the other pointers may be null.
    let file = unsafe {
        CreateFileW(
            path.as_ptr(),
            GENERIC_READ | GENERIC_EXECUTE,
            FILE_SHARE_READ | FILE_SHARE_DELETE,
            null(),
            OPEN_EXISTING,
            0,
            null_mut(),
        )
    };
    if file == INVALID_HANDLE_VALUE {
        return;
    }
    // SAFETY: `file` is an open handle; no attributes and no name are passed.
    let mapping =
        unsafe { CreateFileMappingW(file, null(), PAGE_EXECUTE_READ | SEC_IMAGE, 0, 0, null()) };
    if !mapping.is_null() {
        // SAFETY: `mapping` was just created and is closed once.
        unsafe { CloseHandle(mapping) };
    }
    // SAFETY: `file` was opened above and is closed once.
    unsafe { CloseHandle(file) };
}

fn report(error: &std::io::Error, to_stderr: bool) {
    let message = format!(
        "Zinc could not start. Install it again from the Zinc website; your library is not affected.\n\n{error}"
    );
    if to_stderr {
        eprintln!("{message}");
        return;
    }
    let message = wide(message);
    // SAFETY: both strings are null-terminated and outlive the call.
    unsafe {
        MessageBoxW(
            null_mut(),
            message.as_ptr(),
            w!("Zinc"),
            MB_ICONERROR | MB_SETFOREGROUND,
        )
    };
}

fn wide(text: impl Into<OsString>) -> Vec<u16> {
    text.into().encode_wide().chain([0]).collect()
}

fn window_thread(app_thread: u32) {
    let done = DONE.load(Ordering::Acquire);
    let start = Instant::now();
    let mut window: HWND = null_mut();
    loop {
        let elapsed = start.elapsed();
        if elapsed >= GIVE_UP {
            break;
        }
        let loading = !LOADED.load(Ordering::Acquire);
        if window.is_null()
            && (elapsed >= SHOW_IF_NO_PICTURE || (loading && elapsed >= SHOW_IF_LOADING))
        {
            // Zinc's own window is up and about to be drawn: do not cover it.
            if has_visible_window(app_thread) {
                return;
            }
            window = open_window();
            if window.is_null() {
                return;
            }
        }
        let next = if !window.is_null() {
            GIVE_UP
        } else if elapsed < SHOW_IF_LOADING {
            SHOW_IF_LOADING
        } else {
            SHOW_IF_NO_PICTURE
        };
        let timeout = next.saturating_sub(elapsed).as_micros().div_ceil(1000) as u32;
        // SAFETY: one valid event handle is passed, with a count of one.
        let woke = unsafe { MsgWaitForMultipleObjects(1, &done, 0, timeout, QS_ALLINPUT) };
        if woke == WAIT_OBJECT_0 {
            break;
        }
        pump_messages();
    }
    if !window.is_null() {
        // SAFETY: this thread created `window` and destroys it once.
        unsafe { DestroyWindow(window) };
    }
}

fn has_visible_window(thread: u32) -> bool {
    unsafe extern "system" fn visit(window: HWND, data: LPARAM) -> i32 {
        // SAFETY: `window` comes from the enumeration; this only reads its state.
        if unsafe { IsWindowVisible(window) } == 0 {
            return 1;
        }
        // SAFETY: `data` is the `bool` lent below, on this same thread.
        unsafe { *(data as *mut bool) = true };
        0
    }

    let mut found = false;
    // SAFETY: `visit` matches the callback type and `found` outlives the call.
    unsafe { EnumThreadWindows(thread, Some(visit), (&raw mut found) as LPARAM) };
    found
}

fn pump_messages() {
    let mut message = MSG::default();
    // SAFETY: `message` is a valid `MSG` owned by this frame.
    while unsafe { PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) } != 0 {
        // SAFETY: `message` was just filled by `PeekMessageW`.
        unsafe {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

fn open_window() -> HWND {
    if std::env::var_os("ZN_AUTOMATION").is_none() {
        // SAFETY: the id is a null-terminated string.
        unsafe { SetCurrentProcessExplicitAppUserModelID(w!("velopack.Zinc")) };
    }
    let hint = read_hint();
    COLORS.set(colors(hint.as_ref(), system_is_dark()));
    let (work_areas, primary, dpi) = monitors();
    let [x, y, width, height] = place(hint.as_ref(), &work_areas, primary, dpi);

    // SAFETY: a null name asks for the handle of the running exe.
    let instance = unsafe { GetModuleHandleW(null()) };
    // SAFETY: only reads system metrics.
    let (big, small) = unsafe { (GetSystemMetrics(SM_CXICON), GetSystemMetrics(SM_CXSMICON)) };
    let class = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(window_proc),
        hInstance: instance,
        // SAFETY: `IDC_APPSTARTING` is a system cursor.
        hCursor: unsafe { LoadCursorW(null_mut(), IDC_APPSTARTING) },
        hIcon: load_icon(big),
        hIconSm: load_icon(small),
        lpszClassName: w!("ZincStarter"),
        ..Default::default()
    };
    // SAFETY: `class` is fully initialised and its strings are static.
    if unsafe { RegisterClassExW(&class) } == 0 {
        return null_mut();
    }
    // SAFETY: the class is registered and the strings are static. The title
    // must not be "Zinc" or start with "Zinc ": other code looks for that.
    let window = unsafe {
        CreateWindowExW(
            WS_EX_APPWINDOW,
            class.lpszClassName,
            w!("Opening Zinc"),
            WS_POPUP,
            x,
            y,
            width,
            height,
            null_mut(),
            null_mut(),
            instance,
            null(),
        )
    };
    if window.is_null() {
        return window;
    }
    set_window_attribute(window, DWMWA_TRANSITIONS_FORCEDISABLED, 1);
    let fills_screen =
        hint.is_some_and(|hint| hint.maximized && hint.frame == [x, y, width, height]);
    if !fills_screen {
        set_window_attribute(window, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND);
    }
    // SAFETY: `window` is a live window of this thread.
    unsafe {
        ShowWindow(window, SW_SHOW);
        UpdateWindow(window);
    }
    window
}

/// Cosmetic, so failures (older Windows) are ignored.
fn set_window_attribute(window: HWND, attribute: i32, value: i32) {
    // SAFETY: both attributes used here take a 4-byte value.
    unsafe {
        DwmSetWindowAttribute(
            window,
            attribute as u32,
            (&raw const value).cast(),
            size_of::<i32>() as u32,
        )
    };
}

fn load_icon(size: i32) -> HICON {
    // SAFETY: loads an icon resource of the running exe; the caller owns it.
    unsafe { LoadImageW(GetModuleHandleW(null()), ICON_ID, IMAGE_ICON, size, size, 0) }
}

fn read_hint() -> Option<Hint> {
    let folder = std::env::var_os("ZN_CONFIG_DIR")
        .filter(|dir| !dir.to_string_lossy().trim().is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("APPDATA").map(|dir| Path::new(&dir).join("zotero-next-gpui"))
        })?;
    Hint::parse(&std::fs::read_to_string(folder.join(HINT_FILE)).ok()?)
}

fn system_is_dark() -> Option<bool> {
    let mut light = 0_u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: `light` is a 4-byte buffer, `size` says so, and only a DWORD is
    // accepted.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&raw mut light).cast(),
            &mut size,
        )
    };
    (status == 0).then_some(light == 0)
}

fn colors(hint: Option<&Hint>, system_dark: Option<bool>) -> (u32, u32) {
    let dark = match hint {
        Some(hint) => match system_dark {
            Some(dark) if hint.follows_system && dark != hint.dark => dark,
            _ => return (hint.background, hint.text),
        },
        None => system_dark.unwrap_or(false),
    };
    if dark {
        (0x1B1B19, 0xA8A8A2)
    } else {
        (0xFAFAF8, 0x5B5B57)
    }
}

/// Work areas of all monitors, the primary one, and its DPI.
fn monitors() -> (Vec<[i32; 4]>, [i32; 4], u32) {
    struct Found {
        areas: Vec<[i32; 4]>,
        primary: [i32; 4],
        dpi: u32,
    }

    unsafe extern "system" fn visit(monitor: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> i32 {
        // SAFETY: `data` is the `Found` that `monitors` lends to the
        // enumeration, which runs this callback on the same thread.
        let found = unsafe { &mut *(data as *mut Found) };
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: `info` is a `MONITORINFO` with its size set.
        if unsafe { GetMonitorInfoW(monitor, &mut info) } != 0 {
            let work = info.rcWork;
            let area = [
                work.left,
                work.top,
                work.right - work.left,
                work.bottom - work.top,
            ];
            found.areas.push(area);
            // MONITORINFOF_PRIMARY
            if info.dwFlags & 1 != 0 {
                found.primary = area;
                let (mut x, mut y) = (0, 0);
                // SAFETY: both out pointers are valid.
                if unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y) } == 0 {
                    found.dpi = x;
                }
            }
        }
        1
    }

    let mut found = Found {
        areas: Vec::new(),
        primary: [0, 0, 1280, 720],
        dpi: 96,
    };
    // SAFETY: `visit` matches the callback type and `found` outlives the call.
    unsafe { EnumDisplayMonitors(null_mut(), null(), Some(visit), (&raw mut found) as LPARAM) };
    (found.areas, found.primary, found.dpi)
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            paint(window);
            0
        }
        WM_CLOSE => {
            // SAFETY: `window` is the live window receiving this message.
            unsafe { ShowWindow(window, SW_HIDE) };
            0
        }
        // SAFETY: passes the system's own arguments through.
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}

/// `COLORREF` is 0x00BBGGRR.
fn colorref(rgb: u32) -> u32 {
    rgb.swap_bytes() >> 8
}

fn paint(window: HWND) {
    let mut paint = PAINTSTRUCT::default();
    let mut client = RECT::default();
    // SAFETY: called for `WM_PAINT` of `window`, paired with `EndPaint` below.
    let screen = unsafe { BeginPaint(window, &mut paint) };
    // SAFETY: `client` is a valid out pointer.
    unsafe { GetClientRect(window, &mut client) };
    // SAFETY: only reads the window's DPI.
    let dpi = unsafe { GetDpiForWindow(window) } as i32;
    let (background, text) = COLORS.get();

    // SAFETY: every GDI object is created here, restored out of the memory DC
    // and deleted once; `client` and the strings outlive the calls.
    unsafe {
        let memory = CreateCompatibleDC(screen);
        let bitmap = CreateCompatibleBitmap(screen, client.right, client.bottom);
        let old_bitmap = SelectObject(memory, bitmap);

        let brush = CreateSolidBrush(colorref(background));
        FillRect(memory, &client, brush);
        DeleteObject(brush);

        let size = 64 * dpi / 96;
        let top = (client.bottom - size) / 2;
        let icon = load_icon(size);
        if !icon.is_null() {
            let left = (client.right - size) / 2;
            DrawIconEx(
                memory,
                left,
                top,
                icon,
                size,
                size,
                0,
                null_mut(),
                DI_NORMAL,
            );
            DestroyIcon(icon);
        }

        let font = CreateFontW(
            -14 * dpi / 96,
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            u32::from(DEFAULT_CHARSET),
            0,
            0,
            u32::from(CLEARTYPE_QUALITY),
            0,
            w!("Segoe UI"),
        );
        let old_font = SelectObject(memory, font);
        SetBkMode(memory, TRANSPARENT as i32);
        SetTextColor(memory, colorref(text));
        let mut line = RECT {
            top: top + size + 16 * dpi / 96,
            ..client
        };
        DrawTextW(
            memory,
            w!("Opening Zinc…"),
            -1,
            &mut line,
            DT_CENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
        BitBlt(
            screen,
            0,
            0,
            client.right,
            client.bottom,
            memory,
            0,
            0,
            SRCCOPY,
        );

        SelectObject(memory, old_font);
        DeleteObject(font);
        SelectObject(memory, old_bitmap);
        DeleteObject(bitmap);
        DeleteDC(memory);
        EndPaint(window, &paint);
    }
}
