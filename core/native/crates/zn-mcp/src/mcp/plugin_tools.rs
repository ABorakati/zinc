//! Tools contributed by WASM plugins, served through the MCP server next to library tools
//! (`core/src/mcp/plugin-tools.ts` and `core/src/mcp/plugin-tools-server.ts`).
//!
//! Pure Rust and `wasm32-unknown-unknown` compatible.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use zn_base::error::CoreResult;
use crate::mcp::tools::{ToolAnnotations, ToolContent, ToolResult, json_pretty_1};

pub const MAX_NAME: usize = 64;
pub const SEP: &str = "__";
pub const MAX_DESCRIPTION: usize = 4000;
pub const MAX_SCHEMA_BYTES: usize = 64 * 1024;
pub const MAX_RESULT_CHARS: usize = 100_000;
pub const CALL_TIMEOUT_MS: u64 = 120_000;
const MAX_COMPILED: usize = 64;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginToolAnnotations {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_only: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub destructive: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idempotent: Option<bool>,
}

/// One tool a plugin offers. `input_schema` must be a JSON Schema of `type: "object"`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginTool {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub input_schema: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotations: Option<PluginToolAnnotations>,
}

/// A running, consenting plugin and its tools.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginToolSource {
    /// Plugin id from manifest, e.g. `my-plugin@example.org`.
    pub id: String,
    /// Display name (manifest `name`).
    pub name: String,
    pub tools: Vec<PluginTool>,
}

/// Host-supplied provider of live plugin tools.
pub trait PluginToolProvider {
    fn list(&self) -> CoreResult<Vec<PluginToolSource>>;
    fn call(&self, plugin: &str, tool: &str, args: &Map<String, Value>) -> CoreResult<String>;
}

static GLOBAL_PROVIDER: RwLock<Option<Arc<dyn PluginToolProvider + Send + Sync>>> =
    RwLock::new(None);

/// Serialises the tests that set the process-wide provider or count the tools it adds to,
/// which would otherwise race when the test harness runs them on parallel threads.
#[cfg(test)]
pub(crate) fn global_provider_test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Register or clear the process-wide plugin tool provider (HTTP transport).
pub fn set_plugin_tool_provider(provider: Option<Arc<dyn PluginToolProvider + Send + Sync>>) {
    let mut guard = GLOBAL_PROVIDER.write().unwrap_or_else(|e| e.into_inner());
    *guard = provider;
}

/// Retrieve the process-wide plugin tool provider, if set.
pub fn get_plugin_tool_provider() -> Option<Arc<dyn PluginToolProvider + Send + Sync>> {
    GLOBAL_PROVIDER
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

// ---------------------------------------------------------------- naming

/// `[a-z0-9_-]` only; runs of other characters become one `-`, no leading/trailing `-`/`_`.
pub fn sanitize_name(s: &str) -> String {
    let lower = s.to_lowercase();
    let mut out = String::with_capacity(lower.len());
    let mut in_sep = false;
    for c in lower.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-' {
            if in_sep && !out.is_empty() {
                out.push('-');
            }
            in_sep = false;
            out.push(c);
        } else {
            in_sep = true;
        }
    }
    out.trim_matches(|c| c == '-' || c == '_').to_owned()
}

/// `my-plugin@example.org` -> `my-plugin`. A GUID id or empty local falls back to display name, then `plugin`.
pub fn plugin_short_name(id: &str, name: &str) -> String {
    let local = if id.starts_with('{') {
        String::new()
    } else {
        sanitize_name(id.split('@').next().unwrap_or(""))
    };
    if !local.is_empty() {
        return local;
    }
    let from_name = sanitize_name(name);
    if !from_name.is_empty() {
        from_name
    } else {
        "plugin".to_owned()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExposedTool {
    /// Name the MCP client sees.
    pub name: String,
    pub plugin: String,
    pub plugin_name: String,
    /// Plugin's own tool name.
    pub tool: String,
    pub description: String,
    pub input_schema: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
    pub annotations: ToolAnnotations,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ExposeResult {
    pub tools: Vec<ExposedTool>,
    pub skipped: Vec<String>,
}

fn is_object_schema(v: &Value) -> bool {
    let Some(map) = v.as_object() else {
        return false;
    };
    match map.get("type") {
        None => true,
        Some(Value::String(s)) => s == "object",
        _ => false,
    }
}

fn take_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

fn unique(base: &str, taken: &mut HashSet<String>) -> String {
    let mut n = 1usize;
    let mut out = base.to_owned();
    while taken.contains(&out) {
        n += 1;
        let suffix = format!("_{n}");
        let max_prefix = MAX_NAME.saturating_sub(suffix.len());
        out = format!("{}{}", take_chars(base, max_prefix), suffix);
    }
    taken.insert(out.clone());
    out
}

fn merge_object_type(schema: &Value) -> Value {
    let mut out = Map::new();
    out.insert("type".into(), Value::String("object".into()));
    if let Some(map) = schema.as_object() {
        for (k, v) in map {
            out.insert(k.clone(), v.clone());
        }
    }
    Value::Object(out)
}

/// Deterministic MCP tool list for plugin sources: plugins sorted by `id`, tools by `name`.
pub fn expose_tools(sources: &[PluginToolSource], reserved: &[&str]) -> ExposeResult {
    let mut taken: HashSet<String> = reserved.iter().map(|s| (*s).to_owned()).collect();
    let mut tools = Vec::new();
    let mut skipped = Vec::new();
    let mut shorts: HashSet<String> = HashSet::new();

    let mut plugins: Vec<&PluginToolSource> = sources.iter().collect();
    plugins.sort_by(|a, b| a.id.cmp(&b.id));

    for src in plugins {
        let short_raw = plugin_short_name(&src.id, &src.name);
        let short_trimmed = take_chars(&short_raw, 28)
            .trim_end_matches(['-', '_'])
            .to_owned();
        let short_base = if short_trimmed.is_empty() {
            "plugin".to_owned()
        } else {
            short_trimmed
        };
        let short = unique(&short_base, &mut shorts);

        let mut src_tools: Vec<&PluginTool> = src.tools.iter().collect();
        src_tools.sort_by(|a, b| a.name.cmp(&b.name));

        for t in src_tools {
            let part = sanitize_name(&t.name);
            if part.is_empty() {
                let q = serde_json::to_string(&t.name).unwrap_or_else(|_| "\"\"".into());
                skipped.push(format!("{}: tool name {q} has no usable characters", src.id));
                continue;
            }
            let in_bytes = serde_json::to_string(&t.input_schema)
                .map(|s| s.len())
                .unwrap_or(usize::MAX);
            if !is_object_schema(&t.input_schema) || in_bytes > MAX_SCHEMA_BYTES {
                skipped.push(format!(
                    "{}: {}: input schema must be an object schema under {MAX_SCHEMA_BYTES} bytes",
                    src.id, t.name
                ));
                continue;
            }
            if let Some(ref out_s) = t.output_schema {
                let out_bytes = serde_json::to_string(out_s)
                    .map(|s| s.len())
                    .unwrap_or(usize::MAX);
                if !is_object_schema(out_s) || out_bytes > MAX_SCHEMA_BYTES {
                    skipped.push(format!(
                        "{}: {}: output schema must be an object schema under {MAX_SCHEMA_BYTES} bytes",
                        src.id, t.name
                    ));
                    continue;
                }
            }
            let combined = format!("{short}{SEP}{part}");
            let base = take_chars(&combined, MAX_NAME)
                .trim_end_matches(['-', '_'])
                .to_owned();
            let name = unique(&base, &mut taken);

            let ann = t.annotations.as_ref();
            let read_only = ann.and_then(|a| a.read_only) == Some(true);
            let destructive = if read_only {
                false
            } else {
                ann.and_then(|a| a.destructive) != Some(false)
            };
            let idempotent = ann.and_then(|a| a.idempotent) == Some(true);

            let full_desc = format!("[{}] {}", src.name, t.description);
            let description = take_chars(&full_desc, MAX_DESCRIPTION);

            tools.push(ExposedTool {
                name,
                plugin: src.id.clone(),
                plugin_name: src.name.clone(),
                tool: t.name.clone(),
                description,
                input_schema: merge_object_type(&t.input_schema),
                output_schema: t.output_schema.as_ref().map(merge_object_type),
                annotations: ToolAnnotations {
                    read_only_hint: read_only,
                    destructive_hint: destructive,
                    idempotent_hint: idempotent,
                    open_world_hint: false,
                },
            });
        }
    }

    ExposeResult { tools, skipped }
}

// ---------------------------------------------------------------- JSON Schema validation + bounded cache

struct SchemaCache {
    order: VecDeque<String>,
    map: HashMap<String, Result<Value, String>>,
}

impl SchemaCache {
    fn new() -> Self {
        Self {
            order: VecDeque::new(),
            map: HashMap::new(),
        }
    }
}

static SCHEMA_CACHE: OnceLock<Mutex<SchemaCache>> = OnceLock::new();

fn cache() -> &'static Mutex<SchemaCache> {
    SCHEMA_CACHE.get_or_init(|| Mutex::new(SchemaCache::new()))
}

/// How many compiled schemas are cached (for tests).
pub fn validator_cache_size() -> usize {
    cache().lock().unwrap_or_else(|e| e.into_inner()).map.len()
}

/// Validate that a JSON Schema object itself is well-formed (`checkSchema` parity).
pub fn check_schema(schema: &Value) -> Option<String> {
    compile_schema(schema).err()
}

fn compile_schema(schema: &Value) -> Result<Value, String> {
    validate_schema_node(schema, 0)?;
    Ok(schema.clone())
}

fn validate_schema_node(node: &Value, depth: usize) -> Result<(), String> {
    if depth > 64 {
        return Err("schema nesting too deep".into());
    }
    match node {
        Value::Bool(_) => Ok(()),
        Value::Object(map) => {
            if let Some(ty) = map.get("type") {
                let valid_ty = |s: &str| {
                    matches!(
                        s,
                        "object"
                            | "array"
                            | "string"
                            | "number"
                            | "integer"
                            | "boolean"
                            | "null"
                    )
                };
                match ty {
                    Value::String(s) if valid_ty(s) => {}
                    Value::Array(arr)
                        if !arr.is_empty()
                            && arr.iter().all(|x| x.as_str().is_some_and(valid_ty)) => {}
                    _ => return Err(format!("invalid schema type: {ty}")),
                }
            }
            if let Some(req) = map.get("required") {
                let Some(arr) = req.as_array() else {
                    return Err("required must be an array".into());
                };
                if !arr.iter().all(Value::is_string) {
                    return Err("required entries must be strings".into());
                }
            }
            if let Some(props) = map.get("properties") {
                let Some(pm) = props.as_object() else {
                    return Err("properties must be an object".into());
                };
                for v in pm.values() {
                    validate_schema_node(v, depth + 1)?;
                }
            }
            if let Some(ap) = map.get("additionalProperties") {
                validate_schema_node(ap, depth + 1)?;
            }
            if let Some(items) = map.get("items") {
                match items {
                    Value::Array(arr) => {
                        for v in arr {
                            validate_schema_node(v, depth + 1)?;
                        }
                    }
                    other => validate_schema_node(other, depth + 1)?,
                }
            }
            for kw in ["allOf", "anyOf", "oneOf", "prefixItems"] {
                if let Some(v) = map.get(kw) {
                    let Some(arr) = v.as_array() else {
                        return Err(format!("{kw} must be an array"));
                    };
                    for item in arr {
                        validate_schema_node(item, depth + 1)?;
                    }
                }
            }
            if let Some(not_s) = map.get("not") {
                validate_schema_node(not_s, depth + 1)?;
            }
            for kw in ["minLength", "maxLength", "minItems", "maxItems", "minProperties", "maxProperties"] {
                if let Some(v) = map.get(kw)
                    && !v.as_u64().is_some()
                {
                    return Err(format!("{kw} must be a non-negative integer"));
                }
            }
            for kw in ["minimum", "maximum", "exclusiveMinimum", "exclusiveMaximum", "multipleOf"] {
                if let Some(v) = map.get(kw) {
                    if matches!(kw, "exclusiveMinimum" | "exclusiveMaximum") && v.is_boolean() {
                        continue;
                    }
                    if !v.is_number() {
                        return Err(format!("{kw} must be a number"));
                    }
                }
            }
            if let Some(en) = map.get("enum")
                && !en.as_array().is_some_and(|a| !a.is_empty())
            {
                return Err("enum must be a non-empty array".into());
            }
            for defs_kw in ["$defs", "definitions"] {
                if let Some(defs) = map.get(defs_kw) {
                    let Some(dm) = defs.as_object() else {
                        return Err(format!("{defs_kw} must be an object"));
                    };
                    for v in dm.values() {
                        validate_schema_node(v, depth + 1)?;
                    }
                }
            }
            Ok(())
        }
        _ => Err("schema must be an object or boolean".into()),
    }
}

/// Check `args` against a tool's input/output JSON Schema. Returns `Some(error)` when invalid, `None` when valid.
pub fn validate_args(schema: &Value, args: &Value) -> Option<String> {
    let cache_key = serde_json::to_string(schema).unwrap_or_default();
    let compiled = {
        let mut guard = cache().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = guard.map.get(&cache_key) {
            hit.clone()
        } else {
            let res = compile_schema(schema);
            if guard.map.len() >= MAX_COMPILED
                && let Some(oldest) = guard.order.pop_front()
            {
                guard.map.remove(&oldest);
            }
            guard.order.push_back(cache_key.clone());
            guard.map.insert(cache_key, res.clone());
            res
        }
    };
    match compiled {
        Err(msg) => Some(format!(
            "the tool's input schema is not valid JSON Schema: {msg}"
        )),
        Ok(root) => validate_value(&root, &root, args, "$", 0).err(),
    }
}

fn resolve_local_ref<'a>(root: &'a Value, reference: &str) -> Option<&'a Value> {
    let ptr = reference.strip_prefix('#')?;
    if ptr.is_empty() {
        return Some(root);
    }
    let ptr = ptr.strip_prefix('/')?;
    let mut cur = root;
    for raw_seg in ptr.split('/') {
        let seg = raw_seg.replace("~1", "/").replace("~0", "~");
        cur = match cur {
            Value::Object(m) => m.get(&seg)?,
            Value::Array(a) => a.get(seg.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(cur)
}

fn matches_type(v: &Value, ty: &str) -> bool {
    match ty {
        "null" => v.is_null(),
        "boolean" => v.is_boolean(),
        "string" => v.is_string(),
        "object" => v.is_object(),
        "array" => v.is_array(),
        "number" => v.is_number(),
        "integer" => match v {
            Value::Number(n) => {
                n.is_i64()
                    || n.is_u64()
                    || n.as_f64().is_some_and(|f| f.is_finite() && f.fract() == 0.0)
            }
            _ => false,
        },
        _ => true,
    }
}

fn json_num_f64(v: &Value) -> Option<f64> {
    v.as_f64()
}

fn json_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(na), Value::Number(nb)) => {
            if na == nb {
                true
            } else if let (Some(fa), Some(fb)) = (na.as_f64(), nb.as_f64()) {
                fa == fb
            } else {
                false
            }
        }
        (Value::Array(aa), Value::Array(ab)) => {
            aa.len() == ab.len() && aa.iter().zip(ab.iter()).all(|(x, y)| json_eq(x, y))
        }
        (Value::Object(oa), Value::Object(ob)) => {
            oa.len() == ob.len()
                && oa
                    .iter()
                    .all(|(k, va)| ob.get(k).is_some_and(|vb| json_eq(va, vb)))
        }
        _ => a == b,
    }
}

fn validate_value(
    root: &Value,
    schema: &Value,
    val: &Value,
    path: &str,
    depth: usize,
) -> Result<(), String> {
    if depth > 64 {
        return Err(format!("{path}: validation depth exceeded"));
    }
    let map = match schema {
        Value::Bool(true) => return Ok(()),
        Value::Bool(false) => return Err(format!("{path}: disallowed by false schema")),
        Value::Object(m) => m,
        _ => return Err(format!("{path}: invalid schema")),
    };

    if let Some(Value::String(r)) = map.get("$ref")
        && let Some(target) = resolve_local_ref(root, r)
    {
        validate_value(root, target, val, path, depth + 1)?;
    }

    if let Some(ty) = map.get("type") {
        let ok = match ty {
            Value::String(s) => matches_type(val, s),
            Value::Array(arr) => arr
                .iter()
                .filter_map(Value::as_str)
                .any(|s| matches_type(val, s)),
            _ => true,
        };
        if !ok {
            return Err(format!("{path}: must be {ty}"));
        }
    }

    if let Some(c) = map.get("const")
        && !json_eq(val, c)
    {
        return Err(format!("{path}: must equal constant {c}"));
    }

    if let Some(Value::Array(en)) = map.get("enum")
        && !en.iter().any(|cand| json_eq(val, cand))
    {
        return Err(format!("{path}: must be equal to one of the allowed values"));
    }

    if let Value::String(s) = val {
        let len = s.chars().count() as u64;
        if let Some(min_l) = map.get("minLength").and_then(Value::as_u64)
            && len < min_l
        {
            return Err(format!("{path}: must NOT have fewer than {min_l} characters"));
        }
        if let Some(max_l) = map.get("maxLength").and_then(Value::as_u64)
            && len > max_l
        {
            return Err(format!("{path}: must NOT have more than {max_l} characters"));
        }
    }

    if let Some(num) = json_num_f64(val)
        && val.is_number()
    {
        if let Some(min) = map.get("minimum").and_then(json_num_f64) {
            let excl = map
                .get("exclusiveMinimum")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if (excl && num <= min) || (!excl && num < min) {
                return Err(format!("{path}: must be >= {min}"));
            }
        }
        if let Some(emin) = map.get("exclusiveMinimum").and_then(json_num_f64)
            && num <= emin
        {
            return Err(format!("{path}: must be > {emin}"));
        }
        if let Some(max) = map.get("maximum").and_then(json_num_f64) {
            let excl = map
                .get("exclusiveMaximum")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if (excl && num >= max) || (!excl && num > max) {
                return Err(format!("{path}: must be <= {max}"));
            }
        }
        if let Some(emax) = map.get("exclusiveMaximum").and_then(json_num_f64)
            && num >= emax
        {
            return Err(format!("{path}: must be < {emax}"));
        }
        if let Some(mult) = map.get("multipleOf").and_then(json_num_f64)
            && mult > 0.0
        {
            let ratio = num / mult;
            if (ratio - ratio.round()).abs() > 1e-9 {
                return Err(format!("{path}: must be a multiple of {mult}"));
            }
        }
    }

    if let Value::Array(arr) = val {
        let len = arr.len() as u64;
        if let Some(min_i) = map.get("minItems").and_then(Value::as_u64)
            && len < min_i
        {
            return Err(format!("{path}: must NOT have fewer than {min_i} items"));
        }
        if let Some(max_i) = map.get("maxItems").and_then(Value::as_u64)
            && len > max_i
        {
            return Err(format!("{path}: must NOT have more than {max_i} items"));
        }
        if map.get("uniqueItems").and_then(Value::as_bool) == Some(true) {
            for i in 0..arr.len() {
                for j in (i + 1)..arr.len() {
                    if json_eq(&arr[i], &arr[j]) {
                        return Err(format!("{path}: must NOT have duplicate items"));
                    }
                }
            }
        }
        let mut covered = 0usize;
        if let Some(Value::Array(prefix)) = map.get("prefixItems") {
            for (idx, sub) in prefix.iter().enumerate() {
                if let Some(item) = arr.get(idx) {
                    validate_value(root, sub, item, &format!("{path}[{idx}]"), depth + 1)?;
                    covered = idx + 1;
                }
            }
        }
        if let Some(items) = map.get("items") {
            match items {
                Value::Array(tuple) => {
                    for (idx, sub) in tuple.iter().enumerate() {
                        if let Some(item) = arr.get(idx) {
                            validate_value(root, sub, item, &format!("{path}[{idx}]"), depth + 1)?;
                            covered = idx + 1;
                        }
                    }
                    if let Some(add_items) = map.get("additionalItems") {
                        for (idx, item) in arr.iter().enumerate().skip(covered) {
                            validate_value(
                                root,
                                add_items,
                                item,
                                &format!("{path}[{idx}]"),
                                depth + 1,
                            )?;
                        }
                    }
                }
                sub => {
                    for (idx, item) in arr.iter().enumerate().skip(covered) {
                        validate_value(root, sub, item, &format!("{path}[{idx}]"), depth + 1)?;
                    }
                }
            }
        }
    }

    if let Value::Object(obj) = val {
        let len = obj.len() as u64;
        if let Some(min_p) = map.get("minProperties").and_then(Value::as_u64)
            && len < min_p
        {
            return Err(format!("{path}: must NOT have fewer than {min_p} properties"));
        }
        if let Some(max_p) = map.get("maxProperties").and_then(Value::as_u64)
            && len > max_p
        {
            return Err(format!("{path}: must NOT have more than {max_p} properties"));
        }
        if let Some(Value::Array(req)) = map.get("required") {
            for r in req.iter().filter_map(Value::as_str) {
                if !obj.contains_key(r) {
                    return Err(format!("{path}: must have required property '{r}'"));
                }
            }
        }
        let props = map.get("properties").and_then(Value::as_object);
        let add_props = map.get("additionalProperties");
        for (k, v) in obj {
            let child_path = format!("{path}.{k}");
            if let Some(sub) = props.and_then(|p| p.get(k)) {
                validate_value(root, sub, v, &child_path, depth + 1)?;
            } else if let Some(ap) = add_props {
                match ap {
                    Value::Bool(false) => {
                        return Err(format!(
                            "{path}: must NOT have additional property '{k}'"
                        ));
                    }
                    Value::Bool(true) => {}
                    sub => validate_value(root, sub, v, &child_path, depth + 1)?,
                }
            }
        }
    }

    if let Some(Value::Array(all_of)) = map.get("allOf") {
        for sub in all_of {
            validate_value(root, sub, val, path, depth + 1)?;
        }
    }
    if let Some(Value::Array(any_of)) = map.get("anyOf")
        && !any_of.is_empty()
        && !any_of
            .iter()
            .any(|sub| validate_value(root, sub, val, path, depth + 1).is_ok())
    {
        return Err(format!("{path}: must match a schema in anyOf"));
    }
    if let Some(Value::Array(one_of)) = map.get("oneOf") {
        let hits = one_of
            .iter()
            .filter(|sub| validate_value(root, sub, val, path, depth + 1).is_ok())
            .count();
        if hits != 1 {
            return Err(format!("{path}: must match exactly one schema in oneOf"));
        }
    }
    if let Some(not_s) = map.get("not")
        && validate_value(root, not_s, val, path, depth + 1).is_ok()
    {
        return Err(format!("{path}: must NOT be valid against 'not' schema"));
    }
    if let Some(if_s) = map.get("if") {
        if validate_value(root, if_s, val, path, depth + 1).is_ok() {
            if let Some(then_s) = map.get("then") {
                validate_value(root, then_s, val, path, depth + 1)?;
            }
        } else if let Some(else_s) = map.get("else") {
            validate_value(root, else_s, val, path, depth + 1)?;
        }
    }

    Ok(())
}

// ---------------------------------------------------------------- execution (`plugin-tools-server.ts`)

/// Execute one exposed plugin tool with argument + output schema validation.
pub fn run_plugin_tool(
    provider: &dyn PluginToolProvider,
    tool: &ExposedTool,
    args: &Value,
) -> ToolResult {
    let empty_obj = Map::new();
    let args_map = match args {
        Value::Object(m) => m,
        Value::Null => &empty_obj,
        _ => return ToolResult::fail(format!("{}: arguments must be an object", tool.name)),
    };
    let args_val = Value::Object(args_map.clone());
    if let Some(invalid) = validate_args(&tool.input_schema, &args_val) {
        return ToolResult::fail(format!("Invalid arguments for {}: {invalid}", tool.name));
    }

    let text = match provider.call(&tool.plugin, &tool.tool, args_map) {
        Ok(s) => s,
        Err(e) => {
            return ToolResult::fail(format!("{} ({}) failed: {e}", tool.name, tool.plugin_name));
        }
    };

    let (value, parsed) = match serde_json::from_str::<Value>(&text) {
        Ok(v) => (v, true),
        Err(_) => (Value::String(text), false),
    };

    if let Some(ref out_schema) = tool.output_schema {
        if !parsed || !value.is_object() {
            return ToolResult::fail(format!(
                "{} returned something that is not a JSON object, but declares an output schema",
                tool.name
            ));
        }
        if let Some(bad) = validate_args(out_schema, &value) {
            return ToolResult::fail(format!(
                "{} returned data that does not match its output schema: {bad}",
                tool.name
            ));
        }
    }

    let mut out = match &value {
        Value::String(s) => s.clone(),
        other => json_pretty_1(other),
    };
    if out.chars().count() > MAX_RESULT_CHARS {
        let prefix: String = out.chars().take(MAX_RESULT_CHARS).collect();
        out = format!("{prefix}\n… (cut at {MAX_RESULT_CHARS} characters)");
    }

    ToolResult {
        content: vec![ToolContent {
            kind: "text".into(),
            text: out,
            ..Default::default()
        }],
        is_error: None,
        structured_content: if tool.output_schema.is_some() {
            Some(value)
        } else {
            None
        },
        ..Default::default()
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod parity_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use zn_base::error::CoreError;
    use crate::mcp::tools::{BUILTIN_TOOL_NAMES, McpOptions, call_any_tool, list_all_tools};
    use serde_json::json;

    #[cfg(not(target_arch = "wasm32"))]
    use zn_db::db::rusqlite_backend::RusqliteBackend;

    fn count_schema() -> Value {
        json!({
            "type": "object",
            "properties": {
                "tag": { "type": "string", "minLength": 1 },
                "limit": { "type": "integer", "minimum": 1, "maximum": 10 }
            },
            "required": ["tag"],
            "additionalProperties": false
        })
    }

    struct FakeProvider {
        sources: Vec<PluginToolSource>,
        fail_list: bool,
        reply: Box<dyn Fn(&str, &Map<String, Value>) -> CoreResult<String> + Send + Sync>,
    }

    impl PluginToolProvider for FakeProvider {
        fn list(&self) -> CoreResult<Vec<PluginToolSource>> {
            if self.fail_list {
                return Err(CoreError::Io("provider is broken".into()));
            }
            Ok(self.sources.clone())
        }

        fn call(&self, _plugin: &str, tool: &str, args: &Map<String, Value>) -> CoreResult<String> {
            (self.reply)(tool, args)
        }
    }

    fn sample_sources() -> Vec<PluginToolSource> {
        vec![PluginToolSource {
            id: "mcp-tools@zinc.example".into(),
            name: "MCP Tools".into(),
            tools: vec![
                PluginTool {
                    name: "count_tagged".into(),
                    description: "Count items with a tag.".into(),
                    input_schema: count_schema(),
                    output_schema: None,
                    annotations: Some(PluginToolAnnotations {
                        read_only: Some(true),
                        destructive: None,
                        idempotent: Some(true),
                    }),
                },
                PluginTool {
                    name: "add_tag".into(),
                    description: "Add a tag.".into(),
                    input_schema: json!({
                        "type": "object",
                        "properties": { "key": { "type": "string" } },
                        "required": ["key"]
                    }),
                    output_schema: None,
                    annotations: Some(PluginToolAnnotations {
                        read_only: None,
                        destructive: Some(false),
                        idempotent: Some(true),
                    }),
                },
                PluginTool {
                    name: "wipe".into(),
                    description: "Dangerous.".into(),
                    input_schema: json!({ "type": "object", "properties": {} }),
                    output_schema: None,
                    annotations: None,
                },
                PluginTool {
                    name: "stats".into(),
                    description: "With an output schema.".into(),
                    input_schema: json!({ "type": "object", "properties": {} }),
                    output_schema: Some(json!({
                        "type": "object",
                        "properties": { "n": { "type": "integer" } },
                        "required": ["n"]
                    })),
                    annotations: Some(PluginToolAnnotations {
                        read_only: Some(true),
                        destructive: None,
                        idempotent: None,
                    }),
                },
            ],
        }]
    }

    #[test]
    fn sanitize_and_short_names() {
        assert_eq!(sanitize_name("My Tool!"), "my-tool");
        assert_eq!(sanitize_name("__a__b__"), "a__b");
        assert_eq!(plugin_short_name("my-plugin@example.org", "X"), "my-plugin");
        assert_eq!(
            plugin_short_name("{12345678-1234-1234-1234-123456789abc}", "Fancy Plugin"),
            "fancy-plugin"
        );
        assert_eq!(plugin_short_name("@x.org", ""), "plugin");
    }

    #[test]
    fn expose_tools_naming_limits_and_determinism() {
        let long = "t".repeat(100);
        let src = vec![
            PluginToolSource {
                id: "a@x.org".into(),
                name: "A".into(),
                tools: vec![
                    PluginTool {
                        name: "Do It".into(),
                        description: "".into(),
                        input_schema: json!({ "type": "object" }),
                        output_schema: None,
                        annotations: None,
                    },
                    PluginTool {
                        name: long,
                        description: "".into(),
                        input_schema: json!({ "type": "object" }),
                        output_schema: None,
                        annotations: None,
                    },
                    PluginTool {
                        name: "search_library".into(),
                        description: "".into(),
                        input_schema: json!({ "type": "object" }),
                        output_schema: None,
                        annotations: None,
                    },
                ],
            },
            PluginToolSource {
                id: "a@y.org".into(),
                name: "A too".into(),
                tools: vec![PluginTool {
                    name: "Do It".into(),
                    description: "".into(),
                    input_schema: json!({ "type": "object" }),
                    output_schema: None,
                    annotations: None,
                }],
            },
            PluginToolSource {
                id: "b@x.org".into(),
                name: "B".into(),
                tools: vec![
                    PluginTool {
                        name: "!!!".into(),
                        description: "".into(),
                        input_schema: json!({ "type": "object" }),
                        output_schema: None,
                        annotations: None,
                    },
                    PluginTool {
                        name: "x".into(),
                        description: "".into(),
                        input_schema: json!({ "type": "object" }),
                        output_schema: None,
                        annotations: None,
                    },
                ],
            },
        ];
        let r = expose_tools(&src, &["a__search_library"]);
        let names: Vec<&str> = r.tools.iter().map(|t| t.name.as_str()).collect();
        let uniq: HashSet<&str> = names.iter().copied().collect();
        assert_eq!(uniq.len(), names.len());
        assert!(names.contains(&"a__do-it"));
        assert!(names.contains(&"a_2__do-it"));
        assert!(names.contains(&"b__x"));
        assert!(names.contains(&"a__search_library_2"));
        for n in &names {
            assert!(n.len() <= 64);
            assert!(
                n.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
            );
        }
        assert_eq!(r.skipped.len(), 1);

        let rev: Vec<PluginToolSource> = src.into_iter().rev().collect();
        let mut r2_names: Vec<String> = expose_tools(&rev, &["a__search_library"])
            .tools
            .into_iter()
            .map(|t| t.name)
            .collect();
        r2_names.sort();
        let mut r1_names: Vec<String> = names.into_iter().map(str::to_owned).collect();
        r1_names.sort();
        assert_eq!(r2_names, r1_names);
    }

    #[test]
    fn non_object_schema_is_skipped() {
        let r = expose_tools(
            &[PluginToolSource {
                id: "p@x.org".into(),
                name: "P".into(),
                tools: vec![
                    PluginTool {
                        name: "bad".into(),
                        description: "".into(),
                        input_schema: json!({ "type": "array" }),
                        output_schema: None,
                        annotations: None,
                    },
                    PluginTool {
                        name: "ok".into(),
                        description: "".into(),
                        input_schema: json!({ "type": "object" }),
                        output_schema: None,
                        annotations: None,
                    },
                ],
            }],
            &[],
        );
        let names: Vec<&str> = r.tools.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, vec!["p__ok"]);
        assert!(r.skipped[0].contains("bad"));
    }

    #[test]
    fn validate_args_cache_bounded_and_correct() {
        let mk = |n: usize| {
            let prop = format!("p{n}");
            json!({
                "type": "object",
                "properties": { (prop.clone()): { "type": "string" } },
                "required": [prop]
            })
        };
        for i in 0..500 {
            let prop = format!("p{i}");
            assert_eq!(validate_args(&mk(i), &json!({ (prop): "v" })), None);
        }
        assert!(validator_cache_size() <= 64);
        assert!(validate_args(&mk(0), &json!({})).is_some());
        assert_eq!(validate_args(&mk(0), &json!({ "p0": "v" })), None);
    }

    #[test]
    fn run_plugin_tool_validation_errors_and_structured_output() {
        let exposed = expose_tools(&sample_sources(), BUILTIN_TOOL_NAMES).tools;
        let count = exposed
            .iter()
            .find(|t| t.name == "mcp-tools__count_tagged")
            .unwrap();
        let add_tag = exposed
            .iter()
            .find(|t| t.name == "mcp-tools__add_tag")
            .unwrap();
        let stats = exposed.iter().find(|t| t.name == "mcp-tools__stats").unwrap();

        let p = FakeProvider {
            sources: sample_sources(),
            fail_list: false,
            reply: Box::new(|tool, args| {
                Ok(serde_json::to_string(&json!({ "tool": tool, "args": args })).unwrap())
            }),
        };

        let ok = run_plugin_tool(&p, count, &json!({ "tag": "lung", "limit": 3 }));
        assert_ne!(ok.is_error, Some(true));
        let parsed: Value = serde_json::from_str(&ok.content[0].text).unwrap();
        assert_eq!(parsed["tool"], "count_tagged");

        // Invalid arguments
        assert_eq!(run_plugin_tool(&p, count, &json!({})).is_error, Some(true));
        assert_eq!(
            run_plugin_tool(&p, count, &json!({ "tag": 5 })).is_error,
            Some(true)
        );
        assert_eq!(
            run_plugin_tool(&p, count, &json!({ "tag": "a", "limit": 99 })).is_error,
            Some(true)
        );
        assert_eq!(
            run_plugin_tool(&p, count, &json!({ "tag": "a", "nope": 1 })).is_error,
            Some(true)
        );

        // Plain text and output schema enforcement
        let plain_p = FakeProvider {
            sources: sample_sources(),
            fail_list: false,
            reply: Box::new(|_, _| Ok("plain words".into())),
        };
        let plain = run_plugin_tool(&plain_p, add_tag, &json!({ "key": "AAAAAAA1" }));
        assert_eq!(plain.content[0].text, "plain words");

        let stats_ok_p = FakeProvider {
            sources: sample_sources(),
            fail_list: false,
            reply: Box::new(|_, _| Ok(r#"{"n": 3}"#.into())),
        };
        let s_ok = run_plugin_tool(&stats_ok_p, stats, &json!({}));
        assert_ne!(s_ok.is_error, Some(true));
        assert_eq!(s_ok.structured_content, Some(json!({ "n": 3 })));

        let stats_bad_p = FakeProvider {
            sources: sample_sources(),
            fail_list: false,
            reply: Box::new(|_, _| Ok(r#"{"n": "three"}"#.into())),
        };
        let s_bad = run_plugin_tool(&stats_bad_p, stats, &json!({}));
        assert_eq!(s_bad.is_error, Some(true));
        assert!(s_bad.content[0].text.contains("output schema"));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn list_and_call_with_failing_provider() {
        let _provider_lock = crate::mcp::plugin_tools::global_provider_test_lock();
        let db = RusqliteBackend::open_library(":memory:").unwrap();
        let bad = FakeProvider {
            sources: sample_sources(),
            fail_list: true,
            reply: Box::new(|_, _| Ok("{}".into())),
        };
        let opts = McpOptions {
            plugin_tools: Some(&bad),
            ..Default::default()
        };
        assert_eq!(
            list_all_tools(&opts).len(),
            crate::mcp::tools::BUILTIN_TOOL_NAMES.len()
        );
        let r = call_any_tool(&db, "list_collections", &json!({}), &opts);
        assert_ne!(r.is_error, Some(true));
    }
}
