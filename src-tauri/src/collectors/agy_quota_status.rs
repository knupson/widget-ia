use crate::config::{number, truthy};
use chrono::{Datelike, Local, TimeZone};
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
};

pub(super) fn s(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}
pub(super) fn n(v: &Value) -> f64 {
    number(v).unwrap_or(0.)
}
pub(super) fn ts(v: &Value) -> i64 {
    let text = s(v);
    if let Ok(date) = chrono::DateTime::parse_from_rfc3339(text)
        .or_else(|_| chrono::DateTime::parse_from_rfc2822(text))
    {
        return date.timestamp_millis();
    }
    for format in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f"] {
        if let Ok(date) = chrono::NaiveDateTime::parse_from_str(text, format) {
            return Local
                .from_local_datetime(&date)
                .earliest()
                .map(|d| d.timestamp_millis())
                .unwrap_or(0);
        }
    }
    chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d")
        .ok()
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .map(|d| d.and_utc().timestamp_millis())
        .unwrap_or(0)
}
pub(super) fn re(pattern: &str) -> regex::Regex {
    static CACHE: LazyLock<Mutex<HashMap<String, regex::Regex>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    CACHE
        .lock()
        .entry(pattern.into())
        .or_insert_with(|| regex::Regex::new(pattern).unwrap())
        .clone()
}
pub(super) fn mtime(st: &fs::Metadata) -> i64 {
    st.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
pub(super) fn mtime_ms(st: &fs::Metadata) -> f64 {
    st.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as f64 * 1000. + d.subsec_nanos() as f64 / 1_000_000.)
        .unwrap_or(0.)
}
pub fn parse_log_model(line: &str) -> Value {
    for pattern in [
        r"(?i)/models/([a-z0-9_.-]+)",
        r#"(?i)["']?model(?:_id|Id|_name|Name)?["']?\s*[:=]\s*["']?([a-z0-9_.-]+)"#,
    ] {
        if let Some(c) = re(pattern).captures(line) {
            return json!(c[1].trim_end_matches('.').to_lowercase());
        }
    }
    Value::Null
}
fn parse_log_timestamp(line: &str, file_time: i64) -> Option<(String, i64)> {
    let c = re(r"^([IWEF])(\d{2})(\d{2})\s+(\d{2}):(\d{2}):(\d{2})(?:\.(\d+))?").captures(line)?;
    let reference = Local.timestamp_millis_opt(file_time).single()?;
    let value = |i: usize| c[i].parse::<u32>().unwrap_or(0);
    let millis = format!("{}000", c.get(7).map(|m| m.as_str()).unwrap_or(""))[..3]
        .parse::<i64>()
        .ok()?;
    let date = |year| {
        Local
            .with_ymd_and_hms(year, value(2), value(3), value(4), value(5), value(6))
            .earliest()
            .map(|t| t.timestamp_millis() + millis)
    };
    let mut t = date(reference.year())?;
    if t > file_time + 86_400_000 {
        t = date(reference.year() - 1)?;
    }
    Some((c[1].into(), t))
}
pub fn success_matches(error: &Value, success: &Value) -> bool {
    n(&success["timestamp"]) > n(&error["observedAt"]) + 2000.
        && ((truthy(&error["model"]) && success["model"] == error["model"])
            || (!error["resetAt"].is_null() && n(&success["timestamp"]) >= n(&error["resetAt"])))
}
pub fn parse_quota_log_activity(text: &str, file_time: i64) -> Value {
    let mut latest = Value::Null;
    let mut successes = vec![];
    let success = re(
        r"(?i)http_helpers\.go:\d+\]\s+URL:\s+\S+:streamGenerateContent\?alt=sse\s+ResponseID:\s+\S+",
    );
    let duration = re(r"(?i)Resets in\s+((?:\d+(?:\.\d+)?\s*(?:ms|[dhms])\s*)+)");
    for line in text.lines() {
        if success.is_match(line) {
            if let Some((_, t)) = parse_log_timestamp(line, file_time) {
                successes.push(json!({"timestamp":t,"model":parse_log_model(line)}));
            }
            continue;
        }
        if !line.to_lowercase().contains("quota pool exhausted")
            || re(r"(?i)input_loop\.go|HandleUserInput").is_match(line)
        {
            continue;
        }
        let Some((level, t)) = parse_log_timestamp(line, file_time) else {
            continue;
        };
        if level == "I" {
            continue;
        }
        let d = duration.captures(line);
        let mut delay = 0.;
        if let Some(c) = &d {
            for part in re(r"(?i)(\d+(?:\.\d+)?)\s*(ms|[dhms])").captures_iter(&c[1]) {
                delay += part[1].parse::<f64>().unwrap_or(0.)
                    * match part[2].to_lowercase().as_str() {
                        "d" => 86400000.,
                        "h" => 3600000.,
                        "m" => 60000.,
                        "s" => 1000.,
                        _ => 1.,
                    };
            }
        }
        if latest.is_null() || t as f64 >= n(&latest["observedAt"]) {
            latest = json!({"source":"provider-error","model":parse_log_model(line),"observedAt":t,
                "resetAt":d.as_ref().map(|_| t as f64+delay),"resetDelayMs":d.as_ref().map(|_|delay),
                "message":"AGY informó que el pool de cuota está agotado.","window":d.as_ref().map(|_|if delay<=18_060_000. {"5h"} else {"7d"}),"windowInferred":d.is_some(),"lastSuccessAt":0});
        }
    }
    let last = successes
        .iter()
        .map(|x| n(&x["timestamp"]) as i64)
        .max()
        .unwrap_or(0);
    if !latest.is_null() {
        latest["lastSuccessAt"] = json!(successes
            .iter()
            .filter(|x| success_matches(&latest, x))
            .map(|x| n(&x["timestamp"]) as i64)
            .max()
            .unwrap_or(0));
    }
    json!({"latestError":latest,"lastSuccessAt":last,"successes":successes})
}
pub fn parse_quota_errors(text: &str, file_time: i64) -> Value {
    parse_quota_log_activity(text, file_time)["latestError"].clone()
}
pub fn parse_official_quota_payload(payload: &Value, cred: &Value, fetched_at: i64) -> Value {
    let Some(groups) = payload["groups"].as_array() else {
        return Value::Null;
    };
    let mut weekly = Value::Null;
    let mut five = Value::Null;
    let mut other = vec![];
    for g in groups {
        for b in g["buckets"].as_array().into_iter().flatten() {
            let Some(rem) = b["remainingFraction"].as_f64() else {
                continue;
            };
            let rem = rem.clamp(0., 1.);
            let used = 1. - rem;
            let win = if truthy(&b["window"]) {
                s(&b["window"])
            } else {
                s(&b["bucketId"])
            }
            .to_lowercase();
            let fallback = |key: &str| {
                if truthy(&b[key]) {
                    b[key].clone()
                } else if truthy(&g[key]) {
                    g[key].clone()
                } else {
                    json!("")
                }
            };
            let reset = ts(&b["resetTime"]);
            let parsed = json!({"bucketId":s(&b["bucketId"]),"displayName":fallback("displayName"),"description":fallback("description"),"window":s(&b["window"]),
                "remainingFraction":rem,"remainingPctExact":(rem*1_000_000.).round()/10_000.,"usedFraction":used,"usedPctExact":(used*1_000_000.).round()/10_000.,"usedPctRounded":(used*100.).round(),
                "resetTime":if truthy(&b["resetTime"]) {b["resetTime"].clone()} else {Value::Null},"resetAt":if reset==0 {Value::Null} else {json!(reset)}});
            let minutes = ["windowDurationMinutes", "windowMinutes", "durationMinutes"]
                .iter()
                .find_map(|k| {
                    if b[*k].is_null() {
                        None
                    } else {
                        number(&b[*k])
                    }
                })
                .unwrap_or(f64::NAN);
            if win.contains("week") || win == "7d" {
                if weekly.is_null() || rem < n(&weekly["remainingFraction"]) {
                    weekly = parsed;
                }
            } else if re(r"(^|[^a-z0-9])(5h|five_hour|fivehour)($|[^a-z0-9])").is_match(&win)
                || (minutes - 300.).abs() <= 1.
            {
                five = parsed;
            } else {
                other.push(parsed);
            }
        }
    }
    json!({"available":!weekly.is_null() || !five.is_null() || !other.is_empty(),"fetchedAt":fetched_at,"email":s(&cred["id_token_email"]),"projectId":s(&cred["project_id"]),"region":if truthy(&cred["region"]) {s(&cred["region"])} else {"global"},"userTier":s(&cred["user_tier"]),"weekly":weekly,"fiveHour":five,"other":other})
}

/// `log/cli-*.log` ordenados por nombre. AGY deja un log por proceso y la carpeta llega
/// a miles de archivos: listarla en cada refresco era de lo más caro del widget en reposo.
/// Se vuelve a listar si cambia la fecha de la carpeta (alta, baja o renombre) o cada 60 s.
#[derive(Default)]
pub(super) struct CliLogList {
    key: Option<std::time::SystemTime>,
    checked: i64,
    paths: Vec<PathBuf>,
}
impl CliLogList {
    pub(super) fn get(&mut self, dir: &Path, now: i64) -> &[PathBuf] {
        let key = fs::metadata(dir).and_then(|m| m.modified()).ok();
        if key.is_none()
            || key != self.key
            || now - self.checked >= 60_000
            || now < self.checked
        {
            let mut paths: Vec<_> = fs::read_dir(dir)
                .into_iter()
                .flatten()
                .filter_map(Result::ok)
                .filter(|e| re(r"^cli-.*\.log$").is_match(&e.file_name().to_string_lossy()))
                .map(|e| e.path())
                .collect();
            paths.sort();
            self.paths = paths;
            self.key = key;
            self.checked = now;
        }
        &self.paths
    }
}

#[derive(Default)]
pub struct AgyQuotaStatusReader {
    cache: HashMap<PathBuf, (u64, f64, Value)>,
    logs: CliLogList,
}
impl AgyQuotaStatusReader {
    pub fn read(&mut self, base: &Path, now: i64, extra_success_at: i64, official: Value) -> Value {
        let mut files = vec![base.join("cli.log")];
        let logs = self.logs.get(&base.join("log"), now);
        files.extend_from_slice(&logs[logs.len().saturating_sub(12)..]);
        let mut latest = Value::Null;
        let mut last = extra_success_at;
        let mut successes = vec![];
        if extra_success_at != 0 {
            successes.push(json!({"timestamp":extra_success_at,"model":null}));
        }
        for file in files {
            let entry = (|| -> Option<Value> {
                let st = fs::metadata(&file).ok()?;
                let mt = mtime(&st);
                let version = mtime_ms(&st);
                if now - mt > 604_800_000 {
                    return None;
                }
                if let Some((size, time, v)) = self.cache.get(&file) {
                    if *size == st.len() && *time == version {
                        return Some(v.clone());
                    }
                }
                let len = st.len().min(256 * 1024);
                let mut f = fs::File::open(&file).ok()?;
                f.seek(SeekFrom::Start(st.len() - len)).ok()?;
                let mut buf = vec![0; len as usize];
                f.read_exact(&mut buf).ok()?;
                let v = parse_quota_log_activity(&String::from_utf8_lossy(&buf), mt);
                self.cache
                    .insert(file.clone(), (st.len(), version, v.clone()));
                Some(v)
            })();
            if let Some(v) = entry {
                successes.extend(v["successes"].as_array().unwrap().iter().cloned());
                last = last.max(n(&v["lastSuccessAt"]) as i64);
                if !v["latestError"].is_null()
                    && (latest.is_null()
                        || n(&v["latestError"]["observedAt"]) >= n(&latest["observedAt"]))
                {
                    latest = v["latestError"].clone();
                }
            }
        }
        if latest.is_null() {
            return json!({"state":if truthy(&official["available"]) {"active"} else {"unknown"},"source":if truthy(&official["available"]) {"google-api"} else {"no-provider-data"},"exhausted":false,"lastSuccessAt":if last==0 {Value::Null} else {json!(last)},"officialApi":official});
        }
        let verified = successes.iter().any(|x| success_matches(&latest, x));
        let passed = !latest["resetAt"].is_null() && now as f64 >= n(&latest["resetAt"]);
        let exhausted = !verified && !passed;
        latest["state"] = json!(if exhausted { "exhausted" } else { "recovered" });
        latest["exhausted"] = json!(exhausted);
        latest["verifiedAfterReset"] = json!(verified);
        latest["lastResetAt"] = if !exhausted && (!latest["resetAt"].is_null() || verified) {
            if !latest["resetAt"].is_null() {
                latest["resetAt"].clone()
            } else {
                json!(last)
            }
        } else {
            Value::Null
        };
        latest["lastSuccessAt"] = if last == 0 { Value::Null } else { json!(last) };
        latest["officialApi"] = official;
        latest
    }
}

#[derive(Default)]
struct ApiCache {
    checked_at: i64,
    failures: u32,
    next_attempt_at: i64,
    in_flight: bool,
    cred: Value,
    cred_loaded_at: i64,
    data: Value,
    last_cli_refresh_at: i64,
}
static API: LazyLock<Arc<Mutex<ApiCache>>> =
    LazyLock::new(|| Arc::new(Mutex::new(ApiCache::default())));
fn expires_soon(cred: &Value, now: i64) -> bool {
    let expiry = ts(&cred["token"]["expiry"]);
    expiry > 0 && expiry - now < 120_000
}

// El mismo Credential Manager que usa AGY; el blob nunca se imprime ni se guarda.
#[cfg(windows)]
fn load_credential() -> Value {
    use std::ffi::c_void;
    #[repr(C)]
    struct Credential {
        flags: u32,
        kind: u32,
        target: *mut u16,
        comment: *mut u16,
        written: [u32; 2],
        size: u32,
        blob: *mut u8,
        persist: u32,
        count: u32,
        attributes: *mut c_void,
        alias: *mut u16,
        username: *mut u16,
    }
    #[link(name = "Advapi32")]
    unsafe extern "system" {
        fn CredReadW(target: *const u16, kind: u32, flags: u32, out: *mut *mut Credential) -> i32;
        fn CredFree(ptr: *mut c_void);
    }
    let target: Vec<u16> = "gemini:antigravity\0".encode_utf16().collect();
    let mut ptr = std::ptr::null_mut();
    unsafe {
        if CredReadW(target.as_ptr(), 1, 0, &mut ptr) == 0 {
            return Value::Null;
        }
        let c = &*ptr;
        let parsed = if c.blob.is_null() || c.size == 0 {
            Value::Null
        } else {
            crate::js::from_slice(std::slice::from_raw_parts(c.blob, c.size as usize))
                .unwrap_or(Value::Null)
        };
        CredFree(ptr.cast());
        parsed
    }
}
#[cfg(not(windows))]
fn load_credential() -> Value {
    Value::Null
}
async fn refresh_cli() {
    let now = chrono::Utc::now().timestamp_millis();
    {
        let mut c = API.lock();
        if now - c.last_cli_refresh_at < 600_000 {
            return;
        }
        c.last_cli_refresh_at = now;
    }
    let local = std::env::var_os("LOCALAPPDATA").map(|p| PathBuf::from(p).join("agy/bin/agy.exe"));
    let bin = local
        .filter(|p| p.exists())
        .unwrap_or_else(|| PathBuf::from("agy"));
    let mut command = tokio::process::Command::new(bin);
    command
        .arg("models")
        .kill_on_drop(true)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    command.creation_flags(0x08000000);
    if let Ok(child) = crate::services::unelevated::spawn(&mut command) {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(40), child.wait_with_output())
            .await;
    }
}
async fn fetch(cred: &Value) -> Option<(u16, Value)> {
    let token = s(&cred["token"]["access_token"]);
    let project = s(&cred["project_id"]);
    if token.is_empty() || project.is_empty() {
        return None;
    }
    let region = if truthy(&cred["region"]) {
        s(&cred["region"])
    } else {
        "global"
    };
    let tier = if truthy(&cred["user_tier"]) {
        s(&cred["user_tier"])
    } else {
        "gcp-ge-standard-tier"
    };
    let url=format!("https://businessaicode.googleapis.com/v1beta/projects/{}/locations/{}:fetchQuotaStatus?entitlement.userTier={}",urlencoding::encode(project),urlencoding::encode(region),urlencoding::encode(tier));
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(8))
        .build()
        .ok()?;
    let res = client
        .get(url)
        .bearer_auth(token)
        .header("X-Goog-User-Project", project)
        .header("Accept", "application/json")
        .send()
        .await
        .ok()?;
    let status = res.status().as_u16();
    Some((
        status,
        if status == 200 {
            res.json().await.ok()?
        } else {
            Value::Null
        },
    ))
}
async fn refresh_api(now: i64) {
    let (mut cred, loaded) = {
        let c = API.lock();
        (c.cred.clone(), c.cred_loaded_at)
    };
    if cred.is_null() || now - loaded > 300_000 || expires_soon(&cred, now) {
        let fresh = tokio::task::spawn_blocking(load_credential)
            .await
            .unwrap_or(Value::Null);
        if !fresh.is_null() {
            cred = fresh;
            let mut c = API.lock();
            c.cred = cred.clone();
            c.cred_loaded_at = chrono::Utc::now().timestamp_millis();
        }
    }
    let mut succeeded = false;
    if !cred.is_null() {
        let mut res = if expires_soon(&cred, now) {
            Some((401, Value::Null))
        } else {
            fetch(&cred).await
        };
        if res.as_ref().is_some_and(|r| r.0 == 401) {
            refresh_cli().await;
            let fresh = tokio::task::spawn_blocking(load_credential)
                .await
                .unwrap_or(Value::Null);
            if !fresh.is_null() {
                cred = fresh;
                {
                    let mut c = API.lock();
                    c.cred = cred.clone();
                    c.cred_loaded_at = chrono::Utc::now().timestamp_millis();
                }
                res = fetch(&cred).await;
            }
        }
        if let Some((200, payload)) = res {
            let parsed = parse_official_quota_payload(
                &payload,
                &cred,
                chrono::Utc::now().timestamp_millis(),
            );
            if !parsed.is_null() {
                succeeded = truthy(&parsed["available"]);
                API.lock().data = parsed;
            }
        }
    }
    let mut c = API.lock();
    c.in_flight = false;
    c.failures = if succeeded {
        0
    } else {
        (c.failures + 1).min(6)
    };
    c.next_attempt_at = chrono::Utc::now().timestamp_millis()
        + if succeeded {
            60_000
        } else {
            (15_000 * 2i64.pow(c.failures)).min(600_000)
        };
}
pub fn official_snapshot(now: i64) -> Value {
    let mut c = API.lock();
    if !crate::services::runtime::sandbox()
        && !c.in_flight
        && now >= c.next_attempt_at
        && now - c.checked_at >= if c.data.is_null() { 15_000 } else { 60_000 }
    {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            c.in_flight = true;
            c.checked_at = now;
            handle.spawn(refresh_api(now));
        }
    }
    stale_snapshot(&c.data, now)
}
fn stale_snapshot(data: &Value, now: i64) -> Value {
    if data.is_null() {
        return Value::Null;
    }
    let mut v = data.clone();
    let stale = now - n(&v["fetchedAt"]) as i64 > 600_000;
    v["stale"] = json!(stale);
    if stale {
        v["available"] = json!(false);
        v["lastKnownWeekly"] = v["weekly"].clone();
        v["lastKnownFiveHour"] = v["fiveHour"].clone();
        v["weekly"] = Value::Null;
        v["fiveHour"] = Value::Null;
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    fn reference() -> i64 {
        Local
            .with_ymd_and_hms(2026, 10, 30, 18, 0, 0)
            .unwrap()
            .timestamp_millis()
    }
    #[test]
    fn official_payload_port_js() {
        let payload = json!({"groups":[{"displayName":"Standard","buckets":[{"bucketId":"weekly-limit","window":"7d","remainingFraction":0.75,"resetTime":"2026-11-02T00:00:00Z"},{"bucketId":"five-hour-limit","window":"5h","remainingFraction":0.4,"resetTime":"2026-10-30T22:00:00Z"}]}]});
        let parsed =
            parse_official_quota_payload(&payload, &json!({"project_id":"proj-1"}), 1761850000000);
        assert_eq!(parsed["available"], true);
        assert_eq!(n(&parsed["weekly"]["usedPctRounded"]), 25.);
        assert_eq!(n(&parsed["fiveHour"]["usedPctRounded"]), 60.);
        assert_eq!(
            n(&parsed["weekly"]["resetAt"]),
            ts(&json!("2026-11-02T00:00:00Z")) as f64
        );
    }
    #[test]
    fn quota_errors_and_recovery_port_js() {
        let text="E1030 17:00:00.000000 1234 client.go:99] Quota pool exhausted for model=\"gemini-4-argon\". Resets in 1h 30m.\nI1030 17:05:00.000000 1234 input_loop.go:50] Quota pool exhausted ignored on user input";
        let activity = parse_quota_log_activity(text, reference());
        let err = &activity["latestError"];
        assert_eq!(err["window"], "5h");
        assert_eq!(err["model"], "gemini-4-argon");
        assert_eq!(n(&err["resetDelayMs"]), 90. * 60. * 1000.);
        assert_eq!(
            parse_log_model("calling /models/gemini-4-argon."),
            "gemini-4-argon"
        );
        assert!(success_matches(
            err,
            &json!({"timestamp":n(&err["observedAt"])+5000.,"model":"gemini-4-argon"})
        ));
        assert!(!success_matches(
            err,
            &json!({"timestamp":n(&err["observedAt"])+2000.,"model":"gemini-4-argon"})
        ));
        assert!(!success_matches(
            err,
            &json!({"timestamp":n(&err["observedAt"])+5000.,"model":"other"})
        ));
        assert!(success_matches(
            err,
            &json!({"timestamp":err["resetAt"],"model":"other"})
        ));
    }
    #[test]
    fn durations_false_positives_year_boundary_and_success_lines() {
        let text="I1030 17:00:00 x] Quota pool exhausted Resets in 1h\nE1030 17:00:00 input_loop.go:2] Quota pool exhausted Resets in 1h\nE1030 17:00:00 HandleUserInput] Quota pool exhausted\nE1030 17:01:00 client.go:1] Quota pool exhausted Resets in 1d 2h 3m 4.5s 6ms\nI1030 17:02:00 http_helpers.go:12] URL: https://host/models/argon:streamGenerateContent?alt=sse ResponseID: ok";
        let v = parse_quota_log_activity(text, reference());
        assert_eq!(v["latestError"]["window"], "7d");
        assert_eq!(n(&v["latestError"]["resetDelayMs"]), 93_784_506.);
        assert_eq!(v["successes"].as_array().unwrap().len(), 1);
        let zero = parse_quota_log_activity(
            "E1030 17:00:00 x] Quota pool exhausted Resets in 0s.",
            reference(),
        );
        assert_eq!(
            n(&zero["latestError"]["resetAt"]),
            n(&zero["latestError"]["observedAt"])
        );
        let unknown =
            parse_quota_log_activity("E1030 17:00:00 x] Quota pool exhausted", reference());
        assert!(unknown["latestError"]["resetAt"].is_null());
        assert_eq!(unknown["latestError"]["windowInferred"], false);
        let jan = Local
            .with_ymd_and_hms(2026, 1, 1, 1, 0, 0)
            .unwrap()
            .timestamp_millis();
        let (_, t) = parse_log_timestamp("E1231 23:59:59.123456 x", jan).unwrap();
        let d = Local.timestamp_millis_opt(t).unwrap();
        assert_eq!(d.year(), 2025);
        assert_eq!(t.rem_euclid(1000), 123);
    }
    #[test]
    fn official_bucket_selection_and_expiration() {
        let payload = json!({"groups":[{"displayName":"g","description":"desc","buckets":[{"window":"weekly","remainingFraction":2},{"window":"7d","remainingFraction":-1},{"window":"15h","remainingFraction":0.5},{"window":"unusual","windowDurationMinutes":301,"remainingFraction":0.4},{"window":"5h","remainingFraction":"0.2"}]}]});
        let data = parse_official_quota_payload(&payload, &Value::Null, 1000);
        assert_eq!(n(&data["weekly"]["remainingFraction"]), 0.);
        assert_eq!(data["fiveHour"]["window"], "unusual");
        assert_eq!(data["other"].as_array().unwrap().len(), 1);
        assert_eq!(stale_snapshot(&data, 601000)["stale"], false);
        let stale = stale_snapshot(&data, 601001);
        assert_eq!(stale["available"], false);
        assert!(stale["weekly"].is_null());
        assert_eq!(stale["lastKnownWeekly"], data["weekly"]);
        assert!(parse_official_quota_payload(&json!({}), &Value::Null, 0).is_null());
        assert_eq!(
            parse_official_quota_payload(&json!({"groups":[]}), &Value::Null, 0)["available"],
            false
        );
    }
    fn write(path: &Path, text: &str, mt: i64) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(
                fs::FileTimes::new().set_modified(
                    std::time::UNIX_EPOCH + std::time::Duration::from_millis(mt as u64),
                ),
            )
            .unwrap();
    }
    #[test]
    fn reader_caches_files_recovers_across_logs_and_expires_old_logs() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let now = reference();
        let mut reader = AgyQuotaStatusReader::default();
        assert_eq!(reader.read(base, now, 0, Value::Null)["state"], "unknown");
        write(
            &base.join("cli.log"),
            "E1030 17:00:00 x] Quota pool exhausted model=argon Resets in 2h.",
            now,
        );
        let exhausted = reader.read(base, now, 0, Value::Null);
        assert_eq!(exhausted["state"], "exhausted");
        assert_eq!(reader.read(base, now, 0, Value::Null), exhausted);
        write(&base.join("log/cli-1.log"),"I1030 17:01:00 http_helpers.go:1] URL: https://host/models/other:streamGenerateContent?alt=sse ResponseID: x",now);
        assert_eq!(reader.read(base, now, 0, Value::Null)["state"], "exhausted");
        write(&base.join("log/cli-2.log"),"I1030 17:02:00 http_helpers.go:1] URL: https://host/models/argon:streamGenerateContent?alt=sse ResponseID: x",now);
        let recovered = reader.read(base, now, 0, Value::Null);
        assert_eq!(recovered["state"], "recovered");
        assert_eq!(recovered["verifiedAfterReset"], true);
        fs::remove_dir_all(base.join("log")).unwrap();
        let after = reader.read(base, now + 3_600_000, 0, Value::Null);
        assert_eq!(after["state"], "recovered");
        assert_eq!(after["verifiedAfterReset"], false);
        assert_eq!(
            reader.read(base, now + 604_800_001, 0, json!({"available":true}))["state"],
            "active"
        );
    }
    #[test]
    fn reader_unknown_reset_and_extra_success() {
        let dir = tempfile::tempdir().unwrap();
        let now = reference();
        write(
            &dir.path().join("cli.log"),
            "E1030 17:00:00 x] Quota pool exhausted",
            now,
        );
        let mut reader = AgyQuotaStatusReader::default();
        let v = reader.read(dir.path(), now, now, Value::Null);
        assert_eq!(v["state"], "exhausted");
        write(
            &dir.path().join("cli.log"),
            "E1030 17:00:00 x] Quota pool exhausted Resets in 0s.",
            now + 1,
        );
        let v = reader.read(dir.path(), now, now, Value::Null);
        assert_eq!(v["state"], "recovered");
        assert_eq!(v["verifiedAfterReset"], true);
    }
    #[test]
    fn token_expiry_threshold() {
        let cred = json!({"token":{"expiry":"2026-12-25T12:00:00Z"}});
        let expiry = ts(&cred["token"]["expiry"]);
        assert!(!expires_soon(&cred, expiry - 120_000));
        assert!(expires_soon(&cred, expiry - 119_999));
        assert!(expires_soon(&cred, expiry + 1));
        assert!(!expires_soon(&Value::Null, expiry));
    }
}
