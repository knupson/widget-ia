//! Compatibilidad de números y JSON con el servidor Node.
use serde::de::DeserializeOwned;
use serde_json::Value;

pub fn date_parse(raw: &str) -> Option<i64> {
    use chrono::{Local, NaiveDate, NaiveDateTime, TimeZone};
    let raw = raw.trim();
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(raw) {
        return Some(dt.timestamp_millis());
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc2822(raw) {
        return Some(dt.timestamp_millis());
    }
    // ISO con fecha sola es UTC; con hora sin offset es horario local en Node.
    if let Ok(day) = NaiveDate::parse_from_str(raw, "%Y-%m-%d") {
        return Some(day.and_hms_opt(0, 0, 0)?.and_utc().timestamp_millis());
    }
    for fmt in [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%d %H:%M",
    ] {
        if let Ok(dt) = NaiveDateTime::parse_from_str(raw, fmt) {
            return Local
                .from_local_datetime(&dt)
                .earliest()
                .map(|d| d.timestamp_millis());
        }
    }
    None
}

pub fn number_string(n: f64) -> String {
    if n == 0.0 {
        return "0".into();
    }
    if (1e-6..1e21).contains(&n.abs()) {
        return n.to_string();
    }
    let s = format!("{n:e}");
    let (mantissa, exponent) = s.split_once('e').unwrap();
    let exponent: i32 = exponent.parse().unwrap();
    format!(
        "{mantissa}e{}{exponent}",
        if exponent >= 0 { "+" } else { "" }
    )
}

pub fn normalize(value: &mut Value) {
    match value {
        Value::Number(n) if n.is_f64() => {
            let f = n.as_f64().unwrap();
            if f.fract() == 0.0 && f.abs() <= 9_007_199_254_740_991.0 {
                *value = Value::from(f as i64);
            }
        }
        Value::Array(a) => a.iter_mut().for_each(normalize),
        Value::Object(o) => o.values_mut().for_each(normalize),
        _ => {}
    }
}

pub fn stringify(mut value: Value) -> String {
    normalize(&mut value);
    value.to_string()
}

// JSON.parse conserva surrogates UTF-16 aislados. Rust los representa con U+FFFD.
// Se respeta el escape de barras y se conservan los pares válidos.
fn repair_surrogates(raw: &str) -> String {
    let b = raw.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    let mut in_string = false;
    fn unit(b: &[u8], i: usize) -> Option<u16> {
        if b.get(i..i + 2)? != b"\\u" {
            return None;
        }
        u16::from_str_radix(std::str::from_utf8(b.get(i + 2..i + 6)?).ok()?, 16).ok()
    }
    while i < b.len() {
        if b[i] == b'"' {
            in_string = !in_string;
        }
        if in_string && b[i] == b'\\' {
            if let Some(u) = unit(b, i) {
                if (0xD800..=0xDBFF).contains(&u)
                    && unit(b, i + 6).is_some_and(|v| (0xDC00..=0xDFFF).contains(&v))
                {
                    out.extend_from_slice(&b[i..i + 12]);
                    i += 12;
                    continue;
                }
                if (0xD800..=0xDFFF).contains(&u) {
                    out.extend_from_slice(b"\\ufffd");
                    i += 6;
                    continue;
                }
            }
            out.push(b[i]);
            i += 1;
            if i < b.len() {
                out.push(b[i]);
                i += 1;
            }
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap()
}

pub fn from_str<T: DeserializeOwned>(raw: &str) -> serde_json::Result<T> {
    if !raw.contains("\\u") {
        return serde_json::from_str(raw);
    }
    serde_json::from_str(&repair_surrogates(raw))
}
pub fn from_slice<T: DeserializeOwned>(raw: &[u8]) -> serde_json::Result<T> {
    from_str(&String::from_utf8_lossy(raw))
}

pub fn locale_compare(a: &str, b: &str) -> std::cmp::Ordering {
    #[cfg(windows)]
    if let Some(order) = windows_collation::compare(a, b) {
        return order;
    }
    a.cmp(b)
}

#[cfg(windows)]
mod windows_collation {
    use std::{
        cmp::Ordering,
        ffi::{c_char, c_void, CString},
    };
    // ICU viene con Windows. Node también usa ICU para String.localeCompare.
    // Se carga exclusivamente desde System32, sin agregar crates ni binarios.
    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
        fn GetUserDefaultLocaleName(name: *mut u16, size: i32) -> i32;
    }
    type Open = unsafe extern "C" fn(*const c_char, *mut i32) -> *mut c_void;
    type Close = unsafe extern "C" fn(*mut c_void);
    type Compare = unsafe extern "C" fn(*const c_void, *const u16, i32, *const u16, i32) -> i32;
    struct Api {
        open: Open,
        close: Close,
        compare: Compare,
    }
    static API: once_cell::sync::Lazy<Option<Api>> = once_cell::sync::Lazy::new(|| unsafe {
        let name: Vec<u16> = "icu.dll\0".encode_utf16().collect();
        let handle = LoadLibraryExW(name.as_ptr(), std::ptr::null_mut(), 0x800);
        if handle.is_null() {
            return None;
        }
        let open = GetProcAddress(handle, c"ucol_open".as_ptr());
        let close = GetProcAddress(handle, c"ucol_close".as_ptr());
        let compare = GetProcAddress(handle, c"ucol_strcoll".as_ptr());
        if open.is_null() || close.is_null() || compare.is_null() {
            return None;
        }
        Some(Api {
            open: std::mem::transmute::<*mut c_void, Open>(open),
            close: std::mem::transmute::<*mut c_void, Close>(close),
            compare: std::mem::transmute::<*mut c_void, Compare>(compare),
        })
    });
    struct Collator(*mut c_void);
    impl Drop for Collator {
        fn drop(&mut self) {
            unsafe {
                (API.as_ref().unwrap().close)(self.0);
            }
        }
    }
    thread_local! {
        static COLLATOR: Option<Collator> = unsafe {
            API.as_ref().and_then(|api| {
                let mut locale = [0u16;85];
                let n = GetUserDefaultLocaleName(locale.as_mut_ptr(),85);
                if n <= 1 { return None; }
                let locale = CString::new(String::from_utf16_lossy(&locale[..n as usize-1])).ok()?;
                let mut status = 0;
                let collator = (api.open)(locale.as_ptr(),&mut status);
                if status > 0 || collator.is_null() { None } else { Some(Collator(collator)) }
            })
        };
    }
    pub fn compare(a: &str, b: &str) -> Option<Ordering> {
        COLLATOR.with(|c| {
            c.as_ref().map(|c| {
                let a: Vec<u16> = a.encode_utf16().collect();
                let b: Vec<u16> = b.encode_utf16().collect();
                unsafe {
                    (API.as_ref().unwrap().compare)(
                        c.0,
                        a.as_ptr(),
                        a.len() as i32,
                        b.as_ptr(),
                        b.len() as i32,
                    )
                    .cmp(&0)
                }
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn javascript_numbers_in_text_and_nested_json() {
        for (n, s) in [
            (97.0, "97"),
            (-0.0, "0"),
            (95.2, "95.2"),
            (1e21, "1e+21"),
            (1e-7, "1e-7"),
            (1e-6, "0.000001"),
        ] {
            assert_eq!(number_string(n), s);
        }
        assert_eq!(
            stringify(json!({"a":[26.0,1.5,-0.0],"big":9007199254740992.0})),
            r#"{"a":[26,1.5,0],"big":9007199254740992.0}"#
        );
    }
    #[test]
    fn lone_surrogates_do_not_discard_records() {
        let v: Value =
            from_str(r#"{"text":"\ud83d x \udc00 \ud83d\ude00 \\ud83d","turns":1}"#).unwrap();
        assert_eq!(v["text"], "� x � 😀 \\ud83d");
        assert_eq!(v["turns"], 1);
        assert!(from_str::<Value>("{broken}").is_err());
    }

    #[test]
    fn source_literals_remain_utf8_without_suspicious_question_marks() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let repeated: String = ['?', '?'].iter().collect();
        let spaced: String = ['?', ' '].iter().collect();
        for entry in walkdir::WalkDir::new(root)
            .into_iter()
            .filter_map(Result::ok)
        {
            if entry.path().extension().is_none_or(|ext| ext != "rs") {
                continue;
            }
            let src = std::fs::read_to_string(entry.path()).expect("fuente UTF-8");
            for s in source_literals(&src) {
                assert!(!s.contains(&repeated), "{}: {s}", entry.path().display());
                assert!(
                    !s.contains(&spaced) || s.contains('¿'),
                    "{}: {s}",
                    entry.path().display()
                );
            }
        }
    }

    fn source_literals(src: &str) -> Vec<&str> {
        let b = src.as_bytes();
        let mut i = 0;
        let mut out = vec![];
        while i < b.len() {
            if b.get(i..i + 2) == Some(b"//") {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if b.get(i..i + 2) == Some(b"/*") {
                i += 2;
                let mut depth = 1;
                while i < b.len() && depth > 0 {
                    if b.get(i..i + 2) == Some(b"/*") {
                        depth += 1;
                        i += 2;
                    } else if b.get(i..i + 2) == Some(b"*/") {
                        depth -= 1;
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                continue;
            }
            if b[i] == b'\'' {
                let end = if b.get(i + 1) == Some(&b'\\') {
                    if b.get(i + 2) == Some(&b'u') {
                        src[i + 1..].find('}').map(|n| i + 2 + n)
                    } else {
                        Some(i + 3)
                    }
                } else {
                    src[i + 1..].chars().next().map(|c| i + 1 + c.len_utf8())
                };
                if let Some(end) = end.filter(|&end| b.get(end) == Some(&b'\'')) {
                    i = end + 1;
                    continue;
                }
            }
            if b[i] == b'r' {
                let mut q = i + 1;
                while b.get(q) == Some(&b'#') {
                    q += 1;
                }
                if b.get(q) == Some(&b'"') {
                    let hashes = q - i - 1;
                    let end_mark = format!("\"{}", "#".repeat(hashes));
                    if let Some(end) = src[q + 1..].find(&end_mark) {
                        out.push(&src[q + 1..q + 1 + end]);
                        i = q + 1 + end + end_mark.len();
                        continue;
                    }
                }
            }
            if b[i] == b'"' {
                let start = i + 1;
                i += 1;
                while i < b.len() {
                    if b[i] == b'\\' {
                        i += 2;
                    } else if b[i] == b'"' {
                        break;
                    } else {
                        i += 1;
                    }
                }
                if i < b.len() {
                    out.push(&src[start..i]);
                    i += 1;
                }
                continue;
            }
            i += 1;
        }
        out
    }
}
