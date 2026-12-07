//! `zinc-cite-api` - Zinc's local HTTP API (with the document API the Word add-ins format through,
//! `POST /api/cite/document*`) on an empty in-memory library, for tests and timings that need a
//! running Zinc without touching anyone's library.
//!
//!   cargo run --release --offline --manifest-path gpui-rs/Cargo.toml -p zn-bench \
//!     --features zn-cite-runtime/v8 --bin zinc-cite-api -- [--port 0]
//!
//! Prints `listening on http://127.0.0.1:<port>` once it answers, then serves until it is killed.
//! Build it with the `zn-cite-runtime/v8` feature to run citeproc-js on V8 as the app does
//! (without it, citeproc-js runs on the slower QuickJS).
//!
//! For timings (`word/sidebar/test/word-e2e-timing.test.ts`). The sidebar's correctness tests use
//! the ignored test `serve_for_word_sidebar_tests` in `zn-ui-tests`, which runs the app's full
//! services on a temp library (citeproc-js on QuickJS there, so not for timings).

use anyhow::{Result, bail};
use std::io::Write;
use zn_services::{ConnectorServerConfig, ConnectorServerHandle};

fn main() -> Result<()> {
    let mut port: u16 = 0;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--port" => port = args.next().unwrap_or_default().parse()?,
            "-h" | "--help" => {
                println!("zinc-cite-api [--port N]  (0 = any free port)");
                return Ok(());
            }
            other => bail!("unknown argument: {other}"),
        }
    }
    let server = ConnectorServerHandle::start(ConnectorServerConfig {
        port,
        fallback_ephemeral: false,
        retry_preferred: false,
        db_path: None,
    })?;
    println!("listening on http://127.0.0.1:{}", server.port());
    std::io::stdout().flush()?;
    loop {
        std::thread::park();
    }
}
