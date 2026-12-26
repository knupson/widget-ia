use super::{
    agy_quota_status::{self, mtime_ms as mtime, n, re, s, ts, AgyQuotaStatusReader},
    token_weights::effective,
    CollectedData, Collector,
};
use crate::config::truthy;
use chrono::{Local, TimeZone};
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};
const SLOT: i64 = 900_000;
const DAY: i64 = 86_400_000;
const WEEK: i64 = 7 * DAY;
pub struct AgyCollector {
    base: PathBuf,
    state: Mutex<AgyState>,
    official: bool,
}
impl Default for AgyCollector {
    fn default() -> Self {
        Self {
            base: dirs::home_dir()
                .unwrap_or_default()
                .join(".gemini/antigravity-cli"),
            state: Mutex::new(AgyState::default()),
            official: true,
        }
    }
}
impl AgyCollector {
    pub fn at(base: PathBuf) -> Self {
        Self {
            base,
            state: Mutex::new(AgyState::default()),
            official: false,
        }
    }
}
impl Collector for AgyCollector {
    fn collect(&self, config: &Value, _: &Value, now: i64) -> CollectedData {
        let official = if self.official {
            agy_quota_status::official_snapshot(now)
        } else {
            Value::Null
        };
        self.state.lock().collect(&self.base, config, now, official)
    }
}
fn cut(text: &str, len: usize) -> String {
    String::from_utf16_lossy(&text.encode_utf16().take(len).collect::<Vec<_>>())
}
fn pick(values: &[&Value]) -> Value {
    values
        .iter()
        .find(|v| truthy(v))
        .or_else(|| values.last())
        .map(|v| (*v).clone())
        .unwrap_or(Value::Null)
}
fn read_json(path: &Path) -> Option<Value> {
    crate::js::from_slice(&fs::read(path).ok()?).ok()
}
fn files(path: &Path) -> Vec<PathBuf> {
    let mut v: Vec<_> = fs::read_dir(path)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .collect();
    v.sort();
    v
}
pub fn local_day_key(ms: i64) -> String {
    Local
        .timestamp_millis_opt(ms)
        .single()
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}
fn bucket() -> Value {
    json!({"input":0,"cacheRead":0,"output":0,"effective":0,"total":0,"turns":0})
}
fn add(a: &mut Value, b: &Value) {
    for k in [
        "input",
        "cacheRead",
        "output",
        "effective",
        "total",
        "turns",
    ] {
        a[k] = json!(n(&a[k]) + n(&b[k]));
    }
}
fn aggregate(a: &mut Value, b: &Value) {
    if let Some(o) = b.as_object() {
        for (k, v) in o {
            if a.get(k).is_none() {
                a[k] = bucket();
            }
            add(&mut a[k], v);
        }
    }
}
fn signature(path: &Path) -> Option<(f64, u64)> {
    let st = fs::metadata(path).ok()?;
    Some((mtime(&st), st.len()))
}
#[derive(Clone)]
struct TranscriptState {
    input: f64,
    cache: f64,
    output: f64,
    turns: u64,
    daily: Value,
    slots: Value,
    last: Value,
    user: String,
    assistant: String,
    thinking: String,
    tool: Value,
    question: Value,
    error: String,
    activity: f64,
    daemon: bool,
    tasks: Vec<Value>,
    count: usize,
}
impl TranscriptState {
    fn new(mt: f64) -> Self {
        Self {
            input: 0.,
            cache: 0.,
            output: 0.,
            turns: 0,
            daily: json!({}),
            slots: json!({}),
            last: Value::Null,
            user: String::new(),
            assistant: String::new(),
            thinking: String::new(),
            tool: Value::Null,
            question: Value::Null,
            error: String::new(),
            activity: mt,
            daemon: false,
            tasks: vec![],
            count: 0,
        }
    }
    fn remove_task(&mut self, id: &str) {
        self.tasks.retain(|v| s(&v["taskId"]) != id);
    }
    fn put_task(&mut self, id: &str, v: Value) {
        if let Some(prev) = self.tasks.iter_mut().find(|v| s(&v["taskId"]) == id) {
            *prev = v;
        } else {
            self.tasks.push(v);
        }
    }
    fn step(&mut self, step: Value, mt: f64, now: i64) {
        let mut time = mt;
        let parsed = ts(&step["created_at"]);
        if parsed != 0 {
            time = parsed as f64;
            self.activity = parsed as f64;
        }
        let content = s(&step["content"]);
        match s(&step["type"]) {
            "USER_INPUT" if step["content"].is_string() => {
                let capture =
                    re(r"(?is)<USER_REQUEST>\s*([\s\S]*?)\s*</USER_REQUEST>").captures(content);
                let text = capture
                    .as_ref()
                    .map(|c| c[1].trim())
                    .unwrap_or_else(|| content.trim());
                if !text.is_empty() {
                    self.user = cut(text, 220);
                }
                self.question = Value::Null;
                self.error.clear();
            }
            "ERROR_MESSAGE" => {
                let raw = pick(&[&step["error"], &step["content"], &json!("")]);
                self.error = cut(&re(r"(?i)^Error:\s*").replace(s(&raw).trim(), ""), 140);
                if self.error.is_empty() {
                    self.error = "Stream o llamada interrumpida".into();
                }
            }
            "GENERIC" if step["content"].is_string() => {
                if let Some(c)=re(r"(?i)(?:Tool|Daemon task) is running (?:as a|in the) background (?:task )?with task id:\s*([^\s\r\n]+)").captures(content) {
                    let id=c[1].trim(); let desc=re(r"(?i)Task Description:\s*([^\r\n]+)").captures(content).map(|c|cut(c[1].trim(),110)).unwrap_or_else(||id.into());
                    let daemon=self.daemon || re(r"(?i)^Daemon task is running").is_match(content.trim());
                    self.put_task(id,json!({"taskId":id,"detail":desc,"isDaemon":daemon,"startedAt":time}));
                }
                if let Some(c) =
                    re(r#"(?i)Task\s+"([^"]+)"\s+(?:cancelled|canceled|killed|completed|stopped)"#)
                        .captures(content)
                {
                    self.remove_task(c[1].trim());
                }
                if let Some(c)=re(r"(?is)Task:\s*([^\s\r\n]+)[\s\S]*?Status:\s*(RUNNING|COMPLETED|FAILED|CANCELLED|CANCELED|KILLED|DONE|EXITED)").captures(content) {
                    let id=c[1].trim();
                    if c[2].eq_ignore_ascii_case("RUNNING") {if !self.tasks.iter().any(|v|s(&v["taskId"])==id) {self.put_task(id,json!({"taskId":id,"detail":id,"isDaemon":false,"startedAt":time}));}}
                    else {self.remove_task(id);}
                }
                if re(r"(?i)You have 0 background task\(s\) currently running").is_match(content) {
                    self.tasks.clear();
                }
            }
            "SYSTEM_MESSAGE" if step["content"].is_string() => {
                for pattern in [r"(?i)\bsender=([^\s)\]]+)", r#"(?i)Task id\s+"([^"]+)""#] {
                    if let Some(c) = re(pattern).captures(content) {
                        self.remove_task(c[1].trim());
                    }
                }
            }
            "PLANNER_RESPONSE" => {
                self.turns += 1;
                let input = n(&step["input_tokens"]);
                let cache = n(&step["cache_read_tokens"]);
                let output = n(&step["output_tokens"]);
                self.input += input;
                self.cache += cache;
                self.output += output;
                let b = json!({"input":input,"cacheRead":cache,"output":output,"total":input+cache+output,"effective":effective(input,cache,0.,output),"turns":1});
                let day = local_day_key(time as i64);
                if self.daily.get(&day).is_none() {
                    self.daily[&day] = bucket();
                }
                add(&mut self.daily[&day], &b);
                if time >= (now - 8 * DAY) as f64 {
                    let slot = (time / SLOT as f64).floor().to_string();
                    if self.slots.get(&slot).is_none() {
                        self.slots[&slot] = bucket();
                    }
                    add(&mut self.slots[&slot], &b);
                }
                if !content.trim().is_empty() {
                    self.assistant = cut(&re(r"\s+").replace_all(content.trim(), " "), 260);
                }
                if let Some(c) = re(r"\*\*([^*]+)\*\*")
                    .captures_iter(s(&step["thinking"]))
                    .last()
                {
                    self.thinking = cut(c[1].trim(), 90);
                }
                let calls = step["tool_calls"].as_array().filter(|a| !a.is_empty());
                if !content.trim().is_empty()
                    || calls.is_some()
                    || !step["input_tokens"].is_null()
                    || !step["output_tokens"].is_null()
                {
                    self.error.clear();
                }
                if let Some(calls) = calls {
                    self.daemon = calls.iter().any(|t| {
                        t["args"]["IsDaemon"] == true
                            || s(&t["args"]["IsDaemon"]).eq_ignore_ascii_case("true")
                    });
                    for tc in calls {
                        if tc["name"] == "manage_task"
                            && s(&tc["args"]["Action"]).trim_matches(['\'', '"']) == "kill"
                            && truthy(&tc["args"]["TaskId"])
                        {
                            self.remove_task(
                                s(&tc["args"]["TaskId"]).trim_matches(['\'', '"']).trim(),
                            );
                        }
                    }
                    let last = calls.last().unwrap();
                    let detail = pick(&[
                        &last["args"]["toolSummary"],
                        &last["args"]["CommandLine"],
                        &last["args"]["Path"],
                        &last["args"]["query"],
                        &last["args"]["Role"],
                        &json!(""),
                    ]);
                    self.tool = json!({"name":if truthy(&last["name"]) {s(&last["name"])} else {"tool"},"detail":cut(&crate::config::text(&detail),90)});
                    self.question = calls
                        .iter()
                        .find(|t| t["name"] == "ask_question")
                        .and_then(|t| t["args"]["questions"].as_array())
                        .and_then(|a| a.first())
                        .map(|q| {
                            if truthy(&q["question"]) {
                                q["question"].clone()
                            } else {
                                json!("Esperando confirmación en cuestionario")
                            }
                        })
                        .unwrap_or(Value::Null);
                } else {
                    self.daemon = false;
                    self.tool = Value::Null;
                    self.question = Value::Null;
                }
            }
            _ => {}
        }
        self.last = step;
    }
    fn data(&self, now: i64) -> Value {
        let tasks: Vec<_> = self
            .tasks
            .iter()
            .filter(|v| !truthy(&v["isDaemon"]))
            .cloned()
            .collect();
        let active = tasks.last().cloned().unwrap_or(Value::Null);
        let last = &self.last;
        let calls = last["tool_calls"].as_array().is_some_and(|a| !a.is_empty());
        let incomplete = last["type"] == "PLANNER_RESPONSE"
            && !calls
            && s(&last["content"]).trim().is_empty()
            && !s(&last["thinking"]).trim().is_empty()
            && last["input_tokens"].is_null()
            && last["output_tokens"].is_null()
            && now as f64 - self.activity < 600_000.;
        let state = if last.is_null() {
            "idle"
        } else if truthy(&self.question) && last["type"] == "PLANNER_RESPONSE" {
            "waiting_approval"
        } else if last["status"] == "RUNNING" || last["status"] == "PENDING" || incomplete {
            if truthy(&self.question) {
                "waiting_approval"
            } else {
                "running"
            }
        } else if last["type"] == "PLANNER_RESPONSE" && last["status"] == "DONE" && !calls {
            if !active.is_null() {
                "running"
            } else {
                "waiting_input"
            }
        } else if last["type"] == "PLANNER_RESPONSE" && calls {
            if truthy(&self.question) {
                "waiting_approval"
            } else {
                "running"
            }
        } else if (last["type"] == "GENERIC" && last["status"] == "DONE")
            || last["type"] == "USER_INPUT"
            || last["type"] == "SYSTEM_MESSAGE"
        {
            if now as f64 - self.activity < 60_000. || !active.is_null() {
                "running"
            } else {
                "waiting_input"
            }
        } else if last["type"] == "ERROR_MESSAGE" {
            if !active.is_null() {
                "running"
            } else {
                "waiting_input"
            }
        } else {
            "idle"
        };
        json!({"inputTokens":self.input,"cacheReadTokens":self.cache,"outputTokens":self.output,"totalTokens":self.input+self.cache+self.output,"effectiveTokens":effective(self.input,self.cache,0.,self.output),"turns":self.turns,"dailyTokens":self.daily,"slotTokens":self.slots,"transcriptState":state,"isStreamingIncomplete":incomplete,"lastThinkingTitle":self.thinking,"lastErrorText":self.error,"lastUserPrompt":self.user,"lastAssistantText":self.assistant,"currentToolCall":self.tool,"activeBgTasks":tasks,"activeBgTask":active,"pendingQuestion":self.question,"lastActivityAt":self.activity,"stepCount":self.count})
    }
}
struct TranscriptCache {
    mt: f64,
    size: u64,
    identity: String,
    rest: Vec<u8>,
    state: TranscriptState,
    minute: i64,
    data: Value,
}
fn identity(_path: &Path, st: &fs::Metadata) -> String {
    #[cfg(windows)]
    {
        use std::os::windows::{fs::MetadataExt, io::AsRawHandle};
        use windows::Win32::{
            Foundation::HANDLE,
            Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION},
        };
        if let Ok(file) = fs::File::open(_path) {
            let mut info = BY_HANDLE_FILE_INFORMATION::default();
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
        format!("{}", st.creation_time())
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        format!("{}:{}:{:?}", st.dev(), st.ino(), st.created())
    }
    #[cfg(not(any(windows, unix)))]
    {
        format!("{:?}", st.created())
    }
}
#[derive(Default)]
pub struct AgyState {
    transcripts: HashMap<String, TranscriptCache>,
    reader: AgyQuotaStatusReader,
    settings: Option<((f64, u64), Value)>,
    db_key: Option<((f64, u64), Option<(f64, u64)>)>,
    rows: Vec<Value>,
    source_error: bool,
    warned_at: Option<i64>,
    history_key: Option<(f64, u64)>,
    history: HashMap<String, Value>,
    headless: HashMap<PathBuf, ((f64, u64), Vec<String>)>,
    headless_old: HashSet<PathBuf>,
    headless_scanned: i64,
    cli_logs: super::agy_quota_status::CliLogList,
    locked: HashMap<String, (f64, u64)>,
    unlocked: HashMap<String, (f64, i64)>,
    brain_mt: f64,
    brain_checked: i64,
    brain_ids: Vec<String>,
    samples: BTreeMap<i64, Value>,
    result: Option<(String, CollectedData)>,
}
impl AgyState {
    pub fn parse_transcript(&mut self, base: &Path, id: &str, now: i64) -> Value {
        let path = base
            .join("brain")
            .join(id)
            .join(".system_generated/logs/transcript.jsonl");
        let Ok(st) = fs::metadata(&path) else {
            return Value::Null;
        };
        let mt = mtime(&st);
        let ident = identity(&path, &st);
        let prev = self.transcripts.get(id);
        if let Some(p) = prev {
            if p.mt == mt
                && p.size == st.len()
                && p.identity == ident
                && p.minute == now.div_euclid(60_000)
            {
                return p.data.clone();
            }
        }
        let resume = prev.is_some_and(|p| {
            p.identity == ident && st.len() >= p.size && !(st.len() == p.size && mt != p.mt)
        });
        let offset = if resume { prev.unwrap().size } else { 0 };
        let read = (|| -> std::io::Result<Vec<u8>> {
            let mut f = fs::File::open(&path)?;
            f.seek(SeekFrom::Start(offset))?;
            let mut buf = vec![0; (st.len() - offset) as usize];
            let bytes = f.read(&mut buf)?;
            buf.truncate(bytes);
            Ok(buf)
        })();
        let Ok(bytes) = read else {
            return prev.map(|p| p.data.clone()).unwrap_or(Value::Null);
        };
        let size = offset + bytes.len() as u64;
        let mut content = if resume {
            prev.unwrap().rest.clone()
        } else {
            vec![]
        };
        content.extend(bytes);
        let end = content.iter().rposition(|b| *b == b'\n');
        let mut state = if resume {
            prev.unwrap().state.clone()
        } else {
            TranscriptState::new(mt)
        };
        if let Some(end) = end {
            let text = String::from_utf8_lossy(&content[..end]);
            let lines: Vec<_> = text.split('\n').collect();
            state.count += lines.len();
            for line in lines {
                if let Ok(step) = crate::js::from_str::<Value>(line.trim()) {
                    state.step(step, mt, now);
                }
            }
        }
        let rest = content[end.map(|p| p + 1).unwrap_or(0)..].to_vec();
        let data = state.data(now);
        self.transcripts.insert(
            id.into(),
            TranscriptCache {
                mt,
                size,
                identity: ident,
                rest,
                state,
                minute: now.div_euclid(60_000),
                data: data.clone(),
            },
        );
        data
    }
    fn settings(&mut self, base: &Path) -> Value {
        let defaults = json!({"model":"Gemini 4 Argon (Low)","gcpProject":"GCP Workspace","gcpLocation":"global"});
        let path = base.join("settings.json");
        let Some(sig) = signature(&path) else {
            return defaults;
        };
        if let Some((key, v)) = &self.settings {
            if *key == sig {
                return v.clone();
            }
        }
        let Some(raw) = read_json(&path) else {
            return defaults;
        };
        let v = json!({"model":pick(&[&raw["model"],&defaults["model"]]),"gcpProject":pick(&[&raw["gcp"]["project"],&defaults["gcpProject"]]),"gcpLocation":pick(&[&raw["gcp"]["location"],&defaults["gcpLocation"]])});
        self.settings = Some((sig, v.clone()));
        v
    }
    fn summaries(&mut self, base: &Path, now: i64) -> Vec<Value> {
        let path = base.join("conversation_summaries.db");
        if !path.exists() {
            self.source_error = false;
            return vec![];
        }
        let key = signature(&path)
            .map(|sig| (sig, signature(&base.join("conversation_summaries.db-wal"))));
        if key.is_some() && self.db_key == key {
            return self.rows.clone();
        }
        let rows = (|| -> rusqlite::Result<Vec<Value>> {
            let db = rusqlite::Connection::open_with_flags(
                &path,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )?;
            let mut stmt=db.prepare("SELECT conversation_id,title,preview,step_count,last_modified_time,workspace_uris,status,source,agent_name,parent_conversation_id,nesting_depth,not_fully_idle,killed,last_user_input_time FROM conversation_summaries ORDER BY last_modified_time DESC LIMIT 80")?;
            let names: Vec<String> = stmt.column_names().iter().map(|s| s.to_string()).collect();
            let data = stmt
                .query_map([], |row| {
                    let mut v = json!({});
                    for (i, key) in names.iter().enumerate() {
                        use rusqlite::types::ValueRef;
                        v[key] = match row.get_ref(i)? {
                            ValueRef::Null => Value::Null,
                            ValueRef::Integer(n) => json!(n),
                            ValueRef::Real(n) => json!(n),
                            ValueRef::Text(b) => json!(String::from_utf8_lossy(b)),
                            ValueRef::Blob(b) => json!(b),
                        };
                    }
                    Ok(v)
                })?
                .collect();
            data
        })();
        match rows {
            Ok(rows) => {
                self.source_error = false;
                self.db_key = key;
                self.rows = rows.clone();
                rows
            }
            Err(err) => {
                self.source_error = true;
                if self.warned_at.is_none_or(|t| now - t >= 60_000) {
                    eprintln!("[AGY] No se pudo leer el resumen de conversaciones: {err}");
                    self.warned_at = Some(now);
                }
                self.rows.clone()
            }
        }
    }
    fn history(&mut self, base: &Path) -> HashMap<String, Value> {
        let path = base.join("history.jsonl");
        if !path.exists() {
            return HashMap::new();
        }
        let Some(key) = signature(&path) else {
            return self.history.clone();
        };
        if self.history_key == Some(key) {
            return self.history.clone();
        }
        let Ok(text) = fs::read_to_string(path) else {
            return self.history.clone();
        };
        let lines: Vec<_> = text.split('\n').collect();
        let mut map = HashMap::new();
        for line in &lines[lines.len().saturating_sub(250)..] {
            if let Ok(v) = crate::js::from_str::<Value>(line.trim()) {
                if truthy(&v["conversationId"]) {
                    map.insert(s(&v["conversationId"]).into(),json!({"workspace":pick(&[&v["workspace"],&json!("")]),"lastPrompt":pick(&[&v["display"],&json!("")]),"timestamp":n(&v["timestamp"])}));
                }
            }
        }
        self.history_key = Some(key);
        self.history = map.clone();
        map
    }
    fn headless(&mut self, base: &Path, now: i64) -> HashSet<String> {
        let mut seen = HashSet::new();
        let mut ids = HashSet::new();
        // Los logs de más de 2 días casi nunca vuelven a escribirse: se dejan de mirar y se
        // revisan todos cada 5 min, en vez de abrir cada uno (son miles) en cada refresco.
        if now - self.headless_scanned >= 300_000 || now < self.headless_scanned {
            self.headless_scanned = now;
            self.headless_old.clear();
        }
        let paths = self.cli_logs.get(&base.join("log"), now).to_vec();
        for path in paths {
            if self.headless_old.contains(&path) {
                continue;
            }
            let Some(sig) = signature(&path) else {
                continue;
            };
            if now as f64 - sig.0 > (2 * DAY) as f64 {
                self.headless_old.insert(path);
                continue;
            }
            seen.insert(path.clone());
            if !self.headless.get(&path).is_some_and(|(key, _)| *key == sig) {
                let mut found = vec![];
                if let Ok(f) = fs::File::open(&path) {
                    let mut buf = vec![];
                    if f.take(256 * 1024).read_to_end(&mut buf).is_ok() {
                        let text = String::from_utf8_lossy(&buf);
                        if text.contains("Print mode: starting") {
                            if let Some(c) =
                                re(r#"Print mode: starting[^\n]*conversationID="([0-9a-f-]{36})""#)
                                    .captures(&text)
                            {
                                found.push(c[1].into());
                            }
                            found.extend(
                                re(r"Created conversation ([0-9a-f-]{36})")
                                    .captures_iter(&text)
                                    .map(|c| c[1].to_string()),
                            );
                        }
                    }
                }
                self.headless.insert(path.clone(), (sig, found));
            }
            ids.extend(self.headless[&path].1.iter().cloned());
        }
        self.headless.retain(|p, _| seen.contains(p));
        ids
    }
    pub fn active_locks(&mut self, base: &Path, now: i64) -> HashMap<String, f64> {
        let dir = base.join("presence");
        if !dir.exists() {
            self.locked.clear();
            return HashMap::new();
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return HashMap::new();
        };
        let paths: Vec<_> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
        let names: HashSet<_> = paths
            .iter()
            .map(|p| {
                p.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string()
            })
            .collect();
        self.locked.retain(|k, _| names.contains(k));
        let mut active = HashMap::new();
        for path in paths {
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            let Some(id) = name.strip_suffix(".lock") else {
                continue;
            };
            // Cientos de .lock de conversaciones viejas quedan sueltos: si estaba libre y no se
            // toca hace más de un día, se vuelve a abrir cada 30 s y no en cada refresco.
            if self.unlocked.get(&name).is_some_and(|(t, checked)| {
                now as f64 - t > DAY as f64 && now - checked < 30_000 && now >= *checked
            }) {
                self.locked.remove(&name);
                continue;
            }
            let Some((mt, _)) = signature(&path) else {
                continue;
            };
            if self.unlocked.get(&name).is_some_and(|(t, checked)| {
                *t == mt && now as f64 - mt > 60_000. && now - checked < 3000
            }) {
                self.locked.remove(&name);
                continue;
            }
            let result = fs::File::open(path).and_then(|mut f| f.read(&mut [0u8; 1]));
            let locked = result.err().is_some_and(|e| {
                e.kind() == std::io::ErrorKind::PermissionDenied
                    || matches!(e.raw_os_error(), Some(1 | 5 | 13 | 16 | 32 | 33))
            });
            if locked {
                self.unlocked.remove(&name);
                let polls = self
                    .locked
                    .get(&name)
                    .filter(|(t, _)| *t == mt)
                    .map(|(_, p)| p + 1)
                    .unwrap_or(1);
                self.locked.insert(name.clone(), (mt, polls));
                if polls >= 2 {
                    active.insert(id.into(), if mt == 0. { now as f64 } else { mt });
                }
            } else {
                self.locked.remove(&name);
                self.unlocked.insert(name, (mt, now));
            }
        }
        active
    }
    pub fn collect(
        &mut self,
        base: &Path,
        config: &Value,
        now: i64,
        official: Value,
    ) -> CollectedData {
        let provider = self.reader.read(base, now, 0, official);
        self.collect_with_provider(base, config, now, provider)
    }
    fn collect_with_provider(
        &mut self,
        base: &Path,
        config: &Value,
        now: i64,
        provider: Value,
    ) -> CollectedData {
        let settings = self.settings(base);
        let locks = self.active_locks(base, now);
        let rows = self.summaries(base, now);
        let history = self.history(base);
        let headless = self.headless(base, now);
        let mut ids: Vec<String> = locks.keys().cloned().collect();
        ids.sort();
        let mut insert = |id: &str| {
            if !ids.iter().any(|x| x == id) {
                ids.push(id.into());
            }
        };
        for row in &rows {
            if ts(&row["last_modified_time"]) >= now - WEEK {
                insert(s(&row["conversation_id"]));
            }
        }
        let brain = base.join("brain");
        if let Ok(st) = fs::metadata(&brain) {
            if mtime(&st) != self.brain_mt
                || now - self.brain_checked >= 30_000
                || self.brain_ids.is_empty()
            {
                self.brain_ids = files(&brain)
                    .iter()
                    .filter(|p| {
                        signature(&p.join(".system_generated/logs/transcript.jsonl"))
                            .is_some_and(|(t, _)| t >= (now - WEEK) as f64)
                    })
                    .map(|p| p.file_name().unwrap_or_default().to_string_lossy().into())
                    .collect();
                self.brain_mt = mtime(&st);
                self.brain_checked = now;
            }
            for id in &self.brain_ids {
                insert(id);
            }
        }
        let mut lock_keys: Vec<_> = locks.iter().collect();
        lock_keys.sort_by_key(|(id, _)| *id);
        let mut recent = false;
        let lock_sig: Vec<_> = lock_keys
            .iter()
            .map(|(id, mt)| {
                let sig = signature(
                    &base
                        .join("brain")
                        .join(id)
                        .join(".system_generated/logs/transcript.jsonl"),
                );
                if sig.is_some_and(|(t, _)| now as f64 - t < 90_000.) {
                    recent = true;
                }
                format!("{id}:{mt}:{sig:?}")
            })
            .collect();
        let key = format!(
            "{:?}|{:?}|{}|{:?}|{}|{:?}|{}|{}|{}|{}|{}",
            self.settings.as_ref().map(|(sig, _)| sig),
            self.db_key,
            self.source_error,
            self.history_key,
            self.brain_mt,
            lock_sig,
            pick(&[
                &config["agyFiveHourLimitM"],
                &config["fiveHourLimitM"],
                &json!(25)
            ]),
            pick(&[
                &config["agySevenDayLimitM"],
                &config["sevenDayLimitM"],
                &json!(100)
            ]),
            json!([
                provider["state"],
                truthy(&provider["exhausted"]),
                pick(&[&provider["resetAt"], &json!(0)]),
                pick(&[&provider["lastResetAt"], &json!(0)])
            ]),
            provider["officialApi"],
            now.div_euclid(if recent { 5000 } else { SLOT })
        );
        if let Some((prev, result)) = &self.result {
            if *prev == key {
                let mut out = result.clone();
                out.quota["providerStatus"] = provider;
                return out;
            }
        }
        let mut sessions = vec![];
        let mut daily = json!({});
        let mut slots = json!({});
        let null = Value::Null;
        for id in ids {
            let row = rows
                .iter()
                .find(|r| s(&r["conversation_id"]) == id)
                .unwrap_or(&null);
            let hist = history.get(&id).unwrap_or(&null);
            let tr = self.parse_transcript(base, &id, now);
            aggregate(&mut daily, &tr["dailyTokens"]);
            aggregate(&mut slots, &tr["slotTokens"]);
            let workspace = parse_workspace_uri(s(&row["workspace_uris"]), s(&hist["workspace"]));
            let project = if workspace.is_empty() {
                "Workspace General"
            } else {
                workspace
                    .trim_end_matches(['\\', '/'])
                    .rsplit(['\\', '/'])
                    .next()
                    .unwrap_or("")
            };
            let title = pick(&[
                &json!(s(&row["title"]).trim()),
                &json!(cut(s(&tr["lastUserPrompt"]), 65)),
                &json!(cut(s(&hist["lastPrompt"]), 65)),
                &json!(format!("Sesión AGY {}", cut(&id, 8))),
            ]);
            let idle = n(&row["not_fully_idle"]) == 1.;
            let sub = truthy(&row["parent_conversation_id"]);
            let children: Vec<_> = rows
                .iter()
                .filter(|r| s(&r["parent_conversation_id"]) == id)
                .collect();
            let running: Vec<_> = children
                .iter()
                .filter(|r| {
                    n(&r["killed"]) != 1.
                        && (r["status"] == "CASCADE_RUN_STATUS_RUNNING"
                            || n(&r["not_fully_idle"]) == 1.)
                })
                .collect();
            let bg = !tr["activeBgTask"].is_null()
                && (row.is_null()
                    || idle
                    || now
                        - (n(&pick(&[
                            &tr["activeBgTask"]["startedAt"],
                            &tr["lastActivityAt"],
                        ])) as i64)
                        < 15_000);
            let work = idle || !running.is_empty() || bg;
            let locked = locks.contains_key(&id);
            let activity = n(&tr["lastActivityAt"]);
            let state = if locked {
                if tr["transcriptState"] == "waiting_approval" {
                    "waiting_approval"
                } else if row["status"] == "CASCADE_RUN_STATUS_RUNNING"
                    || work
                    || truthy(&tr["isStreamingIncomplete"])
                    || (tr["transcriptState"] == "running"
                        && (row.is_null() || idle || now as f64 - activity < 15_000.))
                {
                    "running"
                } else {
                    "waiting_input"
                }
            } else if (row["status"] == "CASCADE_RUN_STATUS_RUNNING"
                || work
                || truthy(&tr["isStreamingIncomplete"]))
                && !tr.is_null()
                && now as f64 - activity < 45_000.
            {
                "running"
            } else {
                "closed"
            };
            let interrupted = truthy(&tr["lastErrorText"]) && state == "waiting_input";
            let updated = (ts(&row["last_modified_time"]) as f64)
                .max(activity)
                .max(*locks.get(&id).unwrap_or(&0.));
            let count = if !running.is_empty() {
                running.len()
            } else if idle {
                1
            } else {
                0
            }; // activeBgTasksCount está ausente en el JS.
            let action = if state == "running" {
                if !tr["currentToolCall"].is_null() {
                    format!(
                        "{}{}",
                        s(&tr["currentToolCall"]["name"]),
                        if truthy(&tr["currentToolCall"]["detail"]) {
                            format!(": {}", s(&tr["currentToolCall"]["detail"]))
                        } else {
                            String::new()
                        }
                    )
                } else if truthy(&tr["isStreamingIncomplete"]) {
                    format!(
                        "🧠 Generando{}",
                        if truthy(&tr["lastThinkingTitle"]) {
                            format!(": {}", s(&tr["lastThinkingTitle"]))
                        } else {
                            " respuesta / código...".into()
                        }
                    )
                } else if !tr["activeBgTask"].is_null() {
                    format!(
                        "⏳ Background: {}",
                        if truthy(&tr["activeBgTask"]["detail"]) {
                            s(&tr["activeBgTask"]["detail"])
                        } else {
                            "comando en segundo plano"
                        }
                    )
                } else if !running.is_empty() {
                    format!(
                        "🤖 Subagente ({}): {}",
                        running.len(),
                        cut(
                            if s(&running[0]["title"]).trim().is_empty() {
                                "activo"
                            } else {
                                s(&running[0]["title"]).trim()
                            },
                            60
                        )
                    )
                } else if idle {
                    "⏳ Ejecutando tarea o comando en segundo plano...".into()
                } else {
                    String::new()
                }
            } else if state == "waiting_approval" && truthy(&tr["pendingQuestion"]) {
                format!("Pregunta: {}", s(&tr["pendingQuestion"]))
            } else if interrupted {
                format!("⚠️ {}", s(&tr["lastErrorText"]))
            } else {
                String::new()
            };
            if locked || state != "closed" || now as f64 - updated < DAY as f64 {
                sessions.push(json!({"id":format!("agy:{id}"),"sessionId":id,"provider":"agy","providerLabel":if sub {"AGY Sub"} else {"AGY"},"model":settings["model"],"surface":pick(&[&row["source"],&json!("cli")]),"isOpen":locked || state=="running","isSubagent":sub,"isHeadless":headless.contains(&id),"parentConversationId":pick(&[&row["parent_conversation_id"],&Value::Null]),"state":state,"stateLabel":match state {"waiting_approval"=>"Permiso","waiting_input"=>if interrupted {"Error"} else {"Lista"},"running"=>"Activa",_=>"Cerrada"},"subagentsCount":children.len(),"backgroundTasksCount":count,"title":title,"projectName":project,"workspace":workspace,"updatedAt":updated,"stepCount":pick(&[&tr["stepCount"],&row["step_count"],&json!(0)]),"turns":n(&tr["turns"]),"lastMessage":pick(&[&tr["pendingQuestion"],&tr["lastAssistantText"],&row["preview"],&tr["lastUserPrompt"],&json!("")]),"currentAction":action,"tokens":{"input":n(&tr["inputTokens"]),"cacheRead":n(&tr["cacheReadTokens"]),"cacheWrite":0,"output":n(&tr["outputTokens"]),"total":n(&tr["totalTokens"]),"effective":n(&tr["effectiveTokens"]),"turns":n(&tr["turns"])}}));
            }
        }
        let priority = |v: &Value| match s(&v["state"]) {
            "waiting_approval" => 0,
            "waiting_input" => 1,
            "running" => 2,
            _ => 3,
        };
        sessions.sort_by(|a, b| {
            truthy(&b["isOpen"])
                .cmp(&truthy(&a["isOpen"]))
                .then(priority(a).cmp(&priority(b)))
                .then(n(&b["updatedAt"]).total_cmp(&n(&a["updatedAt"])))
        });
        let quota = self.build_quota(&slots, &settings, config, &provider, now);
        let result = CollectedData {
            source_error: self.source_error,
            sessions,
            daily_tokens: daily,
            model_tokens: json!({}),
            quota,
        };
        self.result = Some((key, result.clone()));
        result
    }
    pub fn build_quota(
        &mut self,
        slots: &Value,
        settings: &Value,
        config: &Value,
        provider: &Value,
        now: i64,
    ) -> Value {
        let current = now.div_euclid(SLOT);
        let limit = |key: &str, fallback: &str, default: f64| {
            let v = if config[key].is_null() {
                &config[fallback]
            } else {
                &config[key]
            };
            let x = n(v);
            (if x == 0. { default } else { x }) * 1_000_000.
        };
        let limit5 = limit("agyFiveHourLimitM", "fiveHourLimitM", 25.);
        let limit7 = limit("agySevenDayLimitM", "sevenDayLimitM", 100.);
        let reset = n(&pick(&[&provider["lastResetAt"], &provider["resetAt"]])) as i64;
        let reset_slot = if reset != 0
            && provider["window"] == "5h"
            && !truthy(&provider["exhausted"])
            && now >= reset
            && now - reset < 18_000_000
        {
            Some(reset.div_euclid(SLOT))
        } else {
            None
        };
        let mut five = bucket();
        let mut since = bucket();
        let mut one = bucket();
        let mut seven = bucket();
        let pool_limit = {
            let x = n(&config["agyPoolLimitM"]);
            if x == 0. {
                330.
            } else {
                x
            }
        } * 1_000_000.;
        let anchor = if provider["window"] == "7d" && n(&provider["resetAt"]) > 0. {
            n(&provider["resetAt"]) as i64
        } else {
            ts(&json!("2026-11-05T22:29:06-03:00"))
        };
        let start = anchor + (now - anchor).div_euclid(WEEK) * WEEK;
        let end = start + WEEK;
        let mut pool = 0.;
        for (key, b) in slots.as_object().into_iter().flatten() {
            let Ok(slot) = key.parse::<i64>() else {
                continue;
            };
            let diff = current - slot;
            if slot * SLOT + SLOT > start && slot * SLOT <= now {
                pool += n(&b["total"]);
            }
            if diff < 0 {
                continue;
            }
            if diff <= 672 {
                add(&mut seven, b);
            }
            if diff <= 20 {
                add(&mut five, b);
                if reset_slot.is_some_and(|r| slot >= r) {
                    add(&mut since, b);
                }
            }
            if diff <= 4 {
                add(&mut one, b);
            }
        }
        let active = if reset_slot.is_some() {
            since
        } else {
            five.clone()
        };
        let official = &provider["officialApi"];
        let weekly = &official["weekly"];
        let fh = &official["fiveHour"];
        let mut five_pct = if fh.is_null() {
            Value::Null
        } else {
            fh["usedPctRounded"].clone()
        };
        let mut five_reset = pick(&[&fh["resetAt"], &Value::Null]);
        let exact = pool / pool_limit.max(1.) * 100.;
        let mut seven_pct = exact.round().min(100.);
        let mut weekly_reset = end;
        if truthy(&provider["exhausted"]) {
            if provider["window"] == "7d" {
                seven_pct = 100.;
                if truthy(&provider["resetAt"]) {
                    weekly_reset = n(&provider["resetAt"]) as i64;
                }
            } else if provider["window"] == "5h" {
                five_pct = json!(100);
                if truthy(&provider["resetAt"]) {
                    five_reset = provider["resetAt"].clone();
                }
            }
        }
        let sample = if truthy(&official["available"]) {
            n(&official["fetchedAt"]) as i64
        } else {
            now
        };
        self.samples
            .insert(sample, json!({"t":sample,"fh":five_pct,"sd":seven_pct}));
        self.samples.retain(|t, _| now - t <= DAY);
        let mut history:Vec<Value>=(0..24).rev().map(|h|{let t=(current-h*4)*SLOT;let sample=self.samples.range(..=t).next_back().filter(|(time,_)|t-**time<3_600_000).map(|(_,v)|v);json!({"t":t,"fh":sample.map(|v|v["fh"].clone()).unwrap_or(Value::Null),"sd":sample.map(|v|v["sd"].clone()).unwrap_or(Value::Null)})}).collect();
        history[23] = json!({"t":now,"fh":five_pct,"sd":seven_pct});
        json!({"available":true,"source":if truthy(&provider["exhausted"]) {"provider-error"} else if !weekly.is_null() || !fh.is_null() {"google-api"} else {"provider-logs"},"estimated":true,"model":settings["model"],"gcpProject":pick(&[&official["projectId"],&settings["gcpProject"]]),"gcpLocation":pick(&[&official["region"],&settings["gcpLocation"]]),"userTier":pick(&[&official["userTier"],&json!("")]),"fiveHourPct":five_pct,"sevenDayPct":seven_pct,"sevenDayPctExact":(exact*10.).round()/10.,"officialWeekly":weekly,"officialFiveHour":fh,"estimatedFiveHourPct":(n(&active["effective"])/limit5.max(1.)*100.).round().min(100.),"estimatedSevenDayPct":(n(&seven["effective"])/limit7.max(1.)*100.).round().min(100.),"fiveHour":active,"rollingFiveHour":five,"sevenDay":seven,"oneHour":one,"burnRatePerHour":if n(&one["total"])>0. {n(&one["total"])} else {(n(&five["total"])/5.).round()},"cacheHitPct":if n(&seven["total"])>0. {(n(&seven["cacheRead"])/n(&seven["total"])*100.).round()} else {0.},"pool":{"tokens":pool,"limit":pool_limit,"startAt":start,"resetAt":end},"limit5hM":(limit5/100_000.).round()/10.,"configuredLimit5hM":(limit5/1_000_000.).round(),"limit7dM":(limit7/1_000_000.).round(),"nextFiveHourResetAt":five_reset,"nextWeeklyResetAt":weekly_reset,"providerStatus":provider,"updatedAt":pick(&[&official["fetchedAt"],&json!(now)]),"officialStale":truthy(&official["stale"]),"history":history})
    }
}
fn parse_workspace_uri(raw: &str, fallback: &str) -> String {
    if let Ok(Value::Array(arr)) = crate::js::from_str::<Value>(raw) {
        if let Some(uri) = arr.first().and_then(Value::as_str) {
            let uri = re(r"(?i)^file:///").replace(uri, "");
            let bytes = uri.as_bytes();
            if bytes.iter().enumerate().any(|(i, b)| {
                *b == b'%'
                    && (i + 2 >= bytes.len()
                        || !bytes[i + 1].is_ascii_hexdigit()
                        || !bytes[i + 2].is_ascii_hexdigit())
            }) {
                return fallback.into();
            }
            if let Ok(decoded) = urlencoding::decode(&uri) {
                return decoded.replace('/', "\\");
            }
        }
    }
    fallback.into()
}
#[cfg(test)]
mod tests;
