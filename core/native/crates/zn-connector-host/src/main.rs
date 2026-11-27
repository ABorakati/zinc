//! Entry point of the standalone `zotero-next-host` binary (`connector-host/src/main.ts`).
//!
//! Chrome launches this process for `chrome.runtime.connectNative()`; stdin and stdout carry
//! 4-byte LE length-prefixed JSON native-messaging frames, so all logs go to stderr.

use std::io;

use zn_connector_host::host::{run_host, HostOptions};

fn main() {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let exit_code = match run_host(stdin.lock(), stdout, HostOptions::default()) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("[host] fatal: {e}");
            1
        }
    };
    std::process::exit(exit_code);
}
