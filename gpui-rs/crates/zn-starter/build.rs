fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os == "windows" {
        println!("cargo:rerun-if-changed=resources/zinc-starter.rc");
        println!("cargo:rerun-if-changed=../../assets/icon.ico");
        println!(
            "cargo:rerun-if-changed=../../third_party/gpui/resources/windows/gpui.manifest.xml"
        );
        // Without the manifest `zinc_app.dll` does not load (Common Controls 6).
        embed_resource::compile_for(
            "resources/zinc-starter.rc",
            ["zinc-starter"],
            embed_resource::NONE,
        )
        .manifest_required()
        .unwrap();
    }
}
