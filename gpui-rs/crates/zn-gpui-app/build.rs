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
    }
}
