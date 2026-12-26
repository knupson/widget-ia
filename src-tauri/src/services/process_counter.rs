use parking_lot::Mutex;
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};
use tokio::task::JoinHandle;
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
        serde_json::from_str(stdout.trim()).ok()?
    };
    let processes = parsed.as_array().cloned().unwrap_or_else(|| vec![parsed]);
    if processes.iter().any(Value::is_null) {
        return None;
    }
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
    Some(result)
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
                if let Ok(out) = super::runtime::output(
                    super::runtime::command("powershell.exe").args([
                        "-NoProfile",
                        "-NonInteractive",
                        "-Command",
                        QUERY,
                    ]),
                    8000,
                )
                .await
                {
                    if let Some(value) = parse_counts(&out, chrono::Utc::now().timestamp_millis()) {
                        let mut counts = counts.lock();
                        if generation.load(Ordering::Relaxed) == current {
                            *counts = value;
                        }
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
