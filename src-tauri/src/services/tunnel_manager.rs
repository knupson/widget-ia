use super::runtime;
use parking_lot::Mutex;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{io::AsyncReadExt, task::JoinHandle, time::Instant};
const ASSET: &str = "cloudflared-windows-amd64.exe";
const USER_AGENT: &str = "AI-Pulse-Widget/1.0";
#[derive(Default)]
struct State {
    status: String,
    url: String,
    error: String,
}
pub struct TunnelManager {
    state: Arc<Mutex<State>>,
    config: Arc<Mutex<Value>>,
    dirty: Arc<AtomicBool>,
    task: Option<JoinHandle<()>>,
    root: PathBuf,
    cached: Mutex<(Option<PathBuf>, i64)>,
}
impl Default for TunnelManager {
    fn default() -> Self {
        let home = crate::config::resolve_home()
            .or_else(|_| std::env::current_dir())
            .unwrap_or_default();
        Self::new(&home)
    }
}
pub(crate) fn resolve_tunnel_port(config: &Value, debug: bool) -> Result<u64, &'static str> {
    let default_port = if debug { 19877 } else { 19876 };
    let port = crate::config::number(&config["port"])
        .filter(|p| p.fract() == 0.0 && (1.0..=65535.0).contains(p))
        .map(|p| p as u64)
        .unwrap_or(default_port);
    if debug && port == 19876 {
        Err("El puerto 19876 está prohibido para el port Rust")
    } else {
        Ok(port)
    }
}
impl TunnelManager {
    pub fn new(root: &Path) -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                status: "stopped".into(),
                ..State::default()
            })),
            config: Arc::new(Mutex::new(Value::Null)),
            dirty: Arc::new(AtomicBool::new(false)),
            task: None,
            root: root.into(),
            cached: Mutex::new((None, 0)),
        }
    }
    fn resolve_binary(&self) -> Option<PathBuf> {
        let mut cache = self.cached.lock();
        if let Some(p) = cache.0.as_ref().filter(|p| p.exists()) {
            return Some(p.clone());
        }
        // Los tests usan fixtures en root/bin aunque la consola que los corre esté elevada.
        let elevated = !cfg!(test) && super::unelevated::elevated().unwrap_or(true);
        let local_root = if elevated {
            std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(Path::to_path_buf))
        } else {
            Some(self.root.clone())
        };
        let paths = [
            local_root.unwrap_or_default().join("bin/cloudflared.exe"),
            PathBuf::from(std::env::var_os("ProgramFiles").unwrap_or("C:\\Program Files".into()))
                .join("cloudflared/cloudflared.exe"),
            PathBuf::from(
                std::env::var_os("ProgramFiles(x86)").unwrap_or("C:\\Program Files (x86)".into()),
            )
            .join("cloudflared/cloudflared.exe"),
        ];
        if let Some(p) = paths.into_iter().find(|p| p.exists()) {
            cache.0 = Some(p.clone());
            return Some(p);
        }
        let now = chrono::Utc::now().timestamp_millis();
        if elevated || runtime::sandbox() || now - cache.1 < 60000 {
            return None;
        }
        cache.1 = now;
        let mut cmd = std::process::Command::new("where.exe");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        if let Ok(out) = cmd.arg("cloudflared").output() {
            if let Some(line) = String::from_utf8_lossy(&out.stdout)
                .lines()
                .map(str::trim)
                .find(|s| !s.is_empty())
            {
                let p = PathBuf::from(line);
                if p.is_absolute()
                    && p.file_name().is_some_and(|n| {
                        n.to_string_lossy().eq_ignore_ascii_case("cloudflared.exe")
                    })
                    && p.exists()
                {
                    cache.0 = Some(p.clone());
                    return Some(p);
                }
            }
        }
        None
    }
    pub fn configure(&self, config: &Value) {
        *self.config.lock() = config.clone();
    }
    pub fn take_changed(&self) -> bool {
        self.dirty.swap(false, Ordering::Relaxed)
    }
    pub fn status(&self, config: &Value) -> Value {
        let binary = self.resolve_binary().is_some();
        let state = self.state.lock();
        json!({"enabled":crate::config::truthy(&config["tunnelEnabled"]),"status":state.status,"publicUrl":state.url,"error":state.error,"binaryInstalled":binary})
    }
    pub fn start(&mut self, config: &Value) -> Value {
        self.configure(config);
        if runtime::sandbox() || self.task.as_ref().is_some_and(|t| !t.is_finished()) {
            return self.status(config);
        }
        if let Err(err) = resolve_tunnel_port(config, cfg!(debug_assertions)) {
            change(&self.state, &self.dirty, "error", "", err);
            return self.status(config);
        }
        let binary = self.resolve_binary();
        change(
            &self.state,
            &self.dirty,
            if binary.is_some() {
                "starting"
            } else {
                "downloading"
            },
            "",
            "",
        );
        let root = self.root.clone();
        let state = self.state.clone();
        let cfg = self.config.clone();
        let dirty = self.dirty.clone();
        self.task = Some(tokio::spawn(async move {
            run(binary, root, state, cfg, dirty).await;
        }));
        self.status(config)
    }
    pub fn stop(&mut self, config: &Value) -> Value {
        if let Some(t) = self.task.take() {
            t.abort();
        }
        change(&self.state, &self.dirty, "stopped", "", "");
        self.status(config)
    }
}
impl Drop for TunnelManager {
    fn drop(&mut self) {
        if let Some(t) = self.task.take() {
            t.abort();
        }
    }
}
fn change(state: &Mutex<State>, dirty: &AtomicBool, status: &str, url: &str, error: &str) {
    *state.lock() = State {
        status: status.into(),
        url: url.into(),
        error: error.into(),
    };
    dirty.store(true, Ordering::Relaxed);
}
fn allowed_url(url: &reqwest::Url) -> bool {
    url.scheme() == "https"
        && matches!(
            url.host_str(),
            Some(
                "github.com"
                    | "objects.githubusercontent.com"
                    | "release-assets.githubusercontent.com"
            )
        )
}
fn binary_root(elevated: bool, repo: &Path, exe: &Path) -> Result<PathBuf, String> {
    if elevated {
        exe.parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| "El ejecutable no tiene directorio".into())
    } else {
        Ok(repo.into())
    }
}
fn download_directory(root: &Path) -> Result<PathBuf, String> {
    let elevated = super::unelevated::elevated().map_err(|e| e.to_string())?;
    let root = binary_root(
        elevated,
        root,
        &std::env::current_exe().map_err(|e| e.to_string())?,
    )?;
    let dir = root.join("bin");
    if elevated {
        #[cfg(windows)]
        secure_download_directory(&root, &dir)?;
    } else {
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    }
    Ok(dir)
}
#[cfg(windows)]
fn secure_download_directory(root: &Path, dir: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::{
        core::PCWSTR,
        Win32::{
            Foundation::LocalFree,
            Security::{Authorization::*, *},
            Storage::FileSystem::*,
            UI::Shell::*,
        },
    };
    // El padre también debe ser protegido: un bin con ACL propia no alcanza si
    // un usuario puede renombrarlo o reemplazarlo desde el directorio padre.
    let program_files = unsafe {
        SHGetKnownFolderPath(&FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, None)
            .map_err(|e| e.to_string())?
    };
    let trusted = unsafe { program_files.to_string().map_err(|e| e.to_string())? };
    unsafe {
        windows::Win32::System::Com::CoTaskMemFree(Some(program_files.0.cast()));
    }
    if !root.starts_with(&trusted) {
        return Err(
            "La descarga elevada requiere una instalación protegida en Program Files".into(),
        );
    }
    // Rechazar junctions/symlinks en toda la cadena, incluido un bin preexistente.
    let mut current = std::path::PathBuf::from(&trusted);
    for component in dir
        .strip_prefix(&trusted)
        .map_err(|e| e.to_string())?
        .components()
    {
        current.push(component);
        let w: Vec<u16> = current.as_os_str().encode_wide().chain(Some(0)).collect();
        let attrs = unsafe { GetFileAttributesW(PCWSTR(w.as_ptr())) };
        if attrs != INVALID_FILE_ATTRIBUTES && attrs & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err("No se permiten enlaces en el directorio de descarga".into());
        }
    }
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    let sddl: Vec<u16> = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;GRGX;;;BU)"
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl.as_ptr()),
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )
        .map_err(|e| e.to_string())?;
        struct Descriptor(PSECURITY_DESCRIPTOR);
        impl Drop for Descriptor {
            fn drop(&mut self) {
                unsafe {
                    let _ = LocalFree(Some(windows::Win32::Foundation::HLOCAL(self.0 .0)));
                }
            }
        }
        let _descriptor = Descriptor(descriptor);
        let sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            ..Default::default()
        };
        if !dir.exists() {
            CreateDirectoryW(PCWSTR(wide.as_ptr()), Some(&sa)).map_err(|e| e.to_string())?;
        }
        // Reaplicar también a directorios de versiones previas.
        let mut present = windows::core::BOOL::default();
        let mut defaulted = windows::core::BOOL::default();
        let mut dacl = std::ptr::null_mut();
        GetSecurityDescriptorDacl(descriptor, &mut present, &mut dacl, &mut defaulted)
            .map_err(|e| e.to_string())?;
        SetNamedSecurityInfoW(
            PCWSTR(wide.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(dacl),
            None,
        )
        .ok()
        .map_err(|e| e.to_string())?;
    }
    // También rechazar un destino preplantado que redirija la escritura.
    for file in ["cloudflared.exe", "cloudflared.exe.tmp"] {
        let p: Vec<u16> = dir
            .join(file)
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect();
        let attrs = unsafe { GetFileAttributesW(PCWSTR(p.as_ptr())) };
        if attrs != INVALID_FILE_ATTRIBUTES && attrs & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err("Destino de descarga con enlace rechazado".into());
        }
    }
    Ok(())
}
async fn download(root: &Path, client: &reqwest::Client) -> Result<PathBuf, String> {
    if runtime::sandbox() {
        return Err("Túnel desactivado en sandbox".into());
    }
    let expected = async {
        let res = client
            .get("https://api.github.com/repos/cloudflare/cloudflared/releases/latest")
            .header("Accept", "application/vnd.github+json")
            .timeout(Duration::from_secs(8))
            .send()
            .await
            .ok()?;
        if res.status() != 200 {
            return None;
        }
        let bytes = res.bytes().await.ok()?;
        if bytes.len() > 1024 * 1024 {
            return None;
        }
        let obj: Value = crate::js::from_slice(&bytes).ok()?;
        let digest = obj["assets"]
            .as_array()?
            .iter()
            .find(|a| a["name"] == ASSET)?["digest"]
            .as_str()?
            .to_owned();
        let digest = digest.to_lowercase();
        let hash = digest.strip_prefix("sha256:")?;
        (hash.len() == 64 && hash.bytes().all(|c| c.is_ascii_hexdigit()))
            .then(|| hash.to_lowercase())
    }
    .await;
    if expected.is_none() {
        eprintln!(
            "[tunnel] No se obtuvo SHA256 publicado para cloudflared: descarga SIN verificar"
        );
    }
    let dir = download_directory(root)?;
    let dest = dir.join("cloudflared.exe");
    let temp = dir.join(format!("cloudflared-{}.tmp", uuid::Uuid::new_v4()));
    let mut url = reqwest::Url::parse(&format!(
        "https://github.com/cloudflare/cloudflared/releases/latest/download/{ASSET}"
    ))
    .unwrap();
    for redirects in 0..=7 {
        if redirects > 6 {
            return Err("Demasiadas redirecciones descargando cloudflared".into());
        }
        if !allowed_url(&url) {
            return Err(format!(
                "Host de descarga no permitido: {}",
                url.host_str().unwrap_or("")
            ));
        }
        let res = client
            .get(url.clone())
            .timeout(Duration::from_secs(30))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if res.status().is_redirection() {
            if let Some(location) = res.headers().get("location").and_then(|h| h.to_str().ok()) {
                url = url.join(location).map_err(|_| "URL de descarga inválida")?;
                continue;
            }
        }
        if res.status() != 200 {
            return Err(format!(
                "HTTP {} al descargar cloudflared",
                res.status().as_u16()
            ));
        }
        let bytes = res.bytes().await.map_err(|e| e.to_string())?;
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(|e| e.to_string())?;
        file.write_all(&bytes).map_err(|e| e.to_string())?;
        drop(file);
        if expected
            .as_ref()
            .is_some_and(|hash| *hash != hex::encode(Sha256::digest(&bytes)))
        {
            let _ = std::fs::remove_file(&temp);
            return Err(
                "El SHA256 de cloudflared descargado no coincide con el publicado por GitHub"
                    .into(),
            );
        }
        if dest.exists() {
            std::fs::remove_file(&dest).map_err(|e| e.to_string())?;
        }
        std::fs::rename(&temp, &dest).map_err(|e| e.to_string())?;
        return Ok(dest);
    }
    unreachable!()
}
fn is_dns_io_error(io_err: &std::io::Error) -> bool {
    if matches!(
        io_err.kind(),
        std::io::ErrorKind::ConnectionRefused
            | std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::ConnectionAborted
            | std::io::ErrorKind::TimedOut
            | std::io::ErrorKind::NotConnected
            | std::io::ErrorKind::BrokenPipe
            | std::io::ErrorKind::AddrInUse
            | std::io::ErrorKind::AddrNotAvailable
    ) {
        return false;
    }
    if matches!(io_err.raw_os_error(), Some(11001..=11004)) {
        return true;
    }
    if io_err.kind() == std::io::ErrorKind::Other {
        let msg = io_err.to_string().to_ascii_lowercase();
        return msg.contains("lookup address")
            || msg.contains("no such host")
            || msg.contains("host not found")
            || msg.contains("enotfound")
            || msg.contains("eai_again")
            || msg.contains("name or service not known")
            || msg.contains("dns error");
    }
    false
}
pub(crate) fn is_dns_error_chain(err: &(dyn std::error::Error + 'static)) -> bool {
    if let Some(io_err) = err.downcast_ref::<std::io::Error>() {
        return is_dns_io_error(io_err);
    }
    let mut cur = err.source();
    while let Some(e) = cur {
        if let Some(io_err) = e.downcast_ref::<std::io::Error>() {
            return is_dns_io_error(io_err);
        }
        let msg = e.to_string().to_ascii_lowercase();
        if (msg == "dns error" || msg.starts_with("dns error:"))
            && e.source()
                .and_then(|s| s.downcast_ref::<std::io::Error>())
                .is_none_or(is_dns_io_error)
        {
            return true;
        }
        cur = e.source();
    }
    false
}
pub(crate) fn classify_probe_error(err: &reqwest::Error) -> (String, bool) {
    (err.to_string(), err.is_connect() && is_dns_error_chain(err))
}
fn health_threshold(young: bool, immediate: bool) -> u32 {
    if young {
        3
    } else if immediate {
        1
    } else {
        2
    }
}
async fn notify(client: &reqwest::Client, cfg: &Value, url: &str) -> bool {
    if runtime::sandbox()
        || cfg["ntfyEnabled"] == false
        || !crate::config::truthy(&cfg["ntfyTopic"])
    {
        return false;
    }
    let topic = cfg["ntfyTopic"].as_str().unwrap_or("");
    let body=format!("Túnel 4G activo (sin VPN).\n📱 Abrí la app desde: {url}/\n(Necesitás tu clave de acceso remoto en la app)");
    client
        .post(format!("https://ntfy.sh/{}", urlencoding::encode(topic)))
        .timeout(Duration::from_secs(8))
        .header("Title", "AI Pulse 4G Listo")
        .header("Priority", "default")
        .header("Tags", "iphone,satellite")
        .header("Click", format!("{url}/"))
        .body(body)
        .send()
        .await
        .is_ok_and(|r| r.status().is_success())
}
async fn run(
    binary: Option<PathBuf>,
    root: PathBuf,
    state: Arc<Mutex<State>>,
    config: Arc<Mutex<Value>>,
    dirty: Arc<AtomicBool>,
) {
    if runtime::sandbox() {
        return;
    }
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(USER_AGENT)
        .build()
        .unwrap();
    let binary = match binary {
        Some(p) => p,
        None => match download(&root, &client).await {
            Ok(p) => p,
            Err(e) => {
                change(
                    &state,
                    &dirty,
                    "error",
                    "",
                    &format!("No se pudo descargar cloudflared: {e}"),
                );
                return;
            }
        },
    };
    let mut last_notified = String::new();
    loop {
        let Ok(port) = resolve_tunnel_port(&config.lock(), cfg!(debug_assertions)) else {
            return;
        };
        if runtime::sandbox() {
            return;
        }
        change(&state, &dirty, "starting", "", "");
        let mut command = runtime::command(&binary);
        command
            .args([
                "tunnel",
                "--url",
                &format!("http://127.0.0.1:{port}"),
                "--no-autoupdate",
            ])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let child = super::unelevated::spawn(&mut command);
        let mut child = match child {
            Ok(c) => c,
            Err(e) => {
                change(&state, &dirty, "error", "", &e.to_string());
                return;
            }
        };
        // cloudflared no recibe entrada: cerrar el pipe también en la rama nativa.
        child.stdin.take();
        let mut stdout = child.stdout.take().unwrap();
        let mut stderr = child.stderr.take().unwrap();
        let mut out = [0; 4096];
        let mut err = [0; 4096];
        let mut stdout_open = true;
        let mut stderr_open = true;
        let mut health_at = Instant::now() + Duration::from_secs(30);
        let mut connected_at = Instant::now();
        let mut public = String::new();
        let mut failures = 0;
        let mut attempt = 0;
        let mut notify_at: Option<Instant> = None;
        let mut reconnect = Duration::from_secs(6);
        let mut interval = tokio::time::interval(Duration::from_millis(250));
        loop {
            tokio::select! {
                status=child.wait()=>{
                    let error=status.ok().and_then(|s|s.code()).filter(|c|*c!=0).map(|c|format!("cloudflared finalizó (código {c})")).unwrap_or_default();
                    change(&state,&dirty,"stopped","",&error);break;
                },
                n=stdout.read(&mut out),if stdout_open=>{match n {Ok(n) if n>0=>handle_output(&String::from_utf8_lossy(&out[..n]),&mut public,&mut connected_at,&mut health_at,&mut notify_at,&mut attempt,&mut failures,&state,&dirty),_=>stdout_open=false}},
                n=stderr.read(&mut err),if stderr_open=>{match n {Ok(n) if n>0=>handle_output(&String::from_utf8_lossy(&err[..n]),&mut public,&mut connected_at,&mut health_at,&mut notify_at,&mut attempt,&mut failures,&state,&dirty),_=>stderr_open=false}},
                _=interval.tick()=>{
                    let cfg=config.lock().clone();
                    if let Some(at)=notify_at.filter(|at|Instant::now()>=*at) {
                        let _=at;
                        notify_at=None;
                        if last_notified!=public && !public.is_empty() {
                            if notify(&client,&cfg,&public).await {last_notified=public.clone();}
                            else if attempt<8 {attempt+=1;notify_at=Some(Instant::now()+Duration::from_millis((5000*attempt).min(30000)));}
                        }
                    }
                    if !public.is_empty() && Instant::now()>=health_at {
                        health_at=Instant::now()+Duration::from_secs(30);
                        let result=client.get(format!("{public}/api/widget/compact")).header("User-Agent","AI-Pulse-Tunnel-Watchdog/1.0").bearer_auth(cfg["remoteAuthToken"].as_str().unwrap_or("")).timeout(Duration::from_secs(10)).send().await;
                        let (reason,immediate)=match result {
                            Ok(r) if r.status()==200 || r.status()==401=>{failures=0;if last_notified!=public{attempt=0;notify_at=Some(Instant::now());}continue;},
                            Ok(r)=>{let code=r.status().as_u16();(if [530,502,404].contains(&code){format!("HTTP {code} en túnel público")}else{format!("HTTP {code}")},code==530)},
                            Err(e)=>classify_probe_error(&e),
                        };
                        failures+=1;
                        if failures>=health_threshold(connected_at.elapsed()<Duration::from_secs(120),immediate) && client.get("https://1.1.1.1/cdn-cgi/trace").timeout(Duration::from_secs(5)).send().await.is_ok() && crate::config::truthy(&cfg["tunnelEnabled"]) {
                            change(&state,&dirty,"starting","",&format!("Reconectando túnel tras corte de red ({reason})..."));
                            let _=child.kill().await;reconnect=Duration::from_millis(2500);break;
                        }
                    }
                }
            }
        }
        if !crate::config::truthy(&config.lock()["tunnelEnabled"]) {
            return;
        }
        tokio::time::sleep(reconnect).await;
    }
}
#[allow(clippy::too_many_arguments)]
fn handle_output(
    text: &str,
    public: &mut String,
    connected: &mut Instant,
    health: &mut Instant,
    notify: &mut Option<Instant>,
    attempt: &mut u64,
    failures: &mut u32,
    state: &Mutex<State>,
    dirty: &AtomicBool,
) {
    if let Some(m) = regex::Regex::new(r"(?i)https://[a-z0-9-]+\.trycloudflare\.com")
        .unwrap()
        .find(text)
    {
        if *public != m.as_str() {
            *public = m.as_str().into();
            *connected = Instant::now();
            *health = Instant::now() + Duration::from_secs(30);
            *notify = Some(Instant::now());
            *attempt = 0;
            *failures = 0;
            change(state, dirty, "connected", public, "");
        }
    }
    if !public.is_empty()
        && regex::Regex::new(
            "(?i)Unregistered tunnel connection|Serve tunnel error|failed to serve tunnel",
        )
        .unwrap()
        .is_match(text)
    {
        *health = (*health).min(Instant::now() + Duration::from_secs(8));
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn download_host_allowlist_and_health_thresholds() {
        for u in [
            "http://github.com/x",
            "https://evil.test/x",
            "https://github.com.evil.test/x",
        ] {
            assert!(!allowed_url(&reqwest::Url::parse(u).unwrap()));
        }
        assert!(allowed_url(
            &reqwest::Url::parse("https://release-assets.githubusercontent.com/x").unwrap()
        ));
        assert_eq!(
            (
                health_threshold(true, true),
                health_threshold(false, true),
                health_threshold(false, false)
            ),
            (3, 1, 2)
        );
    }
    #[test]
    fn binary_status_uses_fixture_and_stop_clears_state() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("bin")).unwrap();
        std::fs::write(d.path().join("bin/cloudflared.exe"), b"fixture").unwrap();
        let mut m = TunnelManager::new(d.path());
        let cfg = json!({"tunnelEnabled":true,"port":19877});
        assert_eq!(
            m.status(&cfg),
            json!({"enabled":true,"status":"stopped","publicUrl":"","error":"","binaryInstalled":true})
        );
        change(
            &m.state,
            &m.dirty,
            "connected",
            "https://demo.trycloudflare.com",
            "",
        );
        assert!(m.take_changed());
        assert!(!m.take_changed());
        assert_eq!(m.stop(&cfg)["status"], "stopped");
    }
    #[test]
    fn port_19876_is_rejected_only_in_debug_and_allowed_in_release() {
        assert!(resolve_tunnel_port(&json!({"port": 19876}), true).is_err());
        assert_eq!(resolve_tunnel_port(&json!({}), true), Ok(19877));
        assert_eq!(
            resolve_tunnel_port(&json!({"port": 19876}), false),
            Ok(19876)
        );
        assert_eq!(resolve_tunnel_port(&json!({}), false), Ok(19876));
        assert_eq!(
            resolve_tunnel_port(&json!({"port": "19880"}), false),
            Ok(19880)
        );
    }
    #[tokio::test]
    async fn dns_failure_is_detected_via_error_source_chain_and_recycles_after_one_failure() {
        #[derive(Debug)]
        struct OuterError(std::io::Error);
        impl std::fmt::Display for OuterError {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("error sending request for url (https://dead.trycloudflare.com/api/widget/compact)")
            }
        }
        impl std::error::Error for OuterError {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                Some(&self.0)
            }
        }
        let wrapped = OuterError(std::io::Error::new(
            std::io::ErrorKind::Other,
            "dns error: failed to lookup address information: ENOTFOUND",
        ));
        assert!(!wrapped.to_string().contains("dns"));
        assert!(is_dns_error_chain(&wrapped));
        assert_eq!(health_threshold(false, is_dns_error_chain(&wrapped)), 1);

        #[derive(Debug)]
        struct UrlWithDnsKeywordsError(std::io::Error);
        impl std::fmt::Display for UrlWithDnsKeywordsError {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("error sending request for url (https://dns-resolve-enotfound-11001.trycloudflare.com/api/widget/compact)")
            }
        }
        impl std::error::Error for UrlWithDnsKeywordsError {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                Some(&self.0)
            }
        }
        let non_dns_with_url_keywords = UrlWithDnsKeywordsError(std::io::Error::new(
            std::io::ErrorKind::ConnectionRefused,
            "connection refused",
        ));
        assert!(non_dns_with_url_keywords.to_string().contains("dns"));
        assert!(!is_dns_error_chain(&non_dns_with_url_keywords));

        let client = reqwest::Client::builder()
            .timeout(Duration::from_millis(1500))
            .build()
            .unwrap();
        let err = client
            .get("http://nonexistent-domain-ai-pulse.invalid/api/widget/compact")
            .send()
            .await
            .unwrap_err();
        assert!(err.is_connect());
        let (_reason, immediate) = classify_probe_error(&err);
        assert!(immediate);
        assert_eq!(health_threshold(false, immediate), 1);

        let refused_err = client
            .get("http://127.0.0.1:1/dns/resolve/enotfound/11001")
            .send()
            .await
            .unwrap_err();
        assert!(refused_err.to_string().contains("dns"));
        let (_reason, immediate_refused) = classify_probe_error(&refused_err);
        assert!(!immediate_refused);
    }
}

#[cfg(test)]
mod output_tests {
    use super::*;
    #[test]
    fn task12_elevated_binary_root_never_uses_the_repository() {
        let repo = Path::new("E:/repos/widget");
        let exe = Path::new("C:/Program Files/AI Pulse Widget/widget.exe");
        assert_eq!(binary_root(true, repo, exe).unwrap(), exe.parent().unwrap());
        assert_eq!(binary_root(false, repo, exe).unwrap(), repo);
    }
    #[test]
    #[cfg(windows)]
    fn task12_elevated_download_rejects_user_writable_installations() {
        let dir = tempfile::tempdir().unwrap();
        assert!(secure_download_directory(dir.path(), &dir.path().join("bin")).is_err());
        assert!(!dir.path().join("bin").exists());
    }
    #[test]
    fn detects_public_url_and_advances_health_probe_after_edge_error() {
        let state = Mutex::new(State::default());
        let dirty = AtomicBool::new(false);
        let mut url = String::new();
        let mut connected = Instant::now();
        let mut health = Instant::now() + Duration::from_secs(99);
        let mut notify = None;
        let mut attempt = 7;
        let mut failures = 2;
        handle_output(
            "INF https://fixture.trycloudflare.com ready",
            &mut url,
            &mut connected,
            &mut health,
            &mut notify,
            &mut attempt,
            &mut failures,
            &state,
            &dirty,
        );
        assert_eq!(state.lock().status, "connected");
        assert_eq!(url, "https://fixture.trycloudflare.com");
        assert_eq!((attempt, failures), (0, 0));
        assert!(notify.is_some());
        handle_output(
            "Serve tunnel error",
            &mut url,
            &mut connected,
            &mut health,
            &mut notify,
            &mut attempt,
            &mut failures,
            &state,
            &dirty,
        );
        assert!(health <= Instant::now() + Duration::from_secs(8));
    }
}
