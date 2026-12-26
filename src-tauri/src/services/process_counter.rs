use parking_lot::Mutex;
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};
use tokio::task::JoinHandle;
#[cfg_attr(windows, allow(dead_code))]
const QUERY: &str = "Get-CimInstance Win32_Process -Filter \"Name='claude.exe' OR Name='codex.exe' OR Name='agy.exe'\" | Select-Object ProcessId,ParentProcessId,Name,CommandLine | ConvertTo-Json -Compress";
pub struct ProcessCounter {
    counts: Arc<Mutex<Value>>,
    task: Option<JoinHandle<()>>,
    generation: Arc<AtomicU64>,
}
impl Default for ProcessCounter {
    fn default() -> Self {
        Self {
            counts: Arc::new(Mutex::new(
                json!({"claude":0,"codex":0,"agy":0,"updatedAt":null}),
            )),
            task: None,
            generation: Arc::new(AtomicU64::new(0)),
        }
    }
}
pub fn parse_counts(stdout: &str, now: i64) -> Option<Value> {
    let parsed: Value = if stdout.trim().is_empty() {
        json!([])
    } else {
        crate::js::from_str(stdout.trim()).ok()?
    };
    let processes = parsed.as_array().cloned().unwrap_or_else(|| vec![parsed]);
    if processes.iter().any(Value::is_null) {
        return None;
    }
    Some(count_processes(&processes, now))
}
/// Mismos campos que `Get-CimInstance Win32_Process` (ProcessId, ParentProcessId, Name,
/// CommandLine), leídos con la API de Windows. Lanzar PowerShell cada 10 s costaba más CPU
/// que todo el resto del widget en reposo.
#[cfg(windows)]
fn native_processes() -> Option<Vec<Value>> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    // SAFETY: el snapshot se cierra siempre y PROCESSENTRY32W lleva su tamaño en dwSize.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut out = vec![];
        let mut more = Process32FirstW(snap, &mut entry).is_ok();
        while more {
            let len = entry
                .szExeFile
                .iter()
                .position(|c| *c == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
            if ["claude.exe", "codex.exe", "agy.exe"]
                .iter()
                .any(|n| name.eq_ignore_ascii_case(n))
            {
                out.push(json!({"ProcessId":entry.th32ProcessID,"ParentProcessId":entry.th32ParentProcessID,"Name":name,"CommandLine":command_line(entry.th32ProcessID)}));
            }
            more = Process32NextW(snap, &mut entry).is_ok();
        }
        let _ = CloseHandle(snap);
        Some(out)
    }
}
/// La línea de comandos del proceso, o null si no se puede leer (igual que WMI).
#[cfg(windows)]
fn command_line(pid: u32) -> Value {
    use windows::Wdk::System::Threading::{NtQueryInformationProcess, ProcessCommandLineInformation};
    use windows::Win32::Foundation::{CloseHandle, UNICODE_STRING};
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    // SAFETY: el búfer queda alineado a 8 y vivo mientras se lee el UNICODE_STRING que
    // NtQueryInformationProcess escribe al principio, cuyo texto apunta dentro del mismo búfer.
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return Value::Null;
        };
        let mut len = 0u32;
        let _ = NtQueryInformationProcess(
            handle,
            ProcessCommandLineInformation,
            std::ptr::null_mut(),
            0,
            &mut len,
        );
        let mut result = Value::Null;
        if len as usize >= std::mem::size_of::<UNICODE_STRING>() && len < 1 << 20 {
            let mut buf = vec![0u64; (len as usize).div_ceil(8)];
            if NtQueryInformationProcess(
                handle,
                ProcessCommandLineInformation,
                buf.as_mut_ptr().cast(),
                len,
                &mut len,
            )
            .is_ok()
            {
                let text = &*(buf.as_ptr() as *const UNICODE_STRING);
                if !text.Buffer.is_null() {
                    let chars =
                        std::slice::from_raw_parts(text.Buffer.0, text.Length as usize / 2);
                    result = json!(String::from_utf16_lossy(chars));
                }
            }
        }
        let _ = CloseHandle(handle);
        result
    }
}
fn count_processes(processes: &[Value], now: i64) -> Value {
    let mut result = json!({"updatedAt":now});
    for (provider, name) in [
        ("claude", "claude.exe"),
        ("codex", "codex.exe"),
        ("agy", "agy.exe"),
    ] {
        let items: Vec<_> = processes
            .iter()
            .filter(|p| {
                if !p["Name"].as_str().unwrap_or("").eq_ignore_ascii_case(name) {
                    return false;
                }
                let cmd = p["CommandLine"].as_str().unwrap_or("");
                match provider {
                    "codex" => !cmd.to_lowercase().contains(" app-server"),
                    "agy" => !regex::Regex::new(r"(?i)\smodels\s*$")
                        .unwrap()
                        .is_match(cmd),
                    _ => !regex::Regex::new(r"(?i)\s--type=").unwrap().is_match(cmd),
                }
            })
            .collect();
        let ids: Vec<_> = items
            .iter()
            .map(|p| crate::config::number(&p["ProcessId"]).unwrap_or(0.))
            .collect();
        result[provider] = json!(items
            .iter()
            .filter(|p| !ids.contains(&crate::config::number(&p["ParentProcessId"]).unwrap_or(0.)))
            .count());
    }
    result
}
impl ProcessCounter {
    pub fn counts(&self) -> Value {
        self.counts.lock().clone()
    }
    pub fn start(&mut self) {
        if self.task.is_some() {
            return;
        }
        let counts = self.counts.clone();
        let generation = self.generation.clone();
        let current = generation.load(Ordering::Relaxed);
        self.task = Some(tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(10));
            loop {
                interval.tick().await;
                #[cfg(windows)]
                let value = tokio::task::spawn_blocking(native_processes)
                    .await
                    .ok()
                    .flatten()
                    .map(|p| count_processes(&p, chrono::Utc::now().timestamp_millis()));
                #[cfg(not(windows))]
                let value = match super::runtime::powershell(QUERY, "procesos", 8000).await {
                    Ok(out) => parse_counts(&out, chrono::Utc::now().timestamp_millis()),
                    Err(_) => None,
                };
                if let Some(value) = value {
                    let mut counts = counts.lock();
                    if generation.load(Ordering::Relaxed) == current {
                        *counts = value;
                    }
                }
            }
        }));
    }
    pub fn stop(&mut self) {
        let _guard = self.counts.lock();
        self.generation.fetch_add(1, Ordering::Relaxed);
        if let Some(t) = self.task.take() {
            t.abort();
        }
    }
}
impl Drop for ProcessCounter {
    fn drop(&mut self) {
        self.stop();
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    /// La lectura nativa tiene que contar lo mismo que la consulta WMI de PowerShell que reemplaza.
    #[cfg(windows)]
    #[tokio::test]
    async fn native_matches_powershell_query() {
        let out = crate::services::runtime::powershell(QUERY, "procesos", 15000)
            .await
            .unwrap_or_else(|_| panic!("falló la consulta WMI"));
        let wmi = parse_counts(&out, 1).unwrap();
        let native = count_processes(&native_processes().unwrap(), 1);
        assert_eq!(native, wmi);
    }
    #[test]
    fn filters_helpers_and_counts_roots_from_fixture() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("processes.json");
        std::fs::write(&file,r#"[{"Name":"claude.exe","ProcessId":1,"ParentProcessId":99},{"Name":"CLAUDE.EXE","ProcessId":2,"ParentProcessId":1},{"Name":"claude.exe","ProcessId":3,"CommandLine":"claude --type=renderer"},{"Name":"codex.exe","ProcessId":4,"CommandLine":"codex app-server"},{"Name":"agy.exe","ProcessId":5,"CommandLine":"agy models  "},{"Name":"agy.exe","ProcessId":6,"ParentProcessId":99}]"#).unwrap();
        assert_eq!(
            parse_counts(&std::fs::read_to_string(file).unwrap(), 123).unwrap(),
            json!({"claude":1,"codex":0,"agy":1,"updatedAt":123})
        );
        assert!(parse_counts("bad", 0).is_none());
        assert_eq!(parse_counts("", 1).unwrap()["claude"], 0);
        assert_eq!(
            parse_counts(
                r#"{"Name":"codex.exe","ProcessId":5,"ParentProcessId":1}"#,
                1
            )
            .unwrap()["codex"],
            1
        );
    }
}
