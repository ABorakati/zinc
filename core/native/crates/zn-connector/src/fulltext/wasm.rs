//! Host-bridge interface, ABI envelope & candidate parsing for `fulltext.wasm` (`core/src/fulltext/wasm.ts`).
//!
//! Pure Rust and `wasm32-unknown-unknown` clean: no direct `wasmtime` dependency. Native N-API
//! or browser Wasm hosts implement [`FulltextEngineBackend`] to bridge `fx_step`, `fx_inspect`,
//! `fx_login_state`, and `fx_reset` across the ABI boundary.

use std::collections::BTreeMap;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::fulltext::host::{InspectMeta, Inspection, LoginState, StepIn, StepOut};

pub const ABI_VERSION: u32 = 1;

pub const REQUIRED_EXPORTS: &[&str] = &[
    "memory",
    "fx_abi_version",
    "fx_alloc",
    "fx_free",
    "fx_inspect",
    "fx_step",
    "fx_reset",
    "fx_last_panic",
    "fx_login_state",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineTrap {
    pub message: String,
    pub panic: String,
}

impl EngineTrap {
    pub fn new(message: impl Into<String>, panic: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            panic: panic.into(),
        }
    }
}

impl std::fmt::Display for EngineTrap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for EngineTrap {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineError {
    pub code: String,
    pub message: String,
}

impl EngineError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

impl std::fmt::Display for EngineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for EngineError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineBridgeError {
    Trap(EngineTrap),
    Error(EngineError),
}

impl std::fmt::Display for EngineBridgeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Trap(t) => t.fmt(f),
            Self::Error(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for EngineBridgeError {}

/// Pack `(ptr, len)` into the `u64` ABI return word (`(ptr << 32) | len`).
#[inline]
pub const fn pack_u64(ptr: u32, len: u32) -> u64 {
    ((ptr as u64) << 32) | (len as u64)
}

/// Unpack a `u64` ABI return word into `(ptr, len)`.
#[inline]
pub const fn unpack_u64(packed: u64) -> (u32, u32) {
    ((packed >> 32) as u32, (packed & 0xffff_ffff) as u32)
}

/// Parse an ABI envelope (`{"ok": ...}` or `{"err": {"code": ..., "message": ...}}`).
pub fn parse_envelope<T: DeserializeOwned>(raw: &str) -> Result<T, EngineError> {
    if raw.is_empty() {
        return Err(EngineError::new(
            "empty_result",
            "export returned an empty buffer",
        ));
    }
    let val: Value = serde_json::from_str(raw)
        .map_err(|e| EngineError::new("bad_result", format!("invalid JSON: {e}")))?;
    let Some(obj) = val.as_object() else {
        return Err(EngineError::new(
            "bad_result",
            "result is not a JSON object",
        ));
    };
    if let Some(err) = obj.get("err")
        && !err.is_null()
    {
        let code = err
            .get("code")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("error")
            .to_owned();
        let message = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        return Err(EngineError::new(code, message));
    }
    let Some(ok) = obj.get("ok") else {
        return Err(EngineError::new(
            "bad_result",
            "envelope has neither ok nor err",
        ));
    };
    serde_json::from_value(ok.clone())
        .map_err(|e| EngineError::new("bad_result", format!("failed to decode ok payload: {e}")))
}

/// Parse `fx_last_panic()` UTF-8 payload (`{"message": "..."}` or plain string).
pub fn parse_last_panic(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    if let Ok(val) = serde_json::from_str::<Value>(raw)
        && let Some(msg) = val.get("message").and_then(Value::as_str)
    {
        return msg.to_owned();
    }
    raw.to_owned()
}

/// Parsed candidate link/source extracted from an engine `Inspection` payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candidate {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, Value>,
}

/// Extract normalized candidate links from an [`Inspection`] object (`candidates` / `links` / `urls`).
pub fn parse_candidates(inspection: &Inspection) -> Vec<Candidate> {
    let mut out = Vec::new();
    for field in ["candidates", "links", "urls"] {
        let Some(Value::Array(arr)) = inspection.extra.get(field) else {
            continue;
        };
        for item in arr {
            match item {
                Value::String(u) if !u.trim().is_empty() => out.push(Candidate {
                    url: u.trim().to_owned(),
                    kind: None,
                    source: None,
                    version: None,
                    extra: BTreeMap::new(),
                }),
                Value::Object(map) => {
                    let Some(url) = map
                        .get("url")
                        .or_else(|| map.get("href"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    let kind = map
                        .get("kind")
                        .or_else(|| map.get("type"))
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    let source = map
                        .get("source")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    let version = map
                        .get("version")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    let mut extra = BTreeMap::new();
                    for (k, v) in map {
                        if !matches!(k.as_str(), "url" | "href" | "kind" | "type" | "source" | "version") {
                            extra.insert(k.clone(), v.clone());
                        }
                    }
                    out.push(Candidate {
                        url: url.to_owned(),
                        kind,
                        source,
                        version,
                        extra,
                    });
                }
                _ => {}
            }
        }
    }
    out
}

pub fn parse_step_out(envelope_json: &str) -> Result<StepOut, EngineError> {
    parse_envelope(envelope_json)
}

pub fn parse_inspection(envelope_json: &str) -> Result<Inspection, EngineError> {
    parse_envelope(envelope_json)
}

pub fn parse_login_state(envelope_json: &str) -> Result<LoginState, EngineError> {
    parse_envelope(envelope_json)
}

/// Bridge implemented by the runtime hosting `fulltext.wasm` (Bun/Node via N-API or browser Wasm).
///
/// The methods return raw JSON envelope strings (matching `fx_step`, `fx_inspect`, `fx_login_state`),
/// or an [`EngineBridgeError::Trap`] if the underlying Wasm instance trapped.
pub trait FulltextEngineBackend {
    fn step_json(&mut self, input_json: &str) -> Result<String, EngineBridgeError>;
    fn inspect_json(&mut self, meta_json: &str, body: &[u8]) -> Result<String, EngineBridgeError>;
    fn login_state_json(&mut self, url: &str, html: &str) -> Result<String, EngineBridgeError>;
    fn reset_engine(&mut self) -> Result<(), EngineBridgeError>;
    fn reinit_engine(&mut self) -> Result<(), EngineBridgeError>;
    fn reinit_pure(&mut self) -> Result<(), EngineBridgeError>;
}

/// Host wrapper managing the stateful `engine` instance and stateless `pure` inspector instance.
pub struct WasmHost {
    backend: Box<dyn FulltextEngineBackend>,
    pub engine_poisoned: bool,
    pub pure_poisoned: bool,
    pub engine_traps: u32,
    pub pure_traps: u32,
    pub last_panic: String,
}

impl WasmHost {
    pub fn new(backend: Box<dyn FulltextEngineBackend>) -> Self {
        Self {
            backend,
            engine_poisoned: false,
            pure_poisoned: false,
            engine_traps: 0,
            pure_traps: 0,
            last_panic: String::new(),
        }
    }

    pub fn backend_mut(&mut self) -> &mut dyn FulltextEngineBackend {
        self.backend.as_mut()
    }

    /// Execute one engine step.
    pub fn step(&mut self, input: &StepIn) -> Result<StepOut, EngineBridgeError> {
        if self.engine_poisoned {
            return Err(EngineBridgeError::Trap(EngineTrap::new(
                "wasm engine instance is poisoned by an earlier trap",
                self.last_panic.clone(),
            )));
        }
        let json = serde_json::to_string(input).map_err(|e| {
            EngineBridgeError::Error(EngineError::new("serialize", e.to_string()))
        })?;
        match self.backend.step_json(&json) {
            Ok(raw) => parse_envelope::<StepOut>(&raw).map_err(EngineBridgeError::Error),
            Err(EngineBridgeError::Trap(t)) => {
                self.engine_poisoned = true;
                self.engine_traps += 1;
                if !t.panic.is_empty() {
                    self.last_panic = t.panic.clone();
                }
                Err(EngineBridgeError::Trap(t))
            }
            Err(e) => Err(e),
        }
    }

    /// Reset (or re-instantiate if poisoned) the stateful engine instance.
    pub fn reset_engine(&mut self) -> Result<(), EngineBridgeError> {
        if !self.engine_poisoned {
            match self.backend.reset_engine() {
                Ok(()) => return Ok(()),
                Err(EngineBridgeError::Trap(_)) => {
                    self.engine_traps += 1;
                    self.engine_poisoned = true;
                }
                Err(e) => return Err(e),
            }
        }
        self.backend.reinit_engine()?;
        self.engine_poisoned = false;
        Ok(())
    }

    /// Classify a response via `fx_inspect`. Never fails: traps/errors return `{expect: "failed", reason: ...}`.
    pub fn inspect(&mut self, meta: &InspectMeta, body: &[u8]) -> Inspection {
        if self.pure_poisoned {
            if self.backend.reinit_pure().is_ok() {
                self.pure_poisoned = false;
            } else {
                return failed_inspection("pure_trap");
            }
        }
        let Ok(meta_json) = serde_json::to_string(meta) else {
            return failed_inspection("inspect_error");
        };
        match self.backend.inspect_json(&meta_json, body) {
            Ok(raw) => match parse_envelope::<Inspection>(&raw) {
                Ok(ins) => ins,
                Err(e) => failed_inspection(&format!("inspect_error:{}", e.code)),
            },
            Err(EngineBridgeError::Trap(t)) => {
                self.pure_traps += 1;
                self.pure_poisoned = true;
                if !t.panic.is_empty() {
                    self.last_panic = t.panic;
                }
                if self.backend.reinit_pure().is_ok() {
                    self.pure_poisoned = false;
                }
                failed_inspection("pure_trap")
            }
            Err(EngineBridgeError::Error(e)) => {
                failed_inspection(&format!("inspect_error:{}", e.code))
            }
        }
    }

    /// Sign-in window poll (`fx_login_state`). Never fails: traps/errors return `{state: "pending"}`.
    pub fn login_state(&mut self, url: &str, html: Option<&str>) -> LoginState {
        let pending = LoginState {
            state: "pending".to_owned(),
            code: None,
        };
        if self.pure_poisoned {
            if self.backend.reinit_pure().is_ok() {
                self.pure_poisoned = false;
            } else {
                return pending;
            }
        }
        let html_str = html.unwrap_or("");
        match self.backend.login_state_json(url, html_str) {
            Ok(raw) => match parse_envelope::<LoginState>(&raw) {
                Ok(st) if !st.state.is_empty() => st,
                _ => pending,
            },
            Err(EngineBridgeError::Trap(t)) => {
                self.pure_traps += 1;
                self.pure_poisoned = true;
                if !t.panic.is_empty() {
                    self.last_panic = t.panic;
                }
                if self.backend.reinit_pure().is_ok() {
                    self.pure_poisoned = false;
                }
                pending
            }
            Err(_) => pending,
        }
    }
}

fn failed_inspection(reason: &str) -> Inspection {
    let mut extra = Map::new();
    extra.insert("reason".to_owned(), Value::String(reason.to_owned()));
    Inspection {
        expect: "failed".to_owned(),
        extra,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fulltext::host::InspectResp;

    struct StubBackend {
        step_resp: Result<String, EngineBridgeError>,
        inspect_resp: Result<String, EngineBridgeError>,
        login_resp: Result<String, EngineBridgeError>,
        reinit_engine_calls: u32,
        reinit_pure_calls: u32,
    }

    impl StubBackend {
        fn ok() -> Self {
            Self {
                step_resp: Ok(r#"{"ok":{"effects":[],"next_timer":null,"more":false,"ignored":[],"stats":{}}}"#.into()),
                inspect_resp: Ok(r#"{"ok":{"expect":"pdf","candidates":[{"url":"https://a.test/1.pdf","kind":"pdf","source":"meta"}]}}"#.into()),
                login_resp: Ok(r#"{"ok":{"state":"landed"}}"#.into()),
                reinit_engine_calls: 0,
                reinit_pure_calls: 0,
            }
        }
    }

    impl FulltextEngineBackend for StubBackend {
        fn step_json(&mut self, _input_json: &str) -> Result<String, EngineBridgeError> {
            self.step_resp.clone()
        }
        fn inspect_json(&mut self, _meta_json: &str, _body: &[u8]) -> Result<String, EngineBridgeError> {
            self.inspect_resp.clone()
        }
        fn login_state_json(&mut self, _url: &str, _html: &str) -> Result<String, EngineBridgeError> {
            self.login_resp.clone()
        }
        fn reset_engine(&mut self) -> Result<(), EngineBridgeError> {
            Ok(())
        }
        fn reinit_engine(&mut self) -> Result<(), EngineBridgeError> {
            self.reinit_engine_calls += 1;
            Ok(())
        }
        fn reinit_pure(&mut self) -> Result<(), EngineBridgeError> {
            self.reinit_pure_calls += 1;
            Ok(())
        }
    }

    #[test]
    fn envelope_and_u64_packing_roundtrip() {
        let packed = pack_u64(0x1234_5678, 42);
        assert_eq!(unpack_u64(packed), (0x1234_5678, 42));

        let ok: LoginState = parse_envelope(r#"{"ok":{"state":"refused","code":"53003"}}"#).unwrap();
        assert_eq!(ok.state, "refused");
        assert_eq!(ok.code.as_deref(), Some("53003"));

        let err = parse_envelope::<LoginState>(r#"{"err":{"code":"bad_input","message":"nope"}}"#).unwrap_err();
        assert_eq!(err.code, "bad_input");
        assert_eq!(err.message, "nope");

        assert_eq!(parse_last_panic(r#"{"message":"boom"}"#), "boom");
        assert_eq!(parse_last_panic("plain panic"), "plain panic");
    }

    #[test]
    fn inspect_and_candidates_parse_and_recover_from_trap() {
        let mut host = WasmHost::new(Box::new(StubBackend::ok()));
        let meta = InspectMeta {
            spec: Value::Null,
            resp: InspectResp {
                status: 200,
                final_url: "https://a.test/".into(),
                headers: BTreeMap::new(),
                body_len: 10,
                head_len: None,
                truncated: None,
            },
        };
        let ins = host.inspect(&meta, b"hello");
        assert_eq!(ins.expect, "pdf");
        let cands = parse_candidates(&ins);
        assert_eq!(cands.len(), 1);
        assert_eq!(cands[0].url, "https://a.test/1.pdf");
        assert_eq!(cands[0].source.as_deref(), Some("meta"));

        // Trap on pure recovers automatically
        let mut trap_backend = StubBackend::ok();
        trap_backend.inspect_resp = Err(EngineBridgeError::Trap(EngineTrap::new("unreachable", "panic!")));
        trap_backend.login_resp = Err(EngineBridgeError::Trap(EngineTrap::new("unreachable", "panic2!")));
        let mut host2 = WasmHost::new(Box::new(trap_backend));
        let ins2 = host2.inspect(&meta, b"x");
        assert_eq!(ins2.expect, "failed");
        assert_eq!(ins2.extra.get("reason").and_then(Value::as_str), Some("pure_trap"));
        assert_eq!(host2.pure_traps, 1);
        assert_eq!(host2.last_panic, "panic!");

        let st = host2.login_state("https://a.test/", None);
        assert_eq!(st.state, "pending");
        assert_eq!(host2.pure_traps, 2);
    }

    #[test]
    fn step_trap_poisons_until_reset() {
        let mut backend = StubBackend::ok();
        backend.step_resp = Err(EngineBridgeError::Trap(EngineTrap::new("trap", "oom")));
        let mut host = WasmHost::new(Box::new(backend));
        let input = StepIn {
            now: 0,
            wall: 0,
            commands: Vec::new(),
            completions: Vec::new(),
        };
        assert!(matches!(host.step(&input), Err(EngineBridgeError::Trap(_))));
        assert!(host.engine_poisoned);
        assert_eq!(host.engine_traps, 1);
        host.reset_engine().unwrap();
        assert!(!host.engine_poisoned);
    }
}
