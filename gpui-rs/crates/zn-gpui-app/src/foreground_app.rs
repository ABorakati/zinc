//! Which app the user is writing in, asked just before the citation picker takes the focus.

/// Id of the app in front, as `zn_cite_runtime::format_for_app` knows it: the program name on
/// Windows, the bundle id on macOS, the window class on X11. `None` when Zinc itself is in front,
/// and always on Wayland, where apps are not told about each other.
pub fn foreground_app() -> Option<String> {
    if std::env::var_os("ZN_AUTOMATION").is_some() || cfg!(test) {
        return None;
    }
    let id = zn_cite_runtime::normalize_app_id(&platform::foreground_app()?);
    (!id.is_empty() && !is_zinc(&id)).then_some(id)
}

fn is_zinc(id: &str) -> bool {
    matches!(id, "zinc" | "zinc-gpui" | "org.zinc.app")
}

#[cfg(target_os = "linux")]
mod platform {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{Atom, AtomEnum, ConnectionExt as _, Window};
    use x11rb::rust_connection::RustConnection;

    pub(super) fn foreground_app() -> Option<String> {
        let set = |var: &str| std::env::var_os(var).is_some_and(|v| !v.is_empty());
        // XWayland only knows about X11 apps, so its answer can name one that is not in front.
        if set("WAYLAND_DISPLAY") || !set("DISPLAY") {
            return None;
        }
        let (conn, screen) = RustConnection::connect(None).ok()?;
        let root = conn.setup().roots[screen].root;
        let active = conn
            .intern_atom(true, b"_NET_ACTIVE_WINDOW")
            .ok()?
            .reply()
            .ok()?
            .atom;
        let window = property(&conn, root, active, AtomEnum::WINDOW.into())?
            .first_chunk::<4>()
            .map(|id| u32::from_ne_bytes(*id))
            .filter(|id| *id != x11rb::NONE)?;
        let class = property(
            &conn,
            window,
            AtomEnum::WM_CLASS.into(),
            AtomEnum::STRING.into(),
        )?;
        super::class_name(&class)
    }

    fn property(conn: &RustConnection, window: Window, name: Atom, kind: Atom) -> Option<Vec<u8>> {
        let reply = conn
            .get_property(false, window, name, kind, 0, 256)
            .ok()?
            .reply()
            .ok()?;
        Some(reply.value)
    }
}

/// The class from an X11 `WM_CLASS` value: the instance name, then the class, each ended by NUL.
#[cfg(any(target_os = "linux", test))]
fn class_name(wm_class: &[u8]) -> Option<String> {
    wm_class
        .split(|b| *b == 0)
        .filter(|part| !part.is_empty())
        .nth(1)
        .map(|class| String::from_utf8_lossy(class).into_owned())
}

#[cfg(target_os = "macos")]
mod platform {
    use objc2_app_kit::NSWorkspace;

    pub(super) fn foreground_app() -> Option<String> {
        let app = NSWorkspace::sharedWorkspace().frontmostApplication()?;
        app.bundleIdentifier().map(|id| id.to_string())
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use std::ffi::c_void;

    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetForegroundWindow() -> *mut c_void;
        fn GetWindowThreadProcessId(hwnd: *mut c_void, process_id: *mut u32) -> u32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, process_id: u32) -> *mut c_void;
        fn QueryFullProcessImageNameW(
            process: *mut c_void,
            flags: u32,
            name: *mut u16,
            len: *mut u32,
        ) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    pub(super) fn foreground_app() -> Option<String> {
        let mut path = [0u16; 1024];
        let mut len = path.len() as u32;
        // SAFETY: the window and process handles are checked before use, `path` and `len` describe
        // one live buffer, and the process handle is closed once.
        let ok = unsafe {
            let window = GetForegroundWindow();
            let mut process_id = 0;
            if window.is_null() || GetWindowThreadProcessId(window, &mut process_id) == 0 {
                return None;
            }
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process_id);
            if process.is_null() {
                return None;
            }
            let ok = QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut len);
            CloseHandle(process);
            ok
        };
        if ok == 0 {
            return None;
        }
        let path = String::from_utf16_lossy(&path[..len as usize]);
        path.rsplit('\\').next().map(str::to_owned)
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
mod platform {
    pub(super) fn foreground_app() -> Option<String> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::class_name;

    #[test]
    fn x11_class_is_the_second_name() {
        assert_eq!(
            class_name(b"libreoffice\0libreoffice-writer\0").as_deref(),
            Some("libreoffice-writer")
        );
        assert_eq!(class_name(b"obsidian\0obsidian\0").as_deref(), Some("obsidian"));
        assert_eq!(class_name(b"only-one\0"), None);
        assert_eq!(class_name(b""), None);
    }
}
