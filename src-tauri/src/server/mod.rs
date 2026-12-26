pub mod snapshot;
#[cfg(test)]
mod tests;

use crate::collectors::{
    agy_collector::AgyCollector, claude_collector::ClaudeCollector,
    codex_collector::CodexCollector, remote_manager::RemoteManager, Collector,
};
use crate::config::{loopback, text, truthy, Config};
use crate::services::{
    conversation_reader::ConversationReader, fullscreen_watcher::FullscreenWatcher,
    hooks_manager::HooksManager, process_counter::ProcessCounter, project_usage::ProjectUsage,
    quota_thresholds::QuotaThresholds, remote_responder::RemoteResponder,
    tunnel_manager::TunnelManager, usage_history::UsageHistory, window_focuser::WindowFocuser,
};
use axum::{
    body::{to_bytes, Body},
    extract::ConnectInfo,
    http::{HeaderMap, Request, Response, StatusCode},
    Router,
};
use futures_util::{FutureExt, StreamExt};
use rust_embed::RustEmbed;
use serde_json::{json, Value};
use snapshot::{fallback, now, sanitize};
use std::{collections::HashMap, net::SocketAddr, sync::Arc, time::Duration};
use subtle::ConstantTimeEq;
use tokio::sync::{broadcast, watch, RwLock};

include!(concat!(env!("OUT_DIR"), "/assets.rs"));

pub type Callback = Arc<dyn Fn(&Value, &Value) + Send + Sync>;
pub type WindowCallback = Arc<dyn Fn(&Value) -> Value + Send + Sync>;
const MAX_APK_BYTES: u64 = 50 * 1024 * 1024;
const APK_RATE_LIMIT_MAX: u32 = 20;
const APK_RATE_LIMIT_WINDOW_MS: i64 = 600_000;

struct PairRequest {
    id: String,
    device: String,
    ip: String,
    code: String,
    expires_at: i64,
    state: &'static str,
}
// Se usa el peer del socket; los headers de proxies nunca habilitan la LAN.
fn private_peer(peer: &str, headers: &HeaderMap) -> bool {
    !headers.contains_key("cf-connecting-ip")
        && !headers.contains_key("x-forwarded-for")
        && peer.parse::<std::net::IpAddr>().is_ok_and(|ip| match ip {
            std::net::IpAddr::V4(ip) => ip.is_private() || ip.is_loopback(),
            std::net::IpAddr::V6(ip) => {
                ip.is_loopback()
                    || ip
                        .to_ipv4_mapped()
                        .is_some_and(|ip| ip.is_private() || ip.is_loopback())
            }
        })
}
fn peer_ipv4(peer: &str) -> Option<std::net::Ipv4Addr> {
    match peer.parse::<std::net::IpAddr>().ok()? {
        std::net::IpAddr::V4(ip) => Some(ip),
        std::net::IpAddr::V6(ip) => ip.to_ipv4_mapped(),
    }
}
fn allowed_pair_host(host: &str, port: u16) -> bool {
    let Some(addr) = host.trim().strip_suffix(&format!(":{port}")) else {
        return false;
    };
    let addr = addr
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(addr);
    addr.parse::<std::net::IpAddr>().is_ok_and(|ip| match ip {
        std::net::IpAddr::V4(ip) => ip.is_private() || ip.is_loopback(),
        std::net::IpAddr::V6(ip) => {
            ip.is_loopback()
                || ip
                    .to_ipv4_mapped()
                    .is_some_and(|ip| ip.is_private() || ip.is_loopback())
        }
    })
}
fn pair_peer_allowed(
    peer: &str,
    headers: &HeaderMap,
    port: u16,
    remote: &RemoteManager,
) -> bool {
    !headers.contains_key("cf-connecting-ip")
        && !headers.contains_key("x-forwarded-for")
        && !headers.contains_key("origin")
        && !headers.contains_key("sec-fetch-site")
        && allowed_pair_host(header(headers, "host"), port)
        && peer_ipv4(peer)
            .is_some_and(|ip| ip.is_private() && !ip.is_loopback() && !remote.is_own_ip(ip))
}
pub(crate) fn sanitize_pair_device(raw: &str) -> String {
    let no_ipv4 = regex::Regex::new(r"\d{1,3}(?:\.\d{1,3}){1,3}(?::\d+)?")
        .unwrap()
        .replace_all(raw, "");
    let no_ip = regex::Regex::new(r"(?i)[0-9a-f]*:[0-9a-f:]+")
        .unwrap()
        .replace_all(&no_ipv4, "");
    let filtered: String = no_ip
        .chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(c, '<' | '>' | '&' | '(' | ')' | '[' | ']')
                && !matches!(*c as u32, 0x200b..=0x200f | 0x202a..=0x202e | 0x2060..=0x206f)
        })
        .collect();
    let collapsed = filtered.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed: String = collapsed.chars().take(40).collect();
    let trimmed = trimmed.trim().to_owned();
    if trimmed.is_empty() {
        "Celular".to_owned()
    } else {
        trimmed
    }
}
pub(crate) fn apk_path_for_policy(
    elevated: bool,
    home: &std::path::Path,
    exe_dir: Option<&std::path::Path>,
) -> Option<std::path::PathBuf> {
    if elevated {
        Some(exe_dir?.join("apk").join("ai-pulse.apk"))
    } else {
        Some(home.join("apk").join("ai-pulse.apk"))
    }
}
pub(crate) fn has_reparse_point(meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return true;
        }
    }
    false
}
pub(crate) fn check_path_no_reparse(expected: &std::path::Path) -> Option<std::path::PathBuf> {
    if expected.components().any(|c| {
        matches!(
            c,
            std::path::Component::ParentDir | std::path::Component::CurDir
        )
    }) {
        return None;
    }
    let normalized = crate::config::normalize_path(expected);
    if !normalized.is_absolute() {
        return None;
    }
    let mut current = std::path::PathBuf::new();
    for comp in normalized.components() {
        current.push(comp.as_os_str());
        if matches!(
            comp,
            std::path::Component::Prefix(_) | std::path::Component::RootDir
        ) {
            continue;
        }
        let meta = std::fs::symlink_metadata(&current).ok()?;
        if has_reparse_point(&meta) {
            return None;
        }
    }
    Some(normalized)
}
#[cfg(windows)]
pub(crate) fn final_path_by_handle(file: &std::fs::File) -> Option<std::path::PathBuf> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{GetFinalPathNameByHandleW, FILE_NAME_NORMALIZED},
    };
    let mut buf = vec![0u16; 32768];
    let len = unsafe {
        GetFinalPathNameByHandleW(
            HANDLE(file.as_raw_handle()),
            &mut buf,
            FILE_NAME_NORMALIZED,
        )
    } as usize;
    if len == 0 || len >= buf.len() {
        return None;
    }
    let raw = String::from_utf16_lossy(&buf[..len]);
    Some(crate::config::normalize_path(std::path::Path::new(&raw)))
}
pub(crate) fn paths_match_expected(
    actual: &std::path::Path,
    expected: &std::path::Path,
) -> bool {
    let a = crate::config::normalize_path(actual)
        .to_string_lossy()
        .to_lowercase();
    let b = crate::config::normalize_path(expected)
        .to_string_lossy()
        .to_lowercase();
    a == b
}
pub(crate) fn verify_open_apk_file(
    file: &std::fs::File,
    expected: &std::path::Path,
    max_bytes: u64,
) -> Option<u64> {
    let meta = file.metadata().ok()?;
    if !meta.is_file() || has_reparse_point(&meta) || meta.len() > max_bytes {
        return None;
    }
    #[cfg(windows)]
    {
        let actual = final_path_by_handle(file)?;
        if !paths_match_expected(&actual, expected) {
            return None;
        }
    }
    Some(meta.len())
}
pub(crate) fn read_apk_file_with_limit(
    path: &std::path::Path,
    max_bytes: u64,
) -> Option<Vec<u8>> {
    use std::io::Read;
    let expected = check_path_no_reparse(path)?;
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0);
    }
    let file = opts.open(&expected).ok()?;
    let len = verify_open_apk_file(&file, &expected, max_bytes)?;
    let mut bytes = Vec::with_capacity(len as usize);
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > max_bytes {
        return None;
    }
    Some(bytes)
}
pub struct Core {
    pub config: Config,
    pub local_ui_token: String,
    browser_code: Option<(String, i64)>,
    pair_requests: Vec<PairRequest>,
    pair_limits: HashMap<String, (u32, i64)>,
    apk_limits: HashMap<String, (u32, i64)>,
    pub elevated: bool,
    pub exe_dir: Option<std::path::PathBuf>,
    browser_sessions: HashMap<String, i64>,
    pub claude: Box<dyn Collector>,
    pub agy: Box<dyn Collector>,
    pub codex: Box<dyn Collector>,
    pub remote: RemoteManager,
    pub tunnel: TunnelManager,
    pub hooks: HooksManager,
    pub processes: ProcessCounter,
    pub projects: ProjectUsage,
    pub history: UsageHistory,
    pub thresholds: QuotaThresholds,
    pub fullscreen: FullscreenWatcher,
    pub conversation: ConversationReader,
    pub responder: RemoteResponder,
    pub focuser: WindowFocuser,
    pub snapshot: Value,
    pub hook_overrides: Value,
    pub unread: HashMap<String, i64>,
    pub prev_states: HashMap<String, String>,
    pub alerts: Vec<Value>,
    pub events: broadcast::Sender<(String, Value)>,
    auth_failures: HashMap<String, (u32, i64)>,
    pub last_poll: i64,
    pub last_broadcast: i64,
    pub last_signature: String,
    pub hooks_status: Value,
    pub hooks_cached_at: i64,
    pub lan_exposed: bool,
    pub on_alert: Option<Callback>,
    pub on_config_change: Option<Callback>,
    pub on_window_control: Option<WindowCallback>,
    pub is_renderer_visible: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    pub standalone: bool,
    shutdown: watch::Sender<bool>,
}
pub type AppState = Arc<RwLock<Core>>;
impl Core {
    pub fn new(config: Config, standalone: bool) -> Self {
        let (events, _) = broadcast::channel(128);
        let (shutdown, _) = watch::channel(false);
        let lan_exposed = !loopback(config.value["bindHost"].as_str().unwrap_or("127.0.0.1"));
        let remote = RemoteManager::default();
        remote.configure(&config.effective_value());
        let hooks = HooksManager::new(&config.home);
        let tunnel = TunnelManager::new(&config.home);
        Self {
            browser_code: None,
            pair_requests: Vec::new(),
            pair_limits: HashMap::new(),
            apk_limits: HashMap::new(),
            elevated: !cfg!(test) && crate::security::is_elevated(),
            exe_dir: std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(std::path::Path::to_path_buf)),
            browser_sessions: HashMap::new(),
            local_ui_token: {
                use rand::RngCore;
                let mut bytes = [0u8; 32];
                rand::rng().fill_bytes(&mut bytes);
                hex::encode(bytes)
            },
            config,
            claude: Box::new(ClaudeCollector::default()),
            agy: Box::new(AgyCollector::default()),
            codex: Box::new(CodexCollector::default()),
            remote,
            tunnel,
            hooks,
            processes: ProcessCounter::default(),
            projects: ProjectUsage::default(),
            history: UsageHistory::default(),
            thresholds: QuotaThresholds::default(),
            fullscreen: FullscreenWatcher::default(),
            conversation: ConversationReader::default(),
            responder: RemoteResponder,
            focuser: WindowFocuser,
            snapshot: Value::Null,
            hook_overrides: json!({}),
            unread: HashMap::new(),
            prev_states: HashMap::new(),
            alerts: vec![],
            events,
            auth_failures: HashMap::new(),
            last_poll: 0,
            last_broadcast: 0,
            last_signature: String::new(),
            hooks_status: Value::Null,
            hooks_cached_at: 0,
            lan_exposed,
            on_alert: None,
            on_config_change: None,
            on_window_control: None,
            is_renderer_visible: None,
            standalone,
            shutdown,
        }
    }
    pub fn issue_browser_code(&mut self, time: i64) -> String {
        let code = uuid::Uuid::new_v4().simple().to_string();
        self.browser_code = Some((code.clone(), time + 60_000));
        code
    }
    pub fn apk_path(&self) -> Option<std::path::PathBuf> {
        apk_path_for_policy(self.elevated, &self.config.home, self.exe_dir.as_deref())
    }
    fn exchange_browser_code(&mut self, code: &str, time: i64) -> Option<String> {
        if !self
            .browser_code
            .as_ref()
            .is_some_and(|(expected, expires)| time < *expires && token_matches(code, expected))
        {
            return None;
        }
        self.browser_code.take();
        self.browser_sessions.retain(|_, expires| time < *expires);
        if self.browser_sessions.len() >= 32 {
            self.browser_sessions.clear();
        }
        let session = uuid::Uuid::new_v4().simple().to_string();
        self.browser_sessions
            .insert(session.clone(), time + 86_400_000);
        Some(session)
    }
    pub fn stop(&mut self) {
        self.codex.stop();
        self.processes.stop();
        self.fullscreen.stop();
        self.remote.stop();
        self.tunnel.stop(&self.config.effective_value());
        self.projects.stop();
        let _ = self.shutdown.send(true);
    }
    pub fn service_events(&mut self, time: i64) -> bool {
        let events = self.remote.take_events();
        let updates = self.remote.take_updates();
        let changed = !events.is_empty() || !updates.is_empty() || self.tunnel.take_changed();
        for (session, previous) in events {
            let state = session["state"].as_str().unwrap_or("");
            if ["waiting_input", "waiting_approval"].contains(&state)
                && previous["state"] != session["state"]
            {
                self.alert(&session, state, &Value::Null, time);
            }
        }
        for (target, fields, persist) in updates {
            if let Some(hosts) = self.config.value["sshHosts"].as_array_mut() {
                for host in hosts
                    .iter_mut()
                    .filter(|h| h["target"].as_str().unwrap_or("").trim() == target)
                {
                    for (k, v) in fields.as_object().unwrap() {
                        host[k] = v.clone();
                    }
                }
                if persist {
                    self.config.save();
                }
            }
        }
        changed
    }
    pub fn renderer_visible(&self) -> bool {
        self.is_renderer_visible
            .as_ref()
            .map(|cb| cb())
            .unwrap_or_else(|| self.fullscreen.is_renderer_visible())
    }
    pub fn poll_interval(&self) -> i64 {
        let clients = self.events.receiver_count();
        let active = clients > 0 && (self.renderer_visible() || clients > 1);
        if !active && self.unread.is_empty() {
            10000
        } else if self.snapshot["summary"]["running"].as_u64().unwrap_or(0) > 0 || clients > 1 {
            2500
        } else {
            4500
        }
    }
}
pub fn router(state: AppState) -> Router {
    Router::new().fallback(move |req: Request<Body>| {
        let state = state.clone();
        async move { dispatch(state, req).await }
    })
}
fn response(status: u16, content_type: Option<&str>, body: impl Into<Body>) -> Response<Body> {
    let mut res = Response::new(body.into());
    *res.status_mut() = StatusCode::from_u16(status).unwrap();
    if let Some(ct) = content_type {
        res.headers_mut()
            .insert("content-type", ct.parse().unwrap());
    }
    res
}
fn cors(res: &mut Response<Body>, headers: &HeaderMap, port: u16) {
    res.headers_mut().insert(
        "access-control-allow-methods",
        "GET, POST, OPTIONS".parse().unwrap(),
    );
    res.headers_mut().insert(
        "access-control-allow-headers",
        "Content-Type, X-Auth-Token, Authorization".parse().unwrap(),
    );
    if let Some(origin) = headers
        .get("origin")
        .filter(|v| allowed_origin(v.to_str().unwrap_or(""), port))
    {
        res.headers_mut()
            .insert("access-control-allow-origin", origin.clone());
        res.headers_mut().insert("vary", "Origin".parse().unwrap());
    }
}
fn json_response(
    status: u16,
    value: Value,
    headers: Option<&HeaderMap>,
    port: u16,
) -> Response<Body> {
    let mut r = response(
        status,
        Some("application/json; charset=utf-8"),
        crate::js::stringify(value),
    );
    cors(&mut r, headers.unwrap_or(&HeaderMap::new()), port);
    r
}
fn cookie(res: &mut Response<Body>, token: Option<&str>) {
    if let Some(t) = token {
        if let Ok(v) = format!(
            "ai_pulse_remote_v2={}; Path=/; Max-Age=31536000; HttpOnly; SameSite=Strict",
            urlencoding::encode(t)
        )
        .parse()
        {
            res.headers_mut().insert("set-cookie", v);
        }
    }
}
fn header<'a>(headers: &'a HeaderMap, k: &str) -> &'a str {
    headers.get(k).and_then(|v| v.to_str().ok()).unwrap_or("")
}
fn allowed_host(host: &str, port: u16) -> bool {
    host.is_empty()
        || [format!("127.0.0.1:{port}"), format!("localhost:{port}")]
            .contains(&host.trim().to_lowercase())
}
fn allowed_origin(origin: &str, port: u16) -> bool {
    origin.is_empty()
        || [
            format!("http://127.0.0.1:{port}"),
            format!("http://localhost:{port}"),
        ]
        .contains(&origin.trim().to_lowercase())
}
fn decode(s: &str) -> String {
    urlencoding::decode(s)
        .map(|s| s.into_owned())
        .unwrap_or_else(|_| s.to_owned())
}
fn query(uri: &axum::http::Uri) -> HashMap<String, String> {
    let mut q = HashMap::new();
    for pair in uri.query().unwrap_or("").split('&') {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        q.entry(decode(&k.replace('+', " ")))
            .or_insert_with(|| decode(&v.replace('+', " ")));
    }
    q
}
fn first_cookie(headers: &HeaderMap, target: &str) -> Option<String> {
    for pair in headers
        .get_all("cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(';'))
    {
        let Some((name, value)) = pair.trim().split_once('=') else {
            continue;
        };
        if name.trim() == target {
            let value = decode(value.trim());
            return (!value.is_empty()).then_some(value);
        }
    }
    None
}

fn candidate_tokens(headers: &HeaderMap, q: &HashMap<String, String>) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(t) = q.get("token").filter(|s| !s.is_empty()) {
        out.push(t.trim().to_owned());
    }
    if !header(headers, "x-auth-token").is_empty() {
        out.push(header(headers, "x-auth-token").trim().into());
    }
    if let Some(t) = header(headers, "authorization").strip_prefix("Bearer ") {
        out.push(t.trim().into());
    }
    for name in ["ai_pulse_remote_v2", "ai_pulse_token"] {
        if let Some(t) = first_cookie(headers, name) {
            out.push(t);
        }
    }
    out
}

fn extract_token(headers: &HeaderMap, q: &HashMap<String, String>) -> String {
    if let Some(t) = q.get("token").filter(|s| !s.is_empty()) {
        return t.trim().to_owned();
    }
    if !header(headers, "x-auth-token").is_empty() {
        return header(headers, "x-auth-token").trim().into();
    }
    if let Some(t) = header(headers, "authorization").strip_prefix("Bearer ") {
        return t.trim().into();
    }
    let mut seen = std::collections::HashSet::new();
    for pair in headers
        .get_all("cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(';'))
    {
        let Some((name, value)) = pair.trim().split_once('=') else {
            continue;
        };
        let name = name.trim();
        if !seen.insert(name.to_owned()) {
            continue;
        }
        if matches!(
            name,
            "ai_pulse_ui_v2" | "ai_pulse_remote_v2" | "ai_pulse_browser_v2"
        ) {
            let decoded = decode(value.trim());
            if !decoded.is_empty() {
                return decoded;
            }
        }
    }
    // Cookie que pone la app Android en su WebView (ConfigStore.primeWebAuth): menor prioridad,
    // así una cookie vieja en la ventana de la PC no tapa a ai_pulse_ui_v2.
    first_cookie(headers, "ai_pulse_token").unwrap_or_default()
}

pub async fn dispatch(state: AppState, req: Request<Body>) -> Response<Body> {
    let pairing_response = req.uri().path().starts_with("/api/pair/");
    // Sólo la ventana de la PC (loopback) borra la cookie vieja; la app del celular la usa.
    let main_window = matches!(req.uri().path(), "/" | "/index.html")
        && req.method() == "GET"
        && req.headers().get("cf-connecting-ip").is_none()
        && req
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .is_some_and(|p| p.0.ip().is_loopback());
    let mut result = match std::panic::AssertUnwindSafe(dispatch_inner(state, req))
        .catch_unwind()
        .await
    {
        Ok(response) => response,
        Err(_) => json_response(
            500,
            json!({"ok":false,"error":"Error interno del servidor"}),
            None,
            0,
        ),
    };
    if pairing_response {
        result
            .headers_mut()
            .insert("cache-control", "no-store".parse().unwrap());
    }
    if main_window {
        result.headers_mut().append(
            "set-cookie",
            "ai_pulse_token=; Path=/; Max-Age=0; HttpOnly; SameSite=Strict"
                .parse()
                .unwrap(),
        );
    }
    result
}
async fn dispatch_inner(state: AppState, req: Request<Body>) -> Response<Body> {
    let (parts, body) = req.into_parts();
    let headers = &parts.headers;
    let method = parts.method.as_str();
    let Ok(normalized) = reqwest::Url::parse("http://127.0.0.1/")
        .unwrap()
        .join(&parts.uri.to_string())
    else {
        return response(
            500,
            Some("application/json; charset=utf-8"),
            json!({"ok":false,"error":"Error interno del servidor"}).to_string(),
        );
    };
    let path = normalized.path();
    let q = query(&parts.uri);
    let peer = parts
        .extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|p| p.0.ip().to_string())
        .unwrap_or_else(|| "unknown".into());
    let mut c = state.write().await;
    let port = c.config.port().unwrap_or(0);
    let local = header(headers, "cf-connecting-ip").is_empty()
        && header(headers, "x-forwarded-for").is_empty()
        && allowed_host(header(headers, "host"), port)
        && ["127.0.0.1", "::1", "::ffff:127.0.0.1"].contains(&peer.as_str());
    if local && !allowed_origin(header(headers, "origin"), port) {
        return response(
            403,
            Some("application/json; charset=utf-8"),
            json!({"ok":false,"error":"Forbidden origin or host"}).to_string(),
        );
    }
    if method == "OPTIONS" {
        let mut r = response(204, None, Body::empty());
        cors(&mut r, headers, port);
        return r;
    }
    let token = extract_token(headers, &q);
    let expected = c.config.value["remoteAuthToken"]
        .as_str()
        .unwrap_or("")
        .trim();
    // La ventana web del celular puede mandar una clave vieja guardada (X-Auth-Token o
    // localStorage) junto a la cookie buena: alcanza con que una coincida.
    let remote_valid = token_matches(&token, expected)
        || candidate_tokens(headers, &q)
            .iter()
            .any(|t| token_matches(t, expected));
    // El token de UI sólo llega por cookie/header y sólo sirve en loopback.
    let local_valid = local && !q.contains_key("token") && token_matches(&token, &c.local_ui_token);
    let browser_valid = local
        && c.browser_sessions
            .get(&token)
            .is_some_and(|expires| now() < *expires);
    let lan = private_peer(&peer, headers);
    let pair_public = (method == "POST" && path == "/api/pair/request")
        || (method == "GET" && path == "/api/pair/status");
    if pair_public && !pair_peer_allowed(&peer, headers, port, &c.remote) {
        return json_response(
            403,
            json!({"ok":false,"error":"Vinculación disponible sólo en la LAN"}),
            Some(headers),
            port,
        );
    }
    let apk_public = method == "GET" && path == "/api/apk" && lan;
    let valid = remote_valid || local_valid || browser_valid;
    // La cookie se emite sólo si la clave de la URL es la que coincide.
    let cookie_token = q
        .get("token")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && token_matches(&s.to_string(), expected))
        .map(str::to_owned);
    let ip = if header(headers, "cf-connecting-ip").is_empty() {
        peer.clone()
    } else {
        header(headers, "cf-connecting-ip").into()
    };
    let time = now();
    if c.auth_failures
        .get(&ip)
        .is_some_and(|(_, since)| time - *since > 600000)
    {
        c.auth_failures.remove(&ip);
    }
    // Los hooks reales no mandan Origin ni Sec-Fetch-Site; una página web en el navegador sí.
    let hook_ingestion = local
        && method == "POST"
        && path == "/api/hooks/event"
        && header(headers, "origin").is_empty()
        && matches!(header(headers, "sec-fetch-site"), "" | "none");
    let mutation = matches!(method, "POST" | "PUT" | "DELETE" | "PATCH");
    let browser_exchange = local && method == "POST" && path == "/api/auth/browser";
    if !pair_public
        && !apk_public
        && !hook_ingestion
        && !browser_exchange
        && path.starts_with("/api/")
        && (!local
            || mutation
            || path == "/api/sessions/messages"
            || path == "/api/pair/pending"
            || path == "/api/apk"
            || !header(headers, "origin").is_empty())
        && !valid
    {
        let limited = c
            .auth_failures
            .get(&ip)
            .is_some_and(|(count, _)| *count >= 10);
        if !limited {
            if c.auth_failures.len() > 500 && !c.auth_failures.contains_key(&ip) {
                c.auth_failures.clear();
            }
            let entry = c.auth_failures.entry(ip).or_insert((0, time));
            entry.0 += 1;
        }
        return json_response(
            if limited { 429 } else { 401 },
            json!({"ok":false,"requiresAuth":true,"error":if limited {"Demasiados intentos fallidos. Esperá unos minutos."} else {"Clave de acceso remoto requerida. Vinculá el celular y aprobá en la PC."}}),
            Some(headers),
            port,
        );
    }
    if browser_exchange {
        drop(c);
        let Ok(bytes) = to_bytes(body, 1024).await else {
            return response(413, None, "Cuerpo demasiado grande");
        };
        let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        let mut c = state.write().await;
        return if let Some(session) =
            c.exchange_browser_code(body["code"].as_str().unwrap_or(""), now())
        {
            let mut r = json_response(200, json!({"ok":true}), Some(headers), port);
            r.headers_mut().insert(
                "set-cookie",
                format!("ai_pulse_browser_v2={session}; Path=/; HttpOnly; SameSite=Strict")
                    .parse()
                    .unwrap(),
            );
            r
        } else {
            json_response(
                401,
                json!({"ok":false,"requiresAuth":true}),
                Some(headers),
                port,
            )
        };
    }
    if c.snapshot.is_null() {
        c.refresh(false, time);
    }
    let with_cookie = |value| {
        let mut r = json_response(200, value, Some(headers), port);
        cookie(&mut r, cookie_token.as_deref());
        r
    };
    if method == "GET" {
        match path {
            "/api/state" => return with_cookie(public_snapshot(&c.snapshot, local, valid)),
            "/api/widget/compact" => {
                return with_cookie(snapshot::compact(
                    &c.snapshot,
                    &c.config.effective_value(),
                    c.processes.counts(),
                    time,
                ))
            }
            "/api/usage/history" => {
                return with_cookie(
                    c.history.history(
                        q.get("range")
                            .filter(|s| !s.is_empty())
                            .map(String::as_str)
                            .unwrap_or("24h"),
                        time,
                    ),
                )
            }
            "/api/usage/projects" | "/api/usage/summary" => {
                return with_cookie(
                    c.projects
                        .report(q.get("force").is_some_and(|s| s == "1"), time),
                )
            }
            "/api/sessions/messages" => {
                return with_cookie(c.conversation.messages(
                    q.get("id").map(String::as_str).unwrap_or(""),
                    c.snapshot["sessions"].as_array().unwrap(),
                ))
            }
            "/api/pair/pending" => {
                if !local || !valid {
                    return json_response(403, json!({"ok":false}), Some(headers), port);
                }
                let requests: Vec<_> = c
                    .pair_requests
                    .iter()
                    .filter(|r| time < r.expires_at && r.state == "pending")
                    .map(
                        |r| json!({"id":r.id,"device":r.device,"ip":r.ip,"code":r.code,"expiresAt":r.expires_at}),
                    )
                    .collect();
                return with_cookie(json!({"pairRequests":requests}));
            }
            "/api/pair/status" => {
                c.pair_requests.retain(|r| time < r.expires_at);
                let peer_ip = peer_ipv4(&peer)
                    .map(|ip| ip.to_string())
                    .unwrap_or_else(|| peer.clone());
                let id = q.get("id").map(String::as_str).unwrap_or("");
                if let Some(index) = c
                    .pair_requests
                    .iter()
                    .position(|r| token_matches(id, &r.id) && r.ip == peer_ip)
                {
                    if c.pair_requests[index].state == "approved" {
                        let compact = snapshot::compact(
                            &c.snapshot,
                            &c.config.effective_value(),
                            c.processes.counts(),
                            time,
                        );
                        return with_cookie(
                            json!({"state":"approved","token":c.config.value["remoteAuthToken"],
                            "ntfyTopic":c.config.value["ntfyTopic"],"lanBase":compact["lanBase"],"tunnelBase":compact["tunnelBase"]}),
                        );
                    }
                    return with_cookie(json!({"state":c.pair_requests[index].state}));
                }
                return with_cookie(json!({"state":"expired"}));
            }
            "/api/apk" => {
                c.apk_limits
                    .retain(|_, (_, since)| time - *since < APK_RATE_LIMIT_WINDOW_MS);
                if c.apk_limits.len() >= 512 && !c.apk_limits.contains_key(&ip) {
                    return json_response(429, json!({"ok":false}), Some(headers), port);
                }
                let limit = c.apk_limits.entry(ip.clone()).or_insert((0, time));
                if limit.0 >= APK_RATE_LIMIT_MAX {
                    return json_response(
                        429,
                        json!({"ok":false,"error":"Demasiadas descargas de APK. Esperá unos minutos."}),
                        Some(headers),
                        port,
                    );
                }
                limit.0 += 1;
                let apk_path = c.apk_path();
                drop(c);
                let bytes = match apk_path {
                    Some(p) => tokio::task::spawn_blocking(move || {
                        read_apk_file_with_limit(&p, MAX_APK_BYTES)
                    })
                    .await
                    .ok()
                    .flatten(),
                    None => None,
                };
                if let Some(bytes) = bytes {
                    let mut r =
                        response(200, Some("application/vnd.android.package-archive"), bytes);
                    r.headers_mut().insert(
                        "content-disposition",
                        "attachment; filename=\"AI-Pulse.apk\"".parse().unwrap(),
                    );
                    r.headers_mut()
                        .insert("cache-control", "no-cache".parse().unwrap());
                    return r;
                }
                return response(404, Some("text/plain; charset=utf-8"), "APK no disponible");
            }
            "/api/stream" => {
                let receiver = c.events.subscribe();
                let initial = sse("state", &public_snapshot(&c.snapshot, local, valid));
                let stream = tokio_stream::wrappers::BroadcastStream::new(receiver).filter_map(
                    move |msg| async move {
                        msg.ok().map(|(event, value)| {
                            Ok::<_, std::convert::Infallible>(sse(
                                &event,
                                &if event == "state" {
                                    public_snapshot(&value, local, valid)
                                } else {
                                    value
                                },
                            ))
                        })
                    },
                );
                let first = futures_util::stream::once(async move {
                    Ok::<_, std::convert::Infallible>(initial)
                });
                let mut r = response(
                    200,
                    Some("text/event-stream; charset=utf-8"),
                    Body::from_stream(first.chain(stream)),
                );
                r.headers_mut()
                    .insert("cache-control", "no-cache, no-transform".parse().unwrap());
                r.headers_mut()
                    .insert("connection", "keep-alive".parse().unwrap());
                cors(&mut r, headers, port);
                cookie(&mut r, cookie_token.as_deref());
                return r;
            }
            "/manifest.json" => {
                // Nunca incluir el token de UI en un documento HTTP/PWA.
                let start = if remote_valid { token.as_str() } else { "" };
                return with_cookie(
                    json!({"name":"AI Pulse — Claude & Antigravity Remote","short_name":"AI Pulse","description":"Monitor en vivo, widget compacto y respuesta remota para consolas Claude Code y Antigravity (AGY)","start_url":if start.is_empty() {"/?mode=web".into()} else {format!("/?mode=web&token={}",urlencoding::encode(start))},"display":"standalone","background_color":"#070504","theme_color":"#ff6b1a","orientation":"portrait-primary","icons":[{"src":"/icon.svg","sizes":"any","type":"image/svg+xml","purpose":"any maskable"}]}),
                );
            }
            _ => {}
        }
    }
    if method == "POST" {
        // Node sólo parsea el cuerpo en rutas que lo consumen.
        let parses = [
            "/api/pair/request",
            "/api/pair/approve",
            "/api/pair/reject",
            "/api/sessions/reply",
            "/api/tunnel/toggle",
            "/api/hooks/event",
            "/api/remote/report",
            "/api/remote/test",
            "/api/remote/remove",
            "/api/sessions/ack",
            "/api/sessions/focus",
            "/api/hooks/toggle",
            "/api/config",
            "/api/window/control",
        ]
        .contains(&path);
        if path == "/api/remote/test" && c.config.value["devMode"] != true {
            return json_response(
                404,
                json!({"ok":false,"error":"No disponible (devMode desactivado)"}),
                Some(headers),
                port,
            );
        }
        // No mantener el lock mientras un cliente transmite el cuerpo.
        drop(c);
        let mut body = if parses {
            match to_bytes(
                body,
                if hook_ingestion {
                    16 * 1024
                } else {
                    256 * 1024
                },
            )
            .await
            {
                Ok(bytes) => serde_json::from_slice::<Value>(&bytes).unwrap_or_else(|_| json!({})),
                Err(_) => {
                    let mut r = response(
                        413,
                        Some("application/json; charset=utf-8"),
                        json!({"ok":false,"error":"Cuerpo demasiado grande"}).to_string(),
                    );
                    r.headers_mut()
                        .insert("connection", "close".parse().unwrap());
                    return r;
                }
            }
        } else {
            json!({})
        };
        let mut c = state.write().await;
        let result = match path {
            "/api/pair/request" => {
                let time = now();
                let peer_ip = peer_ipv4(&peer)
                    .map(|ip| ip.to_string())
                    .unwrap_or_else(|| peer.clone());
                c.pair_requests.retain(|r| time < r.expires_at);
                c.pair_limits
                    .retain(|_, (_, since)| time - *since < 600_000);
                if c.pair_limits.len() >= 512 && !c.pair_limits.contains_key(&peer_ip) {
                    return json_response(429, json!({"ok":false}), Some(headers), port);
                }
                let limit = c.pair_limits.entry(peer_ip.clone()).or_insert((0, time));
                if limit.0 >= 5 {
                    return json_response(
                        429,
                        json!({"ok":false,"error":"Esperá antes de volver a vincular"}),
                        Some(headers),
                        port,
                    );
                }
                limit.0 += 1;
                let Some(device) = body["device"].as_str() else {
                    return json_response(400, json!({"ok":false}), Some(headers), port);
                };
                if c.pair_requests
                    .iter()
                    .any(|r| r.ip == peer_ip && r.state == "pending")
                {
                    return json_response(
                        429,
                        json!({"ok":false,"error":"Ya hay una solicitud pendiente para este dispositivo"}),
                        Some(headers),
                        port,
                    );
                }
                c.pair_requests
                    .retain(|r| !(r.ip == peer_ip && r.state == "rejected"));
                if c.pair_requests.len() >= 3 {
                    return json_response(
                        429,
                        json!({"ok":false,"error":"Demasiadas solicitudes de vinculación pendientes"}),
                        Some(headers),
                        port,
                    );
                }
                let device = sanitize_pair_device(device);
                use rand::{Rng, RngCore};
                let mut bytes = [0u8; 16];
                let mut rng = rand::rng();
                rng.fill_bytes(&mut bytes);
                let id = hex::encode(bytes);
                let code = format!("{:06}", rng.random_range(100_000..1_000_000u32));
                c.pair_requests.push(PairRequest {
                    id: id.clone(),
                    device: device.clone(),
                    ip: peer_ip,
                    code: code.clone(),
                    expires_at: time + 120_000,
                    state: "pending",
                });
                // El callback existente muestra el toast; no publicar IDs ni credenciales por SSE/ntfy.
                if let Some(cb) = &c.on_alert {
                    cb(
                        &json!({"alertType":"pair_request","title":format!("Un celular pide vincularse: {device}"),
                        "message":"Aceptá o rechazá la solicitud en el panel de la PC.","providerLabel":"AI Pulse"}),
                        &c.config.effective_value(),
                    );
                }
                json!({"ok":true,"id":id,"code":code,"expiresAt":time + 120_000})
            }
            "/api/pair/approve" | "/api/pair/reject" => {
                let id = body["id"].as_str().unwrap_or("");
                let Some(request) = c.pair_requests.iter_mut().find(|r| {
                    token_matches(id, &r.id) && now() < r.expires_at && r.state == "pending"
                }) else {
                    return json_response(404, json!({"ok":false}), Some(headers), port);
                };
                request.state = if path == "/api/pair/approve" {
                    "approved"
                } else {
                    "rejected"
                };
                json!({"ok":true})
            }
            "/api/config" => {
                let prev = c.config.value.clone();
                if let Err(error) = c.config.apply_http(&mut body) {
                    return json_response(
                        400,
                        json!({"ok":false,"error":error}),
                        Some(headers),
                        port,
                    );
                }
                let cfg = c.config.effective_value();
                c.remote.configure(&cfg);
                c.tunnel.configure(&cfg);
                if prev["ntfyTopic"] != c.config.value["ntfyTopic"]
                    || prev["ntfyEnabled"] != c.config.value["ntfyEnabled"]
                {
                    c.remote.connect_ntfy();
                }
                if truthy(&body["sshHosts"]) {
                    c.remote.reset_ssh_backoff();
                    c.remote.poll_ssh(true);
                }
                if let Some(cb) = &c.on_config_change {
                    cb(&c.config.value, &prev);
                }
                c.refresh(true, now());
                json!({"ok":true,"config":c.config.effective_value()})
            }
            "/api/tunnel/toggle" => {
                c.config
                    .update_config(&json!({"tunnelEnabled":truthy(&body["enabled"])}));
                let cfg = c.config.effective_value();
                let status = if truthy(&body["enabled"]) {
                    c.tunnel.start(&cfg)
                } else {
                    c.tunnel.stop(&cfg)
                };
                c.refresh(true, now());
                json!({"ok":true,"tunnel":status})
            }
            "/api/hooks/toggle" => {
                if let Err(error) = c.hooks.set_enabled(
                    body["target"].as_str().unwrap_or(""),
                    truthy(&body["enabled"]),
                ) {
                    return json_response(500, json!({"ok":false,"error":error}), None, port);
                }
                c.hooks_status = c.hooks.status(&c.config.home);
                c.hooks_cached_at = now();
                c.refresh(true, now());
                json!({"ok":true,"hooksStatus":c.hooks_status})
            }
            "/api/hooks/event" => {
                handle_hook(&mut c, &body, !valid);
                json!({"ok":true})
            }
            "/api/remote/report" => {
                let session = c.remote.ingest(&body, "http");
                c.refresh(true, now());
                json!({"ok":true,"session":session})
            }
            "/api/remote/test" => {
                let mut payload = json!({"cwd":"/home/ubuntu/api-backend","tokens":{"input":14200,"cacheRead":185000,"cacheWrite":6400,"output":3150}});
                for (k,default) in [("host","srv-produccion-01"),("provider","claude"),("sessionId","demo-remote-1"),("title","Deploy & Migración API"),("state","waiting_input"),("message","Migración completada en el servidor remoto. ¿Deseas reiniciar el servicio PM2 ahora?")] {payload[k]=fallback(&body[k],json!(default));}
                let session = c.remote.ingest(&payload, "ntfy");
                c.refresh(true, now());
                json!({"ok":true,"session":session})
            }
            "/api/remote/remove" => {
                if truthy(&body["id"]) {
                    c.remote.remove(&body["id"]);
                    c.unread.remove(body["id"].as_str().unwrap_or(""));
                    c.refresh(true, now());
                }
                json!({"ok":true})
            }
            "/api/sessions/ack" => {
                if truthy(&body["all"]) {
                    c.unread.clear();
                } else if let Some(id) = body["id"].as_str() {
                    c.unread.remove(id);
                }
                c.refresh(true, now());
                json!({"ok":true})
            }
            "/api/sessions/focus" => {
                if let Some(id) = body["id"].as_str() {
                    c.unread.remove(id);
                }
                let Some(payload) = session_payload(&c.snapshot, &body) else {
                    return json_response(
                        200,
                        json!({"ok":false,"error":"Sesión no encontrada"}),
                        Some(headers),
                        port,
                    );
                };
                drop(c);
                let result = WindowFocuser.focus(&payload).await;
                c = state.write().await;
                let callback = c.on_window_control.clone();
                drop(c);
                if let Some(cb) = callback {
                    let _ =
                        tokio::task::spawn_blocking(move || cb(&json!({"action":"ensureTopmost"})))
                            .await;
                }
                c = state.write().await;
                c.refresh(true, now());
                result
            }
            "/api/sessions/reply" => {
                if reply_needs_refresh(&c.snapshot, &body) {
                    c.refresh(false, now());
                }
                let Some(payload) = session_payload(&c.snapshot, &body) else {
                    return json_response(
                        200,
                        json!({"ok":false,"error":"Sesión no encontrada"}),
                        Some(headers),
                        port,
                    );
                };
                if let Some(id) = payload["id"].as_str() {
                    c.unread.remove(id);
                }
                drop(c);
                let result = RemoteResponder.reply(&payload).await;
                let st = state.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(450)).await;
                    let mut c = st.write().await;
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        c.refresh(true, now())
                    }));
                });
                result
            }
            "/api/quota/test-reset-alert" => {
                let reset = fallback(
                    &c.snapshot["planQuota"]["lastBonusReset"],
                    fallback(
                        &c.snapshot["planQuota"]["lastReset"],
                        json!({"id":format!("reset:{}",now()),"timestamp":now(),"fromPct":97,"toPct":7,"savedPct":90,"isBonus":true,"label":"🎁 Reseteo Gratis (Bonus)"}),
                    ),
                );
                let alert = c.reset_alert(&reset, now());
                c.refresh(true, now());
                json!({"ok":true,"alert":alert})
            }
            "/api/window/control" => {
                let callback = c.on_window_control.clone();
                // El shell puede persistir posición antes de devolver el modo. No retener
                // el lock del backend mientras el hilo nativo atiende el pedido.
                drop(c);
                if let Some(cb) = callback {
                    tokio::task::spawn_blocking(move || cb(&body))
                        .await
                        .ok()
                        .filter(truthy)
                        .unwrap_or_else(|| json!({"ok":true}))
                } else {
                    json!({"ok":true})
                }
            }
            "/api/admin/handover" => {
                if !valid {
                    return json_response(
                        401,
                        json!({"ok":false,"requiresAuth":true,"error":"Token requerido para handover"}),
                        Some(headers),
                        port,
                    );
                }
                if !local {
                    return json_response(
                        403,
                        json!({"ok":false,"error":"Handover solo permitido desde loopback"}),
                        Some(headers),
                        port,
                    );
                }
                if c.standalone {
                    let st = state.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(120)).await;
                        st.write().await.stop();
                    });
                }
                json!({"ok":true,"standalone":c.standalone})
            }
            "/api/admin/shutdown" => {
                if !valid {
                    return json_response(
                        401,
                        json!({"ok":false,"requiresAuth":true,"error":"Token requerido para shutdown"}),
                        Some(headers),
                        port,
                    );
                }
                if !local {
                    return json_response(
                        403,
                        json!({"ok":false,"error":"Shutdown solo permitido desde loopback"}),
                        Some(headers),
                        port,
                    );
                }
                let callback = c.on_window_control.clone();
                drop(c);
                if let Some(cb) = callback {
                    let _ = tokio::task::spawn_blocking(move || cb(&json!({"action":"shutdown"})))
                        .await;
                }
                state.write().await.stop();
                json!({"ok":true})
            }
            _ => return static_response(path, cookie_token.as_deref()),
        };
        let no_request = [
            "/api/hooks/event",
            "/api/remote/report",
            "/api/remote/test",
            "/api/remote/remove",
            "/api/sessions/ack",
            "/api/sessions/focus",
            "/api/quota/test-reset-alert",
            "/api/hooks/toggle",
        ]
        .contains(&path);
        return json_response(
            200,
            result,
            if no_request { None } else { Some(headers) },
            port,
        );
    }
    static_response(path, cookie_token.as_deref())
}

fn sse(event: &str, value: &Value) -> String {
    format!(
        "event: {event}\ndata: {}\n\n",
        crate::js::stringify(value.clone())
    )
}
fn static_response(path: &str, token: Option<&str>) -> Response<Body> {
    let rel = if path == "/" {
        "index.html"
    } else {
        path.trim_start_matches(['/', '\\'])
    };
    if rel.as_bytes().get(1) == Some(&b':') && rel.as_bytes()[0].is_ascii_alphabetic() {
        return response(403, None, "Forbidden");
    }
    // WHATWG URL resuelve segmentos '..' antes de buscar el archivo. Los backslashes
    // también son separadores en Windows; nunca salen de la raíz embebida.
    let mut segments = vec![];
    for seg in rel.split(['/', '\\']) {
        match seg {
            ".." => {
                if segments.pop().is_none() {
                    return response(403, None, "Forbidden");
                }
            }
            "." => {}
            _ => segments.push(seg),
        }
    }
    let normalized = segments.join("/");
    let base = segments.last().copied().unwrap_or("").to_lowercase();
    if rel.split(['/', '\\']).any(|s| s.starts_with('.'))
        || (base.starts_with("config") && base.ends_with(".json"))
        || base.ends_with(".apk")
    {
        return response(404, None, "Not found");
    }
    let asset_name = Assets::iter().find(|name| name.eq_ignore_ascii_case(&normalized));
    if let Some(file) = asset_name.and_then(|name| Assets::get(&name)) {
        let ext = base.rsplit('.').next().unwrap_or("");
        let mime = match ext {
            "html" => "text/html; charset=utf-8",
            "css" => "text/css; charset=utf-8",
            "js" => "application/javascript; charset=utf-8",
            "json" => "application/json; charset=utf-8",
            "svg" => "image/svg+xml",
            _ => "application/octet-stream",
        };
        let mut r = response(200, Some(mime), file.data.into_owned());
        if ["html", "css", "js"].contains(&ext) {
            r.headers_mut().insert(
                "cache-control",
                "no-cache, must-revalidate".parse().unwrap(),
            );
        }
        cookie(&mut r, token);
        r
    } else {
        response(404, None, "Not found")
    }
}
fn handle_hook(c: &mut Core, body: &Value, unverified: bool) {
    let provider = fallback(&body["provider"], json!("claude"));
    let p = &body["payload"];
    let hint = fallback(
        &body["eventHint"],
        fallback(&p["hook_event_name"], json!("")),
    );
    if provider == "claude" || truthy(&p["session_id"]) {
        let id = p["session_id"].as_str().unwrap_or("");
        let msg = fallback(
            &p["last_assistant_message"],
            fallback(&p["message"], json!("")),
        );
        let state = if (hint == "Notification" || p["hook_event_name"] == "Notification")
            && p["notification_type"] == "permission_prompt"
        {
            "waiting_approval"
        } else {
            "waiting_input"
        };
        if !id.is_empty() {
            let overrides = c.hook_overrides.as_object_mut().unwrap();
            if !overrides.contains_key(id) && overrides.len() >= 200 {
                if let Some(oldest) = overrides
                    .iter()
                    .min_by_key(|(_, v)| v["timestamp"].as_i64().unwrap_or(0))
                    .map(|(k, _)| k.clone())
                {
                    overrides.remove(&oldest);
                }
            }
            c.hook_overrides[id] = json!({"unverified":unverified,"state":state,"message":text(&msg).chars().take(240).collect::<String>(),"timestamp":now()});
        }
        c.refresh(true, now());
        if let Some(s) = c.snapshot["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["sessionId"] == id || s["id"] == format!("claude:{id}"))
            .cloned()
        {
            let mut s = s;
            if unverified {
                s["unverifiedHook"] = json!(true);
            }
            c.alert(&s, state, &msg, now());
        }
    } else if provider == "agy" || truthy(&p["conversationId"]) {
        c.refresh(true, now());
        let id = p["conversationId"].as_str().unwrap_or("");
        if let Some(s) = c.snapshot["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["sessionId"] == id || s["id"] == format!("agy:{id}"))
            .cloned()
        {
            let msg = if truthy(&p["lastUserInput"]) {
                json!(format!("Finalizó: {}", text(&p["lastUserInput"])))
            } else {
                json!("")
            };
            let mut s = s;
            if unverified {
                s["unverifiedHook"] = json!(true);
            }
            c.alert(&s, "waiting_input", &msg, now());
        }
    }
}
fn remote_command_payload(snapshot: &Value, cmd: &Value) -> Option<Value> {
    if !truthy(&cmd["text"]) && !truthy(&cmd["quickAction"]) {
        return None;
    }
    let id = crate::services::runtime::field(&cmd["sessionId"]);
    let mut target = snapshot["sessions"]
        .as_array()?
        .iter()
        .find(|s| {
            truthy(&s["isOpen"])
                && (s["id"].as_str() == Some(id.as_str())
                    || s["sessionId"].as_str() == Some(id.as_str()))
        })?
        .clone();
    target["text"] = cmd["text"].clone();
    target["quickAction"] = cmd["quickAction"].clone();
    Some(target)
}

fn reply_needs_refresh(snap: &Value, body: &Value) -> bool {
    reply_target(snap, body)
        .is_none_or(|target| !truthy(&target["pid"]) && target["isOpen"] != false)
}
fn reply_target(snap: &Value, body: &Value) -> Option<Value> {
    let raw = text(&fallback(
        &body["sessionId"],
        fallback(&body["id"], json!("")),
    ));
    let re = regex::Regex::new(r"(?i)^(claude|agy|claude-app):").unwrap();
    let raw = re.replace(&raw, "");
    let sessions = snap["sessions"].as_array()?;
    sessions
        .iter()
        .find(|s| {
            ["id", "sessionId"]
                .iter()
                .any(|k| body.get(k).is_some_and(|id| s.get(k) == Some(id)))
                || body
                    .get("sessionId")
                    .is_some_and(|id| s.get("id") == Some(id))
                || (!raw.is_empty() && s["sessionId"] == raw.as_ref())
        })
        .cloned()
}

fn session_payload(snap: &Value, body: &Value) -> Option<Value> {
    let mut target = reply_target(snap, body)?;
    for k in ["text", "quickAction"] {
        target[k] = fallback(&body[k], json!(""));
    }
    if truthy(&target["parentConversationId"]) {
        target["sessionId"] = target["parentConversationId"].clone();
    }
    Some(target)
}
#[cfg(test)]
fn reply_payload(snap: &Value, body: &Value) -> Value {
    session_payload(snap, body).unwrap_or(Value::Null)
}

fn token_matches(token: &str, expected: &str) -> bool {
    !token.is_empty()
        && !expected.is_empty()
        && bool::from(token.as_bytes().ct_eq(expected.as_bytes()))
}
// Las lecturas públicas conservan telemetría, pero no secretos de configuración
// ni URLs que permitan controlar el proceso elevado. También se aplica a SSE.
fn public_snapshot(snap: &Value, local: bool, valid: bool) -> Value {
    let mut value = sanitize(snap, local && valid);
    if !valid {
        if let Some(cfg) = value["config"].as_object_mut() {
            cfg.remove("ntfyTopic");
        }
        if let Some(setup) = value["remoteSetup"].as_object_mut() {
            for v in setup.values_mut() {
                if v.is_string() {
                    *v = json!("");
                }
            }
        }
    }
    value
}

async fn execute_remote_command(state: AppState, target: Value) {
    RemoteResponder.reply(&target).await;
    state
        .write()
        .await
        .unread
        .remove(target["id"].as_str().unwrap_or(""));
    tokio::time::sleep(Duration::from_millis(500)).await;
    let mut c = state.write().await;
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| c.refresh(true, now())));
}

fn polling_tick(c: &mut Core, state: &AppState, time: i64) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        for cmd in c.remote.take_commands() {
            if let Some(target) = remote_command_payload(&c.snapshot, &cmd) {
                let state = state.clone();
                tokio::spawn(execute_remote_command(state, target));
            }
        }
        let changed = c.service_events(time);
        if changed || time - c.last_poll >= c.poll_interval() - 100 {
            c.refresh(changed, time);
        }
    }))
    .is_ok()
}

pub struct RunningServer {
    pub port: u16,
    pub already_running: bool,
    pub state: AppState,
    shutdown: watch::Sender<bool>,
}
impl RunningServer {
    pub async fn wait(&self) {
        let mut rx = self.shutdown.subscribe();
        if *rx.borrow() {
            return;
        }
        let _ = rx.changed().await;
    }
}
pub const HANDOVER_RETRY_INTERVAL: Duration = Duration::from_millis(500);
pub const HANDOVER_RETRY_TIMEOUT: Duration = Duration::from_secs(20);

pub fn handover_allowed(debug: bool, no_handover: Option<&str>) -> bool {
    !debug && no_handover != Some("1")
}

async fn send_handover(port: u16, token: &str, verify: impl FnOnce(u16, u16) -> bool) {
    use tokio::io::AsyncWriteExt;
    // Primero conectar sin credenciales y verificar ambos extremos antes de enviar.
    let _ = tokio::time::timeout(Duration::from_secs(1), async {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await?;
        let client_port = stream.local_addr()?.port();
        if verify(port, client_port) && !token.contains(['\r', '\n']) {
            stream.write_all(format!("POST /api/admin/handover HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await?;
        }
        Ok::<_, std::io::Error>(())
    }).await;
}

pub async fn request_handover_and_retry_bind(
    host: &str,
    port: u16,
    token: &str,
    interval: Duration,
    timeout: Duration,
) -> Option<tokio::net::TcpListener> {
    send_handover(port, token, |port, client| {
        crate::security::trusted_listener(port, client).unwrap_or(false)
    })
    .await;
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        tokio::time::sleep(interval).await;
        if let Ok(listener) = tokio::net::TcpListener::bind((host, port)).await {
            return Some(listener);
        }
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
    }
}

pub async fn start(mut core: Core) -> anyhow::Result<RunningServer> {
    let port = core.config.port()?;
    // Sólo en debug: en release el reemplazo final usa justamente el 19876.
    anyhow::ensure!(
        !cfg!(debug_assertions) || port != 19876,
        "El puerto del widget en uso está reservado; definí AIPULSE_PORT=19877"
    );
    let host = core.config.value["bindHost"]
        .as_str()
        .unwrap_or("127.0.0.1")
        .to_owned();
    let listener = match tokio::net::TcpListener::bind((host.as_str(), port)).await {
        Ok(l) => Some(l),
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            if handover_allowed(
                cfg!(debug_assertions),
                crate::security::aipulse_env("AIPULSE_NO_HANDOVER")
                    .as_ref()
                    .and_then(|v| v.to_str()),
            ) {
                request_handover_and_retry_bind(
                    &host,
                    port,
                    core.config.value["remoteAuthToken"].as_str().unwrap_or(""),
                    HANDOVER_RETRY_INTERVAL,
                    HANDOVER_RETRY_TIMEOUT,
                )
                .await
            } else {
                None
            }
        }
        Err(e) => return Err(e.into()),
    };
    let actual_port = listener
        .as_ref()
        .and_then(|l| l.local_addr().ok())
        .map(|a| a.port())
        .unwrap_or(port);
    core.config.set_runtime_port(actual_port);
    let shutdown = core.shutdown.clone();
    let state = Arc::new(RwLock::new(core));
    if let Some(listener) = listener {
        {
            let mut c = state.write().await;
            c.processes.start();
            c.refresh(false, now());
            c.remote.start();
            if truthy(&c.config.value["tunnelEnabled"]) {
                let cfg = c.config.effective_value();
                c.tunnel.start(&cfg);
            }
        }
        let app = router(state.clone());
        let mut rx = shutdown.subscribe();
        tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(async move {
                let _ = rx.changed().await;
            })
            .await;
        });
        let st = state.clone();
        let mut rx = shutdown.subscribe();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_millis(250));
            interval.tick().await;
            loop {
                tokio::select! {_=rx.changed()=>break,_=interval.tick()=>{
                    let mut c=st.write().await;
                    polling_tick(&mut c, &st, now());
                }}
            }
        });
        Ok(RunningServer {
            port: actual_port,
            already_running: false,
            state,
            shutdown,
        })
    } else {
        Ok(RunningServer {
            port: actual_port,
            already_running: true,
            state,
            shutdown,
        })
    }
}
