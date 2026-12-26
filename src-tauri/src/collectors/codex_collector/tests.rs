use super::*;
use std::io::Write;
use std::time::Duration;

const NOW: i64 = 1_761_836_520_000;
fn event(kind: &str, payload: Value, timestamp: i64) -> String {
    json!({"type":kind,"payload":payload,"timestamp":chrono::DateTime::from_timestamp_millis(timestamp).unwrap().to_rfc3339_opts(chrono::SecondsFormat::Millis,true)}).to_string()
}
fn token(input: Value, cache: Value, output: Value, total: Value) -> Value {
    json!({"type":"token_count","info":{"total_token_usage":{"input_tokens":input,"cached_input_tokens":cache,"output_tokens":output,"total_tokens":total}}})
}
fn parse(d: &mut Rollout, payload: Value, at: i64) {
    parse_rollout_line(d, &event("event_msg", payload, at));
}
fn write(path: &Path, content: impl AsRef<[u8]>, at: i64) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(UNIX_EPOCH + Duration::from_millis(at as u64))
        .unwrap();
}
fn rollout(id: &str, at: i64, total: i64) -> String {
    [
        event(
            "session_meta",
            json!({"id":id,"cwd":"E:/Repositorios/demo","source":"cli"}),
            at,
        ),
        event("turn_context", json!({"model":"gpt-5-codex"}), at),
        event(
            "event_msg",
            token(json!(total), json!(0), json!(0), json!(total)),
            at,
        ),
        event("event_msg", json!({"type":"task_started"}), at),
    ]
    .join("\n")
        + "\n"
}
#[test]
fn cuota_ventanas_y_resets_del_test_js() {
    let now = 1_759_990_000_000;
    let live = json!({"limits":{"primary":{"used_percent":42.5,"resets_at":1760000000},"secondary":{"usedPercent":18.2,"resetsAt":1760500000}},"fetchedAt":now-1000});
    let q = build_codex_quota(None, now, Some(&live));
    assert_eq!(q["available"], true);
    assert_eq!(q["stale"], false);
    assert_eq!(q["fiveHourPct"], 42.5);
    assert_eq!(q["sevenDayPct"], 18.2);
    assert_eq!(q["nextFiveHourResetAt"].as_f64(), Some(1_760_000_000_000.));
    assert_eq!(q["nextWeeklyResetAt"].as_f64(), Some(1_760_500_000_000.));
    assert_eq!(q["source"], "codex-app-server");
}
#[test]
fn cuota_ausente_del_test_js() {
    let q = build_codex_quota(None, NOW, None);
    assert_eq!(
        q,
        json!({"available":false,"source":"local-session","limitId":"codex","planType":null,"updatedAt":null,"stale":true,"fiveHourPct":null,"sevenDayPct":null,"nextFiveHourResetAt":null,"nextWeeklyResetAt":null,"windows":[]})
    );
}
#[test]
fn parseo_metadata_tokens_y_cuota_del_test_js() {
    let mut d = Rollout::default();
    parse_rollout_line(
        &mut d,
        &event(
            "session_meta",
            json!({"id":"sess-123","cwd":"E:\\Repositorios\\demo","git":{"branch":"main"}}),
            NOW,
        ),
    );
    assert_eq!(d.meta["id"], "sess-123");
    assert_eq!(d.meta["cwd"], "E:\\Repositorios\\demo");
    assert_eq!(d.meta["git"]["branch"], "main");
    let mut payload = token(json!(1200), json!(800), json!(300), json!(1500));
    payload["rate_limits"] = json!({"primary":{"used_percent":25,"resets_at":1761840000}});
    parse(&mut d, payload, NOW + 60_000);
    assert_eq!(d.total["input"], 400.);
    assert_eq!(d.total["cacheRead"], 800.);
    assert_eq!(d.total["output"], 300.);
    assert_eq!(d.total["total"], 1500.);
    assert_eq!(d.total["effective"], 1980.);
    assert_eq!(d.quota.unwrap()["limits"]["primary"]["used_percent"], 25);
}
#[test]
fn cuota_limites_de_frescura_expiracion_y_aliases() {
    let local = json!({"timestamp":NOW-900_000,"limits":{"limit_id":"codex","plan_type":"plus","primary":{"used_percent":120,"window_minutes":"300","resets_at":(NOW+1) as f64/1000.},"secondary":{"usedPercent":-5,"windowDurationMins":10080,"resetsAt":NOW as f64/1000.}}});
    let q = build_codex_quota(Some(&local), NOW, None);
    assert_eq!(q["stale"], false);
    assert_eq!(q["fiveHourPct"], 100.);
    assert!(q["sevenDayPct"].is_null());
    assert_eq!(q["planType"], "plus");
    assert_eq!(
        build_codex_quota(Some(&local), NOW + 1, None)["stale"],
        true
    );
    let live = json!({"fetchedAt":NOW-180_000,"limits":{}});
    assert_eq!(
        build_codex_quota(Some(&local), NOW, Some(&live))["source"],
        "local-session"
    );
    let live = json!({"fetchedAt":NOW-179_999,"limits":{"primary":{"usedPercent":0,"windowDurationMins":300}}});
    let q = build_codex_quota(Some(&local), NOW, Some(&live));
    assert_eq!(q["fiveHourPct"], 0.);
    assert!(q["nextFiveHourResetAt"].is_null());
    assert_eq!(q["stale"], false);
    let invalid = json!({"timestamp":NOW,"limits":{"primary":{"usedPercent":"42"},"secondary":{"usedPercent":5,"windowDurationMins":300}}});
    let q = build_codex_quota(Some(&invalid), NOW, None);
    assert_eq!(q["windows"].as_array().unwrap().len(), 1);
    assert_eq!(q["fiveHourPct"], 5.);
    assert!(q["sevenDayPct"].is_null());
}
#[test]
fn deltas_repetidos_pools_y_estados() {
    let mut d = Rollout::default();
    parse(
        &mut d,
        token(json!(100), json!(20), json!(10), json!(110)),
        NOW,
    );
    let mut duplicate = token(json!(100), json!(20), json!(10), json!(110));
    duplicate["rate_limits"] = json!({"limit_id":"codex","primary":{"used_percent":10}});
    parse(&mut d, duplicate.clone(), NOW + 1000);
    assert_eq!(d.total["turns"], 1.);
    assert_eq!(d.updated_at, NOW);
    duplicate["rate_limits"]["limit_id"] = json!("other");
    parse(&mut d, duplicate, NOW + 2000);
    assert_eq!(d.quota.as_ref().unwrap()["timestamp"], NOW + 1000);
    parse(
        &mut d,
        token(json!(10), json!(0), json!(5), json!(15)),
        NOW + 3000,
    );
    parse(
        &mut d,
        token(json!(30), json!(5), json!(10), json!(40)),
        NOW + 4000,
    );
    assert_eq!(d.total["total"], 135.);
    assert_eq!(d.total["input"], 95.);
    assert_eq!(d.total["turns"], 2.);
    for (kind, state) in [
        ("user_message", "running"),
        ("task_started", "running"),
        ("task_complete", "waiting_input"),
        ("turn_complete", "waiting_input"),
        ("turn_aborted", "closed"),
        ("shutdown_complete", "closed"),
    ] {
        parse(
            &mut d,
            json!({"type":kind,"last_agent_message":"Listo"}),
            NOW + 5000,
        );
        assert_eq!(d.state, state);
    }
    parse(
        &mut d,
        json!({"type":"agent_message","message":"á".repeat(300)}),
        NOW + 6000,
    );
    assert_eq!(d.last_message, "á".repeat(260));
    parse_rollout_line(&mut d, "inválido");
    parse_rollout_line(
        &mut d,
        r#"{"timestamp":"inválido","type":"event_msg","payload":{"type":"task_started"}}"#,
    );
    assert_eq!(d.state, "closed");
}
#[test]
fn fixtures_incrementales_utf8_y_cadencia_de_stat() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sessions/2026/rollout.jsonl");
    write(&path, rollout("uno", NOW, 100), NOW);
    let c = CodexCollector::at(dir.path().into());
    let d = c.collect_at(NOW, None);
    assert_eq!(d.sessions.len(), 1);
    assert_eq!(d.sessions[0]["tokens"]["total"], 100.);
    assert_eq!(d.sessions[0]["title"], "Codex · gpt-5-codex");
    assert_eq!(d.sessions[0]["projectName"], "demo");
    assert_eq!(
        d.sessions[0]["currentAction"],
        "Trabajando (actividad reciente)"
    );
    let line = event(
        "event_msg",
        json!({"type":"agent_message","message":"¡Qué tal!"}),
        NOW + 1,
    ) + "\n";
    let split = line.as_bytes().iter().position(|b| *b == 0xc3).unwrap() + 1;
    let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
    file.write_all(&line.as_bytes()[..split]).unwrap();
    assert_eq!(
        c.collect_at(NOW + 14999, None).sessions[0]["lastMessage"],
        ""
    );
    assert_eq!(
        c.collect_at(NOW + 15000, None).sessions[0]["lastMessage"],
        ""
    );
    file.write_all(&line.as_bytes()[split..]).unwrap();
    drop(file);
    assert_eq!(
        c.collect_at(NOW + 29999, None).sessions[0]["lastMessage"],
        ""
    );
    let d = c.collect_at(NOW + 30000, None);
    assert_eq!(d.sessions[0]["lastMessage"], "¡Qué tal!");
    assert_eq!(d.sessions[0]["tokens"]["total"], 100.);
    assert_eq!(d.sessions[0]["turns"], 1.);
    assert_eq!(
        c.collect_at(NOW + 120001, None).sessions[0]["isOpen"],
        false
    );
}
#[test]
fn fixtures_resume_rotacion_truncado_reescritura_y_borrado() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("sessions/a.jsonl");
    let b = dir.path().join("sessions/b.jsonl");
    write(&a, rollout("same", NOW, 100), NOW);
    write(&b, rollout("same", NOW + 1, 200), NOW);
    let c = CodexCollector::at(dir.path().into());
    let d = c.collect_at(NOW, None);
    assert_eq!(d.sessions.len(), 1);
    assert_eq!(d.sessions[0]["tokens"]["total"], 200.);
    assert_eq!(d.daily_tokens[local_day_key(NOW)]["total"], 300.);
    write(&b, rollout("same", NOW + 2, 400), NOW + 15000);
    let d = c.collect_at(NOW + 15000, None);
    assert_eq!(d.daily_tokens[local_day_key(NOW)]["total"], 500.);
    // Reemplazo de igual tamaño y mtime: cambia la identidad del archivo.
    let replacement = dir.path().join("sessions/new.tmp");
    write(&replacement, rollout("same", NOW + 3, 500), NOW + 15000);
    fs::remove_file(&b).unwrap();
    fs::rename(&replacement, &b).unwrap();
    let d = c.collect_at(NOW + 30000, None);
    assert_eq!(d.daily_tokens[local_day_key(NOW)]["total"], 600.);
    write(
        &b,
        event(
            "event_msg",
            token(json!(10), json!(0), json!(0), json!(10)),
            NOW,
        ),
        NOW + 45000,
    );
    assert_eq!(
        c.collect_at(NOW + 45000, None).daily_tokens[local_day_key(NOW)]["total"],
        100.
    );
    fs::remove_file(&a).unwrap();
    fs::remove_file(&b).unwrap();
    assert_eq!(c.collect_at(NOW + 60000, None).daily_tokens, json!({}));
    assert!(c.cache.lock().data.is_empty());
}
#[test]
fn fixtures_se_excluyen_archivos_viejos_y_sesiones_historicas() {
    let dir = tempfile::tempdir().unwrap();
    write(
        &dir.path().join("sessions/old.jsonl"),
        rollout("old", NOW, 100),
        NOW - 7 * DAY - 1,
    );
    write(
        &dir.path().join("sessions/history.jsonl"),
        rollout("history", NOW - DAY - 1, 200),
        NOW,
    );
    write(
        &dir.path().join("sessions/recent.jsonl"),
        rollout("recent", NOW - DAY, 300),
        NOW - 7 * DAY,
    );
    write(
        &dir.path().join("sessions/ignore.txt"),
        rollout("ignore", NOW, 400),
        NOW,
    );
    let c = CodexCollector::at(dir.path().into());
    let d = c.collect_at(NOW, None);
    assert_eq!(d.sessions.len(), 1);
    assert_eq!(d.sessions[0]["sessionId"], "recent");
    assert_eq!(d.sessions[0]["stateLabel"], "Reciente");
    assert_eq!(d.daily_tokens[local_day_key(NOW - DAY)]["total"], 500.);
    let missing = CodexCollector::at(dir.path().join("missing"));
    assert!(missing.collect_at(NOW, None).sessions.is_empty());
}
#[test]
fn fixtures_diarios_locales_y_campos_de_sesion() {
    use chrono::{Local, TimeZone};
    let at = Local
        .with_ymd_and_hms(2026, 10, 30, 23, 59, 59)
        .single()
        .unwrap()
        .timestamp_millis();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sessions/one.jsonl");
    let content = [
        event("session_meta", json!({"id":"uno"}), at),
        event(
            "event_msg",
            token(json!(10), json!(0), json!(0), json!(10)),
            at,
        ),
        event(
            "event_msg",
            token(json!(30), json!(0), json!(0), json!(30)),
            at + 2000,
        ),
    ]
    .join("\n")
        + "\n";
    write(&path, content, at);
    let c = CodexCollector::at(dir.path().into());
    let d = c.collect_at(at + 2000, None);
    assert_eq!(d.daily_tokens["2026-10-30"]["total"], 10.);
    assert_eq!(d.daily_tokens["2026-10-31"]["total"], 20.);
    assert_eq!(d.sessions[0]["surface"], "app");
    assert_eq!(d.sessions[0]["title"], "Sesión Codex");
    assert_eq!(d.sessions[0]["workspace"], "");
    assert_eq!(d.sessions[0]["projectName"], "Codex");
}
fn assert_json(actual: &Value, expected: &Value, context: &str) {
    match (actual, expected) {
        (Value::Number(a), Value::Number(b)) => assert_eq!(a.as_f64(), b.as_f64(), "{context}"),
        (Value::Object(a), Value::Object(b)) => {
            assert_eq!(a.len(), b.len(), "{context}");
            for (k, v) in b {
                assert!(a.contains_key(k), "{context}/{k}");
                assert_json(&a[k], v, &format!("{context}/{k}"));
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            assert_eq!(a.len(), b.len(), "{context}");
            for (i, (a, b)) in a.iter().zip(b).enumerate() {
                assert_json(a, b, &format!("{context}/{i}"));
            }
        }
        _ => assert_eq!(actual, expected, "{context}"),
    }
}
#[test]
fn referencia_js_cuotas_parseo_y_collector_completo() {
    let reference: Value = serde_json::from_str(include_str!("reference.json")).unwrap();
    for case in reference["cases"].as_array().unwrap() {
        let optional = |key: &str| {
            if case[key].is_null() {
                None
            } else {
                Some(&case[key])
            }
        };
        let actual = build_codex_quota(
            optional("snapshot"),
            case["now"].as_i64().unwrap(),
            optional("live"),
        );
        assert_json(&actual, &case["expected"], case["name"].as_str().unwrap());
    }
    let mut d = Rollout::default();
    for (i, step) in reference["steps"].as_array().unwrap().iter().enumerate() {
        parse_rollout_line(&mut d, step["line"].as_str().unwrap());
        let actual = json!({"meta":d.meta,"model":d.model,"quota":d.quota,"previous":d.previous,"daily":d.daily,"total":d.total,"state":d.state,"lastMessage":d.last_message,"updatedAt":d.updated_at});
        assert_json(&actual, &step["expected"], &format!("parse/{i}"));
    }
    for case in reference["collections"].as_array().unwrap() {
        let dir = tempfile::tempdir().unwrap();
        for file in case["files"].as_array().unwrap() {
            write(
                &dir.path()
                    .join("sessions")
                    .join(file["name"].as_str().unwrap()),
                file["content"].as_str().unwrap(),
                file["mtime"].as_i64().unwrap(),
            );
        }
        let c = CodexCollector::at(dir.path().into());
        let live = if case["live"].is_null() {
            None
        } else {
            Some(case["live"].clone())
        };
        let d = c.collect_at(case["now"].as_i64().unwrap(), live);
        let actual =
            json!({"sessions":d.sessions,"dailyTokens":d.daily_tokens,"codexQuota":d.quota});
        assert_json(&actual, &case["expected"], "collect");
    }
}
