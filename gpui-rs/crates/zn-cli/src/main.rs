use base64::{Engine as _, engine::general_purpose::STANDARD};
use clap::{Arg, ArgAction, ArgMatches, Command as ClapCmd, builder::BoolishValueParser};
use serde_json::{Map, Number, Value, json};
use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitCode, Stdio};

#[cfg(test)]
mod tests;

const LIB_ID: &str = "__zinc_library_file";
const OUT_ID: &str = "__zinc_out";
const JSON_ID: &str = "__zinc_json";
const POS_ID: &str = "__zinc_pos";

struct McpClient {
    child: Child,
    stdin: Option<BufWriter<ChildStdin>>,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl McpClient {
    fn spawn(exe: &Path, library: Option<&str>) -> Result<Self, String> {
        let mut cmd = Command::new(exe);
        // Not `--mcp-stdio`: that is for AI apps and refuses while they are turned off in Zinc.
        cmd.arg("--command-stdio")
            .args(library)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x0800_0000); // CREATE_NO_WINDOW
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to start {}: {e}", exe.display()))?;
        let stdin = BufWriter::new(child.stdin.take().ok_or("no child stdin")?);
        let stdout = BufReader::new(child.stdout.take().ok_or("no child stdout")?);
        let mut c = Self {
            child,
            stdin: Some(stdin),
            stdout,
            next_id: 1,
        };
        c.request("initialize", json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "zinc", "version": env!("CARGO_PKG_VERSION") } }))?;
        c.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))?;
        Ok(c)
    }
    fn send(&mut self, msg: &Value) -> Result<(), String> {
        let w = self.stdin.as_mut().ok_or("connection closed")?;
        writeln!(w, "{msg}")
            .and_then(|()| w.flush())
            .map_err(|e| format!("failed to write to zinc-gpui: {e}"))
    }
    fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))?;
        let mut line = String::new();
        loop {
            line.clear();
            if self
                .stdout
                .read_line(&mut line)
                .map_err(|e| format!("read failed: {e}"))?
                == 0
            {
                return Err("zinc-gpui closed the connection before replying".into());
            }
            let t = line.trim();
            if t.is_empty() {
                continue;
            }
            let val: Value = serde_json::from_str(t).map_err(|e| format!("bad JSON reply: {e}"))?;
            if val.get("id").and_then(Value::as_u64) != Some(id) {
                continue;
            }
            return match val.get("error") {
                Some(e) => Err(str_at(e, "message").to_owned()),
                None => Ok(val.get("result").cloned().unwrap_or(Value::Null)),
            };
        }
    }
    fn finish(self) {
        drop(self);
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        self.stdin.take();
        let _ = self.child.wait();
    }
}

fn find_zinc_exe() -> Result<PathBuf, String> {
    if let Ok(p) = std::env::var("ZINC_EXE")
        && !p.trim().is_empty()
    {
        let pb = PathBuf::from(&p);
        return pb
            .is_file()
            .then_some(pb)
            .ok_or_else(|| format!("ZINC_EXE missing: {p}"));
    }
    let name = if cfg!(windows) {
        "zinc-gpui.exe"
    } else {
        "zinc-gpui"
    };
    let me = std::env::current_exe().map_err(|e| format!("cannot locate this program: {e}"))?;
    let mut cands = Vec::new();
    for base in [
        me.parent().map(Path::to_path_buf),
        std::fs::canonicalize(&me)
            .ok()
            .and_then(|c| c.parent().map(Path::to_path_buf)),
    ] {
        if let Some(d) = base {
            cands.push(d.join(name));
            // The Windows installer keeps the command in a folder of its own.
            cands.push(d.join("..").join(name));
            cands.push(d.join("../MacOS").join(name));
        }
    }
    if let Ok(appdir) = std::env::var("APPDIR") {
        cands.push(Path::new(&appdir).join("usr/bin").join(name));
    }
    cands.into_iter().find(|p| p.is_file()).ok_or_else(|| {
        format!(
            "could not find {name} next to {} (set ZINC_EXE)",
            me.display()
        )
    })
}

fn str_at<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

fn to_kebab(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len() + 4);
    for (i, &c) in chars.iter().enumerate() {
        if c == '_' || c == '-' {
            if !out.is_empty() && !out.ends_with('-') {
                out.push('-');
            }
            continue;
        }
        if c.is_ascii_uppercase() {
            let prev_lower_or_digit =
                i > 0 && (chars[i - 1].is_ascii_lowercase() || chars[i - 1].is_ascii_digit());
            let prev_upper = i > 0 && chars[i - 1].is_ascii_uppercase();
            let next_lower = chars.get(i + 1).is_some_and(char::is_ascii_lowercase);
            if (prev_lower_or_digit || (prev_upper && next_lower)) && !out.ends_with('-') {
                out.push('-');
            }
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

fn prop_flags(props: &Map<String, Value>) -> BTreeMap<&str, String> {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let mapped: Vec<(&str, String)> = props.keys().map(|k| (k.as_str(), to_kebab(k))).collect();
    for (_, kebab) in &mapped {
        *counts.entry(kebab.clone()).or_default() += 1;
    }
    mapped
        .into_iter()
        .map(|(k, kebab)| {
            let flag = if counts[&kebab] > 1 {
                k.to_owned()
            } else {
                kebab
            };
            (k, flag)
        })
        .collect()
}

fn has_prop(flags: &BTreeMap<&str, String>, name: &str) -> bool {
    flags.values().any(|f| f == name)
}

fn default_positional<'a>(props: &'a Map<String, Value>, required: &[&str]) -> Option<&'a str> {
    if required.len() == 1 && props.contains_key(required[0]) {
        return props.get_key_value(required[0]).map(|(k, _)| k.as_str());
    }
    let req_arr: Vec<&str> = required
        .iter()
        .copied()
        .filter(|k| props.get(*k).is_some_and(|s| str_at(s, "type") == "array"))
        .collect();
    if req_arr.len() == 1 {
        return props.get_key_value(req_arr[0]).map(|(k, _)| k.as_str());
    }
    let arrs: Vec<&str> = props
        .iter()
        .filter(|(_, s)| str_at(s, "type") == "array")
        .map(|(k, _)| k.as_str())
        .collect();
    (required.is_empty() && arrs.len() == 1).then(|| arrs[0])
}

fn make_arg(key: &str, flag: &str, schema: &Value) -> Arg {
    let ty = str_at(schema, "type");
    let mut arg = Arg::new(key.to_owned()).long(flag.to_owned());
    if flag != key {
        arg = arg.alias(key.to_owned());
    }
    let mut help = str_at(schema, "description").to_owned();
    if let Some(def) = schema.get("default") {
        let sep = if help.is_empty() { "" } else { " " };
        help.push_str(&format!("{sep}[default: {def}]"));
    }
    if !help.is_empty() {
        arg = arg.help(help);
    }
    match ty {
        "boolean" => arg
            .num_args(0..=1)
            .default_missing_value("true")
            .value_parser(BoolishValueParser::new()),
        "array" => arg
            .action(ArgAction::Append)
            .allow_hyphen_values(true)
            .value_name("VAL|JSON|-"),
        _ => {
            arg = arg.allow_hyphen_values(true).value_name(if ty.is_empty() {
                "VAL".to_owned()
            } else {
                ty.to_owned()
            });
            if let Some(vals) = schema["enum"].as_array() {
                let p: Vec<String> = vals
                    .iter()
                    .map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_owned))
                    .collect();
                arg = arg.value_parser(p);
            }
            arg
        }
    }
}

fn build_cli(tools: &[Value]) -> ClapCmd {
    let mut root = ClapCmd::new("zinc")
        .about("Run Zinc's MCP tools from the terminal")
        .disable_help_subcommand(true)
        .arg(
            Arg::new(LIB_ID)
                .long("library-file")
                .value_name("PATH")
                .help("Open another library file (before the tool name)"),
        );
    let empty = Map::new();
    for tool in tools {
        let name = str_at(tool, "name");
        let cmd_name = name.replace('_', "-");
        let schema = &tool["inputSchema"];
        let props = schema["properties"].as_object().unwrap_or(&empty);
        let flags = prop_flags(props);
        let req: Vec<&str> = schema["required"]
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let main_prop = default_positional(props, &req);
        let out_long = if has_prop(&flags, "out") {
            "zinc-out"
        } else {
            "out"
        };
        let json_long = if has_prop(&flags, "json") {
            "zinc-json"
        } else {
            "json"
        };
        let mut sub = ClapCmd::new(cmd_name.clone())
            .arg(
                Arg::new(OUT_ID)
                    .long(out_long)
                    .value_name("FILE")
                    .help("Save image output to a file"),
            )
            .arg(
                Arg::new(JSON_ID)
                    .long(json_long)
                    .value_name("JSON|-")
                    .allow_hyphen_values(true)
                    .help("Pass full input as JSON (or '-' for stdin)"),
            );
        if cmd_name != name {
            sub = sub.alias(name.to_owned());
        }
        let title = str_at(tool, "title");
        if !title.is_empty() {
            sub = sub.about(title.to_owned());
        }
        let desc = str_at(tool, "description");
        if !desc.is_empty() {
            sub = sub.long_about(desc.to_owned());
        }
        for (k, ps) in props {
            let mut arg = make_arg(k, &flags[k.as_str()], ps);
            if req.contains(&k.as_str()) {
                arg = if main_prop == Some(k.as_str()) {
                    arg.required_unless_present_any([POS_ID, JSON_ID])
                } else {
                    arg.required_unless_present(JSON_ID)
                };
            }
            sub = sub.arg(arg);
        }
        if let Some(pk) = main_prop {
            let is_arr = str_at(&props[pk], "type") == "array";
            let mut pos = Arg::new(POS_ID).value_name(flags[pk].clone()).hide(true);
            if is_arr {
                pos = pos.action(ArgAction::Append);
            }
            sub = sub.arg(pos);
        }
        root = root.subcommand(sub);
    }
    root
}

fn parse_scalar(raw: &str, schema: &Value, flag: &str) -> Result<Value, String> {
    match str_at(schema, "type") {
        "boolean" => match raw.to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" => Ok(Value::Bool(true)),
            "false" | "0" | "no" => Ok(Value::Bool(false)),
            _ => Err(format!("invalid boolean for --{flag}: '{raw}'")),
        },
        "integer" => raw
            .parse::<i64>()
            .map(Into::into)
            .map_err(|_| format!("invalid integer for --{flag}: '{raw}'")),
        "number" => raw.parse::<i64>().map(Into::into).or_else(|_| {
            raw.parse::<f64>()
                .ok()
                .filter(|f| f.is_finite())
                .and_then(Number::from_f64)
                .map(Value::Number)
                .ok_or_else(|| format!("invalid number for --{flag}: '{raw}'"))
        }),
        "object" => serde_json::from_str::<Value>(raw)
            .map_err(|e| format!("invalid JSON for --{flag}: {e}"))
            .and_then(|v| {
                v.is_object()
                    .then_some(v)
                    .ok_or_else(|| format!("expected JSON object for --{flag}"))
            }),
        "string" => Ok(Value::String(raw.to_owned())),
        _ => Ok(serde_json::from_str(raw).unwrap_or_else(|_| Value::String(raw.to_owned()))),
    }
}

fn matches_to_args(
    tool: &Value,
    m: &ArgMatches,
    read_stdin: &mut impl FnMut() -> Result<String, String>,
) -> Result<Map<String, Value>, String> {
    let schema = &tool["inputSchema"];
    let empty = Map::new();
    let props = schema["properties"].as_object().unwrap_or(&empty);
    let flags = prop_flags(props);
    let req: Vec<&str> = schema["required"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let mut args = Map::new();
    let mut stdin_used = false;
    let mut take_stdin = || {
        if stdin_used {
            return Err("standard input can only be read once".to_owned());
        }
        stdin_used = true;
        let s = read_stdin()?;
        Ok(s.strip_prefix('\u{feff}').unwrap_or(&s).to_owned())
    };
    if let Some(raw) = m.get_one::<String>(JSON_ID) {
        let text = if raw == "-" {
            take_stdin()?
        } else {
            raw.clone()
        };
        let val: Value = serde_json::from_str(&text).map_err(|e| format!("invalid --json: {e}"))?;
        for (k, v) in val.as_object().ok_or("expected JSON object for --json")? {
            args.insert(k.clone(), v.clone());
        }
    }
    let push_list = |args: &mut Map<String, Value>,
                     k: &str,
                     flag: &str,
                     raws: Vec<&String>,
                     ps: &Value,
                     take_stdin: &mut dyn FnMut() -> Result<String, String>|
     -> Result<(), String> {
        let items = &ps["items"];
        let arr = args
            .entry(k.to_owned())
            .or_insert_with(|| Value::Array(Vec::new()))
            .as_array_mut()
            .ok_or_else(|| format!("expected array for --{flag}"))?;
        for raw in raws {
            if raw == "-" {
                for line in take_stdin()?
                    .lines()
                    .map(|l| l.trim_end_matches('\r'))
                    .filter(|l| !l.trim().is_empty())
                {
                    arr.push(parse_scalar(line, items, flag)?);
                }
            } else if raw.trim_start().starts_with('[')
                && let Ok(Value::Array(vs)) = serde_json::from_str::<Value>(raw)
            {
                arr.extend(vs);
            } else {
                arr.push(parse_scalar(raw, items, flag)?);
            }
        }
        Ok(())
    };
    for (k, ps) in props {
        let flag = flags[k.as_str()].as_str();
        match str_at(ps, "type") {
            "boolean" => {
                if let Some(&b) = m.get_one::<bool>(k.as_str()) {
                    args.insert(k.clone(), Value::Bool(b));
                }
            }
            "array" => {
                if let Some(vals) = m.get_many::<String>(k.as_str()) {
                    push_list(&mut args, k, flag, vals.collect(), ps, &mut take_stdin)?;
                }
            }
            _ => {
                if let Some(raw) = m.get_one::<String>(k.as_str()) {
                    args.insert(k.clone(), parse_scalar(raw, ps, flag)?);
                }
            }
        }
    }
    if let Some(pk) = default_positional(props, &req)
        && let Some(vals) = m.get_many::<String>(POS_ID)
    {
        let flag = flags[pk].as_str();
        if str_at(&props[pk], "type") == "array" {
            push_list(
                &mut args,
                pk,
                flag,
                vals.collect(),
                &props[pk],
                &mut take_stdin,
            )?;
        } else {
            let v: Vec<&String> = vals.collect();
            if v.len() > 1 {
                return Err(format!("unexpected extra argument '{}'", v[1]));
            }
            args.insert(pk.to_owned(), parse_scalar(v[0], &props[pk], flag)?);
        }
    }
    Ok(args)
}

fn write_stdout(s: &str) -> u8 {
    let mut out = io::stdout().lock();
    let nl = if !s.is_empty() && !s.ends_with('\n') {
        b"\n".as_slice()
    } else {
        b""
    };
    match out
        .write_all(s.as_bytes())
        .and_then(|()| out.write_all(nl))
        .and_then(|()| out.flush())
    {
        Ok(()) => 0,
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => 0,
        Err(_) => 1,
    }
}

fn emit_result(result: &Value, out_file: Option<&Path>) -> u8 {
    let is_err = result["isError"].as_bool().unwrap_or(false);
    let (mut img_idx, mut saw_text) = (0usize, false);
    for b in result["content"].as_array().into_iter().flatten() {
        match str_at(b, "type") {
            "text" => {
                saw_text = true;
                if is_err {
                    let _ = writeln!(io::stderr(), "{}", str_at(b, "text"));
                } else if write_stdout(str_at(b, "text")) != 0 {
                    return 1;
                }
            }
            "image" if !is_err => {
                if let (Some(base), Some(data)) = (out_file, b["data"].as_str()) {
                    let clean: Vec<u8> =
                        data.bytes().filter(|x| !x.is_ascii_whitespace()).collect();
                    let bytes = match STANDARD.decode(clean) {
                        Ok(x) => x,
                        Err(e) => return fail(1, format!("invalid image data: {e}")),
                    };
                    let dest = if img_idx == 0 {
                        base.to_path_buf()
                    } else {
                        let stem = base.file_stem().and_then(|s| s.to_str()).unwrap_or("out");
                        let name = base.extension().and_then(|s| s.to_str()).map_or_else(
                            || format!("{stem}-{}", img_idx + 1),
                            |e| format!("{stem}-{}.{e}", img_idx + 1),
                        );
                        base.with_file_name(name)
                    };
                    if let Err(e) = std::fs::write(&dest, bytes) {
                        return fail(1, format!("failed to write {}: {e}", dest.display()));
                    }
                    img_idx += 1;
                } else {
                    let _ = writeln!(
                        io::stderr(),
                        "zinc: {} image omitted (pass --out <file> to save it)",
                        str_at(b, "mimeType")
                    );
                }
            }
            _ => {}
        }
    }
    if is_err {
        if !saw_text {
            let _ = writeln!(io::stderr(), "zinc: tool failed");
        }
        1
    } else {
        0
    }
}

fn fail(code: u8, msg: impl std::fmt::Display) -> u8 {
    let _ = writeln!(io::stderr(), "zinc: {msg}");
    code
}

fn run(raw: &[String]) -> u8 {
    let lib = match raw.first().map(String::as_str) {
        Some("--library-file") if raw.len() < 2 => {
            return fail(2, "a value is required for '--library-file <PATH>'");
        }
        Some("--library-file") => Some(raw[1].as_str()),
        Some(s) => s.strip_prefix("--library-file="),
        None => None,
    };
    let exe = match find_zinc_exe() {
        Ok(p) => p,
        Err(e) => return fail(1, e),
    };
    let mut client = match McpClient::spawn(&exe, lib) {
        Ok(c) => c,
        Err(e) => return fail(1, e),
    };
    let tools = match client.request("tools/list", json!({})) {
        Ok(r) => r["tools"].as_array().cloned().unwrap_or_default(),
        Err(e) => return fail(1, e),
    };
    let mut cmd = build_cli(&tools);
    let matches = match cmd
        .try_get_matches_from_mut(std::iter::once("zinc".to_owned()).chain(raw.iter().cloned()))
    {
        Ok(m) => m,
        Err(e) => {
            let _ = e.print();
            return e.exit_code() as u8;
        }
    };
    let Some((sub_name, sub_m)) = matches.subcommand() else {
        let _ = cmd.print_help();
        let _ = writeln!(io::stdout());
        return 0;
    };
    let tool = tools
        .iter()
        .find(|t| str_at(t, "name").replace('_', "-") == sub_name)
        .expect("matched tool");
    let mut read_stdin = || {
        let mut b = String::new();
        io::stdin()
            .read_to_string(&mut b)
            .map_err(|e| format!("failed to read stdin: {e}"))?;
        Ok(b)
    };
    let args = match matches_to_args(tool, sub_m, &mut read_stdin) {
        Ok(a) => a,
        Err(e) => return fail(2, e),
    };
    let out = sub_m.get_one::<String>(OUT_ID).map(PathBuf::from);
    let code = match client.request(
        "tools/call",
        json!({ "name": str_at(tool, "name"), "arguments": Value::Object(args) }),
    ) {
        Ok(res) => emit_result(&res, out.as_deref()),
        Err(e) => fail(1, e),
    };
    client.finish();
    code
}

fn main() -> ExitCode {
    ExitCode::from(run(&std::env::args().skip(1).collect::<Vec<_>>()))
}
