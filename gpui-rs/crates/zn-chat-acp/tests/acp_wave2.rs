use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use agent_client_protocol::v1::schema::StopReason;
use futures::Stream as _;
use futures::channel::mpsc;
use futures::io::{AsyncRead, AsyncWrite};
use serde_json::{Value, json};

use zn_chat_acp::{
    AcpCommandSpec, AcpError, AuthKind, ClientCapabilityGrants, ClientConfig,
    ConfigOptionKindSummary, McpEnforcement, McpServerSpec, PermissionDecision, PermissionPolicy,
    PromptPart, Question, QuestionAnswer, QuestionFieldKind, RedactedSecret, SessionConfigValue,
    SessionEvent, SessionEventReceiver, SessionLaunchConfig, SessionWorkerHandle,
    build_auth_guidance, connect_with_byte_streams, path_to_file_uri, spawn_session_worker,
    spawn_session_worker_with_streams,
};

// ---------------------------------------------------------------------------
// In-memory async byte-stream duplex for deterministic protocol tests
// ---------------------------------------------------------------------------

struct ChannelWriter {
    tx: mpsc::UnboundedSender<Vec<u8>>,
}

impl AsyncWrite for ChannelWriter {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.tx
            .unbounded_send(buf.to_vec())
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "peer closed"))?;
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.tx.close_channel();
        Poll::Ready(Ok(()))
    }
}

struct ChannelReader {
    rx: mpsc::UnboundedReceiver<Vec<u8>>,
    buf: VecDeque<u8>,
}

impl AsyncRead for ChannelReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        out: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        if self.buf.is_empty() {
            match Pin::new(&mut self.rx).poll_next(cx) {
                Poll::Ready(Some(chunk)) => self.buf.extend(chunk),
                Poll::Ready(None) => return Poll::Ready(Ok(0)),
                Poll::Pending => return Poll::Pending,
            }
        }
        let n = out.len().min(self.buf.len());
        for slot in &mut out[..n] {
            *slot = self.buf.pop_front().unwrap_or(0);
        }
        Poll::Ready(Ok(n))
    }
}

struct TestDuplex {
    client_reader: ChannelReader,
    client_writer: ChannelWriter,
    agent_tx: mpsc::UnboundedSender<Vec<u8>>,
    agent_rx: mpsc::UnboundedReceiver<Vec<u8>>,
    agent_buf: Vec<u8>,
}

impl TestDuplex {
    fn new() -> Self {
        let (c2a_tx, c2a_rx) = mpsc::unbounded();
        let (a2c_tx, a2c_rx) = mpsc::unbounded();
        Self {
            client_reader: ChannelReader {
                rx: a2c_rx,
                buf: VecDeque::new(),
            },
            client_writer: ChannelWriter { tx: c2a_tx },
            agent_tx: a2c_tx,
            agent_rx: c2a_rx,
            agent_buf: Vec::new(),
        }
    }

    fn split_agent(self) -> (ChannelReader, ChannelWriter, AgentPeer) {
        let peer = AgentPeer {
            tx: self.agent_tx,
            rx: self.agent_rx,
            buf: self.agent_buf,
        };
        (self.client_reader, self.client_writer, peer)
    }
}

struct AgentPeer {
    tx: mpsc::UnboundedSender<Vec<u8>>,
    rx: mpsc::UnboundedReceiver<Vec<u8>>,
    buf: Vec<u8>,
}

impl AgentPeer {
    fn send_json(&self, v: Value) {
        let mut line = serde_json::to_string(&v).expect("serialize test json");
        line.push('\n');
        let _ = self.tx.unbounded_send(line.into_bytes());
    }

    fn recv_json(&mut self) -> Option<Value> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
                let line = self.buf.drain(..=pos).collect::<Vec<_>>();
                let text = String::from_utf8_lossy(&line).trim().to_string();
                if text.is_empty() {
                    continue;
                }
                return Some(serde_json::from_str(&text).expect("parse client json"));
            }
            match self.rx.try_recv() {
                Ok(chunk) => self.buf.extend(chunk),
                Err(mpsc::TryRecvError::Closed) => return None,
                Err(mpsc::TryRecvError::Empty) => {
                    if Instant::now() >= deadline {
                        panic!("timed out waiting for client JSON-RPC line");
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
    }
}

fn recv_event_timeout(rx: &mut SessionEventReceiver, timeout: Duration) -> SessionEvent {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(ev) = rx.try_recv() {
            return ev;
        }
        if Instant::now() >= deadline {
            panic!("timed out waiting for SessionEvent after {timeout:?}");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn recv_until<F>(rx: &mut SessionEventReceiver, timeout: Duration, mut pred: F) -> SessionEvent
where
    F: FnMut(&SessionEvent) -> bool,
{
    let deadline = Instant::now() + timeout;
    let mut seen = Vec::new();
    loop {
        if let Some(ev) = rx.try_recv() {
            if pred(&ev) {
                return ev;
            }
            seen.push(ev);
        } else if Instant::now() >= deadline {
            panic!("timed out waiting for matching SessionEvent after {timeout:?}; seen={seen:?}");
        } else {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "zn-chat-acp-wave2-{label}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn fixture_exe_path() -> PathBuf {
    let current = std::env::current_exe().expect("current_exe");
    let out_dir = current.parent().expect("out dir");
    let mut search_dirs = vec![out_dir.to_path_buf()];
    // Forge / Cargo build-dir layout places each integration test binary under
    // `<target>/<profile>/build/<pkg>/<hash>/out/`.
    if out_dir.file_name().and_then(|n| n.to_str()) == Some("out")
        && let Some(pkg_build_dir) = out_dir.parent().and_then(Path::parent)
        && let Ok(entries) = std::fs::read_dir(pkg_build_dir)
    {
        for entry in entries.filter_map(Result::ok) {
            let sibling_out = entry.path().join("out");
            if sibling_out.is_dir() && sibling_out != out_dir {
                search_dirs.push(sibling_out);
            }
        }
    }

    let exact_name = if cfg!(windows) {
        "acp_stdio_fixture.exe"
    } else {
        "acp_stdio_fixture"
    };
    let mut matches: Vec<PathBuf> = Vec::new();
    for dir in &search_dirs {
        let direct = dir.join(exact_name);
        if direct.exists() {
            return direct;
        }
        if let Ok(entries) = std::fs::read_dir(dir) {
            for p in entries.filter_map(Result::ok).map(|e| e.path()) {
                let file = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                let is_match = if cfg!(windows) {
                    file.starts_with("acp_stdio_fixture-") && file.ends_with(".exe")
                } else {
                    file.starts_with("acp_stdio_fixture-") && !file.ends_with(".d")
                };
                if is_match {
                    matches.push(p);
                }
            }
        }
    }
    matches.sort_by_key(|p| {
        p.metadata()
            .and_then(|m| m.modified())
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH)
    });
    matches
        .pop()
        .unwrap_or_else(|| panic!("acp_stdio_fixture binary not found in {search_dirs:?}"))
}

// ---------------------------------------------------------------------------
// 1. Command spec validation
// ---------------------------------------------------------------------------

#[test]
fn command_spec_validation_rejects_bad_inputs() {
    let cwd = temp_dir("validate");

    let empty_exe = AcpCommandSpec::new("", &cwd);
    assert!(matches!(empty_exe.validate(), Err(AcpError::InvalidConfig(_))));

    let blank_exe = AcpCommandSpec::new("   ", &cwd);
    assert!(matches!(blank_exe.validate(), Err(AcpError::InvalidConfig(_))));

    let mut nul_arg = AcpCommandSpec::new("agy", &cwd);
    nul_arg.argv.push("bad\0arg".to_string());
    assert!(matches!(nul_arg.validate(), Err(AcpError::InvalidConfig(_))));

    let mut bad_env_key = AcpCommandSpec::new("agy", &cwd);
    bad_env_key
        .env_overrides
        .insert("BAD=KEY".to_string(), "1".to_string());
    assert!(matches!(
        bad_env_key.validate(),
        Err(AcpError::InvalidConfig(_))
    ));

    let mut bad_env_val = AcpCommandSpec::new("agy", &cwd);
    bad_env_val
        .env_overrides
        .insert("GOOD_KEY".to_string(), "val\0ue".to_string());
    assert!(matches!(
        bad_env_val.validate(),
        Err(AcpError::InvalidConfig(_))
    ));

    let missing_cwd = AcpCommandSpec::new("agy", cwd.join("does-not-exist"));
    assert!(matches!(
        missing_cwd.validate(),
        Err(AcpError::InvalidConfig(_))
    ));

    let valid = AcpCommandSpec {
        executable: PathBuf::from("agy"),
        argv: vec!["acp".to_string(), "--stdio".to_string()],
        env_overrides: BTreeMap::from([("FOO".to_string(), "bar".to_string())]),
        cwd: cwd.clone(),
    };
    valid.validate().expect("valid spec");

    let _ = std::fs::remove_dir_all(&cwd);
}

// ---------------------------------------------------------------------------


// ---------------------------------------------------------------------------
// 2. Worker streaming, dynamic model options, modes, and scoped MCP
// ---------------------------------------------------------------------------

#[test]
fn worker_streams_dynamic_models_modes_and_scoped_mcp() {
    let cwd = temp_dir("stream");
    let (reader, writer, mut peer) = TestDuplex::new().split_agent();
    let seen_mcp = Arc::new(Mutex::new(None::<Value>));
    let seen_mcp_clone = seen_mcp.clone();

    let agent_thread = std::thread::spawn(move || {
        let init = peer.recv_json().expect("initialize");
        assert_eq!(init["method"], "initialize");
        assert_eq!(init["params"]["clientCapabilities"]["fs"]["readTextFile"], false);
        assert_eq!(init["params"]["clientCapabilities"]["fs"]["writeTextFile"], false);
        assert_eq!(init["params"]["clientCapabilities"]["terminal"], false);
        peer.send_json(json!({
            "jsonrpc": "2.0",
            "id": init["id"],
            "result": {
                "protocolVersion": 1,
                "agentInfo": { "name": "test-agent", "version": "1.0.0" },
                "agentCapabilities": {
                    "loadSession": true,
                    "mcpCapabilities": { "http": true, "sse": false },
                    "promptCapabilities": { "image": false, "audio": false, "embeddedContext": true },
                    "sessionCapabilities": { "close": {}, "list": {} }
                },
                "authMethods": [
                    { "id": "oauth", "name": "Browser Login" },
                    { "type": "terminal", "id": "cli-login", "name": "CLI Login" }
                ]
            }
        }));

        let new_sess = peer.recv_json().expect("session/new");
        assert_eq!(new_sess["method"], "session/new");
        assert_eq!(new_sess["params"]["_meta"], json!({ "someAgent": { "option": 1 } }));
        *seen_mcp_clone.lock().unwrap() = new_sess["params"]["mcpServers"].clone().into();
        peer.send_json(json!({
            "jsonrpc": "2.0",
            "id": new_sess["id"],
            "result": {
                "sessionId": "s-1",
                "modes": {
                    "currentModeId": "ask",
                    "availableModes": [
                        { "id": "ask", "name": "Ask" },
                        { "id": "plan", "name": "Plan" }
                    ]
                },
                "configOptions": [
                    {
                        "type": "select",
                        "id": "model",
                        "name": "Model",
                        "category": "model",
                        "currentValue": "alpha",
                        "options": [
                            {
                                "group": "standard",
                                "name": "Standard",
                                "options": [{ "value": "alpha", "name": "Alpha" }]
                            },
                            {
                                "group": "pro",
                                "name": "Pro",
                                "options": [{ "value": "beta", "name": "Beta" }]
                            }
                        ]
                    }
                ]
            }
        }));

        let set_cfg = peer.recv_json().expect("set_config_option");
        assert_eq!(set_cfg["method"], "session/set_config_option");
        assert_eq!(set_cfg["params"]["configId"], "model");
        assert_eq!(set_cfg["params"]["value"], "beta");
        peer.send_json(json!({
            "jsonrpc": "2.0",
            "id": set_cfg["id"],
            "result": {
                "configOptions": [
                    {
                        "type": "select",
                        "id": "model",
                        "name": "Model",
                        "category": "model",
                        "currentValue": "beta",
                        "options": [
                            { "value": "alpha", "name": "Alpha" },
                            { "value": "beta", "name": "Beta" }
                        ]
                    }
                ]
            }
        }));

        let set_mode = peer.recv_json().expect("set_mode");
        assert_eq!(set_mode["method"], "session/set_mode");
        assert_eq!(set_mode["params"]["modeId"], "plan");
        peer.send_json(json!({ "jsonrpc": "2.0", "id": set_mode["id"], "result": {} }));

        let prompt = peer.recv_json().expect("prompt");
        assert_eq!(prompt["method"], "session/prompt");
        peer.send_json(json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "s-1",
                "update": { "sessionUpdate": "agent_thought_chunk", "content": { "type": "text", "text": "thinking" } }
            }
        }));
        peer.send_json(json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "s-1",
                "update": { "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "hello " } }
            }
        }));
        peer.send_json(json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "s-1",
                "update": { "sessionUpdate": "tool_call", "toolCallId": "tc-1", "title": "Search", "kind": "search", "status": "in_progress" }
            }
        }));
        peer.send_json(json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "s-1",
                "update": { "sessionUpdate": "tool_call_update", "toolCallId": "tc-1", "status": "completed" }
            }
        }));
        peer.send_json(json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "s-1",
                "update": { "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "world" } }
            }
        }));
        peer.send_json(json!({
            "jsonrpc": "2.0",
            "id": prompt["id"],
            "result": { "stopReason": "end_turn" }
        }));

        let close = peer.recv_json().expect("close");
        assert_eq!(close["method"], "session/close");
        peer.send_json(json!({ "jsonrpc": "2.0", "id": close["id"], "result": {} }));
    });

    let mcp = vec![McpServerSpec::Http {
        name: "zinc-scoped".to_string(),
        url: "http://127.0.0.1:23120/mcp".to_string(),
        headers: vec![(
            "X-Scope".to_string(),
            RedactedSecret::new("scoped-secret-value"),
        )],
    }];
    assert_eq!(
        format!("{:?}", mcp[0]).contains("scoped-secret-value"),
        false
    );

    let client = ClientConfig {
        session_meta: json!({ "someAgent": { "option": 1 } }).as_object().cloned(),
        ..ClientConfig::default()
    };
    let mut handle = spawn_session_worker_with_streams(reader, writer, client, cwd.clone(), mcp);
    let mut events = handle.take_events().expect("events");

    let init_ev = recv_event_timeout(&mut events, Duration::from_secs(3));
    match init_ev {
        SessionEvent::Initialized {
            capabilities,
            auth_guidance,
        } => {
            assert_eq!(capabilities.agent_name.as_deref(), Some("test-agent"));
            assert!(capabilities.session_capabilities.close);
            assert_eq!(auth_guidance.len(), 2);
            assert!(auth_guidance.iter().all(|g| !g.handles_credentials));
            assert_eq!(auth_guidance[0].kind, AuthKind::AgentAuthenticate);
            assert_eq!(auth_guidance[1].kind, AuthKind::TerminalInteractive);
        }
        other => panic!("expected Initialized, got {other:?}"),
    }

    let ready_ev = recv_event_timeout(&mut events, Duration::from_secs(3));
    match ready_ev {
        SessionEvent::SessionReady {
            session_id,
            modes,
            model_options,
            ..
        } => {
            assert_eq!(session_id, "s-1");
            assert_eq!(modes.unwrap().current_mode_id, "ask");
            assert_eq!(model_options.len(), 1);
            assert_eq!(model_options[0].current_model_id, "alpha");
        }
        other => panic!("expected SessionReady, got {other:?}"),
    }

    let mcp_json = seen_mcp.lock().unwrap().clone().expect("mcpServers");
    assert_eq!(mcp_json[0]["name"], "zinc-scoped");
    assert_eq!(mcp_json[0]["headers"][0]["value"], "scoped-secret-value");

    handle
        .set_config_option("model", SessionConfigValue::ValueId("beta".to_string()))
        .expect("set_config_option");
    let cfg_ev = recv_until(&mut events, Duration::from_secs(3), |e| {
        matches!(e, SessionEvent::ConfigOptionsUpdated { .. })
    });
    match cfg_ev {
        SessionEvent::ConfigOptionsUpdated {
            config_options,
            model_options,
        } => {
            assert_eq!(model_options[0].current_model_id, "beta");
            assert!(matches!(
                config_options[0].kind,
                ConfigOptionKindSummary::Select { .. }
            ));
        }
        _ => unreachable!(),
    }

    handle.set_mode("plan").expect("set_mode");
    let mode_ev = recv_until(&mut events, Duration::from_secs(3), |e| {
        matches!(e, SessionEvent::ModeUpdated { .. })
    });
    assert_eq!(
        mode_ev,
        SessionEvent::ModeUpdated {
            current_mode_id: "plan".to_string()
        }
    );

    handle.prompt("hi").expect("prompt");
    let mut text = String::new();
    let mut saw_thought = false;
    let mut saw_tool = false;
    loop {
        match recv_event_timeout(&mut events, Duration::from_secs(3)) {
            SessionEvent::ThoughtChunk(t) => saw_thought = t == "thinking",
            SessionEvent::MessageChunk(c) => text.push_str(&c),
            SessionEvent::ToolCall { tool_call_id, .. } => saw_tool = tool_call_id == "tc-1",
            SessionEvent::PromptComplete { stop_reason } => {
                assert_eq!(stop_reason, StopReason::EndTurn);
                break;
            }
            _ => {}
        }
    }
    assert!(saw_thought);
    assert!(saw_tool);
    assert_eq!(text, "hello world");

    let report = handle.join().expect("join");
    assert!(report.error.is_none());
    agent_thread.join().expect("agent thread");
    let _ = std::fs::remove_dir_all(&cwd);
}

// ---------------------------------------------------------------------------


// ---------------------------------------------------------------------------
// 3. Default-deny permissions + non-blocking AskHost validation & cancel
// ---------------------------------------------------------------------------

#[test]
fn default_deny_cancels_all_permissions() {
    let cwd = temp_dir("perm-deny");
    let (reader, writer, mut peer) = TestDuplex::new().split_agent();

    let agent_thread = std::thread::spawn(move || {
        let init = peer.recv_json().unwrap();
        peer.send_json(json!({
            "jsonrpc": "2.0",
            "id": init["id"],
            "result": { "protocolVersion": 1, "agentCapabilities": {} }
        }));
        let ns = peer.recv_json().unwrap();
        peer.send_json(json!({
            "jsonrpc": "2.0",
            "id": ns["id"],
            "result": { "sessionId": "s-deny" }
        }));
        let pr = peer.recv_json().unwrap();
        peer.send_json(json!({
            "jsonrpc": "2.0",
            "id": 900,
            "method": "session/request_permission",
            "params": {
                "sessionId": "s-deny",
                "toolCall": { "toolCallId": "tc-exec", "title": "Run shell" },
                "options": [
                    { "optionId": "allow_once", "name": "Allow once", "kind": "allow_once" },
                    { "optionId": "reject_once", "name": "Reject", "kind": "reject_once" }
                ]
            }
        }));
        let perm_resp = peer.recv_json().unwrap();
        assert_eq!(perm_resp["id"], 900);
        assert_eq!(perm_resp["result"]["outcome"]["outcome"], "cancelled");

        peer.send_json(json!({
            "jsonrpc": "2.0",
            "id": pr["id"],
            "result": { "stopReason": "end_turn" }
        }));
    });

    let mut cfg = ClientConfig::default();
    assert_eq!(cfg.permission_policy, PermissionPolicy::DenyAll);
    assert_eq!(cfg.capabilities, ClientCapabilityGrants::deny_all());
    cfg.permission_policy = PermissionPolicy::DenyAll;

    let mut handle = spawn_session_worker_with_streams(reader, writer, cfg, cwd.clone(), vec![]);
    let mut events = handle.take_events().unwrap();
    recv_until(&mut events, Duration::from_secs(3), |e| {
        matches!(e, SessionEvent::SessionReady { .. })
    });
    handle.prompt("try tool").unwrap();

    let perm_ev = recv_until(&mut events, Duration::from_secs(3), |e| {
        matches!(e, SessionEvent::PermissionRequested { .. })
    });
    match perm_ev {
        SessionEvent::PermissionRequested { decision, .. } => {
            assert_eq!(decision, Some(PermissionDecision::Cancelled));
        }
        _ => unreachable!(),
    }
    recv_until(&mut events, Duration::from_secs(3), |e| {
        matches!(e, SessionEvent::PromptComplete { .. })
    });
    handle.join().unwrap();
    agent_thread.join().unwrap();
    let _ = std::fs::remove_dir_all(&cwd);
}

// ---------------------------------------------------------------------------


#[test]
fn ask_host_rejects_unoffered_option_and_cancels_pending_on_cancel() {
    let cwd = temp_dir("perm-ask");
    let (reader, writer, mut peer) = TestDuplex::new().split_agent();

    let agent_thread = std::thread::spawn(move || {
        let init = peer.recv_json().unwrap();
        peer.send_json(json!({
            "jsonrpc": "2.0",
            "id": init["id"],
            "result": { "protocolVersion": 1, "agentCapabilities": {} }
        }));
        let ns = peer.recv_json().unwrap();
        peer.send_json(json!({
            "jsonrpc": "2.0",
            "id": ns["id"],
            "result": { "sessionId": "s-ask" }
        }));
        let pr = peer.recv_json().unwrap();
        peer.send_json(json!({
            "jsonrpc": "2.0",
            "id": 901,
            "method": "session/request_permission",
            "params": {
                "sessionId": "s-ask",
                "toolCall": { "toolCallId": "tc-1", "title": "Write file" },
                "options": [
                    { "optionId": "allow_once", "name": "Allow", "kind": "allow_once" }
                ]
            }
        }));
        let r1 = peer.recv_json().unwrap();
        assert_eq!(r1["id"], 901);
        assert_eq!(r1["result"]["outcome"]["outcome"], "cancelled");

        peer.send_json(json!({
            "jsonrpc": "2.0",
            "id": 902,
            "method": "session/request_permission",
            "params": {
                "sessionId": "s-ask",
                "toolCall": { "toolCallId": "tc-2", "title": "Delete file" },
                "options": [
                    { "optionId": "allow_once", "name": "Allow", "kind": "allow_once" }
                ]
            }
        }));
        // Client sends cancel notification + cancelled outcome for pending request 902.
        let mut saw_cancel_notif = false;
        let mut saw_r2_cancelled = false;
        while !(saw_cancel_notif && saw_r2_cancelled) {
            let msg = peer.recv_json().unwrap();
            if msg.get("method").and_then(Value::as_str) == Some("session/cancel") {
                saw_cancel_notif = true;
            } else if msg.get("id") == Some(&json!(902)) {
                assert_eq!(msg["result"]["outcome"]["outcome"], "cancelled");
                saw_r2_cancelled = true;
            }
        }

        peer.send_json(json!({
            "jsonrpc": "2.0",
            "id": pr["id"],
            "result": { "stopReason": "cancelled" }
        }));
    });

    let cfg = ClientConfig {
        permission_policy: PermissionPolicy::AskHost,
        ..ClientConfig::default()
    };
    let mut handle = spawn_session_worker_with_streams(reader, writer, cfg, cwd.clone(), vec![]);
    let mut events = handle.take_events().unwrap();
    recv_until(&mut events, Duration::from_secs(3), |e| {
        matches!(e, SessionEvent::SessionReady { .. })
    });
    handle.prompt("ask tools").unwrap();

    // First permission: answer with an option ID NOT offered -> must fail closed to Cancelled.
    let req1_id = match recv_until(&mut events, Duration::from_secs(3), |e| {
        matches!(e, SessionEvent::PermissionRequested { .. })
    }) {
        SessionEvent::PermissionRequested {
            request_id,
            decision,
            ..
        } => {
            assert_eq!(decision, None);
            request_id
        }
        _ => unreachable!(),
    };
    handle
        .respond_permission(req1_id, PermissionDecision::SelectOption("fabricated".to_string()))
        .unwrap();
    let res1 = recv_until(&mut events, Duration::from_secs(3), |e| {
        matches!(e, SessionEvent::PermissionResolved { .. })
    });
    match res1 {
        SessionEvent::PermissionResolved { decision, .. } => {
            assert_eq!(decision, PermissionDecision::Cancelled);
        }
        _ => unreachable!(),
    }

    // Second permission: cancel mid-flight -> cancels both the permission and the turn.
    let _req2 = recv_until(&mut events, Duration::from_secs(3), |e| {
        matches!(e, SessionEvent::PermissionRequested { .. })
    });
    handle.cancel().unwrap();
    let res2 = recv_until(&mut events, Duration::from_secs(3), |e| {
        matches!(e, SessionEvent::PermissionResolved { .. })
    });
    match res2 {
        SessionEvent::PermissionResolved { decision, .. } => {
            assert_eq!(decision, PermissionDecision::Cancelled);
        }
        _ => unreachable!(),
    }
    let done = recv_until(&mut events, Duration::from_secs(3), |e| {
        matches!(e, SessionEvent::PromptComplete { .. })
    });
    assert_eq!(
        done,
        SessionEvent::PromptComplete {
            stop_reason: StopReason::Cancelled
        }
    );
    handle.join().unwrap();
    agent_thread.join().unwrap();
    let _ = std::fs::remove_dir_all(&cwd);
}

// ---------------------------------------------------------------------------


// ---------------------------------------------------------------------------
// 4. Strict MCP enforcement + AuthRequired guidance without handling tokens
// ---------------------------------------------------------------------------

#[test]
fn strict_mcp_enforcement_and_auth_guidance_without_tokens() {
    let cwd = temp_dir("mcp-auth");
    let (reader, writer, mut peer) = TestDuplex::new().split_agent();

    let agent_thread = std::thread::spawn(move || {
        let init = peer.recv_json().unwrap();
        peer.send_json(json!({
            "jsonrpc": "2.0",
            "id": init["id"],
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": { "mcpCapabilities": { "http": false, "sse": false } },
                "authMethods": [
                    { "type": "terminal", "id": "login", "name": "Run agent login" }
                ]
            }
        }));
    });

    let cfg = ClientConfig {
        mcp_enforcement: McpEnforcement::Strict,
        ..ClientConfig::default()
    };
    let err = futures::executor::block_on(connect_with_byte_streams(
        reader,
        writer,
        cfg,
        async |client| {
            let guidance = client.auth_guidance();
            assert_eq!(guidance.len(), 1);
            assert!(!guidance[0].handles_credentials);
            assert!(guidance[0].user_action.contains("terminal"));
            client
                .start_session(
                    &cwd,
                    &[McpServerSpec::Http {
                        name: "local".to_string(),
                        url: "http://127.0.0.1:23120/mcp".to_string(),
                        headers: vec![],
                    }],
                )
                .await
        },
    ));
    assert!(matches!(err, Err(AcpError::UnsupportedMcpTransport { .. })));
    agent_thread.join().unwrap();

    // AuthRequired (-32000) surfaces AuthRequired event with guidance and no tokens.
    let (reader2, writer2, mut peer2) = TestDuplex::new().split_agent();
    let agent_thread2 = std::thread::spawn(move || {
        let init = peer2.recv_json().unwrap();
        peer2.send_json(json!({
            "jsonrpc": "2.0",
            "id": init["id"],
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {},
                "authMethods": [{ "id": "oauth-personal", "name": "Continue with Google" }]
            }
        }));
        let ns = peer2.recv_json().unwrap();
        peer2.send_json(json!({
            "jsonrpc": "2.0",
            "id": ns["id"],
            "error": { "code": -32000, "message": "Please sign in first" }
        }));
    });

    let mut handle =
        spawn_session_worker_with_streams(reader2, writer2, ClientConfig::default(), cwd.clone(), vec![]);
    let mut events = handle.take_events().unwrap();
    let auth_ev = recv_until(&mut events, Duration::from_secs(3), |e| {
        matches!(e, SessionEvent::AuthRequired { .. })
    });
    match auth_ev {
        SessionEvent::AuthRequired { message, methods } => {
            assert!(message.contains("Please sign in"));
            assert_eq!(methods.len(), 1);
            assert_eq!(methods[0].id, "oauth-personal");
            assert_eq!(methods[0].name, "Continue with Google");
            assert_eq!(methods[0].kind, AuthKind::AgentAuthenticate);
        }
        _ => unreachable!(),
    }
    let report = handle.join().unwrap();
    // Worker stays alive waiting for authenticate and shuts down cleanly on join().
    assert!(report.error.is_none(), "unexpected error: {:?}", report.error);
    agent_thread2.join().unwrap();
    let _ = std::fs::remove_dir_all(&cwd);

    // RedactedSecret never exposes value in Debug/Display.
    let secret = RedactedSecret::new("super-secret-token");
    assert!(!format!("{secret:?}").contains("super-secret-token"));
    assert!(!format!("{secret}").contains("super-secret-token"));
    assert!(build_auth_guidance(&[]).is_empty());
}

#[test]
fn stdio_fixture_authenticate_success_refusal_cancel_and_env_filtering() {
    let fixture = fixture_exe_path();
    let cwd = temp_dir("stdio-auth");

    // 1. Success: AuthRequired keeps process alive, authenticate succeeds, session/new retries.
    let mut spec = AcpCommandSpec::new(&fixture, &cwd);
    spec.argv = vec!["--serve-acp".to_string()];
    spec.env_overrides
        .insert("ZN_TEST_AUTH_MODE".to_string(), "mixed-auth".to_string());
    let mut handle = spawn_session_worker(SessionLaunchConfig {
        command: spec,
        client: ClientConfig::default(),
        mcp_servers: vec![],
        restore: None,
    })
    .unwrap();
    let mut events = handle.take_events().unwrap();
    match recv_until(&mut events, Duration::from_secs(5), |e| {
        matches!(e, SessionEvent::AuthRequired { .. })
    }) {
        SessionEvent::AuthRequired { methods, .. } => {
            // Env-var method is left out because an interactive method exists.
            assert_eq!(methods.len(), 1);
            assert_eq!(methods[0].id, "fixture-agent-login");
        }
        _ => unreachable!(),
    }
    handle.authenticate("fixture-agent-login").unwrap();
    match recv_until(&mut events, Duration::from_secs(5), |e| {
        matches!(e, SessionEvent::SessionReady { .. })
    }) {
        SessionEvent::SessionReady { session_id, .. } => {
            assert_eq!(session_id, "sess-stdio-1");
        }
        _ => unreachable!(),
    }
    assert!(handle.join().unwrap().error.is_none());

    // 2. Refusal: reports ControlError and keeps the process alive.
    let mut spec = AcpCommandSpec::new(&fixture, &cwd);
    spec.argv = vec!["--serve-acp".to_string()];
    spec.env_overrides
        .insert("ZN_TEST_AUTH_MODE".to_string(), "refuse-auth".to_string());
    let mut handle = spawn_session_worker(SessionLaunchConfig {
        command: spec,
        client: ClientConfig::default(),
        mcp_servers: vec![],
        restore: None,
    })
    .unwrap();
    let mut events = handle.take_events().unwrap();
    let _ = recv_until(&mut events, Duration::from_secs(5), |e| {
        matches!(e, SessionEvent::AuthRequired { .. })
    });
    handle.authenticate("fixture-agent-login").unwrap();
    match recv_until(&mut events, Duration::from_secs(5), |e| {
        matches!(e, SessionEvent::ControlError { .. })
    }) {
        SessionEvent::ControlError {
            operation,
            code,
            message,
        } => {
            assert_eq!(operation, "authenticate");
            assert_eq!(code, Some(-32001));
            assert!(message.contains("refused"), "{message}");
        }
        _ => unreachable!(),
    }
    assert!(handle.join().unwrap().error.is_none());

    // 3. Cancel while authenticate is waiting.
    let mut spec = AcpCommandSpec::new(&fixture, &cwd);
    spec.argv = vec!["--serve-acp".to_string()];
    spec.env_overrides
        .insert("ZN_TEST_AUTH_MODE".to_string(), "hang-auth".to_string());
    let mut handle = spawn_session_worker(SessionLaunchConfig {
        command: spec,
        client: ClientConfig::default(),
        mcp_servers: vec![],
        restore: None,
    })
    .unwrap();
    let mut events = handle.take_events().unwrap();
    let _ = recv_until(&mut events, Duration::from_secs(5), |e| {
        matches!(e, SessionEvent::AuthRequired { .. })
    });
    handle.authenticate("fixture-agent-login").unwrap();
    std::thread::sleep(Duration::from_millis(50));
    handle.cancel().unwrap();
    match recv_until(&mut events, Duration::from_secs(5), |e| {
        matches!(e, SessionEvent::ControlError { .. })
    }) {
        SessionEvent::ControlError {
            operation, message, ..
        } => {
            assert_eq!(operation, "authenticate");
            assert!(message.to_lowercase().contains("cancel"), "{message}");
        }
        _ => unreachable!(),
    }
    assert!(handle.join().unwrap().error.is_none());

    // 4. Env-var-only: methods is empty and message explains what to set.
    let mut spec = AcpCommandSpec::new(&fixture, &cwd);
    spec.argv = vec!["--serve-acp".to_string()];
    spec.env_overrides
        .insert("ZN_TEST_AUTH_MODE".to_string(), "env-only-auth".to_string());
    let mut handle = spawn_session_worker(SessionLaunchConfig {
        command: spec,
        client: ClientConfig::default(),
        mcp_servers: vec![],
        restore: None,
    })
    .unwrap();
    let mut events = handle.take_events().unwrap();
    match recv_until(&mut events, Duration::from_secs(5), |e| {
        matches!(e, SessionEvent::AuthRequired { .. })
    }) {
        SessionEvent::AuthRequired { message, methods } => {
            assert!(methods.is_empty());
            assert!(message.contains("OPENAI_API_KEY"), "{message}");
        }
        _ => unreachable!(),
    }
    assert!(handle.join().unwrap().error.is_none());

    let _ = std::fs::remove_dir_all(&cwd);
}


// ---------------------------------------------------------------------------
// 5. Real subprocess runner: stdio lifecycle, literal argv (no shell), cancel
// ---------------------------------------------------------------------------

#[test]
fn real_stdio_subprocess_worker_lifecycle_and_no_shell_argv() {
    let cwd = temp_dir("stdio");
    let exe = fixture_exe_path();
    let tricky_arg = "hello & echo INJECTED | $(whoami)".to_string();

    let launch = SessionLaunchConfig {
        command: AcpCommandSpec {
            executable: exe,
            argv: vec!["--serve-acp".to_string(), tricky_arg.clone()],
            env_overrides: BTreeMap::from([("ZN_TEST_ECHO_ENV".to_string(), "ok-env".to_string())]),
            cwd: cwd.clone(),
        },
        client: ClientConfig::default(),
        mcp_servers: vec![McpServerSpec::Http {
            name: "scoped-mcp".to_string(),
            url: "http://127.0.0.1:23120/mcp".to_string(),
            headers: vec![],
        }],
        restore: None,
    };

    let mut handle = spawn_session_worker(launch).expect("spawn stdio worker");
    let mut events = handle.take_events().unwrap();

    recv_until(&mut events, Duration::from_secs(5), |e| {
        matches!(e, SessionEvent::SessionReady { .. })
    });

    handle
        .set_config_option("model", SessionConfigValue::ValueId("model-b".to_string()))
        .unwrap();
    recv_until(&mut events, Duration::from_secs(5), |e| {
        matches!(e, SessionEvent::ConfigOptionsUpdated { model_options, .. } if model_options[0].current_model_id == "model-b")
    });

    handle.set_mode("plan").unwrap();
    recv_until(&mut events, Duration::from_secs(5), |e| {
        matches!(e, SessionEvent::ModeUpdated { current_mode_id } if current_mode_id == "plan")
    });

    handle.prompt("ping").unwrap();
    let mut out = String::new();
    loop {
        match recv_event_timeout(&mut events, Duration::from_secs(5)) {
            SessionEvent::MessageChunk(s) => out.push_str(&s),
            SessionEvent::PromptComplete { stop_reason } => {
                assert_eq!(stop_reason, StopReason::EndTurn);
                break;
            }
            _ => {}
        }
    }
    assert!(out.contains("echo:ping"), "got {out}");
    assert!(out.contains("model:model-b"), "got {out}");
    assert!(out.contains("mode:plan"), "got {out}");
    assert!(out.contains("env:ok-env"), "got {out}");
    assert!(out.contains(&tricky_arg), "argv was not passed literally: {out}");

    // Unknown notifications (auth/status_update, _auth/status_update, usage_update) must not fail session.
    handle.prompt("unknown-notifs").unwrap();
    let mut notif_out = String::new();
    loop {
        match recv_event_timeout(&mut events, Duration::from_secs(5)) {
            SessionEvent::MessageChunk(s) => notif_out.push_str(&s),
            SessionEvent::PromptComplete { stop_reason } => {
                assert_eq!(stop_reason, StopReason::EndTurn);
                break;
            }
            _ => {}
        }
    }
    assert_eq!(notif_out, "after-unknown-notifs");

    // Test real mid-turn cancel over stdio pipe.
    handle.prompt("wait-cancel").unwrap();
    recv_until(&mut events, Duration::from_secs(5), |e| {
        matches!(e, SessionEvent::MessageChunk(s) if s == "waiting...")
    });
    handle.cancel().unwrap();
    let cancelled = recv_until(&mut events, Duration::from_secs(5), |e| {
        matches!(e, SessionEvent::PromptComplete { .. })
    });
    assert_eq!(
        cancelled,
        SessionEvent::PromptComplete {
            stop_reason: StopReason::Cancelled
        }
    );

    let report = handle.join().expect("graceful shutdown");
    assert_eq!(report.exit_code, Some(0), "report: {report:?}");
    assert!(!report.forced_kill, "report: {report:?}");
    assert!(report.error.is_none(), "report: {report:?}");

    let _ = std::fs::remove_dir_all(&cwd);
}

// ---------------------------------------------------------------------------


// ---------------------------------------------------------------------------
// 6. Optional live installed `agy acp --stdio` handshake (NO prompt sent)
// ---------------------------------------------------------------------------

#[test]
#[ignore = "verifies locally installed agy acp --stdio initialize handshake with no prompt"]
fn installed_agy_acp_handshake_no_prompt() {
    let agy = Path::new(r"C:\Users\abora\AppData\Local\agy\bin\agy.exe");
    assert!(agy.exists(), "installed agy.exe not found at {agy:?}");

    let cwd = temp_dir("agy-handshake");
    let spec = AcpCommandSpec {
        executable: agy.to_path_buf(),
        argv: vec!["acp".to_string(), "--stdio".to_string()],
        env_overrides: BTreeMap::new(),
        cwd: cwd.clone(),
    };

    let (process, stdout, stdin) =
        zn_chat_acp::AcpProcess::spawn(&spec).expect("spawn agy acp --stdio");

    let summary = futures::executor::block_on(connect_with_byte_streams(
        stdout,
        stdin,
        ClientConfig::default(),
        async |client| {
            let caps = client.capabilities().clone();
            let guidance = client.auth_guidance();
            assert!(guidance.iter().all(|g| !g.handles_credentials));
            Ok((caps, guidance))
        },
    ))
    .expect("agy initialize handshake");

    let report = process.shutdown(Duration::from_secs(5));
    assert!(
        summary.0.agent_name.as_deref().unwrap_or("").contains("Antigravity"),
        "unexpected agent_name: {:?}",
        summary.0.agent_name
    );
    assert!(!summary.1.is_empty(), "expected advertised auth methods");
    assert_eq!(report.error, None, "shutdown report: {report:?}");
    assert_eq!(report.exit_code, Some(0), "shutdown report: {report:?}");

    let _ = std::fs::remove_dir_all(&cwd);
}




// ---------------------------------------------------------------------------
// 7. EOF-ignoring agent with child process must have entire tree killed
// ---------------------------------------------------------------------------


// ---------------------------------------------------------------------------
// 7. EOF-ignoring agent with child process must have entire tree killed
// ---------------------------------------------------------------------------

#[cfg(any(windows, unix))]
#[test]
fn shutdown_kills_eof_ignoring_process_and_child_tree() {
    let cwd = temp_dir("tree-kill");
    let pidfile = cwd.join("child.pid");
    let exe = fixture_exe_path();
    let spec = AcpCommandSpec {
        executable: exe,
        argv: vec![
            "--ignore-eof-with-child".to_string(),
            pidfile.to_string_lossy().into_owned(),
        ],
        env_overrides: BTreeMap::new(),
        cwd: cwd.clone(),
    };

    let (process, _stdout, _stdin) = zn_chat_acp::AcpProcess::spawn(&spec).expect("spawn");
    let deadline = Instant::now() + Duration::from_secs(5);
    let child_pid: u32 = loop {
        if let Ok(raw) = std::fs::read_to_string(&pidfile)
            && let Ok(pid) = raw.trim().parse::<u32>()
        {
            break pid;
        }
        assert!(Instant::now() < deadline, "child pidfile never appeared");
        std::thread::sleep(Duration::from_millis(20));
    };

    assert!(process_is_alive(child_pid), "child sleeper should be alive before shutdown");
    let report = process.shutdown(Duration::from_millis(300));
    assert!(report.forced_kill, "EOF-ignoring fixture should require forced kill: {report:?}");

    let kill_deadline = Instant::now() + Duration::from_secs(3);
    while process_is_alive(child_pid) && Instant::now() < kill_deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        !process_is_alive(child_pid),
        "grandchild PID {child_pid} survived process-tree shutdown!"
    );
    let _ = std::fs::remove_dir_all(&cwd);
}

#[test]
fn path_to_file_uri_handles_spaces_unicode_and_windows_drives() {
    assert_eq!(
        path_to_file_uri(Path::new(r"C:\Users\Alice\My Paper (é).pdf")),
        "file:///C:/Users/Alice/My%20Paper%20%28%C3%A9%29.pdf"
    );
    assert_eq!(
        path_to_file_uri(Path::new(r"\\?\D:\notes\a #1.txt")),
        "file:///D:/notes/a%20%231.txt"
    );
    assert_eq!(
        path_to_file_uri(Path::new(r"\\server\share\dir\file name.pdf")),
        "file://server/share/dir/file%20name.pdf"
    );
    assert_eq!(
        path_to_file_uri(Path::new("/home/alice/my paper (é).pdf")),
        "file:///home/alice/my%20paper%20%28%C3%A9%29.pdf"
    );
}

#[test]
fn stdio_fixture_prompt_parts_text_image_and_file() {
    let fixture = fixture_exe_path();
    let cwd = temp_dir("stdio-prompt-parts");
    let attached = cwd.join("my note (é).txt");
    std::fs::write(&attached, b"hello file").unwrap();

    // 1. Agent WITH image capability receives text + image + resource_link.
    let mut spec = AcpCommandSpec::new(&fixture, &cwd);
    spec.argv = vec!["--serve-acp".to_string()];
    spec.env_overrides
        .insert("ZN_TEST_IMAGE_CAP".to_string(), "1".to_string());
    let mut handle = spawn_session_worker(SessionLaunchConfig {
        command: spec,
        client: ClientConfig::default(),
        mcp_servers: vec![],
        restore: None,
    })
    .unwrap();
    let mut events = handle.take_events().unwrap();
    match recv_until(&mut events, Duration::from_secs(5), |e| {
        matches!(e, SessionEvent::Initialized { .. })
    }) {
        SessionEvent::Initialized { capabilities, .. } => {
            assert!(capabilities.prompt_capabilities.image);
        }
        _ => unreachable!(),
    }
    let _ = recv_until(&mut events, Duration::from_secs(5), |e| {
        matches!(e, SessionEvent::SessionReady { .. })
    });
    handle
        .prompt_parts(vec![
            PromptPart::Text("inspect-blocks".to_string()),
            PromptPart::Image {
                mime_type: "image/png".to_string(),
                data_base64: "iVBORw0KGgo=".to_string(),
            },
            PromptPart::File {
                path: attached.clone(),
                mime_type: Some("text/plain".to_string()),
            },
        ])
        .unwrap();
    let reply = match recv_until(&mut events, Duration::from_secs(5), |e| {
        matches!(e, SessionEvent::MessageChunk(_))
    }) {
        SessionEvent::MessageChunk(s) => s,
        _ => unreachable!(),
    };
    let blocks: Vec<Value> = serde_json::from_str(&reply).unwrap();
    assert_eq!(blocks.len(), 3);
    assert_eq!(blocks[0]["type"], "text");
    assert_eq!(blocks[0]["text"], "inspect-blocks");
    assert_eq!(blocks[1]["type"], "image");
    assert_eq!(blocks[1]["mimeType"], "image/png");
    assert_eq!(blocks[1]["data"], "iVBORw0KGgo=");
    assert_eq!(blocks[2]["type"], "resource_link");
    assert_eq!(blocks[2]["name"], "my note (é).txt");
    assert_eq!(blocks[2]["mimeType"], "text/plain");
    assert_eq!(blocks[2]["size"], 10);
    assert!(
        blocks[2]["uri"]
            .as_str()
            .unwrap()
            .ends_with("my%20note%20%28%C3%A9%29.txt"),
        "uri: {}",
        blocks[2]["uri"]
    );
    assert!(handle.join().unwrap().error.is_none());

    // 2. Agent WITHOUT image capability omits inline Image block and keeps Text + File.
    let mut spec = AcpCommandSpec::new(&fixture, &cwd);
    spec.argv = vec!["--serve-acp".to_string()];
    let mut handle = spawn_session_worker(SessionLaunchConfig {
        command: spec,
        client: ClientConfig::default(),
        mcp_servers: vec![],
        restore: None,
    })
    .unwrap();
    let mut events = handle.take_events().unwrap();
    match recv_until(&mut events, Duration::from_secs(5), |e| {
        matches!(e, SessionEvent::Initialized { .. })
    }) {
        SessionEvent::Initialized { capabilities, .. } => {
            assert!(!capabilities.prompt_capabilities.image);
        }
        _ => unreachable!(),
    }
    let _ = recv_until(&mut events, Duration::from_secs(5), |e| {
        matches!(e, SessionEvent::SessionReady { .. })
    });
    handle
        .prompt_parts(vec![
            PromptPart::Text("inspect-blocks".to_string()),
            PromptPart::Image {
                mime_type: "image/png".to_string(),
                data_base64: "iVBORw0KGgo=".to_string(),
            },
            PromptPart::File {
                path: attached.clone(),
                mime_type: Some("text/plain".to_string()),
            },
        ])
        .unwrap();
    let reply = match recv_until(&mut events, Duration::from_secs(5), |e| {
        matches!(e, SessionEvent::MessageChunk(_))
    }) {
        SessionEvent::MessageChunk(s) => s,
        _ => unreachable!(),
    };
    let blocks: Vec<Value> = serde_json::from_str(&reply).unwrap();
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks[0]["type"], "text");
    assert_eq!(blocks[1]["type"], "resource_link");
    assert!(handle.join().unwrap().error.is_none());

    let _ = std::fs::remove_dir_all(&cwd);
}

#[cfg(windows)]
fn process_is_alive(pid: u32) -> bool {
    let output = std::process::Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH"])
        .output();
    match output {
        Ok(out) => {
            let text = String::from_utf8_lossy(&out.stdout);
            text.contains(&pid.to_string())
        }
        Err(_) => false,
    }
}

#[cfg(unix)]
fn process_is_alive(pid: u32) -> bool {
    std::path::Path::new(&format!("/proc/{pid}")).exists()
        || std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .status()
            .is_ok_and(|s| s.success())
}

// ---------------------------------------------------------------------------
// Questions (`elicitation/create`)
// ---------------------------------------------------------------------------

fn form(id: u64, message: &str, schema: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "elicitation/create",
        "params": {
            "sessionId": "sess-stdio-1",
            "mode": "form",
            "message": message,
            "requestedSchema": schema
        }
    })
}

/// A worker on the fixture assistant that was asked to send `script`.
fn asking(label: &str, questions: bool, script: Value) -> (SessionWorkerHandle, SessionEventReceiver) {
    let mut spec = AcpCommandSpec::new(fixture_exe_path(), temp_dir(label));
    spec.argv = vec!["--serve-acp".to_string()];
    let mut handle = spawn_session_worker(SessionLaunchConfig {
        command: spec,
        client: ClientConfig {
            questions,
            ..ClientConfig::default()
        },
        mcp_servers: vec![],
        restore: None,
    })
    .unwrap();
    let mut events = handle.take_events().unwrap();
    recv_until(&mut events, Duration::from_secs(5), |e| {
        matches!(e, SessionEvent::SessionReady { .. })
    });
    handle.prompt(format!("ask-json:{script}")).unwrap();
    (handle, events)
}

fn next_question(events: &mut SessionEventReceiver) -> (u64, Question) {
    match recv_until(events, Duration::from_secs(5), |e| {
        matches!(e, SessionEvent::QuestionAsked { .. })
    }) {
        SessionEvent::QuestionAsked {
            request_id,
            question,
        } => (request_id, question),
        _ => unreachable!(),
    }
}

/// Everything the fixture said it got back, and the events up to the end of the turn.
fn turn_end(events: &mut SessionEventReceiver) -> (String, Vec<SessionEvent>) {
    let mut said = String::new();
    let mut seen = Vec::new();
    recv_until(events, Duration::from_secs(5), |e| {
        if let SessionEvent::MessageChunk(chunk) = e {
            said.push_str(chunk);
        }
        seen.push(e.clone());
        matches!(e, SessionEvent::PromptComplete { .. })
    });
    (said, seen)
}

fn got(said: &str, id: u64) -> Value {
    let prefix = format!("answer {id}: ");
    let line = said
        .lines()
        .find_map(|l| l.strip_prefix(&prefix))
        .unwrap_or_else(|| panic!("no answer for {id} in {said:?}"));
    serde_json::from_str(line).unwrap()
}

fn closed(events: &[SessionEvent]) -> Vec<(u64, QuestionAnswer)> {
    events
        .iter()
        .filter_map(|e| match e {
            SessionEvent::QuestionClosed { request_id, answer } => {
                Some((*request_id, answer.clone()))
            }
            _ => None,
        })
        .collect()
}

#[test]
fn form_elicitation_is_advertised_only_when_the_host_shows_questions() {
    let advertised = |questions| {
        let config = ClientConfig {
            questions,
            ..ClientConfig::default()
        };
        serde_json::to_value(config.to_client_capabilities()).unwrap()
    };
    assert_eq!(advertised(true)["elicitation"], json!({ "form": {} }));
    assert_eq!(advertised(false).get("elicitation"), None);
}

#[test]
fn several_questions_wait_and_each_gets_its_one_answer() {
    let schema = json!({
        "type": "object",
        "properties": {
            "zeta": {
                "type": "string",
                "title": "Colour",
                "oneOf": [
                    { "const": "r", "title": "Red", "description": "warm" },
                    { "const": "b", "title": "Blue" }
                ],
                "default": "b"
            },
            "alpha": { "type": "array", "items": { "type": "string", "enum": ["x", "y"] }, "maxItems": 2 },
            "count": { "type": "integer", "minimum": 1, "maximum": 9 },
            "ratio": { "type": "number" },
            "sure": { "type": "boolean" },
            "note": { "type": "string", "maxLength": 20 }
        },
        "required": ["zeta"]
    });
    let (handle, mut events) = asking(
        "ask-three",
        true,
        json!([
            form(500, "Which?", schema.clone()),
            form(501, "Second", schema.clone()),
            form(502, "Third", schema)
        ]),
    );
    let (first, question) = next_question(&mut events);
    assert_eq!(question.message, "Which?");
    let keys: Vec<&str> = question.fields.iter().map(|f| f.key.as_str()).collect();
    assert_eq!(keys, ["zeta", "alpha", "count", "ratio", "sure", "note"]);
    assert!(question.fields[0].required && !question.fields[1].required);
    match &question.fields[0].kind {
        QuestionFieldKind::Choice { options, default } => {
            assert_eq!(options[0].title, "Red");
            assert_eq!(options[0].description.as_deref(), Some("warm"));
            assert_eq!(default.as_deref(), Some("b"));
        }
        other => panic!("expected a choice, got {other:?}"),
    }
    let second = next_question(&mut events).0;
    let third = next_question(&mut events).0;

    let content = json!({ "zeta": "r", "alpha": ["x"], "count": 3, "sure": false });
    let accept = QuestionAnswer::Accept(content.as_object().unwrap().clone());
    handle.answer_question(third, QuestionAnswer::Cancel).unwrap();
    handle.answer_question(first, accept.clone()).unwrap();
    // A second answer and an unknown question are ignored.
    handle.answer_question(first, QuestionAnswer::Decline).unwrap();
    handle.answer_question(999, QuestionAnswer::Decline).unwrap();
    handle.answer_question(second, QuestionAnswer::Decline).unwrap();

    let (said, seen) = turn_end(&mut events);
    assert_eq!(got(&said, 500), json!({ "action": "accept", "content": content }));
    assert_eq!(got(&said, 501), json!({ "action": "decline" }));
    assert_eq!(got(&said, 502), json!({ "action": "cancel" }));
    assert_eq!(
        closed(&seen),
        [
            (third, QuestionAnswer::Cancel),
            (first, accept),
            (second, QuestionAnswer::Decline)
        ]
    );
    handle.join().unwrap();
}

fn yes_no() -> Value {
    json!({ "type": "object", "properties": { "ok": { "type": "boolean" } } })
}

#[test]
fn stopping_answers_every_waiting_question_with_cancel() {
    let (handle, mut events) = asking(
        "ask-stop",
        true,
        json!([form(500, "One", yes_no()), form(501, "Two", yes_no())]),
    );
    let first = next_question(&mut events).0;
    let second = next_question(&mut events).0;
    handle.cancel().unwrap();
    let (said, seen) = turn_end(&mut events);
    assert_eq!(got(&said, 500), json!({ "action": "cancel" }));
    assert_eq!(got(&said, 501), json!({ "action": "cancel" }));
    assert_eq!(
        closed(&seen),
        [(first, QuestionAnswer::Cancel), (second, QuestionAnswer::Cancel)]
    );
    handle.join().unwrap();
}

#[test]
fn disconnecting_answers_the_waiting_question() {
    let (handle, mut events) = asking("ask-leave", true, json!([form(500, "One", yes_no())]));
    let id = next_question(&mut events).0;
    handle.shutdown().unwrap();
    let mut seen = Vec::new();
    recv_until(&mut events, Duration::from_secs(5), |e| {
        seen.push(e.clone());
        matches!(e, SessionEvent::Closed(_))
    });
    assert_eq!(closed(&seen), [(id, QuestionAnswer::Cancel)]);
}

#[test]
fn a_question_the_assistant_cancels_is_withdrawn() {
    let (handle, mut events) = asking(
        "ask-withdraw",
        true,
        json!([
            form(500, "One", yes_no()),
            { "jsonrpc": "2.0", "method": "$/cancel_request", "params": { "requestId": 500 } }
        ]),
    );
    let id = next_question(&mut events).0;
    let (said, seen) = turn_end(&mut events);
    assert_eq!(got(&said, 500), json!({ "action": "cancel" }));
    assert_eq!(closed(&seen), [(id, QuestionAnswer::Cancel)]);
    handle.join().unwrap();
}

#[test]
fn requests_zinc_cannot_show_are_refused_without_ending_the_session() {
    let object = |properties: Value, required: Value| json!({ "type": "object", "properties": properties, "required": required });
    let many_fields: serde_json::Map<String, Value> = (0..17)
        .map(|i| (format!("f{i}"), json!({ "type": "boolean" })))
        .collect();
    let many_options: Vec<String> = (0..41).map(|i| i.to_string()).collect();
    let text = json!({ "type": "string" });
    let refused = [
        form(1, "unknown required type", object(json!({ "a": { "type": "color" } }), json!(["a"]))),
        form(2, "nested items", object(json!({ "a": { "type": "array", "items": { "type": "object" } } }), json!(["a"]))),
        form(3, "too many fields", object(Value::Object(many_fields), json!([]))),
        form(4, "too many options", object(json!({ "a": { "type": "string", "enum": many_options } }), json!([]))),
        form(5, "long value", object(json!({ "a": { "type": "string", "enum": ["v".repeat(501)] } }), json!([]))),
        form(6, "long name", object(json!({ "k".repeat(129): text }), json!([]))),
        form(7, "required without schema", object(json!({}), json!(["ghost"]))),
        form(8, "garbage", json!({ "type": "object", "properties": 5 })),
        form(9, "Sign in", object(json!({ "password": text }), json!([]))),
        form(10, "Paste your API key", object(json!({ "value": text }), json!([]))),
        form(11, "marked", object(json!({ "v": { "type": "string", "_meta": { "vendor": { "isSecret": true } } } }), json!([]))),
        json!({ "jsonrpc": "2.0", "id": 12, "method": "elicitation/create", "params": {
            "sessionId": "sess-stdio-1", "mode": "url", "message": "Open", "elicitationId": "e", "url": "https://example.com" } }),
        json!({ "jsonrpc": "2.0", "id": 13, "method": "elicitation/create", "params": {
            "sessionId": "sess-stdio-1", "mode": "wizard", "message": "?" } }),
        json!({ "jsonrpc": "2.0", "id": 14, "method": "elicitation/create", "params": {
            "sessionId": "someone-else", "mode": "form", "message": "?", "requestedSchema": yes_no() } }),
        json!({ "jsonrpc": "2.0", "id": 15, "method": "elicitation/create", "params": {
            "requestId": 1, "mode": "form", "message": "?", "requestedSchema": yes_no() } }),
    ];
    // What can be shown of an oversized or partly unknown request still is.
    let shown = form(
        100,
        &"é".repeat(5000),
        object(
            json!({ "keep": { "type": "boolean" }, "odd": { "type": "color" } }),
            json!([]),
        ),
    );
    let mut script = refused.to_vec();
    script.push(shown);
    let (handle, mut events) = asking("ask-refused", true, Value::Array(script));
    let (id, question) = next_question(&mut events);
    assert!(question.message.len() <= zn_chat_acp::question::MAX_MESSAGE_BYTES + '…'.len_utf8());
    assert_eq!(question.fields.len(), 1);
    assert_eq!(question.fields[0].key, "keep");
    handle.answer_question(id, QuestionAnswer::Decline).unwrap();
    let (said, _) = turn_end(&mut events);
    for request in 1..=15 {
        assert_eq!(got(&said, request)["code"], -32602, "request {request}");
    }
    assert_eq!(got(&said, 100), json!({ "action": "decline" }));
    handle.join().unwrap();
}

#[test]
fn a_host_that_shows_no_questions_refuses_them() {
    let (handle, mut events) = asking("ask-off", false, json!([form(500, "One", yes_no())]));
    let (said, seen) = turn_end(&mut events);
    assert_eq!(got(&said, 500)["code"], -32602);
    assert!(!seen.iter().any(|e| matches!(e, SessionEvent::QuestionAsked { .. })));
    handle.join().unwrap();
}

#[test]
fn a_helper_session_answers_one_question_and_takes_pictures_only_if_it_can_see() {
    use std::sync::atomic::AtomicBool;
    use zn_chat_acp::helper::{self, Helper, HelperError};

    let cwd = std::env::temp_dir();
    let helper_with = |env: &[(&str, &str)]| {
        let mut command = AcpCommandSpec::new(fixture_exe_path(), &cwd);
        command.argv = vec!["--serve-acp".to_string()];
        for (name, value) in env {
            command
                .env_overrides
                .insert((*name).to_owned(), (*value).to_owned());
        }
        Helper {
            command,
            settings: Vec::new(),
            session_meta: None,
            timeout: Duration::from_secs(20),
        }
    };
    let go = AtomicBool::new(false);
    let picture = || {
        vec![
            PromptPart::Text("inspect-blocks".to_owned()),
            PromptPart::Image {
                mime_type: "image/png".to_owned(),
                data_base64: "iVBORw0KGgo=".to_owned(),
            },
        ]
    };

    let answer = helper::ask(&helper_with(&[("ZN_TEST_IMAGE_CAP", "1")]), picture(), &go)
        .expect("an answer");
    assert!(answer.contains("iVBORw0KGgo="), "{answer}");
    assert_eq!(
        helper::ask(&helper_with(&[]), picture(), &go),
        Err(HelperError::NoPictures)
    );

    let stopped = AtomicBool::new(true);
    assert_eq!(
        helper::ask(&helper_with(&[]), picture(), &stopped),
        Err(HelperError::Stopped)
    );

    // Listing what it offers asks it nothing.
    let offered = helper::options(&helper_with(&[("ZN_TEST_CONFIG", "rich")]), &go).expect("options");
    assert!(
        offered
            .iter()
            .any(|o| matches!(o.kind, ConfigOptionKindSummary::Select { .. })),
        "{offered:?}"
    );
}

#[test]
fn an_agent_that_never_answers_can_still_be_closed() {
    for ignores in ["start", "session"] {
        let cwd = std::env::current_dir().unwrap();
        let mut spec = AcpCommandSpec::new(fixture_exe_path(), &cwd);
        spec.argv = vec!["--serve-acp".to_string()];
        spec.env_overrides.insert("ZN_TEST_IGNORES".to_string(), ignores.to_string());
        let handle = spawn_session_worker(SessionLaunchConfig {
            command: spec,
            client: ClientConfig::default(),
            mcp_servers: vec![],
            restore: None,
        })
        .unwrap();
        std::thread::sleep(Duration::from_millis(300));
        let (done, closed) = std::sync::mpsc::channel();
        std::thread::spawn(move || done.send(handle.join()));
        let report = closed.recv_timeout(Duration::from_secs(20)).expect(ignores).unwrap();
        assert!(report.error.is_none(), "{ignores}: {report:?}");
    }
}
