//! Bake the build-time release version (`ZN_RELEASE`) into `ZN_BUILD_VERSION` so packaged
//! binaries (including Velopack builds) carry their semver without editing `Cargo.toml`.

fn main() {
    println!("cargo:rerun-if-env-changed=ZN_RELEASE");
    if let Ok(raw) = std::env::var("ZN_RELEASE") {
        let trimmed = raw.trim().trim_start_matches('v');
        if !trimmed.is_empty() {
            println!("cargo:rustc-env=ZN_BUILD_VERSION={trimmed}");
        }
    }
}
