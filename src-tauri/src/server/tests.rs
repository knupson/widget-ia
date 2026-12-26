use super::*;
use crate::collectors::CollectedData;

#[tokio::test]
async fn task13_handover_never_sends_bearer_to_a_rejected_listener() {
    use tokio::io::AsyncReadExt;
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    assert_ne!(port, 19876);
    let receiver = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut bytes = Vec::new();
        tokio::time::timeout(Duration::from_secs(2), stream.read_to_end(&mut bytes))
            .await
            .unwrap()
            .unwrap();
        bytes
    });
    send_handover(
        port,
        "secret-must-not-be-sent",
        |checked_port, client_port| {
            assert_eq!(checked_port, port);
            assert_ne!(client_port, 0);
            false
        },
    )
    .await;
    assert!(tokio::time::timeout(Duration::from_secs(3), receiver)
        .await
        .unwrap()
        .unwrap()
        .is_empty());
}

#[test]
fn task13_browser_codes_are_single_use_expire_and_replace_previous_codes() {
    let (_dir, state) = fixture();
    let mut c = state.try_write().unwrap();
    let old = c.issue_browser_code(1_000);
    let code = c.issue_browser_code(1_001);
    assert_ne!(old, code);
    assert!(c.exchange_browser_code(&old, 1_002).is_none());
    assert!(c.exchange_browser_code("incorrecto", 1_002).is_none());
    let session = c.exchange_browser_code(&code, 61_000).unwrap();
    assert_ne!(session, c.local_ui_token);
    assert_ne!(session, c.config.value["remoteAuthToken"].as_str().unwrap());
    assert!(c.exchange_browser_code(&code, 61_000).is_none());
    let expired = c.issue_browser_code(10);
    assert!(c.exchange_browser_code(&expired, 60_010).is_none());
}

#[tokio::test]
async fn task13_browser_exchange_sets_session_cookie_without_exposing_secrets() {
    let (_dir, state) = fixture();
    let code = state.write().await.issue_browser_code(now());
    let body = json!({"code":code}).to_string();
    assert_eq!(
        request(&state, "POST", "/api/auth/browser", true, &[], body.clone())
            .await
            .status(),
        401
    );
    let r = request(
        &state,
        "POST",
        "/api/auth/browser",
        false,
        &[],
        body.clone(),
    )
    .await;
    assert_eq!(r.status(), 200);
    let cookie = r.headers()["set-cookie"].to_str().unwrap().to_owned();
    assert!(cookie.starts_with("ai_pulse_browser_v2="));
    assert!(cookie.contains("HttpOnly"));
    assert!(!cookie.contains("test-token"));
    assert_eq!(value(r).await, json!({"ok":true}));
    assert_eq!(
        request(&state, "POST", "/api/auth/browser", false, &[], body)
            .await
            .status(),
        401
    );
    assert_eq!(
        request(
            &state,
            "POST",
            "/api/sessions/ack",
            false,
            &[("cookie", &cookie)],
            "{}"
        )
        .await
        .status(),
        200
    );
    state
        .write()
        .await
        .browser_sessions
        .values_mut()
        .for_each(|v| *v = 0);
    assert_eq!(
        request(
            &state,
            "POST",
            "/api/sessions/ack",
            false,
            &[("cookie", &cookie)],
            "{}"
        )
        .await
        .status(),
        401
    );
}

#[tokio::test]
async fn task13_old_cookie_is_expired_and_cannot_shadow_ui_or_phone_cookie() {
    let (_dir, state) = fixture();
    let token = state.read().await.local_ui_token.clone();
    for path in ["/", "/index.html"] {
        let r = request(&state, "GET", path, false, &[], "").await;
        assert!(r
            .headers()
            .get_all("set-cookie")
            .iter()
            .any(|v| v.to_str().unwrap()
                == "ai_pulse_token=; Path=/; Max-Age=0; HttpOnly; SameSite=Strict"));
    }
    assert_eq!(
        request(
            &state,
            "POST",
            "/api/sessions/ack",
            false,
            &[("cookie", "ai_pulse_token=test-token")],
            "{}"
        )
        .await
        .status(),
        200,
        "la app Android autentica su WebView con la cookie ai_pulse_token"
    );
    let cookies = format!("ai_pulse_token=old; ai_pulse_ui_v2={token}");
    assert_eq!(
        request(
            &state,
            "POST",
            "/api/sessions/ack",
            false,
            &[("cookie", &cookies)],
            "{}"
        )
        .await
        .status(),
        200
    );
    let r = request(&state, "GET", "/?token=test-token", true, &[], "").await;
    let cookie = r
        .headers()
        .get_all("set-cookie")
        .iter()
        .find_map(|v| {
            v.to_str()
                .ok()
                .filter(|s| s.starts_with("ai_pulse_remote_v2="))
                .map(str::to_owned)
        })
        .unwrap();
    assert_eq!(
        request(
            &state,
            "POST",
            "/api/sessions/ack",
            true,
            &[("cookie", &cookie)],
            "{}"
        )
        .await
        .status(),
        200
    );
}

#[tokio::test]
async fn task13_conversation_requires_credentials_even_on_loopback() {
    let (_dir, state) = fixture();
    assert_eq!(
        request(&state, "GET", "/api/sessions/messages", false, &[], "")
            .await
            .status(),
        401
    );
    let ui = state.read().await.local_ui_token.clone();
    for cookie in [
        format!("ai_pulse_ui_v2={ui}"),
        "ai_pulse_remote_v2=test-token".into(),
    ] {
        assert_eq!(
            request(
                &state,
                "GET",
                "/api/sessions/messages",
                false,
                &[("cookie", &cookie)],
                ""
            )
            .await
            .status(),
            200
        );
    }
}

#[tokio::test]
async fn task13_hook_body_and_overrides_are_bounded_and_provenance_is_recorded() {
    let (_dir, state) = fixture();
    assert_eq!(
        request(
            &state,
            "POST",
            "/api/hooks/event",
            false,
            &[],
            "x".repeat(16 * 1024 + 1)
        )
        .await
        .status(),
        413
    );
    {
        let mut c = state.write().await;
        for i in 0..200 {
            c.hook_overrides[format!("session-{i}")] = json!({"timestamp":i});
        }
    }
    let body = json!({"payload":{"session_id":"new","hook_event_name":"Notification","notification_type":"permission_prompt","message":"Permiso"}}).to_string();
    assert_eq!(
        request(&state, "POST", "/api/hooks/event", false, &[], body.clone())
            .await
            .status(),
        200
    );
    let c = state.read().await;
    assert_eq!(c.hook_overrides.as_object().unwrap().len(), 200);
    assert!(c.hook_overrides.get("session-0").is_none());
    assert_eq!(c.hook_overrides["new"]["unverified"], true);
    drop(c);
    assert_eq!(
        request(
            &state,
            "POST",
            "/api/hooks/event",
            false,
            &[("x-auth-token", "test-token")],
            body
        )
        .await
        .status(),
        200
    );
    assert_eq!(
        state.read().await.hook_overrides["new"]["unverified"],
        false
    );
    // Una página web del navegador manda Origin o Sec-Fetch-Site: sin token, rechazada.
    let web =
        json!({"payload":{"session_id":"web","hook_event_name":"Notification","message":"x"}})
            .to_string();
    for h in [
        ("origin", "https://evil.example"),
        ("sec-fetch-site", "cross-site"),
    ] {
        let status = request(&state, "POST", "/api/hooks/event", false, &[h], web.clone())
            .await
            .status();
        assert!(status == 401 || status == 403, "{h:?} -> {status}");
    }
    assert!(state.read().await.hook_overrides.get("web").is_none());
}

#[test]
fn task13_hook_alert_text_is_marked_without_affecting_normal_alerts() {
    let (_dir, state) = fixture();
    let mut c = state.try_write().unwrap();
    for unverified in [false, true] {
        let alert = c.alert(
            &json!({"id":"claude:test","unverifiedHook":unverified}),
            "waiting_approval",
            &json!("Permiso"),
            1,
        );
        assert_eq!(
            alert["message"].as_str().unwrap().contains("no verificado"),
            unverified
        );
    }
}

#[tokio::test]
async fn task12_loopback_mutations_require_local_or_remote_token() {
    for method in ["POST", "PUT", "PATCH", "DELETE"] {
        let (_dir, state) = fixture();
        assert_eq!(
            request(&state, method, "/api/sessions/ack", false, &[], "{}")
                .await
                .status(),
            401
        );
    }
    let (_dir, state) = fixture();
    let token = state.read().await.local_ui_token.clone();
    for headers in [
        vec![("x-auth-token", token.clone())],
        vec![("cookie", format!("ai_pulse_ui_v2={token}"))],
        vec![("x-auth-token", "test-token".into())],
    ] {
        let h: Vec<_> = headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
        assert_eq!(
            request(&state, "POST", "/api/sessions/ack", false, &h, "{}")
                .await
                .status(),
            200
        );
    }
    assert_eq!(
        request(
            &state,
            "POST",
            "/api/sessions/ack",
            true,
            &[("x-auth-token", &token)],
            "{}"
        )
        .await
        .status(),
        401
    );
    assert_eq!(
        request(
            &state,
            "POST",
            &format!("/api/sessions/ack?token={token}"),
            false,
            &[],
            "{}"
        )
        .await
        .status(),
        401
    );
}

#[tokio::test]
async fn task12_ui_token_is_random_and_never_returned_over_http() {
    let (_dir, state) = fixture();
    let (_other_dir, other) = fixture();
    let token = state.read().await.local_ui_token.clone();
    assert_eq!(token.len(), 64);
    assert_ne!(token, other.read().await.local_ui_token);
    for path in [
        "/",
        "/index.html",
        "/app.js",
        "/usage.js",
        "/manifest.json",
        "/api/state",
    ] {
        for authenticated in [false, true] {
            let headers = if authenticated {
                vec![("x-auth-token", token.as_str())]
            } else {
                vec![]
            };
            let response = request(&state, "GET", path, false, &headers, "").await;
            if ["/", "/index.html"].contains(&path) {
                assert!(response.headers()["set-cookie"]
                    .to_str()
                    .unwrap()
                    .contains("Max-Age=0"));
            } else {
                assert!(!response.headers().contains_key("set-cookie"), "{path}");
            }
            let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
            assert!(!String::from_utf8_lossy(&body).contains(&token), "{path}");
        }
    }
}

#[tokio::test]
async fn task12_pairing_secrets_require_auth_but_telemetry_stays_public() {
    let (_dir, state) = fixture();
    state.write().await.lan_exposed = true;
    let response = value(request(&state, "GET", "/api/state", false, &[], "").await).await;
    let public = response.to_string();
    assert!(!public.contains("test-token"));
    assert!(!public.contains("test-topic"));
    assert!(response["sessions"].is_array());
    let token = state.read().await.local_ui_token.clone();
    state.write().await.snapshot["mobileAccess"]["lanAppUrl"] =
        json!("http://192.0.2.1/?token=test-token");
    let response = value(
        request(
            &state,
            "GET",
            "/api/state",
            false,
            &[("cookie", &format!("ai_pulse_ui_v2={token}"))],
            "",
        )
        .await,
    )
    .await;
    assert!(response["mobileAccess"]["lanAppUrl"]
        .as_str()
        .unwrap()
        .contains("test-token"));
    let public = value(request(&state, "GET", "/api/state", false, &[], "").await).await;
    assert!(!public.to_string().contains("test-token"));
    assert_eq!(
        request(&state, "GET", "/api/apk", false, &[], "")
            .await
            .status(),
        404
    );
    let manifest = value(request(&state, "GET", "/manifest.json", false, &[], "").await).await;
    assert_eq!(manifest["start_url"], "/?mode=web");
    let manifest = value(
        request(
            &state,
            "GET",
            "/manifest.json",
            false,
            &[("x-auth-token", "test-token")],
            "",
        )
        .await,
    )
    .await;
    assert!(manifest["start_url"]
        .as_str()
        .unwrap()
        .contains("test-token"));
}

#[tokio::test]
async fn task12_hooks_only_record_events_without_credentials() {
    let (_dir, state) = fixture();
    let config = state.read().await.config.value.clone();
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let callback_calls = calls.clone();
    state.write().await.on_window_control = Some(Arc::new(move |_| {
        callback_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        json!({"ok":true})
    }));
    let body = json!({"provider":"claude", "eventHint":"Stop", "payload":{"session_id":"test-hook", "message":"terminó"}, "pid":123, "quickAction":"approve", "action":"focus", "remoteAuthToken":"atacante", "config":{"devMode":true}});
    assert_eq!(
        request(
            &state,
            "POST",
            "/api/hooks/event",
            false,
            &[],
            body.to_string()
        )
        .await
        .status(),
        200
    );
    let c = state.read().await;
    assert_eq!(c.config.value, config);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(c.hook_overrides["test-hook"]["message"], "terminó");
    assert!(c.remote.take_commands().is_empty());
    drop(c);
    assert_eq!(
        request(&state, "POST", "/api/hooks/event", true, &[], "{}")
            .await
            .status(),
        401
    );
}

#[test]
fn task12_focus_reply_and_remote_actions_only_use_snapshot_targets() {
    let snap = json!({"sessions":[{"id":"claude:a","sessionId":"a","provider":"claude","pid":42,"workspace":"real","surface":"cli","isOpen":true}]});
    let body = json!({"sessionId":"claude:a","pid":999,"provider":"agy","workspace":"atacante","surface":"app","text":"hola","quickAction":"enter"});
    let target = session_payload(&snap, &body).unwrap();
    assert_eq!(target["pid"], 42);
    assert_eq!(target["provider"], "claude");
    assert_eq!(target["workspace"], "real");
    assert_eq!(target["surface"], "cli");
    assert!(session_payload(&snap, &json!({"pid":999})).is_none());
    let target = remote_command_payload(&snap, &body).unwrap();
    assert_eq!(target["pid"], 42);
    assert!(remote_command_payload(
        &snap,
        &json!({"sessionId":"inexistente","pid":999,"quickAction":"enter"})
    )
    .is_none());
}

#[tokio::test]
async fn task12_public_sse_redacts_pairing_urls() {
    let (_dir, state) = fixture();
    state.write().await.refresh(false, now());
    state.write().await.snapshot["mobileAccess"]["lanAppUrl"] =
        json!("http://192.0.2.1/?token=test-token");
    let response = request(&state, "GET", "/api/stream", false, &[], "").await;
    let mut stream = response.into_body().into_data_stream();
    let first = tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(!String::from_utf8_lossy(&first).contains("test-token"));
    state
        .read()
        .await
        .events
        .send(("state".into(), state.read().await.snapshot.clone()))
        .unwrap();
    let next = tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(!String::from_utf8_lossy(&next).contains("test-token"));
}

#[tokio::test]
async fn task8_mobile_base_never_reuses_the_pairing_url() {
    let (_dir, state) = fixture();
    let mut c = state.write().await;
    c.snapshot =
        json!({"mobileAccess":{"activeAppUrl":"https://public.test/?mode=web&token=secreto"}});
    assert_eq!(c.mobile_base_url(), "");
    let ips = vec![
        json!({"address":"192.0.2.10"}),
        json!({"address":"192.0.2.11"}),
    ];
    assert_eq!(
        snapshot::mobile_base_url("https://public.test", false, &ips, 19877),
        "https://public.test"
    );
    assert_eq!(
        snapshot::mobile_base_url("", true, &ips, 19877),
        "http://192.0.2.10:19877"
    );
    assert_eq!(snapshot::mobile_base_url("", false, &ips, 19877), "");
    assert_eq!(snapshot::mobile_base_url("", true, &[], 19877), "");
}

#[tokio::test]
async fn task8_reply_refresh_precedes_pid_fallback() {
    let (_dir, state) = fixture();
    let mut c = state.write().await;
    let other = json!({"id":"claude:otra","sessionId":"otra","provider":"claude","pid":99,"isOpen":true,"state":"waiting_input"});
    let wanted = json!({"id":"claude:nueva","sessionId":"nueva","provider":"claude","isOpen":true});
    c.snapshot = json!({"sessions":[other,wanted]});
    let body = json!({"id":"claude:nueva","text":"hola"});
    assert!(reply_payload(&c.snapshot, &body)["pid"].is_null());
    assert!(reply_needs_refresh(&c.snapshot, &body));
    assert!(reply_needs_refresh(
        &c.snapshot,
        &json!({"id":"no-existe","pid":42})
    ));
    assert!(reply_needs_refresh(
        &c.snapshot,
        &json!({"id":"claude:nueva","pid":42})
    ));
    c.snapshot["sessions"][1]["isOpen"] = json!(false);
    assert!(!reply_needs_refresh(&c.snapshot, &body));
    c.snapshot["sessions"][1]["isOpen"] = json!(true);
    c.claude = Box::new(Fixed(CollectedData {
        sessions: vec![
            json!({"id":"claude:nueva","sessionId":"nueva","provider":"claude","pid":42,"isOpen":true}),
        ],
        ..Default::default()
    }));
    drop(c);
    assert_eq!(
        request(
            &state,
            "POST",
            "/api/sessions/reply",
            false,
            &[("x-auth-token", "test-token")],
            body.to_string()
        )
        .await
        .status(),
        200
    );
    let c = state.read().await;
    assert_eq!(reply_payload(&c.snapshot, &body)["pid"], 42);
}

#[tokio::test]
async fn task8_json_sse_and_visible_numbers_match_javascript() {
    let (_dir, state) = fixture();
    let mut c = state.write().await;
    let reset = json!({"fromPct":97.0,"toPct":7.0,"savedPct":90.0,"isBonus":true});
    let a = c.reset_alert(&reset, now());
    assert_eq!(a["title"], "Bajó de 97% a 7% (-90%)");
    let snap = json!({"planQuota":{"fiveHourPct":26.0,"lastReset":reset},"sessions":[]});
    let compact = snapshot::compact(&snap, &json!({"port":"19877"}), json!({}), now());
    assert_eq!(
        compact["quotas"]["claudeResetMsg"],
        "🎁 ¡Bonus Claude! Cuota semanal bajó de 97% a 7% (-90%)"
    );
    drop(c);
    let output = json_response(
        200,
        json!({"tokens":{"input":26.0,"effective":26.5},"turns":1.0,"context":[100.0]}),
        None,
        0,
    );
    let bytes = to_bytes(output.into_body(), usize::MAX).await.unwrap();
    assert_eq!(
        std::str::from_utf8(&bytes).unwrap(),
        r#"{"tokens":{"input":26,"effective":26.5},"turns":1,"context":[100]}"#
    );
    assert_eq!(
        sse("state", &json!({"pct":26.0})),
        "event: state\ndata: {\"pct\":26}\n\n"
    );
}

struct PanicOnce(std::sync::atomic::AtomicBool);
impl Collector for PanicOnce {
    fn collect(&self, _: &Value, _: &Value, _: i64) -> CollectedData {
        assert!(
            !self.0.swap(false, std::sync::atomic::Ordering::SeqCst),
            "fallo simulado"
        );
        CollectedData::default()
    }
}
#[tokio::test]
async fn task8_panics_return_500_and_do_not_kill_polling() {
    let (_dir, state) = fixture();
    state.write().await.claude = Box::new(PanicOnce(std::sync::atomic::AtomicBool::new(true)));
    assert_eq!(
        request(&state, "GET", "/api/state", false, &[], "")
            .await
            .status(),
        500
    );
    assert_eq!(
        request(&state, "GET", "/api/state", false, &[], "")
            .await
            .status(),
        200
    );
    let mut c = state.write().await;
    c.claude = Box::new(PanicOnce(std::sync::atomic::AtomicBool::new(true)));
    let time = now() + 20000;
    assert!(!polling_tick(&mut c, &state, time));
    assert!(polling_tick(&mut c, &state, time + 20000));
    assert_eq!(c.snapshot["timestamp"], time + 20000);
}

#[tokio::test]
async fn task8_remote_command_releases_lock_and_forces_hidden_broadcast() {
    let (_dir, state) = fixture();
    let mut c = state.write().await;
    c.refresh(false, now());
    c.is_renderer_visible = Some(Arc::new(|| false));
    c.unread.insert("claude:x".into(), now());
    let mut events = c.events.subscribe();
    drop(c);
    let task = tokio::spawn(execute_remote_command(
        state.clone(),
        json!({"id":"claude:x","text":"hola"}),
    ));
    tokio::task::yield_now().await;
    assert!(state.try_write().is_ok());
    let (event, _) = tokio::time::timeout(Duration::from_secs(2), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(event, "state");
    task.await.unwrap();
    assert!(!state.read().await.unread.contains_key("claude:x"));
}

#[tokio::test]
async fn task8_static_lookup_is_case_insensitive() {
    for (a, b) in [
        ("/INDEX.HTML", "/index.html"),
        ("/StYlEs.CsS", "/styles.css"),
        ("/ICON.SVG", "/icon.svg"),
    ] {
        let upper = static_response(a, None);
        let lower = static_response(b, None);
        assert_eq!(upper.status(), 200);
        assert_eq!(upper.headers(), lower.headers());
        assert_eq!(
            to_bytes(upper.into_body(), usize::MAX).await.unwrap(),
            to_bytes(lower.into_body(), usize::MAX).await.unwrap()
        );
    }
    assert_eq!(static_response("/CONFIG.JSON", None).status(), 404);
}

fn fixture() -> (tempfile::TempDir, AppState) {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config::load_at(
        dir.path().join("fixture.json"),
        dir.path().into(),
        Some("0"),
    )
    .unwrap();
    cfg.update_config(&json!({"remoteAuthToken":"test-token","ntfyTopic":"test-topic","sshHosts":[{"target":"server","keyPath":"C:/secret/key"}]}));
    let mut c = Core::new(cfg, false);
    c.hooks = HooksManager::at(&dir.path().join("hooks"), dir.path());
    c.tunnel = TunnelManager::new(dir.path());
    c.agy = Box::new(AgyCollector::at(dir.path().join("agy")));
    c.codex = Box::new(CodexCollector::at(dir.path().join("codex")));
    c.claude = Box::new(ClaudeCollector::at(
        dir.path().join("home"),
        dir.path().join("desktop"),
        dir.path().join("data"),
    ));
    c.history = UsageHistory::at(dir.path().join("data/usage-history.json"));
    c.projects = ProjectUsage::at(
        dir.path().join("home/.claude/projects"),
        dir.path().join("codex/sessions"),
        Some(dir.path().join("data/project-usage-cache.json")),
    );
    c.conversation = ConversationReader::at(
        dir.path().join("home"),
        dir.path().join("agy"),
        dir.path().join("desktop"),
    );
    (dir, Arc::new(RwLock::new(c)))
}
async fn request(
    state: &AppState,
    method: &str,
    path: &str,
    remote: bool,
    headers: &[(&str, &str)],
    body: impl Into<Body>,
) -> Response<Body> {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header("host", "127.0.0.1:0")
        .body(body.into())
        .unwrap();
    for (k, v) in headers {
        req.headers_mut().insert(
            axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
            v.parse().unwrap(),
        );
    }
    req.extensions_mut().insert(ConnectInfo(
        if remote {
            "192.0.2.1:1234"
        } else {
            "127.0.0.1:1234"
        }
        .parse::<SocketAddr>()
        .unwrap(),
    ));
    dispatch(state.clone(), req).await
}
async fn value(r: Response<Body>) -> Value {
    serde_json::from_slice(&to_bytes(r.into_body(), usize::MAX).await.unwrap()).unwrap()
}

#[tokio::test]
async fn shell_callbacks_can_persist_without_retaining_backend_lock() {
    let (dir, state) = fixture();
    let weak = Arc::downgrade(&state);
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = calls.clone();
    state.write().await.on_window_control = Some(Arc::new(move |body| {
        let state = weak.upgrade().unwrap();
        let mut core = state
            .try_write()
            .expect("el shell necesita el backend libre");
        seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if let Some(mode) = body["mode"].as_str() {
            core.config
                .update_config(&json!({"fixtureMode":mode,"windowPosition":{"x":10,"y":20}}));
        }
        json!({"ok":true,"mode":core.config.value["fixtureMode"]})
    }));
    let response = request(
        &state,
        "POST",
        "/api/window/control",
        false,
        &[("x-auth-token", "test-token")],
        json!({"mode":"expanded"}).to_string(),
    )
    .await;
    assert_eq!(value(response).await, json!({"ok":true,"mode":"expanded"}));
    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.path().join("fixture.json")).unwrap())
            .unwrap();
    assert_eq!(saved["windowPosition"], json!({"x":10,"y":20}));
    state.write().await.snapshot["sessions"] =
        json!([{"id":"claude:fixture","sessionId":"fixture","provider":"claude","pid":42}]);
    request(
        &state,
        "POST",
        "/api/sessions/focus",
        false,
        &[("x-auth-token", "test-token")],
        r#"{"id":"claude:fixture"}"#,
    )
    .await;
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
}

#[tokio::test]
async fn state_compact_and_sanitization() {
    let (_dir, s) = fixture();
    let r = request(&s, "GET", "/api/state", false, &[], "").await;
    assert_eq!(r.status(), 200);
    let v = value(r).await;
    assert!(v["config"].get("remoteAuthToken").is_none());
    assert!(v["config"]["sshHosts"][0].get("keyPath").is_none());
    assert_eq!(v["config"]["sshHosts"][0]["hasKeyPath"], true);
    assert_eq!(v["config"]["sshHosts"][0]["keyName"], "key");
    assert_eq!(v["summary"]["totalOpen"], 0);
    assert_eq!(v["analytics"]["timeline"].as_array().unwrap().len(), 7);
    assert_eq!(
        v["analytics"]["weekly"]["combined"]["total"].as_f64(),
        Some(0.)
    );
    let r = request(&s, "GET", "/api/widget/compact", false, &[], "").await;
    let v = value(r).await;
    assert!(v["quotas"]["claude5hPct"].is_null());
    assert!(v["quotas"]["codex5hPct"].is_null());
    assert_eq!(v["quotas"]["codexStale"], true);
    assert_eq!(v["sessions"], json!([]));
}
#[tokio::test]
async fn token_precedence_origins_proxy_and_rate_limit() {
    let (_dir, s) = fixture();
    let r = request(
        &s,
        "GET",
        "/api/state",
        false,
        &[("origin", "https://evil.test")],
        "",
    )
    .await;
    assert_eq!(r.status(), 403);
    assert!(r.headers().get("access-control-allow-origin").is_none());
    let r = request(
        &s,
        "GET",
        "/api/state",
        false,
        &[("origin", "http://127.0.0.1:0")],
        "",
    )
    .await;
    assert_eq!(r.status(), 401);
    assert_eq!(
        r.headers()["access-control-allow-origin"],
        "http://127.0.0.1:0"
    );
    for i in 0..11 {
        let r = request(&s, "GET", "/api/state", true, &[], "").await;
        assert_eq!(r.status().as_u16(), if i < 10 { 401 } else { 429 });
    }
    for h in [
        vec![("authorization", "Bearer test-token")],
        vec![("x-auth-token", "test-token")],
        vec![("cookie", "other=x; ai_pulse_remote_v2=test-token")],
    ] {
        assert_eq!(
            request(&s, "GET", "/api/state", true, &h, "")
                .await
                .status(),
            200
        );
    }
    assert_eq!(
        request(
            &s,
            "GET",
            "/api/state?token=wrong",
            true,
            &[("authorization", "Bearer test-token")],
            ""
        )
        .await
        .status(),
        200,
        "alcanza con que una de las claves recibidas sea válida (WebView del celular con clave vieja guardada)"
    );
    assert_eq!(
        request(&s, "GET", "/api/state?token=test-token", true, &[], "")
            .await
            .status(),
        200
    );
    assert_eq!(
        request(
            &s,
            "GET",
            "/api/state",
            false,
            &[("x-forwarded-for", "192.0.2.44")],
            ""
        )
        .await
        .status(),
        401
    );
    assert_eq!(
        request(
            &s,
            "GET",
            "/api/state",
            false,
            &[("host", "evil.test:0")],
            ""
        )
        .await
        .status(),
        401
    );
    assert_eq!(
        request(&s, "OPTIONS", "/api/state", true, &[], "")
            .await
            .status(),
        204
    );
    // Un intento antiguo deja de contar; la IP real de Cloudflare tiene su propio bucket.
    s.write()
        .await
        .auth_failures
        .insert("192.0.2.1".into(), (10, now() - 600001));
    assert_eq!(
        request(&s, "GET", "/api/state", true, &[], "")
            .await
            .status(),
        401
    );
    assert_eq!(
        request(
            &s,
            "GET",
            "/api/state",
            true,
            &[("cf-connecting-ip", "192.0.2.99")],
            ""
        )
        .await
        .status(),
        401
    );
}
#[tokio::test]
async fn static_cookie_manifest_and_apk() {
    let (dir, s) = fixture();
    let r = request(&s, "GET", "/", false, &[], "").await;
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["content-type"], "text/html; charset=utf-8");
    assert_eq!(r.headers()["cache-control"], "no-cache, must-revalidate");
    assert!(r.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .contains("Max-Age=0"));
    for (p, ct) in [
        ("/app.js", "application/javascript; charset=utf-8"),
        ("/styles.css", "text/css; charset=utf-8"),
        ("/icon.svg", "image/svg+xml"),
    ] {
        let r = request(&s, "GET", p, false, &[], "").await;
        assert_eq!(r.status(), 200, "{p}");
        assert_eq!(r.headers()["content-type"], ct);
    }
    for p in [
        "/.env",
        "/sub/.git/config",
        "/config.json",
        "/config.extra.json",
        "/ai-pulse.apk",
        "/missing",
        "/api/unknown",
    ] {
        assert_eq!(
            request(&s, "GET", p, false, &[], "").await.status(),
            404,
            "{p}"
        );
    }
    assert_eq!(
        request(&s, "GET", "/C:/secret", false, &[], "")
            .await
            .status(),
        403
    );
    let r = request(&s, "GET", "/manifest.json", false, &[], "").await;
    assert_eq!(value(r).await["start_url"], "/?mode=web");
    let r = request(&s, "GET", "/manifest.json", true, &[], "").await;
    assert_eq!(value(r).await["start_url"], "/?mode=web");
    let r = request(&s, "GET", "/manifest.json?token=test-token", true, &[], "").await;
    assert!(r.headers().contains_key("set-cookie"));
    assert_eq!(
        request(&s, "GET", "/api/apk", false, &[], "")
            .await
            .status(),
        404
    );
    assert_eq!(
        request(&s, "GET", "/api/apk?token=test-token", false, &[], "")
            .await
            .status(),
        404
    );
    std::fs::create_dir(dir.path().join("apk")).unwrap();
    std::fs::write(dir.path().join("apk/ai-pulse.apk"), b"fixture apk").unwrap();
    let r = request(&s, "GET", "/api/apk?token=test-token", true, &[], "").await;
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["cache-control"], "no-cache");
    assert_eq!(
        to_bytes(r.into_body(), 100).await.unwrap().as_ref(),
        b"fixture apk"
    );
}
#[tokio::test]
async fn config_validation_limits_and_malformed_body() {
    let (_dir, s) = fixture();
    let r = request(
        &s,
        "POST",
        "/api/config",
        false,
        &[("x-auth-token", "test-token")],
        r#"{"ntfyTopic":"bad"}"#,
    )
    .await;
    assert_eq!(r.status(), 400);
    let r=request(&s,"POST","/api/config",false,&[("x-auth-token", "test-token")],r#"{"soundTone":"bell","port":99,"sshHosts":[{"target":"server","hasKeyPath":true,"keyName":"key"}]}"#).await;
    assert_eq!(r.status(), 200);
    let v = value(r).await;
    assert_eq!(v["config"]["port"], 0);
    assert_eq!(v["config"]["sshHosts"][0]["keyPath"], "C:/secret/key");
    let r = request(
        &s,
        "POST",
        "/api/config",
        false,
        &[("x-auth-token", "test-token")],
        "invalid json",
    )
    .await;
    assert_eq!(r.status(), 200);
    let r = request(
        &s,
        "POST",
        "/api/config",
        false,
        &[("x-auth-token", "test-token")],
        "x".repeat(256 * 1024 + 1),
    )
    .await;
    assert_eq!(r.status(), 413);
    assert_eq!(r.headers()["connection"], "close");
    assert_eq!(
        value(r).await,
        json!({"ok":false,"error":"Cuerpo demasiado grande"})
    );
    let r = request(
        &s,
        "POST",
        "/api/remote/test",
        false,
        &[("x-auth-token", "test-token")],
        "x".repeat(256 * 1024 + 1),
    )
    .await;
    assert_eq!(r.status(), 404);
}
#[tokio::test]
async fn all_service_routes_and_methods() {
    let (_dir, s) = fixture();
    let r = request(&s, "GET", "/api/usage/history?range=7d", false, &[], "").await;
    let v = value(r).await;
    assert_eq!(v["range"], "7d");
    assert_eq!(
        v["to"].as_i64().unwrap() - v["from"].as_i64().unwrap(),
        604800000
    );
    let r = request(
        &s,
        "GET",
        "/api/usage/history?range=invalid",
        false,
        &[],
        "",
    )
    .await;
    assert_eq!(value(r).await["range"], "24h");
    for path in ["/api/usage/projects?force=1", "/api/usage/summary"] {
        let r = request(&s, "GET", path, false, &[], "").await;
        assert_eq!(r.status(), 200);
        let v = value(r).await;
        assert_eq!(v["projects"], json!([]));
        assert_eq!(v["activity"]["days"], json!([]));
    }
    assert_eq!(
        value(
            request(
                &s,
                "GET",
                "/api/sessions/messages",
                false,
                &[("x-auth-token", "test-token")],
                ""
            )
            .await
        )
        .await,
        json!({"ok":false,"messages":[]})
    );
    assert_eq!(
        value(
            request(
                &s,
                "GET",
                "/api/sessions/messages?id=claude:x",
                false,
                &[("x-auth-token", "test-token")],
                ""
            )
            .await
        )
        .await,
        json!({"ok":true,"session":{"id":"claude:x"},"messages":[]})
    );
    let cases = [
        ("/api/sessions/reply", json!({}), false),
        ("/api/tunnel/toggle", json!({"enabled":true}), true),
        (
            "/api/hooks/toggle",
            json!({"target":"claude","enabled":true}),
            true,
        ),
        (
            "/api/hooks/event",
            json!({"payload":{"session_id":"abc","hook_event_name":"Notification","notification_type":"permission_prompt","message":"hola"}}),
            true,
        ),
        ("/api/remote/report", json!({}), true),
        ("/api/remote/remove", json!({"id":"remote:x"}), true),
        ("/api/sessions/ack", json!({"all":true}), true),
        ("/api/sessions/focus", json!({"id":"x"}), false),
        ("/api/window/control", json!({"action":"hide"}), true),
        ("/api/quota/test-reset-alert", json!({}), true),
    ];
    for (path, body, ok) in cases {
        let r = request(
            &s,
            "POST",
            path,
            false,
            &[("x-auth-token", "test-token")],
            body.to_string(),
        )
        .await;
        assert_eq!(r.status(), 200, "{path}");
        assert_eq!(value(r).await["ok"], ok, "{path}");
    }
    assert_eq!(
        s.read().await.hook_overrides["abc"]["state"],
        "waiting_approval"
    );
    assert_eq!(
        request(
            &s,
            "POST",
            "/api/remote/test",
            false,
            &[("x-auth-token", "test-token")],
            "{}"
        )
        .await
        .status(),
        404
    );
    s.write().await.config.value["devMode"] = json!(true);
    assert_eq!(
        request(
            &s,
            "POST",
            "/api/remote/test",
            false,
            &[("x-auth-token", "test-token")],
            "{}"
        )
        .await
        .status(),
        200
    );
    assert_eq!(
        request(&s, "POST", "/api/admin/handover", false, &[], "")
            .await
            .status(),
        401
    );
    let r = request(
        &s,
        "POST",
        "/api/admin/handover",
        false,
        &[("authorization", "Bearer test-token")],
        "",
    )
    .await;
    assert_eq!(value(r).await, json!({"ok":true,"standalone":false}));
    for (method, path) in [
        ("POST", "/api/state"),
        ("GET", "/api/config"),
        ("DELETE", "/api/sessions/ack"),
    ] {
        assert_eq!(
            request(
                &s,
                method,
                path,
                false,
                &[("x-auth-token", "test-token")],
                ""
            )
            .await
            .status(),
            404
        );
    }
}
#[tokio::test]
async fn sse_format_initial_forced_state_alert_and_cleanup() {
    let (_dir, s) = fixture();
    let r = request(&s, "GET", "/api/stream", false, &[], "").await;
    assert_eq!(r.status(), 200);
    assert_eq!(
        r.headers()["content-type"],
        "text/event-stream; charset=utf-8"
    );
    assert_eq!(r.headers()["cache-control"], "no-cache, no-transform");
    let mut stream = r.into_body().into_data_stream();
    let first = stream.next().await.unwrap().unwrap();
    let first = std::str::from_utf8(&first).unwrap();
    assert!(first.starts_with("event: state\ndata: {"));
    assert!(first.ends_with("\n\n"));
    assert!(!first.contains("remoteAuthToken"));
    assert_eq!(s.read().await.events.receiver_count(), 1);
    let t = now();
    s.write().await.refresh(true, t);
    let frame = stream.next().await.unwrap().unwrap();
    assert!(std::str::from_utf8(&frame)
        .unwrap()
        .starts_with("event: state\ndata: "));
    {
        let mut c = s.write().await;
        c.refresh(false, t + 1000);
        assert_eq!(c.last_broadcast, t);
        c.refresh(false, t + 30000);
        assert_eq!(c.last_broadcast, t + 30000);
    }
    stream.next().await.unwrap().unwrap();
    s.write().await.reset_alert(
        &json!({"id":"reset:test","fromPct":97,"toPct":7,"savedPct":90,"isBonus":true}),
        now(),
    );
    let frame = stream.next().await.unwrap().unwrap();
    assert!(std::str::from_utf8(&frame)
        .unwrap()
        .starts_with("event: alert\ndata: "));
    drop(stream);
    assert_eq!(s.read().await.events.receiver_count(), 0);
}
#[test]
fn pace_guard_rounding_and_remote_urls() {
    let now = 1_000_000;
    let r = now + 4 * 86400000;
    let q = json!({"sevenDayPct":"80","nextWeeklyResetAt":r});
    let guard = snapshot::claude_guard(&q, now);
    assert_eq!(guard["level"], "block");
    assert_eq!(guard["budgetPct"].as_f64(), Some(48.));
    let pace = snapshot::weekly_pace(&json!(60), &json!(r), now);
    assert_eq!(pace["perDayPct"].as_f64(), Some(10.));
    assert_eq!(pace["budgetNowPct"].as_f64(), Some(43.));
    assert_eq!(pace["overPct"].as_f64(), Some(17.));
    assert_eq!(
        snapshot::claude_guard(
            &json!({"sevenDayPct":90,"nextWeeklyResetAt":now+86400000}),
            now
        )["level"],
        "ok"
    );
    assert_eq!(
        snapshot::claude_guard(
            &json!({"sevenDayPct":90,"stale":true,"nextWeeklyResetAt":r}),
            now
        )["level"],
        "unknown"
    );
    assert!(snapshot::weekly_pace(&Value::Null, &json!(r), now)["budgetNowPct"].is_null());
    let snap = json!({"config":{"remoteAuthToken":"secret"},"mobileAccess":{"activeUrl":"http://example/?mode=web&token=secret","lanUrl":"http://example/?token=secret&mode=web","tunnel":{"publicUrl":"https://example"}}});
    let v = sanitize(&snap, false);
    assert_eq!(v["mobileAccess"]["activeUrl"], "http://example/?mode=web");
    assert_eq!(v["mobileAccess"]["lanUrl"], "http://example/?mode=web");
    assert_eq!(v["mobileAccess"]["tunnel"], snap["mobileAccess"]["tunnel"]);
}

struct Fixed(CollectedData);
impl Collector for Fixed {
    fn collect(&self, _: &Value, _: &Value, _: i64) -> CollectedData {
        self.0.clone()
    }
}
#[tokio::test]
async fn composition_sorting_tokens_transitions_hooks_and_summary() {
    let (_dir, s) = fixture();
    let mut c = s.write().await;
    let t = now();
    let day = chrono::Local::now().format("%Y-%m-%d").to_string();
    let mut daily = json!({});
    daily[&day] = json!({"input":10,"cacheRead":20,"cacheWrite":5,"output":2,"total":37,"effective":19,"turns":1});
    let session = |id: &str, state: &str, agent: bool, open: bool| json!({"id":id,"sessionId":id,"provider":"claude","projectName":"proyecto","state":state,"isOpen":open,"isHeadless":agent,"updatedAt":t,"tokens":{"total":37,"effective":19}});
    c.claude = Box::new(Fixed(CollectedData {
        source_error: false,
        sessions: vec![
            session("closed", "closed", false, false),
            session("agent", "running", true, true),
            session("main", "running", false, true),
            session("waiting", "waiting_input", false, true),
        ],
        daily_tokens: daily,
        model_tokens: json!({"opus":{"total":37}}),
        quota: json!({}),
    }));
    let v = c.refresh(false, t);
    assert_eq!(v["sessions"][0]["id"], "waiting");
    assert_eq!(v["sessions"][1]["id"], "main");
    assert_eq!(v["sessions"][2]["id"], "agent");
    assert_eq!(v["sessions"][3]["id"], "closed");
    assert_eq!(v["summary"]["totalOpen"], 3);
    assert_eq!(v["summary"]["agentsRunning"], 1);
    assert_eq!(v["summary"]["running"], 1);
    assert_eq!(v["summary"]["mainOpen"], 2);
    assert_eq!(
        v["analytics"]["weekly"]["combined"]["total"].as_f64(),
        Some(37.)
    );
    assert_eq!(
        v["analytics"]["today"]["combined"]["cacheWrite"].as_f64(),
        Some(5.)
    );
    assert_eq!(
        v["analytics"]["topProjects"][0]["totalTokens"].as_f64(),
        Some(148.)
    );
    c.claude = Box::new(Fixed(CollectedData {
        source_error: false,
        sessions: vec![session("main", "waiting_approval", false, true)],
        daily_tokens: json!({}),
        model_tokens: json!({}),
        quota: json!({}),
    }));
    c.refresh(false, t + 1);
    assert_eq!(c.alerts.len(), 1);
    assert!(c.unread.contains_key("main"));
    assert_eq!(c.snapshot["sessions"][0]["hasUnreadAlert"], true);
    handle_hook(
        &mut c,
        &json!({"payload":{"session_id":"main","last_assistant_message":"terminó"}}),
        false,
    );
    assert_eq!(c.alerts[0]["message"], "terminó");
    c.claude = Box::new(Fixed(CollectedData {
        source_error: false,
        sessions: vec![session("main", "running", false, true)],
        daily_tokens: json!({}),
        model_tokens: json!({}),
        quota: json!({}),
    }));
    c.refresh(false, t + 2);
    assert!(!c.unread.contains_key("main"));
    c.unread.insert("reset:old".into(), t - 600001);
    c.unread.insert("missing".into(), t);
    c.refresh(false, t + 3);
    assert!(c.unread.is_empty());
}
#[test]
fn reply_resolution_uses_exact_session_and_provider_fallback() {
    let snap = json!({"sessions":[{"id":"claude:a","sessionId":"a","provider":"claude","workspace":"X","pid":42,"isOpen":true,"state":"running"},{"id":"agy:a","sessionId":"b","provider":"agy","pid":99,"isOpen":true,"state":"waiting_input"}]});
    let v = reply_payload(&snap, &json!({"id":"claude:a","text":"hola"}));
    assert_eq!(v["pid"], 42);
    assert_eq!(v["sessionId"], "a");
    let v = reply_payload(&snap, &json!({"sessionId":"claude:a","text":"hola"}));
    assert_eq!(v["id"], "claude:a");
    let v = reply_payload(&snap, &json!({"provider":"agy","text":"hola"}));
    assert!(v["pid"].is_null());
}
#[test]
fn handover_switches() {
    assert!(!handover_allowed(true, None));
    assert!(!handover_allowed(false, Some("1")));
    assert!(handover_allowed(false, None));
}

#[tokio::test]
async fn polling_visibility_activity_and_external_clients() {
    let (_dir, s) = fixture();
    let mut c = s.write().await;
    c.refresh(false, now());
    assert_eq!(c.poll_interval(), 10000);
    let a = c.events.subscribe();
    assert_eq!(c.poll_interval(), 4500);
    c.snapshot["summary"]["running"] = json!(1);
    assert_eq!(c.poll_interval(), 2500);
    c.is_renderer_visible = Some(Arc::new(|| false));
    assert_eq!(c.poll_interval(), 10000);
    let b = c.events.subscribe();
    assert_eq!(c.poll_interval(), 2500);
    drop(b);
    c.unread.insert("main".into(), now());
    assert_eq!(c.poll_interval(), 2500);
    c.snapshot["summary"]["running"] = json!(0);
    assert_eq!(c.poll_interval(), 4500);
    drop(a);
}

// reference.json se genera con reference.cjs a partir del JS original, en memoria.
#[tokio::test]
async fn javascript_reference_state_and_compact() {
    let reference: Value = serde_json::from_str(include_str!("reference.json")).unwrap();
    let input = &reference["input"];
    let (_dir, s) = fixture();
    let mut c = s.write().await;
    c.config.value = crate::config::defaults();
    c.config.update_config(&input["config"]);
    let data = |key: &str, quota: &str| CollectedData {
        source_error: false,
        sessions: input[key]["sessions"].as_array().unwrap().clone(),
        daily_tokens: input[key]["dailyTokens"].clone(),
        model_tokens: input[key]
            .get("modelTokens")
            .cloned()
            .unwrap_or_else(|| json!({})),
        quota: input[key][quota].clone(),
    };
    c.claude = Box::new(Fixed(data("claude", "planQuota")));
    c.agy = Box::new(Fixed(data("agy", "agyQuota")));
    c.codex = Box::new(Fixed(data("codex", "codexQuota")));
    let time = input["now"].as_i64().unwrap();
    c.hooks_status = input["hooksStatus"].clone();
    c.hooks_cached_at = time;
    let state = c.refresh(false, time);
    let compact = snapshot::compact(&state, &c.config.value, c.processes.counts(), time);
    fn equivalent(actual: &Value, expected: &Value, path: &str) {
        match (actual, expected) {
            (Value::Number(a), Value::Number(b)) => assert_eq!(a.as_f64(), b.as_f64(), "{path}"),
            (Value::Object(a), Value::Object(b)) => {
                assert_eq!(
                    a.len(),
                    b.len(),
                    "{path}: claves {:?} / {:?}",
                    a.keys(),
                    b.keys()
                );
                for (k, v) in b {
                    equivalent(
                        a.get(k).unwrap_or_else(|| panic!("{path}.{k} ausente")),
                        v,
                        &format!("{path}.{k}"),
                    );
                }
            }
            (Value::Array(a), Value::Array(b)) => {
                assert_eq!(a.len(), b.len(), "{path}");
                for (i, (a, b)) in a.iter().zip(b).enumerate() {
                    equivalent(a, b, &format!("{path}[{i}]"));
                }
            }
            _ => assert_eq!(actual, expected, "{path}"),
        }
    }
    equivalent(&sanitize(&state, true), &reference["state"], "state");
    equivalent(&compact, &reference["compact"], "compact");
}
#[tokio::test]
async fn ephemeral_listener_and_busy_port_without_handover() {
    let (dir, s) = fixture();
    let cfg = s.read().await.config.clone();
    let isolated_core = |cfg| {
        let mut core = Core::new(cfg, false);
        core.hooks = HooksManager::at(&dir.path().join("hooks"), dir.path());
        core.tunnel = TunnelManager::new(dir.path());
        core.agy = Box::new(AgyCollector::at(dir.path().join("agy")));
        core.codex = Box::new(CodexCollector::at(dir.path().join("codex")));
        core.claude = Box::new(ClaudeCollector::at(
            dir.path().join("home"),
            dir.path().join("desktop"),
            dir.path().join("data"),
        ));
        core.history = UsageHistory::at(dir.path().join("data/usage-history.json"));
        core.projects = ProjectUsage::at(
            dir.path().join("home/.claude/projects"),
            dir.path().join("codex/sessions"),
            Some(dir.path().join("data/project-usage-cache.json")),
        );
        core.conversation = ConversationReader::at(
            dir.path().join("home"),
            dir.path().join("agy"),
            dir.path().join("desktop"),
        );
        core
    };
    let running = start(isolated_core(cfg.clone())).await.unwrap();
    assert!(running.port > 0);
    assert_ne!(running.port, 19876);
    assert!(!running.already_running);
    let mut cfg = cfg;
    cfg.set_runtime_port(running.port);
    let second = start(isolated_core(cfg)).await.unwrap();
    assert!(second.already_running);
    running.state.write().await.stop();
    running.wait().await;
}
#[tokio::test]
async fn collector_codex_real_llega_a_estado_analitica_y_compacto() {
    let (dir, s) = fixture();
    let at = now();
    let seconds = (at + 3_600_000) as f64 / 1000.;
    let timestamp = chrono::DateTime::from_timestamp_millis(at)
        .unwrap()
        .to_rfc3339();
    let events = [
        json!({"type":"session_meta","timestamp":timestamp,"payload":{"id":"codex-integrado","cwd":"E:/demo","source":"cli"}}),
        json!({"type":"turn_context","timestamp":timestamp,"payload":{"model":"gpt-5-codex"}}),
        json!({"type":"event_msg","timestamp":timestamp,"payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":1200,"cached_input_tokens":800,"output_tokens":300,"total_tokens":1500}},"rate_limits":{"primary":{"used_percent":25,"window_minutes":300,"resets_at":seconds}}}}),
        json!({"type":"event_msg","timestamp":timestamp,"payload":{"type":"task_started"}}),
    ];
    let path = dir.path().join("codex/sessions/rollout.jsonl");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        path,
        events.iter().map(|e| format!("{e}\n")).collect::<String>(),
    )
    .unwrap();
    let state = value(request(&s, "GET", "/api/state", false, &[], "").await).await;
    assert_eq!(state["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(state["sessions"][0]["id"], "codex:codex-integrado");
    assert_eq!(state["sessions"][0]["state"], "running");
    assert_eq!(state["codexQuota"]["fiveHourPct"], 25.);
    assert_eq!(state["codexQuota"]["source"], "local-session");
    assert_eq!(state["analytics"]["weekly"]["codex"]["total"], 1500.);
    let compact = value(request(&s, "GET", "/api/widget/compact", false, &[], "").await).await;
    assert_eq!(compact["quotas"]["codex5hPct"], 25.);
    assert_eq!(compact["quotas"]["codexStale"], false);
    s.write().await.stop();
}

#[tokio::test]
async fn collector_agy_real_llega_a_estado_analitica_y_compacto() {
    let (dir, state) = fixture();
    let at = now();
    let stamp = chrono::DateTime::from_timestamp_millis(at)
        .unwrap()
        .to_rfc3339();
    let path = dir
        .path()
        .join("agy/brain/integrado/.system_generated/logs/transcript.jsonl");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let steps = [
        json!({"type":"USER_INPUT","created_at":stamp,"content":"Revisá el port"}),
        json!({"type":"PLANNER_RESPONSE","status":"DONE","thinking":"**Revisando**","created_at":stamp}),
        json!({"type":"PLANNER_RESPONSE","status":"RUNNING","created_at":stamp,"input_tokens":1200,"cache_read_tokens":800,"output_tokens":300,"tool_calls":[{"name":"run_command","args":{"CommandLine":"cargo test --offline"}}]}),
    ];
    std::fs::write(
        path,
        steps.iter().map(|v| format!("{v}\n")).collect::<String>(),
    )
    .unwrap();
    // Sin lock, el JS requiere trabajo de fondo o un paso thinking-only para marcar la sesión activa.
    let snap = value(request(&state, "GET", "/api/state", false, &[], "").await).await;
    assert_eq!(snap["sessions"][0]["id"], "agy:integrado");
    assert_eq!(snap["sessions"][0]["state"], "closed");
    assert_eq!(snap["sessions"][0]["tokens"]["total"], 2300.);
    assert_eq!(snap["analytics"]["weekly"]["agy"]["total"], 2300.);
    assert_eq!(snap["agyQuota"]["fiveHour"]["effective"], 2780.);
    assert!(snap["agyQuota"]["fiveHourPct"].is_null());
    let compact = value(request(&state, "GET", "/api/widget/compact", false, &[], "").await).await;
    assert_eq!(compact["quotas"]["agy5hTokens"], 2300.);
    assert_eq!(compact["quotas"]["agyEstimated"], true);
    assert!(compact["quotas"]["agy5hPct"].is_null());
    state.write().await.stop();
}

#[tokio::test]
async fn endpoints_usage_history_projects_and_session_messages_integrados() {
    let (dir, state) = fixture();
    let at = now();
    let stamp = chrono::DateTime::from_timestamp_millis(at)
        .unwrap()
        .to_rfc3339();

    let claude_proj = dir.path().join("home/.claude/projects/demo-slug");
    std::fs::create_dir_all(&claude_proj).unwrap();
    let sess_jsonl = claude_proj.join("sess-xyz.jsonl");
    let lines = [
        json!({
            "type": "user",
            "uuid": "u-10",
            "cwd": "E:/Repositorios/demo",
            "timestamp": stamp,
            "message": { "content": "Probando integración" }
        }),
        json!({
            "type": "assistant",
            "uuid": "a-10",
            "cwd": "E:/Repositorios/demo",
            "requestId": "req-10",
            "timestamp": stamp,
            "message": {
                "id": "msg-10",
                "model": "claude-sonnet-4-6",
                "content": [{ "type": "text", "text": "Todo en orden" }],
                "usage": {
                    "input_tokens": 1_000_000,
                    "output_tokens": 0,
                    "cache_creation_input_tokens": 0,
                    "cache_read_input_tokens": 0
                }
            }
        }),
    ];
    std::fs::write(
        &sess_jsonl,
        lines.iter().map(|v| format!("{v}\n")).collect::<String>(),
    )
    .unwrap();
    std::fs::create_dir_all(dir.path().join("codex/sessions")).unwrap();

    // 1. Mensajes de conversación
    let msgs = value(
        request(
            &state,
            "GET",
            "/api/sessions/messages?id=claude:sess-xyz",
            false,
            &[("x-auth-token", "test-token")],
            "",
        )
        .await,
    )
    .await;
    assert_eq!(msgs["ok"], true);
    assert_eq!(msgs["messages"].as_array().unwrap().len(), 2);
    assert_eq!(msgs["messages"][0]["text"], "Probando integración");
    assert_eq!(msgs["messages"][1]["text"], "Todo en orden");

    // 2. Uso por proyecto (esperar refresh del worker y consultar endpoint)
    state.read().await.projects.refresh(true, at).await;
    let proj = value(request(&state, "GET", "/api/usage/projects", false, &[], "").await).await;
    assert_eq!(proj["computing"], false);
    assert_eq!(proj["projects"].as_array().unwrap().len(), 1);
    assert_eq!(proj["projects"][0]["name"], "demo");
    assert_eq!(proj["totals"]["tokens"]["total"], 1_000_000);
    assert_eq!(proj["totals"]["estimatedCostUsd"].as_f64(), Some(3.0));

    // 3. Historial de cuota
    {
        let c = state.write().await;
        c.history.record(
            &json!({ "available": true, "stale": false, "fiveHourPct": 42.5, "sevenDayPct": 15.0 }),
            &Value::Null,
            at - 60_000,
        );
    }
    let hist =
        value(request(&state, "GET", "/api/usage/history?range=1h", false, &[], "").await).await;
    assert_eq!(hist["range"], "1h");
    assert_eq!(hist["samples"].as_array().unwrap().len(), 1);
    assert_eq!(hist["series"][0]["points"][0]["p"].as_f64(), Some(42.5));

    state.write().await.stop();
}

#[test]
fn ntfy_reply_requires_exact_open_session_without_provider_fallback() {
    let snapshot = json!({"sessions":[{"id":"claude:a","sessionId":"a","provider":"claude","isOpen":false},{"id":"claude:b","sessionId":"b","provider":"claude","isOpen":true}]});
    assert!(remote_command_payload(&snapshot, &json!({"sessionId":"a","text":"hola"})).is_none());
    assert!(
        remote_command_payload(&snapshot, &json!({"sessionId":"unknown","text":"hola"})).is_none()
    );
    assert!(remote_command_payload(&snapshot, &json!({"sessionId":"b"})).is_none());
    assert_eq!(
        remote_command_payload(&snapshot, &json!({"sessionId":"b","quickAction":"approve"}))
            .unwrap()["id"],
        "claude:b"
    );
    assert_eq!(
        remote_command_payload(&snapshot, &json!({"sessionId":"claude:b","text":"seguí"})).unwrap()
            ["text"],
        "seguí"
    );
}

#[test]
fn task9_core_uses_runtime_home_for_hooks_and_tunnel() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("src/scripts/local-hook.mjs");
    std::fs::create_dir_all(script.parent().unwrap()).unwrap();
    std::fs::write(&script, "// hook").unwrap();
    let bin = dir.path().join("bin/cloudflared.exe");
    std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
    std::fs::write(&bin, b"bin").unwrap();

    let cfg =
        Config::load_at(dir.path().join("config.json"), dir.path().into(), Some("0")).unwrap();
    let core = Core::new(cfg, false);
    let status = core.hooks.status(dir.path());
    assert_eq!(
        std::path::PathBuf::from(status["hookScriptPath"].as_str().unwrap()),
        script
    );
    assert_eq!(
        core.tunnel.status(&json!({"tunnelEnabled": true}))["binaryInstalled"],
        true
    );
}

#[tokio::test]
async fn task9_handover_retries_bind_every_500ms_until_port_releases() {
    assert_eq!(HANDOVER_RETRY_INTERVAL, Duration::from_millis(500));
    assert_eq!(HANDOVER_RETRY_TIMEOUT, Duration::from_secs(20));

    let old_listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let port = old_listener.local_addr().unwrap().port();
    assert_ne!(port, 19876);

    let holder = tokio::spawn(async move {
        if let Ok((mut sock, _)) = old_listener.accept().await {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut buf = [0u8; 512];
            let _ = sock.read(&mut buf).await;
            let _ = sock
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\n\r\n{\"ok\":true}")
                .await;
        }
        // Tarda más de 350 ms (el sleep viejo) en soltar el puerto: requiere al menos 2 reintentos de 500 ms.
        tokio::time::sleep(Duration::from_millis(650)).await;
        drop(old_listener);
    });

    let rebound = request_handover_and_retry_bind(
        "127.0.0.1",
        port,
        "test-token",
        HANDOVER_RETRY_INTERVAL,
        Duration::from_secs(3),
    )
    .await;
    assert!(rebound.is_some());
    holder.await.unwrap();
    drop(rebound);

    // Si otra instancia nunca suelta el puerto, tras agotar el plazo devuelve None.
    let stubborn = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let stubborn_port = stubborn.local_addr().unwrap().port();
    let failed = request_handover_and_retry_bind(
        "127.0.0.1",
        stubborn_port,
        "test-token",
        Duration::from_millis(100),
        Duration::from_millis(250),
    )
    .await;
    assert!(failed.is_none());
    drop(stubborn);
}

#[tokio::test]
async fn task11_admin_shutdown_requires_loopback_and_bearer_token_saves_position_and_stops_core() {
    let (dir, state) = fixture();
    // Sin token -> 401
    assert_eq!(
        request(&state, "POST", "/api/admin/shutdown", false, &[], "")
            .await
            .status(),
        401
    );
    // Token inválido -> 401
    assert_eq!(
        request(
            &state,
            "POST",
            "/api/admin/shutdown",
            false,
            &[("authorization", "Bearer wrong-token")],
            ""
        )
        .await
        .status(),
        401
    );
    // No loopback con token válido -> 403
    assert_eq!(
        request(
            &state,
            "POST",
            "/api/admin/shutdown",
            true,
            &[("authorization", "Bearer test-token")],
            ""
        )
        .await
        .status(),
        403
    );

    let weak = Arc::downgrade(&state);
    let actions = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let actions_seen = actions.clone();
    let mut rx = state.read().await.shutdown.subscribe();
    assert!(!*rx.borrow());
    state.write().await.on_window_control = Some(Arc::new(move |body| {
        if let Some(action) = body["action"].as_str() {
            actions_seen.lock().unwrap().push(action.to_owned());
        }
        let st = weak.upgrade().unwrap();
        let mut core = st.try_write().expect("lock libre durante shutdown");
        core.config
            .update_config(&json!({"windowPosition":{"x":512,"y":128}}));
        json!({"ok":true})
    }));

    let r = request(
        &state,
        "POST",
        "/api/admin/shutdown",
        false,
        &[("authorization", "Bearer test-token")],
        "",
    )
    .await;
    assert_eq!(r.status(), 200);
    assert_eq!(value(r).await, json!({"ok":true}));
    assert_eq!(*actions.lock().unwrap(), vec!["shutdown".to_owned()]);
    assert!(*rx.borrow_and_update());
    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.path().join("fixture.json")).unwrap())
            .unwrap();
    assert_eq!(saved["windowPosition"], json!({"x":512,"y":128}));
}

// Sin sockets reales ni privilegios: el peer se inyecta en ConnectInfo.
async fn pair_lan(
    state: &AppState,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Value,
    ip: &str,
) -> Response<Body> {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header("host", "192.168.1.2:0")
        .body(Body::from(body.to_string()))
        .unwrap();
    for (key, val) in headers {
        req.headers_mut().insert(
            axum::http::HeaderName::from_bytes(key.as_bytes()).unwrap(),
            val.parse().unwrap(),
        );
    }
    req.extensions_mut().insert(ConnectInfo(
        format!("{ip}:1234").parse::<SocketAddr>().unwrap(),
    ));
    dispatch(state.clone(), req).await
}
async fn pair_new(state: &AppState) -> Value {
    let r = pair_lan(
        state,
        "POST",
        "/api/pair/request",
        &[],
        json!({"device":"Mi celular"}),
        "192.168.1.10",
    )
    .await;
    assert_eq!(r.status(), 200);
    value(r).await
}
#[tokio::test]
async fn task14_pair_lan_only_and_proxy_headers_rejected_even_empty() {
    let (_dir, state) = fixture();
    for key in [
        "cf-connecting-ip",
        "x-forwarded-for",
        "origin",
        "sec-fetch-site",
    ] {
        for path in ["/api/pair/request", "/api/pair/status?id=unknown"] {
            let method = if path.contains("request") {
                "POST"
            } else {
                "GET"
            };
            let r = pair_lan(
                &state,
                method,
                path,
                &[(key, "")],
                json!({"device":"celu"}),
                "192.168.1.10",
            )
            .await;
            assert_eq!(r.status(), 403, "{key}");
        }
    }
    assert_eq!(
        pair_lan(
            &state,
            "POST",
            "/api/pair/request",
            &[],
            json!({"device":"celu"}),
            "8.8.8.8"
        )
        .await
        .status(),
        403
    );
    assert_eq!(
        request(
            &state,
            "POST",
            "/api/pair/request",
            false,
            &[],
            r#"{"device":"Local"}"#
        )
        .await
        .status(),
        403
    );
    let p = pair_new(&state).await;
    assert_eq!(p["id"].as_str().unwrap().len(), 32);
    assert_eq!(p["code"].as_str().unwrap().len(), 6);
    assert!(p["expiresAt"].as_i64().unwrap() > now());
}
#[tokio::test]
async fn task14_pair_approval_requires_token_delivers_current_secrets_once() {
    let (_dir, state) = fixture();
    let p = pair_new(&state).await;
    let path = format!("/api/pair/status?id={}", p["id"].as_str().unwrap());
    assert_eq!(
        value(pair_lan(&state, "GET", &path, &[], Value::Null, "192.168.1.10").await).await,
        json!({"state":"pending"})
    );
    assert_eq!(
        value(pair_lan(&state, "GET", &path, &[], Value::Null, "192.168.1.11").await).await
            ["state"],
        "expired"
    );
    assert_eq!(
        request(
            &state,
            "POST",
            "/api/pair/approve",
            false,
            &[],
            json!({"id":p["id"]}).to_string()
        )
        .await
        .status(),
        401
    );
    let token = state.read().await.local_ui_token.clone();
    assert_eq!(
        request(
            &state,
            "POST",
            "/api/pair/approve",
            false,
            &[("x-auth-token", &token)],
            json!({"id":p["id"]}).to_string()
        )
        .await
        .status(),
        200
    );
    state.write().await.config.value["remoteAuthToken"] = json!("rotated-token");
    for _ in 0..2 {
        let r = pair_lan(&state, "GET", &path, &[], Value::Null, "192.168.1.10").await;
        assert_eq!(r.headers()["cache-control"], "no-store");
        let result = value(r).await;
        assert_eq!(result["state"], "approved");
        assert_eq!(result["token"], "rotated-token");
        assert_eq!(result["ntfyTopic"], "test-topic");
        assert!(result["lanBase"].is_string() && result["tunnelBase"].is_string());
    }
    assert_eq!(
        value(pair_lan(&state, "GET", &path, &[], Value::Null, "192.168.1.11").await).await,
        json!({"state":"expired"})
    );
    state.write().await.pair_requests[0].expires_at = now();
    assert_eq!(
        value(pair_lan(&state, "GET", &path, &[], Value::Null, "192.168.1.10").await).await,
        json!({"state":"expired"})
    );
    assert!(state.read().await.pair_requests.is_empty());
}
#[tokio::test]
async fn task14_pair_rejection_and_expiration() {
    let (_dir, state) = fixture();
    let p = pair_new(&state).await;
    assert_eq!(
        request(
            &state,
            "POST",
            "/api/pair/reject",
            false,
            &[("x-auth-token", "test-token")],
            json!({"id":p["id"]}).to_string()
        )
        .await
        .status(),
        200
    );
    let path = format!("/api/pair/status?id={}", p["id"].as_str().unwrap());
    assert_eq!(
        value(pair_lan(&state, "GET", &path, &[], Value::Null, "192.168.1.10").await).await,
        json!({"state":"rejected"})
    );
    state.write().await.pair_requests[0].expires_at = now();
    assert_eq!(
        request(
            &state,
            "POST",
            "/api/pair/approve",
            false,
            &[("x-auth-token", "test-token")],
            json!({"id":p["id"]}).to_string()
        )
        .await
        .status(),
        404
    );
    assert_eq!(
        value(pair_lan(&state, "GET", &path, &[], Value::Null, "192.168.1.10").await).await
            ["state"],
        "expired"
    );
}
#[tokio::test]
async fn task14_pair_limits_drop_oldest_and_reset_rate_window() {
    let (_dir, state) = fixture();
    let first = pair_new(&state).await;
    for _ in 0..4 {
        assert_eq!(
            pair_lan(
                &state,
                "POST",
                "/api/pair/request",
                &[],
                json!({"device":"celu"}),
                "192.168.1.10"
            )
            .await
            .status(),
            429
        );
    }
    let path = format!("/api/pair/status?id={}", first["id"].as_str().unwrap());
    assert_eq!(
        value(pair_lan(&state, "GET", &path, &[], Value::Null, "192.168.1.10").await).await
            ["state"],
        "pending"
    );
    assert_eq!(
        pair_lan(
            &state,
            "POST",
            "/api/pair/request",
            &[],
            json!({"device":"celu"}),
            "192.168.1.10"
        )
        .await
        .status(),
        429
    );
    assert_eq!(
        pair_lan(
            &state,
            "POST",
            "/api/pair/request",
            &[],
            json!({"device":"otro"}),
            "192.168.1.11"
        )
        .await
        .status(),
        200
    );
    state.write().await.pair_requests[0].expires_at = now();
    state
        .write()
        .await
        .pair_limits
        .get_mut("192.168.1.10")
        .unwrap()
        .1 = now() - 600_000;
    pair_new(&state).await;
}
#[tokio::test]
async fn task14_pair_ids_private_and_notification_sanitized() {
    let (_dir, state) = fixture();
    let alerts = Arc::new(std::sync::Mutex::new(Vec::new()));
    let captured = alerts.clone();
    state.write().await.on_alert = Some(Arc::new(move |a, _| {
        captured.lock().unwrap().push(a.clone())
    }));
    let p = value(
        pair_lan(
            &state,
            "POST",
            "/api/pair/request",
            &[],
            json!({"device":format!("<>&\n{}", "á".repeat(50))}),
            "192.168.1.10",
        )
        .await,
    )
    .await;
    let id = p["id"].as_str().unwrap();
    let token = state.read().await.local_ui_token.clone();
    assert_eq!(
        request(&state, "GET", "/api/pair/pending", false, &[], "")
            .await
            .status(),
        401
    );
    let pending = value(
        request(
            &state,
            "GET",
            "/api/pair/pending",
            false,
            &[("x-auth-token", &token)],
            "",
        )
        .await,
    )
    .await;
    assert_eq!(pending["pairRequests"][0]["id"], id);
    assert_eq!(
        pending["pairRequests"][0]["device"]
            .as_str()
            .unwrap()
            .chars()
            .count(),
        40
    );
    assert!(!alerts.lock().unwrap()[0].to_string().contains(id));
    assert_eq!(
        alerts.lock().unwrap()[0]["title"],
        format!("Un celular pide vincularse: {}", "á".repeat(40))
    );
    for path in ["/api/state", "/api/widget/compact"] {
        let r = request(&state, "GET", path, false, &[], "").await;
        assert!(!value(r).await.to_string().contains(id));
    }
    let r = request(&state, "GET", "/api/stream", false, &[], "").await;
    use axum::body::HttpBody;
    let mut body = r.into_body();
    let initial = futures_util::future::poll_fn(|cx| std::pin::Pin::new(&mut body).poll_frame(cx))
        .await
        .unwrap()
        .unwrap()
        .into_data()
        .unwrap();
    assert!(!String::from_utf8_lossy(&initial).contains(id));
}
#[tokio::test]
async fn task14_apk_public_lan_and_loopback_but_tunnel_requires_token() {
    let (dir, state) = fixture();
    std::fs::create_dir_all(dir.path().join("apk")).unwrap();
    std::fs::write(dir.path().join("apk/ai-pulse.apk"), b"fixture-apk").unwrap();
    assert_eq!(
        pair_lan(&state, "GET", "/api/apk", &[], Value::Null, "192.168.1.10")
            .await
            .status(),
        200
    );
    assert_eq!(
        request(&state, "GET", "/api/apk", false, &[], "")
            .await
            .status(),
        200
    );
    for key in ["cf-connecting-ip", "x-forwarded-for"] {
        assert_eq!(
            request(&state, "GET", "/api/apk", false, &[(key, "")], "")
                .await
                .status(),
            401
        );
        assert_eq!(
            request(&state, "GET", "/api/apk", false, &[(key, "1.1.1.1")], "")
                .await
                .status(),
            401
        );
        assert_eq!(
            request(
                &state,
                "GET",
                "/api/apk",
                false,
                &[(key, "1.1.1.1"), ("x-auth-token", "test-token")],
                ""
            )
            .await
            .status(),
            200
        );
    }
    assert_eq!(
        request(
            &state,
            "POST",
            "/api/apk/open",
            false,
            &[("x-auth-token", "test-token")],
            "{}"
        )
        .await
        .status(),
        404
    );
}

#[tokio::test]
async fn task14_expired_pending_or_approved_requests_never_release_secrets() {
    let (_dir, state) = fixture();
    for approved in [false, true] {
        let p = pair_new(&state).await;
        let id = p["id"].as_str().unwrap();
        {
            let mut c = state.write().await;
            let r = c.pair_requests.iter_mut().find(|r| r.id == id).unwrap();
            if approved {
                r.state = "approved";
            }
            r.expires_at = now();
        }
        let path = format!("/api/pair/status?id={id}");
        let r = pair_lan(&state, "GET", &path, &[], Value::Null, "192.168.1.10").await;
        assert_eq!(value(r).await, json!({"state":"expired"}));
    }
}

#[tokio::test]
async fn task15_apk_elevated_serves_only_from_exe_dir_and_removes_public_fallback() {
    let (dir, state) = fixture();
    let install_dir = dir.path().join("program-files-install");
    std::fs::create_dir_all(dir.path().join("src/public")).unwrap();
    std::fs::write(dir.path().join("src/public/ai-pulse.apk"), b"legacy-public").unwrap();
    // Sin apk/ai-pulse.apk: src/public/ai-pulse.apk jamás se sirve.
    assert_eq!(
        request(&state, "GET", "/api/apk", false, &[], "")
            .await
            .status(),
        404
    );

    // En modo no elevado sirve config.home/apk/ai-pulse.apk.
    std::fs::create_dir_all(dir.path().join("apk")).unwrap();
    std::fs::write(dir.path().join("apk/ai-pulse.apk"), b"repo-apk").unwrap();
    let r = request(&state, "GET", "/api/apk", false, &[], "").await;
    assert_eq!(r.status(), 200);
    assert_eq!(
        to_bytes(r.into_body(), usize::MAX).await.unwrap().as_ref(),
        b"repo-apk"
    );

    // En modo elevado ignora el repo y sólo sirve <exe_dir>/apk/ai-pulse.apk.
    {
        let mut c = state.write().await;
        c.elevated = true;
        c.exe_dir = Some(install_dir.clone());
    }
    assert_eq!(
        request(&state, "GET", "/api/apk", false, &[], "")
            .await
            .status(),
        404
    );
    std::fs::create_dir_all(install_dir.join("apk")).unwrap();
    std::fs::write(install_dir.join("apk/ai-pulse.apk"), b"installed-apk").unwrap();
    let r = request(&state, "GET", "/api/apk", false, &[], "").await;
    assert_eq!(r.status(), 200);
    assert_eq!(
        to_bytes(r.into_body(), usize::MAX).await.unwrap().as_ref(),
        b"installed-apk"
    );
}

#[tokio::test]
async fn task15_apk_refuses_reparse_points_final_path_mismatch_size_cap_and_rate_limits() {
    let (dir, state) = fixture();
    let apk_dir = dir.path().join("apk");
    std::fs::create_dir_all(&apk_dir).unwrap();
    let apk_file = apk_dir.join("ai-pulse.apk");
    std::fs::write(&apk_file, b"1234567890").unwrap();

    // Tope de tamaño (p. ej. 5 bytes en helper y 50 MB en el endpoint).
    assert!(read_apk_file_with_limit(&apk_file, 10).is_some());
    assert!(read_apk_file_with_limit(&apk_file, 5).is_none());

    // Verificación de ruta final (GetFinalPathNameByHandleW vs ruta esperada).
    let file = std::fs::File::open(&apk_file).unwrap();
    assert!(verify_open_apk_file(&file, &apk_file, 100).is_some());
    assert!(verify_open_apk_file(&file, &dir.path().join("otro/ai-pulse.apk"), 100).is_none());
    drop(file);

    // Junction NTFS (no requiere elevación en Windows) en un componente de la ruta -> rechazado.
    #[cfg(windows)]
    {
        let real_target = dir.path().join("real-target");
        std::fs::create_dir_all(&real_target).unwrap();
        std::fs::write(real_target.join("ai-pulse.apk"), b"secret-config").unwrap();
        let junction_parent = dir.path().join("with-junction");
        std::fs::create_dir_all(&junction_parent).unwrap();
        let junction_apk_dir = junction_parent.join("apk");
        let status = std::process::Command::new("cmd.exe")
            .args(["/c", "mklink", "/J"])
            .arg(&junction_apk_dir)
            .arg(&real_target)
            .output()
            .unwrap();
        assert!(status.status.success());
        let linked_apk = junction_apk_dir.join("ai-pulse.apk");
        assert!(linked_apk.exists());
        assert!(check_path_no_reparse(&linked_apk).is_none());
        assert!(read_apk_file_with_limit(&linked_apk, 1024).is_none());
        // Incluso si se abriera el archivo saltando el chequeo previo, GetFinalPathNameByHandleW
        // devuelve real-target\ai-pulse.apk y no coincide con with-junction\apk\ai-pulse.apk.
        let opened_via_junction = std::fs::File::open(&linked_apk).unwrap();
        assert!(verify_open_apk_file(&opened_via_junction, &linked_apk, 1024).is_none());
    }

    // Rate limit de /api/apk por IP: 20 cada 10 minutos.
    for _ in 0..20 {
        assert_eq!(
            pair_lan(&state, "GET", "/api/apk", &[], Value::Null, "192.168.1.40")
                .await
                .status(),
            200
        );
    }
    assert_eq!(
        pair_lan(&state, "GET", "/api/apk", &[], Value::Null, "192.168.1.40")
            .await
            .status(),
        429
    );
    assert_eq!(
        pair_lan(&state, "GET", "/api/apk", &[], Value::Null, "192.168.1.41")
            .await
            .status(),
        200
    );
    state
        .write()
        .await
        .apk_limits
        .get_mut("192.168.1.40")
        .unwrap()
        .1 = now() - 600_001;
    assert_eq!(
        pair_lan(&state, "GET", "/api/apk", &[], Value::Null, "192.168.1.40")
            .await
            .status(),
        200
    );
}

#[tokio::test]
async fn task15_pair_rejects_loopback_own_pc_ips_and_invalid_host_headers() {
    let (_dir, state) = fixture();
    state.write().await.remote.set_addresses(vec![
        json!({"interface":"Wi-Fi","address":"192.168.1.50"}),
        json!({"interface":"Ethernet","address":"10.0.0.8"}),
    ]);

    // Loopback y las propias IPs de la PC rechazadas tanto en request como en status.
    for own_ip in [
        "127.0.0.1",
        "::1",
        "::ffff:127.0.0.1",
        "192.168.1.50",
        "::ffff:192.168.1.50",
        "10.0.0.8",
    ] {
        for (method, path) in [
            ("POST", "/api/pair/request"),
            ("GET", "/api/pair/status?id=0123456789abcdef0123456789abcdef"),
        ] {
            let addr = if own_ip.contains(':') && !own_ip.starts_with('[') {
                format!("[{own_ip}]:1234")
            } else {
                format!("{own_ip}:1234")
            };
            let req = Request::builder()
                .method(method)
                .uri(path)
                .header("host", "192.168.1.50:0")
                .body(Body::from(r#"{"device":"PC local"}"#))
                .unwrap();
            let mut req = req;
            req.extensions_mut()
                .insert(ConnectInfo(addr.parse::<SocketAddr>().unwrap()));
            assert_eq!(
                dispatch(state.clone(), req).await.status(),
                403,
                "own_ip={own_ip} {method} {path}"
            );
        }
    }

    // Host header debe ser una IP privada/loopback con el puerto del servidor.
    for bad_host in [
        "",
        "evil.example:0",
        "localhost:0",
        "192.168.1.2",
        "192.168.1.2:9999",
        "8.8.8.8:0",
    ] {
        let r = pair_lan(
            &state,
            "POST",
            "/api/pair/request",
            &[("host", bad_host)],
            json!({"device":"Pixel"}),
            "192.168.1.10",
        )
        .await;
        assert_eq!(r.status(), 403, "bad_host={bad_host}");
    }

    // Otro dispositivo en la LAN con Host privado:puerto válido sí puede vincularse.
    let r = pair_lan(
        &state,
        "POST",
        "/api/pair/request",
        &[("host", "192.168.1.50:0")],
        json!({"device":"Pixel"}),
        "192.168.1.10",
    )
    .await;
    assert_eq!(r.status(), 200);
}

#[tokio::test]
async fn task15_pair_verification_code_and_device_name_ip_parentheses_stripping() {
    let (_dir, state) = fixture();
    let r = pair_lan(
        &state,
        "POST",
        "/api/pair/request",
        &[],
        json!({"device":"Pixel 8 (192.168.1.99:19876) [fe80::1]"}),
        "192.168.1.25",
    )
    .await;
    assert_eq!(r.status(), 200);
    let created = value(r).await;
    let code = created["code"].as_str().unwrap();
    assert_eq!(code.len(), 6);
    assert!(code.chars().all(|c| c.is_ascii_digit()));

    let token = state.read().await.local_ui_token.clone();
    let pending = value(
        request(
            &state,
            "GET",
            "/api/pair/pending",
            false,
            &[("x-auth-token", &token)],
            "",
        )
        .await,
    )
    .await;
    let item = &pending["pairRequests"][0];
    assert_eq!(item["code"], code);
    assert_eq!(item["ip"], "192.168.1.25");
    assert_eq!(item["device"], "Pixel 8");
    assert_eq!(sanitize_pair_device("(192.168.1.1)"), "Celular");
}

#[tokio::test]
async fn task15_pair_queue_one_pending_per_ip_never_evicts_and_429_when_full() {
    let (_dir, state) = fixture();
    let p1 = value(
        pair_lan(
            &state,
            "POST",
            "/api/pair/request",
            &[],
            json!({"device":"Uno"}),
            "192.168.1.10",
        )
        .await,
    )
    .await;
    // Mismo IP con solicitud pendiente -> 429 sin desalojar la original.
    assert_eq!(
        pair_lan(
            &state,
            "POST",
            "/api/pair/request",
            &[],
            json!({"device":"Uno bis"}),
            "192.168.1.10",
        )
        .await
        .status(),
        429
    );
    let p2 = value(
        pair_lan(
            &state,
            "POST",
            "/api/pair/request",
            &[],
            json!({"device":"Dos"}),
            "192.168.1.11",
        )
        .await,
    )
    .await;
    let p3 = value(
        pair_lan(
            &state,
            "POST",
            "/api/pair/request",
            &[],
            json!({"device":"Tres"}),
            "192.168.1.12",
        )
        .await,
    )
    .await;
    // Cola llena (3 solicitudes) -> 429 para un cuarto IP y ninguna de las 3 se desaloja.
    assert_eq!(
        pair_lan(
            &state,
            "POST",
            "/api/pair/request",
            &[],
            json!({"device":"Cuatro"}),
            "192.168.1.13",
        )
        .await
        .status(),
        429
    );
    for (ip, p) in [
        ("192.168.1.10", &p1),
        ("192.168.1.11", &p2),
        ("192.168.1.12", &p3),
    ] {
        let path = format!("/api/pair/status?id={}", p["id"].as_str().unwrap());
        assert_eq!(
            value(pair_lan(&state, "GET", &path, &[], Value::Null, ip).await).await["state"],
            "pending"
        );
    }
}

#[tokio::test]
async fn task15_cookie_parsing_uses_only_first_occurrence_per_cookie_name() {
    let (_dir, state) = fixture();
    let ui = state.read().await.local_ui_token.clone();
    // Si la primera aparición de un mismo nombre de cookie es inválida, la segunda se ignora.
    for cookie in [
        format!("ai_pulse_ui_v2=wrong; ai_pulse_ui_v2={ui}"),
        "ai_pulse_remote_v2=wrong; ai_pulse_remote_v2=test-token".into(),
        "ai_pulse_token=wrong; ai_pulse_token=test-token".into(),
    ] {
        assert_eq!(
            request(
                &state,
                "POST",
                "/api/sessions/ack",
                false,
                &[("cookie", &cookie)],
                "{}"
            )
            .await
            .status(),
            401,
            "{cookie}"
        );
    }
    // Primera aparición válida sigue funcionando aunque haya una segunda detrás.
    for cookie in [
        format!("ai_pulse_ui_v2={ui}; ai_pulse_ui_v2=wrong"),
        "ai_pulse_remote_v2=test-token; ai_pulse_remote_v2=wrong".into(),
    ] {
        assert_eq!(
            request(
                &state,
                "POST",
                "/api/sessions/ack",
                false,
                &[("cookie", &cookie)],
                "{}"
            )
            .await
            .status(),
            200,
            "{cookie}"
        );
    }
}

#[test]
fn task15_installer_manifest_android_and_frontend_invariants() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap();

    // Item 8: instalar-widget.ps1 copia <repo>\apk\ai-pulse.apk a <installDir>\apk\ai-pulse.apk después de copiar el exe.
    // Desde 6ac5e61 la copia se hace desde el handle bloqueado del apk, no con Copy-Item.
    let ps1 = std::fs::read_to_string(root.join("scripts/instalar-widget.ps1")).unwrap();
    let copy_exe_pos = ps1.find("Copy-Item $rel $exe -Force").unwrap();
    let copy_apk_pos = ps1
        .find("[IO.File]::Create((Join-Path $installApkDir 'ai-pulse.apk'))")
        .unwrap();
    let start_pos = ps1.find("Start-Process $exe").unwrap();
    assert!(copy_exe_pos < copy_apk_pos && copy_apk_pos < start_pos);

    // Item 7: AndroidManifest.xml tiene allowBackup="false", ConfigStore resetea authRequired en 2xx,
    // MainActivity muestra el código de 6 dígitos y tolera errores en pollPairing.
    let manifest = std::fs::read_to_string(root.join("android/AndroidManifest.xml")).unwrap();
    assert!(manifest.contains(r#"android:allowBackup="false""#));
    assert!(!manifest.contains(r#"android:allowBackup="true""#));

    let config_store = std::fs::read_to_string(
        root.join("android/src/com/knupson/aipulse/ConfigStore.java"),
    )
    .unwrap();
    assert_eq!(config_store.matches("authRequired = false;").count(), 3);

    let main_activity = std::fs::read_to_string(
        root.join("android/src/com/knupson/aipulse/MainActivity.java"),
    )
    .unwrap();
    assert!(main_activity.contains(r#"statusBadge.setText("Código: " + code + " — aprobá en la PC si coincide");"#));
    assert!(main_activity.contains("ConfigStore.getAuthToken(this).isEmpty() || ConfigStore.needsPairing()"));

    // Item 6: app.js actualiza tarjetas por id, muestra el código, deshabilita Aceptar por 2 s y limita autoexpansión a 60 s.
    let app_js = std::fs::read_to_string(root.join("src/public/app.js")).unwrap();
    assert!(app_js.contains("📱 ${device} pide vincularse — código "));
    assert!(app_js.contains("now - lastPairExpandAt >= 60000"));
    assert!(app_js.contains("card.dataset.pairId = id"));
}
