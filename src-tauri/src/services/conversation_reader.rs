use crate::config::{text, truthy};
use crate::services::leveldb_wal::unpack_level_db_wal;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, VecDeque},
    fs,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

const CACHE_MAX: usize = 50;

struct BoundedCache<V> {
    order: VecDeque<PathBuf>,
    map: HashMap<PathBuf, V>,
}

impl<V> Default for BoundedCache<V> {
    fn default() -> Self {
        Self {
            order: VecDeque::new(),
            map: HashMap::new(),
        }
    }
}

impl<V> BoundedCache<V> {
    fn get(&self, key: &Path) -> Option<&V> {
        self.map.get(key)
    }

    fn set(&mut self, key: PathBuf, value: V) {
        if self.map.remove(&key).is_some() {
            self.order.retain(|k| k != &key);
        }
        self.order.push_back(key.clone());
        self.map.insert(key, value);
        while self.map.len() > CACHE_MAX {
            if let Some(oldest) = self.order.pop_front() {
                self.map.remove(&oldest);
            } else {
                break;
            }
        }
    }
}

struct CachedConversation {
    key: String,
    messages: Vec<Value>,
}

#[derive(Clone)]
struct DecodedDesktopConv {
    val: Value,
    updated_at: i64,
}

struct CachedDesktopWal {
    key: String,
    conversations: HashMap<String, DecodedDesktopConv>,
}

#[derive(Default)]
struct ReaderCache {
    conversation: BoundedCache<CachedConversation>,
    desktop_wal: BoundedCache<CachedDesktopWal>,
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn file_signature(file: &Path) -> String {
    match fs::metadata(file) {
        Ok(stat) => {
            let mtime = stat
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let btime = stat
                .created()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let (ino, _) = super::project_usage::file_ino_and_dev(file, &stat);
            format!(
                "{}:{}:{}:{}:{}",
                file.display(),
                mtime,
                stat.len(),
                ino,
                btime
            )
        }
        Err(_) => format!("{}:missing", file.display()),
    }
}

fn parse_date_ms(s: &str) -> Option<i64> {
    crate::js::date_parse(s)
}

fn timestamp_ms(v: &Value) -> i64 {
    if v.is_null() {
        return 0;
    }
    if let Some(n) = super::runtime::js_number(v).filter(|&n| n != 0.0) {
        return n as i64;
    }
    if let Some(s) = v.as_str() {
        if let Some(ts) = parse_date_ms(s) {
            return ts;
        }
    }
    0
}

fn utf16_slice(s: &str, max_units: usize) -> String {
    String::from_utf16_lossy(&s.encode_utf16().take(max_units).collect::<Vec<_>>())
}

fn path_basename(p: &str) -> String {
    #[cfg(windows)]
    let p = if p.as_bytes().get(1) == Some(&b':') && p.as_bytes()[0].is_ascii_alphabetic() {
        &p[2..]
    } else {
        p
    };
    let trimmed = p.trim_end_matches(['/', '\\']);
    trimmed.rsplit(['/', '\\']).next().unwrap_or("").to_string()
}

static USER_REQ_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?is)<USER_REQUEST>\s*(.*?)\s*</USER_REQUEST>").unwrap());
static CONTEXT_SUMMARY_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?is)<CONTEXT_SUMMARY>.*?</CONTEXT_SUMMARY>").unwrap());
static AGY_QUOTA_ERR_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)(?:RESOURCE_EXHAUSTED|Quota pool exhausted|quota.{0,32}(?:exhausted|limit reached)|(?:exhausted|limit reached).{0,32}quota)",
    )
    .unwrap()
});
static CMD_MSG_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?is)<command-message>.*?</command-message>").unwrap());
static SYS_REM_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?is)<system-reminder>.*?</system-reminder>").unwrap());
static SAFE_ID_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"[^a-zA-Z0-9_-]").unwrap());
static AGY_PREFIX_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)^agy:").unwrap());
static CLAUDE_PREFIX_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)^claude:").unwrap());
static CLAUDE_APP_PREFIX_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)^claude-app:").unwrap());

pub fn clean_agy_user_prompt(raw_content: &Value) -> String {
    let Some(raw) = raw_content.as_str() else {
        return String::new();
    };
    if raw.is_empty() {
        return String::new();
    }
    if let Some(caps) = USER_REQ_RE.captures(raw) {
        if let Some(m) = caps.get(1) {
            if !m.as_str().is_empty() {
                return m.as_str().trim().to_string();
            }
        }
    }
    let without_context = CONTEXT_SUMMARY_RE.replace_all(raw, "").trim().to_string();
    if !without_context.is_empty() {
        without_context
    } else {
        utf16_slice(raw.trim(), 600)
    }
}

fn pick_truthy<'a>(obj: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    for &k in keys {
        if let Some(v) = obj.get(k) {
            if truthy(v) {
                return Some(v);
            }
        }
    }
    None
}

fn parse_tool_args(tc: &Value) -> Value {
    let raw = pick_truthy(tc, &["arguments", "args", "input"])
        .cloned()
        .unwrap_or_else(|| json!({}));
    if let Some(s) = raw.as_str() {
        crate::js::from_str::<Value>(s).unwrap_or_else(|_| json!({ "raw": s }))
    } else if raw.is_object() {
        raw
    } else {
        json!({})
    }
}

pub fn summarize_tool_call(tc: &Value) -> Option<Value> {
    if !tc.is_object() {
        return None;
    }
    let name = pick_truthy(tc, &["name", "ToolName", "tool_name"])
        .cloned()
        .unwrap_or_else(|| json!("tool"));
    let args = parse_tool_args(tc);
    let detail = if let Some(cmd) = pick_truthy(&args, &["CommandLine", "command"]) {
        utf16_slice(&text(cmd), 120)
    } else if let Some(p) = pick_truthy(&args, &["Path", "file_path", "path"]) {
        path_basename(&text(p))
    } else if let Some(q) = pick_truthy(&args, &["query", "Query"]) {
        utf16_slice(&text(q), 80)
    } else if let Some(ts) = pick_truthy(&args, &["toolSummary"]) {
        utf16_slice(&text(ts), 80)
    } else {
        String::new()
    };
    Some(json!({
        "name": name,
        "detail": detail,
    }))
}

pub fn is_agy_quota_error(text_str: &str) -> bool {
    AGY_QUOTA_ERR_RE.is_match(text_str)
}

pub fn extract_claude_blocks(content: &Value) -> (String, Vec<Value>, bool) {
    let mut text_parts = Vec::new();
    let mut tools = Vec::new();
    let mut is_tool_result_only = false;

    if let Some(s) = content.as_str() {
        let without_cmd = CMD_MSG_RE.replace_all(s, "");
        let clean = SYS_REM_RE.replace_all(&without_cmd, "").trim().to_string();
        if !clean.is_empty() {
            text_parts.push(clean);
        }
    } else if let Some(arr) = content.as_array() {
        let mut has_tool_result = false;
        for block in arr {
            if !block.is_object() {
                continue;
            }
            let btype = block.get("type").and_then(Value::as_str).unwrap_or("");
            if btype == "text" {
                if let Some(t) = block.get("text").and_then(Value::as_str) {
                    let clean = SYS_REM_RE.replace_all(t, "").trim().to_string();
                    if !clean.is_empty() {
                        text_parts.push(clean);
                    }
                }
            } else if btype == "tool_use" {
                if let Some(summarized) = summarize_tool_call(&json!({
                    "name": block.get("name").cloned().unwrap_or(Value::Null),
                    "input": block.get("input").cloned().unwrap_or(Value::Null),
                })) {
                    tools.push(summarized);
                }
            } else if btype == "tool_result" {
                has_tool_result = true;
            }
        }
        if has_tool_result && text_parts.is_empty() {
            is_tool_result_only = true;
        }
    }

    (
        text_parts.join("\n\n").trim().to_string(),
        tools,
        is_tool_result_only,
    )
}

fn non_empty_lines(raw: &str) -> Vec<&str> {
    raw.split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .filter(|l| !l.is_empty())
        .collect()
}

pub struct ConversationReader {
    claude_home: PathBuf,
    agy_root: PathBuf,
    desktop_app_dir: PathBuf,
    cache: Mutex<ReaderCache>,
}

impl Default for ConversationReader {
    fn default() -> Self {
        let home = dirs::home_dir().unwrap_or_default();
        let agy_root = home.join(".gemini/antigravity-cli");
        let desktop_app_dir = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData/Roaming"))
            .join("Claude");
        Self::at(home, agy_root, desktop_app_dir)
    }
}

impl ConversationReader {
    pub fn at(claude_home: PathBuf, agy_root: PathBuf, desktop_app_dir: PathBuf) -> Self {
        Self {
            claude_home,
            agy_root,
            desktop_app_dir,
            cache: Mutex::new(ReaderCache::default()),
        }
    }

    pub fn read_agy_conversation(&self, conv_id: &str, limit: usize) -> Vec<Value> {
        let stripped = AGY_PREFIX_RE.replace(conv_id, "");
        let safe_id = SAFE_ID_RE.replace_all(&stripped, "").to_string();
        if safe_id.is_empty() {
            return Vec::new();
        }

        let logs_dir = self
            .agy_root
            .join("brain")
            .join(&safe_id)
            .join(".system_generated")
            .join("logs");
        let compact_path = logs_dir.join("transcript.jsonl");
        let full_path = logs_dir.join("transcript_full.jsonl");

        if !compact_path.exists() {
            return Vec::new();
        }

        let cache_key = format!(
            "{}|{}|{}",
            file_signature(&compact_path),
            file_signature(&full_path),
            limit
        );
        {
            let guard = self.cache.lock();
            if let Some(cached) = guard.conversation.get(&compact_path) {
                if cached.key == cache_key {
                    return cached.messages.clone();
                }
            }
        }

        let Ok(raw_compact) = fs::read_to_string(&compact_path) else {
            return Vec::new();
        };
        let lines = non_empty_lines(&raw_compact);
        let mut full_lines: Option<Vec<String>> = None;

        let mut messages: Vec<Value> = Vec::new();
        let start_idx = lines.len().saturating_sub(220);

        for (i, &line) in lines.iter().enumerate().skip(start_idx) {
            let Ok(mut step) = crate::js::from_str::<Value>(line) else {
                continue;
            };
            if !step.is_object() {
                continue;
            }

            let is_content_truncated = step
                .get("truncated_fields")
                .and_then(Value::as_array)
                .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some("content")));

            if is_content_truncated && full_path.exists() {
                if full_lines.is_none() {
                    full_lines = Some(
                        fs::read_to_string(&full_path)
                            .map(|s| {
                                non_empty_lines(&s)
                                    .into_iter()
                                    .map(str::to_string)
                                    .collect()
                            })
                            .unwrap_or_default(),
                    );
                }
                if let Some(ref fl) = full_lines {
                    if let Some(fline) = fl.get(i) {
                        if let Ok(full_step) = crate::js::from_str::<Value>(fline) {
                            if truthy(&full_step["content"]) {
                                step["content"] = full_step["content"].clone();
                            }
                        }
                    }
                }
            }

            let now = now_ms();
            let ts = if truthy(&step["created_at"]) {
                step["created_at"]
                    .as_str()
                    .and_then(parse_date_ms)
                    .filter(|&t| t != 0)
                    .unwrap_or(now)
            } else {
                now
            };

            let step_type = step.get("type").and_then(Value::as_str).unwrap_or("");
            let step_idx = match step.get("step_index") {
                Some(v) if !v.is_null() => text(v),
                _ => i.to_string(),
            };

            if step_type == "USER_INPUT" {
                let txt = clean_agy_user_prompt(&step["content"]);
                if txt.is_empty() {
                    continue;
                }
                messages.push(json!({
                    "id": format!("agy-u-{step_idx}"),
                    "role": "user",
                    "text": txt,
                    "tools": [],
                    "timestamp": ts,
                }));
            } else if step_type == "PLANNER_RESPONSE" {
                let txt = step
                    .get("content")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("")
                    .to_string();
                if is_agy_quota_error(&txt) {
                    continue;
                }
                let mut tools = Vec::new();
                let mut question = Value::Null;

                if let Some(raw_tools) = step.get("tool_calls").and_then(Value::as_array) {
                    for tc in raw_tools {
                        if let Some(summarized) = summarize_tool_call(tc) {
                            tools.push(summarized);
                        }
                        let t_name = pick_truthy(tc, &["name", "ToolName"])
                            .map(text)
                            .unwrap_or_default();
                        if t_name.contains("ask_question") {
                            let args = parse_tool_args(tc);
                            if let Some(q_item) = args
                                .get("questions")
                                .and_then(Value::as_array)
                                .and_then(|a| a.first())
                            {
                                if truthy(&q_item["question"]) {
                                    let options = if q_item["options"].is_array() {
                                        q_item["options"].clone()
                                    } else {
                                        json!([])
                                    };
                                    question = json!({
                                        "text": q_item["question"],
                                        "options": options,
                                    });
                                }
                            }
                        }
                    }
                }

                if txt.is_empty() && tools.is_empty() && question.is_null() {
                    continue;
                }

                let merge_into_prev = messages.last().is_some_and(|prev| {
                    prev["role"] == "assistant"
                        && prev["text"].as_str().unwrap_or("").is_empty()
                        && txt.is_empty()
                        && question.is_null()
                });

                if merge_into_prev {
                    if let Some(prev) = messages.last_mut() {
                        if let Some(prev_tools) =
                            prev.get_mut("tools").and_then(Value::as_array_mut)
                        {
                            prev_tools.extend(tools);
                        }
                        prev["timestamp"] = json!(ts);
                    }
                } else {
                    messages.push(json!({
                        "id": format!("agy-a-{step_idx}"),
                        "role": "assistant",
                        "text": txt,
                        "tools": tools,
                        "question": question,
                        "timestamp": ts,
                    }));
                }
            }
        }

        let start = if limit == 0 {
            0
        } else {
            messages.len().saturating_sub(limit)
        };
        let result = messages[start..].to_vec();
        self.cache.lock().conversation.set(
            compact_path,
            CachedConversation {
                key: cache_key,
                messages: result.clone(),
            },
        );
        result
    }

    fn find_claude_session_jsonl(&self, session_id: &str) -> Option<PathBuf> {
        let stripped = CLAUDE_PREFIX_RE.replace(session_id, "");
        let safe_id = SAFE_ID_RE.replace_all(&stripped, "").to_string();
        if safe_id.is_empty() {
            return None;
        }
        let projects_root = self.claude_home.join(".claude").join("projects");
        if !projects_root.exists() {
            return None;
        }
        let entries = fs::read_dir(&projects_root).ok()?;
        let mut folders: Vec<PathBuf> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
        folders.sort();
        for folder in folders {
            let candidate = folder.join(format!("{safe_id}.jsonl"));
            if candidate.exists() {
                return Some(candidate);
            }
        }
        None
    }

    pub fn read_claude_cli_conversation(&self, session_id: &str, limit: usize) -> Vec<Value> {
        let Some(jsonl_path) = self.find_claude_session_jsonl(session_id) else {
            return Vec::new();
        };

        let cache_key = format!("{}|{}", file_signature(&jsonl_path), limit);
        {
            let guard = self.cache.lock();
            if let Some(cached) = guard.conversation.get(&jsonl_path) {
                if cached.key == cache_key {
                    return cached.messages.clone();
                }
            }
        }

        let Ok(raw) = fs::read_to_string(&jsonl_path) else {
            return Vec::new();
        };
        let lines = non_empty_lines(&raw);
        let mut messages: Vec<Value> = Vec::new();
        let start_idx = lines.len().saturating_sub(260);

        for (i, &line) in lines.iter().enumerate().skip(start_idx) {
            let Ok(entry) = crate::js::from_str::<Value>(line) else {
                continue;
            };
            if !entry.is_object() {
                continue;
            }
            let now = now_ms();
            let ts = if truthy(&entry["timestamp"]) {
                entry["timestamp"]
                    .as_str()
                    .and_then(parse_date_ms)
                    .filter(|&t| t != 0)
                    .unwrap_or(now)
            } else {
                now
            };

            let etype = entry.get("type").and_then(Value::as_str).unwrap_or("");
            if etype == "user" && truthy(&entry["message"]) {
                let (txt, _, is_tool_result_only) =
                    extract_claude_blocks(&entry["message"]["content"]);
                if is_tool_result_only || txt.is_empty() {
                    continue;
                }
                let id = if truthy(&entry["uuid"]) {
                    entry["uuid"].clone()
                } else {
                    json!(format!("cl-u-{i}"))
                };
                messages.push(json!({
                    "id": id,
                    "role": "user",
                    "text": txt,
                    "tools": [],
                    "timestamp": ts,
                }));
            } else if etype == "assistant" && truthy(&entry["message"]) {
                let (txt, tools, _) = extract_claude_blocks(&entry["message"]["content"]);
                if txt.is_empty() && tools.is_empty() {
                    continue;
                }

                let prev_is_assistant = messages
                    .last()
                    .is_some_and(|prev| prev["role"] == "assistant");
                if prev_is_assistant {
                    if let Some(prev) = messages.last_mut() {
                        if !txt.is_empty() {
                            let prev_txt = prev["text"].as_str().unwrap_or("").to_string();
                            if prev_txt.is_empty() || !prev_txt.contains(&txt) {
                                prev["text"] = json!(if prev_txt.is_empty() {
                                    txt
                                } else {
                                    format!("{prev_txt}\n\n{txt}")
                                });
                            }
                        }
                        if !tools.is_empty() {
                            if let Some(prev_tools) =
                                prev.get_mut("tools").and_then(Value::as_array_mut)
                            {
                                prev_tools.extend(tools);
                            }
                        }
                        prev["timestamp"] = json!(ts);
                    }
                } else {
                    let id = if truthy(&entry["uuid"]) {
                        entry["uuid"].clone()
                    } else {
                        json!(format!("cl-a-{i}"))
                    };
                    messages.push(json!({
                        "id": id,
                        "role": "assistant",
                        "text": txt,
                        "tools": tools,
                        "timestamp": ts,
                    }));
                }
            }
        }

        let start = if limit == 0 {
            0
        } else {
            messages.len().saturating_sub(limit)
        };
        let result = messages[start..].to_vec();
        self.cache.lock().conversation.set(
            jsonl_path,
            CachedConversation {
                key: cache_key,
                messages: result.clone(),
            },
        );
        result
    }

    pub fn read_claude_desktop_conversation(&self, uuid: &str, limit: usize) -> Vec<Value> {
        let clean_uuid = CLAUDE_APP_PREFIX_RE.replace(uuid, "").trim().to_string();
        if clean_uuid.is_empty() {
            return Vec::new();
        }

        let idb_dir = self
            .desktop_app_dir
            .join("IndexedDB")
            .join("https_claude.ai_0.indexeddb.leveldb");
        if !idb_dir.exists() {
            return Vec::new();
        }

        let pat = b"o\"\x10conversationUuid";
        let mut best_messages: Vec<Value> = Vec::new();
        let mut best_updated_at: i64 = 0;

        if let Ok(entries) = fs::read_dir(&idb_dir) {
            let mut files: Vec<PathBuf> = entries
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.ends_with(".log"))
                })
                .collect();
            files.sort();

            for log_path in files {
                let key = file_signature(&log_path);
                let cached_conv = {
                    let guard = self.cache.lock();
                    guard
                        .desktop_wal
                        .get(&log_path)
                        .filter(|d| d.key == key)
                        .and_then(|d| d.conversations.get(&clean_uuid).cloned())
                        .map(|c| (true, Some(c)))
                        .or_else(|| {
                            guard
                                .desktop_wal
                                .get(&log_path)
                                .filter(|d| d.key == key)
                                .map(|_| (true, None))
                        })
                };

                let newest = if let Some((_, conv_opt)) = cached_conv {
                    conv_opt
                } else {
                    let mut conversations: HashMap<String, DecodedDesktopConv> = HashMap::new();
                    if let Ok(raw_bytes) = fs::read(&log_path) {
                        for rec in unpack_level_db_wal(&raw_bytes) {
                            let mut search_from = 0;
                            while search_from + pat.len() <= rec.len() {
                                let Some(rel_idx) =
                                    rec[search_from..].windows(pat.len()).position(|w| w == pat)
                                else {
                                    break;
                                };
                                let idx = search_from + rel_idx;
                                search_from = idx + pat.len();
                                if let Some(val) =
                                    crate::collectors::claude_collector::v8::decode(&rec[idx..])
                                {
                                    let Some(conv_uuid) = val
                                        .get("conversationUuid")
                                        .and_then(Value::as_str)
                                        .filter(|s| !s.is_empty())
                                    else {
                                        continue;
                                    };
                                    let tree = if val["tree"].is_object() {
                                        &val["tree"]
                                    } else {
                                        &val
                                    };
                                    let msgs = tree["chat_messages"]
                                        .as_array()
                                        .or_else(|| val["messages"].as_array());
                                    let mut updated_at = timestamp_ms(&val["writtenAt"])
                                        .max(timestamp_ms(&val["fetchedAt"]));
                                    if let Some(arr) = msgs {
                                        for m in arr {
                                            let ts = if truthy(&m["updated_at"]) {
                                                timestamp_ms(&m["updated_at"])
                                            } else {
                                                timestamp_ms(&m["created_at"])
                                            };
                                            updated_at = updated_at.max(ts);
                                        }
                                    }
                                    let should_replace = conversations
                                        .get(conv_uuid)
                                        .is_none_or(|prev| updated_at >= prev.updated_at);
                                    if should_replace {
                                        conversations.insert(
                                            conv_uuid.to_string(),
                                            DecodedDesktopConv {
                                                val: val.clone(),
                                                updated_at,
                                            },
                                        );
                                    }
                                }
                            }
                        }
                    }
                    let found = conversations.get(&clean_uuid).cloned();
                    self.cache
                        .lock()
                        .desktop_wal
                        .set(log_path, CachedDesktopWal { key, conversations });
                    found
                };

                if let Some(newest) = newest {
                    let val = &newest.val;
                    if val["conversationUuid"].as_str() == Some(&clean_uuid) {
                        let tree = if val["tree"].is_object() {
                            &val["tree"]
                        } else {
                            val
                        };
                        let raw_msgs = tree["chat_messages"]
                            .as_array()
                            .or_else(|| val["messages"].as_array())
                            .cloned()
                            .unwrap_or_default();
                        if newest.updated_at >= best_updated_at {
                            best_updated_at = newest.updated_at;
                            best_messages = raw_msgs;
                        }
                    }
                }
            }
        }

        let mut normalized = Vec::new();
        for (i, m) in best_messages.iter().enumerate() {
            if !m.is_object() {
                continue;
            }
            let txt = if let Some(s) = m
                .get("text")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                s.to_string()
            } else if let Some(arr) = m.get("content").and_then(Value::as_array) {
                arr.iter()
                    .filter(|b| b["type"] == "text" && truthy(&b["text"]))
                    .filter_map(|b| b["text"].as_str().map(str::trim))
                    .collect::<Vec<_>>()
                    .join("\n\n")
            } else {
                String::new()
            };
            if txt.is_empty() {
                continue;
            }
            let id = if truthy(&m["uuid"]) {
                m["uuid"].clone()
            } else {
                json!(format!("clapp-{i}"))
            };
            let role = if m["sender"] == "human" {
                "user"
            } else {
                "assistant"
            };
            let now = now_ms();
            let ts = if truthy(&m["created_at"]) {
                let t = parse_date_ms(&text(&m["created_at"])).unwrap_or(0);
                if t != 0 {
                    t
                } else {
                    now
                }
            } else {
                now
            };
            normalized.push(json!({
                "id": id,
                "role": role,
                "text": txt,
                "tools": [],
                "timestamp": ts,
            }));
        }

        let start = if limit == 0 {
            0
        } else {
            normalized.len().saturating_sub(limit)
        };
        normalized[start..].to_vec()
    }

    pub fn messages(&self, id_or_session_id: &str, snapshot_sessions: &[Value]) -> Value {
        let raw = id_or_session_id.trim();
        if raw.is_empty() {
            return json!({
                "ok": false,
                "messages": [],
            });
        }

        let session_meta = snapshot_sessions.iter().find(|s| {
            s.get("id").and_then(Value::as_str) == Some(raw)
                || s.get("sessionId").and_then(Value::as_str) == Some(raw)
        });

        let mut messages = if raw.starts_with("agy:")
            || session_meta.is_some_and(|s| s["provider"] == "agy" && !truthy(&s["isRemote"]))
        {
            let conv_id = session_meta
                .and_then(|s| s.get("sessionId").and_then(Value::as_str))
                .map(str::to_string)
                .unwrap_or_else(|| AGY_PREFIX_RE.replace(raw, "").to_string());
            self.read_agy_conversation(&conv_id, 60)
        } else if raw.starts_with("claude-app:")
            || session_meta.is_some_and(|s| s["surface"] == "app")
        {
            let uuid = session_meta
                .and_then(|s| s.get("sessionId").and_then(Value::as_str))
                .map(str::to_string)
                .unwrap_or_else(|| CLAUDE_APP_PREFIX_RE.replace(raw, "").to_string());
            self.read_claude_desktop_conversation(&uuid, 60)
        } else if raw.starts_with("remote:") || session_meta.is_some_and(|s| truthy(&s["isRemote"]))
        {
            if let Some(meta) = session_meta.filter(|s| truthy(&s["lastMessage"])) {
                let tools = if truthy(&meta["currentAction"]) {
                    json!([{ "name": "status", "detail": meta["currentAction"] }])
                } else {
                    json!([])
                };
                let ts = if truthy(&meta["updatedAt"]) {
                    meta["updatedAt"].clone()
                } else {
                    json!(now_ms())
                };
                vec![json!({
                    "id": format!("{raw}-last"),
                    "role": "assistant",
                    "text": meta["lastMessage"],
                    "tools": tools,
                    "timestamp": ts,
                })]
            } else {
                Vec::new()
            }
        } else {
            let sess_id = session_meta
                .and_then(|s| s.get("sessionId").and_then(Value::as_str))
                .map(str::to_string)
                .unwrap_or_else(|| CLAUDE_PREFIX_RE.replace(raw, "").to_string());
            self.read_claude_cli_conversation(&sess_id, 60)
        };

        if messages.is_empty() {
            if let Some(meta) = session_meta {
                let fallback_text = if truthy(&meta["lastMessage"]) {
                    meta["lastMessage"].clone()
                } else if meta["surface"] == "app" {
                    let label = if truthy(&meta["title"]) {
                        text(&meta["title"])
                    } else {
                        meta.get("sessionId")
                            .map(text)
                            .unwrap_or_else(|| "undefined".into())
                    };
                    json!(format!(
                        "Conversación de Claude Desktop App: \"{label}\". Podés enviar una respuesta abajo para escribir directamente en la ventana de Claude App."
                    ))
                } else if truthy(&meta["title"]) {
                    meta["title"].clone()
                } else {
                    json!("")
                };

                if truthy(&fallback_text) {
                    let tools = if truthy(&meta["currentAction"]) {
                        json!([{ "name": "action", "detail": meta["currentAction"] }])
                    } else {
                        json!([])
                    };
                    let ts = if truthy(&meta["updatedAt"]) {
                        meta["updatedAt"].clone()
                    } else {
                        json!(now_ms())
                    };
                    messages.push(json!({
                        "id": format!("{raw}-fallback"),
                        "role": "assistant",
                        "text": fallback_text,
                        "tools": tools,
                        "timestamp": ts,
                    }));
                }
            }
        }

        let session_val = if let Some(meta) = session_meta {
            let mut map = serde_json::Map::new();
            for k in [
                "id",
                "sessionId",
                "provider",
                "providerLabel",
                "surface",
                "isOpen",
                "state",
                "title",
                "projectName",
                "workspace",
                "pid",
                "currentAction",
            ] {
                if let Some(v) = meta.get(k) {
                    map.insert(k.to_string(), v.clone());
                }
            }
            Value::Object(map)
        } else {
            json!({ "id": raw })
        };

        json!({
            "ok": true,
            "session": session_val,
            "messages": messages,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task8_conversations_reference_from_original_js() {
        let f: Value = serde_json::from_str(include_str!("parity_reference.json")).unwrap();
        let d = tempfile::tempdir().unwrap();
        let cli_dir = d.path().join(".claude/projects/proyecto");
        let agy_dir = d.path().join("agy/brain/test/.system_generated/logs");
        fs::create_dir_all(&cli_dir).unwrap();
        fs::create_dir_all(&agy_dir).unwrap();
        fs::write(
            cli_dir.join("test.jsonl"),
            f["conversations"]["cli"].as_str().unwrap(),
        )
        .unwrap();
        fs::write(
            agy_dir.join("transcript.jsonl"),
            f["conversations"]["agy"].as_str().unwrap(),
        )
        .unwrap();
        let reader = ConversationReader::at(
            d.path().into(),
            d.path().join("agy"),
            d.path().join("desktop"),
        );
        assert_eq!(
            json!(reader.read_agy_conversation("test", 0)),
            f["conversations"]["agyMessages"]
        );
        assert_eq!(
            json!(reader.read_claude_cli_conversation("test", 0)),
            f["conversations"]["cliMessages"]
        );
        assert_eq!(timestamp_ms(&json!(true)), 1);
        let no_pid = reader.messages(
            "remote:x",
            &[json!({"id":"remote:x","isRemote":true,"lastMessage":"listo"})],
        );
        assert!(no_pid["session"].get("pid").is_none());
        assert_eq!(no_pid["messages"][0]["tools"], json!([]));
        for case in f["conversations"]["fallbacks"].as_array().unwrap() {
            let mut actual = reader.messages(
                case["meta"]["id"].as_str().unwrap(),
                &[case["meta"].clone()],
            );
            actual["messages"][0]["timestamp"] = f["now"].clone();
            assert_eq!(actual, case["result"]);
        }
        #[cfg(windows)]
        for case in f["conversations"]["tools"].as_array().unwrap() {
            assert_eq!(summarize_tool_call(&case["tool"]).unwrap(), case["result"]);
        }
    }

    #[test]
    fn clean_agy_user_prompt_and_summarize_tool_call_parity() {
        assert_eq!(
            clean_agy_user_prompt(&json!(
                "<CONTEXT_SUMMARY>ctx</CONTEXT_SUMMARY>\n<USER_REQUEST>\n  Hola mundo \n</USER_REQUEST>"
            )),
            "Hola mundo"
        );
        assert_eq!(
            clean_agy_user_prompt(&json!(
                "<CONTEXT_SUMMARY>viejo</CONTEXT_SUMMARY> Pedido directo"
            )),
            "Pedido directo"
        );
        assert_eq!(clean_agy_user_prompt(&Value::Null), "");

        assert_eq!(
            summarize_tool_call(&json!({
                "name": "run_command",
                "arguments": r#"{"CommandLine":"cargo test --offline"}"#
            })),
            Some(json!({ "name": "run_command", "detail": "cargo test --offline" }))
        );
        assert_eq!(
            summarize_tool_call(&json!({
                "ToolName": "read_file",
                "args": { "Path": r"E:\Repositorios\Personal\widget-ia-tauri\src\server.js" }
            })),
            Some(json!({ "name": "read_file", "detail": "server.js" }))
        );
        assert_eq!(
            summarize_tool_call(&json!({
                "tool_name": "grep",
                "input": { "query": "TODO(port)" }
            })),
            Some(json!({ "name": "grep", "detail": "TODO(port)" }))
        );
    }

    #[test]
    fn read_agy_conversation_handles_truncation_merging_questions_and_quota_filter() {
        let dir = tempfile::tempdir().unwrap();
        let agy_root = dir.path().join("agy");
        let logs = agy_root.join("brain/conv-123/.system_generated/logs");
        fs::create_dir_all(&logs).unwrap();

        let compact_lines = [
            json!({
                "step_index": 0,
                "type": "USER_INPUT",
                "created_at": "2026-10-30T10:00:00Z",
                "truncated_fields": ["content"],
                "content": "<USER_REQUEST>truncado...</USER_REQUEST>"
            }),
            json!({
                "step_index": 1,
                "type": "PLANNER_RESPONSE",
                "created_at": "2026-10-30T10:01:00Z",
                "content": "",
                "tool_calls": [{ "name": "read_file", "args": { "Path": "/a/b/foo.rs" } }]
            }),
            json!({
                "step_index": 2,
                "type": "PLANNER_RESPONSE",
                "created_at": "2026-10-30T10:02:00Z",
                "content": "",
                "tool_calls": [{ "name": "run_command", "args": { "CommandLine": "cargo build" } }]
            }),
            json!({
                "step_index": 3,
                "type": "PLANNER_RESPONSE",
                "created_at": "2026-10-30T10:03:00Z",
                "content": "RESOURCE_EXHAUSTED: Quota pool exhausted"
            }),
            json!({
                "step_index": 4,
                "type": "PLANNER_RESPONSE",
                "created_at": "2026-10-30T10:04:00Z",
                "content": "Necesito confirmar:",
                "tool_calls": [{
                    "name": "ask_question",
                    "args": {
                        "questions": [{
                            "question": "¿Seguimos?",
                            "options": ["Sí", "No"]
                        }]
                    }
                }]
            }),
        ];
        let full_lines = [
            json!({
                "step_index": 0,
                "type": "USER_INPUT",
                "created_at": "2026-10-30T10:00:00Z",
                "content": "<USER_REQUEST>Texto completo desde transcript_full</USER_REQUEST>"
            }),
            compact_lines[1].clone(),
            compact_lines[2].clone(),
            compact_lines[3].clone(),
            compact_lines[4].clone(),
        ];

        fs::write(
            logs.join("transcript.jsonl"),
            compact_lines
                .iter()
                .map(|v| format!("{v}\n"))
                .collect::<String>(),
        )
        .unwrap();
        fs::write(
            logs.join("transcript_full.jsonl"),
            full_lines
                .iter()
                .map(|v| format!("{v}\n"))
                .collect::<String>(),
        )
        .unwrap();

        let reader = ConversationReader::at(
            dir.path().join("home"),
            agy_root,
            dir.path().join("desktop"),
        );
        let res = reader.messages("agy:conv-123", &[]);
        assert_eq!(res["ok"], true);
        let msgs = res["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[0]["id"], "agy-u-0");
        assert_eq!(msgs[0]["text"], "Texto completo desde transcript_full");
        // Steps 1 y 2 se fusionan en un único mensaje de assistant con 2 herramientas
        assert_eq!(msgs[1]["id"], "agy-a-1");
        assert_eq!(msgs[1]["tools"].as_array().unwrap().len(), 2);
        assert_eq!(msgs[1]["tools"][0]["detail"], "foo.rs");
        assert_eq!(msgs[1]["tools"][1]["detail"], "cargo build");
        // Step 3 (429 quota) fue filtrado; step 4 tiene pregunta
        assert_eq!(msgs[2]["id"], "agy-a-4");
        assert_eq!(msgs[2]["question"]["text"], "¿Seguimos?");
        assert_eq!(msgs[2]["question"]["options"], json!(["Sí", "No"]));
    }

    #[test]
    fn read_claude_cli_conversation_merges_assistant_turns_and_skips_tool_results() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let proj_dir = home.join(".claude/projects/demo-proj");
        fs::create_dir_all(&proj_dir).unwrap();

        let lines = [
            json!({
                "type": "user",
                "uuid": "u-1",
                "timestamp": "2026-10-30T12:00:00Z",
                "message": {
                    "content": "<command-message>init</command-message><system-reminder>secret</system-reminder>Hola Claude"
                }
            }),
            json!({
                "type": "assistant",
                "uuid": "a-1",
                "timestamp": "2026-10-30T12:00:05Z",
                "message": {
                    "content": [
                        { "type": "text", "text": "Voy a revisar el archivo." },
                        { "type": "tool_use", "name": "Read", "input": { "file_path": "/src/main.rs" } }
                    ]
                }
            }),
            json!({
                "type": "user",
                "uuid": "u-tool-res",
                "timestamp": "2026-10-30T12:00:06Z",
                "message": {
                    "content": [
                        { "type": "tool_result", "content": "fn main() {}" }
                    ]
                }
            }),
            json!({
                "type": "assistant",
                "uuid": "a-2",
                "timestamp": "2026-10-30T12:00:10Z",
                "message": {
                    "content": [
                        { "type": "text", "text": "Listo, revisado." }
                    ]
                }
            }),
        ];
        fs::write(
            proj_dir.join("sess-abc.jsonl"),
            lines.iter().map(|v| format!("{v}\n")).collect::<String>(),
        )
        .unwrap();

        let reader =
            ConversationReader::at(home, dir.path().join("agy"), dir.path().join("desktop"));
        let res = reader.messages("claude:sess-abc", &[]);
        assert_eq!(res["ok"], true);
        let msgs = res["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0]["id"], "u-1");
        assert_eq!(msgs[0]["text"], "Hola Claude");
        assert_eq!(msgs[1]["id"], "a-1");
        assert_eq!(
            msgs[1]["text"],
            "Voy a revisar el archivo.\n\nListo, revisado."
        );
        assert_eq!(msgs[1]["tools"].as_array().unwrap().len(), 1);
        assert_eq!(msgs[1]["tools"][0]["detail"], "main.rs");
    }

    #[test]
    fn remote_and_fallback_session_messages() {
        let dir = tempfile::tempdir().unwrap();
        let reader = ConversationReader::at(
            dir.path().join("home"),
            dir.path().join("agy"),
            dir.path().join("desktop"),
        );
        assert_eq!(
            reader.messages("   ", &[]),
            json!({ "ok": false, "messages": [] })
        );

        let sessions = vec![
            json!({
                "id": "remote:srv:1",
                "sessionId": "1",
                "provider": "claude",
                "providerLabel": "Claude Remote",
                "surface": "cli",
                "isRemote": true,
                "isOpen": true,
                "state": "waiting_input",
                "title": "Deploy",
                "projectName": "backend",
                "workspace": "/srv/app",
                "pid": null,
                "lastMessage": "¿Reiniciar servicio?",
                "currentAction": "Esperando confirmación",
                "updatedAt": 1760000000000i64
            }),
            json!({
                "id": "claude-app:uuid-999",
                "sessionId": "uuid-999",
                "provider": "claude",
                "providerLabel": "Claude App",
                "surface": "app",
                "isOpen": true,
                "state": "waiting_input",
                "title": "Diseño UI",
                "projectName": "Claude Desktop",
                "workspace": "https://claude.ai/chat/uuid-999",
                "pid": null,
                "currentAction": "",
                "updatedAt": 1760000005000i64
            }),
        ];

        let rem = reader.messages("remote:srv:1", &sessions);
        assert_eq!(rem["ok"], true);
        assert_eq!(rem["messages"][0]["id"], "remote:srv:1-last");
        assert_eq!(rem["messages"][0]["text"], "¿Reiniciar servicio?");
        assert_eq!(
            rem["messages"][0]["tools"],
            json!([{ "name": "status", "detail": "Esperando confirmación" }])
        );

        let app_fb = reader.messages("claude-app:uuid-999", &sessions);
        assert_eq!(app_fb["ok"], true);
        assert_eq!(app_fb["messages"][0]["id"], "claude-app:uuid-999-fallback");
        assert!(app_fb["messages"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Conversación de Claude Desktop App: \"Diseño UI\""));
    }

    #[test]
    fn read_claude_desktop_conversation_from_leveldb_wal() {
        let dir = tempfile::tempdir().unwrap();
        let desktop_dir = dir.path().join("desktop");
        let idb_dir = desktop_dir
            .join("IndexedDB")
            .join("https_claude.ai_0.indexeddb.leveldb");
        fs::create_dir_all(&idb_dir).unwrap();

        // Construir un objeto V8 válido con `o"\x10conversationUuid`
        let mut v8_obj = Vec::new();
        v8_obj.extend_from_slice(b"o\"\x10conversationUuid\"\x08uuid-123");
        v8_obj.extend_from_slice(b"\"\x09writtenAtN");
        v8_obj.extend_from_slice(&(1760000010000.0f64).to_le_bytes());
        v8_obj.extend_from_slice(b"\"\x08messagesA\x02");
        // msg 0: human
        v8_obj.extend_from_slice(
            b"o\"\x04uuid\"\x04m-h1\"\x06sender\"\x05human\"\x04text\"\x0cHola Desktop{\x03",
        );
        // msg 1: assistant
        v8_obj.extend_from_slice(
            b"o\"\x04uuid\"\x04m-a1\"\x06sender\"\x09assistant\"\x04text\"\x0fRespuesta lista{\x03",
        );
        v8_obj.extend_from_slice(b"$\x00\x02{\x03");

        // Envolver en un registro LevelDB WAL tipo 1 (Full)
        let mut wal_rec = vec![0u8; 7];
        wal_rec[4..6].copy_from_slice(&(v8_obj.len() as u16).to_le_bytes());
        wal_rec[6] = 1;
        wal_rec.extend_from_slice(&v8_obj);

        fs::write(idb_dir.join("000003.log"), &wal_rec).unwrap();

        let reader =
            ConversationReader::at(dir.path().join("home"), dir.path().join("agy"), desktop_dir);
        let res = reader.messages("claude-app:uuid-123", &[]);
        assert_eq!(res["ok"], true);
        let msgs = res["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0]["id"], "m-h1");
        assert_eq!(msgs[0]["role"], "user");
        assert_eq!(msgs[0]["text"], "Hola Desktop");
        assert_eq!(msgs[1]["id"], "m-a1");
        assert_eq!(msgs[1]["role"], "assistant");
        assert_eq!(msgs[1]["text"], "Respuesta lista");
    }
}
