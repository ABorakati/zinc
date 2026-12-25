//! `zinc-cite-api` - Zinc's local HTTP API (with the document API the Word add-ins format through,
//! `POST /api/cite/document*`, and the word-processor server, `/connector/document/*`) on an empty
//! in-memory library, or a throwaway test library with `--db`, for tests and timings that need a
//! running Zinc without touching anyone's library.
//!
//!   cargo run --release --offline --manifest-path gpui-rs/Cargo.toml -p zn-bench \
//!     --bin zinc-cite-api -- [--port 0] [--db test-library.sqlite]
//!
//! Prints `listening on http://127.0.0.1:<port>` once it answers, then serves until it is killed.
//! Set `ZN_CITEPROC_WORKER` (or install the optional standalone `citeproc-js` worker) to run
//! `citeproc-js` parity timings; otherwise the built-in `citeproc-rs` engine is used.
//!
//! For timings (`word/sidebar/test/word-e2e-timing.test.ts`). The sidebar's correctness tests use
//! the ignored test `serve_for_word_sidebar_tests` in `zn-services`, which runs the app's full
//! services on a temp library.

use anyhow::{Result, bail};
use std::io::Write;
use zn_services::{ConnectorServerConfig, ConnectorServerHandle};

fn main() -> Result<()> {
    let mut port: u16 = 0;
    let mut db_path = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--port" => port = args.next().unwrap_or_default().parse()?,
            "--db" => db_path = args.next(),
            "-h" | "--help" => {
                println!("zinc-cite-api [--port N] [--db FILE]  (port 0 = any free port)");
                return Ok(());
            }
            other => bail!("unknown argument: {other}"),
        }
    }
    let server = ConnectorServerHandle::start(ConnectorServerConfig {
        port,
        fallback_ephemeral: false,
        retry_preferred: false,
        db_path,
    })?;
    println!("listening on http://127.0.0.1:{}", server.port());
    std::io::stdout().flush()?;
    loop {
        std::thread::park();
    }
}
