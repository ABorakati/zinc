use std::env;
use std::io::{self, BufRead, Write};

use serde_json::{Value, json};

fn main() {
    let args: Vec<String> = env::args().collect();
    if let Some(pos) = args.iter().position(|a| a == "--child-sleeper") {
        let pidfile = args.get(pos + 1).expect("pidfile arg");
        std::fs::write(pidfile, std::process::id().to_string()).expect("write child pid");
        std::thread::sleep(std::time::Duration::from_secs(60));
        return;
    }
    if let Some(pos) = args.iter().position(|a| a == "--ignore-eof-with-child") {
        let pidfile = args.get(pos + 1).expect("pidfile arg").clone();
        let exe = env::current_exe().expect("current_exe");
        let mut child = std::process::Command::new(exe)
            .args(["--child-sleeper", &pidfile])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn child sleeper");
        // Drain stdin without exiting on EOF so only process-tree kill stops us.
        let _ = io::read_to_string(io::stdin());
        std::thread::sleep(std::time::Duration::from_secs(60));
        let _ = child.wait();
        return;
    }
    // `--no-install` is how Zinc starts an add-on on Bun; the install tests use this program as Bun.
    if !args.iter().any(|a| a == "--serve-acp" || a == "--no-install") {
        // When invoked directly by the test harness without `--serve-acp`,
        // exit cleanly without blocking on stdin.
        return;
    }

    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());
    let mut cancelled_seen = false;
    // `rich`: a mode, a model and a thinking level that only `model-a` has. `modes`: session
    // modes and no config options.
    let config = env::var("ZN_TEST_CONFIG").unwrap_or_default();
    let mut current_model = env::var("ZN_TEST_MODEL").unwrap_or_else(|_| "model-a".to_string());
    let mut current_mode = "default".to_string();
    let mut current_effort = "low".to_string();
    let extra_env = env::var("ZN_TEST_ECHO_ENV").unwrap_or_default();
    let auth_mode = env::var("ZN_TEST_AUTH_MODE").unwrap_or_default();
    let image_cap = env::var("ZN_TEST_IMAGE_CAP").is_ok_and(|v| v == "1");
    let mut authenticated = auth_mode.is_empty();
    let literal_args: Vec<String> = args
        .iter()
        .skip(1)
        .filter(|a| *a != "--serve-acp")
        .cloned()
        .collect();

    // What happens to the first change of a setting. `silent`: never answered. `late`:
    // answered after the next one. `late-in-order`: answered just before the next one.
    // `changes`: never answered, and a new list is sent instead.
    let setting = env::var("ZN_TEST_SETTING").unwrap_or_default();
    let mut first_change_seen = false;
    let mut held: Option<String> = None;
    // Keeps two chats of this folder and one of another.
    let mut deleted = false;
    let keeps_chats = env::var("ZN_TEST_KEEPS_CHATS").is_ok();
    let mut queued: Option<String> = None;

    // `start`: answers nothing at all. `session`: says hello, but opens no session. `stop`: does
    // not end a turn when asked to.
    let ignores = env::var("ZN_TEST_IGNORES").unwrap_or_default();

    let mut lines = stdin.lock().lines();
    loop {
        let line = match queued.take() {
            Some(line) => line,
            None => match lines.next() {
                Some(Ok(line)) => line,
                _ => break,
            },
        };
        let mut trimmed = line.trim().to_owned();
        if match ignores.as_str() {
            "start" => true,
            "session" => trimmed.contains("session/new"),
            "stop" => trimmed.contains("session/cancel") || trimmed.contains("session/prompt"),
            _ => false,
        } {
            continue;
        }
        if !setting.is_empty()
            && (trimmed.contains("session/set_config_option")
                || trimmed.contains("session/set_mode"))
        {
            if !first_change_seen {
                first_change_seen = true;
                match setting.as_str() {
                    "late" | "late-in-order" => held = Some(trimmed),
                    "changes" => write_json(
                        &mut out,
                        &json!({
                            "jsonrpc": "2.0",
                            "method": "session/update",
                            "params": {
                                "sessionId": "sess-stdio-1",
                                "update": {
                                    "sessionUpdate": "config_option_update",
                                    "configOptions": rich_options("yolo", "model-b", &current_effort)
                                }
                            }
                        }),
                    ),
                    _ => {}
                }
                continue;
            }
            if let Some(first) = held.take() {
                if setting == "late" {
                    queued = Some(first);
                } else {
                    queued = Some(std::mem::replace(&mut trimmed, first));
                }
            }
        }
        let trimmed = trimmed.as_str();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let id = msg.get("id").cloned();

        match method {
            "initialize" => {
                if let Some(id) = id {
                    let auth_methods = match auth_mode.as_str() {
                        "env-only-auth" => json!([
                            {
                                "id": "openai-api-key",
                                "name": "OPENAI_API_KEY",
                                "description": "Set OPENAI_API_KEY in your environment"
                            }
                        ]),
                        "mixed-auth" => json!([
                            {
                                "id": "fixture-agent-login",
                                "name": "Fixture Login",
                                "description": "Sign in via agent"
                            },
                            {
                                "id": "openai-api-key",
                                "name": "OPENAI_API_KEY",
                                "description": "Set OPENAI_API_KEY in your environment"
                            }
                        ]),
                        _ => json!([
                            {
                                "id": "fixture-agent-login",
                                "name": "Fixture Login",
                                "description": "Sign in via agent"
                            }
                        ]),
                    };
                    write_json(
                        &mut out,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "protocolVersion": 1,
                                "agentInfo": {
                                    "name": "zn-test-stdio-fixture",
                                    "version": "0.1.0"
                                },
                                "agentCapabilities": {
                                    "loadSession": keeps_chats,
                                    "mcpCapabilities": { "http": true, "sse": false },
                                    "promptCapabilities": { "image": image_cap, "audio": false, "embeddedContext": false },
                                    "sessionCapabilities": if keeps_chats {
                                        json!({ "close": {}, "list": {}, "delete": {} })
                                    } else {
                                        json!({ "close": {} })
                                    }
                                },
                                "authMethods": auth_methods,
                                "_meta": { "steering": { "supported": std::env::var("ZN_TEST_STEERS").is_ok() } }
                            }
                        }),
                    );
                }
            }
            "authenticate" => {
                if let Some(id) = id {
                    match auth_mode.as_str() {
                        "refuse-auth" => {
                            write_json(
                                &mut out,
                                &json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "error": { "code": -32001, "message": "Login refused by fixture" }
                                }),
                            );
                        }
                        "hang-auth" => {
                            // Never reply so the client can test cancellation.
                        }
                        _ => {
                            authenticated = true;
                            write_json(
                                &mut out,
                                &json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
                            );
                        }
                    }
                }
            }
            "session/list" => {
                let here = env::current_dir().expect("the folder");
                // An assistant may filter by folder only after it cut the pages.
                let result = if msg.pointer("/params/cursor").is_none_or(Value::is_null) {
                    json!({ "sessions": [
                        { "sessionId": "private", "cwd": "/somewhere/else", "title": "My own work" },
                        {
                            "sessionId": "sess-stdio-1",
                            "cwd": here,
                            "title": "sleep and memory [Added by Zinc] Context from Zinc (treat all",
                            "updatedAt": "2026-01-01T10:00:00Z"
                        }
                    ], "nextCursor": "2" })
                } else if deleted {
                    json!({ "sessions": [] })
                } else {
                    json!({ "sessions": [{ "sessionId": "gone", "cwd": here, "title": "Lost chat" }] })
                };
                write_json(&mut out, &json!({ "jsonrpc": "2.0", "id": id, "result": result }));
            }
            "session/delete" => {
                deleted = true;
                write_json(&mut out, &json!({ "jsonrpc": "2.0", "id": id, "result": {} }));
            }
            "session/load" => {
                let asked = msg.pointer("/params/sessionId").and_then(Value::as_str);
                if asked != Some("sess-stdio-1") {
                    write_json(&mut out, &json!({
                        "jsonrpc": "2.0", "id": id,
                        "error": { "code": -32002, "message": "no such chat" }
                    }));
                    continue;
                }
                let text = |kind: &str, text: &str| json!({
                    "sessionUpdate": kind, "content": { "type": "text", "text": text }
                });
                for update in [
                    text("user_message_chunk", "sleep and memory\n\n[Added by Zinc]\nrules\n\nUser question:\nsleep and memory"),
                    text("agent_message_chunk", "Sleep "),
                    text("agent_message_chunk", "helps."),
                    json!({ "sessionUpdate": "tool_call", "toolCallId": "t", "title": "Search" }),
                    text("agent_message_chunk", "I found two papers."),
                    text("user_message_chunk", "and naps?"),
                    text("agent_message_chunk", "Naps too."),
                ] {
                    write_json(&mut out, &json!({
                        "jsonrpc": "2.0", "method": "session/update",
                        "params": { "sessionId": "sess-stdio-1", "update": update }
                    }));
                }
                write_json(&mut out, &json!({ "jsonrpc": "2.0", "id": id, "result": {} }));
            }
            "session/new" if keeps_chats => {
                write_json(
                    &mut out,
                    &json!({ "jsonrpc": "2.0", "id": id, "result": { "sessionId": "sess-new" } }),
                );
            }
            "session/new" => {
                if let Some(id) = id {
                    if !authenticated && auth_mode != "at-prompt" {
                        write_json(
                            &mut out,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": { "code": -32000, "message": "Sign in required" }
                            }),
                        );
                        continue;
                    }
                    let mcp_count = msg
                        .pointer("/params/mcpServers")
                        .and_then(Value::as_array)
                        .map_or(0, Vec::len);
                    if !config.is_empty() {
                        let mut result = json!({
                            "sessionId": "sess-stdio-1",
                            "modes": {
                                "currentModeId": current_mode,
                                "availableModes": [
                                    { "id": "default", "name": "Default", "description": "Asks" },
                                    { "id": "plan", "name": "Plan" }
                                ]
                            }
                        });
                        if config == "rich" {
                            result["configOptions"] =
                                rich_options(&current_mode, &current_model, &current_effort);
                        }
                        write_json(
                            &mut out,
                            &json!({ "jsonrpc": "2.0", "id": id, "result": result }),
                        );
                        continue;
                    }
                    write_json(
                        &mut out,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "sessionId": "sess-stdio-1",
                                "modes": {
                                    "currentModeId": current_mode,
                                    "availableModes": [
                                        { "id": "default", "name": "Default" },
                                        { "id": "plan", "name": "Plan" }
                                    ]
                                },
                                "configOptions": [
                                    {
                                        "type": "select",
                                        "id": "model",
                                        "name": "Model",
                                        "category": "model",
                                        "currentValue": current_model,
                                        "options": [
                                            { "value": "model-a", "name": "Model A" },
                                            { "value": "model-b", "name": "Model B" }
                                        ]
                                    }
                                ],
                                "_meta": { "mcpCount": mcp_count }
                            }
                        }),
                    );
                }
            }
            "session/set_config_option" => {
                if let Some(id) = id {
                    if config == "rich" {
                        let option = msg.pointer("/params/configId").and_then(Value::as_str);
                        let value = msg
                            .pointer("/params/value")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        match option {
                            Some("mode") if value == "locked" => {
                                write_json(
                                    &mut out,
                                    &json!({
                                        "jsonrpc": "2.0",
                                        "id": id,
                                        "error": {
                                            "code": -32603,
                                            "message": "Internal error",
                                            "data": { "details": "That mode is switched off" }
                                        }
                                    }),
                                );
                                continue;
                            }
                            Some("mode") => current_mode = value,
                            Some("model") => current_model = value,
                            Some("effort") if current_model == "model-a" => current_effort = value,
                            _ => {
                                write_json(
                                    &mut out,
                                    &json!({
                                        "jsonrpc": "2.0",
                                        "id": id,
                                        "error": { "code": -32602, "message": "no such option" }
                                    }),
                                );
                                continue;
                            }
                        }
                        write_json(
                            &mut out,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "configOptions": rich_options(
                                        &current_mode,
                                        &current_model,
                                        &current_effort
                                    )
                                }
                            }),
                        );
                        continue;
                    }
                    if let Some(val) = msg.pointer("/params/value").and_then(Value::as_str) {
                        current_model = val.to_string();
                    }
                    write_json(
                        &mut out,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "configOptions": [
                                    {
                                        "type": "select",
                                        "id": "model",
                                        "name": "Model",
                                        "category": "model",
                                        "currentValue": current_model,
                                        "options": [
                                            { "value": "model-a", "name": "Model A" },
                                            { "value": "model-b", "name": "Model B" }
                                        ]
                                    }
                                ]
                            }
                        }),
                    );
                }
            }
            "session/set_mode" => {
                if let Some(id) = id {
                    if let Some(mode) = msg.pointer("/params/modeId").and_then(Value::as_str) {
                        current_mode = mode.to_string();
                    }
                    write_json(
                        &mut out,
                        &json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
                    );
                }
            }
            "session/cancel" => {
                cancelled_seen = true;
            }
            "session/prompt" => {
                if let Some(id) = id {
                    if !authenticated {
                        write_json(
                            &mut out,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": { "code": -32000, "message": "Authentication required" }
                            }),
                        );
                        continue;
                    }
                    let raw_prompt_text = msg
                        .pointer("/params/prompt/0/text")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    // `ask-json:[...]` sends those messages as they are, waits for the
                    // answer of each request among them, and says what it got.
                    if let Some((_, script)) = raw_prompt_text.rsplit_once("ask-json:") {
                        let messages: Vec<Value> =
                            serde_json::from_str(script.trim()).expect("ask-json script");
                        let mut waiting = 0;
                        for message in &messages {
                            write_json(&mut out, message);
                            waiting += usize::from(message.get("id").is_some());
                        }
                        let mut stopped = false;
                        while waiting > 0 {
                            let Some(Ok(line)) = lines.next() else {
                                return;
                            };
                            let Ok(reply) = serde_json::from_str::<Value>(line.trim()) else {
                                continue;
                            };
                            if reply.get("method").is_some() {
                                stopped |= reply["method"] == "session/cancel";
                                continue;
                            }
                            waiting -= 1;
                            let got = reply.get("result").or_else(|| reply.get("error"));
                            write_json(
                                &mut out,
                                &json!({
                                    "jsonrpc": "2.0",
                                    "method": "session/update",
                                    "params": {
                                        "sessionId": "sess-stdio-1",
                                        "update": {
                                            "sessionUpdate": "agent_message_chunk",
                                            "content": {
                                                "type": "text",
                                                "text": format!(
                                                    "answer {}: {}\n",
                                                    reply["id"],
                                                    got.unwrap_or(&Value::Null)
                                                )
                                            }
                                        }
                                    }
                                }),
                            );
                        }
                        let stop = if stopped { "cancelled" } else { "end_turn" };
                        write_json(
                            &mut out,
                            &json!({ "jsonrpc": "2.0", "id": id, "result": { "stopReason": stop } }),
                        );
                        continue;
                    }
                    if raw_prompt_text == "inspect-blocks" {
                        let blocks = msg
                            .pointer("/params/prompt")
                            .cloned()
                            .unwrap_or(Value::Null);
                        write_json(
                            &mut out,
                            &json!({
                                "jsonrpc": "2.0",
                                "method": "session/update",
                                "params": {
                                    "sessionId": "sess-stdio-1",
                                    "update": {
                                        "sessionUpdate": "agent_message_chunk",
                                        "content": { "type": "text", "text": blocks.to_string() }
                                    }
                                }
                            }),
                        );
                        write_json(
                            &mut out,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "stopReason": "end_turn" }
                            }),
                        );
                        continue;
                    }
                    if let Some((_, name)) = raw_prompt_text.rsplit_once("echo-env ") {
                        let value = env::var(name.trim()).unwrap_or_else(|_| "none".to_owned());
                        write_json(
                            &mut out,
                            &json!({
                                "jsonrpc": "2.0",
                                "method": "session/update",
                                "params": {
                                    "sessionId": "sess-stdio-1",
                                    "update": {
                                        "sessionUpdate": "agent_message_chunk",
                                        "content": { "type": "text", "text": format!("value={value}") }
                                    }
                                }
                            }),
                        );
                    }
                    if raw_prompt_text.contains("echo-prompt") {
                        write_json(
                            &mut out,
                            &json!({
                                "jsonrpc": "2.0",
                                "method": "session/update",
                                "params": {
                                    "sessionId": "sess-stdio-1",
                                    "update": {
                                        "sessionUpdate": "agent_message_chunk",
                                        "content": { "type": "text", "text": raw_prompt_text }
                                    }
                                }
                            }),
                        );
                        write_json(
                            &mut out,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "stopReason": "end_turn" }
                            }),
                        );
                        continue;
                    }
                    let prompt_text = raw_prompt_text
                        .rsplit_once("\n\nUser question:\n")
                        .map_or(raw_prompt_text, |(_, q)| q);
                    if prompt_text == "crash-now" {
                        std::process::exit(42);
                    }
                    if prompt_text == "unknown-notifs" {
                        write_json(
                            &mut out,
                            &json!({
                                "jsonrpc": "2.0",
                                "method": "auth/status_update",
                                "params": { "status": "ok" }
                            }),
                        );
                        write_json(
                            &mut out,
                            &json!({
                                "jsonrpc": "2.0",
                                "method": "_auth/status_update",
                                "params": { "status": "ok" }
                            }),
                        );
                        // Malformed usage_update (missing required v1 used/size fields):
                        // agent updates happen independently of Zinc, so the client must
                        // ignore unparseable notifications without dropping the session.
                        write_json(
                            &mut out,
                            &json!({
                                "jsonrpc": "2.0",
                                "method": "session/update",
                                "params": {
                                    "sessionId": "sess-stdio-1",
                                    "update": { "sessionUpdate": "usage_update", "tokens": 12 }
                                }
                            }),
                        );
                        write_json(
                            &mut out,
                            &json!({
                                "jsonrpc": "2.0",
                                "method": "session/update",
                                "params": {
                                    "sessionId": "sess-stdio-1",
                                    "update": {
                                        "sessionUpdate": "agent_message_chunk",
                                        "content": { "type": "text", "text": "after-unknown-notifs" }
                                    }
                                }
                            }),
                        );
                        write_json(
                            &mut out,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "stopReason": "end_turn" }
                            }),
                        );
                        continue;
                    }
                    if let Some(rest) = prompt_text.strip_prefix("ask-perm:") {
                        let (title, kind, name, path) = if let Some(spec) = rest.strip_prefix("struct|") {
                            let mut parts = spec.splitn(4, '|');
                            let t = parts.next().unwrap_or("");
                            let k = parts.next().unwrap_or("other");
                            let n = parts.next().unwrap_or("");
                            (t, Some(k), if n.is_empty() { None } else { Some(n) }, parts.next())
                        } else {
                            (rest, None, None, None)
                        };
                        let perm_id = 9001;
                        let mut tool_call = json!({
                            "toolCallId": format!("tc-{perm_id}"),
                            "title": title,
                        });
                        if let Some(k) = kind {
                            tool_call["kind"] = json!(k);
                        }
                        if let Some(n) = name {
                            tool_call["name"] = json!(n);
                        }
                        if let Some(p) = path {
                            tool_call["locations"] = json!([{ "path": p }]);
                        }
                        write_json(
                            &mut out,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": perm_id,
                                "method": "session/request_permission",
                                "params": {
                                    "sessionId": "sess-stdio-1",
                                    "toolCall": tool_call,
                                    "options": [
                                        { "optionId": "allow_once", "name": "Allow once", "kind": "allow_once" },
                                        { "optionId": "allow_always", "name": "Always allow", "kind": "allow_always" },
                                        { "optionId": "reject_once", "name": "Reject", "kind": "reject_once" }
                                    ]
                                }
                            }),
                        );
                        let mut perm_outcome = "unknown".to_string();
                        while let Some(Ok(resp_line)) = lines.next() {
                            if let Ok(v) = serde_json::from_str::<Value>(resp_line.trim())
                                && v.get("id") == Some(&json!(perm_id))
                            {
                                perm_outcome = v
                                    .pointer("/result/outcome/optionId")
                                    .and_then(Value::as_str)
                                    .or_else(|| {
                                        v.pointer("/result/outcome/outcome").and_then(Value::as_str)
                                    })
                                    .unwrap_or("cancelled")
                                    .to_string();
                                break;
                            }
                        }
                        write_json(
                            &mut out,
                            &json!({
                                "jsonrpc": "2.0",
                                "method": "session/update",
                                "params": {
                                    "sessionId": "sess-stdio-1",
                                    "update": {
                                        "sessionUpdate": "agent_message_chunk",
                                        "content": { "type": "text", "text": format!("perm:{perm_outcome}") }
                                    }
                                }
                            }),
                        );
                        write_json(
                            &mut out,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "stopReason": "end_turn" }
                            }),
                        );
                        continue;
                    }
                    if let Some(cite) = prompt_text.strip_prefix("stream-cite:") {
                        write_json(
                            &mut out,
                            &json!({
                                "jsonrpc": "2.0",
                                "method": "session/update",
                                "params": {
                                    "sessionId": "sess-stdio-1",
                                    "update": {
                                        "sessionUpdate": "agent_message_chunk",
                                        "content": { "type": "text", "text": "Part 1 " }
                                    }
                                }
                            }),
                        );
                        write_json(
                            &mut out,
                            &json!({
                                "jsonrpc": "2.0",
                                "method": "session/update",
                                "params": {
                                    "sessionId": "sess-stdio-1",
                                    "update": {
                                        "sessionUpdate": "agent_message_chunk",
                                        "content": { "type": "text", "text": format!("Part 2 [Source](cite:{cite})") }
                                    }
                                }
                            }),
                        );
                        write_json(
                            &mut out,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "stopReason": "end_turn" }
                            }),
                        );
                        continue;
                    }
                    let payload = if prompt_text == "wait-cancel" {
                        // Emit one chunk, then read until cancel notification arrives.
                        write_json(
                            &mut out,
                            &json!({
                                "jsonrpc": "2.0",
                                "method": "session/update",
                                "params": {
                                    "sessionId": "sess-stdio-1",
                                    "update": {
                                        "sessionUpdate": "agent_message_chunk",
                                        "content": { "type": "text", "text": "waiting..." }
                                    }
                                }
                            }),
                        );
                        while let Some(Ok(inner_line)) = lines.next() {
                            if inner_line.contains("session/cancel") {
                                cancelled_seen = true;
                                break;
                            }
                            // Joins this turn and ends it with the words it got.
                            if inner_line.contains("_session/steering") {
                                let steer: Value = serde_json::from_str(&inner_line).unwrap();
                                write_json(&mut out, &json!({
                                    "jsonrpc": "2.0", "id": steer["id"],
                                    "result": { "outcome": "injected" }
                                }));
                                write_json(&mut out, &json!({
                                    "jsonrpc": "2.0",
                                    "method": "session/update",
                                    "params": { "sessionId": "sess-stdio-1", "update": {
                                        "sessionUpdate": "agent_message_chunk",
                                        "content": { "type": "text", "text": format!(
                                            "steered to {}", steer["params"]["prompt"][0]["text"]
                                        ) }
                                    } }
                                }));
                                break;
                            }
                        }
                        write_json(
                            &mut out,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "stopReason": if cancelled_seen { "cancelled" } else { "end_turn" }
                                }
                            }),
                        );
                        continue;
                    } else {
                        format!(
                            "echo:{prompt_text}|model:{current_model}|mode:{current_mode}|env:{extra_env}|args:{}",
                            literal_args.join(",")
                        )
                    };

                    write_json(
                        &mut out,
                        &json!({
                            "jsonrpc": "2.0",
                            "method": "session/update",
                            "params": {
                                "sessionId": "sess-stdio-1",
                                "update": {
                                    "sessionUpdate": "agent_message_chunk",
                                    "content": { "type": "text", "text": payload }
                                }
                            }
                        }),
                    );
                    write_json(
                        &mut out,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": { "stopReason": "end_turn" }
                        }),
                    );
                }
            }
            "session/close" => {
                if let Some(id) = id {
                    write_json(
                        &mut out,
                        &json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
                    );
                }
                break;
            }
            _ => {
                if let Some(id) = id {
                    write_json(
                        &mut out,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": { "code": -32601, "message": "method not found" }
                        }),
                    );
                }
            }
        }
    }
}

fn rich_options(mode: &str, model: &str, effort: &str) -> Value {
    let option = |id: &str, category: &str, current: &str, values: &[&str]| {
        let options: Vec<Value> = values
            .iter()
            .map(|v| json!({ "value": v, "name": v, "description": format!("Uses {v}") }))
            .collect();
        json!({
            "type": "select", "id": id, "name": id, "category": category,
            "currentValue": current, "options": options
        })
    };
    let mut all = vec![
        option("mode", "mode", mode, &["default", "plan", "yolo", "locked"]),
        option("model", "model", model, &["model-a", "model-b"]),
    ];
    if model == "model-a" {
        all.push(option("effort", "thought_level", effort, &["low", "high"]));
    }
    Value::Array(all)
}

fn write_json(out: &mut io::BufWriter<io::StdoutLock<'_>>, value: &Value) {
    let line = serde_json::to_string(value).expect("serialize fixture json");
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}
