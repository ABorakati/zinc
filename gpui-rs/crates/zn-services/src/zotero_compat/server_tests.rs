//! The handoff and dialog helpers of `zn-engine-ctl` against a real connector server.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use zn_engine_ctl::zotero_compat::{
    answer_remote_daemon_dialog, is_desktop_app_running, poll_remote_daemon_dialog, port_owner,
    signal_daemon_handoff,
};

#[test]
fn is_desktop_app_running_handles_closed_daemon_and_desktop_app() {
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use zn_connector::connector::session::SessionManager;

    use crate::connector_server::{
        ConnectorServerConfig, ConnectorServerHandle, UiSelectionState,
    };

    // 1. Port 0 and closed ephemeral port return false.
    assert!(!is_desktop_app_running(0));
    let unused_listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let closed_port = unused_listener.local_addr().expect("local addr").port();
    drop(unused_listener);
    assert!(!is_desktop_app_running(closed_port));

    // 2. Mock `--serve` daemon role endpoint returns false.
    let daemon_listener = TcpListener::bind("127.0.0.1:0").expect("bind daemon mock");
    let daemon_port = daemon_listener.local_addr().expect("local addr").port();
    let daemon_thread = std::thread::spawn(move || {
        if let Ok((mut stream, _)) = daemon_listener.accept() {
            let line = read_request_line(&mut stream);
            assert!(line.starts_with("GET /api/internal/role "), "got: {line}");
            let body = r#"{"role":"daemon","pid":42}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });
    assert!(!is_desktop_app_running(daemon_port));
    daemon_thread.join().expect("join daemon mock");

    // 3. Mock full Desktop app role endpoint returns true.
    let app_listener = TcpListener::bind("127.0.0.1:0").expect("bind app mock");
    let app_port = app_listener.local_addr().expect("local addr").port();
    let app_thread = std::thread::spawn(move || {
        if let Ok((mut stream, _)) = app_listener.accept() {
            let line = read_request_line(&mut stream);
            assert!(line.starts_with("GET /api/internal/role "), "got: {line}");
            let body = r#"{"role":"app","pid":99}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });
    assert!(is_desktop_app_running(app_port));
    app_thread.join().expect("join app mock");

    // 4. End-to-end check against real ConnectorServerHandle in daemon vs desktop mode.
    let ui = Arc::new(UiSelectionState::new());
    let mut server = ConnectorServerHandle::start_with_shared(
        ConnectorServerConfig {
            port: 0,
            fallback_ephemeral: false,
            retry_preferred: false,
            db_path: None,
        },
        Arc::new(Mutex::new(Vec::new())),
        Arc::clone(&ui),
        Arc::new(SessionManager::new()),
    )
    .expect("start local connector server");
    let port = server.port();

    // A server that just started opens its library first, which can take longer than one
    // probe waits when all tests run at once.
    let deadline = Instant::now() + Duration::from_secs(20);
    while port_owner(port).is_none() && Instant::now() < deadline {}
    assert!(is_desktop_app_running(port));
    ui.set_is_daemon(true);
    assert!(!is_desktop_app_running(port));
    ui.set_is_daemon(false);
    assert!(is_desktop_app_running(port));
    server.stop();
}

fn read_request_line(stream: &mut TcpStream) -> String {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut buf = [0u8; 1024];
    let mut out = Vec::new();
    while let Ok(n) = stream.read(&mut buf) {
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n]);
        if out.windows(4).any(|w| w == b"\r\n\r\n") || out.len() >= 4096 {
            break;
        }
    }
    String::from_utf8_lossy(&out)
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned()
}

#[test]
fn signal_daemon_handoff_signals_daemon_without_waiting_and_ignores_app() {
    use std::sync::{Arc, Mutex};
    use zn_connector::connector::session::SessionManager;

    use crate::connector_server::{
        ConnectorServerConfig, ConnectorServerHandle, UiSelectionState,
    };

    let ui = Arc::new(UiSelectionState::new());
    let mut server = ConnectorServerHandle::start_with_shared(
        ConnectorServerConfig {
            port: 0,
            fallback_ephemeral: false,
            retry_preferred: false,
            db_path: None,
        },
        Arc::new(Mutex::new(Vec::new())),
        Arc::clone(&ui),
        Arc::new(SessionManager::new()),
    )
    .expect("start local connector server");
    let port = server.port();

    // App role must be ignored.
    assert!(!signal_daemon_handoff(port));
    assert!(!ui.handoff_requested());

    // Daemon role receives the handoff signal and returns immediately even while still running.
    ui.set_is_daemon(true);
    let started = Instant::now();
    assert!(signal_daemon_handoff(port));
    assert!(ui.handoff_requested());
    assert!(
        started.elapsed() < Duration::from_millis(1_200),
        "signal_daemon_handoff should not block waiting for port close"
    );

    server.stop();
}

#[test]
fn remote_daemon_dialog_poll_and_answer_roundtrip() {
    use std::sync::{Arc, Mutex};
    use zn_connector::connector::session::SessionManager;
    use zn_zport::integration::{DialogKind, PendingDialogInfo};

    use crate::connector_server::{
        ConnectorServerConfig, ConnectorServerHandle, UiSelectionState,
    };

    let ui = Arc::new(UiSelectionState::new());
    let mut server = ConnectorServerHandle::start_with_shared(
        ConnectorServerConfig {
            port: 0,
            fallback_ephemeral: false,
            retry_preferred: false,
            db_path: None,
        },
        Arc::new(Mutex::new(Vec::new())),
        Arc::clone(&ui),
        Arc::new(SessionManager::new()),
    )
    .expect("start local connector server");
    let port = server.port();

    let slot = crate::api_routes::integration::slot_for(&ui);
    {
        let mut shared = slot.lock().unwrap();
        let now = crate::api_routes::integration::now_ms();
        shared
            .state
            .exec_command("setDocPrefs", now)
            .expect("start integration transaction");
        shared.state.pending_dialog = Some(PendingDialogInfo {
            id: "dlg12345".to_owned(),
            kind: DialogKind::DocPrefs,
            payload: serde_json::json!({ "style": "apa", "isNew": true }),
            secret: "sec9876543210abcdef12345".to_owned(),
            created_at_ms: now,
        });
    }

    // Must ignore non-daemon servers.
    assert!(poll_remote_daemon_dialog(port).is_none());

    // Daemon server exposes the pending dialog with normalized kind ("docPrefs" -> "prefs").
    ui.set_is_daemon(true);
    let polled = poll_remote_daemon_dialog(port).expect("expected pending daemon dialog");
    assert_eq!(polled.id, "dlg12345");
    assert_eq!(polled.secret, "sec9876543210abcdef12345");
    assert_eq!(polled.kind, "prefs");
    assert_eq!(polled.payload["style"], "apa");

    // Input validation guards.
    assert!(answer_remote_daemon_dialog(0, "dlg12345", "sec", None).is_err());
    assert!(answer_remote_daemon_dialog(port, "", "sec", None).is_err());
    assert!(answer_remote_daemon_dialog(port, "../bad", "sec", None).is_err());

    // Wrong secret must be rejected with an error and leave the dialog open.
    assert!(answer_remote_daemon_dialog(port, "dlg12345", "wrong-secret", None).is_err());
    assert!(poll_remote_daemon_dialog(port).is_some());

    // Correct secret answers the dialog and advances the integration state machine.
    answer_remote_daemon_dialog(port, "dlg12345", "sec9876543210abcdef12345", None)
        .expect("answer remote daemon dialog");
    assert!(poll_remote_daemon_dialog(port).is_none());
    {
        let shared = slot.lock().unwrap();
        assert!(
            shared.parked.is_some(),
            "answering remote daemon dialog should park the next word-processor command"
        );
    }

    server.stop();
}
