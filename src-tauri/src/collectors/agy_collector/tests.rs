use super::*;
use std::io::Write;

fn write(path: &Path, bytes: impl AsRef<[u8]>, mt: i64) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_times(
            fs::FileTimes::new()
                .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_millis(mt as u64)),
        )
        .unwrap();
}
fn transcript(base: &Path, id: &str) -> PathBuf {
    base.join("brain")
        .join(id)
        .join(".system_generated/logs/transcript.jsonl")
}
fn equal(actual: &Value, expected: &Value, context: &str) {
    match (actual, expected) {
        (Value::Number(a), Value::Number(b)) => assert_eq!(a.as_f64(), b.as_f64(), "{context}"),
        (Value::Array(a), Value::Array(b)) => {
            assert_eq!(a.len(), b.len(), "{context}");
            for (i, (a, b)) in a.iter().zip(b).enumerate() {
                equal(a, b, &format!("{context}[{i}]"));
            }
        }
        (Value::Object(a), Value::Object(b)) => {
            assert_eq!(a.len(), b.len(), "{context}: claves {a:?} / {b:?}");
            for (k, b) in b {
                equal(
                    a.get(k).unwrap_or_else(|| panic!("{context}.{k} ausente")),
                    b,
                    &format!("{context}.{k}"),
                );
            }
        }
        _ => assert_eq!(actual, expected, "{context}"),
    }
}
fn database(path: &Path, rows: &Value) {
    let db = rusqlite::Connection::open(path).unwrap();
    db.execute_batch("CREATE TABLE conversation_summaries (conversation_id TEXT,title TEXT,preview TEXT,step_count INTEGER,last_modified_time TEXT,workspace_uris TEXT,status TEXT,source TEXT,agent_name TEXT,parent_conversation_id TEXT,nesting_depth INTEGER,not_fully_idle INTEGER,killed INTEGER,last_user_input_time TEXT)").unwrap();
    let names = [
        "conversation_id",
        "title",
        "preview",
        "step_count",
        "last_modified_time",
        "workspace_uris",
        "status",
        "source",
        "agent_name",
        "parent_conversation_id",
        "nesting_depth",
        "not_fully_idle",
        "killed",
        "last_user_input_time",
    ];
    for row in rows.as_array().unwrap() {
        let values: Vec<rusqlite::types::Value> = names
            .iter()
            .map(|k| match &row[*k] {
                Value::String(s) => rusqlite::types::Value::Text(s.clone()),
                Value::Number(n) => rusqlite::types::Value::Integer(n.as_i64().unwrap()),
                _ => rusqlite::types::Value::Null,
            })
            .collect();
        db.execute("INSERT INTO conversation_summaries VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",rusqlite::params_from_iter(values)).unwrap();
    }
}
#[test]
fn javascript_reference_full_outputs() {
    let cases: Value = serde_json::from_str(include_str!("reference.json")).unwrap();
    for case in cases.as_array().unwrap() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let now = case["now"].as_i64().unwrap();
        let mut state = AgyState::default();
        for (path, text) in case["files"].as_object().unwrap() {
            write(&base.join(path), s(text), now);
        }
        if !case["rows"].as_array().unwrap().is_empty() {
            database(&base.join("conversation_summaries.db"), &case["rows"]);
        }
        let actual =
            state.collect_with_provider(base, &case["config"], now, case["provider"].clone());
        equal(
            &json!({"sessions":actual.sessions,"dailyTokens":actual.daily_tokens,"sourceError":actual.source_error,"agyQuota":actual.quota}),
            &case["expected"],
            s(&case["name"]),
        );
        if !case["transcript"].is_null() {
            equal(
                &state.parse_transcript(base, s(&case["id"]), now),
                &case["transcript"],
                &format!("{}.transcript", s(&case["name"])),
            );
        }
    }
}
#[test]
fn local_day_key_port_js() {
    for (m, d, h, min, sec, expected) in [
        (1, 5, 14, 30, 0, "2026-01-05"),
        (10, 30, 23, 59, 59, "2026-10-30"),
    ] {
        let t = Local
            .with_ymd_and_hms(2026, m, d, h, min, sec)
            .unwrap()
            .timestamp_millis();
        assert_eq!(local_day_key(t), expected);
    }
}
#[test]
fn incremental_partial_utf8_truncation_replacement_and_aging() {
    let dir = tempfile::tempdir().unwrap();
    let path = transcript(dir.path(), "a");
    let now = ts(&json!("2026-12-25T15:07:00Z"));
    let mut state = AgyState::default();
    let line=json!({"type":"PLANNER_RESPONSE","status":"DONE","content":"ñ","input_tokens":100,"created_at":"2026-12-25T15:07:00Z"}).to_string()+"\n";
    let split = line.find('ñ').unwrap() + 1;
    write(&path, &line.as_bytes()[..split], now);
    assert_eq!(
        n(&state.parse_transcript(dir.path(), "a", now)["turns"]),
        0.
    );
    fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(&line.as_bytes()[split..])
        .unwrap();
    let v = state.parse_transcript(dir.path(), "a", now);
    assert_eq!(n(&v["turns"]), 1.);
    assert_eq!(v["lastAssistantText"], "ñ");
    assert_eq!(
        n(&state.parse_transcript(dir.path(), "a", now)["inputTokens"]),
        100.
    );
    write(&path,"{\"type\":\"PLANNER_RESPONSE\",\"thinking\":\"**Idea**\",\"status\":\"DONE\",\"created_at\":\"2026-12-25T15:07:00Z\"}\n",now+1);
    let v = state.parse_transcript(dir.path(), "a", now);
    assert_eq!(n(&v["inputTokens"]), 0.);
    assert_eq!(v["isStreamingIncomplete"], true);
    assert_eq!(
        state.parse_transcript(dir.path(), "a", now + 600_000)["isStreamingIncomplete"],
        false
    );
    fs::remove_file(&path).unwrap();
    write(&path, line.as_bytes(), now + 2);
    assert_eq!(
        n(&state.parse_transcript(dir.path(), "a", now)["inputTokens"]),
        100.
    );
}
#[test]
fn database_wal_updates_and_read_failure_use_previous_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("conversation_summaries.db");
    database(&path, &json!([]));
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("PRAGMA journal_mode=WAL;").unwrap();
    let mut state = AgyState::default();
    assert!(state.summaries(dir.path(), 0).is_empty());
    db.execute_batch("INSERT INTO conversation_summaries (conversation_id,last_modified_time) VALUES ('a','2026-12-25T12:00:00Z');").unwrap();
    let rows = state.summaries(dir.path(), 1);
    assert_eq!(rows.len(), 1);
    assert!(!state.source_error);
    db.execute_batch("DROP TABLE conversation_summaries;")
        .unwrap();
    assert_eq!(state.summaries(dir.path(), 2).len(), 1);
    assert!(state.source_error);
    drop(db);
    fs::remove_file(path).unwrap();
    assert!(state.summaries(dir.path(), 3).is_empty());
    assert!(!state.source_error);
    // Una ruta inexistente jamás se crea al intentar leer.
    assert!(!dir.path().join("conversation_summaries.db").exists());
}
#[test]
fn history_settings_and_headless_fallbacks() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path();
    let now = chrono::Utc::now().timestamp_millis();
    let mut state = AgyState::default();
    assert_eq!(state.settings(base)["model"], "Gemini 4 Argon (Low)");
    write(&base.join("settings.json"), "incompleto", now);
    assert_eq!(state.settings(base)["gcpLocation"], "global");
    let lines = (0..300)
        .map(|i| json!({"conversationId":i.to_string(),"display":"p"}).to_string())
        .collect::<Vec<_>>()
        .join("\n");
    write(&base.join("history.jsonl"), lines, now);
    assert_eq!(state.history(base).len(), 250);
    assert!(!state.history(base).contains_key("49"));
    let id = "12345678-1234-1234-1234-123456789012";
    write(
        &base.join("log/cli-resume.log"),
        format!("Print mode: starting conversationID=\"{id}\""),
        now,
    );
    assert!(state.headless(base, now).contains(id));
    assert!(state.headless(base, now + 2 * DAY + 1).is_empty());
    assert_eq!(
        parse_workspace_uri("[\"file:///E:/Mi%20Repo\"]", ""),
        "E:\\Mi Repo"
    );
    assert_eq!(parse_workspace_uri("mal", "fallback"), "fallback");
    assert_eq!(
        parse_workspace_uri("[\"file:///E:/malo%ZZ\"]", "fallback"),
        "fallback"
    );
}

#[test]
fn metadata_fractional_milliseconds_match_node_stat() {
    let dir = tempfile::tempdir().unwrap();
    let path = transcript(dir.path(), "a");
    let at = 1_800_000_000_000u64;
    write(
        &path,
        "{\"type\":\"USER_INPUT\",\"content\":\"Hola\"}\n",
        at as i64,
    );
    let modified = std::time::UNIX_EPOCH
        + std::time::Duration::from_millis(at)
        + std::time::Duration::from_nanos(456700);
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(modified))
        .unwrap();
    let expected = mtime(&fs::metadata(&path).unwrap());
    assert!(expected > at as f64);
    let mut state = AgyState::default();
    let v = state.parse_transcript(dir.path(), "a", at as i64);
    assert_eq!(n(&v["lastActivityAt"]), expected);
    let out = state.collect(dir.path(), &json!({}), at as i64, Value::Null);
    assert_eq!(n(&out.sessions[0]["updatedAt"]), expected);
}
#[cfg(windows)]
#[test]
fn presence_os_lock_requires_two_polls_and_unlocks() {
    use std::os::windows::io::AsRawHandle;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LockFile(h: *mut std::ffi::c_void, low: u32, high: u32, len: u32, len_high: u32) -> i32;
        fn UnlockFile(
            h: *mut std::ffi::c_void,
            low: u32,
            high: u32,
            len: u32,
            len_high: u32,
        ) -> i32;
    }
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path();
    let now = chrono::Utc::now().timestamp_millis();
    let path = base.join("presence/a.lock");
    write(&path, "x", now);
    let f = fs::File::options()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    let mut state = AgyState::default();
    unsafe {
        assert_ne!(LockFile(f.as_raw_handle(), 0, 0, 1, 0), 0);
    }
    assert!(state.active_locks(base, now).is_empty());
    assert!(state.active_locks(base, now + 1).contains_key("a"));
    let tr = transcript(base, "a");
    let stamp = chrono::DateTime::from_timestamp_millis(now)
        .unwrap()
        .to_rfc3339();
    write(
        &tr,
        format!(
            "{}\n",
            json!({"type":"PLANNER_RESPONSE","status":"DONE","created_at":stamp,"tool_calls":[{"name":"ask_question","args":{"questions":[{"question":"¿Seguimos?"}]}}]})
        ),
        now,
    );
    let c = state.collect(base, &json!({}), now, Value::Null);
    assert_eq!(c.sessions[0]["state"], "waiting_approval");
    assert_eq!(c.sessions[0]["stateLabel"], "Permiso");
    assert_eq!(c.sessions[0]["currentAction"], "Pregunta: ¿Seguimos?");
    write(
        &tr,
        format!(
            "{}\n",
            json!({"type":"ERROR_MESSAGE","error":"Error: Interrumpido","created_at":stamp})
        ),
        now + 1,
    );
    let c = state.collect(base, &json!({}), now, Value::Null);
    assert_eq!(c.sessions[0]["stateLabel"], "Error");
    assert_eq!(c.sessions[0]["currentAction"], "⚠️ Interrumpido");
    unsafe {
        assert_ne!(UnlockFile(f.as_raw_handle(), 0, 0, 1, 0), 0);
    }
    assert!(state.active_locks(base, now + 2).is_empty());
}
