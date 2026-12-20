#![allow(clippy::disallowed_methods, reason = "build scripts are exempt")]

use std::{env, fs, path::PathBuf};

/// Release builds that target Windows embed precompiled HLSL shaders.
///
/// On Windows they are compiled with `fxc.exe` when available. Otherwise (including
/// cross-compilation with `cargo-xwin`), `GPUI_SHADERS_BYTES` overrides the path or
/// Zinc falls back to the checked-in `src/prebuilt_shaders_bytes.rs`.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=GPUI_SHADERS_BYTES");

    let targets_windows = env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows");
    let debug_assertions = env::var_os("CARGO_CFG_DEBUG_ASSERTIONS").is_some();
    if !targets_windows || debug_assertions {
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let rust_binding_path = out_dir.join("shaders_bytes.rs");

    if let Ok(path) = env::var("GPUI_SHADERS_BYTES") {
        println!("cargo:rerun-if-changed={path}");
        fs::copy(&path, &rust_binding_path)
            .unwrap_or_else(|e| panic!("Failed to copy GPUI_SHADERS_BYTES ({path}): {e}"));
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let shader_path = manifest_dir.join("src/shaders.hlsl");
    let prebuilt_path = manifest_dir.join("src/prebuilt_shaders_bytes.rs");
    println!("cargo:rerun-if-changed={}", shader_path.display());
    println!("cargo:rerun-if-changed={}", prebuilt_path.display());

    #[cfg(windows)]
    if let Some(fxc_path) = shader_compilation::try_find_fxc_compiler() {
        shader_compilation::compile_shaders(&fxc_path, &shader_path, &out_dir, &rust_binding_path);
        return;
    }

    fs::copy(&prebuilt_path, &rust_binding_path)
        .expect("Failed to copy prebuilt_shaders_bytes.rs to OUT_DIR/shaders_bytes.rs");
}

#[cfg(windows)]
mod shader_compilation {
    use std::{
        fs,
        io::Write,
        path::{Path, PathBuf},
        process::{self, Command},
    };

    pub fn compile_shaders(
        fxc_path: &str,
        shader_path: &Path,
        out_dir: &Path,
        rust_binding_path: &Path,
    ) {
        let modules = [
            "quad",
            "opaque_quad",
            "shadow",
            "path_tile",
            "underline",
            "monochrome_sprite",
            "subpixel_sprite",
            "polychrome_sprite",
        ];

        if rust_binding_path.exists() {
            fs::remove_file(rust_binding_path)
                .expect("Failed to remove existing Rust binding file");
        }
        let out_dir_str = out_dir.to_str().unwrap();
        let shader_path_str = shader_path.to_str().unwrap();
        let rust_binding_str = rust_binding_path.to_str().unwrap();
        for module in modules {
            compile_shader_for_module(
                module,
                out_dir_str,
                fxc_path,
                shader_path_str,
                rust_binding_str,
            );
        }
    }

    /// Locate `binary` in the newest installed Windows SDK.
    pub fn find_latest_windows_sdk_binary(
        binary: &str,
    ) -> Result<Option<PathBuf>, Box<dyn std::error::Error>> {
        let key = windows_registry::LOCAL_MACHINE
            .open("SOFTWARE\\WOW6432Node\\Microsoft\\Microsoft SDKs\\Windows\\v10.0")?;

        let install_folder: String = key.get_string("InstallationFolder")?;
        let install_folder_bin = Path::new(&install_folder).join("bin");

        let mut versions: Vec<_> = std::fs::read_dir(&install_folder_bin)?
            .flatten()
            .filter(|entry| entry.path().is_dir())
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect();

        versions.sort_by_key(|s| {
            s.split('.')
                .filter_map(|p| p.parse().ok())
                .collect::<Vec<u32>>()
        });

        let arch = match std::env::consts::ARCH {
            "x86_64" => "x64",
            "aarch64" => "arm64",
            _ => Err(format!(
                "Unsupported architecture: {}",
                std::env::consts::ARCH
            ))?,
        };

        if let Some(highest_version) = versions.last() {
            let candidate = install_folder_bin
                .join(highest_version)
                .join(arch)
                .join(binary);
            if candidate.exists() {
                return Ok(Some(candidate));
            }
        }

        Ok(None)
    }

    /// Locate `fxc.exe` via `GPUI_FXC_PATH`, `where.exe`, or the Windows 10/11 SDK registry entry.
    pub fn try_find_fxc_compiler() -> Option<String> {
        if let Ok(path) = std::env::var("GPUI_FXC_PATH")
            && Path::new(&path).exists()
        {
            return Some(path);
        }

        if let Ok(output) = std::process::Command::new("where.exe")
            .arg("fxc.exe")
            .output()
            && output.status.success()
        {
            let first = String::from_utf8_lossy(&output.stdout)
                .lines()
                .next()
                .unwrap_or("")
                .trim()
                .to_string();
            if !first.is_empty() {
                return Some(first);
            }
        }

        if let Ok(Some(path)) = find_latest_windows_sdk_binary("fxc.exe") {
            return Some(path.to_string_lossy().into_owned());
        }

        None
    }

    fn compile_shader_for_module(
        module: &str,
        out_dir: &str,
        fxc_path: &str,
        shader_path: &str,
        rust_binding_path: &str,
    ) {
        let output_file = format!("{}/{}_vs.h", out_dir, module);
        let const_name = format!("{}_VERTEX_BYTES", module.to_uppercase());
        compile_shader_impl(
            fxc_path,
            &format!("{module}_vertex"),
            &output_file,
            &const_name,
            shader_path,
            "vs_4_1",
        );
        generate_rust_binding(&const_name, &output_file, rust_binding_path);

        let output_file = format!("{}/{}_ps.h", out_dir, module);
        let const_name = format!("{}_FRAGMENT_BYTES", module.to_uppercase());
        compile_shader_impl(
            fxc_path,
            &format!("{module}_fragment"),
            &output_file,
            &const_name,
            shader_path,
            "ps_4_1",
        );
        generate_rust_binding(&const_name, &output_file, rust_binding_path);
    }

    fn compile_shader_impl(
        fxc_path: &str,
        entry_point: &str,
        output_path: &str,
        var_name: &str,
        shader_path: &str,
        target: &str,
    ) {
        let output = Command::new(fxc_path)
            .args([
                "/T",
                target,
                "/E",
                entry_point,
                "/Fh",
                output_path,
                "/Vn",
                var_name,
                "/O3",
                shader_path,
            ])
            .output();

        match output {
            Ok(result) => {
                if result.status.success() {
                    return;
                }
                println!(
                    "cargo::error=Shader compilation failed for {}:\n{}",
                    entry_point,
                    String::from_utf8_lossy(&result.stderr)
                );
                process::exit(1);
            }
            Err(e) => {
                println!("cargo::error=Failed to run fxc for {}: {}", entry_point, e);
                process::exit(1);
            }
        }
    }

    fn generate_rust_binding(const_name: &str, head_file: &str, output_path: &str) {
        let header_content = fs::read_to_string(head_file).expect("Failed to read header file");
        let const_definition = {
            let global_var_start = header_content.find("const BYTE").unwrap();
            let global_var = &header_content[global_var_start..];
            let equal = global_var.find('=').unwrap();
            global_var[equal + 1..].trim()
        };
        let rust_binding = format!(
            "const {}: &[u8] = &{}\n",
            const_name,
            const_definition.replace('{', "[").replace('}', "]")
        );
        let mut options = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(output_path)
            .expect("Failed to open Rust binding file");
        options
            .write_all(rust_binding.as_bytes())
            .expect("Failed to write Rust binding file");
    }
}
