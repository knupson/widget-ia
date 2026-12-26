use std::{path::Path, time::Duration};
use tokio::process::Command;

pub fn sandbox() -> bool {
    cfg!(test)
        || crate::security::aipulse_env("AIPULSE_SANDBOX").as_deref()
            == Some(std::ffi::OsStr::new("1"))
}
pub fn command(file: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut cmd = Command::new(file);
    cmd.kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x08000000);
    cmd
}
pub async fn output(cmd: &mut Command, timeout_ms: u64) -> Result<String, String> {
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let child = super::unelevated::spawn(cmd).map_err(|e| e.to_string())?;
    let out = tokio::time::timeout(Duration::from_millis(timeout_ms), child.wait_with_output())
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
    use base64::{engine::general_purpose::STANDARD, Engine};
    use tokio::io::AsyncWriteExt;
    // El código completo viaja por stdin en una sola instrucción. Esto evita el
    // parser interactivo de -Command - para here-strings y bloques multilínea.
    let payload = STANDARD.encode(script.as_bytes());
    let input = format!("[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false); & ([ScriptBlock]::Create([Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{payload}'))))\n");
    let mut cmd = command(
        system_executable("WindowsPowerShell/v1.0/powershell.exe").map_err(ScriptError::prepare)?,
    );
    crate::security::powershell_environment(&mut cmd, crate::security::is_elevated())
        .map_err(ScriptError::prepare)?;
    cmd.args([
        "-NoProfile",
        "-STA",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-Command",
        "-",
    ])
    .stdin(std::process::Stdio::piped())
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::piped());
    let _ = prefix; // Compatibilidad con los callers; ya no hay archivos temporales.
    let out = tokio::time::timeout(Duration::from_millis(timeout_ms), async {
        let mut child = cmd.spawn()?;
        let mut stdin = child.stdin.take().unwrap();
        let write = async move { stdin.write_all(input.as_bytes()).await };
        let (written, output) = tokio::join!(write, child.wait_with_output());
        written?;
        output
    })
    .await
    .map_err(|_| ScriptError::execute("Tiempo de espera agotado".into()))?
    .map_err(|e: std::io::Error| ScriptError::execute(e.to_string()))?;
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
    crate::js::from_slice(&std::fs::read(path).ok()?).ok()
}

// Conversión String de JavaScript para payloads externos y plantillas.
pub fn js_string(v: &serde_json::Value) -> String {
    use serde_json::Value;
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => crate::js::number_string(n.as_f64().unwrap()),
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

/// Ruta confiable del sistema, independiente de PATH y de variables de entorno.
pub fn system_executable(relative: &str) -> std::io::Result<std::path::PathBuf> {
    #[cfg(windows)]
    {
        use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
        let mut buf = vec![0u16; 32768];
        let n = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
        if n == 0 || n >= buf.len() {
            return Err(std::io::Error::last_os_error());
        }
        Ok(std::path::PathBuf::from(String::from_utf16_lossy(&buf[..n])).join(relative))
    }
    #[cfg(not(windows))]
    {
        Ok(relative.into())
    }
}

#[cfg(test)]
mod security_tests {
    use super::*;
    #[tokio::test]
    #[cfg(windows)]
    async fn scripts_use_stdin_and_preserve_unicode_output_and_exit_status() {
        let result = powershell("Write-Output 'áé🦀'; exit 7", "prueba", 8000)
            .await
            .err()
            .unwrap();
        assert!(!result.preparation);
        assert!(result.stdout.contains("áé🦀"));
        let out = powershell("$s = @'\nmultilínea\n'@\nWrite-Output $s", "prueba", 8000)
            .await
            .ok()
            .unwrap();
        assert!(out.contains("multilínea"));
    }
    #[tokio::test]
    #[cfg(windows)]
    async fn timeout_and_large_script_do_not_use_the_command_line() {
        let script = format!(
            "{}\nWrite-Output 'grande'",
            include_str!("scripts/focus.ps1")
                .lines()
                .map(|l| format!("# {l}\n"))
                .collect::<String>()
        );
        assert!(powershell(&script, "prueba", 10000)
            .await
            .ok()
            .unwrap()
            .contains("grande"));
        let e = powershell("Start-Sleep -Seconds 20", "prueba", 100)
            .await
            .err()
            .unwrap();
        assert_eq!(e.message, "Tiempo de espera agotado");
        assert!(!e.preparation);
    }
    #[test]
    #[cfg(windows)]
    fn system_path_is_absolute() {
        assert!(system_executable("WindowsPowerShell/v1.0/powershell.exe")
            .unwrap()
            .is_absolute());
    }
}
