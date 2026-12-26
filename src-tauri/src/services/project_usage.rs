use super::ordered_map::OrderedMap;
use crate::config::{number, truthy};
use chrono::{Local, TimeZone, Timelike};
use once_cell::sync::Lazy;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering},
        Arc, Condvar, Mutex,
    },
    time::{Duration as StdDuration, UNIX_EPOCH},
};

pub const DAY_MS: i64 = 24 * 3600 * 1000;
pub const SIX_MONTHS_DAYS: i64 = 183;
pub const STREAM_CHUNK_BYTES: usize = 64 * 1024;
pub const MAX_LINE_CARRY_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_SEEN_IDS_PER_FILE: usize = 2500;
pub const DEFAULT_MAX_CACHED_FILES: usize = 2500;
pub const CACHE_SCHEMA_VERSION: i64 = 1;
pub const DEFAULT_CACHE_SAVE_THROTTLE_MS: i64 = 30 * 1000;
pub const MAX_PERSISTED_SEEN_GROUPS_PER_FILE: usize = 250;
pub const FILE_HEAD_HASH_BYTES: usize = 128;
pub const PRICES_AS_OF: &str = "2026-10-30";

static EMPTY_TEMPLATE: Lazy<Value> = Lazy::new(|| {
    crate::js::from_str(include_str!("project_usage_empty.json")).expect("valid empty template")
});

pub fn default_model_prices() -> Value {
    EMPTY_TEMPLATE["pricing"]["models"].clone()
}

pub fn default_family_prices() -> Value {
    EMPTY_TEMPLATE["pricing"]["families"].clone()
}

fn js_round(val: f64) -> f64 {
    (val + 0.5).floor()
}

fn js_num(val: f64) -> Value {
    if val.is_finite() && val.fract() == 0.0 && val >= i64::MIN as f64 && val <= i64::MAX as f64 {
        json!(val as i64)
    } else {
        json!(val)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Tokens {
    pub input: f64,
    pub output: f64,
    #[serde(rename = "cacheRead")]
    pub cache_read: f64,
    #[serde(rename = "cacheWrite")]
    pub cache_write: f64,
    #[serde(rename = "cacheWrite5m")]
    pub cache_write5m: f64,
    #[serde(rename = "cacheWrite1h")]
    pub cache_write1h: f64,
    pub total: f64,
}

impl Tokens {
    pub fn to_value(self) -> Value {
        let mut value = json!({
            "input": self.input,
            "output": self.output,
            "cacheRead": self.cache_read,
            "cacheWrite": self.cache_write,
            "cacheWrite5m": self.cache_write5m,
            "cacheWrite1h": self.cache_write1h,
            "total": self.total,
        });
        crate::js::normalize(&mut value);
        value
    }
}

pub fn empty_tokens() -> Tokens {
    Tokens::default()
}

pub fn resolve_cache_write_breakdown_value(src: &Value) -> (f64, f64, f64) {
    if !src.is_object() {
        return (0.0, 0.0, 0.0);
    }
    let raw_write = number(&src["cacheWrite"]).unwrap_or(0.0).max(0.0);
    let write_1h = number(&src["cacheWrite1h"]).unwrap_or(0.0).max(0.0);
    let explicit_5m = src.get("cacheWrite5m").and_then(number).map(|n| n.max(0.0));
    let write_5m = match explicit_5m {
        Some(e5) => e5 + (raw_write - (e5 + write_1h)).max(0.0),
        None => (raw_write - write_1h).max(0.0),
    };
    let cache_write = raw_write.max(write_5m + write_1h);
    (write_5m, write_1h, cache_write)
}

pub fn sanitize_tokens(src: &Value) -> Tokens {
    let mut t = Tokens::default();
    if src.is_object() {
        add_tokens_from_value(&mut t, src, 1);
    }
    t
}

pub fn add_tokens_from_value(target: &mut Tokens, src: &Value, sign: i64) {
    if !src.is_object() {
        return;
    }
    let input = (number(&src["input"]).unwrap_or(0.0)) * sign as f64;
    let output = (number(&src["output"]).unwrap_or(0.0)) * sign as f64;
    let cache_read = (number(&src["cacheRead"]).unwrap_or(0.0)) * sign as f64;
    let (write_5m, write_1h, cache_write) = resolve_cache_write_breakdown_value(src);

    target.input = (target.input + input).max(0.0);
    target.output = (target.output + output).max(0.0);
    target.cache_read = (target.cache_read + cache_read).max(0.0);
    target.cache_write = (target.cache_write + cache_write * sign as f64).max(0.0);
    target.cache_write5m = (target.cache_write5m + write_5m * sign as f64).max(0.0);
    target.cache_write1h = (target.cache_write1h + write_1h * sign as f64).max(0.0);
    target.total = target.input + target.output + target.cache_read + target.cache_write;
}

pub fn add_tokens(target: &mut Tokens, src: &Tokens, sign: i64) {
    let raw_write = src.cache_write.max(0.0);
    let write_1h = src.cache_write1h.max(0.0);
    let e5 = src.cache_write5m.max(0.0);
    let write_5m = e5 + (raw_write - (e5 + write_1h)).max(0.0);
    let cache_write = raw_write.max(write_5m + write_1h);

    target.input = (target.input + src.input * sign as f64).max(0.0);
    target.output = (target.output + src.output * sign as f64).max(0.0);
    target.cache_read = (target.cache_read + src.cache_read * sign as f64).max(0.0);
    target.cache_write = (target.cache_write + cache_write * sign as f64).max(0.0);
    target.cache_write5m = (target.cache_write5m + write_5m * sign as f64).max(0.0);
    target.cache_write1h = (target.cache_write1h + write_1h * sign as f64).max(0.0);
    target.total = target.input + target.output + target.cache_read + target.cache_write;
}

pub fn local_day_key(ts: i64) -> String {
    Local
        .timestamp_millis_opt(ts)
        .single()
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| "1970-01-01".to_string())
}

pub fn start_of_local_day_ms(ts: i64) -> i64 {
    Local
        .timestamp_millis_opt(ts)
        .single()
        .and_then(|d| d.date_naive().and_hms_opt(0, 0, 0))
        .and_then(|naive| naive.and_local_timezone(Local).earliest())
        .map(|dt| dt.timestamp_millis())
        .unwrap_or(ts)
}

fn local_hour(ts: i64) -> usize {
    Local
        .timestamp_millis_opt(ts)
        .single()
        .map(|d| d.hour() as usize)
        .unwrap_or(0)
        .min(23)
}

static PROV_PREFIX_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^(?:anthropic|openai|models)/").unwrap());
static REGION_ANTH_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^(?:us\.|eu\.|apac\.)?anthropic\.").unwrap());
static VER_TAG_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?:-v\d+:\d+|@\d{8})$").unwrap());
static SNAP_8_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"-\d{8}$").unwrap());
static SNAP_ISO_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"-\d{4}-\d{2}-\d{2}$").unwrap());
static DOT_VER_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(\d)\.(\d)").unwrap());
static TRAIL_V_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"-v\d+$").unwrap());

pub fn resolve_model_pricing_key(model_name: &str, price_table: &Value) -> Option<String> {
    let raw = model_name.trim().to_lowercase();
    if raw.is_empty() || raw == "<synthetic>" || raw == "codex" {
        return None;
    }
    let table = price_table.as_object()?;

    let s = PROV_PREFIX_RE.replace(&raw, "");
    let s = REGION_ANTH_RE.replace(&s, "");
    let mut s = VER_TAG_RE.replace(&s, "").to_string();

    if table.contains_key(&s) {
        return Some(s);
    }

    s = SNAP_8_RE.replace(&s, "").to_string();
    s = SNAP_ISO_RE.replace(&s, "").to_string();
    if table.contains_key(&s) {
        return Some(s);
    }

    if s == "codex-mini" {
        s = "codex-mini-latest".to_string();
    }
    if s.ends_with("-latest") && !table.contains_key(&s) {
        s = s.trim_end_matches("-latest").to_string();
    }

    if s.starts_with("claude-") {
        s = DOT_VER_RE.replace_all(&s, "$1-$2").to_string();
        s = TRAIL_V_RE.replace(&s, "").to_string();
        if s == "claude-opus-4" {
            s = "claude-opus-4-0".to_string();
        }
        if s == "claude-sonnet-4" {
            s = "claude-sonnet-4-0".to_string();
        }
    }

    if table.contains_key(&s) {
        Some(s)
    } else {
        None
    }
}

pub fn resolve_model_family(model_name: &str, provider: &str) -> Option<&'static str> {
    let raw = model_name.trim().to_lowercase();
    if raw.is_empty() || raw == "<synthetic>" {
        return None;
    }
    if raw.contains("opus") {
        return Some("opus");
    }
    if raw.contains("sonnet") {
        return Some("sonnet");
    }
    if raw.contains("haiku") {
        return Some("haiku");
    }
    if raw.contains("codex")
        || raw.contains("gpt-")
        || raw.starts_with("o1")
        || raw.starts_with("o3")
        || raw.starts_with("o4")
        || provider == "codex"
    {
        return Some("codex");
    }
    None
}

pub fn estimate_model_cost_usd(
    tokens: &Value,
    model_name: &str,
    _provider: &str,
    price_table: &Value,
) -> Option<f64> {
    if !tokens.is_object() {
        return None;
    }
    let table = price_table.as_object()?;
    let pricing_key = resolve_model_pricing_key(model_name, price_table);
    let rates = pricing_key
        .as_deref()
        .and_then(|k| table.get(k))
        .or_else(|| table.get(model_name))?;
    if !rates.is_object() {
        return None;
    }

    let input = number(&tokens["input"]).unwrap_or(0.0).max(0.0);
    let output = number(&tokens["output"]).unwrap_or(0.0).max(0.0);
    let cache_read = number(&tokens["cacheRead"]).unwrap_or(0.0).max(0.0);
    let (write_5m, write_1h, _) = resolve_cache_write_breakdown_value(tokens);

    let rate_5m = if rates.get("cacheWrite5m").is_some() {
        number(&rates["cacheWrite5m"]).unwrap_or(0.0)
    } else {
        number(&rates["cacheWrite"]).unwrap_or(0.0)
    };
    let rate_1h = if rates.get("cacheWrite1h").is_some() {
        number(&rates["cacheWrite1h"]).unwrap_or(0.0)
    } else if rates.get("cacheWrite").is_some() {
        number(&rates["cacheWrite"]).unwrap_or(0.0) * 1.6
    } else {
        0.0
    };

    let cost = (input * number(&rates["input"]).unwrap_or(0.0)
        + output * number(&rates["output"]).unwrap_or(0.0)
        + (write_5m as f64) * rate_5m
        + (write_1h as f64) * rate_1h
        + cache_read * number(&rates["cacheRead"]).unwrap_or(0.0))
        / 1_000_000.0;
    Some(cost)
}

#[derive(Clone, Debug)]
pub struct ByModelCostSummary {
    pub estimated_cost_usd: Option<f64>,
    pub known_cost_usd: f64,
    pub cost_partial: bool,
    pub unpriced_tokens: f64,
    pub unpriced_models: Vec<String>,
}

pub fn estimate_by_model_cost_usd(by_model: &Value, price_table: &Value) -> ByModelCostSummary {
    let Some(map) = by_model.as_object() else {
        return ByModelCostSummary {
            estimated_cost_usd: Some(0.0),
            known_cost_usd: 0.0,
            cost_partial: false,
            unpriced_tokens: 0.0,
            unpriced_models: Vec::new(),
        };
    };

    let mut total_cost = 0.0;
    let mut priced_count = 0usize;
    let mut unpriced_tokens = 0.0;
    let mut unpriced_models = Vec::new();

    for (model_name, info) in map {
        let tokens = if info.get("tokens").is_some_and(Value::is_object) {
            &info["tokens"]
        } else {
            info
        };
        let provider = info.get("provider").and_then(Value::as_str).unwrap_or("");
        let total = number(&tokens["total"]).unwrap_or(0.0);
        if !tokens.is_object() || total <= 0.0 {
            continue;
        }
        match estimate_model_cost_usd(tokens, model_name, provider, price_table) {
            Some(cost) => {
                total_cost += cost;
                priced_count += 1;
            }
            None => {
                unpriced_models.push(model_name.clone());
                unpriced_tokens += total;
            }
        }
    }

    let rounded_known = js_round(total_cost * 10000.0) / 10000.0;
    let has_unpriced = !unpriced_models.is_empty();
    let cost_partial = priced_count > 0 && has_unpriced;
    let estimated_cost_usd = if priced_count > 0 {
        Some(rounded_known)
    } else if has_unpriced {
        None
    } else {
        Some(0.0)
    };

    ByModelCostSummary {
        estimated_cost_usd,
        known_cost_usd: if priced_count > 0 { rounded_known } else { 0.0 },
        cost_partial,
        unpriced_tokens,
        unpriced_models,
    }
}

pub fn project_name_from_path(cwd_or_slug: &str) -> String {
    if cwd_or_slug.is_empty() {
        return "sin-proyecto".to_string();
    }
    let cleaned = cwd_or_slug.trim_end_matches(['/', '\\']);
    let last = cleaned
        .split(['/', '\\'])
        .filter(|s| !s.is_empty())
        .next_back();
    match last {
        Some(s) if !s.is_empty() => s.to_string(),
        _ if !cleaned.is_empty() => cleaned.to_string(),
        _ => "sin-proyecto".to_string(),
    }
}

pub fn normalize_path_key(p: &str) -> String {
    if p.is_empty() {
        return String::new();
    }
    let cleaned = p.trim().trim_end_matches(['/', '\\']).replace('\\', "/");
    if cfg!(windows) {
        cleaned.to_lowercase()
    } else {
        cleaned
    }
}

#[derive(Clone, Debug)]
pub struct SeenClaudeEntry {
    pub group_id: u64,
    pub day_key: String,
    pub hour: usize,
    pub model: String,
    pub tok: Tokens,
}

#[derive(Clone, Debug)]
pub struct DailyFileData {
    pub tokens: Tokens,
    pub by_hour: [f64; 24],
    pub by_model: OrderedMap<Tokens>,
}

impl Default for DailyFileData {
    fn default() -> Self {
        Self {
            tokens: empty_tokens(),
            by_hour: [0.0; 24],
            by_model: OrderedMap::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct CodexPrevTotals {
    pub input: f64,
    pub cache: f64,
    pub output: f64,
    pub total: f64,
}

#[derive(Clone, Debug)]
pub struct FileState {
    pub provider: String,
    pub is_subagent: bool,
    pub project_slug: Option<String>,
    pub cwd: Option<String>,
    pub model: String,
    pub last_seen_ms: i64,
    pub has_usage: bool,
    pub daily: OrderedMap<DailyFileData>,
    pub seen_order: VecDeque<String>,
    pub seen_entries: HashMap<String, SeenClaudeEntry>,
    pub next_group_id: u64,
    pub previous: CodexPrevTotals,
}

impl FileState {
    pub fn new_claude(is_subagent: bool, project_slug: Option<String>) -> Self {
        Self {
            provider: "claude".to_string(),
            is_subagent,
            project_slug,
            cwd: None,
            model: String::new(),
            last_seen_ms: 0,
            has_usage: false,
            daily: OrderedMap::new(),
            seen_order: VecDeque::new(),
            seen_entries: HashMap::new(),
            next_group_id: 1,
            previous: CodexPrevTotals::default(),
        }
    }

    pub fn new_codex() -> Self {
        Self {
            provider: "codex".to_string(),
            is_subagent: false,
            project_slug: None,
            cwd: None,
            model: "codex".to_string(),
            last_seen_ms: 0,
            has_usage: false,
            daily: OrderedMap::new(),
            seen_order: VecDeque::new(),
            seen_entries: HashMap::new(),
            next_group_id: 1,
            previous: CodexPrevTotals::default(),
        }
    }
}

fn remember_seen_claude_entry(state: &mut FileState, keys: &[String], mut value: SeenClaudeEntry) {
    value.group_id = state.next_group_id;
    state.next_group_id += 1;
    for k in keys {
        if k.is_empty() {
            continue;
        }
        if !state.seen_entries.contains_key(k) {
            while state.seen_entries.len() >= MAX_SEEN_IDS_PER_FILE {
                if let Some(oldest) = state.seen_order.pop_front() {
                    state.seen_entries.remove(&oldest);
                } else {
                    break;
                }
            }
            state.seen_order.push_back(k.clone());
        }
        state.seen_entries.insert(k.clone(), value.clone());
    }
}

fn parse_iso_timestamp_ms(s: &str) -> Option<i64> {
    crate::js::date_parse(s).filter(|&ts| ts > 0)
}

pub fn process_claude_jsonl_line(state: &mut FileState, line: &str) -> bool {
    if !line.starts_with('{') {
        return false;
    }
    let Ok(entry) = crate::js::from_str::<Value>(line) else {
        return false;
    };
    if !entry.is_object() {
        return false;
    }

    if let Some(c) = entry
        .get("cwd")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let c_len = c.encode_utf16().count();
        let replace = match &state.cwd {
            None => true,
            Some(prev) => c_len < prev.encode_utf16().count(),
        };
        if replace {
            state.cwd = Some(c.to_string());
        }
    }

    if entry.get("type").and_then(Value::as_str) != Some("assistant") {
        return true;
    }
    let Some(msg) = entry.get("message").filter(|m| m.is_object()) else {
        return true;
    };
    let Some(u) = msg.get("usage").filter(|u| u.is_object()) else {
        return true;
    };
    let model = msg
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if model.is_empty() || model == "<synthetic>" {
        return true;
    }

    let Some(ts) = entry
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(parse_iso_timestamp_ms)
    else {
        return true;
    };

    let cc = u.get("cache_creation").filter(|v| v.is_object());
    let raw_total_write = number(&u["cache_creation_input_tokens"])
        .unwrap_or(0.0)
        .max(0.0);
    let write_1h = cc
        .and_then(|c| number(&c["ephemeral_1h_input_tokens"]))
        .unwrap_or(0.0)
        .max(0.0);
    let explicit_5m = cc
        .and_then(|c| c.get("ephemeral_5m_input_tokens"))
        .and_then(number)
        .map(|n| n.max(0.0));
    let write_5m = match explicit_5m {
        Some(e5) => e5 + (raw_total_write - (e5 + write_1h)).max(0.0),
        None => (raw_total_write - write_1h).max(0.0),
    };
    let cache_write = raw_total_write.max(write_5m + write_1h);

    let input = number(&u["input_tokens"]).unwrap_or(0.0).max(0.0);
    let output = number(&u["output_tokens"]).unwrap_or(0.0).max(0.0);
    let cache_read = number(&u["cache_read_input_tokens"])
        .unwrap_or(0.0)
        .max(0.0);
    let total = input + output + cache_write + cache_read;
    if total <= 0.0 {
        return true;
    }

    let tok = Tokens {
        input,
        output,
        cache_read,
        cache_write,
        cache_write5m: write_5m,
        cache_write1h: write_1h,
        total,
    };

    let msg_id = msg
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let req_id = entry
        .get("requestId")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");

    let mut lookup_keys = Vec::with_capacity(3);
    if !msg_id.is_empty() && !req_id.is_empty() {
        lookup_keys.push(format!("mr:{msg_id}:{req_id}"));
    }
    if !msg_id.is_empty() {
        lookup_keys.push(format!("m:{msg_id}"));
    }
    if !req_id.is_empty() {
        lookup_keys.push(format!("r:{req_id}"));
    }

    if !lookup_keys.is_empty() {
        let prev = lookup_keys
            .iter()
            .find_map(|k| state.seen_entries.get(k).cloned());
        if let Some(prev) = prev {
            if tok.total <= prev.tok.total && tok.output <= prev.tok.output {
                return true;
            }
            if let Some(prev_day) = state.daily.get_mut(&prev.day_key) {
                add_tokens(&mut prev_day.tokens, &prev.tok, -1);
                if prev.hour < 24 {
                    prev_day.by_hour[prev.hour] =
                        (prev_day.by_hour[prev.hour] - prev.tok.total).max(0.0);
                }
                if let Some(prev_model_tok) = prev_day.by_model.get_mut(&prev.model) {
                    add_tokens(prev_model_tok, &prev.tok, -1);
                }
            }
        }
    }

    state.has_usage = true;
    if ts > state.last_seen_ms {
        state.last_seen_ms = ts;
    }

    let day_key = local_day_key(ts);
    let hour = local_hour(ts);
    let day_entry = state.daily.entry(day_key.clone()).or_default();
    add_tokens(&mut day_entry.tokens, &tok, 1);
    day_entry.by_hour[hour] += tok.total;
    let model_entry = day_entry.by_model.entry(model.to_string()).or_default();
    add_tokens(model_entry, &tok, 1);

    if !lookup_keys.is_empty() {
        remember_seen_claude_entry(
            state,
            &lookup_keys,
            SeenClaudeEntry {
                group_id: 0,
                day_key,
                hour,
                model: model.to_string(),
                tok,
            },
        );
    }
    true
}

pub fn process_codex_jsonl_line(state: &mut FileState, line: &str) -> bool {
    if !line.starts_with('{') {
        return false;
    }
    let Ok(ev) = crate::js::from_str::<Value>(line) else {
        return false;
    };
    if !ev.is_object() {
        return false;
    }
    let payload = ev.get("payload").unwrap_or(&Value::Null);
    let ts = ev
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(parse_iso_timestamp_ms);
    let ev_type = ev.get("type").and_then(Value::as_str).unwrap_or("");

    if ev_type == "session_meta" {
        if let Some(c) = payload
            .get("cwd")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            state.cwd = Some(c.to_string());
        }
    } else if ev_type == "turn_context" {
        if let Some(m) = payload
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            state.model = m.to_string();
        }
    } else if ev_type == "event_msg"
        && payload.get("type").and_then(Value::as_str) == Some("token_count")
    {
        let Some(usage) = payload
            .get("info")
            .and_then(|i| i.get("total_token_usage"))
            .filter(|u| u.is_object())
        else {
            return true;
        };
        let Some(ts) = ts else {
            return true;
        };

        let current = CodexPrevTotals {
            input: number(&usage["input_tokens"]).unwrap_or(0.0).max(0.0),
            cache: number(&usage["cached_input_tokens"])
                .unwrap_or(0.0)
                .max(0.0),
            output: number(&usage["output_tokens"]).unwrap_or(0.0).max(0.0),
            total: number(&usage["total_tokens"]).unwrap_or(0.0).max(0.0),
        };
        let delta_input = (current.input - state.previous.input).max(0.0);
        let delta_cache = (current.cache - state.previous.cache).max(0.0);
        let delta_output = (current.output - state.previous.output).max(0.0);
        let delta_total = (current.total - state.previous.total).max(0.0);
        state.previous = current;

        if delta_total <= 0.0 {
            return true;
        }

        let input = (delta_input - delta_cache).max(0.0);
        let output = delta_output;
        let cache_read = delta_cache;
        let total = input + output + cache_read;
        if total <= 0.0 {
            return true;
        }

        let tok = Tokens {
            input,
            output,
            cache_read,
            cache_write: 0.0,
            cache_write5m: 0.0,
            cache_write1h: 0.0,
            total,
        };

        state.has_usage = true;
        if ts > state.last_seen_ms {
            state.last_seen_ms = ts;
        }

        let day_key = local_day_key(ts);
        let hour = local_hour(ts);
        let day_entry = state.daily.entry(day_key).or_default();
        add_tokens(&mut day_entry.tokens, &tok, 1);
        day_entry.by_hour[hour] += tok.total;
        let model_key = if state.model.is_empty() {
            "codex".to_string()
        } else {
            state.model.clone()
        };
        let model_entry = day_entry.by_model.entry(model_key).or_default();
        add_tokens(model_entry, &tok, 1);
    }

    true
}

pub fn to_file_record(state: &FileState) -> Value {
    let mut daily_map = serde_json::Map::new();
    for (day_key, day_data) in &state.daily {
        let mut by_model_map = serde_json::Map::new();
        for (m, tok) in &day_data.by_model {
            by_model_map.insert(m.clone(), tok.to_value());
        }
        daily_map.insert(
            day_key.clone(),
            json!({
                "tokens": day_data.tokens.to_value(),
                "byHour": day_data.by_hour.to_vec(),
                "byModel": Value::Object(by_model_map),
            }),
        );
    }
    json!({
        "provider": state.provider,
        "isSubagent": state.is_subagent,
        "projectSlug": state.project_slug,
        "cwd": state.cwd,
        "lastSeenMs": state.last_seen_ms,
        "hasUsage": state.has_usage,
        "daily": Value::Object(daily_map),
    })
}

pub fn parse_claude_transcript_content(
    content: &str,
    is_subagent: bool,
    project_slug: Option<String>,
) -> Value {
    let mut state = FileState::new_claude(is_subagent, project_slug);
    for raw_line in content.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.starts_with('{') {
            process_claude_jsonl_line(&mut state, line);
        }
    }
    to_file_record(&state)
}

pub fn parse_codex_transcript_content(content: &str) -> Value {
    let mut state = FileState::new_codex();
    for raw_line in content.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.starts_with('{') {
            process_codex_jsonl_line(&mut state, line);
        }
    }
    to_file_record(&state)
}

pub fn compute_buffer_head_hash(buf: &[u8]) -> u32 {
    let n = buf.len().min(FILE_HEAD_HASH_BYTES);
    if n == 0 {
        return 0;
    }
    let mut hash: u32 = 0x811c9dc5;
    for &b in &buf[..n] {
        hash ^= b as u32;
        hash = hash.wrapping_mul(0x01000193);
    }
    hash
}

pub fn read_file_head_hash(file_path: &Path, max_bytes: usize) -> Option<u32> {
    let to_read = max_bytes.min(FILE_HEAD_HASH_BYTES);
    if to_read == 0 {
        return Some(0);
    }
    let mut f = File::open(file_path).ok()?;
    let mut buf = vec![0u8; to_read];
    let n = f.read(&mut buf).ok()?;
    if n == 0 {
        return Some(0);
    }
    Some(compute_buffer_head_hash(&buf[..n]))
}

#[derive(Clone, Debug)]
pub struct StreamJsonlResult {
    pub next_offset: u64,
    pub bytes_read: u64,
    pub lines_processed: usize,
    pub carry: String,
    pub head_hash: Option<u32>,
}

pub fn stream_jsonl_file_incremental<F>(
    file_path: &Path,
    start_offset: u64,
    target_size: u64,
    mut on_line: F,
    initial_carry: &str,
) -> std::io::Result<StreamJsonlResult>
where
    F: FnMut(&str) -> bool,
{
    if target_size <= start_offset {
        return Ok(StreamJsonlResult {
            next_offset: start_offset,
            bytes_read: 0,
            lines_processed: 0,
            carry: initial_carry.to_string(),
            head_hash: None,
        });
    }

    let mut file = File::open(file_path)?;
    file.seek(SeekFrom::Start(start_offset))?;

    let mut read_buf = vec![0u8; STREAM_CHUNK_BYTES];
    let mut pos = start_offset;
    let mut last_committed_offset = start_offset;
    let mut carry_buf: Option<Vec<u8>> = if !initial_carry.is_empty() {
        Some(initial_carry.as_bytes().to_vec())
    } else {
        None
    };
    let mut carry_out = String::new();
    let mut head_hash: Option<u32> = None;
    let mut lines_processed = 0usize;

    while pos < target_size {
        let to_read = ((target_size - pos) as usize).min(STREAM_CHUNK_BYTES);
        let bytes_read = file.read(&mut read_buf[..to_read])?;
        if bytes_read == 0 {
            break;
        }

        if pos == 0 && head_hash.is_none() {
            head_hash = Some(compute_buffer_head_hash(&read_buf[..bytes_read]));
        }

        let slice = &read_buf[..bytes_read];
        let carry_len = carry_buf.as_ref().map(|c| c.len() as u64).unwrap_or(0);
        let buffer_start_file_offset = pos.saturating_sub(carry_len);

        let chunk: Vec<u8> = match carry_buf.take() {
            Some(mut c) => {
                c.extend_from_slice(slice);
                c
            }
            None => slice.to_vec(),
        };

        let mut search_from = 0usize;
        while search_from < chunk.len() {
            let Some(rel_nl) = chunk[search_from..].iter().position(|&b| b == b'\n') else {
                break;
            };
            let nl_idx = search_from + rel_nl;
            let mut line_end = nl_idx;
            if line_end > search_from && chunk[line_end - 1] == b'\r' {
                line_end -= 1;
            }
            if line_end > search_from && chunk[search_from] == b'{' {
                let line_str = String::from_utf8_lossy(&chunk[search_from..line_end]);
                on_line(&line_str);
                lines_processed += 1;
            }
            search_from = nl_idx + 1;
            last_committed_offset = buffer_start_file_offset + (search_from as u64);
        }

        if search_from < chunk.len() {
            let remaining = &chunk[search_from..];
            if remaining.len() <= MAX_LINE_CARRY_BYTES {
                carry_buf = Some(remaining.to_vec());
            } else {
                carry_buf = None;
                last_committed_offset = pos + (bytes_read as u64);
            }
        } else {
            last_committed_offset = pos + (bytes_read as u64);
        }

        pos += bytes_read as u64;
    }

    if let Some(cb) = carry_buf.filter(|c| !c.is_empty()) {
        let mut end = cb.len();
        if end > 0 && cb[end - 1] == b'\r' {
            end -= 1;
        }
        if end > 0 && cb[0] == b'{' && cb[end - 1] == b'}' {
            let line_str = String::from_utf8_lossy(&cb[..end]);
            if on_line(&line_str) {
                lines_processed += 1;
                last_committed_offset = pos;
                carry_out.clear();
            } else {
                carry_out = String::from_utf8_lossy(&cb).into_owned();
                last_committed_offset = pos;
            }
        } else if end == 0 {
            last_committed_offset = pos;
            carry_out.clear();
        } else {
            carry_out = String::from_utf8_lossy(&cb).into_owned();
            last_committed_offset = pos;
        }
    }

    Ok(StreamJsonlResult {
        next_offset: last_committed_offset,
        bytes_read: last_committed_offset.saturating_sub(start_offset),
        lines_processed,
        carry: carry_out,
        head_hash,
    })
}

fn prune_file_state_days(state: &mut FileState, cutoff_day_key: &str) -> bool {
    let before = state.daily.len();
    state.daily.retain(|k, _| k.as_str() >= cutoff_day_key);
    state.daily.len() != before
}

pub fn aggregate_usage_records(
    records: &[Value],
    now: i64,
    days_window: i64,
    coverage: Option<Value>,
) -> Value {
    let cutoff_ms = start_of_local_day_ms(now - days_window * DAY_MS);
    let cutoff_day_key = local_day_key(cutoff_ms);
    let today_day_key = local_day_key(now);
    let price_table = default_model_prices();

    let mut slug_shortest_cwd: HashMap<String, String> = HashMap::new();
    for rec in records {
        let Some(slug) = rec
            .get("projectSlug")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let Some(cwd) = rec
            .get("cwd")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let replace = match slug_shortest_cwd.get(slug) {
            None => true,
            Some(prev) => cwd.encode_utf16().count() < prev.encode_utf16().count(),
        };
        if replace {
            slug_shortest_cwd.insert(slug.to_string(), cwd.to_string());
        }
    }

    struct DayAgg {
        tokens: Tokens,
        by_hour: [f64; 24],
    }

    struct ProjAgg {
        name: String,
        path: String,
        providers: Vec<String>,
        tokens: Tokens,
        by_model: OrderedMap<(String, Tokens)>,
        sessions: i64,
        last_seen_ms: i64,
    }

    let mut daily_map: BTreeMap<String, DayAgg> = BTreeMap::new();
    let mut projects_order: Vec<String> = Vec::new();
    let mut projects_map: HashMap<String, ProjAgg> = HashMap::new();
    let mut totals = empty_tokens();
    let mut total_by_model: OrderedMap<(String, Tokens)> = OrderedMap::new();

    for rec in records {
        if !truthy(&rec["hasUsage"]) {
            continue;
        }
        let Some(daily_obj) = rec.get("daily").and_then(Value::as_object) else {
            continue;
        };

        let rec_slug = rec
            .get("projectSlug")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let rec_cwd = rec
            .get("cwd")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let canonical_path = rec_slug
            .and_then(|s| slug_shortest_cwd.get(s).map(String::as_str))
            .or(rec_cwd)
            .or(rec_slug)
            .unwrap_or("sin-proyecto")
            .to_string();
        let norm_key = normalize_path_key(&canonical_path);
        let proj_key = if !norm_key.is_empty() {
            norm_key
        } else if let Some(s) = rec_slug {
            s.to_string()
        } else {
            "sin-proyecto".to_string()
        };

        let rec_provider = rec
            .get("provider")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("claude")
            .to_string();
        let mut file_contributed_in_window = false;

        for (day_key, day_data) in daily_obj {
            if day_key.as_str() < cutoff_day_key.as_str()
                || day_key.as_str() > today_day_key.as_str()
            {
                continue;
            }
            let day_tok = sanitize_tokens(&day_data["tokens"]);
            if day_tok.total <= 0.0 {
                continue;
            }

            file_contributed_in_window = true;

            let day_agg = daily_map.entry(day_key.clone()).or_insert_with(|| DayAgg {
                tokens: empty_tokens(),
                by_hour: [0.0; 24],
            });
            add_tokens(&mut day_agg.tokens, &day_tok, 1);
            if let Some(arr) = day_data.get("byHour").and_then(Value::as_array) {
                for h in 0..24 {
                    day_agg.by_hour[h] += arr.get(h).and_then(number).unwrap_or(0.0);
                }
            }

            if !projects_map.contains_key(&proj_key) {
                projects_order.push(proj_key.clone());
                projects_map.insert(
                    proj_key.clone(),
                    ProjAgg {
                        name: project_name_from_path(&canonical_path),
                        path: canonical_path.clone(),
                        providers: Vec::new(),
                        tokens: empty_tokens(),
                        by_model: OrderedMap::new(),
                        sessions: 0,
                        last_seen_ms: 0,
                    },
                );
            }
            let proj = projects_map.get_mut(&proj_key).unwrap();
            if !proj.providers.contains(&rec_provider) {
                proj.providers.push(rec_provider.clone());
            }
            add_tokens(&mut proj.tokens, &day_tok, 1);
            add_tokens(&mut totals, &day_tok, 1);

            if let Some(bm_obj) = day_data.get("byModel").and_then(Value::as_object) {
                for (model_name, m_tok_val) in bm_obj {
                    let m_tok = sanitize_tokens(m_tok_val);
                    let pm_entry = proj
                        .by_model
                        .entry(model_name.clone())
                        .or_insert_with(|| (rec_provider.clone(), empty_tokens()));
                    add_tokens(&mut pm_entry.1, &m_tok, 1);

                    let tm_entry = total_by_model
                        .entry(model_name.clone())
                        .or_insert_with(|| (rec_provider.clone(), empty_tokens()));
                    add_tokens(&mut tm_entry.1, &m_tok, 1);
                }
            }
        }

        if file_contributed_in_window {
            if let Some(proj) = projects_map.get_mut(&proj_key) {
                if !truthy(&rec["isSubagent"]) {
                    proj.sessions += 1;
                }
                let rec_seen = number(&rec["lastSeenMs"]).unwrap_or(0.0) as i64;
                if rec_seen > proj.last_seen_ms {
                    proj.last_seen_ms = rec_seen;
                }
            }
        }
    }

    let mut activity_days = Vec::new();
    let mut max_daily_tokens = 0.0;
    let mut active_days_count = 0i64;

    for (day_key, item) in daily_map {
        let t = item.tokens.total;
        if t <= 0.0 {
            continue;
        }
        active_days_count += 1;
        if t > max_daily_tokens {
            max_daily_tokens = t;
        }
        let mut peak_hour = 0usize;
        let mut peak_val = -1.0;
        for h in 0..24 {
            if item.by_hour[h] > peak_val {
                peak_val = item.by_hour[h];
                peak_hour = h;
            }
        }
        activity_days.push(json!({
            "date": day_key,
            "total": t,
            "input": item.tokens.input,
            "output": item.tokens.output,
            "cacheRead": item.tokens.cache_read,
            "cacheWrite": item.tokens.cache_write,
            "cacheWrite5m": item.tokens.cache_write5m,
            "cacheWrite1h": item.tokens.cache_write1h,
            "peakHour": peak_hour,
        }));
    }

    let mut projects = Vec::new();
    let mut all_unpriced: BTreeSet<String> = BTreeSet::new();

    for key in projects_order {
        let Some(proj) = projects_map.remove(&key) else {
            continue;
        };
        if proj.tokens.total <= 0.0 {
            continue;
        }
        let mut bm_json = serde_json::Map::new();
        for (model, (prov, tok)) in &proj.by_model {
            bm_json.insert(
                model.clone(),
                json!({
                    "provider": prov,
                    "tokens": tok.to_value(),
                }),
            );
        }
        let bm_val = Value::Object(bm_json);
        let cost_info = estimate_by_model_cost_usd(&bm_val, &price_table);
        for m in &cost_info.unpriced_models {
            all_unpriced.insert(m.clone());
        }

        let mut models_summary: Vec<Value> = proj
            .by_model
            .iter()
            .map(|(model, (prov, tok))| {
                let tok_val = tok.to_value();
                let est = estimate_model_cost_usd(&tok_val, model, prov, &price_table);
                json!({
                    "model": model,
                    "pricingKey": resolve_model_pricing_key(model, &price_table),
                    "family": resolve_model_family(model, prov),
                    "provider": prov,
                    "tokens": tok_val,
                    "estimatedCostUsd": est.map(js_num).unwrap_or(Value::Null),
                })
            })
            .collect();
        models_summary.sort_by(|a, b| {
            let bt = b["tokens"]["total"].as_f64().unwrap_or(0.0);
            let at = a["tokens"]["total"].as_f64().unwrap_or(0.0);
            bt.partial_cmp(&at).unwrap_or(Ordering::Equal)
        });

        projects.push(json!({
            "name": proj.name,
            "path": proj.path,
            "providers": proj.providers,
            "sessions": proj.sessions.max(1),
            "lastSeen": if proj.last_seen_ms > 0 { json!(proj.last_seen_ms) } else { Value::Null },
            "tokens": proj.tokens.to_value(),
            "models": models_summary,
            "estimatedCostUsd": cost_info.estimated_cost_usd.map(js_num).unwrap_or(Value::Null),
            "knownCostUsd": js_num(cost_info.known_cost_usd),
            "costPartial": cost_info.cost_partial,
            "unpricedTokens": cost_info.unpriced_tokens,
            "unpricedModels": cost_info.unpriced_models,
        }));
    }

    projects.sort_by(|a, b| {
        let bt = b["tokens"]["total"].as_f64().unwrap_or(0.0);
        let at = a["tokens"]["total"].as_f64().unwrap_or(0.0);
        match bt.partial_cmp(&at).unwrap_or(Ordering::Equal) {
            Ordering::Equal => {
                let an = a["name"].as_str().unwrap_or("");
                let bn = b["name"].as_str().unwrap_or("");
                crate::js::locale_compare(an, bn)
            }
            other => other,
        }
    });

    let mut total_bm_json = serde_json::Map::new();
    for (model, (prov, tok)) in &total_by_model {
        total_bm_json.insert(
            model.clone(),
            json!({
                "provider": prov,
                "tokens": tok.to_value(),
            }),
        );
    }
    let total_cost_info = estimate_by_model_cost_usd(&Value::Object(total_bm_json), &price_table);

    let default_coverage = coverage.unwrap_or_else(|| {
        json!({
            "sourcesConfigured": 2,
            "sourcesAvailable": 2,
            "claudeAvailable": true,
            "codexAvailable": true,
            "scannedFiles": records.len(),
            "cachedFiles": 0,
            "incrementalFiles": 0,
            "fullReadFiles": records.len(),
            "bytesRead": 0,
            "unreadableFiles": 0,
            "errorCount": 0,
            "errors": [],
            "status": "ok",
        })
    });

    let unpriced_sorted: Vec<String> = all_unpriced.into_iter().collect();

    json!({
        "generatedAt": now,
        "updatedAt": now,
        "computing": false,
        "stale": false,
        "lastError": null,
        "windowDays": days_window,
        "fromDate": cutoff_day_key,
        "toDate": today_day_key,
        "coverage": default_coverage,
        "pricing": {
            "asOf": PRICES_AS_OF,
            "isEstimate": true,
            "models": price_table,
            "families": default_family_prices(),
            "costPartial": total_cost_info.cost_partial,
            "unpricedTokens": total_cost_info.unpriced_tokens,
            "unpricedModels": unpriced_sorted,
        },
        "activity": {
            "days": activity_days,
            "maxDailyTokens": max_daily_tokens,
            "activeDaysCount": active_days_count,
        },
        "projects": projects,
        "totals": {
            "tokens": totals.to_value(),
            "projectsCount": projects.len(),
            "estimatedCostUsd": total_cost_info.estimated_cost_usd.map(js_num).unwrap_or(Value::Null),
            "knownCostUsd": js_num(total_cost_info.known_cost_usd),
            "costPartial": total_cost_info.cost_partial,
            "unpricedTokens": total_cost_info.unpriced_tokens,
            "unpricedModels": total_cost_info.unpriced_models,
        },
    })
}

pub fn reprice_usage_report(raw_report: &Value, price_table: &Value) -> Option<Value> {
    if !raw_report.is_object() {
        return None;
    }
    let mut total_by_model: OrderedMap<(String, Tokens)> = OrderedMap::new();
    let mut all_unpriced: BTreeSet<String> = BTreeSet::new();
    let totals_tokens = sanitize_tokens(&raw_report["totals"]["tokens"]);

    let mut projects = Vec::new();
    if let Some(raw_projects) = raw_report.get("projects").and_then(Value::as_array) {
        for proj in raw_projects {
            let proj_tokens = sanitize_tokens(&proj["tokens"]);
            let mut by_model: OrderedMap<(String, Tokens)> = OrderedMap::new();
            if let Some(raw_models) = proj.get("models").and_then(Value::as_array) {
                for m in raw_models {
                    let Some(model_name) = m
                        .get("model")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    let tok = sanitize_tokens(&m["tokens"]);
                    let provider = m
                        .get("provider")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("claude")
                        .to_string();
                    by_model.insert(model_name.to_string(), (provider.clone(), tok));
                    let tm = total_by_model
                        .entry(model_name.to_string())
                        .or_insert_with(|| (provider, empty_tokens()));
                    add_tokens(&mut tm.1, &tok, 1);
                }
            }

            let mut bm_json = serde_json::Map::new();
            for (model, (prov, tok)) in &by_model {
                bm_json.insert(
                    model.clone(),
                    json!({
                        "provider": prov,
                        "tokens": tok.to_value(),
                    }),
                );
            }
            let cost_info = estimate_by_model_cost_usd(&Value::Object(bm_json), price_table);
            for um in &cost_info.unpriced_models {
                all_unpriced.insert(um.clone());
            }

            let mut models_summary: Vec<Value> = by_model
                .iter()
                .map(|(model, (prov, tok))| {
                    let tok_val = tok.to_value();
                    let est = estimate_model_cost_usd(&tok_val, model, prov, price_table);
                    json!({
                        "model": model,
                        "pricingKey": resolve_model_pricing_key(model, price_table),
                        "family": resolve_model_family(model, prov),
                        "provider": prov,
                        "tokens": tok_val,
                        "estimatedCostUsd": est.map(js_num).unwrap_or(Value::Null),
                    })
                })
                .collect();
            models_summary.sort_by(|a, b| {
                let bt = b["tokens"]["total"].as_f64().unwrap_or(0.0);
                let at = a["tokens"]["total"].as_f64().unwrap_or(0.0);
                bt.partial_cmp(&at).unwrap_or(Ordering::Equal)
            });

            let name = proj
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("sin-proyecto");
            let path = proj
                .get("path")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("sin-proyecto");
            let providers = proj
                .get("providers")
                .filter(|v| v.is_array())
                .cloned()
                .unwrap_or_else(|| json!([]));
            let sessions = number(&proj["sessions"]).unwrap_or(1.0).max(1.0);
            let last_seen = if truthy(&proj["lastSeen"]) {
                proj["lastSeen"].clone()
            } else {
                Value::Null
            };

            projects.push(json!({
                "name": name,
                "path": path,
                "providers": providers,
                "sessions": sessions,
                "lastSeen": last_seen,
                "tokens": proj_tokens.to_value(),
                "models": models_summary,
                "estimatedCostUsd": cost_info.estimated_cost_usd.map(js_num).unwrap_or(Value::Null),
                "knownCostUsd": js_num(cost_info.known_cost_usd),
                "costPartial": cost_info.cost_partial,
                "unpricedTokens": cost_info.unpriced_tokens,
                "unpricedModels": cost_info.unpriced_models,
            }));
        }
    }

    projects.sort_by(|a, b| {
        let bt = b["tokens"]["total"].as_f64().unwrap_or(0.0);
        let at = a["tokens"]["total"].as_f64().unwrap_or(0.0);
        match bt.partial_cmp(&at).unwrap_or(Ordering::Equal) {
            Ordering::Equal => {
                let an = a["name"].as_str().unwrap_or("");
                let bn = b["name"].as_str().unwrap_or("");
                crate::js::locale_compare(an, bn)
            }
            other => other,
        }
    });

    let mut total_bm_json = serde_json::Map::new();
    for (model, (prov, tok)) in &total_by_model {
        total_bm_json.insert(
            model.clone(),
            json!({
                "provider": prov,
                "tokens": tok.to_value(),
            }),
        );
    }
    let total_cost_info = estimate_by_model_cost_usd(&Value::Object(total_bm_json), price_table);
    let now = chrono::Utc::now().timestamp_millis();
    let window_days = number(&raw_report["windowDays"])
        .map(|n| n as i64)
        .filter(|&n| n != 0)
        .unwrap_or(SIX_MONTHS_DAYS);
    let cutoff_ms = start_of_local_day_ms(now - window_days * DAY_MS);

    let generated_at = number(&raw_report["generatedAt"])
        .map(|n| n as i64)
        .filter(|&n| n > 0)
        .unwrap_or(now);
    let updated_at = number(&raw_report["updatedAt"])
        .map(|n| n as i64)
        .filter(|&n| n > 0)
        .unwrap_or(generated_at);
    let from_date = raw_report
        .get("fromDate")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| local_day_key(cutoff_ms));
    let to_date = raw_report
        .get("toDate")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| local_day_key(now));
    let coverage = if raw_report["coverage"].is_object() {
        raw_report["coverage"].clone()
    } else {
        json!({
            "sourcesConfigured": 2,
            "sourcesAvailable": 2,
            "claudeAvailable": true,
            "codexAvailable": true,
            "scannedFiles": 0,
            "cachedFiles": 0,
            "incrementalFiles": 0,
            "fullReadFiles": 0,
            "bytesRead": 0,
            "unreadableFiles": 0,
            "errorCount": 0,
            "errors": [],
            "status": "ok",
        })
    };
    let activity = if raw_report["activity"].is_object() {
        json!({
            "days": if raw_report["activity"]["days"].is_array() { raw_report["activity"]["days"].clone() } else { json!([]) },
            "maxDailyTokens": number(&raw_report["activity"]["maxDailyTokens"]).unwrap_or(0.0),
            "activeDaysCount": number(&raw_report["activity"]["activeDaysCount"]).unwrap_or(0.0),
        })
    } else {
        json!({
            "days": [],
            "maxDailyTokens": 0,
            "activeDaysCount": 0,
        })
    };
    let unpriced_sorted: Vec<String> = all_unpriced.into_iter().collect();

    Some(json!({
        "generatedAt": generated_at,
        "updatedAt": updated_at,
        "computing": truthy(&raw_report["computing"]),
        "stale": truthy(&raw_report["stale"]),
        "lastError": if truthy(&raw_report["lastError"]) { raw_report["lastError"].clone() } else { Value::Null },
        "windowDays": window_days,
        "fromDate": from_date,
        "toDate": to_date,
        "coverage": coverage,
        "pricing": {
            "asOf": PRICES_AS_OF,
            "isEstimate": true,
            "models": price_table,
            "families": default_family_prices(),
            "costPartial": total_cost_info.cost_partial,
            "unpricedTokens": total_cost_info.unpriced_tokens,
            "unpricedModels": unpriced_sorted,
        },
        "activity": activity,
        "projects": projects,
        "totals": {
            "tokens": totals_tokens.to_value(),
            "projectsCount": projects.len(),
            "estimatedCostUsd": total_cost_info.estimated_cost_usd.map(js_num).unwrap_or(Value::Null),
            "knownCostUsd": js_num(total_cost_info.known_cost_usd),
            "costPartial": total_cost_info.cost_partial,
            "unpricedTokens": total_cost_info.unpriced_tokens,
            "unpricedModels": total_cost_info.unpriced_models,
        },
    }))
}

#[derive(Clone, Debug)]
pub struct FileMeta {
    pub file_path: PathBuf,
    pub mtime_ms: f64,
    pub size: u64,
    pub ino: u64,
    pub dev: u64,
    pub birthtime_ms: f64,
    pub is_subagent: bool,
}

fn read_file_meta(path: &Path, is_subagent: bool) -> std::io::Result<FileMeta> {
    let st = fs::metadata(path)?;
    let mtime_ms = st
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0);
    let birthtime_ms = st
        .created()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0);
    let size = st.len();
    let (ino, dev) = file_ino_and_dev(path, &st);
    Ok(FileMeta {
        file_path: path.to_path_buf(),
        mtime_ms,
        size,
        ino,
        dev,
        birthtime_ms,
        is_subagent,
    })
}

pub(crate) fn file_ino_and_dev(path: &Path, st: &fs::Metadata) -> (u64, u64) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let _ = path;
        (st.ino(), st.dev())
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::{
            Foundation::HANDLE,
            Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION},
        };
        let _ = st;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        if let Ok(file) = File::open(path) {
            if unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
                .is_ok()
            {
                let ino = ((info.nFileIndexHigh as u64) << 32) | (info.nFileIndexLow as u64);
                let dev = info.dwVolumeSerialNumber as u64;
                return (ino & 0x001f_ffff_ffff_ffff, dev);
            }
        }
        (0, 0)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (path, st);
        (0, 0)
    }
}

fn io_err_code(err: &std::io::Error, fallback: &str) -> String {
    #[cfg(windows)]
    match err.raw_os_error() {
        Some(5) => return "EPERM".into(),
        Some(267) => return "ENOTDIR".into(),
        _ => {}
    }
    match err.kind() {
        std::io::ErrorKind::NotFound => "ENOENT".to_string(),
        std::io::ErrorKind::PermissionDenied => "EACCES".to_string(),
        _ => fallback.to_string(),
    }
}

fn io_err_message(err: &std::io::Error, path: &Path, operation: &str) -> String {
    let code = io_err_code(err, "IO_ERROR");
    let message = match code.as_str() {
        "ENOENT" => "no such file or directory",
        "EPERM" => "operation not permitted",
        "EACCES" => "permission denied",
        "ENOTDIR" => "not a directory",
        _ => return err.to_string(),
    };
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    format!("{code}: {message}, {operation} '{}'", absolute.display())
}

fn list_claude_project_jsonl_files(
    project_dir: &Path,
    cutoff_ms: i64,
    depth: usize,
    out: &mut Vec<FileMeta>,
    errors: &mut Vec<Value>,
) {
    if depth > 3 {
        return;
    }
    let entries = match fs::read_dir(project_dir) {
        Ok(rd) => rd,
        Err(err) => {
            errors.push(json!({
                "source": "claude",
                "path": project_dir.to_string_lossy(),
                "code": io_err_code(&err, "READDIR_ERROR"),
                "message": io_err_message(&err,project_dir,"scandir"),
            }));
            return;
        }
    };
    let mut items: Vec<fs::DirEntry> = entries.filter_map(Result::ok).collect();
    items.sort_by_key(|e| e.file_name());
    for entry in items {
        let full = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            list_claude_project_jsonl_files(&full, cutoff_ms, depth + 1, out, errors);
        } else if ft.is_file()
            && full
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(".jsonl"))
        {
            match read_file_meta(&full, depth > 0) {
                Ok(meta) => {
                    if (meta.mtime_ms as i64) >= cutoff_ms && meta.size > 0 {
                        out.push(meta);
                    }
                }
                Err(err) => {
                    if err.kind() != std::io::ErrorKind::NotFound {
                        errors.push(json!({
                            "source": "claude",
                            "path": full.to_string_lossy(),
                            "code": io_err_code(&err, "STAT_ERROR"),
                            "message": io_err_message(&err,&full,"stat"),
                        }));
                    }
                }
            }
        }
    }
}

fn list_codex_jsonl_files(
    sessions_dir: &Path,
    cutoff_ms: i64,
    depth: usize,
    out: &mut Vec<FileMeta>,
    errors: &mut Vec<Value>,
) {
    if depth > 4 {
        return;
    }
    let entries = match fs::read_dir(sessions_dir) {
        Ok(rd) => rd,
        Err(err) => {
            errors.push(json!({
                "source": "codex",
                "path": sessions_dir.to_string_lossy(),
                "code": io_err_code(&err, "READDIR_ERROR"),
                "message": io_err_message(&err,sessions_dir,"scandir"),
            }));
            return;
        }
    };
    let mut items: Vec<fs::DirEntry> = entries.filter_map(Result::ok).collect();
    items.sort_by_key(|e| e.file_name());
    for entry in items {
        let full = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            list_codex_jsonl_files(&full, cutoff_ms, depth + 1, out, errors);
        } else if ft.is_file()
            && full
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(".jsonl"))
        {
            match read_file_meta(&full, false) {
                Ok(meta) => {
                    if (meta.mtime_ms as i64) >= cutoff_ms && meta.size > 0 {
                        out.push(meta);
                    }
                }
                Err(err) => {
                    if err.kind() != std::io::ErrorKind::NotFound {
                        errors.push(json!({
                            "source": "codex",
                            "path": full.to_string_lossy(),
                            "code": io_err_code(&err, "STAT_ERROR"),
                            "message": io_err_message(&err,&full,"stat"),
                        }));
                    }
                }
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct CachedFileEntry {
    pub offset: u64,
    pub size: u64,
    pub mtime_ms: f64,
    pub ino: u64,
    pub dev: u64,
    pub birthtime_ms: f64,
    pub head_hash: u32,
    pub carry: String,
    pub state: FileState,
    pub record: Value,
}

fn can_read_incrementally(cached: &CachedFileEntry, file_meta: &FileMeta) -> bool {
    if file_meta.size < cached.offset || file_meta.size < cached.size {
        return false;
    }
    if cached.ino != 0 && file_meta.ino != 0 && cached.ino != file_meta.ino {
        return false;
    }
    if cached.dev != 0 && file_meta.dev != 0 && cached.dev != file_meta.dev {
        return false;
    }
    if cached.birthtime_ms > 0.0
        && file_meta.birthtime_ms > 0.0
        && (cached.birthtime_ms - file_meta.birthtime_ms).abs() > 1.0
    {
        return false;
    }
    if file_meta.mtime_ms + 0.001 < cached.mtime_ms {
        return false;
    }
    if file_meta.size == cached.size && (file_meta.mtime_ms - cached.mtime_ms).abs() > 0.001 {
        return false;
    }
    true
}

fn is_unchanged_cache_entry(cached: &CachedFileEntry, file_meta: &FileMeta) -> bool {
    if !can_read_incrementally(cached, file_meta) {
        return false;
    }
    cached.size == file_meta.size
        && (cached.mtime_ms - file_meta.mtime_ms).abs() <= 0.001
        && cached.offset == file_meta.size
}

fn serialize_report_for_cache(report: &Value) -> Value {
    if !report.is_object() {
        return Value::Null;
    }
    let mut projects = Vec::new();
    if let Some(arr) = report.get("projects").and_then(Value::as_array) {
        for proj in arr {
            let mut models = Vec::new();
            if let Some(m_arr) = proj.get("models").and_then(Value::as_array) {
                for m in m_arr {
                    models.push(json!({
                        "model": m["model"],
                        "provider": m.get("provider").and_then(Value::as_str).unwrap_or("claude"),
                        "tokens": sanitize_tokens(&m["tokens"]).to_value(),
                    }));
                }
            }
            projects.push(json!({
                "name": proj.get("name").and_then(Value::as_str).unwrap_or("sin-proyecto"),
                "path": proj.get("path").and_then(Value::as_str).unwrap_or("sin-proyecto"),
                "providers": if proj["providers"].is_array() { proj["providers"].clone() } else { json!([]) },
                "sessions": number(&proj["sessions"]).unwrap_or(1.0).max(1.0),
                "lastSeen": if truthy(&proj["lastSeen"]) { proj["lastSeen"].clone() } else { Value::Null },
                "tokens": sanitize_tokens(&proj["tokens"]).to_value(),
                "models": models,
            }));
        }
    }

    let now = chrono::Utc::now().timestamp_millis();
    let generated_at = number(&report["generatedAt"])
        .map(|n| n as i64)
        .filter(|&n| n > 0)
        .unwrap_or(now);
    let updated_at = number(&report["updatedAt"])
        .map(|n| n as i64)
        .filter(|&n| n > 0)
        .unwrap_or(generated_at);

    json!({
        "generatedAt": generated_at,
        "updatedAt": updated_at,
        "lastError": if truthy(&report["lastError"]) { report["lastError"].clone() } else { Value::Null },
        "windowDays": number(&report["windowDays"]).map(|n| n as i64).filter(|&n| n > 0).unwrap_or(SIX_MONTHS_DAYS),
        "fromDate": if truthy(&report["fromDate"]) { report["fromDate"].clone() } else { Value::Null },
        "toDate": if truthy(&report["toDate"]) { report["toDate"].clone() } else { Value::Null },
        "coverage": if report["coverage"].is_object() { report["coverage"].clone() } else { Value::Null },
        "activity": if report["activity"].is_object() {
            json!({
                "days": if report["activity"]["days"].is_array() { report["activity"]["days"].clone() } else { json!([]) },
                "maxDailyTokens": number(&report["activity"]["maxDailyTokens"]).unwrap_or(0.0),
                "activeDaysCount": number(&report["activity"]["activeDaysCount"]).unwrap_or(0.0),
            })
        } else {
            json!({ "days": [], "maxDailyTokens": 0, "activeDaysCount": 0 })
        },
        "projects": projects,
        "totals": {
            "tokens": sanitize_tokens(&report["totals"]["tokens"]).to_value(),
            "projectsCount": projects.len(),
        },
    })
}

fn serialize_file_cache_entry(item: &CachedFileEntry) -> Value {
    let state = &item.state;
    let mut daily_out = serde_json::Map::new();
    for (day_key, day_data) in &state.daily {
        if day_data.tokens.total <= 0.0 {
            continue;
        }
        let mut by_model_out = serde_json::Map::new();
        for (model_name, tok) in &day_data.by_model {
            if tok.total <= 0.0 {
                continue;
            }
            by_model_out.insert(model_name.clone(), tok.to_value());
        }
        daily_out.insert(
            day_key.clone(),
            json!({
                "tokens": day_data.tokens.to_value(),
                "byHour": day_data.by_hour.to_vec(),
                "byModel": Value::Object(by_model_out),
            }),
        );
    }

    let dedup = if state.provider == "codex" {
        json!({
            "model": if state.model.is_empty() { "codex" } else { &state.model },
            "previous": {
                "input": state.previous.input.max(0.0),
                "cache": state.previous.cache.max(0.0),
                "output": state.previous.output.max(0.0),
                "total": state.previous.total.max(0.0),
            }
        })
    } else {
        let mut group_order: Vec<u64> = Vec::new();
        let mut groups_map: HashMap<u64, Value> = HashMap::new();
        for k in &state.seen_order {
            let Some(v) = state.seen_entries.get(k) else {
                continue;
            };
            if let Some(existing) = groups_map.get_mut(&v.group_id) {
                if let Some(keys_arr) = existing.get_mut("keys").and_then(Value::as_array_mut) {
                    keys_arr.push(json!(k));
                }
            } else {
                group_order.push(v.group_id);
                groups_map.insert(
                    v.group_id,
                    json!({
                        "keys": [k],
                        "dayKey": v.day_key,
                        "hour": v.hour,
                        "model": v.model,
                        "tok": v.tok.to_value(),
                    }),
                );
            }
        }
        let start = group_order
            .len()
            .saturating_sub(MAX_PERSISTED_SEEN_GROUPS_PER_FILE);
        let recent_groups: Vec<Value> = group_order[start..]
            .iter()
            .filter_map(|gid| groups_map.remove(gid))
            .collect();
        json!({ "seenEntries": recent_groups })
    };

    json!({
        "identity": {
            "size": item.size,
            "mtimeMs": item.mtime_ms,
            "ino": item.ino,
            "dev": item.dev,
            "birthtimeMs": item.birthtime_ms,
            "headHash": item.head_hash,
        },
        "offset": item.offset,
        "carry": item.carry,
        "provider": if state.provider == "codex" { "codex" } else { "claude" },
        "isSubagent": state.is_subagent,
        "projectSlug": state.project_slug,
        "cwd": state.cwd,
        "lastSeenMs": state.last_seen_ms,
        "hasUsage": state.has_usage,
        "daily": Value::Object(daily_out),
        "dedup": dedup,
    })
}

fn deserialize_file_cache_entry(
    raw_entry: &Value,
    cutoff_day_key: Option<&str>,
) -> Option<CachedFileEntry> {
    if !raw_entry.is_object() {
        return None;
    }
    let id = if raw_entry["identity"].is_object() {
        &raw_entry["identity"]
    } else {
        raw_entry
    };
    let offset_f = number(raw_entry.get("offset")?)?;
    let size_f = number(id.get("size")?)?;
    let mtime_ms = number(id.get("mtimeMs")?)?;
    if !offset_f.is_finite()
        || offset_f < 0.0
        || !size_f.is_finite()
        || size_f < 0.0
        || offset_f > size_f
        || !mtime_ms.is_finite()
        || mtime_ms <= 0.0
    {
        return None;
    }
    let offset = offset_f as u64;
    let size = size_f as u64;

    let provider = if raw_entry.get("provider").and_then(Value::as_str) == Some("codex") {
        "codex"
    } else {
        "claude"
    };
    let mut state = if provider == "codex" {
        FileState::new_codex()
    } else {
        let is_subagent = truthy(&raw_entry["isSubagent"]);
        let project_slug = raw_entry
            .get("projectSlug")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        FileState::new_claude(is_subagent, project_slug)
    };

    state.cwd = raw_entry
        .get("cwd")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    state.last_seen_ms = number(&raw_entry["lastSeenMs"]).unwrap_or(0.0) as i64;
    state.has_usage = truthy(&raw_entry["hasUsage"]);

    if let Some(daily_obj) = raw_entry.get("daily").and_then(Value::as_object) {
        for (day_key, day_data) in daily_obj {
            if day_key.is_empty() {
                continue;
            }
            if let Some(cutoff) = cutoff_day_key {
                if day_key.as_str() < cutoff {
                    continue;
                }
            }
            if !day_data.is_object() {
                continue;
            }
            let tok = sanitize_tokens(&day_data["tokens"]);
            if tok.total <= 0.0 {
                continue;
            }
            let mut by_hour = [0.0; 24];
            if let Some(arr) = day_data.get("byHour").and_then(Value::as_array) {
                for h in 0..24 {
                    by_hour[h] = arr
                        .get(h)
                        .and_then(number)
                        .map(|n| n.max(0.0))
                        .unwrap_or(0.0);
                }
            }
            let mut by_model = OrderedMap::new();
            if let Some(bm_obj) = day_data.get("byModel").and_then(Value::as_object) {
                for (model_name, m_tok) in bm_obj {
                    let clean_tok = sanitize_tokens(m_tok);
                    if clean_tok.total > 0.0 {
                        by_model.insert(model_name.clone(), clean_tok);
                    }
                }
            }
            state.daily.insert(
                day_key.clone(),
                DailyFileData {
                    tokens: tok,
                    by_hour,
                    by_model,
                },
            );
            state.has_usage = true;
        }
    }

    if let Some(raw_dedup) = raw_entry.get("dedup").filter(|d| d.is_object()) {
        if provider == "codex" {
            if let Some(m) = raw_dedup
                .get("model")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                state.model = m.to_string();
            }
            if let Some(prev) = raw_dedup.get("previous").filter(|p| p.is_object()) {
                state.previous = CodexPrevTotals {
                    input: number(&prev["input"]).unwrap_or(0.0).max(0.0),
                    cache: number(&prev["cache"]).unwrap_or(0.0).max(0.0),
                    output: number(&prev["output"]).unwrap_or(0.0).max(0.0),
                    total: number(&prev["total"]).unwrap_or(0.0).max(0.0),
                };
            }
        } else if let Some(seen_arr) = raw_dedup.get("seenEntries").and_then(Value::as_array) {
            for g in seen_arr {
                let Some(keys_val) = g.get("keys").and_then(Value::as_array) else {
                    continue;
                };
                let Some(day_key) = g
                    .get("dayKey")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let Some(model) = g
                    .get("model")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                if !g["tok"].is_object() {
                    continue;
                }
                let keys: Vec<String> = keys_val
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect();
                let hour = (number(&g["hour"]).unwrap_or(0.0) as isize).clamp(0, 23) as usize;
                let tok = sanitize_tokens(&g["tok"]);
                remember_seen_claude_entry(
                    &mut state,
                    &keys,
                    SeenClaudeEntry {
                        group_id: 0,
                        day_key: day_key.to_string(),
                        hour,
                        model: model.to_string(),
                        tok,
                    },
                );
            }
        }
    }

    let carry = raw_entry
        .get("carry")
        .and_then(Value::as_str)
        .filter(|s| s.encode_utf16().count() <= MAX_LINE_CARRY_BYTES)
        .unwrap_or("")
        .to_string();

    let record = to_file_record(&state);

    Some(CachedFileEntry {
        offset,
        size,
        mtime_ms,
        ino: number(&id["ino"]).unwrap_or(0.0).max(0.0) as u64,
        dev: number(&id["dev"]).unwrap_or(0.0).max(0.0) as u64,
        birthtime_ms: number(&id["birthtimeMs"]).unwrap_or(0.0).max(0.0),
        head_hash: number(&id["headHash"]).unwrap_or(0.0).max(0.0) as u32,
        carry,
        state,
        record,
    })
}

static ATOMIC_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub fn save_project_usage_cache(
    cache_file_path: &Path,
    file_cache_map: &HashMap<PathBuf, CachedFileEntry>,
    last_valid_report: Option<&Value>,
    now: i64,
) -> bool {
    if cache_file_path.as_os_str().is_empty() {
        return false;
    }
    if let Some(dir) = cache_file_path.parent() {
        if !dir.exists() && fs::create_dir_all(dir).is_err() {
            return false;
        }
    }
    let mut files_obj = serde_json::Map::new();
    for (path, item) in file_cache_map {
        let key = path.to_string_lossy().to_string();
        if key.is_empty() {
            continue;
        }
        files_obj.insert(key, serialize_file_cache_entry(item));
    }
    let payload = json!({
        "version": CACHE_SCHEMA_VERSION,
        "pricesAsOf": PRICES_AS_OF,
        "savedAt": now,
        "files": Value::Object(files_obj),
        "lastReport": last_valid_report.map(serialize_report_for_cache).unwrap_or(Value::Null),
    });
    let seq = ATOMIC_TMP_SEQ.fetch_add(1, AtomicOrdering::Relaxed) + 1;
    let tmp_path =
        cache_file_path.with_extension(format!("json.{}.{}.{}.tmp", std::process::id(), now, seq));
    let Ok(serialized) = serde_json::to_string(&payload) else {
        return false;
    };
    if fs::write(&tmp_path, serialized).is_err() {
        let _ = fs::remove_file(&tmp_path);
        return false;
    }
    if fs::rename(&tmp_path, cache_file_path).is_err() {
        let _ = fs::remove_file(&tmp_path);
        return false;
    }
    true
}

#[derive(Clone, Debug)]
pub struct LoadedProjectUsageCache {
    pub version: i64,
    pub prices_as_of: Option<String>,
    pub saved_at: Option<i64>,
    pub cache_size: usize,
    pub files: HashMap<PathBuf, CachedFileEntry>,
    pub last_report: Option<Value>,
}

pub fn load_project_usage_cache(
    cache_file_path: &Path,
    now: i64,
    max_cached_files: usize,
    summary_only: bool,
) -> Option<LoadedProjectUsageCache> {
    if cache_file_path.as_os_str().is_empty() || !cache_file_path.exists() {
        return None;
    }
    let raw = fs::read_to_string(cache_file_path).ok()?;
    if raw.is_empty() {
        return None;
    }
    let parsed: Value = crate::js::from_str(&raw).ok()?;
    if !parsed.is_object() {
        return None;
    }
    if parsed.get("version").and_then(Value::as_i64) != Some(CACHE_SCHEMA_VERSION) {
        return None;
    }
    let files_obj = parsed.get("files").and_then(Value::as_object)?;

    let price_table = default_model_prices();
    let last_report = parsed
        .get("lastReport")
        .filter(|v| v.is_object())
        .and_then(|r| reprice_usage_report(r, &price_table));
    let prices_as_of = parsed
        .get("pricesAsOf")
        .and_then(Value::as_str)
        .map(str::to_string);
    let saved_at = parsed
        .get("savedAt")
        .and_then(number)
        .map(|n| n as i64)
        .filter(|&n| n > 0);

    if summary_only {
        return Some(LoadedProjectUsageCache {
            version: CACHE_SCHEMA_VERSION,
            prices_as_of,
            saved_at,
            cache_size: files_obj.len(),
            files: HashMap::new(),
            last_report,
        });
    }

    let cutoff_ms = start_of_local_day_ms(now - SIX_MONTHS_DAYS * DAY_MS);
    let cutoff_day_key = local_day_key(cutoff_ms);
    let mut entries: Vec<(PathBuf, CachedFileEntry)> = Vec::new();

    for (file_path, raw_entry) in files_obj {
        if file_path.is_empty() {
            continue;
        }
        if let Some(entry) = deserialize_file_cache_entry(raw_entry, Some(&cutoff_day_key)) {
            entries.push((PathBuf::from(file_path), entry));
        }
    }

    if entries.len() > max_cached_files {
        entries.sort_by(|a, b| {
            b.1.mtime_ms
                .partial_cmp(&a.1.mtime_ms)
                .unwrap_or(Ordering::Equal)
        });
        entries.truncate(max_cached_files);
    }

    let cache_size = entries.len();
    Some(LoadedProjectUsageCache {
        version: CACHE_SCHEMA_VERSION,
        prices_as_of,
        saved_at,
        cache_size,
        files: entries.into_iter().collect(),
        last_report,
    })
}

pub fn build_initial_empty_report(now: i64) -> Value {
    let mut base = aggregate_usage_records(&[], now, SIX_MONTHS_DAYS, None);
    base["updatedAt"] = Value::Null;
    base["computing"] = json!(true);
    base["coverage"]["status"] = json!("computing");
    base
}

#[derive(Clone, Debug, Default)]
pub struct ScanStats {
    pub scanned_files: usize,
    pub cached_files: usize,
    pub incremental_files: usize,
    pub full_read_files: usize,
    pub bytes_read: u64,
    pub unreadable_files: usize,
    pub cache_size: usize,
}

impl ScanStats {
    pub fn to_value(&self) -> Value {
        json!({
            "scannedFiles": self.scanned_files,
            "cachedFiles": self.cached_files,
            "incrementalFiles": self.incremental_files,
            "fullReadFiles": self.full_read_files,
            "bytesRead": self.bytes_read,
            "unreadableFiles": self.unreadable_files,
            "cacheSize": self.cache_size,
        })
    }
}

pub struct IncrementalScanner {
    claude_projects_dir: Option<PathBuf>,
    codex_sessions_dir: Option<PathBuf>,
    max_cached_files: usize,
    cache_file_path: Option<PathBuf>,
    save_throttle_ms: i64,
    file_cache: HashMap<PathBuf, CachedFileEntry>,
    last_valid_report: Option<Value>,
    cache_dirty: bool,
    last_saved_at: i64,
}

impl IncrementalScanner {
    pub fn new(
        claude_projects_dir: Option<PathBuf>,
        codex_sessions_dir: Option<PathBuf>,
        cache_file_path: Option<PathBuf>,
        max_cached_files: usize,
        save_throttle_ms: i64,
    ) -> Self {
        let mut scanner = Self {
            claude_projects_dir,
            codex_sessions_dir,
            max_cached_files: if max_cached_files == 0 {
                DEFAULT_MAX_CACHED_FILES
            } else {
                max_cached_files
            },
            cache_file_path,
            save_throttle_ms: save_throttle_ms.max(0),
            file_cache: HashMap::new(),
            last_valid_report: None,
            cache_dirty: false,
            last_saved_at: 0,
        };

        if let Some(ref path) = scanner.cache_file_path {
            let existed = path.exists();
            let now = chrono::Utc::now().timestamp_millis();
            if let Some(loaded) =
                load_project_usage_cache(path, now, scanner.max_cached_files, false)
            {
                scanner.file_cache = loaded.files;
                scanner.last_valid_report = loaded.last_report;
                if loaded.prices_as_of.as_deref() != Some(PRICES_AS_OF)
                    || scanner.last_valid_report.is_none()
                {
                    scanner.cache_dirty = true;
                }
            } else if existed {
                scanner.cache_dirty = true;
            }
        }

        scanner
    }

    pub fn persist_cache_now(&mut self, now: i64) -> bool {
        let Some(ref path) = self.cache_file_path else {
            return false;
        };
        let ok =
            save_project_usage_cache(path, &self.file_cache, self.last_valid_report.as_ref(), now);
        if ok {
            self.cache_dirty = false;
            self.last_saved_at = now;
        }
        ok
    }

    pub fn flush_cache(&mut self, now: i64) -> bool {
        if self.cache_file_path.is_none() || !self.cache_dirty {
            return false;
        }
        self.persist_cache_now(now)
    }

    pub fn stop(&mut self) -> bool {
        let now = chrono::Utc::now().timestamp_millis();
        self.flush_cache(now)
    }

    pub fn get_cache_size(&self) -> usize {
        self.file_cache.len()
    }

    pub fn get_cache_file_path(&self) -> Option<&Path> {
        self.cache_file_path.as_deref()
    }

    pub fn get_last_saved_at(&self) -> i64 {
        self.last_saved_at
    }

    pub fn is_cache_dirty(&self) -> bool {
        self.cache_dirty
    }

    pub fn get_file_cache_entry(&self, file_path: &Path) -> Option<Value> {
        let item = self.file_cache.get(file_path)?;
        Some(json!({
            "offset": item.offset,
            "size": item.size,
            "mtimeMs": item.mtime_ms,
            "ino": item.ino,
            "dev": item.dev,
            "birthtimeMs": item.birthtime_ms,
            "headHash": item.head_hash,
            "carry": item.carry,
        }))
    }

    fn enforce_cache_bound(&mut self) -> bool {
        if self.file_cache.len() <= self.max_cached_files {
            return false;
        }
        let mut entries: Vec<(PathBuf, f64)> = self
            .file_cache
            .iter()
            .map(|(k, v)| (k.clone(), v.mtime_ms))
            .collect();
        entries.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(Ordering::Equal));
        let to_remove = self.file_cache.len() - self.max_cached_files;
        for (k, _) in entries.into_iter().take(to_remove) {
            self.file_cache.remove(&k);
        }
        to_remove > 0
    }

    fn process_file_meta(
        &mut self,
        f: &FileMeta,
        provider: &str,
        project_slug: Option<String>,
        cutoff_day_key: &str,
        stats: &mut ScanStats,
        errors: &mut Vec<Value>,
    ) -> Option<Value> {
        if let Some(cached) = self.file_cache.get_mut(&f.file_path) {
            if is_unchanged_cache_entry(cached, f) {
                if prune_file_state_days(&mut cached.state, cutoff_day_key) {
                    cached.record = to_file_record(&cached.state);
                    self.cache_dirty = true;
                }
                stats.cached_files += 1;
                return Some(cached.record.clone());
            }
        }

        let cached_opt = self.file_cache.get(&f.file_path).cloned();
        let mut incremental = cached_opt
            .as_ref()
            .is_some_and(|c| can_read_incrementally(c, f) && c.offset > 0 && f.size > c.offset);

        if incremental {
            if let Some(ref c) = cached_opt {
                if c.head_hash != 0 {
                    let check_len = (c.offset as usize).min(FILE_HEAD_HASH_BYTES);
                    if let Some(current_hash) = read_file_head_hash(&f.file_path, check_len) {
                        if current_hash != c.head_hash {
                            incremental = false;
                        }
                    }
                }
            }
        }

        let mut state = if incremental {
            cached_opt.as_ref().unwrap().state.clone()
        } else if provider == "codex" {
            FileState::new_codex()
        } else {
            FileState::new_claude(f.is_subagent, project_slug)
        };
        let start_offset = if incremental {
            cached_opt.as_ref().unwrap().offset
        } else {
            0
        };
        let initial_carry = if incremental {
            cached_opt.as_ref().unwrap().carry.as_str()
        } else {
            ""
        };

        let stream_res = if provider == "codex" {
            stream_jsonl_file_incremental(
                &f.file_path,
                start_offset,
                f.size,
                |line| process_codex_jsonl_line(&mut state, line),
                initial_carry,
            )
        } else {
            stream_jsonl_file_incremental(
                &f.file_path,
                start_offset,
                f.size,
                |line| process_claude_jsonl_line(&mut state, line),
                initial_carry,
            )
        };

        match stream_res {
            Ok(res) => {
                prune_file_state_days(&mut state, cutoff_day_key);
                let record = to_file_record(&state);
                let head_hash = if incremental
                    && cached_opt.as_ref().is_some_and(|c| c.head_hash != 0)
                {
                    cached_opt.as_ref().unwrap().head_hash
                } else if let Some(h) = res.head_hash {
                    h
                } else {
                    read_file_head_hash(&f.file_path, (f.size as usize).min(FILE_HEAD_HASH_BYTES))
                        .unwrap_or(0)
                };

                self.file_cache.insert(
                    f.file_path.clone(),
                    CachedFileEntry {
                        offset: res.next_offset,
                        size: f.size,
                        mtime_ms: f.mtime_ms,
                        ino: f.ino,
                        dev: f.dev,
                        birthtime_ms: f.birthtime_ms,
                        head_hash,
                        carry: res.carry,
                        state,
                        record: record.clone(),
                    },
                );

                stats.bytes_read += res.bytes_read;
                if incremental {
                    stats.incremental_files += 1;
                } else {
                    stats.full_read_files += 1;
                }
                Some(record)
            }
            Err(err) => {
                stats.unreadable_files += 1;
                errors.push(json!({
                    "source": provider,
                    "path": f.file_path.to_string_lossy(),
                    "code": io_err_code(&err, "READ_ERROR"),
                    "message": io_err_message(&err,&f.file_path,"open"),
                }));
                cached_opt.map(|c| c.record)
            }
        }
    }

    pub fn scan(&mut self, now: i64, force_save: bool) -> (Value, ScanStats) {
        let cutoff_ms = start_of_local_day_ms(now - SIX_MONTHS_DAYS * DAY_MS);
        let cutoff_day_key = local_day_key(cutoff_ms);
        let mut active_files: HashSet<PathBuf> = HashSet::new();
        let mut records: Vec<Value> = Vec::new();
        let mut errors: Vec<Value> = Vec::new();
        let mut stats = ScanStats::default();

        let claude_configured = self
            .claude_projects_dir
            .as_ref()
            .is_some_and(|p| !p.as_os_str().is_empty());
        let codex_configured = self
            .codex_sessions_dir
            .as_ref()
            .is_some_and(|p| !p.as_os_str().is_empty());
        let mut claude_available = false;
        let mut codex_available = false;
        let mut scan_changed_cache = false;

        if claude_configured {
            let claude_dir = self.claude_projects_dir.clone().unwrap();
            match fs::read_dir(&claude_dir) {
                Ok(rd) => {
                    claude_available = true;
                    let mut dirs: Vec<fs::DirEntry> = rd.filter_map(Result::ok).collect();
                    dirs.sort_by_key(|d| d.file_name());
                    for dirent in dirs {
                        if !dirent.file_type().is_ok_and(|ft| ft.is_dir()) {
                            continue;
                        }
                        let project_slug = dirent.file_name().to_string_lossy().to_string();
                        let project_full_dir = dirent.path();
                        let mut files = Vec::new();
                        list_claude_project_jsonl_files(
                            &project_full_dir,
                            cutoff_ms,
                            0,
                            &mut files,
                            &mut errors,
                        );
                        for f in files {
                            stats.scanned_files += 1;
                            active_files.insert(f.file_path.clone());
                            if let Some(rec) = self.process_file_meta(
                                &f,
                                "claude",
                                Some(project_slug.clone()),
                                &cutoff_day_key,
                                &mut stats,
                                &mut errors,
                            ) {
                                records.push(rec);
                            }
                        }
                    }
                }
                Err(err) => {
                    errors.push(json!({
                        "source": "claude",
                        "path": claude_dir.to_string_lossy(),
                        "code": io_err_code(&err, "SOURCE_UNAVAILABLE"),
                        "message": io_err_message(&err,&claude_dir,"scandir"),
                    }));
                }
            }
        }

        if codex_configured {
            let codex_dir = self.codex_sessions_dir.clone().unwrap();
            match fs::metadata(&codex_dir) {
                Ok(st) if st.is_dir() => {
                    codex_available = true;
                    let mut codex_files = Vec::new();
                    list_codex_jsonl_files(&codex_dir, cutoff_ms, 0, &mut codex_files, &mut errors);
                    for f in codex_files {
                        stats.scanned_files += 1;
                        active_files.insert(f.file_path.clone());
                        if let Some(rec) = self.process_file_meta(
                            &f,
                            "codex",
                            None,
                            &cutoff_day_key,
                            &mut stats,
                            &mut errors,
                        ) {
                            records.push(rec);
                        }
                    }
                }
                Ok(_) => {}
                Err(err) => {
                    errors.push(json!({
                        "source": "codex",
                        "path": codex_dir.to_string_lossy(),
                        "code": io_err_code(&err, "SOURCE_UNAVAILABLE"),
                        "message": io_err_message(&err,&codex_dir,"stat"),
                    }));
                }
            }
        }

        if claude_available || codex_available {
            let before = self.file_cache.len();
            self.file_cache.retain(|k, _| active_files.contains(k));
            if self.file_cache.len() != before {
                scan_changed_cache = true;
            }
        }
        if self.enforce_cache_bound() {
            scan_changed_cache = true;
        }
        if stats.full_read_files > 0 || stats.incremental_files > 0 {
            scan_changed_cache = true;
        }

        let sources_configured = (claude_configured as usize) + (codex_configured as usize);
        let sources_available = (claude_available as usize) + (codex_available as usize);
        let non_enoent_errors = errors
            .iter()
            .filter(|e| e.get("code").and_then(Value::as_str) != Some("ENOENT"))
            .count();
        let all_sources_failed = sources_configured > 0 && sources_available == 0;
        let has_file_errors = stats.unreadable_files > 0 || non_enoent_errors > 0;

        let status = if all_sources_failed {
            "error"
        } else if has_file_errors {
            if stats.scanned_files > 0 && records.is_empty() {
                "error"
            } else {
                "partial"
            }
        } else {
            "ok"
        };

        let errors_slice: Vec<Value> = errors.iter().take(25).cloned().collect();
        let coverage = json!({
            "sourcesConfigured": sources_configured,
            "sourcesAvailable": sources_available,
            "claudeAvailable": claude_available,
            "codexAvailable": codex_available,
            "scannedFiles": stats.scanned_files,
            "cachedFiles": stats.cached_files,
            "incrementalFiles": stats.incremental_files,
            "fullReadFiles": stats.full_read_files,
            "bytesRead": stats.bytes_read,
            "unreadableFiles": stats.unreadable_files,
            "errorCount": errors.len(),
            "errors": errors_slice,
            "status": status,
        });

        let first_err_msg = errors
            .first()
            .and_then(|e| e.get("message").and_then(Value::as_str))
            .map(str::to_string);

        stats.cache_size = self.file_cache.len();

        if (status == "error" || (status == "partial" && records.is_empty()))
            && self.last_valid_report.is_some()
        {
            let mut stale_report = self.last_valid_report.clone().unwrap();
            stale_report["stale"] = json!(true);
            stale_report["lastError"] = json!(
                first_err_msg.unwrap_or_else(|| "No se pudo leer la fuente de uso".to_string())
            );
            stale_report["coverage"] = coverage;
            return (stale_report, stats);
        }

        let had_previous_report = self.last_valid_report.is_some();
        let mut report = aggregate_usage_records(&records, now, SIX_MONTHS_DAYS, Some(coverage));

        if status == "error" {
            report["stale"] = json!(self.last_valid_report.is_some());
            report["lastError"] = json!(
                first_err_msg.unwrap_or_else(|| "No se pudo leer la fuente de uso".to_string())
            );
        } else if status == "partial" {
            report["lastError"] =
                json!(first_err_msg.unwrap_or_else(|| "Lectura parcial de sesiones".to_string()));
            self.last_valid_report = Some(report.clone());
            if !had_previous_report {
                scan_changed_cache = true;
            }
        } else {
            self.last_valid_report = Some(report.clone());
            if !had_previous_report {
                scan_changed_cache = true;
            }
        }

        if status != "error" {
            if scan_changed_cache {
                self.cache_dirty = true;
            }
            if self.cache_dirty && self.cache_file_path.is_some() {
                let can_save_now = force_save
                    || self.last_saved_at == 0
                    || self.save_throttle_ms <= 0
                    || now - self.last_saved_at >= self.save_throttle_ms;
                if can_save_now {
                    self.persist_cache_now(now);
                }
            }
        }

        stats.cache_size = self.file_cache.len();
        (report, stats)
    }
}

#[derive(Clone, Debug)]
pub struct ProjectUsageOptions {
    pub claude_projects_dir: Option<PathBuf>,
    pub codex_sessions_dir: Option<PathBuf>,
    pub cache_file_path: Option<PathBuf>,
    pub cache_ttl_ms: i64,
    pub max_cached_files: usize,
    pub save_throttle_ms: i64,
}

impl Default for ProjectUsageOptions {
    fn default() -> Self {
        let home = dirs::home_dir().unwrap_or_default();
        let claude_projects_dir = Some(home.join(".claude/projects"));
        let codex_home = std::env::var_os("CODEX_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".codex"));
        let codex_sessions_dir = Some(codex_home.join("sessions"));
        let cache_file_path = Some(crate::paths::data_dir().join("project-usage-cache.json"));
        Self {
            claude_projects_dir,
            codex_sessions_dir,
            cache_file_path,
            cache_ttl_ms: 15_000,
            max_cached_files: DEFAULT_MAX_CACHED_FILES,
            save_throttle_ms: DEFAULT_CACHE_SAVE_THROTTLE_MS,
        }
    }
}

struct AggregatorState {
    stopped: bool,
    last_report: Option<Value>,
    last_updated_at: Option<i64>,
    last_scan_started_at: i64,
    computing: bool,
    has_completed_live_scan: bool,
    queued_scan: Option<(i64, bool)>,
    last_stats: ScanStats,
}

struct SharedAggregator {
    opts: ProjectUsageOptions,
    state: Mutex<AggregatorState>,
    cond: Condvar,
    notify: tokio::sync::Notify,
    scanner: Mutex<Option<IncrementalScanner>>,
    save_scheduled: AtomicBool,
}

pub struct ProjectUsage {
    inner: Arc<SharedAggregator>,
}

impl Default for ProjectUsage {
    fn default() -> Self {
        Self::with_options(ProjectUsageOptions::default())
    }
}

impl ProjectUsage {
    pub fn at(
        claude_projects_dir: PathBuf,
        codex_sessions_dir: PathBuf,
        cache_file_path: Option<PathBuf>,
    ) -> Self {
        Self::with_options(ProjectUsageOptions {
            claude_projects_dir: Some(claude_projects_dir),
            codex_sessions_dir: Some(codex_sessions_dir),
            cache_file_path,
            cache_ttl_ms: 15_000,
            max_cached_files: DEFAULT_MAX_CACHED_FILES,
            save_throttle_ms: DEFAULT_CACHE_SAVE_THROTTLE_MS,
        })
    }

    pub fn with_options(opts: ProjectUsageOptions) -> Self {
        let mut last_report = None;
        let mut last_updated_at = None;
        let mut last_stats = ScanStats::default();

        if let Some(ref cache_path) = opts.cache_file_path {
            let now = chrono::Utc::now().timestamp_millis();
            if let Some(persisted) =
                load_project_usage_cache(cache_path, now, opts.max_cached_files, true)
            {
                if let Some(mut rep) = persisted.last_report {
                    let upd = number(&rep["updatedAt"])
                        .or_else(|| number(&rep["generatedAt"]))
                        .map(|n| n as i64)
                        .or(persisted.saved_at)
                        .unwrap_or(now);
                    rep["stale"] = json!(true);
                    rep["computing"] = json!(true);
                    last_report = Some(rep);
                    last_updated_at = Some(upd);
                    last_stats.cache_size = persisted.cache_size;
                }
            }
        }

        let shared = Arc::new(SharedAggregator {
            opts,
            state: Mutex::new(AggregatorState {
                stopped: false,
                last_report,
                last_updated_at,
                last_scan_started_at: 0,
                computing: false,
                has_completed_live_scan: false,
                queued_scan: None,
                last_stats,
            }),
            cond: Condvar::new(),
            notify: tokio::sync::Notify::new(),
            scanner: Mutex::new(None),
            save_scheduled: AtomicBool::new(false),
        });

        Self { inner: shared }
    }

    fn build_response_snapshot(st: &AggregatorState, now: i64) -> Value {
        match &st.last_report {
            None => {
                let mut empty = build_initial_empty_report(now);
                empty["computing"] = json!(st.computing);
                empty["updatedAt"] = st.last_updated_at.map(|u| json!(u)).unwrap_or(Value::Null);
                empty
            }
            Some(rep) => {
                let is_startup_stale = !st.has_completed_live_scan;
                let mut out = rep.clone();
                out["stale"] = json!(truthy(&rep["stale"]) || is_startup_stale);
                out["computing"] = json!(st.computing || is_startup_stale);
                out["updatedAt"] = st.last_updated_at.map(|u| json!(u)).unwrap_or(Value::Null);
                crate::js::normalize(&mut out);
                out
            }
        }
    }

    fn trigger_scan_if_needed(&self, now: i64, force: bool) {
        let mut st = self.inner.state.lock().unwrap();
        if st.stopped {
            return;
        }
        if st.computing {
            if force {
                st.queued_scan = Some((now, true));
            }
            return;
        }
        let ttl_expired = !st.has_completed_live_scan
            || st.last_updated_at.is_none()
            || self.inner.opts.cache_ttl_ms <= 0
            || now - st.last_updated_at.unwrap_or(0) >= self.inner.opts.cache_ttl_ms;

        if force || st.last_report.is_none() || ttl_expired {
            st.computing = true;
            st.last_scan_started_at = now;
            drop(st);

            let shared = self.inner.clone();
            std::thread::spawn(move || {
                Self::worker_loop(shared, now);
            });
        }
    }

    fn worker_loop(shared: Arc<SharedAggregator>, initial_now: i64) {
        let mut current_now = initial_now;
        loop {
            let (report, stats) = {
                let mut scanner_guard = shared.scanner.lock().unwrap();
                let scanner = scanner_guard.get_or_insert_with(|| {
                    IncrementalScanner::new(
                        shared.opts.claude_projects_dir.clone(),
                        shared.opts.codex_sessions_dir.clone(),
                        shared.opts.cache_file_path.clone(),
                        shared.opts.max_cached_files,
                        shared.opts.save_throttle_ms,
                    )
                });
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    scanner.scan(current_now, false)
                }));
                match result {
                    Ok(result) => result,
                    Err(_) => {
                        let mut report = build_initial_empty_report(current_now);
                        report["computing"] = json!(false);
                        report["stale"] = json!(true);
                        report["lastError"] = json!("Error interno al leer el uso por proyecto");
                        report["coverage"] = json!({"sourcesConfigured":2,"sourcesAvailable":0,"claudeAvailable":false,"codexAvailable":false,"scannedFiles":0,"cachedFiles":0,"incrementalFiles":0,"fullReadFiles":0,"bytesRead":0,"unreadableFiles":0,"errorCount":1,"errors":[{"source":"worker","path":"","code":"WORKER_SCAN_ERROR","message":report["lastError"]}],"status":"error"});
                        (
                            report,
                            ScanStats {
                                cache_size: scanner.get_cache_size(),
                                ..Default::default()
                            },
                        )
                    }
                }
            };

            Self::schedule_cache_save(&shared, current_now);

            let mut st = shared.state.lock().unwrap();
            st.has_completed_live_scan = true;
            st.last_stats = stats;

            if truthy(&report["stale"])
                && st
                    .last_report
                    .as_ref()
                    .is_some_and(|prev| !truthy(&prev["stale"]))
            {
                if let Some(ref mut prev) = st.last_report {
                    prev["stale"] = json!(true);
                    prev["lastError"] = report["lastError"].clone();
                    prev["coverage"] = report["coverage"].clone();
                }
            } else {
                let upd = number(&report["updatedAt"])
                    .or_else(|| number(&report["generatedAt"]))
                    .map(|n| n as i64)
                    .unwrap_or(current_now);
                st.last_updated_at = Some(upd);
                st.last_report = Some(report);
            }

            if st.stopped {
                st.queued_scan = None;
                st.computing = false;
                shared.cond.notify_all();
                shared.notify.notify_waiters();
                break;
            }

            if let Some((next_now, _)) = st.queued_scan.take() {
                current_now = next_now;
                st.last_scan_started_at = current_now;
                drop(st);
                continue;
            }

            st.computing = false;
            shared.cond.notify_all();
            shared.notify.notify_waiters();
            break;
        }
    }

    fn schedule_cache_save(shared: &Arc<SharedAggregator>, now: i64) {
        let delay = {
            let guard = shared.scanner.lock().unwrap();
            let Some(scanner) = guard
                .as_ref()
                .filter(|s| s.cache_dirty && s.cache_file_path.is_some())
            else {
                return;
            };
            (scanner.save_throttle_ms - (now - scanner.last_saved_at).max(0)).max(25) as u64
        };
        if shared.save_scheduled.swap(true, AtomicOrdering::SeqCst) {
            return;
        }
        let weak = Arc::downgrade(shared);
        std::thread::spawn(move || {
            std::thread::sleep(StdDuration::from_millis(delay));
            let Some(shared) = weak.upgrade() else {
                return;
            };
            if !shared.state.lock().unwrap().stopped {
                if let Some(scanner) = shared.scanner.lock().unwrap().as_mut() {
                    scanner.flush_cache(chrono::Utc::now().timestamp_millis());
                }
            }
            shared.save_scheduled.store(false, AtomicOrdering::SeqCst);
        });
    }

    pub fn report(&self, force: bool, now: i64) -> Value {
        self.trigger_scan_if_needed(now, force);
        let st = self.inner.state.lock().unwrap();
        Self::build_response_snapshot(&st, now)
    }

    pub async fn refresh(&self, force: bool, now: i64) -> Value {
        self.trigger_scan_if_needed(now, force);
        loop {
            let notified = self.inner.notify.notified();
            let mut notified = std::pin::pin!(notified);
            {
                let st = self.inner.state.lock().unwrap();
                if (!st.computing && st.last_report.is_some() && st.has_completed_live_scan)
                    || st.stopped
                {
                    return Self::build_response_snapshot(&st, now);
                }
                notified.as_mut().enable();
            }
            notified.await;
        }
    }

    pub fn stop(&self) {
        {
            let mut st = self.inner.state.lock().unwrap();
            st.stopped = true;
            st.queued_scan = None;
            while st.computing {
                let (next_st, timeout) = self
                    .inner
                    .cond
                    .wait_timeout(st, StdDuration::from_millis(1500))
                    .unwrap();
                st = next_st;
                if timeout.timed_out() {
                    st.computing = false;
                    break;
                }
            }
        }
        if let Ok(mut scanner_guard) = self.inner.scanner.lock() {
            if let Some(ref mut scanner) = *scanner_guard {
                scanner.stop();
            }
        }
        self.inner.cond.notify_all();
        self.inner.notify.notify_waiters();
    }

    pub fn get_cache_size(&self) -> usize {
        self.inner.state.lock().unwrap().last_stats.cache_size
    }

    pub fn get_cache_file_path(&self) -> Option<&Path> {
        self.inner.opts.cache_file_path.as_deref()
    }

    pub fn get_stats(&self) -> Value {
        let st = self.inner.state.lock().unwrap();
        let mut v = st.last_stats.to_value();
        v["computing"] = json!(st.computing);
        v["updatedAt"] = st.last_updated_at.map(|u| json!(u)).unwrap_or(Value::Null);
        v["lastScanStartedAt"] = json!(st.last_scan_started_at);
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[tokio::test]
    async fn task8_throttled_cache_saves_without_another_scan() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("claude/proyecto");
        fs::create_dir_all(&root).unwrap();
        let path = root.join("sesion.jsonl");
        let cache = d.path().join("cache.json");
        let now = chrono::Utc::now().timestamp_millis();
        let line = json!({"type":"assistant","timestamp":chrono::Utc::now().to_rfc3339(),"cwd":"E:/proyecto","message":{"model":"claude-opus-5-5","usage":{"input_tokens":1.5}}}).to_string()+"\n";
        fs::write(&path, &line).unwrap();
        let agg = ProjectUsage::with_options(ProjectUsageOptions {
            claude_projects_dir: Some(d.path().join("claude")),
            codex_sessions_dir: None,
            cache_file_path: Some(cache.clone()),
            cache_ttl_ms: 0,
            max_cached_files: 10,
            save_throttle_ms: 50,
        });
        agg.refresh(false, now).await;
        fs::write(&path, line.repeat(2)).unwrap();
        assert_eq!(
            agg.refresh(false, now + 1).await["totals"]["tokens"]["total"],
            3
        );
        let deadline = tokio::time::Instant::now() + StdDuration::from_secs(2);
        loop {
            let disk: Value = serde_json::from_str(&fs::read_to_string(&cache).unwrap()).unwrap();
            if disk["lastReport"]["totals"]["tokens"]["total"].as_f64() == Some(3.0) {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "no se ejecutó el guardado diferido"
            );
            tokio::time::sleep(StdDuration::from_millis(20)).await;
        }
        agg.stop();
    }

    #[test]
    fn task8_cache_coercions_null_rates_and_fractional_tokens() {
        let raw = json!({"offset":"10","identity":{"size":"10","mtimeMs":"123"},"provider":"claude","carry":"á","daily":{"2026-10-30":{"tokens":{"input":1.5},"byModel":{"z":{"input":1.5}}}}});
        let entry = deserialize_file_cache_entry(&raw, None).unwrap();
        assert_eq!(entry.record["daily"]["2026-10-30"]["tokens"]["total"], 1.5);
        let saved = serialize_file_cache_entry(&entry);
        assert_eq!(saved["carry"], "á");
        let prices =
            json!({"test":{"input":1,"cacheWrite":2,"cacheWrite5m":null,"cacheWrite1h":null}});
        assert_eq!(
            estimate_model_cost_usd(
                &json!({"cacheWrite":100,"cacheWrite1h":30}),
                "test",
                "",
                &prices
            ),
            Some(0.0)
        );
        assert_eq!(
            resolve_cache_write_breakdown_value(
                &json!({"cacheWrite":100,"cacheWrite1h":30,"cacheWrite5m":null})
            ),
            (70.0, 30.0, 100.0)
        );
    }

    #[test]
    fn task8_project_errors_and_localized_order_match_js() {
        let f: Value = serde_json::from_str(include_str!("parity_reference.json")).unwrap();
        let mut scanner = IncrementalScanner::new(
            Some("fixture-paridad-fuente-ausente".into()),
            None,
            None,
            10,
            0,
        );
        let (mut report, _) = scanner.scan(f["now"].as_i64().unwrap(), false);
        let absolute = std::path::absolute("fixture-paridad-fuente-ausente").unwrap();
        report["coverage"]["errors"][0]["message"] = json!(report["coverage"]["errors"][0]
            ["message"]
            .as_str()
            .unwrap()
            .replace(absolute.to_str().unwrap(), "<fuente>"));
        assert_eq!(report["coverage"]["errors"][0], f["absentError"]);
        #[cfg(windows)]
        {
            let records: Vec<Value> = f["names"]
                .as_array()
                .unwrap()
                .iter()
                .map(|name| {
                    let mut record = f["projects"][0]["record"].clone();
                    record["cwd"] = json!(format!("E:/{}", name.as_str().unwrap()));
                    record
                })
                .collect();
            let report = aggregate_usage_records(&records, f["now"].as_i64().unwrap(), 183, None);
            let names: Vec<Value> = report["projects"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| p["name"].clone())
                .collect();
            assert_eq!(json!(names), f["orderedProjects"]);
        }
    }

    #[test]
    fn task8_project_reference_from_original_js() {
        let fixture: Value = serde_json::from_str(include_str!("parity_reference.json")).unwrap();
        let now = fixture["now"].as_i64().unwrap();
        fn same(mut actual: Value, mut expected: Value) {
            crate::js::normalize(&mut actual);
            crate::js::normalize(&mut expected);
            fn check(a: &Value, b: &Value, path: String) {
                match (a, b) {
                    (Value::Object(a), Value::Object(b)) => {
                        assert_eq!(a.len(), b.len(), "{path}: claves");
                        for (k, v) in a {
                            check(v, &b[k], format!("{path}/{k}"));
                        }
                    }
                    (Value::Array(a), Value::Array(b)) => {
                        assert_eq!(a.len(), b.len(), "{path}: elementos");
                        for (i, (a, b)) in a.iter().zip(b).enumerate() {
                            check(a, b, format!("{path}/{i}"));
                        }
                    }
                    _ => assert_eq!(a, b, "{path}"),
                }
            }
            check(&actual, &expected, String::new());
        }
        for case in fixture["projects"].as_array().unwrap() {
            let record =
                parse_claude_transcript_content(case["content"].as_str().unwrap(), false, None);
            same(record.clone(), case["record"].clone());
            let report = aggregate_usage_records(&[record], now, SIX_MONTHS_DAYS, None);
            same(report.clone(), case["report"].clone());
            same(
                reprice_usage_report(&report, &default_model_prices()).unwrap(),
                case["repriced"].clone(),
            );
        }
    }

    #[test]
    fn pricing_keys_and_cost_estimates_match_js() {
        let table = default_model_prices();
        assert_eq!(PRICES_AS_OF, "2026-10-30");
        assert_eq!(
            resolve_model_pricing_key("claude-opus-4-6-20260501", &table).as_deref(),
            Some("claude-opus-4-6")
        );
        assert_eq!(
            resolve_model_pricing_key("claude-opus-4-1-20250805", &table).as_deref(),
            Some("claude-opus-4-1")
        );
        assert_eq!(
            resolve_model_pricing_key("claude-sonnet-4-5-20250929", &table).as_deref(),
            Some("claude-sonnet-4-5")
        );
        assert_eq!(
            resolve_model_pricing_key("claude-haiku-4-5-20251001", &table).as_deref(),
            Some("claude-haiku-4-5")
        );
        assert_eq!(
            resolve_model_pricing_key("gpt-5-codex", &table).as_deref(),
            Some("gpt-5-codex")
        );
        assert_eq!(
            resolve_model_pricing_key("codex-mini-latest", &table).as_deref(),
            Some("codex-mini-latest")
        );
        assert_eq!(resolve_model_pricing_key("<synthetic>", &table), None);
        assert_eq!(resolve_model_pricing_key("codex", &table), None);
        assert_eq!(
            resolve_model_pricing_key("claude-opus-99-unknown", &table),
            None
        );
        assert_eq!(resolve_model_pricing_key("gpt-9-unknown", &table), None);

        assert_eq!(resolve_model_family("claude-opus-4-6", ""), Some("opus"));
        assert_eq!(resolve_model_family("gpt-5-codex", "codex"), Some("codex"));

        let cost_gpt5_codex = estimate_model_cost_usd(
            &json!({
                "input": 1_000_000,
                "output": 1_000_000,
                "cacheRead": 1_000_000,
                "cacheWrite": 0
            }),
            "gpt-5-codex",
            "codex",
            &table,
        )
        .unwrap();
        assert_eq!((cost_gpt5_codex * 1000.0).round() / 1000.0, 11.375);

        let cost_opus_41 = estimate_model_cost_usd(
            &json!({ "input": 1_000_000, "output": 1_000_000, "cacheRead": 0, "cacheWrite": 0 }),
            "claude-opus-4-1-20250805",
            "",
            &table,
        )
        .unwrap();
        let cost_opus_46 = estimate_model_cost_usd(
            &json!({ "input": 1_000_000, "output": 1_000_000, "cacheRead": 0, "cacheWrite": 0 }),
            "claude-opus-4-6",
            "",
            &table,
        )
        .unwrap();
        assert_eq!(cost_opus_41, 90.0);
        assert_eq!(cost_opus_46, 30.0);

        assert_eq!(
            estimate_model_cost_usd(
                &json!({ "input": 500_000, "output": 100_000, "cacheWrite": 0, "cacheRead": 0 }),
                "unknown-1",
                "codex",
                &table
            ),
            None
        );
        assert_eq!(
            estimate_model_cost_usd(
                &json!({ "input": 500_000, "output": 100_000, "cacheWrite": 0, "cacheRead": 0 }),
                "claude-opus-next",
                "",
                &table
            ),
            None
        );
        assert!(
            table["claude-opus-4-1"]["output"].as_f64().unwrap()
                > table["claude-opus-4-6"]["output"].as_f64().unwrap()
        );
    }

    #[test]
    fn cache_write_5m_vs_1h_breakdown() {
        let table = default_model_prices();
        let lines = [
            json!({
                "type": "assistant",
                "cwd": r"E:\Repositorios\app",
                "requestId": "req-cache-1",
                "timestamp": "2026-10-25T12:00:00.000Z",
                "message": {
                    "id": "msg-cache-1",
                    "model": "claude-sonnet-4-6",
                    "usage": {
                        "input_tokens": 0,
                        "output_tokens": 0,
                        "cache_creation_input_tokens": 1_400_000,
                        "cache_creation": {
                            "ephemeral_5m_input_tokens": 400_000,
                            "ephemeral_1h_input_tokens": 1_000_000
                        },
                        "cache_read_input_tokens": 0
                    }
                }
            })
            .to_string(),
            json!({
                "type": "assistant",
                "cwd": r"E:\Repositorios\app",
                "requestId": "req-cache-2",
                "timestamp": "2026-10-25T12:05:00.000Z",
                "message": {
                    "id": "msg-cache-2",
                    "model": "claude-sonnet-4-6",
                    "usage": {
                        "input_tokens": 0,
                        "output_tokens": 0,
                        "cache_creation_input_tokens": 600_000,
                        "cache_read_input_tokens": 0
                    }
                }
            })
            .to_string(),
        ]
        .join("\n");

        let parsed = parse_claude_transcript_content(&lines, false, None);
        let day = parsed["daily"]
            .as_object()
            .unwrap()
            .values()
            .next()
            .unwrap();
        assert_eq!(day["tokens"]["cacheWrite5m"], 1_000_000);
        assert_eq!(day["tokens"]["cacheWrite1h"], 1_000_000);
        assert_eq!(day["tokens"]["cacheWrite"], 2_000_000);

        let cost =
            estimate_model_cost_usd(&day["tokens"], "claude-sonnet-4-6", "", &table).unwrap();
        assert_eq!((cost * 100.0).round() / 100.0, 9.75);
    }

    #[test]
    fn estimate_by_model_and_aggregate_partial_or_null_costs() {
        let table = default_model_prices();
        let all_unknown = estimate_by_model_cost_usd(
            &json!({
                "modelo-nuevo-2027": {
                    "provider": "claude",
                    "tokens": { "input": 100_000, "output": 50_000, "cacheRead": 0, "cacheWrite": 0, "total": 150_000 }
                }
            }),
            &table,
        );
        assert_eq!(all_unknown.estimated_cost_usd, None);
        assert!(!all_unknown.cost_partial);
        assert_eq!(all_unknown.unpriced_tokens, 150_000.0);
        assert_eq!(all_unknown.unpriced_models, vec!["modelo-nuevo-2027"]);

        let mixed = estimate_by_model_cost_usd(
            &json!({
                "claude-sonnet-4-6": {
                    "provider": "claude",
                    "tokens": { "input": 1_000_000, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 1_000_000 }
                },
                "gpt-futuro-x": {
                    "provider": "codex",
                    "tokens": { "input": 500_000, "output": 100_000, "cacheRead": 0, "cacheWrite": 0, "total": 600_000 }
                }
            }),
            &table,
        );
        assert_eq!(mixed.estimated_cost_usd, Some(3.0));
        assert_eq!(mixed.known_cost_usd, 3.0);
        assert!(mixed.cost_partial);
        assert_eq!(mixed.unpriced_tokens, 600_000.0);
        assert_eq!(mixed.unpriced_models, vec!["gpt-futuro-x"]);

        let now = parse_iso_timestamp_ms("2026-10-30T18:00:00.000Z").unwrap();
        let rec = parse_claude_transcript_content(
            &[
                json!({
                    "type": "assistant",
                    "cwd": r"E:\Repositorios\mix-proj",
                    "requestId": "r-known",
                    "timestamp": "2026-10-29T10:00:00.000Z",
                    "message": {
                        "id": "m-known",
                        "model": "claude-haiku-4-5",
                        "usage": { "input_tokens": 1_000_000, "output_tokens": 0 }
                    }
                })
                .to_string(),
                json!({
                    "type": "assistant",
                    "cwd": r"E:\Repositorios\mix-proj",
                    "requestId": "r-unknown",
                    "timestamp": "2026-10-29T10:05:00.000Z",
                    "message": {
                        "id": "m-unknown",
                        "model": "claude-experimental-x",
                        "usage": { "input_tokens": 500_000, "output_tokens": 200_000 }
                    }
                })
                .to_string(),
            ]
            .join("\n"),
            false,
            None,
        );

        let report = aggregate_usage_records(&[rec], now, SIX_MONTHS_DAYS, None);
        assert_eq!(report["projects"].as_array().unwrap().len(), 1);
        assert_eq!(report["projects"][0]["costPartial"], true);
        assert_eq!(
            report["projects"][0]["estimatedCostUsd"].as_f64(),
            Some(1.0)
        );
        assert_eq!(
            report["projects"][0]["unpricedModels"],
            json!(["claude-experimental-x"])
        );
        assert_eq!(report["totals"]["costPartial"], true);
    }

    #[test]
    fn parse_claude_transcript_deduplicates_streaming_and_ignores_synthetic() {
        let lines = [
            json!({
                "type": "user",
                "cwd": r"E:\Repositorios\mi-app\src\components",
                "timestamp": "2026-10-20T14:05:00.000Z"
            })
            .to_string(),
            json!({
                "type": "assistant",
                "cwd": r"E:\Repositorios\mi-app",
                "requestId": "req-1",
                "timestamp": "2026-10-20T14:10:00.000Z",
                "message": {
                    "id": "msg-1",
                    "model": "claude-sonnet-4-6",
                    "usage": {
                        "input_tokens": 1000,
                        "output_tokens": 50,
                        "cache_creation_input_tokens": 200,
                        "cache_read_input_tokens": 300
                    }
                }
            })
            .to_string(),
            json!({
                "type": "assistant",
                "requestId": "req-1",
                "timestamp": "2026-10-20T14:10:01.000Z",
                "message": {
                    "id": "msg-1",
                    "model": "claude-sonnet-4-6",
                    "usage": {
                        "input_tokens": 1000,
                        "output_tokens": 500,
                        "cache_creation_input_tokens": 200,
                        "cache_read_input_tokens": 300
                    }
                }
            })
            .to_string(),
            json!({
                "type": "assistant",
                "requestId": "req-1",
                "timestamp": "2026-10-20T14:10:02.000Z",
                "message": {
                    "id": "msg-1",
                    "model": "claude-sonnet-4-6",
                    "usage": {
                        "input_tokens": 1000,
                        "output_tokens": 500,
                        "cache_creation_input_tokens": 200,
                        "cache_read_input_tokens": 300
                    }
                }
            })
            .to_string(),
            json!({
                "type": "assistant",
                "requestId": "req-synth",
                "timestamp": "2026-10-20T14:12:00.000Z",
                "message": {
                    "id": "msg-synth",
                    "model": "<synthetic>",
                    "usage": { "input_tokens": 9999, "output_tokens": 9999 }
                }
            })
            .to_string(),
        ]
        .join("\n");

        let parsed = parse_claude_transcript_content(&lines, false, None);
        assert_eq!(parsed["hasUsage"], true);
        assert_eq!(parsed["cwd"], r"E:\Repositorios\mi-app");
        let days: Vec<&Value> = parsed["daily"].as_object().unwrap().values().collect();
        assert_eq!(days.len(), 1);
        assert_eq!(days[0]["tokens"]["input"], 1000);
        assert_eq!(days[0]["tokens"]["output"], 500);
        assert_eq!(days[0]["tokens"]["cacheWrite"], 200);
        assert_eq!(days[0]["tokens"]["cacheRead"], 300);
        assert_eq!(days[0]["tokens"]["total"], 2000);
    }

    #[test]
    fn parse_codex_transcript_calculates_cumulative_deltas() {
        let lines = [
            json!({
                "timestamp": "2026-10-21T10:00:00.000Z",
                "type": "session_meta",
                "payload": { "id": "cx-1", "cwd": r"E:\Repositorios\mi-app" }
            })
            .to_string(),
            json!({
                "timestamp": "2026-10-21T10:00:05.000Z",
                "type": "turn_context",
                "payload": { "model": "gpt-5-codex" }
            })
            .to_string(),
            json!({
                "timestamp": "2026-10-21T10:01:00.000Z",
                "type": "event_msg",
                "payload": {
                    "type": "token_count",
                    "info": {
                        "total_token_usage": {
                            "input_tokens": 1000,
                            "cached_input_tokens": 400,
                            "output_tokens": 200,
                            "total_tokens": 1200
                        }
                    }
                }
            })
            .to_string(),
            json!({
                "timestamp": "2026-10-21T10:02:00.000Z",
                "type": "event_msg",
                "payload": {
                    "type": "token_count",
                    "info": {
                        "total_token_usage": {
                            "input_tokens": 1500,
                            "cached_input_tokens": 600,
                            "output_tokens": 350,
                            "total_tokens": 1850
                        }
                    }
                }
            })
            .to_string(),
        ]
        .join("\n");

        let parsed = parse_codex_transcript_content(&lines);
        assert_eq!(parsed["hasUsage"], true);
        assert_eq!(parsed["cwd"], r"E:\Repositorios\mi-app");
        let days: Vec<&Value> = parsed["daily"].as_object().unwrap().values().collect();
        assert_eq!(days.len(), 1);
        assert_eq!(days[0]["tokens"]["input"], 900);
        assert_eq!(days[0]["tokens"]["cacheRead"], 600);
        assert_eq!(days[0]["tokens"]["output"], 350);
        assert_eq!(days[0]["tokens"]["total"], 1850);
    }

    #[test]
    fn incremental_scanner_reads_by_offset_and_rescans_on_shrink_or_missing_sources() {
        let tmp = tempfile::tempdir().unwrap();
        let claude_dir = tmp.path().join("claude-projects");
        let codex_dir = tmp.path().join("codex-sessions");
        let slug_dir = claude_dir.join("E--Repositorios-inc");
        fs::create_dir_all(&slug_dir).unwrap();
        fs::create_dir_all(&codex_dir).unwrap();

        let now = parse_iso_timestamp_ms("2026-10-30T18:00:00.000Z").unwrap();
        let sess_file = slug_dir.join("sess-1.jsonl");

        let line1 = format!(
            "{}\n",
            json!({
                "type": "assistant",
                "cwd": r"E:\Repositorios\inc",
                "requestId": "r1",
                "timestamp": "2026-10-29T15:00:00.000Z",
                "message": {
                    "id": "m1",
                    "model": "claude-opus-4-6",
                    "usage": { "input_tokens": 1000, "output_tokens": 500, "cache_creation_input_tokens": 0, "cache_read_input_tokens": 0 }
                }
            })
        );
        fs::write(&sess_file, &line1).unwrap();
        let size1 = line1.len() as u64;

        let mut scanner = IncrementalScanner::new(
            Some(claude_dir.clone()),
            Some(codex_dir.clone()),
            None,
            DEFAULT_MAX_CACHED_FILES,
            DEFAULT_CACHE_SAVE_THROTTLE_MS,
        );

        let (rep1, stats1) = scanner.scan(now, false);
        assert_eq!(stats1.full_read_files, 1);
        assert_eq!(stats1.incremental_files, 0);
        assert_eq!(stats1.bytes_read, size1);
        assert_eq!(rep1["totals"]["tokens"]["total"], 1500);
        assert_eq!(
            scanner.get_file_cache_entry(&sess_file).unwrap()["offset"],
            size1
        );

        let (rep2, stats2) = scanner.scan(now + 1000, false);
        assert_eq!(stats2.cached_files, 1);
        assert_eq!(stats2.bytes_read, 0);
        assert_eq!(rep2["totals"]["tokens"]["total"], 1500);

        let line2 = format!(
            "{}\n",
            json!({
                "type": "assistant",
                "cwd": r"E:\Repositorios\inc",
                "requestId": "r2",
                "timestamp": "2026-10-29T15:10:00.000Z",
                "message": {
                    "id": "m2",
                    "model": "claude-opus-4-6",
                    "usage": { "input_tokens": 400, "output_tokens": 100, "cache_creation_input_tokens": 0, "cache_read_input_tokens": 0 }
                }
            })
        );
        let mut f = fs::OpenOptions::new()
            .append(true)
            .open(&sess_file)
            .unwrap();
        f.write_all(line2.as_bytes()).unwrap();
        drop(f);
        let size2 = line2.len() as u64;

        let (rep3, stats3) = scanner.scan(now + 2000, false);
        assert_eq!(stats3.incremental_files, 1);
        assert_eq!(stats3.full_read_files, 0);
        assert_eq!(stats3.bytes_read, size2);
        assert_eq!(rep3["totals"]["tokens"]["total"], 2000);
        assert_eq!(
            scanner.get_file_cache_entry(&sess_file).unwrap()["offset"],
            size1 + size2
        );

        let shorter_line = format!(
            "{}\n",
            json!({
                "type": "assistant",
                "cwd": r"E:\Repositorios\inc",
                "requestId": "r3",
                "timestamp": "2026-10-29T16:00:00.000Z",
                "message": {
                    "id": "m3",
                    "model": "claude-haiku-4-5",
                    "usage": { "input_tokens": 200, "output_tokens": 100 }
                }
            })
        );
        fs::write(&sess_file, &shorter_line).unwrap();
        let (rep4, stats4) = scanner.scan(now + 3000, false);
        assert_eq!(stats4.full_read_files, 1);
        assert_eq!(rep4["totals"]["tokens"]["total"], 300);

        fs::remove_dir_all(&claude_dir).unwrap();
        fs::remove_dir_all(&codex_dir).unwrap();
        let (rep5, _) = scanner.scan(now + 4000, false);
        assert_eq!(rep5["stale"], true);
        assert_eq!(rep5["totals"]["tokens"]["total"], 300);
        assert_eq!(rep5["coverage"]["status"], "error");
        assert!(rep5["coverage"]["errorCount"].as_u64().unwrap() > 0);
    }

    #[tokio::test]
    async fn project_usage_aggregator_runs_on_background_thread_and_updates() {
        let tmp = tempfile::tempdir().unwrap();
        let claude_dir = tmp.path().join("claude-projects");
        let codex_dir = tmp.path().join("codex-sessions");
        let slug_dir = claude_dir.join("E--Repositorios-demo");
        let subagents_dir = slug_dir.join("sess-1/subagents");
        fs::create_dir_all(&subagents_dir).unwrap();
        fs::create_dir_all(&codex_dir).unwrap();

        let now = parse_iso_timestamp_ms("2026-10-30T18:00:00.000Z").unwrap();
        fs::write(
            slug_dir.join("sess-1.jsonl"),
            format!(
                "{}\n",
                json!({
                    "type": "assistant",
                    "cwd": r"E:\Repositorios\demo",
                    "requestId": "r1",
                    "timestamp": "2026-10-29T15:00:00.000Z",
                    "message": {
                        "id": "m1",
                        "model": "claude-opus-4-6",
                        "usage": { "input_tokens": 2000, "output_tokens": 1000, "cache_creation_input_tokens": 0, "cache_read_input_tokens": 500 }
                    }
                })
            ),
        )
        .unwrap();

        fs::write(
            subagents_dir.join("agent-a.jsonl"),
            format!(
                "{}\n",
                json!({
                    "type": "assistant",
                    "cwd": r"E:\Repositorios\demo\packages\core",
                    "requestId": "r2",
                    "timestamp": "2026-10-29T15:05:00.000Z",
                    "message": {
                        "id": "m2",
                        "model": "claude-haiku-4-5",
                        "usage": { "input_tokens": 500, "output_tokens": 250, "cache_creation_input_tokens": 0, "cache_read_input_tokens": 0 }
                    }
                })
            ),
        )
        .unwrap();

        let agg = ProjectUsage::with_options(ProjectUsageOptions {
            claude_projects_dir: Some(claude_dir),
            codex_sessions_dir: Some(codex_dir),
            cache_file_path: None,
            cache_ttl_ms: 0,
            max_cached_files: DEFAULT_MAX_CACHED_FILES,
            save_throttle_ms: DEFAULT_CACHE_SAVE_THROTTLE_MS,
        });

        let immediate = agg.report(false, now);
        assert_eq!(immediate["computing"], true);

        let report1 = agg.refresh(false, now).await;
        assert_eq!(report1["computing"], false);
        assert!(truthy(&report1["updatedAt"]));
        assert_eq!(agg.get_cache_size(), 2);
        assert_eq!(report1["projects"].as_array().unwrap().len(), 1);
        assert_eq!(report1["projects"][0]["name"], "demo");
        assert_eq!(report1["projects"][0]["path"], r"E:\Repositorios\demo");
        assert_eq!(report1["projects"][0]["sessions"], 1);
        assert_eq!(report1["projects"][0]["tokens"]["total"], 4250);
        assert!(report1["projects"][0]["estimatedCostUsd"].as_f64().unwrap() > 0.0);
        assert_eq!(report1["activity"]["days"].as_array().unwrap().len(), 1);
        assert_eq!(report1["activity"]["days"][0]["total"], 4250);

        agg.stop();
    }

    #[test]
    fn disk_cache_roundtrip_carry_and_dedup() {
        let tmp = tempfile::tempdir().unwrap();
        let claude_dir = tmp.path().join("claude-projects");
        let codex_dir = tmp.path().join("codex-sessions");
        let cache_file = tmp.path().join("project-usage-cache.json");
        let slug_dir = claude_dir.join("E--Repositorios-roundtrip");
        fs::create_dir_all(&slug_dir).unwrap();
        fs::create_dir_all(&codex_dir).unwrap();

        let now = parse_iso_timestamp_ms("2026-10-30T18:00:00.000Z").unwrap();
        let claude_file = slug_dir.join("claude-sess.jsonl");
        let codex_file = codex_dir.join("rollout-1.jsonl");

        let claude_line_1 = format!(
            "{}\n",
            json!({
                "type": "assistant",
                "cwd": r"E:\Repositorios\roundtrip",
                "requestId": "req-1",
                "timestamp": "2026-10-29T12:00:00.000Z",
                "message": {
                    "id": "msg-1",
                    "model": "claude-opus-4-6",
                    "usage": {
                        "input_tokens": 1000,
                        "output_tokens": 200,
                        "cache_creation_input_tokens": 0,
                        "cache_read_input_tokens": 0
                    }
                }
            })
        );

        let claude_line_2_full = format!(
            "{}\n",
            json!({
                "type": "assistant",
                "cwd": r"E:\Repositorios\roundtrip",
                "requestId": "req-2",
                "timestamp": "2026-10-29T12:05:00.000Z",
                "message": {
                    "id": "msg-2",
                    "model": "claude-opus-4-6",
                    "usage": {
                        "input_tokens": 500,
                        "output_tokens": 300,
                        "cache_creation_input_tokens": 0,
                        "cache_read_input_tokens": 0
                    }
                }
            })
        );
        let split_at = claude_line_2_full.len() / 2;
        let claude_line_2_part_a = &claude_line_2_full[..split_at];
        let claude_line_2_part_b = &claude_line_2_full[split_at..];

        fs::write(
            &claude_file,
            format!("{claude_line_1}{claude_line_2_part_a}"),
        )
        .unwrap();

        let codex_part_1 = format!(
            "{}\n",
            [
                json!({
                    "timestamp": "2026-10-29T12:00:00.000Z",
                    "type": "session_meta",
                    "payload": { "id": "cx-rt", "cwd": r"E:\Repositorios\roundtrip" }
                })
                .to_string(),
                json!({
                    "timestamp": "2026-10-29T12:00:01.000Z",
                    "type": "turn_context",
                    "payload": { "model": "gpt-5-codex" }
                })
                .to_string(),
                json!({
                    "timestamp": "2026-10-29T12:01:00.000Z",
                    "type": "event_msg",
                    "payload": {
                        "type": "token_count",
                        "info": {
                            "total_token_usage": {
                                "input_tokens": 800,
                                "cached_input_tokens": 200,
                                "output_tokens": 100,
                                "total_tokens": 900
                            }
                        }
                    }
                })
                .to_string(),
            ]
            .join("\n")
        );
        fs::write(&codex_file, &codex_part_1).unwrap();

        let mut scanner1 = IncrementalScanner::new(
            Some(claude_dir.clone()),
            Some(codex_dir.clone()),
            Some(cache_file.clone()),
            DEFAULT_MAX_CACHED_FILES,
            30_000,
        );
        let (rep1, stats1) = scanner1.scan(now, false);
        assert_eq!(stats1.full_read_files, 2);
        assert_eq!(rep1["totals"]["tokens"]["total"], 2100);
        assert!(cache_file.exists());

        let raw_on_disk: Value =
            serde_json::from_str(&fs::read_to_string(&cache_file).unwrap()).unwrap();
        assert_eq!(raw_on_disk["version"], CACHE_SCHEMA_VERSION);
        assert_eq!(raw_on_disk["pricesAsOf"], PRICES_AS_OF);
        assert!(raw_on_disk["lastReport"]["totals"]
            .get("estimatedCostUsd")
            .is_none());
        assert!(raw_on_disk["lastReport"]["projects"][0]
            .get("estimatedCostUsd")
            .is_none());
        let claude_key = claude_file.to_string_lossy().to_string();
        assert_eq!(
            raw_on_disk["files"][&claude_key]["carry"],
            claude_line_2_part_a
        );

        let mut scanner2 = IncrementalScanner::new(
            Some(claude_dir.clone()),
            Some(codex_dir.clone()),
            Some(cache_file.clone()),
            DEFAULT_MAX_CACHED_FILES,
            30_000,
        );
        let (rep2, stats2) = scanner2.scan(now + 1000, false);
        assert_eq!(stats2.cached_files, 2);
        assert_eq!(stats2.full_read_files, 0);
        assert_eq!(stats2.incremental_files, 0);
        assert_eq!(stats2.bytes_read, 0);
        assert_eq!(rep2["totals"]["tokens"]["total"], 2100);

        let claude_dup_msg1 = format!(
            "{}\n",
            json!({
                "type": "assistant",
                "cwd": r"E:\Repositorios\roundtrip",
                "requestId": "req-1",
                "timestamp": "2026-10-29T12:00:02.000Z",
                "message": {
                    "id": "msg-1",
                    "model": "claude-opus-4-6",
                    "usage": {
                        "input_tokens": 1000,
                        "output_tokens": 200,
                        "cache_creation_input_tokens": 0,
                        "cache_read_input_tokens": 0
                    }
                }
            })
        );
        let appended_claude = format!("{claude_line_2_part_b}{claude_dup_msg1}");
        let mut fc = fs::OpenOptions::new()
            .append(true)
            .open(&claude_file)
            .unwrap();
        fc.write_all(appended_claude.as_bytes()).unwrap();
        drop(fc);

        let codex_part_2 = format!(
            "{}\n",
            json!({
                "timestamp": "2026-10-29T12:06:00.000Z",
                "type": "event_msg",
                "payload": {
                    "type": "token_count",
                    "info": {
                        "total_token_usage": {
                            "input_tokens": 1200,
                            "cached_input_tokens": 300,
                            "output_tokens": 250,
                            "total_tokens": 1450
                        }
                    }
                }
            })
        );
        let mut fcx = fs::OpenOptions::new()
            .append(true)
            .open(&codex_file)
            .unwrap();
        fcx.write_all(codex_part_2.as_bytes()).unwrap();
        drop(fcx);

        let expected_inc_bytes = (appended_claude.len() + codex_part_2.len()) as u64;
        let mut scanner3 = IncrementalScanner::new(
            Some(claude_dir),
            Some(codex_dir),
            Some(cache_file),
            DEFAULT_MAX_CACHED_FILES,
            30_000,
        );
        let (rep3, stats3) = scanner3.scan(now + 2000, false);
        assert_eq!(stats3.incremental_files, 2);
        assert_eq!(stats3.full_read_files, 0);
        assert_eq!(stats3.bytes_read, expected_inc_bytes);
        assert_eq!(rep3["totals"]["tokens"]["total"], 3450);
    }

    #[test]
    fn disk_cache_identity_change_and_corrupt_schema_recovery() {
        let tmp = tempfile::tempdir().unwrap();
        let claude_dir = tmp.path().join("claude-projects");
        let codex_dir = tmp.path().join("codex-sessions");
        let cache_file = tmp.path().join("project-usage-cache.json");
        let slug_dir = claude_dir.join("E--Repositorios-id");
        fs::create_dir_all(&slug_dir).unwrap();
        fs::create_dir_all(&codex_dir).unwrap();

        let now = parse_iso_timestamp_ms("2026-10-30T18:00:00.000Z").unwrap();
        let sess_a = slug_dir.join("sess-a.jsonl");
        let sess_b = slug_dir.join("sess-b.jsonl");

        fs::write(
            &sess_a,
            format!(
                "{}\n",
                json!({
                    "type": "assistant",
                    "cwd": r"E:\Repositorios\id",
                    "requestId": "ra-1",
                    "timestamp": "2026-10-29T10:00:00.000Z",
                    "message": {
                        "id": "ma-1",
                        "model": "claude-sonnet-4-6",
                        "usage": { "input_tokens": 1000, "output_tokens": 500 }
                    }
                })
            ),
        )
        .unwrap();
        fs::write(
            &sess_b,
            format!(
                "{}\n",
                json!({
                    "type": "assistant",
                    "cwd": r"E:\Repositorios\id",
                    "requestId": "rb-1",
                    "timestamp": "2026-10-29T10:05:00.000Z",
                    "message": {
                        "id": "mb-1",
                        "model": "claude-sonnet-4-6",
                        "usage": { "input_tokens": 400, "output_tokens": 100 }
                    }
                })
            ),
        )
        .unwrap();

        let mut scanner1 = IncrementalScanner::new(
            Some(claude_dir.clone()),
            Some(codex_dir.clone()),
            Some(cache_file.clone()),
            DEFAULT_MAX_CACHED_FILES,
            0,
        );
        let (rep1, stats1) = scanner1.scan(now, false);
        assert_eq!(stats1.full_read_files, 2);
        assert_eq!(rep1["totals"]["tokens"]["total"], 2000);

        fs::remove_file(&sess_b).unwrap();
        let replacement_a = format!(
            "{}\n{}\n",
            json!({
                "type": "assistant",
                "cwd": r"E:\Repositorios\id",
                "requestId": "ra-new-1",
                "timestamp": "2026-10-29T11:00:00.000Z",
                "message": {
                    "id": "ma-new-1",
                    "model": "claude-haiku-4-5",
                    "usage": { "input_tokens": 300, "output_tokens": 100 }
                }
            }),
            json!({
                "type": "assistant",
                "cwd": r"E:\Repositorios\id",
                "requestId": "ra-new-2",
                "timestamp": "2026-10-29T11:05:00.000Z",
                "message": {
                    "id": "ma-new-2",
                    "model": "claude-haiku-4-5",
                    "usage": { "input_tokens": 200, "output_tokens": 100 }
                }
            })
        );
        fs::write(&sess_a, &replacement_a).unwrap();

        let mut scanner2 = IncrementalScanner::new(
            Some(claude_dir.clone()),
            Some(codex_dir.clone()),
            Some(cache_file.clone()),
            DEFAULT_MAX_CACHED_FILES,
            0,
        );
        let (rep2, stats2) = scanner2.scan(now + 5000, false);
        assert_eq!(stats2.full_read_files, 1);
        assert_eq!(stats2.incremental_files, 0);
        assert_eq!(scanner2.get_cache_size(), 1);
        assert_eq!(rep2["totals"]["tokens"]["total"], 700);

        // Alterar ino/birthtimeMs fuerza relectura desde 0
        let mut raw_cache: Value =
            serde_json::from_str(&fs::read_to_string(&cache_file).unwrap()).unwrap();
        let key_a = sess_a.to_string_lossy().to_string();
        raw_cache["files"][&key_a]["identity"]["ino"] = json!(99999999u64);
        raw_cache["files"][&key_a]["identity"]["birthtimeMs"] = json!(1000);
        fs::write(&cache_file, serde_json::to_string(&raw_cache).unwrap()).unwrap();

        let mut scanner3 = IncrementalScanner::new(
            Some(claude_dir.clone()),
            Some(codex_dir.clone()),
            Some(cache_file.clone()),
            DEFAULT_MAX_CACHED_FILES,
            0,
        );
        let (rep3, stats3) = scanner3.scan(now + 10000, false);
        assert_eq!(stats3.full_read_files, 1);
        assert_eq!(stats3.cached_files, 0);
        assert_eq!(rep3["totals"]["tokens"]["total"], 700);

        // Archivo corrupto y versión incompatible
        fs::write(&cache_file, "{ \"version\": 1, \"files\": { broken").unwrap();
        assert!(
            load_project_usage_cache(&cache_file, now, DEFAULT_MAX_CACHED_FILES, false).is_none()
        );

        let mut scanner_corrupt = IncrementalScanner::new(
            Some(claude_dir.clone()),
            Some(codex_dir.clone()),
            Some(cache_file.clone()),
            DEFAULT_MAX_CACHED_FILES,
            0,
        );
        assert_eq!(scanner_corrupt.get_cache_size(), 0);
        let (rep_c, stats_c) = scanner_corrupt.scan(now + 15000, false);
        assert_eq!(stats_c.full_read_files, 1);
        assert_eq!(rep_c["totals"]["tokens"]["total"], 700);

        let mut mismatched: Value =
            serde_json::from_str(&fs::read_to_string(&cache_file).unwrap()).unwrap();
        mismatched["version"] = json!(CACHE_SCHEMA_VERSION + 99);
        fs::write(&cache_file, serde_json::to_string(&mismatched).unwrap()).unwrap();
        assert!(
            load_project_usage_cache(&cache_file, now, DEFAULT_MAX_CACHED_FILES, false).is_none()
        );
    }

    #[tokio::test]
    async fn aggregator_returns_persisted_summary_on_start_and_flushes_on_stop() {
        let tmp = tempfile::tempdir().unwrap();
        let claude_dir = tmp.path().join("claude-projects");
        let codex_dir = tmp.path().join("codex-sessions");
        let cache_file = tmp.path().join("project-usage-cache.json");
        let slug_dir = claude_dir.join("E--Repositorios-faststart");
        fs::create_dir_all(&slug_dir).unwrap();
        fs::create_dir_all(&codex_dir).unwrap();

        let now = parse_iso_timestamp_ms("2026-10-30T18:00:00.000Z").unwrap();
        let sess_file = slug_dir.join("sess-1.jsonl");
        fs::write(
            &sess_file,
            format!(
                "{}\n",
                json!({
                    "type": "assistant",
                    "cwd": r"E:\Repositorios\faststart",
                    "requestId": "rf-1",
                    "timestamp": "2026-10-29T15:00:00.000Z",
                    "message": {
                        "id": "mf-1",
                        "model": "claude-opus-4-6",
                        "usage": { "input_tokens": 1_000_000, "output_tokens": 0 }
                    }
                })
            ),
        )
        .unwrap();

        let agg1 = ProjectUsage::with_options(ProjectUsageOptions {
            claude_projects_dir: Some(claude_dir.clone()),
            codex_sessions_dir: Some(codex_dir.clone()),
            cache_file_path: Some(cache_file.clone()),
            cache_ttl_ms: 0,
            max_cached_files: DEFAULT_MAX_CACHED_FILES,
            save_throttle_ms: 60_000,
        });

        let first_report = agg1.refresh(false, now).await;
        assert_eq!(first_report["computing"], false);
        assert_eq!(first_report["stale"], false);
        assert_eq!(first_report["totals"]["tokens"]["total"], 1_000_000);
        assert_eq!(
            first_report["totals"]["estimatedCostUsd"].as_f64(),
            Some(5.0)
        );
        assert!(cache_file.exists());

        let mut f = fs::OpenOptions::new()
            .append(true)
            .open(&sess_file)
            .unwrap();
        f.write_all(
            format!(
                "{}\n",
                json!({
                    "type": "assistant",
                    "cwd": r"E:\Repositorios\faststart",
                    "requestId": "rf-2",
                    "timestamp": "2026-10-29T15:10:00.000Z",
                    "message": {
                        "id": "mf-2",
                        "model": "claude-opus-4-6",
                        "usage": { "input_tokens": 1_000_000, "output_tokens": 0 }
                    }
                })
            )
            .as_bytes(),
        )
        .unwrap();
        drop(f);

        let second_report = agg1.refresh(false, now + 2000).await;
        assert_eq!(second_report["totals"]["tokens"]["total"], 2_000_000);
        assert_eq!(
            second_report["totals"]["estimatedCostUsd"].as_f64(),
            Some(10.0)
        );

        let before_stop_disk: Value =
            serde_json::from_str(&fs::read_to_string(&cache_file).unwrap()).unwrap();
        assert_eq!(
            before_stop_disk["lastReport"]["totals"]["tokens"]["total"],
            1_000_000
        );

        agg1.stop();

        let after_stop_disk: Value =
            serde_json::from_str(&fs::read_to_string(&cache_file).unwrap()).unwrap();
        assert_eq!(
            after_stop_disk["lastReport"]["totals"]["tokens"]["total"],
            2_000_000
        );

        let agg2 = ProjectUsage::with_options(ProjectUsageOptions {
            claude_projects_dir: Some(claude_dir),
            codex_sessions_dir: Some(codex_dir),
            cache_file_path: Some(cache_file),
            cache_ttl_ms: 60_000,
            max_cached_files: DEFAULT_MAX_CACHED_FILES,
            save_throttle_ms: DEFAULT_CACHE_SAVE_THROTTLE_MS,
        });

        let startup_snapshot = agg2.report(false, now + 3000);
        assert_eq!(startup_snapshot["stale"], true);
        assert_eq!(startup_snapshot["computing"], true);
        assert!(truthy(&startup_snapshot["updatedAt"]));
        assert_eq!(startup_snapshot["projects"].as_array().unwrap().len(), 1);
        assert_eq!(startup_snapshot["projects"][0]["name"], "faststart");
        assert_eq!(startup_snapshot["totals"]["tokens"]["total"], 2_000_000);
        assert_eq!(
            startup_snapshot["totals"]["estimatedCostUsd"].as_f64(),
            Some(10.0)
        );

        let live_report = agg2.refresh(false, now + 3000).await;
        assert_eq!(live_report["stale"], false);
        assert_eq!(live_report["computing"], false);
        assert_eq!(live_report["totals"]["tokens"]["total"], 2_000_000);
        assert_eq!(live_report["coverage"]["cachedFiles"], 1);
        assert_eq!(live_report["coverage"]["fullReadFiles"], 0);
        assert_eq!(live_report["coverage"]["bytesRead"], 0);

        let custom_repriced = reprice_usage_report(
            &after_stop_disk["lastReport"],
            &json!({
                "claude-opus-4-6": { "input": 9.5, "output": 25, "cacheWrite5m": 0, "cacheWrite1h": 0, "cacheRead": 0 }
            }),
        )
        .unwrap();
        assert_eq!(
            custom_repriced["totals"]["estimatedCostUsd"].as_f64(),
            Some(19.0)
        );

        agg2.stop();
    }
}
