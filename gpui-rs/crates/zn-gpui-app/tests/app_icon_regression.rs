#![cfg(not(target_arch = "wasm32"))]

//! Cross-platform regression suite ensuring Zinc's application / taskbar / dock icons remain
//! intact across Windows, macOS, and Linux (assets, PE resources, GPUI window classes,
//! `WindowOptions`, Linux desktop integration, and packaging scripts).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn gpui_rs_dir() -> PathBuf {
    crate_dir()
        .parent()
        .and_then(Path::parent)
        .expect("zn-gpui-app should live under gpui-rs/crates/zn-gpui-app")
        .to_path_buf()
}

fn count_zinc_brand_pixels_rgba(pixels: &[u8]) -> (usize, usize, usize) {
    let mut opaque = 0usize;
    let mut red = 0usize;
    let mut white = 0usize;
    for chunk in pixels.chunks_exact(4) {
        let [r, g, b, a] = [chunk[0], chunk[1], chunk[2], chunk[3]];
        if a > 20 {
            opaque += 1;
            if r > 140 && g < 80 && b < 80 {
                red += 1;
            }
            if r > 220 && g > 220 && b > 220 {
                white += 1;
            }
        }
    }
    (opaque, red, white)
}

#[test]
fn icon_png_asset_is_valid_high_res_zinc_branding() {
    let png_path = gpui_rs_dir().join("assets").join("icon.png");
    let disk_bytes = std::fs::read(&png_path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", png_path.display()));
    assert_eq!(
        disk_bytes.as_slice(),
        zn_gpui_app::ZINC_ICON_PNG,
        "embedded ZINC_ICON_PNG must match gpui-rs/assets/icon.png"
    );

    let icon = zn_gpui_app::zinc_window_icon()
        .expect("zinc_window_icon() must decode embedded icon.png for X11/dock icon use");
    assert!(
        icon.width() >= 256 && icon.height() >= 256,
        "icon.png must be at least 256x256, got {}x{}",
        icon.width(),
        icon.height()
    );
    assert_eq!(icon.width(), icon.height(), "icon.png must be square");

    let (opaque, red, white) = count_zinc_brand_pixels_rgba(icon.as_raw());
    let total = (icon.width() * icon.height()) as usize;
    assert!(
        opaque > total / 2,
        "icon.png looks mostly transparent ({opaque}/{total} opaque)"
    );
    assert!(
        red > total / 4,
        "icon.png should contain Zinc's crimson background ({red}/{total} red pixels)"
    );
    assert!(
        white > total / 25,
        "icon.png should contain crisp white 'Zn' lettering ({white}/{total} white pixels)"
    );
}

#[test]
fn icon_ico_asset_complies_with_win32_spec_and_decodes_all_sizes() {
    let ico_path = gpui_rs_dir().join("assets").join("icon.ico");
    let bytes = std::fs::read(&ico_path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", ico_path.display()));
    assert!(bytes.len() >= 22, "icon.ico is truncated");

    let reserved = u16::from_le_bytes([bytes[0], bytes[1]]);
    let ico_type = u16::from_le_bytes([bytes[2], bytes[3]]);
    let count = u16::from_le_bytes([bytes[4], bytes[5]]) as usize;
    assert_eq!(reserved, 0, "ICO reserved field must be 0");
    assert_eq!(ico_type, 1, "ICO type must be 1 (icon)");
    assert!(count >= 6, "icon.ico must contain multiple DPI sizes");

    let mut seen_sizes = BTreeSet::new();
    for i in 0..count {
        let off = 6 + i * 16;
        let w = if bytes[off] == 0 {
            256usize
        } else {
            bytes[off] as usize
        };
        let h = if bytes[off + 1] == 0 {
            256usize
        } else {
            bytes[off + 1] as usize
        };
        let planes = u16::from_le_bytes([bytes[off + 4], bytes[off + 5]]);
        let bpp = u16::from_le_bytes([bytes[off + 6], bytes[off + 7]]);
        let img_size = u32::from_le_bytes([
            bytes[off + 8],
            bytes[off + 9],
            bytes[off + 10],
            bytes[off + 11],
        ]) as usize;
        let img_off = u32::from_le_bytes([
            bytes[off + 12],
            bytes[off + 13],
            bytes[off + 14],
            bytes[off + 15],
        ]) as usize;

        assert_eq!(w, h, "ICO entry #{i} must be square (got {w}x{h})");
        assert_eq!(planes, 1, "ICO entry #{i} ({w}x{h}) must have planes=1");
        assert_eq!(bpp, 32, "ICO entry #{i} ({w}x{h}) must be 32bpp RGBA");
        assert!(
            img_off + img_size <= bytes.len(),
            "ICO entry #{i} ({w}x{h}) extends past EOF"
        );
        let payload = &bytes[img_off..img_off + img_size];
        seen_sizes.insert(w);

        if w < 256 {
            // Microsoft's Win32 ICO spec expects uncompressed 32-bit BGRA BMP-DIB for < 256px
            // so Windows Explorer, XAML Taskbar, and shell extractors never reject sub-256 PNGs.
            assert!(
                payload.len() >= 40,
                "BMP-DIB entry {w}x{h} too short for BITMAPINFOHEADER"
            );
            let bi_size = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
            let bi_width = i32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]);
            let bi_height = i32::from_le_bytes([payload[8], payload[9], payload[10], payload[11]]);
            let bi_planes = u16::from_le_bytes([payload[12], payload[13]]);
            let bi_bpp = u16::from_le_bytes([payload[14], payload[15]]);
            let bi_comp = u32::from_le_bytes([payload[16], payload[17], payload[18], payload[19]]);

            assert_eq!(
                bi_size, 40,
                "ICO entry {w}x{h} must be uncompressed BMP-DIB (biSize=40), not PNG"
            );
            assert_eq!(bi_width as usize, w);
            assert_eq!(bi_height as usize, h * 2, "ICO DIB height must be 2*h (XOR+AND)");
            assert_eq!(bi_planes, 1);
            assert_eq!(bi_bpp, 32);
            assert_eq!(bi_comp, 0, "ICO DIB must be BI_RGB (uncompressed)");

            let xor_len = w * h * 4;
            let and_stride = ((w + 31) / 32) * 4;
            let and_len = and_stride * h;
            assert_eq!(
                payload.len(),
                40 + xor_len + and_len,
                "ICO DIB {w}x{h} payload size must match header + XOR + AND mask"
            );

            let xor_bgra = &payload[40..40 + xor_len];
            let mut red = 0usize;
            for px in xor_bgra.chunks_exact(4) {
                let [b, g, r, a] = [px[0], px[1], px[2], px[3]];
                if a > 20 && r > 140 && g < 80 && b < 80 {
                    red += 1;
                }
            }
            assert!(
                red > (w * h) / 5,
                "ICO entry {w}x{h} is missing Zinc red pixels ({red}/{})",
                w * h
            );
        } else {
            assert!(
                payload.starts_with(b"\x89PNG\r\n\x1a\n"),
                "256x256 ICO entry should be PNG-encoded"
            );
            let decoded = image::load_from_memory_with_format(payload, image::ImageFormat::Png)
                .expect("256x256 PNG entry in icon.ico must decode")
                .to_rgba8();
            assert_eq!((decoded.width(), decoded.height()), (256, 256));
            let (_, red, _) = count_zinc_brand_pixels_rgba(decoded.as_raw());
            assert!(
                red > (256 * 256) / 4,
                "256x256 ICO entry should contain Zinc red pixels"
            );
        }
    }

    for required in [16usize, 20, 24, 32, 40, 48, 64, 96, 128, 256] {
        assert!(
            seen_sizes.contains(&required),
            "gpui-rs/assets/icon.ico missing required Windows DPI size {required}x{required}"
        );
    }
}

#[test]
fn windows_rc_and_build_script_embed_icon_resource_id_1() {
    let rc_path = crate_dir()
        .join("resources")
        .join("windows")
        .join("zinc.rc");
    let rc_text = std::fs::read_to_string(&rc_path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", rc_path.display()));
    let icon_line = rc_text
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with("1 ICON "))
        .expect("resources/windows/zinc.rc must declare resource ID `1 ICON \"...\"`");
    let rel_icon = icon_line
        .trim_start_matches("1 ICON ")
        .trim()
        .trim_matches('"');
    let resolved = rc_path
        .parent()
        .unwrap()
        .join(rel_icon)
        .canonicalize()
        .unwrap_or_else(|e| panic!("zinc.rc icon path `{rel_icon}` does not resolve: {e}"));
    let expected = gpui_rs_dir()
        .join("assets")
        .join("icon.ico")
        .canonicalize()
        .unwrap();
    assert_eq!(
        resolved, expected,
        "zinc.rc must point directly to gpui-rs/assets/icon.ico"
    );

    let build_rs = std::fs::read_to_string(crate_dir().join("build.rs"))
        .expect("zn-gpui-app/build.rs must exist");
    assert!(
        build_rs.contains("resources/windows/zinc.rc")
            && build_rs.contains("\"zinc-gpui\"")
            && build_rs.contains("cargo:rerun-if-changed=../../assets/icon.ico"),
        "zn-gpui-app/build.rs must embed resources/windows/zinc.rc into zinc-gpui and track assets/icon.ico"
    );
}

#[test]
fn all_window_options_set_app_id_and_icon_and_gpui_windows_uses_wndclassexw() {
    for rel in ["src/desktop.rs", "src/app.rs"] {
        let path = crate_dir().join(rel);
        let src = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));

        let mut search_from = 0usize;
        let mut found = 0usize;
        while let Some(rel_idx) = src[search_from..].find("WindowOptions {") {
            let start = search_from + rel_idx;
            let mut depth = 0usize;
            let mut end = start;
            for (offset, ch) in src[start..].char_indices() {
                match ch {
                    '{' => depth += 1,
                    '}' => {
                        depth -= 1;
                        if depth == 0 {
                            end = start + offset + 1;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let block = &src[start..end];
            found += 1;
            assert!(
                block.contains(&format!(
                    "app_id: Some(\"{}\"",
                    zn_gpui_app::linux_desktop::APP_ID
                )),
                "{rel}: WindowOptions literal #{found} is missing app_id: Some(\"{}\"):\n{block}",
                zn_gpui_app::linux_desktop::APP_ID
            );
            assert!(
                block.contains("icon:") && block.contains("zinc_window_icon()"),
                "{rel}: WindowOptions literal #{found} is missing icon: ...zinc_window_icon():\n{block}"
            );
            search_from = end.max(start + 1);
        }
        assert!(
            found > 0,
            "{rel} should contain at least one WindowOptions literal"
        );
    }

    // Ensure vendored gpui_windows keeps WNDCLASSEXW + hIconSm + WM_SETICON before show so
    // Windows 11's taskbar receives both big and small icons on HSHELL_WINDOWCREATED.
    let gpui_win_rs = std::fs::read_to_string(
        gpui_rs_dir()
            .join("third_party")
            .join("gpui_windows")
            .join("src")
            .join("window.rs"),
    )
    .expect("vendored gpui_windows/src/window.rs must exist");
    assert!(
        gpui_win_rs.contains("WNDCLASSEXW")
            && gpui_win_rs.contains("RegisterClassExW")
            && gpui_win_rs.contains("hIconSm:"),
        "gpui_windows/src/window.rs must register WNDCLASSEXW with hIconSm"
    );
}

#[test]
fn linux_desktop_integration_writes_valid_png_and_matching_wm_class() {
    let tmp = std::env::temp_dir().join(format!(
        "zinc-icon-regression-linux-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&tmp);
    let data_home = tmp.join("share");
    let fake_exe = tmp.join("zinc-gpui");
    let fake_sys_desktop = tmp.join("nonexistent-system.desktop");

    let outcome = zn_gpui_app::linux_desktop::ensure_desktop_integration_in(
        &data_home,
        &fake_exe,
        false,
        &fake_sys_desktop,
        zn_gpui_app::ZINC_ICON_PNG,
    )
    .expect("ensure_desktop_integration_in should succeed");

    assert!(outcome.icon_written && outcome.desktop_written);
    let written_png = std::fs::read(&outcome.icon_path).expect("hicolor PNG must exist");
    assert_eq!(written_png.as_slice(), zn_gpui_app::ZINC_ICON_PNG);

    let desktop = std::fs::read_to_string(&outcome.desktop_path).expect(".desktop must exist");
    assert!(desktop.contains(&format!(
        "StartupWMClass={}",
        zn_gpui_app::linux_desktop::APP_ID
    )));
    assert!(desktop.contains(&format!("Icon={}", outcome.icon_path.display())));

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn packaging_scripts_preserve_cross_platform_icon_wiring() {
    let scripts_dir = gpui_rs_dir().join("scripts");

    let win_vpk = std::fs::read_to_string(scripts_dir.join("package-velopack.ps1"))
        .expect("package-velopack.ps1 must exist");
    assert!(
        win_vpk.contains("assets\\icon.ico")
            && win_vpk.contains("\"--icon\", $IconPath")
            && win_vpk.contains("Assert-WindowsIcoFormat")
            && win_vpk.contains("Assert-PeHasEmbeddedIcon"),
        "package-velopack.ps1 must pass --icon and verify ICO format + PE RT_GROUP_ICON #1"
    );

    let unix_vpk = std::fs::read_to_string(scripts_dir.join("package-velopack-unix.sh"))
        .expect("package-velopack-unix.sh must exist");
    assert!(
        unix_vpk.contains("<key>CFBundleIconFile</key>")
            && unix_vpk.contains("<string>Zinc</string>")
            && unix_vpk.contains("verify_macos_app_icon")
            && unix_vpk.contains("StartupWMClass=org.zinc.app")
            && unix_vpk.contains("Icon=org.zinc.app")
            && unix_vpk.contains("usr/share/icons/hicolor/256x256/apps/org.zinc.app.png"),
        "package-velopack-unix.sh must wire and verify macOS .icns and Linux AppDir desktop/PNG icons"
    );

    let mac_standalone = std::fs::read_to_string(scripts_dir.join("package-macos.sh"))
        .expect("package-macos.sh must exist");
    assert!(
        mac_standalone.contains("<key>CFBundleIconFile</key>")
            && mac_standalone.contains("Zinc.icns"),
        "package-macos.sh must generate Zinc.icns and declare CFBundleIconFile"
    );

    let linux_standalone = std::fs::read_to_string(scripts_dir.join("package-linux.sh"))
        .expect("package-linux.sh must exist");
    assert!(
        linux_standalone.contains("StartupWMClass=org.zinc.app")
            && linux_standalone.contains("Icon=org.zinc.app")
            && linux_standalone.contains("org.zinc.app.png"),
        "package-linux.sh must bundle org.zinc.app.desktop and org.zinc.app.png"
    );

    // Windows 11's LPAC XAML taskbar cannot read shortcut icons under raw %LOCALAPPDATA%\Zinc;
    // zinc-installer-helper.ps1 must mirror vendor\icon.ico into %LOCALAPPDATA%\Programs\Zinc\icon.ico
    // and point Start Menu Zinc.lnk there (cleaning it up on PreUninstall).
    let win_helper = std::fs::read_to_string(
        gpui_rs_dir()
            .join("packaging")
            .join("nsis")
            .join("zinc-installer-helper.ps1"),
    )
    .expect("zinc-installer-helper.ps1 must exist");
    assert!(
        win_helper.contains("Sync-WindowsShortcutIcon")
            && win_helper.contains("Programs\\Zinc")
            && win_helper.contains("Start Menu\\Programs\\Zinc.lnk")
            && win_helper.contains("SHChangeNotify")
            && win_helper.contains("Remove-WindowsShortcutIcon"),
        "zinc-installer-helper.ps1 must mirror icon.ico to Programs\\Zinc\\icon.ico for Windows 11 LPAC taskbar and clean it up on uninstall"
    );
}

#[cfg(target_os = "windows")]
mod windows_native_icon_tests {
    use super::*;
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};

    const LOAD_LIBRARY_AS_DATAFILE: u32 = 0x0002;
    const IMAGE_ICON: u32 = 1;
    const LR_LOADFROMFILE: u32 = 0x0010;
    const RT_ICON: usize = 3;
    const RT_GROUP_ICON: usize = 14;
    const BI_RGB: u32 = 0;
    const DIB_RGB_COLORS: u32 = 0;

    #[repr(C)]
    #[derive(Default)]
    struct IconInfo {
        f_icon: i32,
        x_hotspot: u32,
        y_hotspot: u32,
        hbm_mask: *mut c_void,
        hbm_color: *mut c_void,
    }

    #[repr(C)]
    #[derive(Default)]
    struct BitmapInfoHeader {
        bi_size: u32,
        bi_width: i32,
        bi_height: i32,
        bi_planes: u16,
        bi_bit_count: u16,
        bi_compression: u32,
        bi_size_image: u32,
        bi_x_pels_per_meter: i32,
        bi_y_pels_per_meter: i32,
        bi_clr_used: u32,
        bi_clr_important: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryExW(file: *const u16, hfile: *mut c_void, flags: u32) -> *mut c_void;
        fn FreeLibrary(module: *mut c_void) -> i32;
        fn FindResourceW(module: *mut c_void, name: *const u16, res_type: *const u16) -> *mut c_void;
        fn LoadResource(module: *mut c_void, res_info: *mut c_void) -> *mut c_void;
        fn LockResource(res_data: *mut c_void) -> *const u8;
        fn SizeofResource(module: *mut c_void, res_info: *mut c_void) -> u32;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn LoadImageW(
            hinst: *mut c_void,
            name: *const u16,
            img_type: u32,
            cx: i32,
            cy: i32,
            fu_load: u32,
        ) -> *mut c_void;
        fn DestroyIcon(hicon: *mut c_void) -> i32;
        fn GetIconInfo(hicon: *mut c_void, info: *mut IconInfo) -> i32;
        fn GetDC(hwnd: *mut c_void) -> *mut c_void;
        fn ReleaseDC(hwnd: *mut c_void, hdc: *mut c_void) -> i32;
    }

    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn GetDIBits(
            hdc: *mut c_void,
            hbm: *mut c_void,
            start: u32,
            lines: u32,
            bits: *mut u8,
            bmi: *mut BitmapInfoHeader,
            usage: u32,
        ) -> i32;
        fn DeleteObject(obj: *mut c_void) -> i32;
    }

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn GetCurrentProcessExplicitAppUserModelID(app_id: *mut *mut u16) -> i32;
    }

    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoTaskMemFree(pv: *mut c_void);
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    unsafe fn assert_hicon_has_zinc_red_pixels(label: &str, hicon: *mut c_void, expected_sz: i32) {
        assert!(!hicon.is_null(), "{label}: LoadImageW returned NULL HICON");
        let mut info = IconInfo::default();
        assert_ne!(
            unsafe { GetIconInfo(hicon, &mut info) },
            0,
            "{label}: GetIconInfo failed"
        );
        assert!(
            !info.hbm_color.is_null(),
            "{label}: HICON has no color bitmap"
        );

        let mut bmi = BitmapInfoHeader {
            bi_size: std::mem::size_of::<BitmapInfoHeader>() as u32,
            bi_width: expected_sz,
            bi_height: -expected_sz, // top-down
            bi_planes: 1,
            bi_bit_count: 32,
            bi_compression: BI_RGB,
            ..Default::default()
        };
        let mut bgra = vec![0u8; (expected_sz * expected_sz * 4) as usize];
        let hdc = unsafe { GetDC(null_mut()) };
        let lines = unsafe {
            GetDIBits(
                hdc,
                info.hbm_color,
                0,
                expected_sz as u32,
                bgra.as_mut_ptr(),
                &mut bmi,
                DIB_RGB_COLORS,
            )
        };
        unsafe {
            ReleaseDC(null_mut(), hdc);
            if !info.hbm_color.is_null() {
                DeleteObject(info.hbm_color);
            }
            if !info.hbm_mask.is_null() {
                DeleteObject(info.hbm_mask);
            }
        }
        assert_eq!(lines, expected_sz, "{label}: GetDIBits failed");

        let mut red = 0usize;
        for px in bgra.chunks_exact(4) {
            let [b, g, r, a] = [px[0], px[1], px[2], px[3]];
            if a > 20 && r > 140 && g < 80 && b < 80 {
                red += 1;
            }
        }
        assert!(
            red > ((expected_sz * expected_sz) as usize) / 5,
            "{label}: rendered {expected_sz}x{expected_sz} HICON lacks Zinc red pixels (red={red})"
        );
    }

    #[test]
    fn windows_compiled_binary_embeds_valid_bmp_dib_pe_icon_and_loads_via_win32() {
        let exe_path = PathBuf::from(env!("CARGO_BIN_EXE_zinc-gpui"));
        assert!(
            exe_path.is_file(),
            "compiled zinc-gpui.exe not found at {}",
            exe_path.display()
        );
        let wide_exe = wide(&exe_path.to_string_lossy());

        unsafe {
            let module = LoadLibraryExW(wide_exe.as_ptr(), null_mut(), LOAD_LIBRARY_AS_DATAFILE);
            assert!(
                !module.is_null(),
                "LoadLibraryExW failed on {}",
                exe_path.display()
            );

            // 1. Inspect embedded RT_GROUP_ICON #1 and verify every <256px RT_ICON is BMP-DIB.
            let group_res = FindResourceW(module, 1usize as *const u16, RT_GROUP_ICON as *const u16);
            assert!(
                !group_res.is_null(),
                "compiled {} is missing embedded RT_GROUP_ICON #1 (embed_resource regression)",
                exe_path.display()
            );
            let group_len = SizeofResource(module, group_res) as usize;
            let group_ptr = LockResource(LoadResource(module, group_res));
            assert!(!group_ptr.is_null() && group_len >= 6);
            let group = std::slice::from_raw_parts(group_ptr, group_len);
            let entry_count = u16::from_le_bytes([group[4], group[5]]) as usize;
            assert!(
                entry_count >= 6,
                "RT_GROUP_ICON #1 must embed multiple sizes, found {entry_count}"
            );

            let mut embedded_sizes = BTreeSet::new();
            for i in 0..entry_count {
                let off = 6 + i * 14;
                let w = if group[off] == 0 {
                    256usize
                } else {
                    group[off] as usize
                };
                let icon_id = u16::from_le_bytes([group[off + 12], group[off + 13]]) as usize;
                embedded_sizes.insert(w);

                let icon_res = FindResourceW(module, icon_id as *const u16, RT_ICON as *const u16);
                assert!(
                    !icon_res.is_null(),
                    "RT_GROUP_ICON #1 references missing RT_ICON #{icon_id}"
                );
                let icon_ptr = LockResource(LoadResource(module, icon_res));
                let magic = std::slice::from_raw_parts(icon_ptr, 4);
                if w < 256 {
                    assert_eq!(
                        magic,
                        &[0x28, 0x00, 0x00, 0x00],
                        "embedded RT_ICON #{icon_id} ({w}x{w}) in zinc-gpui.exe must be BMP-DIB"
                    );
                } else {
                    assert_eq!(magic, b"\x89PNG");
                }
            }
            for req in [16usize, 24, 32, 48, 64, 256] {
                assert!(
                    embedded_sizes.contains(&req),
                    "compiled zinc-gpui.exe RT_GROUP_ICON #1 missing {req}x{req}"
                );
            }

            // 2. Verify Win32 LoadImageW loads crisp Zinc pixels from the compiled EXE at every DPI size.
            for sz in [16, 24, 32, 48, 64] {
                let hicon = LoadImageW(module, 1usize as *const u16, IMAGE_ICON, sz, sz, 0);
                assert_hicon_has_zinc_red_pixels(
                    &format!("PE zinc-gpui.exe id=1 {sz}x{sz}"),
                    hicon,
                    sz,
                );
                DestroyIcon(hicon);
            }

            FreeLibrary(module);

            // 3. Verify LoadImageW(LR_LOADFROMFILE) on gpui-rs/assets/icon.ico at standard sizes.
            let ico_path = gpui_rs_dir().join("assets").join("icon.ico");
            let wide_ico = wide(&ico_path.to_string_lossy());
            for sz in [16, 32, 48] {
                let hicon = LoadImageW(
                    null_mut(),
                    wide_ico.as_ptr(),
                    IMAGE_ICON,
                    sz,
                    sz,
                    LR_LOADFROMFILE,
                );
                assert_hicon_has_zinc_red_pixels(
                    &format!("file assets/icon.ico {sz}x{sz}"),
                    hicon,
                    sz,
                );
                DestroyIcon(hicon);
            }

            // 4. Verify process AppUserModelID binding round-trips cleanly to match Velopack's Zinc.lnk.
            zn_gpui_app::win_native::set_process_app_user_model_id(
                zn_gpui_app::win_native::VELOPACK_AUMID,
            );
            let mut out_ptr: *mut u16 = null_mut();
            let hr = GetCurrentProcessExplicitAppUserModelID(&mut out_ptr);
            assert_eq!(hr, 0, "GetCurrentProcessExplicitAppUserModelID failed: {hr:#x}");
            assert!(!out_ptr.is_null());
            let mut len = 0usize;
            while *out_ptr.add(len) != 0 {
                len += 1;
            }
            let actual = String::from_utf16_lossy(std::slice::from_raw_parts(out_ptr, len));
            CoTaskMemFree(out_ptr as *mut c_void);
            assert_eq!(
                actual,
                zn_gpui_app::win_native::VELOPACK_AUMID,
                "Windows process AppUserModelID must match Velopack Start Menu shortcut"
            );
            let _ = null::<u16>();
        }
    }
}
