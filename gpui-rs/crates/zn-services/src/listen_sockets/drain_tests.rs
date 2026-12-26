//! Servers handing their sockets to the next process without losing a client.

use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};

use zn_connector::connector::session::SessionManager;

use zn_engine_ctl::listen_sockets::ListenSockets;
use crate::connector_server::{ConnectorServerConfig, ConnectorServerHandle, UiSelectionState};
use crate::word_processor_server::{WordProcessorServerConfig, WordProcessorServerHandle};

fn offered_port() -> u16 {
    let socket = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = socket.local_addr().expect("address").port();
    offer(socket);
    port
}

fn offer(socket: TcpListener) {
    let mut sockets = ListenSockets::default();
    sockets.push(socket);
    sockets.offer();
}

fn http_server(port: u16, ui: &Arc<UiSelectionState>) -> ConnectorServerHandle {
    ConnectorServerHandle::start_with_shared(
        ConnectorServerConfig {
            port,
            fallback_ephemeral: false,
            retry_preferred: false,
            db_path: None,
        },
        Arc::default(),
        Arc::clone(ui),
        Arc::new(SessionManager::new()),
    )
    .expect("server on the offered socket")
}

fn connect(port: u16) -> TcpStream {
    let stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .expect("timeout");
    stream
}

fn answer(mut stream: TcpStream) -> String {
    let mut out = String::new();
    stream.read_to_string(&mut out).expect("an answer");
    out
}

const PING: &[u8] =
    b"GET /connector/ping HTTP/1.1\r\nHost: 127.0.0.1\r\nAccept: application/json\r\nConnection: close\r\n\r\n";

#[test]
fn a_client_that_connects_during_shutdown_is_served_by_the_next_engine() {
    let ui = Arc::new(UiSelectionState::new());
    let port = offered_port();
    let mut first = http_server(port, &ui);
    let mut client = connect(port);
    client.write_all(PING).expect("send");
    assert!(answer(client).starts_with("HTTP/1.1 200"));

    let socket = first.begin_drain(true).expect("the port's socket");
    first.finish_drain();
    socket.set_nonblocking(true).expect("do not wait");
    assert_eq!(
        socket.accept().expect_err("no stray connection").kind(),
        ErrorKind::WouldBlock,
        "systemd would start an engine for it"
    );
    let mut late = connect(port);
    late.write_all(PING).expect("send");

    drop(first);
    offer(socket);
    let mut second = http_server(port, &ui);
    assert!(answer(late).starts_with("HTTP/1.1 200"));
    second.stop();
}

#[test]
fn a_request_in_progress_is_finished_before_the_server_ends() {
    let ui = Arc::new(UiSelectionState::new());
    let mut server = http_server(offered_port(), &ui);
    let mut client = connect(server.port());
    let body = format!(r#"{{"kind":"library","pad":"{}"}}"#, "x".repeat(4000));
    let (sent, rest) = body.split_at(2000);
    write!(
        client,
        "POST /api/ui/selection HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\n\
         Authorization: Bearer {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sent}",
        ui.access_token(),
        body.len()
    )
    .expect("send half");
    // The server has the request once it counts as busy.
    while ui.activity().idle_for() > Duration::ZERO {
        std::thread::sleep(Duration::from_millis(1));
    }

    server.begin_drain(false);
    let ending = std::thread::spawn(move || server.finish_drain());
    std::thread::sleep(Duration::from_millis(400));
    assert!(!ending.is_finished(), "waits for the rest of the request");
    client.write_all(rest.as_bytes()).expect("send the rest");
    let answer = answer(client);
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    ending.join().expect("server ended");
}

#[test]
fn clients_that_connect_at_any_moment_and_ask_slowly_are_all_answered() {
    let ui = Arc::new(UiSelectionState::new());
    let port = offered_port();
    let mut first = http_server(port, &ui);
    let clients = std::thread::spawn(move || {
        let ask = move || {
            let mut client = connect(port);
            let (start, rest) = PING.split_at(20);
            std::thread::sleep(Duration::from_millis(300));
            client.write_all(start).expect("send the start");
            std::thread::sleep(Duration::from_millis(300));
            client.write_all(rest).expect("send the rest");
            answer(client)
        };
        let clients = Vec::from_iter((0..60).map(|_| {
            std::thread::sleep(Duration::from_millis(1));
            std::thread::spawn(ask)
        }));
        clients
            .into_iter()
            .map(|client| client.join().unwrap_or_else(|_| "no answer".to_owned()))
            .filter(|answer| !answer.starts_with("HTTP/1.1 200"))
            .collect::<Vec<_>>()
    });

    std::thread::sleep(Duration::from_millis(30));
    let socket = first.begin_drain(true).expect("the port's socket");
    first.finish_drain();
    drop(first);
    offer(socket);
    let mut second = http_server(port, &ui);
    let lost = clients.join().expect("clients");
    assert!(lost.is_empty(), "{} clients lost: {lost:?}", lost.len());
    second.stop();
}

#[test]
fn a_client_that_never_asks_does_not_keep_the_server_running() {
    let ui = Arc::new(UiSelectionState::new());
    let mut server = http_server(offered_port(), &ui);
    let client = connect(server.port());
    let started = Instant::now();
    server.begin_drain(false);
    server.finish_drain();
    assert!(started.elapsed() < Duration::from_secs(15));
    drop(client);
}

#[test]
fn an_open_word_processor_connection_is_served_to_its_end() {
    let ui = Arc::new(UiSelectionState::new());
    let port = offered_port();
    let mut server = WordProcessorServerHandle::start_with_shared(
        WordProcessorServerConfig {
            port,
            fallback_ephemeral: false,
            retry_preferred: false,
            db_path: None,
        },
        Arc::clone(&ui),
    )
    .expect("server on the offered socket");
    let mut client = connect(port);
    while ui.activity().idle_for() > Duration::ZERO {
        std::thread::sleep(Duration::from_millis(1));
    }
    let ending = std::thread::spawn(move || server.finish_drain(Duration::from_secs(20)));
    std::thread::sleep(Duration::from_millis(200));

    let command = br#"{"command":"refresh","templateVersion":1}"#;
    client.write_all(&0u32.to_be_bytes()).expect("send");
    client
        .write_all(&(command.len() as u32).to_be_bytes())
        .expect("send");
    client.write_all(command).expect("send");
    let mut header = [0u8; 8];
    client.read_exact(&mut header).expect("the engine's first call");
    assert_eq!(header[..4], 1u32.to_be_bytes());
    assert!(!ending.is_finished());
    drop(client);
    let socket = ending.join().expect("server ended").expect("socket kept");
    assert_eq!(socket.local_addr().expect("address").port(), port);
}

#[test]
fn a_word_processor_that_says_nothing_does_not_keep_the_server_running() {
    let ui = Arc::new(UiSelectionState::new());
    let mut server = WordProcessorServerHandle::start_with_shared(
        WordProcessorServerConfig {
            port: offered_port(),
            fallback_ephemeral: false,
            retry_preferred: false,
            db_path: None,
        },
        Arc::clone(&ui),
    )
    .expect("server on the offered socket");
    let client = connect(server.port());
    while ui.activity().idle_for() > Duration::ZERO {
        std::thread::sleep(Duration::from_millis(1));
    }
    let started = Instant::now();
    server.finish_drain(Duration::from_millis(200));
    assert!(started.elapsed() < Duration::from_secs(10));
    drop(client);
}

/// How often the thread went to sleep so far.
#[cfg(target_os = "linux")]
fn sleeps_of(thread_name: &str) -> u64 {
    std::fs::read_dir("/proc/self/task")
        .expect("threads")
        .filter_map(|task| std::fs::read_to_string(task.ok()?.path().join("status")).ok())
        .find(|status| status.lines().next() == Some(&format!("Name:\t{thread_name}")))
        .and_then(|status| {
            let line = status.lines().find(|l| l.starts_with("voluntary_ctxt_switches"))?;
            line.split_whitespace().last()?.parse().ok()
        })
        .expect("the thread's status")
}

#[cfg(target_os = "linux")]
#[test]
fn the_word_processor_port_does_not_keep_the_computer_awake() {
    let ui = Arc::new(UiSelectionState::new());
    let mut server = WordProcessorServerHandle::start_with_shared(
        WordProcessorServerConfig {
            port: offered_port(),
            fallback_ephemeral: false,
            retry_preferred: false,
            db_path: None,
        },
        Arc::clone(&ui),
    )
    .expect("server on the offered socket");
    let port = server.port();
    // Once a client has been served, the thread is past its start.
    let client = connect(port);
    while ui.activity().idle_for() > Duration::ZERO {
        std::thread::sleep(Duration::from_millis(1));
    }
    drop(client);
    std::thread::sleep(Duration::from_millis(500));

    let thread = format!("zn-wp-tcp-{port}");
    let before = sleeps_of(&thread);
    std::thread::sleep(Duration::from_secs(1));
    let woken = sleeps_of(&thread) - before;
    assert!(woken <= 2, "woke up {woken} times in a second without a client");
    server.stop();
}
