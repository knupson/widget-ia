use super::{token_weights::effective, CollectedData, Collector};
use crate::config::{number, text, truthy};
use chrono::{Local, TimeZone};
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

mod desktop;
mod jsonl;
mod quota;
#[cfg(test)]
mod tests;
pub(crate) mod v8;

const MINUTE: i64 = 60_000;
const DAY: i64 = 24 * 60 * MINUTE;
const STALE: i64 = 45 * MINUTE;
fn s(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}
fn n(v: &Value) -> f64 {
    number(v).unwrap_or(0.)
}
fn pick(values: &[&Value]) -> Value {
    values
        .iter()
        .find(|v| truthy(v))
        .or_else(|| values.last())
        .map(|v| (*v).clone())
        .unwrap_or(Value::Null)
}
fn cut(s: &str, len: usize) -> String {
    String::from_utf16_lossy(&s.encode_utf16().take(len).collect::<Vec<_>>())
}
fn clean(s: &str, len: usize) -> String {
    cut(&s.split_whitespace().collect::<Vec<_>>().join(" "), len)
}
fn timestamp(v: &Value) -> i64 {
    if let Some(t) = v.as_i64() {
        return t;
    }
    chrono::DateTime::parse_from_rfc3339(s(v))
        .map(|d| d.timestamp_millis())
        .unwrap_or(0)
}
fn mtime(st: &fs::Metadata) -> i64 {
    st.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}
fn files(path: &Path) -> Vec<PathBuf> {
    let mut out: Vec<_> = fs::read_dir(path)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .collect();
    out.sort();
    out
}
pub fn local_day_key(ms: i64) -> String {
    Local
        .timestamp_millis_opt(ms)
        .single()
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| "NaN-NaN-NaN".into())
}
fn message_text(content: &Value) -> String {
    if let Some(t) = content.as_str() {
        return t.trim().into();
    }
    content
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|v| v["type"] == "text" && v["text"].is_string())
                .map(|v| s(&v["text"]).trim())
                .collect::<Vec<_>>()
                .join(" ")
                .trim()
                .to_string()
        })
        .unwrap_or_default()
}
fn zero(turns: bool) -> Value {
    let mut v = json!({"input":0,"cacheRead":0,"cacheWrite":0,"output":0,"total":0,"effective":0});
    if turns {
        v["turns"] = json!(0);
    }
    v
}
fn add(dst: &mut Value, src: &Value) {
    for key in [
        "input",
        "cacheRead",
        "cacheWrite",
        "output",
        "total",
        "effective",
        "turns",
    ] {
        if dst.get(key).is_some() {
            dst[key] = json!(n(&dst[key]) + n(&src[key]));
        }
    }
}
fn aggregate(dst: &mut Value, src: &Value, turns: bool) {
    if let Some(map) = src.as_object() {
        for (k, v) in map {
            if dst.get(k).is_none() {
                dst[k] = zero(turns);
            }
            add(&mut dst[k], v);
        }
    }
}

#[derive(Default)]
struct Cache {
    jsonl: HashMap<PathBuf, jsonl::JsonlCache>,
    desktop: desktop::DesktopCache,
}
pub struct ClaudeCollector {
    home: PathBuf,
    app: PathBuf,
    data: PathBuf,
    cache: Mutex<Cache>,
}
impl Default for ClaudeCollector {
    fn default() -> Self {
        let home = dirs::home_dir().unwrap_or_default();
        let app = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData/Roaming"))
            .join("Claude");
        Self::at(home, app, crate::paths::data_dir())
    }
}
impl ClaudeCollector {
    pub fn at(home: PathBuf, app: PathBuf, data: PathBuf) -> Self {
        Self {
            home,
            app,
            data,
            cache: Mutex::new(Cache::default()),
        }
    }
    pub fn parse_jsonl(&self, path: &Path) -> Option<Value> {
        jsonl::parse(path, &mut self.cache.lock().jsonl)
    }
    pub fn read_plan_quota_usage(&self, now: i64) -> Value {
        quota::read(&self.home, &self.app, &self.data, now)
    }
}
fn pid_alive(pid: &Value) -> bool {
    let pid = n(pid);
    if pid <= 0. || pid > u32::MAX as f64 {
        return false;
    }
    #[cfg(windows)]
    {
        use windows::Win32::{
            Foundation::CloseHandle,
            System::Threading::{
                GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
            },
        };
        unsafe {
            match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid as u32) {
                Ok(h) => {
                    let mut code = 0;
                    let ok = GetExitCodeProcess(h, &mut code).is_ok();
                    let _ = CloseHandle(h);
                    ok && code == 259
                }
                Err(e) => e.code().0 as u32 == 0x80070005,
            }
        }
    }
    #[cfg(not(windows))]
    {
        Path::new("/proc").join((pid as u32).to_string()).exists()
    }
}
impl Collector for ClaudeCollector {
    fn collect(&self, _: &Value, hooks: &Value, now: i64) -> CollectedData {
        let mut cache = self.cache.lock();
        let root = self.home.join(".claude");
        let mut active = serde_json::Map::new();
        for path in files(&root.join("sessions")) {
            if path.extension().is_none_or(|v| v != "json") {
                continue;
            }
            let Some(mut v) = read_json(&path) else {
                continue;
            };
            let id = s(&v["sessionId"]).to_string();
            if id.is_empty() {
                continue;
            }
            let alive = pid_alive(&v["pid"]);
            v["isAlive"] = json!(alive);
            v["fileMtimeMs"] = json!(fs::metadata(&path).map(|s| mtime(&s)).unwrap_or(0));
            if active
                .get(&id)
                .is_none_or(|prev: &Value| alive || n(&v["updatedAt"]) > n(&prev["updatedAt"]))
            {
                active.insert(id, v);
            }
        }
        let mut jsonls = serde_json::Map::new();
        for folder in files(&root.join("projects")) {
            for path in files(&folder) {
                if path.extension().is_none_or(|v| v != "jsonl") {
                    continue;
                }
                let id = path
                    .file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                if fs::metadata(&path).is_ok_and(|st| mtime(&st) >= now - 7 * DAY)
                    || active.contains_key(&id)
                {
                    jsonls.insert(id, json!(path));
                }
            }
        }
        let mut ids: Vec<_> = active.keys().cloned().collect();
        for k in jsonls.keys() {
            if !active.contains_key(k) {
                ids.push(k.clone());
            }
        }
        let mut out = CollectedData {
            source_error: false,
            sessions: vec![],
            daily_tokens: json!({}),
            model_tokens: json!({}),
            quota: self.read_plan_quota_usage(now),
        };
        out.quota["modelWeeklyLimits"] = quota::meta(&self.home, now)["modelWeeklyLimits"].clone();
        for id in ids {
            let a = active.get(&id).cloned().unwrap_or(Value::Null);
            let p = jsonls
                .get(&id)
                .and_then(|v| v.as_str())
                .and_then(|v| jsonl::parse(Path::new(v), &mut cache.jsonl))
                .unwrap_or(Value::Null);
            aggregate(&mut out.daily_tokens, &p["dailyTokens"], true);
            aggregate(&mut out.model_tokens, &p["modelTokens"], false);
            let open = truthy(&a["isAlive"]);
            let workspace = pick(&[&a["cwd"], &p["cwd"], &json!("")]);
            let workspace = s(&workspace);
            let title = pick(&[
                &a["name"],
                &p["customTitle"],
                &json!(cut(s(&p["lastUserText"]), 65)),
                &json!(format!("Claude {}", cut(&id, 8))),
            ]);
            let updated = n(&pick(&[&a["updatedAt"], &a["fileMtimeMs"]]))
                .max(n(&p["lastTimestampMs"])) as i64;
            let h = &hooks[&id];
            let age = now - n(&p["lastTimestampMs"]) as i64;
            let hook_applies = open
                && truthy(h)
                && now - (n(&h["timestamp"]) as i64) < 5 * MINUTE
                && (p.is_null() || n(&p["lastTimestampMs"]) <= n(&h["timestamp"]));
            let state = if !open {
                "closed"
            } else if truthy(h)
                && now - (n(&h["timestamp"]) as i64) < 5 * MINUTE
                && (p.is_null() || n(&p["lastTimestampMs"]) <= n(&h["timestamp"]))
            {
                s(&h["state"])
            } else if truthy(&a["status"]) && a["status"] != "idle" {
                if a["status"] == "waiting_approval" {
                    "waiting_approval"
                } else {
                    "running"
                }
            } else if (p["lastStopReason"] == "tool_use"
                && p["lastEventType"] == "assistant"
                && age < 180_000)
                || (p["lastEventType"] == "user"
                    && age
                        < if truthy(&p["lastUserIsToolResult"]) {
                            90_000
                        } else {
                            30_000
                        })
                || (truthy(&p["activeBgCommand"]) && age < 10 * MINUTE)
            {
                "running"
            } else {
                "waiting_input"
            };
            if !open && now - updated >= DAY {
                continue;
            }
            let tool = &p["lastToolUse"];
            let action = if state == "running" && truthy(tool) {
                format!(
                    "{}{}",
                    s(&tool["name"]),
                    if truthy(&tool["detail"]) {
                        format!(": {}", s(&tool["detail"]))
                    } else {
                        String::new()
                    }
                )
            } else if state == "running" && truthy(&p["activeBgCommand"]) {
                format!("⏳ Background: {}", s(&p["activeBgCommand"]))
            } else if state == "waiting_approval" && truthy(tool) {
                format!(
                    "Permiso requerido ({}): {}",
                    s(&tool["name"]),
                    s(&tool["detail"])
                )
            } else {
                String::new()
            };
            let mut tokens = zero(true);
            for (k, src) in [
                ("input", "inputTokens"),
                ("cacheRead", "cacheReadTokens"),
                ("cacheWrite", "cacheWriteTokens"),
                ("output", "outputTokens"),
                ("total", "totalTokens"),
                ("effective", "effectiveTokens"),
                ("turns", "turns"),
            ] {
                tokens[k] = json!(n(&p[src]));
            }
            let mut v = json!({"id":format!("claude:{id}"),"sessionId":id,"pid":a["pid"],"provider":"claude","providerLabel":if a["entrypoint"]=="app"{"Claude App"}else{"Claude"},"surface":pick(&[&a["entrypoint"],&json!("cli")]),"model":pick(&[&p["lastModel"],&json!("claude")]),"context":if open{p["context"].clone()}else{Value::Null},"gitBranch":s(&p["gitBranch"]),"isOpen":open,"isSubagent":false,"isHeadless":s(&a["entrypoint"]).starts_with("sdk"),"state":state,"stateLabel":state_label(state),"backgroundTasksCount":if truthy(&p["activeBgCommand"]){1}else{0},"title":title,"projectName":if workspace.is_empty(){"Proyecto Claude"}else{Path::new(workspace).file_name().and_then(|v|v.to_str()).unwrap_or("")},"workspace":workspace,"updatedAt":updated,"turns":n(&p["turns"]),"lastMessage":pick(&[&h["message"],&p["lastAssistantText"],&p["lastUserText"],&json!("")]),"currentAction":action,"tokens":tokens});
            if hook_applies && h["unverified"] == true {
                v["unverifiedHook"] = json!(true);
            }
            if !a.is_null() && a.get("pid").is_none() {
                v.as_object_mut().unwrap().remove("pid");
            }
            out.sessions.push(v);
        }
        out.sessions
            .extend(desktop::collect(&self.app, now, &mut cache.desktop));
        out.sessions.sort_by(|a, b| {
            b["isOpen"]
                .as_bool()
                .cmp(&a["isOpen"].as_bool())
                .then_with(|| priority(s(&a["state"])).cmp(&priority(s(&b["state"]))))
                .then_with(|| n(&b["updatedAt"]).total_cmp(&n(&a["updatedAt"])))
        });
        out
    }
}
fn state_label(state: &str) -> &str {
    match state {
        "waiting_approval" => "Permiso",
        "waiting_input" => "Lista",
        "running" => "Activa",
        "closed" => "Cerrada",
        _ => state,
    }
}
fn priority(state: &str) -> u8 {
    match state {
        "waiting_approval" => 0,
        "waiting_input" => 1,
        "running" => 2,
        _ => 3,
    }
}
