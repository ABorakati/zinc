//! QuickJS bytecode for every JavaScript file the desktop app runs: the citeproc-js bundle and the
//! Zotero translators (see `zn-wasm-runtime`).
//!
//! Scripts are compiled as plain *global scripts* (not modules), so top-level `function`/`var`
//! declarations become globals and sloppy-mode code behaves exactly as when evaluated from source.
//!
//! Bytecode reaches a run from, in order: (1) a file shipped next to the source (`*.qbc`, written
//! at packaging time by `zinc-gpui --precompile-js <vendor-dir>`), (2) the app cache folder
//! (written on first use), (3) the source itself. A file is only used when its header key matches:
//! hash of the source text(s) + QuickJS version + binding id + crate version + target. Any problem
//! (missing, truncated, corrupt, wrong key, rejected by QuickJS) silently moves to the next
//! option; bytecode never makes a run fail.
//!
//! File layout: `ZNQJSBC2` | key (16 ASCII hex) | payload length (u64 LE) | payload FNV-1a 64
//! (u64 LE) | payload.

use std::ffi::{CStr, CString};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use rquickjs::{Context, Ctx, Runtime, Value, qjs};

const MAGIC: &[u8; 8] = b"ZNQJSBC2";
const KEY_LEN: usize = 16;
const HEADER_LEN: usize = 8 + KEY_LEN + 8 + 8;
/// Keep in step with the `rquickjs` version in `gpui-rs/Cargo.toml`.
const BINDING_ID: &str = "rquickjs-0.15";
const COMPILE_STACK_BYTES: usize = 8 * 1024 * 1024;
const COMPILE_MEMORY_BYTES: usize = 256 * 1024 * 1024;

pub fn fnv1a64(parts: &[&[u8]]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for part in parts {
        for &b in *part {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        h ^= 0xff;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// Version string of the linked QuickJS engine.
pub fn quickjs_version() -> String {
    // SAFETY: JS_GetVersion returns a pointer to a static NUL-terminated string.
    unsafe { CStr::from_ptr(qjs::JS_GetVersion()) }
        .to_string_lossy()
        .into_owned()
}

/// Cache key for bytecode compiled from `parts` (source texts, prelude, ...) on this build/target.
pub fn cache_key(parts: &[&[u8]]) -> String {
    let target = format!(
        "{}-{}-{}-{}",
        std::env::consts::OS,
        std::env::consts::ARCH,
        usize::BITS,
        if cfg!(target_endian = "big") {
            "be"
        } else {
            "le"
        }
    );
    let version = quickjs_version();
    let mut all: Vec<&[u8]> = parts.to_vec();
    all.push(version.as_bytes());
    all.push(BINDING_ID.as_bytes());
    all.push(env!("CARGO_PKG_VERSION").as_bytes());
    all.push(target.as_bytes());
    format!("{:016x}", fnv1a64(&all))
}

/// Shipped bytecode sits next to its source: `x.js` -> `x.qbc`.
pub fn shipped_path(js: &Path) -> PathBuf {
    js.with_extension("qbc")
}

/// Folder for first-use bytecode caches (app config area, never the library folder).
/// `ZN_JS_CACHE_DIR` overrides it; `off`, `0` or empty disables the cache.
pub fn cache_dir() -> Option<PathBuf> {
    crate::styles::js_bytecode_cache_dir()
}

/// Read a bytecode file; returns the payload only when header, key, length and checksum match.
pub fn read_valid(path: &Path, key: &str) -> Option<Vec<u8>> {
    let bytes = fs::read(path).ok()?;
    if bytes.len() < HEADER_LEN || &bytes[..8] != MAGIC || &bytes[8..8 + KEY_LEN] != key.as_bytes()
    {
        return None;
    }
    let len = u64::from_le_bytes(bytes[24..32].try_into().ok()?);
    let sum = u64::from_le_bytes(bytes[32..40].try_into().ok()?);
    let payload = &bytes[HEADER_LEN..];
    if payload.is_empty() || payload.len() as u64 != len || fnv1a64(&[payload]) != sum {
        return None;
    }
    Some(payload.to_vec())
}

/// Write a bytecode file atomically (temp file in the same folder, then rename).
pub fn write_file_atomic(final_path: &Path, key: &str, payload: &[u8]) -> std::io::Result<()> {
    let dir = final_path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(
        ".{}.{}.{}.tmp",
        final_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("js"),
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let result = (|| {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(MAGIC)?;
        f.write_all(key.as_bytes())?;
        f.write_all(&(payload.len() as u64).to_le_bytes())?;
        f.write_all(&fnv1a64(&[payload]).to_le_bytes())?;
        f.write_all(payload)?;
        f.sync_all()?;
        fs::rename(&tmp, final_path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Compile `source` as a global script to bytecode inside `ctx`.
pub fn compile_global_script_in(ctx: &Ctx<'_>, source: &str, name: &str) -> Result<Vec<u8>> {
    let src = CString::new(source).map_err(|_| anyhow!("script contains a NUL byte"))?;
    let cname = CString::new(name).map_err(|_| anyhow!("bad script name"))?;
    let raw = ctx.as_raw().as_ptr();
    // SAFETY: valid context, NUL-terminated source/name; the result is owned by `val`.
    let jsv = unsafe {
        qjs::JS_Eval(
            raw,
            src.as_ptr(),
            source.len() as _,
            cname.as_ptr(),
            (qjs::JS_EVAL_TYPE_GLOBAL | qjs::JS_EVAL_FLAG_COMPILE_ONLY) as i32,
        )
    };
    let val = unsafe { Value::from_raw(ctx.clone(), jsv) };
    if val.is_exception() {
        return Err(anyhow!("compile of {name} failed: {:?}", ctx.catch()));
    }
    let mut len: usize = 0;
    let buf = unsafe {
        qjs::JS_WriteObject(
            raw,
            &mut len as *mut usize as *mut _,
            val.as_raw(),
            qjs::JS_WRITE_OBJ_BYTECODE as i32,
        )
    };
    if buf.is_null() {
        return Err(anyhow!(
            "bytecode serialisation of {name} failed: {:?}",
            ctx.catch()
        ));
    }
    let out = unsafe { std::slice::from_raw_parts(buf, len) }.to_vec();
    unsafe { qjs::js_free(raw, buf as _) };
    Ok(out)
}

/// Compile `source` as a global script to bytecode in a throwaway runtime.
pub fn compile_global_script(source: &str, name: &str) -> Result<Vec<u8>> {
    let rt = Runtime::new().map_err(|e| anyhow!("QuickJS Runtime::new failed: {e}"))?;
    rt.set_max_stack_size(COMPILE_STACK_BYTES);
    rt.set_memory_limit(COMPILE_MEMORY_BYTES);
    let ctx = Context::full(&rt).map_err(|e| anyhow!("QuickJS Context::full failed: {e}"))?;
    ctx.with(|ctx| compile_global_script_in(&ctx, source, name))
}

/// Evaluate bytecode produced by [`compile_global_script`] as a global script in `ctx`.
/// Bytes are copied by QuickJS, so `bytes` need not outlive the call.
/// How [`eval_global_bytecode_split`] failed.
pub enum BytecodeEvalError {
    /// QuickJS would not load the bytes; nothing ran, so the caller can use the source instead.
    Rejected(anyhow::Error),
    /// The bytecode loaded and ran, and the script threw; running the source would run it twice.
    Threw(anyhow::Error),
}

/// Like [`eval_global_bytecode`], telling "not loadable" apart from "ran and threw".
pub fn eval_global_bytecode_split(
    ctx: &Ctx<'_>,
    bytes: &[u8],
) -> std::result::Result<(), BytecodeEvalError> {
    let raw = ctx.as_raw().as_ptr();
    // SAFETY: as in `eval_global_bytecode`.
    let obj = unsafe {
        qjs::JS_ReadObject(
            raw,
            bytes.as_ptr(),
            bytes.len() as _,
            qjs::JS_READ_OBJ_BYTECODE as i32,
        )
    };
    if unsafe { qjs::JS_VALUE_GET_TAG(obj) } == qjs::JS_TAG_EXCEPTION {
        let _ = unsafe { Value::from_raw(ctx.clone(), obj) };
        return Err(BytecodeEvalError::Rejected(anyhow!(
            "QuickJS rejected bytecode: {:?}",
            ctx.catch()
        )));
    }
    let res = unsafe { qjs::JS_EvalFunction(raw, obj) };
    let val = unsafe { Value::from_raw(ctx.clone(), res) };
    if val.is_exception() {
        return Err(BytecodeEvalError::Threw(anyhow!("{:?}", ctx.catch())));
    }
    Ok(())
}

pub fn eval_global_bytecode(ctx: &Ctx<'_>, bytes: &[u8]) -> Result<()> {
    let raw = ctx.as_raw().as_ptr();
    // SAFETY: bytes passed our header/key/checksum check; QuickJS validates its own bytecode
    // version and structure and reports an exception otherwise.
    let obj = unsafe {
        qjs::JS_ReadObject(
            raw,
            bytes.as_ptr(),
            bytes.len() as _,
            qjs::JS_READ_OBJ_BYTECODE as i32,
        )
    };
    if unsafe { qjs::JS_VALUE_GET_TAG(obj) } == qjs::JS_TAG_EXCEPTION {
        let _ = unsafe { Value::from_raw(ctx.clone(), obj) };
        return Err(anyhow!("QuickJS rejected bytecode: {:?}", ctx.catch()));
    }
    // JS_EvalFunction consumes `obj`.
    let res = unsafe { qjs::JS_EvalFunction(raw, obj) };
    let val = unsafe { Value::from_raw(ctx.clone(), res) };
    if val.is_exception() {
        return Err(anyhow!("evaluating bytecode failed: {:?}", ctx.catch()));
    }
    Ok(())
}
