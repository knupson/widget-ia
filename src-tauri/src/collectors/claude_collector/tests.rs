use super::*;
use chrono::TimeZone;

fn fixture() -> (tempfile::TempDir, ClaudeCollector) {
    let dir = tempfile::tempdir().unwrap();
    let c = ClaudeCollector::at(
        dir.path().join("home"),
        dir.path().join("desktop"),
        dir.path().join("data"),
    );
    (dir, c)
}
fn write(path: &Path, value: &Value) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
}
fn append(path: &Path, value: &Value) {
    use std::io::Write;
    let mut f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    writeln!(f, "{value}").unwrap();
}
fn eq_num(v: &Value, n: f64) {
    assert_eq!(v.as_f64(), Some(n));
}

#[test]
fn local_day_key_port_js() {
    let a = Local
        .with_ymd_and_hms(2026, 1, 5, 14, 30, 0)
        .unwrap()
        .timestamp_millis();
    assert_eq!(local_day_key(a), "2026-01-05");
    let b = Local
        .with_ymd_and_hms(2026, 10, 30, 23, 59, 59)
        .unwrap()
        .timestamp_millis();
    assert_eq!(local_day_key(b), "2026-10-30");
}
#[test]
fn snappy_port_js_and_back_references() {
    assert_eq!(
        v8::snappy(&[5, 0x10, b'h', b'e', b'l', b'l', b'o']).unwrap(),
        b"hello"
    );
    assert_eq!(v8::snappy(&[8, 0, b'a', 0x0d, 1]).unwrap(), b"aaaaaaaa");
    assert_eq!(v8::snappy(&[8, 0, b'a', 0x1a, 1, 0]).unwrap(), b"aaaaaaaa");
    assert_eq!(
        v8::snappy(&[8, 0, b'a', 0x1b, 1, 0, 0, 0]).unwrap(),
        b"aaaaaaaa"
    );
    for b in [
        &[][..],
        &[5, 0x10, b'a'],
        &[4, 1, 0],
        &[1, 4, b'a', b'b'],
        &[0xff, 0xff, 0xff, 0xff, 0x7f],
    ] {
        assert!(v8::snappy(b).is_err());
    }
}
#[test]
fn jsonl_partial_append_dedup_context_and_rewrite() {
    use std::io::Write;
    let (dir, c) = fixture();
    let path = dir.path().join("session.jsonl");
    let ts = 1_798_200_000_000i64;
    append(
        &path,
        &json!({"timestamp":ts,"type":"user","cwd":"E:\\demo","message":{"content":[{"type":"text","text":"  hola   mundo "}]}}),
    );
    let a = json!({"timestamp":ts+1,"type":"assistant","requestId":"r","message":{"id":"m","model":"claude","usage":{"input_tokens":100,"cache_creation_input_tokens":20,"cache_read_input_tokens":10,"output_tokens":4},"stop_reason":"end_turn","content":[{"type":"text","text":"Listo"}]}});
    let bytes = serde_json::to_vec(&a).unwrap();
    fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(&bytes[..bytes.len() / 2])
        .unwrap();
    let p = c.parse_jsonl(&path).unwrap();
    eq_num(&p["turns"], 0.);
    let mut f = fs::OpenOptions::new().append(true).open(&path).unwrap();
    f.write_all(&bytes[bytes.len() / 2..]).unwrap();
    f.write_all(b"\n").unwrap();
    drop(f);
    let p = c.parse_jsonl(&path).unwrap();
    eq_num(&p["totalTokens"], 134.);
    eq_num(&p["effectiveTokens"], 161.);
    eq_num(&p["context"]["used"], 130.);
    assert_eq!(p["lastUserText"], "hola mundo");
    append(&path, &a);
    let p = c.parse_jsonl(&path).unwrap();
    eq_num(&p["turns"], 1.);
    append(
        &path,
        &json!({"type":"assistant","message":{"model":"opus[1m]","usage":{"input_tokens":1},"content":[]}}),
    );
    let p = c.parse_jsonl(&path).unwrap();
    eq_num(&p["context"]["limit"], 1_000_000.);
    append(&path, &json!({"type":"assistant","message":{"content":[]}}));
    assert!(c.parse_jsonl(&path).unwrap()["context"].is_null());
    fs::write(
        &path,
        b"{\"type\":\"user\",\"message\":{\"content\":\"nuevo\"}}\n",
    )
    .unwrap();
    let p = c.parse_jsonl(&path).unwrap();
    eq_num(&p["turns"], 0.);
    assert_eq!(p["lastUserText"], "nuevo");
    assert!(c.parse_jsonl(&dir.path().join("missing")).is_none());
}
#[test]
fn quota_sources_expiry_and_model_limits() {
    let (_dir, c) = fixture();
    let now = 1_798_200_000_000i64;
    assert_eq!(c.read_plan_quota_usage(now)["available"], false);
    write(
        &c.home.join(".claude.json"),
        &json!({"cachedUsageUtilization":{"utilization":{"seven_day":{"resets_at":(now+DAY)/1000},"five_hour":{"resets_at":now+MINUTE},"seven_day_opus":{"utilization":-4,"resets_at":now+DAY},"seven_day_old":{"utilization":12,"resets_at":now-1},"wattle_ember":true}}}),
    );
    write(
        &c.app.join("plan-usage-history.json"),
        &json!([{"t":now-60*MINUTE,"u":{"fh":0,"sd":80}},{"t":now,"u":{"fh":12,"sd":2}}]),
    );
    let q = c.read_plan_quota_usage(now);
    assert_eq!(q["stale"], false);
    eq_num(&q["sevenDayPct"], 2.);
    assert!(q["lastReset"].is_object());
    assert_eq!(q["activePromo"], "wattle_ember");
    let m = quota::meta(&c.home, now);
    assert_eq!(m["modelWeeklyLimits"].as_array().unwrap().len(), 1);
    eq_num(&m["modelWeeklyLimits"][0]["usedPct"], 0.);
    let stale = c.read_plan_quota_usage(now + STALE + 1);
    assert_eq!(stale["stale"], true);
    assert!(stale["fiveHourPct"].is_null());
    assert!(stale["lastReset"].is_null());
    write(
        &c.data.join("claude-rate-limits.json"),
        &json!({"lastSeenAt":now+1,"fiveHour":{"pct":43,"resetsAt":now},"sevenDay":{"pct":7,"resetsAt":now+DAY}}),
    );
    let q = c.read_plan_quota_usage(now + 1);
    assert_eq!(q["source"], "claude-code-statusline");
    eq_num(&q["fiveHourPct"], 0.);
    eq_num(&q["sevenDayPct"], 7.);
    assert_eq!(q["estimated"], false);
    // Una fuente CLI vieja no pisa Desktop vigente.
    write(
        &c.data.join("claude-rate-limits.json"),
        &json!({"lastSeenAt":now-STALE-1,"fiveHour":{"pct":99}}),
    );
    assert!(c.read_plan_quota_usage(now).get("source").is_none());
}
#[test]
fn collect_live_pid_hooks_background_and_closed() {
    let (_dir, c) = fixture();
    let now = chrono::Utc::now().timestamp_millis();
    let path = c.home.join(".claude/projects/demo/live.jsonl");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    append(
        &path,
        &json!({"timestamp":now-1000,"cwd":"E:\\demo","type":"assistant","message":{"model":"opus","stop_reason":"tool_use","usage":{"input_tokens":201000},"content":[{"type":"tool_use","name":"Bash","input":{"command":"cargo test","run_in_background":true}}]}}),
    );
    write(
        &c.home.join(".claude/sessions/live.json"),
        &json!({"sessionId":"live","pid":std::process::id(),"status":"idle","entrypoint":"sdk-cli","updatedAt":now}),
    );
    let data = c.collect(&json!({}), &json!({}), now);
    assert_eq!(data.sessions.len(), 1);
    let sess = &data.sessions[0];
    assert_eq!(sess["state"], "running");
    assert_eq!(sess["isHeadless"], true);
    assert_eq!(sess["currentAction"], "Bash: cargo test");
    eq_num(&sess["context"]["limit"], 1_000_000.);
    let data = c.collect(
        &json!({}),
        &json!({"live":{"state":"waiting_approval","timestamp":now,"message":"Permiso"}}),
        now,
    );
    assert_eq!(data.sessions[0]["stateLabel"], "Permiso");
    assert_eq!(data.sessions[0]["lastMessage"], "Permiso");
    append(
        &path,
        &json!({"timestamp":now+1,"type":"user","message":{"content":[{"type":"tool_result","content":"ok"}]},"toolUseResult":{"isAsync":true}}),
    );
    let data = c.collect(&json!({}), &json!({}), now + 2);
    assert_eq!(data.sessions[0]["state"], "running");
    assert!(s(&data.sessions[0]["currentAction"]).starts_with("⏳ Background:"));
    write(
        &c.home.join(".claude/sessions/live.json"),
        &json!({"sessionId":"live","pid":0,"status":"running"}),
    );
    let data = c.collect(&json!({}), &json!({}), now + 3);
    assert_eq!(data.sessions[0]["state"], "closed");
    assert!(data.sessions[0]["context"].is_null());
}

#[test]
fn task13_hook_provenance_expires_with_the_override() {
    let (_dir, c) = fixture();
    let time = chrono::Utc::now().timestamp_millis();
    write(
        &c.home.join(".claude/sessions/live.json"),
        &json!({"sessionId":"live","pid":std::process::id(),"status":"idle","updatedAt":time}),
    );
    let hooks = json!({"live":{"state":"waiting_approval","timestamp":time,"unverified":true}});
    let fresh = c.collect(&json!({}), &hooks, time);
    assert_eq!(fresh.sessions[0]["unverifiedHook"], true);
    let stale = c.collect(&json!({}), &hooks, time + 5 * MINUTE);
    assert!(stale.sessions[0].get("unverifiedHook").is_none());
    let ordinary = c.collect(&json!({}), &json!({}), time);
    assert!(ordinary.sessions[0].get("unverifiedHook").is_none());
}

fn assert_json(actual: &Value, expected: &Value, at: &str) {
    match (actual, expected) {
        (Value::Number(a), Value::Number(b)) => assert_eq!(a.as_f64(), b.as_f64(), "{at}"),
        (Value::Array(a), Value::Array(b)) => {
            assert_eq!(a.len(), b.len(), "{at}");
            for (i, (a, b)) in a.iter().zip(b).enumerate() {
                assert_json(a, b, &format!("{at}/{i}"));
            }
        }
        (Value::Object(a), Value::Object(b)) => {
            let mut ak: Vec<_> = a.keys().collect();
            let mut bk: Vec<_> = b.keys().collect();
            ak.sort();
            bk.sort();
            assert_eq!(ak, bk, "{at}: campos");
            for (k, v) in b {
                assert_json(&a[k], v, &format!("{at}/{k}"));
            }
        }
        _ => assert_eq!(actual, expected, "{at}"),
    }
}
#[test]
fn javascript_reference_full_outputs() {
    use base64::Engine;
    let cases: Value = serde_json::from_str(include_str!("reference.json")).unwrap();
    for case in cases.as_array().unwrap() {
        let dir = tempfile::tempdir().unwrap();
        let now = n(&case["now"]) as i64;
        for f in case["files"].as_array().unwrap() {
            let path = dir.path().join(s(&f["path"]));
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let mut bytes = base64::engine::general_purpose::STANDARD
                .decode(s(&f["base64"]))
                .unwrap();
            if s(&f["path"]).ends_with("sessions/session.json") {
                let mut v: Value = serde_json::from_slice(&bytes).unwrap();
                v["pid"] = json!(std::process::id());
                bytes = serde_json::to_vec(&v).unwrap();
            }
            fs::write(&path, bytes).unwrap();
            fs::OpenOptions::new()
                .write(true)
                .open(&path)
                .unwrap()
                .set_times(
                    fs::FileTimes::new()
                        .set_modified(UNIX_EPOCH + std::time::Duration::from_millis(now as u64)),
                )
                .unwrap();
        }
        #[cfg(windows)]
        let _lock = if truthy(&case["open"]) {
            use std::os::windows::fs::OpenOptionsExt;
            Some(
                fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .share_mode(0)
                    .open(dir.path().join("Claude/lockfile"))
                    .unwrap(),
            )
        } else {
            None
        };
        let c = ClaudeCollector::at(
            dir.path().join("home"),
            dir.path().join("Claude"),
            dir.path().join("home/.claude/ai-pulse"),
        );
        let data = c.collect(&json!({}), &case["hooks"], now);
        let actual = json!({"sessions":data.sessions,"dailyTokens":data.daily_tokens,"modelTokens":data.model_tokens,"planQuota":data.quota});
        let mut expected = case["expected"].clone();
        if case["name"] == "cli-session" {
            expected["sessions"][0]["pid"] = json!(std::process::id());
        }
        assert_json(&actual, &expected, s(&case["name"]));
        if case["name"] == "desktop-live" {
            let after = c.collect(&json!({}), &json!({}), now + 180_000);
            assert_eq!(after.sessions[0]["state"], "waiting_input");
            let after = c.collect(&json!({}), &json!({}), now + 300_000);
            assert!(after.sessions.iter().all(|v| v["state"] == "closed"));
            assert!(c
                .collect(&json!({}), &json!({}), now + 36 * 60 * MINUTE)
                .sessions
                .is_empty());
        }
    }
}

#[test]
fn wal_fragments_across_blocks_and_truncated_tail() {
    fn record(kind: u8, bytes: &[u8]) -> Vec<u8> {
        let mut out = vec![0; 7];
        out[4..6].copy_from_slice(&(bytes.len() as u16).to_le_bytes());
        out[6] = kind;
        out.extend_from_slice(bytes);
        out
    }
    let mut bytes = record(2, &vec![b'a'; 32761]);
    bytes.extend(record(3, b"middle"));
    bytes.extend(record(4, b"end"));
    bytes.extend(record(1, b"full"));
    bytes.extend_from_slice(&[0, 0, 0, 0, 20, 0, 1, b'x']);
    let records = v8::wal(&bytes);
    assert_eq!(records.len(), 2);
    assert_eq!(&records[0][32761..], b"middleend");
    assert_eq!(records[1], b"full");
    assert!(v8::wal(&record(3, "huérfano".as_bytes())).is_empty());
}

#[test]
fn v8_references_sparse_arrays_and_extra_metadata() {
    // Valores producidos por v8.serialize, sin su cabecera ff/version.
    for bytes in [
        "3b22016b49083a02",
        "2722016b2c01",
        "79",
        "6e000000000000f03f",
        "732203616263",
        "522202612b03",
        "5a100100000000000000",
        "42020102",
        "5c01020102",
    ] {
        assert!(
            v8::decode(&hex::decode(bytes).unwrap()).is_some(),
            "{bytes}"
        );
    }
    let obj = b"o\"\x01ao\"\x01xI\x02{\x01\"\x01b^\x01{\x02";
    let decoded = v8::decode(obj).unwrap();
    assert_eq!(decoded["a"], decoded["b"]);
    let sparse = b"a\x03I\x02\"\x01x@\x01\x03";
    assert_eq!(v8::decode(sparse).unwrap(), json!([null, "x", null]));
    assert!(v8::decode(b"o\"\x7fshort").is_none());
}

#[test]
fn javascript_reference_incremental_checkpoints() {
    use std::io::Write;
    let case: Value = serde_json::from_str(include_str!("incremental.json")).unwrap();
    let (dir, c) = fixture();
    let path = dir.path().join("incremental.jsonl");
    let now = n(&case["now"]) as u64;
    for (i, step) in case["steps"].as_array().unwrap().iter().enumerate() {
        if step["op"] == "write" {
            fs::write(&path, s(&step["text"])).unwrap();
        } else {
            fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap()
                .write_all(s(&step["text"]).as_bytes())
                .unwrap();
        }
        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(
                fs::FileTimes::new()
                    .set_modified(UNIX_EPOCH + std::time::Duration::from_millis(now + i as u64)),
            )
            .unwrap();
        assert_json(
            &c.parse_jsonl(&path).unwrap(),
            &step["expected"],
            &format!("incremental/{i}"),
        );
    }
}
