//! The mark AI Chat leaves in the environment of its assistant, read by the real program.
//!
//! The assistant can start Zinc in two ways: as the server a user added to it (`--mcp-stdio`),
//! which must not run, and through the `zinc` command (`--command-stdio`), which must ask.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::TcpListener;
use std::process::{Command, Output, Stdio};
use std::sync::mpsc::{Receiver, channel};

use serde_json::{Value, json};
use zn_engine_ctl::assistant_command::{ASK_PATH, ASSISTANT_ENV};
use zn_test_fixtures::TempLibraryFixture;

/// Stands in for Zinc's window: gives every question the same answer and passes it on.
fn window(allowed: bool) -> (u16, Receiver<Value>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
    let port = listener.local_addr().unwrap().port();
    let (tx, asked) = channel();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(&stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert!(line.starts_with(&format!("POST {ASK_PATH} ")), "{line}");
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let Some((name, value)) = line.trim().split_once(':') else {
                    break;
                };
                if name.eq_ignore_ascii_case("content-length") {
                    length = value.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let _ = tx.send(serde_json::from_slice(&body).unwrap());
            let answer = json!({ "allowed": allowed, "error": "The user said no." }).to_string();
            let _ = write!(
                &stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                answer.len()
            );
        }
    });
    (port, asked)
}

/// Starts Zinc as `mode`, lets it create a collection and then list the libraries.
fn run(library: &TempLibraryFixture, mode: &str, mark: Option<u16>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_zinc-gpui"));
    command
        .args([mode, library.db_path_str().unwrap()])
        .env("ZN_CONFIG_DIR", library.dir.join("config"))
        .env("ZN_DATA_DIR", library.dir.join("data"))
        .env("ZN_API_TOKEN", "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")
        .env_remove(ASSISTANT_ENV)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(port) = mark {
        command.env(ASSISTANT_ENV, port.to_string());
    }
    let mut child = command.spawn().expect("start Zinc");
    let mut stdin = child.stdin.take().unwrap();
    let call = |id: u32, name: &str, arguments: Value| {
        json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": { "name": name, "arguments": arguments } })
    };
    let hello = json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "test", "version": "1" } });
    for message in [
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": hello }),
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        call(2, "create_collection", json!({ "name": "Made by the assistant" })),
        call(3, "list_libraries", json!({})),
    ] {
        // A program that ended does not read on.
        let _ = writeln!(stdin, "{message}");
    }
    drop(stdin);
    child.wait_with_output().expect("Zinc ends")
}

fn answer(output: &Output, id: u32) -> Option<Value> {
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|answer| answer["id"] == id)
}

fn collections(library: &TempLibraryFixture) -> usize {
    use zn_base::traits::SqlBackend as _;
    library.open_db().unwrap().query_rows("SELECT key FROM collections", &[]).unwrap().len()
}

#[test]
fn the_added_server_ends_and_the_zinc_command_asks() {
    // (how it is started, marked, what the window would say) -> (questions, collections made)
    for (mode, marked, allowed, questions, made) in [
        ("--mcp-stdio", false, false, 0, 1),
        ("--mcp-stdio", true, true, 0, 0),
        ("--command-stdio", false, false, 0, 1),
        ("--command-stdio", true, true, 1, 1),
        ("--command-stdio", true, false, 1, 0),
    ] {
        let case = format!("{mode} marked={marked} allowed={allowed}");
        let library = TempLibraryFixture::empty("assistant-mark").unwrap();
        let (port, asked) = window(allowed);
        let output = run(&library, mode, marked.then_some(port));
        let errors = String::from_utf8_lossy(&output.stderr);

        assert_eq!(collections(&library), made, "{case}: {errors}");
        assert_eq!(asked.try_iter().count(), questions, "{case}");
        let runs = !(mode == "--mcp-stdio" && marked);
        assert_eq!(output.status.success(), runs, "{case}: {errors}");
        // Also after a "no", the command goes on with the next request.
        assert_eq!(answer(&output, 3).is_some_and(|a| a["result"].is_object()), runs, "{case}");
        if !runs {
            assert!(errors.contains("This assistant runs in AI Chat"), "{errors}");
            assert!(output.stdout.is_empty());
        }
        if questions == 1 && !allowed {
            let refused = answer(&output, 2).unwrap().to_string();
            assert!(refused.contains("Nothing was changed."), "{refused}");
        }
        let _ = std::fs::remove_dir_all(&library.dir);
    }
}
