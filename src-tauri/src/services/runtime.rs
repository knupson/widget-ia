use std::{path::Path, time::Duration};
use tokio::process::Command;

pub fn sandbox() -> bool {
    cfg!(test) || std::env::var("AIPULSE_SANDBOX").as_deref() == Ok("1")
}
pub fn command(file: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut cmd = Command::new(file);
    cmd.kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x08000000);
    cmd
}
pub async fn output(cmd: &mut Command, timeout_ms: u64) -> Result<String, String> {
    let out = tokio::time::timeout(Duration::from_millis(timeout_ms), cmd.output())
        .await
        .map_err(|_| "Tiempo de espera agotado".to_owned())?
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}
pub struct ScriptError {
    pub message: String,
    pub stdout: String,
    pub preparation: bool,
}
impl ScriptError {
    fn prepare(e: std::io::Error) -> Self {
        Self {
            message: e.to_string(),
            stdout: String::new(),
            preparation: true,
        }
    }
    fn execute(message: String) -> Self {
        Self {
            message,
            stdout: String::new(),
            preparation: false,
        }
    }
}
pub async fn powershell(
    script: &str,
    prefix: &str,
    timeout_ms: u64,
) -> Result<String, ScriptError> {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| dirs::home_dir().unwrap_or_default());
    let dir = base.join("AI Pulse Widget/run");
    std::fs::create_dir_all(&dir).map_err(ScriptError::prepare)?;
    let path = dir.join(format!("{prefix}-{}.ps1", uuid::Uuid::new_v4().simple()));
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let cleanup = Cleanup(path);
    std::fs::write(&cleanup.0, script).map_err(ScriptError::prepare)?;
    let mut cmd = command("powershell.exe");
    cmd.args([
        "-NoProfile",
        "-STA",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-File",
    ])
    .arg(&cleanup.0);
    let out = tokio::time::timeout(Duration::from_millis(timeout_ms), cmd.output())
        .await
        .map_err(|_| ScriptError::execute("Tiempo de espera agotado".into()))?
        .map_err(|e| ScriptError::execute(e.to_string()))?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if out.status.success() {
        Ok(stdout)
    } else {
        Err(ScriptError {
            message: String::from_utf8_lossy(&out.stderr).trim().to_owned(),
            stdout,
            preparation: false,
        })
    }
}
pub fn read_json(path: &Path) -> Option<serde_json::Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

// Conversión String de JavaScript para payloads externos y plantillas.
pub fn js_string(v: &serde_json::Value) -> String {
    use serde_json::Value;
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n
            .as_i64()
            .map(|n| n.to_string())
            .unwrap_or_else(|| n.as_f64().map(|n| n.to_string()).unwrap_or_default()),
        Value::Array(a) => a
            .iter()
            .map(|v| {
                if v.is_null() || v.is_array() && v.as_array().unwrap().is_empty() {
                    String::new()
                } else {
                    js_string(v)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}

pub fn js_number(v: &serde_json::Value) -> Option<f64> {
    use serde_json::Value;
    match v {
        Value::Number(n) => n.as_f64(),
        Value::Null => Some(0.),
        Value::Bool(b) => Some(if *b { 1. } else { 0. }),
        Value::Object(_) => None,
        Value::Array(_) => js_number(&Value::String(js_string(v))),
        Value::String(s) => {
            let s = s.trim();
            if s.is_empty() {
                return Some(0.);
            }
            for (prefix, radix) in [("0x", 16), ("0b", 2), ("0o", 8)] {
                if s.to_ascii_lowercase().starts_with(prefix) {
                    return u128::from_str_radix(&s[2..], radix).ok().map(|n| n as f64);
                }
            }
            s.parse().ok()
        }
    }
}

pub fn field(v: &serde_json::Value) -> String {
    if crate::config::truthy(v) {
        js_string(v)
    } else {
        String::new()
    }
}

pub fn utf16_slice(s: &str, max: usize) -> String {
    String::from_utf16_lossy(&s.encode_utf16().take(max).collect::<Vec<_>>())
}
