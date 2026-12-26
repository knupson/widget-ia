use crate::services::runtime::js_number as number;
use crate::{
    config::{text, truthy},
    services::runtime,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use futures_util::StreamExt;
use hmac::{Hmac, Mac};
use parking_lot::Mutex;
use serde_json::{json, Value};
use sha2::Sha256;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::task::JoinHandle;

const SKEW: i64 = 120000;
#[derive(Default)]
struct Backoff {
    failures: u32,
    next: i64,
    inflight: bool,
}
#[derive(Default)]
struct Inner {
    sessions: Vec<Value>,
    connected: bool,
    replay: HashMap<String, i64>,
    backoff: HashMap<String, Backoff>,
    events: Vec<(Value, Value)>,
    commands: Vec<Value>,
    updates: Vec<(String, Value, bool)>,
    addresses: Vec<Value>,
    addresses_at: i64,
    addresses_inflight: bool,
}
#[derive(Default)]
pub struct RemoteManager {
    inner: Arc<Mutex<Inner>>,
    config: Arc<Mutex<Value>>,
    ntfy: Option<JoinHandle<()>>,
    ssh: Option<JoinHandle<()>>,
    polls: Vec<JoinHandle<()>>,
}
fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
fn string(v: &Value) -> String {
    if v.is_null() {
        String::new()
    } else {
        runtime::js_string(v)
    }
}
fn clean(v: &Value, max: usize) -> String {
    // JS slice cuenta unidades UTF-16; from_utf16_lossy mantiene JSON válido en el borde de un par.
    let s = string(v)
        .chars()
        .map(|c| {
            if c <= '\u{1f}' || c == '\u{7f}' {
                ' '
            } else {
                c
            }
        })
        .collect::<String>();
    runtime::utf16_slice(s.trim(), max)
}
fn pick(values: &[&Value]) -> Value {
    values
        .iter()
        .find(|v| truthy(v))
        .map(|v| (*v).clone())
        .unwrap_or(Value::Null)
}
fn count(v: &Value) -> f64 {
    number(v)
        .filter(|n| n.is_finite() && *n > 0.)
        .unwrap_or(0.)
        .min(1e12)
}
fn num(n: f64) -> Value {
    if n.is_finite() && n.fract() == 0. && n.abs() < 9e15 {
        json!(n as i64)
    } else {
        json!(n)
    }
}
fn topic_valid(s: &str) -> bool {
    (8..=64).contains(&s.len())
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}
pub fn canonical(cmd: &Value) -> String {
    format!(
        "v1|{}|{}|{}|{}|{}",
        string(&cmd["type"]),
        STANDARD.encode(string(&cmd["sessionId"])),
        STANDARD.encode(string(&cmd["text"])),
        STANDARD.encode(string(&cmd["quickAction"])),
        runtime::js_string(&cmd["ts"])
    )
}
fn verify(inner: &mut Inner, config: &Value, cmd: &Value, time: i64) -> bool {
    let key = runtime::field(&config["remoteAuthToken"]);
    let Some(ts) = cmd["ts"]
        .as_f64()
        .filter(|t| t.fract() == 0. && t.abs() <= 9007199254740991.)
        .map(|t| t as i64)
    else {
        return false;
    };
    if key.is_empty()
        || cmd["type"] != "remote_reply"
        || !truthy(&cmd["sessionId"])
        || (time as i128 - ts as i128).abs() > SKEW as i128
    {
        return false;
    }
    let Some(sig) = cmd["sig"]
        .as_str()
        .filter(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit()))
    else {
        return false;
    };
    let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes()).unwrap();
    mac.update(canonical(cmd).as_bytes());
    if mac.verify_slice(&hex::decode(sig).unwrap()).is_err() {
        return false;
    }
    inner.replay.retain(|_, expires| *expires >= time);
    let sig = sig.to_lowercase();
    if inner.replay.contains_key(&sig) {
        return false;
    }
    inner.replay.insert(sig, ts + SKEW);
    true
}
fn ingest(inner: &mut Inner, p: &Value, transport: &str, time: i64) -> Value {
    if !p.is_object() && !p.is_array() {
        return Value::Null;
    }
    let host = clean(&pick(&[&p["host"], &p["hostname"], &json!("remoto")]), 64);
    let host = if host.is_empty() {
        "remoto".into()
    } else {
        host
    };
    let provider = clean(&pick(&[&p["provider"], &json!("claude")]), 16).to_lowercase();
    let id = clean(
        &pick(&[&p["sessionId"], &p["id"], &p["project"], &json!("default")]),
        128,
    );
    let id = if id.is_empty() { "default".into() } else { id };
    let full = format!("remote:{host}:{provider}:{id}");
    let existing = inner
        .sessions
        .iter()
        .find(|s| s["id"] == full)
        .cloned()
        .unwrap_or(Value::Null);
    let state = pick(&[&p["state"], &json!("waiting_input")]);
    let state = if p["event"] == "Stop" || p["event"] == "SubagentStop" || state == "idle" {
        "waiting_input"
    } else if p["event"] == "Notification"
        || p["notificationType"] == "permission_prompt"
        || state == "permission"
    {
        "waiting_approval"
    } else if ["PreToolUse", "PostToolUse", "PreInvocation"]
        .iter()
        .any(|e| p["event"] == *e)
        || state == "running"
        || state == "working"
    {
        "running"
    } else if state == "closed" {
        "closed"
    } else {
        "waiting_input"
    };
    let workspace = clean(
        &pick(&[&p["cwd"], &p["workspace"], &existing["workspace"]]),
        260,
    );
    let project = pick(&[
        &json!(clean(&p["projectName"], 80)),
        &json!(workspace
            .split(['\\', '/'])
            .filter(|s| !s.is_empty())
            .next_back()
            .unwrap_or("")),
        &existing["projectName"],
        &json!(host),
    ]);
    let title = pick(&[
        &json!(clean(&pick(&[&p["title"], &p["name"]]), 120)),
        &existing["title"],
        &json!(format!("{} @ {host}", provider.to_uppercase())),
    ]);
    let mut tokens = json!({});
    let mut values = vec![];
    for (k, alias) in [
        ("input", "inputTokens"),
        ("cacheRead", "cacheReadTokens"),
        ("cacheWrite", "cacheWriteTokens"),
        ("output", "outputTokens"),
    ] {
        let n = count(&pick(&[&p["tokens"][k], &p[alias], &existing["tokens"][k]]));
        tokens[k] = num(n);
        values.push(n);
    }
    tokens["total"] = num(count(&pick(&[
        &p["tokens"]["total"],
        &p["totalTokens"],
        &num(values.iter().sum()),
    ])));
    tokens["effective"] =
        num((values[0] + values[1] * 0.1 + values[2] * 2. + values[3] * 5.).round());
    tokens["turns"] = num(number(&pick(&[
        &p["turns"],
        &if existing.is_null() {
            json!(1)
        } else {
            existing["turns"].clone()
        },
    ]))
    .unwrap_or(f64::NAN));
    let turns = number(&pick(&[
        &p["turns"],
        &if existing.is_null() {
            json!(1)
        } else {
            num(number(&existing["turns"]).unwrap_or(0.) + 1.)
        },
    ]))
    .unwrap_or(f64::NAN);
    let updated = number(&p["updatedAt"])
        .filter(|n| *n != 0.)
        .unwrap_or(time as f64)
        .min(time as f64);
    let session = json!({"id":full,"sessionId":id,"provider":if provider=="agy"{"agy"}else{"claude"},
        "providerLabel":format!("{} Remoto ({host})",if provider=="agy"{"AGY"}else{"Claude"}),"surface":"remote","transport":transport,"remoteHost":host,
        "isOpen":state!="closed","isRemote":true,"isSubagent":false,"state":state,"title":title,"projectName":project,"workspace":workspace,
        "updatedAt":num(updated),"lastSeen":time,"turns":num(turns),"lastMessage":clean(&pick(&[&p["message"],&p["lastMessage"],&p["last_assistant_message"],&existing["lastMessage"]]),260),"currentAction":clean(&p["currentAction"],120),"tokens":tokens});
    if existing.is_null() && inner.sessions.len() >= 200 {
        if let Some(index) = inner
            .sessions
            .iter()
            .enumerate()
            .min_by_key(|(_, s)| s["lastSeen"].as_i64().unwrap_or(0))
            .map(|(i, _)| i)
        {
            inner.sessions.remove(index);
        }
    }
    if let Some(s) = inner.sessions.iter_mut().find(|s| s["id"] == full) {
        *s = session.clone();
    } else {
        inner.sessions.push(session.clone());
    }
    inner.events.push((session.clone(), existing));
    session
}
pub fn resolve_ssh_key(raw: &Value, home: &Path) -> Result<PathBuf, String> {
    let raw = string(raw);
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(PathBuf::new());
    }
    let raw = raw.strip_prefix(['\'', '"']).unwrap_or(raw);
    let raw = raw.strip_suffix(['\'', '"']).unwrap_or(raw);
    if raw.chars().any(|c| c <= '\u{1f}' || c == '\u{7f}') {
        return Err("Ruta de clave SSH con caracteres de control".into());
    }
    if raw.starts_with('-') {
        return Err("Ruta de clave SSH inválida".into());
    }
    let path = if raw.starts_with("~/") || raw.starts_with("~\\") {
        home.join(&raw[2..])
    } else {
        PathBuf::from(raw)
    };
    let path = std::path::absolute(path).map_err(|e| e.to_string())?;
    match std::fs::metadata(&path) {
        Ok(m) if m.is_file() => Ok(path),
        Ok(_) => Err("La ruta de la clave SSH no es un archivo".into()),
        Err(_) => Err("La clave SSH no existe en la ruta indicada".into()),
    }
}
impl RemoteManager {
    pub fn configure(&self, config: &Value) {
        *self.config.lock() = config.clone();
    }
    pub fn sessions(&self) -> Vec<Value> {
        self.sessions_at(now())
    }
    pub fn sessions_at(&self, time: i64) -> Vec<Value> {
        let mut inner = self.inner.lock();
        inner
            .sessions
            .retain(|s| time - s["lastSeen"].as_i64().unwrap_or(0) <= 300000);
        let mut list = inner.sessions.clone();
        list.sort_by(|a, b| {
            number(&b["updatedAt"])
                .partial_cmp(&number(&a["updatedAt"]))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        list
    }
    pub fn ingest(&mut self, p: &Value, transport: &str) -> Value {
        self.ingest_at(p, transport, now())
    }
    pub fn ingest_at(&self, p: &Value, transport: &str, time: i64) -> Value {
        ingest(&mut self.inner.lock(), p, transport, time)
    }
    pub fn remove(&mut self, id: &Value) {
        self.inner.lock().sessions.retain(|s| s["id"] != *id);
    }
    pub fn ntfy_connected(&self) -> bool {
        self.inner.lock().connected
    }
    pub fn take_events(&self) -> Vec<(Value, Value)> {
        std::mem::take(&mut self.inner.lock().events)
    }
    pub fn take_commands(&self) -> Vec<Value> {
        std::mem::take(&mut self.inner.lock().commands)
    }
    pub fn take_updates(&self) -> Vec<(String, Value, bool)> {
        std::mem::take(&mut self.inner.lock().updates)
    }
    pub fn snippets(&self, config: &Value) -> Value {
        let ips = self.addresses();
        let raw = string(&config["ntfyTopic"]);
        let topic = if topic_valid(&raw) {
            raw.as_str()
        } else {
            "TU_TOPICO_NTFY"
        };
        let ip = ips
            .first()
            .and_then(|i| i["address"].as_str())
            .unwrap_or("TU_IP_LOCAL");
        let mut result: Value = crate::js::from_str(include_str!("remote_snippets.json")).unwrap();
        for v in result.as_object_mut().unwrap().values_mut() {
            if let Some(s) = v.as_str() {
                *v = json!(s
                    .replace("AIPULSETOPIC", topic)
                    .replace("AIPULSEIP", ip)
                    .replace("AIPULSEPORT", &text(&config["port"])));
            }
        }
        result["localIps"] = json!(ips);
        result
    }
    pub(crate) fn addresses(&self) -> Vec<Value> {
        self.addresses_with(now(), || {
            #[cfg(not(test))]
            {
                system_addresses()
            }
            #[cfg(test)]
            {
                vec![]
            }
        })
    }
    pub fn is_own_ip(&self, peer_ip: std::net::Ipv4Addr) -> bool {
        let list = if cfg!(test) {
            self.inner.lock().addresses.clone()
        } else {
            system_addresses()
        };
        list.iter()
            .filter_map(|v| v["address"].as_str())
            .filter_map(|s| s.parse::<std::net::Ipv4Addr>().ok())
            .any(|ip| ip == peer_ip)
    }
    #[cfg(test)]
    pub fn set_addresses(&self, addresses: Vec<Value>) {
        let mut inner = self.inner.lock();
        inner.addresses = prioritize_addresses(addresses);
        inner.addresses_at = now().max(1);
    }
    pub(crate) fn addresses_with<F>(&self, time: i64, fetch: F) -> Vec<Value>
    where
        F: FnOnce() -> Vec<Value> + Send + 'static,
    {
        let time = time.max(1);
        let mut inner = self.inner.lock();
        if inner.addresses_at > 0 && time - inner.addresses_at < 60000 {
            return inner.addresses.clone();
        }
        if inner.addresses_inflight {
            return inner.addresses.clone();
        }
        if inner.addresses_at == 0 {
            inner.addresses_inflight = true;
            drop(inner);
            let list = prioritize_addresses(fetch());
            let mut inner = self.inner.lock();
            inner.addresses = list.clone();
            inner.addresses_at = time;
            inner.addresses_inflight = false;
            return list;
        }
        inner.addresses_inflight = true;
        let cached = inner.addresses.clone();
        drop(inner);
        let state = self.inner.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn_blocking(move || {
                let list = prioritize_addresses(fetch());
                let mut inner = state.lock();
                inner.addresses = list;
                inner.addresses_at = now().max(time);
                inner.addresses_inflight = false;
            });
            cached
        } else {
            let list = prioritize_addresses(fetch());
            let mut inner = state.lock();
            inner.addresses = list.clone();
            inner.addresses_at = time;
            inner.addresses_inflight = false;
            list
        }
    }
    pub fn connect_ntfy(&mut self) {
        if let Some(t) = self.ntfy.take() {
            t.abort();
        }
        self.inner.lock().connected = false;
        if runtime::sandbox() {
            return;
        }
        let config = self.config.lock().clone();
        let topic = string(&config["ntfyTopic"]).trim().to_owned();
        if config["ntfyEnabled"] == false || !topic_valid(&topic) {
            return;
        }
        let inner = self.inner.clone();
        let config = self.config.clone();
        self.ntfy = Some(tokio::spawn(async move {
            let client = reqwest::Client::new();
            loop {
                let mut delay = 8000;
                let response = tokio::time::timeout(
                    Duration::from_millis(95000),
                    client
                        .get(format!("https://ntfy.sh/{topic}/json"))
                        .header("Accept", "application/x-ndjson")
                        .send(),
                )
                .await;
                if let Ok(Ok(res)) = response {
                    if res.status() == 200 {
                        {
                            let mut i = inner.lock();
                            i.connected = true;
                            i.addresses_at = 0;
                        }
                        let mut stream = res.bytes_stream();
                        let mut buffer = Vec::new();
                        loop {
                            match tokio::time::timeout(Duration::from_millis(95000), stream.next())
                                .await
                            {
                                Ok(Some(Ok(chunk))) => {
                                    buffer.extend(chunk);
                                    while let Some(end) = buffer.iter().position(|c| *c == b'\n') {
                                        let line = buffer.drain(..=end).collect::<Vec<_>>();
                                        if let Ok(evt) = crate::js::from_slice::<Value>(&line) {
                                            process_ntfy(
                                                &mut inner.lock(),
                                                &config.lock(),
                                                &evt,
                                                now(),
                                            );
                                        }
                                    }
                                }
                                Err(_) => {
                                    delay = 2000;
                                    break;
                                }
                                _ => break,
                            }
                        }
                    }
                }
                inner.lock().connected = false;
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }
        }));
    }
    pub fn start(&mut self) {
        self.connect_ntfy();
        if runtime::sandbox() || self.ssh.is_some() {
            return;
        }
        let inner = self.inner.clone();
        let config = self.config.clone();
        self.ssh = Some(tokio::spawn(async move {
            let started = tokio::time::Instant::now();
            let mut interval = tokio::time::interval_at(
                started + Duration::from_secs(20),
                Duration::from_secs(20),
            );
            let mut jobs = tokio::task::JoinSet::new();
            tokio::time::sleep_until(started + Duration::from_secs(3)).await;
            jobs.spawn(poll_hosts(inner.clone(), config.clone(), false));
            loop {
                tokio::select! {
                    _=interval.tick()=>{jobs.spawn(poll_hosts(inner.clone(),config.clone(),false));},
                    _=jobs.join_next(),if !jobs.is_empty()=>{},
                }
            }
        }));
    }

    pub fn poll_ssh(&mut self, force: bool) {
        if runtime::sandbox() {
            return;
        }
        let inner = self.inner.clone();
        let config = self.config.clone();
        self.polls.retain(|t| !t.is_finished());
        self.polls.push(tokio::spawn(async move {
            poll_hosts(inner, config, force).await;
        }));
    }
    pub fn reset_ssh_backoff(&mut self) {
        self.inner.lock().backoff.clear();
    }
    pub fn send_alert(&self, alert: &Value, url: &str) {
        if runtime::sandbox() {
            return;
        }
        let cfg = self.config.lock().clone();
        if let Some((topic, headers, body)) = outbound_push(&cfg, alert, url) {
            tokio::spawn(async move {
                let mut req = reqwest::Client::new().post(format!("https://ntfy.sh/{topic}"));
                for (k, v) in headers {
                    req = req.header(k, v);
                }
                let _ = req.body(body).send().await;
            });
        }
    }
    pub fn stop(&mut self) {
        if let Some(t) = self.ntfy.take() {
            t.abort();
        }
        if let Some(t) = self.ssh.take() {
            t.abort();
        }
        for t in self.polls.drain(..) {
            t.abort();
        }
        let mut inner = self.inner.lock();
        inner.connected = false;
        for state in inner.backoff.values_mut() {
            state.inflight = false;
        }
    }
}
impl Drop for RemoteManager {
    fn drop(&mut self) {
        self.stop();
    }
}
fn process_ntfy(inner: &mut Inner, config: &Value, evt: &Value, time: i64) {
    if evt["event"] != "message" || !truthy(&evt["message"]) {
        return;
    }
    if evt["title"] == "AI Pulse 4G Listo"
        || evt["tags"]
            .as_array()
            .is_some_and(|a| a.contains(&json!("ai_pulse_outbound")))
    {
        return;
    }
    let p=crate::js::from_str::<Value>(evt["message"].as_str().unwrap_or("")).unwrap_or_else(|_|json!({"host":pick(&[&evt["title"],&json!("CLI Remoto")]),"state":"waiting_input","message":evt["message"]}));
    if truthy(&p["__fromAiPulseServer"]) {
        return;
    }
    if p["type"] == "remote_reply" {
        if verify(inner, config, &p, time) {
            inner.commands.push(p);
        }
        return;
    }
    ingest(inner, &p, "ntfy", time);
}
pub fn prioritize_addresses(list: Vec<Value>) -> Vec<Value> {
    let mut result = vec![];
    for mut addr in list {
        let ip = addr["address"].as_str().unwrap_or("");
        if ip.starts_with("169.254.") {
            continue;
        }
        let name = addr["interface"].as_str().unwrap_or("").to_lowercase();
        let virtual_ = [
            "vethernet",
            "wsl",
            "docker",
            "hyper-v",
            "virtual",
            "vbox",
            "vmware",
        ]
        .iter()
        .any(|n| name.contains(n));
        addr["priority"] = json!(if virtual_ {
            3
        } else if ip.starts_with("192.168.") {
            0
        } else if ip.starts_with("10.") {
            1
        } else {
            2
        });
        result.push(addr);
    }
    result.sort_by_key(|a| a["priority"].as_i64().unwrap_or(0));
    result
}
pub fn system_addresses() -> Vec<Value> {
    #[cfg(windows)]
    {
        prioritize_addresses(win_net::local_ipv4_addresses())
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}
#[cfg(windows)]
mod win_net {
    use serde_json::{json, Value};
    use std::{ffi::c_void, net::Ipv4Addr};

    const AF_INET: u32 = 2;
    const GAA_FLAG_SKIP_ANYCAST: u32 = 0x0002;
    const GAA_FLAG_SKIP_MULTICAST: u32 = 0x0004;
    const GAA_FLAG_SKIP_DNS_SERVER: u32 = 0x0008;
    const ERROR_BUFFER_OVERFLOW: u32 = 111;
    const ERROR_SUCCESS: u32 = 0;
    const IF_OPER_STATUS_UP: i32 = 1;
    const IF_TYPE_SOFTWARE_LOOPBACK: u32 = 24;

    #[repr(C)]
    struct SockAddrIn {
        sin_family: u16,
        sin_port: u16,
        sin_addr: [u8; 4],
        sin_zero: [u8; 8],
    }

    #[repr(C)]
    struct SocketAddress {
        lp_sockaddr: *const SockAddrIn,
        i_sockaddr_length: i32,
    }

    #[repr(C)]
    struct IpAdapterUnicastAddress {
        alignment: u64,
        next: *const IpAdapterUnicastAddress,
        address: SocketAddress,
    }

    #[repr(C)]
    struct IpAdapterAddresses {
        alignment: u64,
        next: *const IpAdapterAddresses,
        adapter_name: *const i8,
        first_unicast_address: *const IpAdapterUnicastAddress,
        first_anycast_address: *const c_void,
        first_multicast_address: *const c_void,
        first_dns_server_address: *const c_void,
        dns_suffix: *const u16,
        description: *const u16,
        friendly_name: *const u16,
        physical_address: [u8; 8],
        physical_address_length: u32,
        flags: u32,
        mtu: u32,
        if_type: u32,
        oper_status: i32,
    }

    #[link(name = "iphlpapi")]
    extern "system" {
        fn GetAdaptersAddresses(
            family: u32,
            flags: u32,
            reserved: *mut c_void,
            adapter_addresses: *mut IpAdapterAddresses,
            size_pointer: *mut u32,
        ) -> u32;
    }

    unsafe fn wide_to_string(ptr: *const u16) -> String {
        if ptr.is_null() {
            return String::new();
        }
        let mut len = 0usize;
        while *ptr.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
    }

    pub fn local_ipv4_addresses() -> Vec<Value> {
        unsafe {
            let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
            let mut size: u32 = 16 * 1024;
            let mut buf: Vec<u64> = Vec::new();
            for _ in 0..3 {
                let words = (size as usize).div_ceil(8);
                buf.resize(words, 0);
                let ret = GetAdaptersAddresses(
                    AF_INET,
                    flags,
                    std::ptr::null_mut(),
                    buf.as_mut_ptr().cast::<IpAdapterAddresses>(),
                    &mut size,
                );
                if ret == ERROR_SUCCESS {
                    let mut out = Vec::new();
                    let mut curr = buf.as_ptr().cast::<IpAdapterAddresses>();
                    while !curr.is_null() {
                        let adapter = &*curr;
                        if adapter.oper_status == IF_OPER_STATUS_UP
                            && adapter.if_type != IF_TYPE_SOFTWARE_LOOPBACK
                        {
                            let name = wide_to_string(adapter.friendly_name);
                            let mut uni = adapter.first_unicast_address;
                            while !uni.is_null() {
                                let u = &*uni;
                                let sa = u.address.lp_sockaddr;
                                if !sa.is_null()
                                    && u.address.i_sockaddr_length
                                        >= std::mem::size_of::<SockAddrIn>() as i32
                                    && (*sa).sin_family == AF_INET as u16
                                {
                                    let ip = Ipv4Addr::from((*sa).sin_addr);
                                    if !ip.is_loopback() && !ip.is_unspecified() {
                                        out.push(json!({
                                            "interface": name,
                                            "address": ip.to_string(),
                                        }));
                                    }
                                }
                                uni = u.next;
                            }
                        }
                        curr = adapter.next;
                    }
                    return out;
                }
                if ret != ERROR_BUFFER_OVERFLOW {
                    break;
                }
            }
            Vec::new()
        }
    }
}
fn outbound_push(
    cfg: &Value,
    a: &Value,
    url: &str,
) -> Option<(String, Vec<(&'static str, String)>, String)> {
    let topic = string(&cfg["ntfyTopic"]).trim().to_owned();
    if a.is_null()
        || truthy(&a["isRemote"])
        || cfg["ntfyEnabled"] == false
        || cfg["ntfyPushLocalAlerts"] == false
        || !topic_valid(&topic)
    {
        return None;
    }
    let include = cfg["ntfyIncludeText"] == true;
    let approval = a["alertType"] == "waiting_approval";
    let bonus = a["alertType"] == "quota_reset";
    let prefix = if bonus {
        "🎁 Cuota"
    } else if approval {
        "⚠️ Permiso"
    } else {
        "✅ Lista"
    };
    let label = string(&pick(&[&a["providerLabel"], &a["provider"]]));
    let raw = format!(
        "{prefix} [{label}]{}",
        if include && truthy(&a["projectName"]) {
            format!(" {}", string(&a["projectName"]))
        } else {
            String::new()
        }
    )
    .trim()
    .to_owned();
    let raw = if a["unverifiedHook"] == true {
        format!("[no verificado] {raw}")
    } else {
        raw
    };
    let title = raw
        .chars()
        .filter(|c| (' '..='~').contains(c))
        .collect::<String>()
        .trim()
        .to_owned();
    let mut headers = vec![
        (
            "Title",
            if title.is_empty() {
                "AI Pulse Alert".into()
            } else {
                title
            },
        ),
        ("Priority", if approval { "high" } else { "default" }.into()),
        (
            "Tags",
            format!(
                "{},ai_pulse_outbound",
                if approval {
                    "warning"
                } else {
                    "white_check_mark"
                }
            ),
        ),
    ];
    if !url.is_empty() {
        headers.push((
            "Click",
            format!(
                "{url}/?session={}",
                urlencoding::encode(&string(&a["sessionId"]))
            ),
        ));
    }
    let body = if include {
        format!("{raw}\n{}\n{}", string(&a["title"]), string(&a["message"]))
            .trim()
            .to_owned()
    } else {
        if bonus {
            "Cuota"
        } else if approval {
            "Permiso"
        } else {
            "Lista"
        }
        .into()
    };
    let body = if a["unverifiedHook"] == true && !include {
        format!("[no verificado] {body}")
    } else {
        body
    };
    Some((topic, headers, body))
}
async fn poll_hosts(inner: Arc<Mutex<Inner>>, config: Arc<Mutex<Value>>, force: bool) {
    if runtime::sandbox() {
        return;
    }
    let hosts = config.lock()["sshHosts"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let mut tasks = tokio::task::JoinSet::new();
    for host in hosts {
        if truthy(&host["enabled"]) && truthy(&host["target"]) {
            tasks.spawn(poll_host(inner.clone(), host, force));
        }
    }
    while tasks.join_next().await.is_some() {}
}
async fn poll_host(inner: Arc<Mutex<Inner>>, host: Value, force: bool) {
    let target = string(&host["target"]).trim().to_owned();
    let error = if target.starts_with('-')
        || !regex::Regex::new(r"^[a-zA-Z0-9._-]+(@[a-zA-Z0-9._-]+)?$")
            .unwrap()
            .is_match(&target)
    {
        Some("Formato de host/usuario SSH inválido".to_owned())
    } else {
        None
    };
    let key = resolve_ssh_key(&host["keyPath"], &dirs::home_dir().unwrap_or_default());
    if let Some(error) = error.or_else(|| key.as_ref().err().cloned()) {
        inner.lock().updates.push((
            target,
            json!({"lastStatus":"error","lastError":error}),
            false,
        ));
        return;
    }
    {
        let mut i = inner.lock();
        let state = i.backoff.entry(target.clone()).or_default();
        if state.inflight || (!force && state.next > now()) {
            return;
        }
        state.inflight = true;
    }
    let mut cmd = runtime::command("ssh");
    cmd.args([
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=5",
        "-o",
        "StrictHostKeyChecking=accept-new",
    ]);
    if let Some(port) = number(&host["port"]).filter(|n| n.fract() == 0. && *n > 0. && *n <= 65535.)
    {
        cmd.args(["-p", &(port as u16).to_string()]);
    }
    let key = key.unwrap();
    if !key.as_os_str().is_empty() {
        cmd.arg("-i").arg(key);
    }
    let probe = format!(
        "echo {} | base64 -d | /bin/sh",
        STANDARD.encode(include_str!("ssh_probe.sh"))
    );
    cmd.args(["--", &target, &probe]);
    let result = runtime::output(&mut cmd, 8000).await;
    apply_ssh_result(&mut inner.lock(), &host, target, result, now());
}
fn apply_ssh_result(
    i: &mut Inner,
    host: &Value,
    target: String,
    result: Result<String, String>,
    time: i64,
) {
    let state = i.backoff.entry(target.clone()).or_default();
    state.inflight = false;
    match result {
        Err(error) => {
            state.failures += 1;
            state.next = time
                + match state.failures {
                    1 => 20000,
                    2 => 60000,
                    3 => 180000,
                    _ => 300000,
                };
            let next = state.next;
            let err = error
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .next_back()
                .unwrap_or("Error de conexión SSH")
                .chars()
                .take(160)
                .collect::<String>();
            i.updates.push((
                target,
                json!({"lastStatus":"error","lastError":err,"nextRetryAt":next}),
                true,
            ));
        }
        Ok(out) => {
            state.failures = 0;
            state.next = time + 20000;
            i.updates.push((
                target.clone(),
                json!({"lastStatus":"ok","lastError":"","lastCheckedAt":time,"nextRetryAt":null}),
                true,
            ));
            let name = pick(&[&host["label"], &json!(target)]);
            i.sessions
                .retain(|s| !(s["transport"] == "ssh" && s["remoteHost"] == name));
            for line in out.lines().filter(|l| l.trim().starts_with('{')) {
                if let Ok(obj) = crate::js::from_str::<Value>(line.trim()) {
                    let agy = obj["provider"] == "agy";
                    let p = json!({"host":name,"provider":if agy{"agy"}else{"claude"},"sessionId":pick(&[&obj["sessionId"],&json!(if truthy(&obj["pid"]){text(&obj["pid"])}else{"ssh".into()})]),
                        "title":pick(&[&obj["title"],&obj["name"],&json!(if agy{"Sesión AGY SSH"}else{"Sesión Claude SSH"})]),"projectName":name,
                        "cwd":pick(&[&obj["cwd"],&json!(format!("ssh://{target}"))]),"state":pick(&[&obj["state"],&json!(if obj["status"]=="idle"{"waiting_input"}else{"running"})]),
                        "updatedAt":pick(&[&obj["updatedAt"],&json!(time)]),"turns":pick(&[&obj["turns"],&json!(1)]),"message":pick(&[&obj["message"],&json!(format!("Monitoreado por SSH ({target})"))]),"tokens":obj["tokens"]});
                    ingest(i, &p, "ssh", time);
                }
            }
        }
    }
}
#[cfg(test)]
mod tests;
