fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=resources/windows/zinc.rc");
        println!("cargo:rerun-if-changed=../../assets/icon.ico");
        embed_resource::compile_for(
            "resources/windows/zinc.rc",
            ["zinc-gpui"],
            embed_resource::NONE,
        )
        .manifest_optional()
        .unwrap();
    }
}
