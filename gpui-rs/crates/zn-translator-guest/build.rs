use std::env;
use std::error::Error;
use std::fs;
use std::path::Path;

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo:rerun-if-changed=src/prelude.js");
    let src = fs::read_to_string("src/prelude.js")?;
    let snapshot = lumen::compile_snapshot(&src).map_err(std::io::Error::other)?;
    let out_dir = env::var_os("OUT_DIR").ok_or_else(|| std::io::Error::other("OUT_DIR not set"))?;
    let out_path = Path::new(&out_dir).join("prelude.snap");
    fs::write(&out_path, &snapshot)?;
    Ok(())
}
