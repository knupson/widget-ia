//! Cliente JSONL de Codex. Sólo termina el árbol del proceso que creó este cliente.
use crate::services::unelevated::{self, Child};
use parking_lot::{Mutex, RwLock};
use serde_json::{json, Value};
use std::{
    ffi::OsString,
    path::PathBuf,
    process::Stdio,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{ChildStdin, ChildStdout, Command},
    sync::watch,
    time::{self, Instant},
};

const REQUEST_TIMEOUT: Duration = Duration::from_millis(8000);
const POLL_INTERVAL: Duration = Duration::from_millis(60000);
const KILL_TIMEOUT: Duration = Duration::from_millis(1500);
#[derive(Clone, Debug, PartialEq)]
struct Launch {
    program: OsString,
    args: Vec<OsString>,
    #[cfg(test)]
    fixture: Option<PathBuf>,
}
impl Launch {
    fn new(program: impl Into<OsString>, args: &[&str]) -> Self {
        Self {
            program: program.into(),
            args: args.iter().map(OsString::from).collect(),
            #[cfg(test)]
            fixture: None,
        }
    }
    fn command(&self) -> Command {
        let mut c = Command::new(&self.program);
        c.args(&self.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        #[cfg(test)]
        if let Some(path) = &self.fixture {
            c.env("AIPULSE_CODEX_TEST_FIXTURE", path);
        }
        #[cfg(windows)]
        c.creation_flags(0x08000000);
        c
    }
}
fn windows_launch(directories: impl IntoIterator<Item = PathBuf>, node: OsString) -> Launch {
    for dir in directories {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let exe = dir.join("codex.exe");
        if exe.exists() {
            return Launch::new(exe.into_os_string(), &["app-server"]);
        }
        let entry = dir.join("node_modules/@openai/codex/bin/codex.js");
        if entry.exists() {
            return Launch {
                program: node,
                args: vec![entry.into_os_string(), "app-server".into()],
                #[cfg(test)]
                fixture: None,
            };
        }
    }
    Launch::new("cmd.exe", &["/d", "/s", "/c", "codex", "app-server"])
}
fn launch_command() -> Launch {
    if !cfg!(windows) {
        return Launch::new("codex", &["app-server"]);
    }
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .unwrap_or_default()
        .to_string_lossy()
        .split(';')
        .map(|s| PathBuf::from(s.trim_matches('"')))
        .collect();
    if let Some(p) = std::env::var_os("APPDATA").filter(|s| !s.is_empty()) {
        dirs.push(PathBuf::from(p).join("npm"));
    }
    if let Some(p) = std::env::var_os("LOCALAPPDATA").filter(|s| !s.is_empty()) {
        dirs.push(PathBuf::from(p).join("Programs/OpenAI/Codex/bin"));
    }
    // Rust no está alojado en Node: el wrapper npm usa el intérprete de PATH.
    windows_launch(dirs, "node.exe".into())
}
async fn kill_child(child: &mut Child) {
    #[cfg(windows)]
    if let Some(pid) = child.id() {
        let mut cmd = Command::new(
            crate::services::runtime::system_executable("taskkill.exe").unwrap_or_default(),
        );
        cmd.args(["/pid", &pid.to_string(), "/t", "/f"])
            .creation_flags(0x08000000)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        if let Ok(mut killer) = cmd.spawn() {
            if time::timeout(KILL_TIMEOUT, killer.wait()).await.is_err() {
                let _ = killer.kill().await;
            }
        }
    }
    let _ = child.kill().await;
    let _ = child.wait().await;
}
fn is_notification(v: &Value) -> bool {
    matches!(
        v["method"].as_str(),
        Some("account/rateLimitsUpdated" | "account/rateLimits/updated")
    )
}
async fn send(stdin: &mut ChildStdin, value: Value) -> anyhow::Result<()> {
    let mut bytes = serde_json::to_vec(&value)?;
    bytes.push(b'\n');
    stdin.write_all(&bytes).await?;
    Ok(())
}
async fn request(
    stdin: &mut ChildStdin,
    lines: &mut Lines<BufReader<ChildStdout>>,
    id: u64,
    method: &str,
    params: Value,
    timeout: Duration,
) -> anyhow::Result<Value> {
    time::timeout(timeout, async {
        send(stdin, json!({"id":id,"method":method,"params":params})).await?;
        while let Some(line) = lines.next_line().await? {
            let Ok(v) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if v["id"].as_u64() != Some(id) {
                continue;
            }
            if crate::config::truthy(&v["error"]) {
                anyhow::bail!("Codex rechazó la consulta")
            }
            return Ok(v["result"].clone());
        }
        anyhow::bail!("Se desconectó Codex app-server")
    })
    .await
    .map_err(|_| anyhow::anyhow!("Se desconectó Codex app-server"))?
}
fn extract_limits(result: &Value) -> anyhow::Result<Value> {
    let preferred = &result["rateLimitsByLimitId"]["codex"];
    let limits = if crate::config::truthy(preferred) {
        preferred
    } else {
        &result["rateLimits"]
    };
    if !limits.is_object() && !limits.is_array() {
        anyhow::bail!("Respuesta de cuota inválida")
    }
    Ok(limits.clone())
}
struct Timing {
    request: Duration,
    poll: Duration,
}
impl Default for Timing {
    fn default() -> Self {
        Self {
            request: REQUEST_TIMEOUT,
            poll: POLL_INTERVAL,
        }
    }
}
async fn connection(
    child: &mut Child,
    snapshot: &RwLock<Option<Value>>,
    backoff: &mut u64,
    timing: &Timing,
) -> anyhow::Result<()> {
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| anyhow::anyhow!("Se desconectó Codex app-server"))?;
    let mut lines = BufReader::new(
        child
            .stdout
            .take()
            .ok_or_else(|| anyhow::anyhow!("Se desconectó Codex app-server"))?,
    )
    .lines();
    request(
        &mut stdin,
        &mut lines,
        1,
        "initialize",
        json!({"clientInfo":{"name":"ai-pulse-widget","title":"AI Pulse","version":"0.0.1"}}),
        timing.request,
    )
    .await?;
    send(&mut stdin, json!({"method":"initialized"})).await?;
    let mut next_id = 2;
    let mut poll = time::interval_at(Instant::now() + timing.poll, timing.poll);
    poll.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    loop {
        let result = request(
            &mut stdin,
            &mut lines,
            next_id,
            "account/rateLimits/read",
            json!({"excludeResetCreditDetails":true}),
            timing.request,
        )
        .await?;
        next_id += 1;
        let limits = extract_limits(&result)?;
        *snapshot.write() =
            Some(json!({"limits":limits,"fetchedAt":chrono::Utc::now().timestamp_millis()}));
        *backoff = 1000;
        loop {
            tokio::select! {
                _ = poll.tick() => break,
                line = lines.next_line() => {
                    let Some(line) = line? else { anyhow::bail!("Se desconectó Codex app-server") };
                    if serde_json::from_str::<Value>(&line).is_ok_and(|v| is_notification(&v)) { break }
                }
            }
        }
    }
}
fn next_backoff(backoff: &mut u64) -> Duration {
    let delay = Duration::from_millis(*backoff);
    *backoff = (*backoff * 2).min(60000);
    delay
}
async fn run(
    launch: Option<Launch>,
    snapshot: Arc<RwLock<Option<Value>>>,
    mut stop: watch::Receiver<bool>,
    timing: Timing,
) {
    let mut backoff = 1000;
    loop {
        if *stop.borrow() {
            return;
        }
        let command = launch.clone().unwrap_or_else(launch_command);
        if let Ok(mut child) = unelevated::spawn(&mut command.command()) {
            // La API nativa conecta los tres pipes. Drenar stderr mientras vive el cliente.
            let stderr = child.stderr.take();
            let drain = async move {
                if let Some(mut s) = stderr {
                    let _ = tokio::io::copy(&mut s, &mut tokio::io::sink()).await;
                }
            };
            let drain = tokio::spawn(drain);
            tokio::select! {
                _ = stop.changed() => {},
                _ = connection(&mut child,&snapshot,&mut backoff,&timing) => {},

            }
            kill_child(&mut child).await;
            drain.abort();
        }
        if *stop.borrow() {
            return;
        }
        tokio::select! {
            _ = stop.changed() => return,
            _ = time::sleep(next_backoff(&mut backoff)) => {}
        }
    }
}
struct Worker {
    stop: watch::Sender<bool>,
    thread: thread::JoinHandle<()>,
}
#[derive(Default)]
pub struct RateLimits {
    snapshot: Arc<RwLock<Option<Value>>>,
    worker: Mutex<Option<Worker>>,
    stopped: AtomicBool,
}
impl RateLimits {
    pub fn snapshot(&self) -> Option<Value> {
        self.snapshot_with_source(|| None)
    }
    #[cfg(test)]
    fn snapshot_with(&self, launch: impl FnOnce() -> Launch) -> Option<Value> {
        self.snapshot_with_source(|| Some(launch()))
    }
    fn snapshot_with_source(&self, launch: impl FnOnce() -> Option<Launch>) -> Option<Value> {
        let mut worker = self.worker.lock();
        if !self.stopped.load(Ordering::SeqCst) && worker.is_none() {
            let launch = launch();
            let snapshot = self.snapshot.clone();
            let (stop, rx) = watch::channel(false);
            if let Ok(thread) = thread::Builder::new()
                .name("codex-rate-limits".into())
                .spawn(move || {
                    if let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                    {
                        runtime.block_on(run(launch, snapshot, rx, Timing::default()));
                    }
                })
            {
                *worker = Some(Worker { stop, thread });
            }
        }
        self.snapshot.read().clone()
    }
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        if let Some(worker) = self.worker.lock().take() {
            let _ = worker.stop.send(true);
            let _ = worker.thread.join();
        }
    }
}
impl Drop for RateLimits {
    fn drop(&mut self) {
        self.stop();
    }
}
#[cfg(test)]
mod tests;
