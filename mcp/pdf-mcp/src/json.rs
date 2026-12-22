//! JSON output that matches `JSON.stringify` byte-for-byte (number formatting,
//! string escaping, key order as inserted).

use serde_json::{Map, Value};
use std::io::Write;

pub fn num(f: f64) -> Value {
    if f.is_finite() && f == f.trunc() && f.abs() < 9.007_199_254_740_992e15 {
        Value::from(f as i64)
    } else {
        serde_json::Number::from_f64(f)
            .map(Value::Number)
            .unwrap_or(Value::Null)
    }
}

/// JS `Number.prototype.toString()` for finite numbers.
pub fn js_num(f: f64) -> String {
    if f.is_nan() {
        return "NaN".into();
    }
    if f.is_infinite() {
        return if f > 0.0 {
            "Infinity".into()
        } else {
            "-Infinity".into()
        };
    }
    if f == 0.0 {
        return "0".into();
    }
    let neg = f < 0.0;
    let s = format!("{:e}", f.abs());
    let (mant, exp) = s.split_once('e').unwrap_or((&s, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let digits: String = mant.chars().filter(|c| c.is_ascii_digit()).collect();
    let k = digits.len() as i32;
    let n = exp + 1;
    let mut out = String::new();
    if neg {
        out.push('-');
    }
    if k <= n && n <= 21 {
        out.push_str(&digits);
        for _ in 0..(n - k) {
            out.push('0');
        }
    } else if 0 < n && n <= 21 {
        out.push_str(&digits[..n as usize]);
        out.push('.');
        out.push_str(&digits[n as usize..]);
    } else if -6 < n && n <= 0 {
        out.push_str("0.");
        for _ in 0..(-n) {
            out.push('0');
        }
        out.push_str(&digits);
    } else {
        out.push_str(&digits[..1]);
        if k > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('e');
        let e = n - 1;
        if e >= 0 {
            out.push('+');
        }
        out.push_str(&e.to_string());
    }
    out
}

pub fn write_str<W: Write + ?Sized>(w: &mut W, s: &str) -> std::io::Result<()> {
    w.write_all(b"\"")?;
    write_str_body(w, s)?;
    w.write_all(b"\"")
}

pub fn write_str_body<W: Write + ?Sized>(w: &mut W, s: &str) -> std::io::Result<()> {
    let bytes = s.as_bytes();
    let mut start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        let esc: Option<&[u8]> = match b {
            b'"' => Some(b"\\\""),
            b'\\' => Some(b"\\\\"),
            b'\n' => Some(b"\\n"),
            b'\r' => Some(b"\\r"),
            b'\t' => Some(b"\\t"),
            0x08 => Some(b"\\b"),
            0x0c => Some(b"\\f"),
            _ => None,
        };
        if esc.is_some() || b < 0x20 {
            w.write_all(&bytes[start..i])?;
            match esc {
                Some(e) => w.write_all(e)?,
                None => write!(w, "\\u{:04x}", b)?,
            }
            start = i + 1;
        }
    }
    w.write_all(&bytes[start..])
}

pub fn write_value<W: Write + ?Sized>(w: &mut W, v: &Value) -> std::io::Result<()> {
    match v {
        Value::Null => w.write_all(b"null"),
        Value::Bool(b) => w.write_all(if *b { b"true" } else { b"false" }),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                if i.unsigned_abs() < (1u64 << 53) {
                    return write!(w, "{}", i);
                }
            }
            w.write_all(js_num(n.as_f64().unwrap_or(0.0)).as_bytes())
        }
        Value::String(s) => write_str(w, s),
        Value::Array(a) => {
            w.write_all(b"[")?;
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    w.write_all(b",")?;
                }
                write_value(w, x)?;
            }
            w.write_all(b"]")
        }
        Value::Object(m) => write_object(w, m),
    }
}

/// JS objects enumerate integer-like keys first (ascending), then the rest in
/// insertion order.
pub fn is_array_index(k: &str) -> Option<u32> {
    if k.is_empty() || k.len() > 10 || (k.len() > 1 && k.starts_with('0')) {
        return None;
    }
    if !k.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: u64 = k.parse().ok()?;
    if n < 4_294_967_295 {
        Some(n as u32)
    } else {
        None
    }
}

pub fn js_key_order(m: &Map<String, Value>) -> Vec<(&String, &Value)> {
    let mut idx: Vec<(u32, &String, &Value)> = Vec::new();
    let mut rest = Vec::new();
    for (k, v) in m {
        match is_array_index(k) {
            Some(n) => idx.push((n, k, v)),
            None => rest.push((k, v)),
        }
    }
    if idx.is_empty() {
        return rest;
    }
    idx.sort_by_key(|x| x.0);
    let mut out: Vec<(&String, &Value)> = idx.into_iter().map(|(_, k, v)| (k, v)).collect();
    out.extend(rest);
    out
}

fn write_object<W: Write + ?Sized>(w: &mut W, m: &Map<String, Value>) -> std::io::Result<()> {
    w.write_all(b"{")?;
    for (i, (k, v)) in js_key_order(m).into_iter().enumerate() {
        if i > 0 {
            w.write_all(b",")?;
        }
        write_str(w, k)?;
        w.write_all(b":")?;
        write_value(w, v)?;
    }
    w.write_all(b"}")
}

pub fn to_string(v: &Value) -> String {
    let mut out = Vec::new();
    let _ = write_value(&mut out, v);
    String::from_utf8(out).unwrap_or_default()
}

/// Build an object from (key, value) pairs, skipping `None`s (JS `undefined`).
#[macro_export]
macro_rules! obj {
    ($($k:expr => $v:expr),* $(,)?) => {{
        #[allow(unused_mut)]
        let mut m = serde_json::Map::new();
        $( $crate::json::put(&mut m, $k, $v); )*
        serde_json::Value::Object(m)
    }};
}

pub trait IntoOptValue {
    fn into_opt(self) -> Option<Value>;
}
impl IntoOptValue for Value {
    fn into_opt(self) -> Option<Value> {
        Some(self)
    }
}
impl IntoOptValue for Option<Value> {
    fn into_opt(self) -> Option<Value> {
        self
    }
}
impl IntoOptValue for &str {
    fn into_opt(self) -> Option<Value> {
        Some(Value::String(self.to_string()))
    }
}
impl IntoOptValue for String {
    fn into_opt(self) -> Option<Value> {
        Some(Value::String(self))
    }
}
impl IntoOptValue for bool {
    fn into_opt(self) -> Option<Value> {
        Some(Value::Bool(self))
    }
}
impl IntoOptValue for f64 {
    fn into_opt(self) -> Option<Value> {
        Some(num(self))
    }
}
impl IntoOptValue for usize {
    fn into_opt(self) -> Option<Value> {
        Some(num(self as f64))
    }
}
impl IntoOptValue for Vec<Value> {
    fn into_opt(self) -> Option<Value> {
        Some(Value::Array(self))
    }
}

pub fn put<V: IntoOptValue>(m: &mut Map<String, Value>, k: &str, v: V) {
    if let Some(v) = v.into_opt() {
        m.insert(k.to_string(), v);
    }
}

pub fn text(t: impl Into<String>) -> Value {
    obj! { "type" => "text", "text" => t.into() }
}

pub fn tool_error(msg: impl Into<String>) -> Value {
    obj! { "content" => vec![text(msg)], "isError" => true }
}

/// JS truthiness of a JSON value (`undefined` is represented by `None`).
pub fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().map(|f| f != 0.0 && !f.is_nan()).unwrap_or(false),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// JS template-literal string conversion of a value (`${v}`).
pub fn js_display(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => js_num(n.as_f64().unwrap_or(0.0)),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".into(),
        Value::Array(a) => a
            .iter()
            .map(|x| match x {
                Value::Null => String::new(),
                other => js_display(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}

/// JS `Math.round`.
pub fn js_round(f: f64) -> f64 {
    if !f.is_finite() {
        return f;
    }
    let fl = f.floor();
    let r = if f - fl >= 0.5 { fl + 1.0 } else { fl };
    if r == 0.0 {
        0.0
    } else {
        r
    }
}
