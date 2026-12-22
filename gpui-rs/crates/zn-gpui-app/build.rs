fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os == "windows" {
        println!("cargo:rerun-if-changed=resources/windows/zinc.rc");
        println!("cargo:rerun-if-changed=../../assets/icon.ico");
        embed_resource::compile_for(
            "resources/windows/zinc.rc",
            ["zinc-gpui"],
            embed_resource::NONE,
        )
        .manifest_optional()
        .unwrap();
    } else if target_os == "linux" {
        // Resolve sibling shared libraries (e.g. `libwebgpu_dawn.so` for ONNX Runtime WebGPU)
        // directly from the executable's directory inside AppImages, tarballs, and dev builds.
        println!("cargo:rustc-link-arg-bin=zinc-gpui=-Wl,-rpath,$ORIGIN");
    } else if target_os == "macos" {
        // Static Objective-C++ objects in `ort-sys` (CoreML) emit `@available(...)` ->
        // `___isPlatformVersionAtLeast`, which lives in Apple Clang's `libclang_rt.osx.a`.
        if let Ok(out) = std::process::Command::new("clang")
            .arg("-print-resource-dir")
            .output()
            && out.status.success()
        {
            let dir = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            let darwin_dir = format!("{}/lib/darwin", dir.trim());
            if std::path::Path::new(&darwin_dir)
                .join("libclang_rt.osx.a")
                .exists()
            {
                println!("cargo:rustc-link-search=native={darwin_dir}");
                println!("cargo:rustc-link-lib=static=clang_rt.osx");
            }
        }
    }
}
