//! The JavaScript behaviours the note editor's code relies on: `parseInt`, `Number()`, `trim`, `encodeURIComponent`,
//! `decodeURIComponent`, `JSON.stringify` number formatting and object key order, and a random id.

use serde_json::{Map, Number, Value};

/// JS `\s` (and `String.prototype.trim`).
pub fn is_js_space(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
}

pub fn trim(s: &str) -> &str {
    s.trim_matches(is_js_space)
}

/// `parseInt(s)` (radix 10): None for NaN.
pub fn parse_int(s: &str) -> Option<i64> {
    let s = s.trim_start_matches(is_js_space);
    let (neg, rest) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    let n: i64 = digits.parse().unwrap_or(i64::MAX);
    Some(if neg { -n } else { n })
}

/// `Number(s)`: None for NaN.
pub fn to_number(s: &str) -> Option<f64> {
    let t = trim(s);
    if t.is_empty() {
        return Some(0.0);
    }
    let lower = t.to_ascii_lowercase();
    for (p, radix) in [("0x", 16), ("0o", 8), ("0b", 2)] {
        if let Some(rest) = lower.strip_prefix(p) {
            return u64::from_str_radix(rest, radix).ok().map(|n| n as f64);
        }
    }
    match t {
        "Infinity" | "+Infinity" => return Some(f64::INFINITY),
        "-Infinity" => return Some(f64::NEG_INFINITY),
        _ => {}
    }
    // Rust accepts "inf", "nan" and a few other spellings JS does not
    if !t.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-')) {
        return None;
    }
    t.parse::<f64>().ok()
}

/// A JS number as a JSON value (NaN and the infinities are `null`, as `JSON.stringify` writes them).
pub fn number_value(n: Option<f64>) -> Value {
    match n {
        Some(n) if n.is_finite() => {
            if n == n.trunc() && n.abs() < 9.0e15 {
                Value::from(n as i64)
            } else {
                Number::from_f64(n).map(Value::Number).unwrap_or(Value::Null)
            }
        }
        _ => Value::Null,
    }
}

pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

/// `String(value)` for the values notes hold.
pub fn to_string(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => number_string(n.as_f64().unwrap_or(f64::NAN), n.as_i64()),
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().map(|x| if x.is_null() { String::new() } else { to_string(x) }).collect::<Vec<_>>().join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}

fn number_string(f: f64, i: Option<i64>) -> String {
    if let Some(i) = i {
        return i.to_string();
    }
    js_f64(f)
}

/// `Number.prototype.toString`
pub fn js_f64(f: f64) -> String {
    if f.is_nan() {
        return "NaN".into();
    }
    if f.is_infinite() {
        return if f > 0.0 { "Infinity".into() } else { "-Infinity".into() };
    }
    if f == 0.0 {
        return "0".into();
    }
    let neg = f < 0.0;
    let e = format!("{:e}", f.abs());
    let (mant, exp) = e.split_once('e').unwrap();
    let exp: i32 = exp.parse().unwrap();
    let digits: String = mant.chars().filter(|c| *c != '.').collect();
    let k = digits.len() as i32;
    let n = exp + 1;
    let body = if k <= n && n <= 21 {
        format!("{}{}", digits, "0".repeat((n - k) as usize))
    } else if 0 < n && n <= 21 {
        format!("{}.{}", &digits[..n as usize], &digits[n as usize..])
    } else if -6 < n && n <= 0 {
        format!("0.{}{}", "0".repeat((-n) as usize), digits)
    } else {
        let e = n - 1;
        let sign = if e < 0 { '-' } else { '+' };
        if k == 1 {
            format!("{}e{}{}", digits, sign, e.abs())
        } else {
            format!("{}.{}e{}{}", &digits[..1], &digits[1..], sign, e.abs())
        }
    };
    if neg { format!("-{body}") } else { body }
}

/// `JSON.stringify(value)`
pub fn stringify(v: &Value) -> String {
    let mut out = String::new();
    write_json(v, &mut out);
    out
}

fn write_json(v: &Value, out: &mut String) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => match (n.as_i64(), n.as_u64(), n.as_f64()) {
            (Some(i), _, _) => out.push_str(&i.to_string()),
            (_, Some(u), _) => out.push_str(&u.to_string()),
            (_, _, Some(f)) if f.is_finite() => out.push_str(&js_f64(f)),
            _ => out.push_str("null"),
        },
        Value::String(s) => write_str(s, out),
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json(x, out);
            }
            out.push(']');
        }
        Value::Object(o) => {
            out.push('{');
            for (i, (k, x)) in o.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_str(k, out);
                out.push(':');
                write_json(x, out);
            }
            out.push('}');
        }
    }
}

fn write_str(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// `encodeURIComponent`
pub fn encode_uri_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `decodeURIComponent`: None where JS throws (a malformed escape or invalid UTF-8).
pub fn decode_uri_component(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let h = |k: usize| b.get(k).and_then(|c| (*c as char).to_digit(16));
            let (hi, lo) = (h(i + 1)?, h(i + 2)?);
            out.push((hi * 16 + lo) as u8);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// A canonical array index key ("0", "1", ... below 2^32 - 1): JS objects list these first, in numeric order.
fn is_index(k: &str) -> bool {
    !k.is_empty() && k.len() <= 10 && k.bytes().all(|b| b.is_ascii_digit()) && (k == "0" || !k.starts_with('0')) && k.parse::<u64>().is_ok_and(|n| n < 4294967295)
}

/// Reorder the keys of every object the way a JS object holds them.
pub fn js_key_order(v: Value) -> Value {
    match v {
        Value::Array(a) => Value::Array(a.into_iter().map(js_key_order).collect()),
        Value::Object(o) => {
            let mut idx: Vec<(u64, String, Value)> = vec![];
            let mut rest = Map::new();
            for (k, x) in o {
                let x = js_key_order(x);
                if is_index(&k) {
                    idx.push((k.parse().unwrap(), k, x));
                } else {
                    rest.insert(k, x);
                }
            }
            if idx.is_empty() {
                return Value::Object(rest);
            }
            idx.sort_by_key(|(n, _, _)| *n);
            let mut m = Map::new();
            for (_, k, x) in idx {
                m.insert(k, x);
            }
            for (k, x) in rest {
                m.insert(k, x);
            }
            Value::Object(m)
        }
        v => v,
    }
}

/// `decodeObject`: `JSON.parse(decodeURIComponent(value))`, None (null) on any failure. `null` input parses as the text "null".
pub fn decode_object(value: Option<&str>) -> Option<Value> {
    let s = decode_uri_component(value.unwrap_or("null"))?;
    serde_json::from_str::<Value>(&s).ok().map(js_key_order)
}

/// `JSON.parse(decodeURIComponent(s))` of an attribute value.
pub fn decode_object_str(s: &str) -> Option<Value> {
    decode_object(Some(s))
}

/// `randomString()`: eight characters of `[0-9A-Za-z]`.
pub fn random_string() -> String {
    use std::cell::Cell;
    thread_local! {
        static STATE: Cell<u64> = const { Cell::new(0) };
    }
    const CHARS: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    STATE.with(|st| {
        let mut x = st.get();
        if x == 0 {
            let t = web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1);
            x = t ^ 0x9e37_79b9_7f4a_7c15 ^ (st as *const _ as u64);
            if x == 0 {
                x = 1;
            }
        }
        let mut s = String::with_capacity(8);
        for _ in 0..8 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            s.push(CHARS[(x % CHARS.len() as u64) as usize] as char);
        }
        st.set(x);
        s
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn number_formatting_matches_js() {
        assert_eq!(js_f64(100000.0), "100000");
        assert_eq!(js_f64(1e21), "1e+21");
        assert_eq!(js_f64(0.000001), "0.000001");
        assert_eq!(js_f64(1e-7), "1e-7");
        assert_eq!(js_f64(0.5), "0.5");
        assert_eq!(js_f64(-12.25), "-12.25");
        assert_eq!(js_f64(123456789012345680000.0), "123456789012345680000");
    }

    #[test]
    fn ints_and_numbers() {
        assert_eq!(parse_int("  12px"), Some(12));
        assert_eq!(parse_int("x"), None);
        assert_eq!(parse_int("-4"), Some(-4));
        assert_eq!(to_number(""), Some(0.0));
        assert_eq!(to_number("x"), None);
        assert_eq!(to_number(" 3 "), Some(3.0));
        assert_eq!(to_number("1e3"), Some(1000.0));
        assert_eq!(to_number("inf"), None);
    }

    #[test]
    fn key_order_puts_indices_first() {
        let v = js_key_order(serde_json::from_str(r#"{"b":1,"2":2,"a":3,"1":4}"#).unwrap());
        assert_eq!(stringify(&v), r#"{"1":4,"2":2,"b":1,"a":3}"#);
    }
}
