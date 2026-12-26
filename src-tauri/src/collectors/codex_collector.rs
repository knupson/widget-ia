use super::{
    claude_collector::local_day_key, codex_rate_limits::RateLimits, token_weights::effective,
    CollectedData, Collector,
};
use crate::config::{number, text, truthy};
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

const DAY: i64 = 86_400_000;
fn zero() -> Value {
    json!({"input":0,"cacheRead":0,"cacheWrite":0,"output":0,"total":0,"effective":0,"turns":0})
}
fn positive(v: &Value) -> f64 {
    number(v).filter(|n| *n > 0.).unwrap_or(0.)
}
fn add(target: &mut Value, source: &Value) {
    for (k, v) in target.as_object_mut().unwrap() {
        *v = json!(v.as_f64().unwrap_or(0.) + source[k].as_f64().unwrap_or(0.));
    }
}
fn or(a: &Value, b: &Value) -> Value {
    if truthy(a) {
        a.clone()
    } else {
        b.clone()
    }
}
fn nullish<'a>(a: &'a Value, b: &'a Value) -> &'a Value {
    if a.is_null() {
        b
    } else {
        a
    }
}
fn normalize_window(w: &Value, now: i64) -> Option<Value> {
    let used = nullish(&w["usedPercent"], &w["used_percent"]).as_f64()?;
    let reset = nullish(&w["resetsAt"], &w["resets_at"])
        .as_f64()
        .map(|n| n * 1000.);
    Some(
        json!({"usedPct":used.clamp(0.,100.),"windowMinutes":positive(nullish(&w["windowDurationMins"], &w["window_minutes"])),"resetsAt":reset,"expired":reset.is_some_and(|r| r <= now as f64)}),
    )
}
pub fn build_codex_quota(snapshot: Option<&Value>, now: i64, live: Option<&Value>) -> Value {
    let live = live.filter(|s| {
        s["fetchedAt"]
            .as_f64()
            .is_some_and(|t| (now as f64) - t < 180_000.)
    });
    let selected = live.or(snapshot);
    let empty = Value::Null;
    let limits = selected.map(|s| &s["limits"]).unwrap_or(&empty);
    let timestamp = selected
        .map(|s| {
            if live.is_some() {
                &s["fetchedAt"]
            } else {
                &s["timestamp"]
            }
        })
        .unwrap_or(&empty);
    let slots = [
        normalize_window(&limits["primary"], now),
        normalize_window(&limits["secondary"], now),
    ];
    let windows: Vec<_> = slots.iter().flatten().cloned().collect();
    let minutes = |w: &&Value| w["windowMinutes"].as_f64().unwrap_or(0.);
    let five = windows
        .iter()
        .find(|w| minutes(w) > 0. && minutes(w) <= 1440.)
        .or_else(|| {
            slots[0]
                .as_ref()
                .filter(|w| w["windowMinutes"].as_f64() == Some(0.))
        });
    let seven = windows.iter().find(|w| minutes(w) >= 8640.).or_else(|| {
        slots[1]
            .as_ref()
            .filter(|w| w["windowMinutes"].as_f64() == Some(0.))
    });
    let active = |w: Option<&Value>, key: &str| {
        w.filter(|w| w["expired"] == false)
            .map(|w| w[key].clone())
            .unwrap_or(Value::Null)
    };
    json!({"available":selected.is_some(),"source":if live.is_some() {"codex-app-server"} else {"local-session"},
        "limitId":or(&or(&limits["limitId"],&limits["limit_id"]), &json!("codex")),
        "planType":or(&or(&limits["planType"],&limits["plan_type"]), &Value::Null),"updatedAt":timestamp,
        "stale":live.is_none() && (timestamp.is_null() || timestamp.as_f64().is_some_and(|t| now as f64 - t > 900_000.)),
        "fiveHourPct":active(five,"usedPct"),"sevenDayPct":active(seven,"usedPct"),
        "nextFiveHourResetAt":active(five,"resetsAt"),"nextWeeklyResetAt":active(seven,"resetsAt"),"windows":windows})
}

struct Rollout {
    size: u64,
    mtime: u128,
    identity: String,
    rest: Vec<u8>,
    meta: Value,
    daily: Value,
    total: Value,
    previous: Value,
    updated_at: i64,
    state: String,
    last_message: String,
    model: Value,
    quota: Option<Value>,
}
impl Default for Rollout {
    fn default() -> Self {
        Self {
            size: 0,
            mtime: 0,
            identity: String::new(),
            rest: vec![],
            meta: json!({}),
            daily: json!({}),
            total: zero(),
            previous: json!({}),
            updated_at: 0,
            state: "closed".into(),
            last_message: String::new(),
            model: json!(""),
            quota: None,
        }
    }
}
fn cut(v: &Value) -> String {
    let s = text(&or(v, &json!("")));
    String::from_utf16_lossy(&s.encode_utf16().take(260).collect::<Vec<_>>())
}
fn parse_rollout_line(data: &mut Rollout, line: &str) {
    let Ok(event) = serde_json::from_str::<Value>(line) else {
        return;
    };
    let Some(timestamp) = event["timestamp"]
        .as_str()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.timestamp_millis())
    else {
        return;
    };
    let p = &event["payload"];
    if event["type"] == "session_meta" {
        data.meta = or(p, &json!({}));
    }
    if event["type"] == "turn_context" {
        data.model = or(&p["model"], &data.model);
    }
    if event["type"] != "event_msg" {
        return;
    }
    match p["type"].as_str().unwrap_or("") {
        "token_count" => {
            if truthy(&p["rate_limits"])
                && (!truthy(&p["rate_limits"]["limit_id"])
                    || p["rate_limits"]["limit_id"] == "codex")
            {
                data.quota = Some(json!({"limits":p["rate_limits"],"timestamp":timestamp}));
            }
            let usage = &p["info"]["total_token_usage"];
            if !truthy(usage) {
                return;
            }
            let current = json!({"input":positive(&usage["input_tokens"]),"cache":positive(&usage["cached_input_tokens"]),"output":positive(&usage["output_tokens"]),"total":positive(&usage["total_tokens"])});
            let delta = |k: &str| {
                (current[k].as_f64().unwrap() - data.previous[k].as_f64().unwrap_or(0.)).max(0.)
            };
            let (input, cache, output, total) = (
                delta("input"),
                delta("cache"),
                delta("output"),
                delta("total"),
            );
            data.previous = current;
            if total == 0. {
                return;
            }
            let input = (input - cache).max(0.);
            let bucket = json!({"input":input,"cacheRead":cache,"cacheWrite":0,"output":output,"total":total,"effective":effective(input,cache,0.,output),"turns":1});
            let day = local_day_key(timestamp);
            if data.daily[&day].is_null() {
                data.daily[&day] = zero();
            }
            add(&mut data.daily[&day], &bucket);
            add(&mut data.total, &bucket);
        }
        "task_started" | "user_message" => data.state = "running".into(),
        "task_complete" | "turn_complete" => {
            data.state = "waiting_input".into();
            data.last_message = cut(&p["last_agent_message"]);
        }
        "turn_aborted" | "shutdown_complete" => data.state = "closed".into(),
        "agent_message" => data.last_message = cut(&p["message"]),
        _ => {}
    }
    data.updated_at = data.updated_at.max(timestamp);
}
fn mtime(st: &fs::Metadata) -> u128 {
    st.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|t| t.as_nanos())
        .unwrap_or(0)
}
fn identity(path: &Path, st: &fs::Metadata) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let _ = path;
        format!("{}:{}:{:?}", st.dev(), st.ino(), st.created().ok())
    }
    #[cfg(windows)]
    {
        use std::os::windows::{fs::MetadataExt, io::AsRawHandle};
        use windows::Win32::{
            Foundation::HANDLE,
            Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION},
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        if let Ok(file) = fs::File::open(path) {
            if unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
                .is_ok()
            {
                return format!(
                    "{}:{}:{}:{}",
                    info.dwVolumeSerialNumber,
                    info.nFileIndexHigh,
                    info.nFileIndexLow,
                    st.creation_time()
                );
            }
        }
        format!("{:?}", st.created().ok())
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = path;
        format!("{:?}", st.created().ok())
    }
}
#[derive(Default)]
struct Cache {
    files: Vec<(PathBuf, fs::Metadata, String)>,
    scanned_at: Option<i64>,
    data: HashMap<PathBuf, Rollout>,
}
fn discover(dir: &Path, out: &mut Vec<(PathBuf, fs::Metadata, String)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if kind.is_dir() {
            discover(&path, out);
        } else if kind.is_file() && entry.file_name().to_string_lossy().ends_with(".jsonl") {
            let Ok(st) = entry.metadata() else { return };
            let id = identity(&path, &st);
            out.push((path, st, id));
        }
    }
}
fn read(data: &mut Rollout, path: &Path, st: &fs::Metadata, id: &str) -> std::io::Result<()> {
    if data.size == st.len() && data.mtime == mtime(st) && data.identity == id {
        return Ok(());
    }
    if data.identity != id
        || st.len() < data.size
        || (st.len() == data.size && data.mtime != mtime(st))
    {
        *data = Rollout::default();
    }
    let mut file = fs::File::open(path)?;
    file.seek(SeekFrom::Start(data.size))?;
    let mut bytes = vec![0; (st.len() - data.size) as usize];
    let count = file.read(&mut bytes)?;
    let mut content = data.rest.clone();
    content.extend_from_slice(&bytes[..count]);
    if let Some(end) = content.iter().rposition(|b| *b == b'\n') {
        for line in String::from_utf8_lossy(&content[..end]).split('\n') {
            parse_rollout_line(data, line);
        }
        data.rest = content[end + 1..].to_vec();
    } else {
        data.rest = content;
    }
    data.size += count as u64;
    data.mtime = mtime(st);
    data.identity = id.into();
    Ok(())
}
pub struct CodexCollector {
    home: PathBuf,
    cache: Mutex<Cache>,
    rates: Option<RateLimits>,
}
impl Default for CodexCollector {
    fn default() -> Self {
        let home = std::env::var_os("CODEX_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join(".codex"));
        Self {
            home,
            cache: Mutex::default(),
            rates: Some(RateLimits::default()),
        }
    }
}
impl CodexCollector {
    pub fn at(home: PathBuf) -> Self {
        Self {
            home,
            cache: Mutex::default(),
            rates: None,
        }
    }
    pub fn stop(&self) {
        if let Some(r) = &self.rates {
            r.stop();
        }
    }
    fn collect_at(&self, now: i64, live: Option<Value>) -> CollectedData {
        let mut cache = self.cache.lock();
        if cache.scanned_at.is_none_or(|t| now - t >= 15_000) {
            cache.files.clear();
            discover(&self.home.join("sessions"), &mut cache.files);
            cache.scanned_at = Some(now);
            let paths: std::collections::HashSet<_> =
                cache.files.iter().map(|(p, _, _)| p.clone()).collect();
            cache.data.retain(|p, _| paths.contains(p));
        }
        let mut records: Vec<(Value, PathBuf)> = vec![];
        let mut daily = json!({});
        let mut quota: Option<Value> = None;
        for (path, st, id) in cache.files.clone() {
            if ((mtime(&st) / 1_000_000) as i64) < now - 7 * DAY {
                continue;
            }
            let data = cache.data.entry(path.clone()).or_default();
            if read(data, &path, &st, &id).is_err() {
                continue;
            }
            for (day, bucket) in data.daily.as_object().unwrap() {
                if daily[day].is_null() {
                    daily[day] = zero();
                }
                add(&mut daily[day], bucket);
            }
            if let Some(q) = &data.quota {
                if quota
                    .as_ref()
                    .is_none_or(|old| q["timestamp"].as_i64() > old["timestamp"].as_i64())
                {
                    quota = Some(q.clone());
                }
            }
            let sid = or(&data.meta["id"], &json!(path.to_string_lossy()));
            if let Some((_, old)) = records.iter_mut().find(|(s, _)| *s == sid) {
                let updated = data.updated_at;
                if cache.data[old].updated_at < updated {
                    *old = path;
                }
            } else {
                records.push((sid, path));
            }
        }
        let mut sessions = vec![];
        for (sid, path) in records {
            let data = &cache.data[&path];
            let age = now - data.updated_at;
            if age > DAY {
                continue;
            }
            let open = data.state == "running" && age < 120_000;
            let workspace = or(&data.meta["cwd"], &json!(""));
            let ws = workspace.as_str().unwrap_or("");
            let without_drive =
                if ws.as_bytes().get(1) == Some(&b':') && ws.as_bytes()[0].is_ascii_alphabetic() {
                    &ws[2..]
                } else {
                    ws
                };
            let project = if ws.is_empty() {
                "Codex"
            } else {
                without_drive
                    .trim_end_matches(['/', '\\'])
                    .rsplit(['/', '\\'])
                    .next()
                    .unwrap_or("")
            };
            sessions.push(json!({"id":format!("codex:{}",text(&sid)),"sessionId":sid,"provider":"codex","providerLabel":"Codex",
                "surface":if data.meta["source"] == "cli" {"cli"} else {"app"},"workspace":workspace,"projectName":project,
                "title":if truthy(&data.model) {format!("Codex · {}",text(&data.model))} else {"Sesión Codex".into()},"model":data.model,
                "isOpen":open,"state":if open {"running"} else {"closed"},"stateLabel":if open {"Activa"} else {"Reciente"},
                "updatedAt":data.updated_at,"turns":data.total["turns"],"tokens":data.total,"lastMessage":data.last_message,
                "currentAction":if open {"Trabajando (actividad reciente)"} else {""}}));
        }
        CollectedData {
            source_error: false,
            sessions,
            daily_tokens: daily,
            model_tokens: json!({}),
            quota: build_codex_quota(quota.as_ref(), now, live.as_ref()),
        }
    }
}
impl Collector for CodexCollector {
    fn collect(&self, _: &Value, _: &Value, now: i64) -> CollectedData {
        self.collect_at(now, self.rates.as_ref().and_then(RateLimits::snapshot))
    }
    fn stop(&self) {
        CodexCollector::stop(self);
    }
}
#[cfg(test)]
mod tests;
