use super::*;
#[test]
fn matches_javascript_reports_with_tempfile_fixture() {
    let d = tempfile::tempdir().unwrap();
    let f = d.path().join("reports.json");
    std::fs::write(&f, include_str!("reference.json")).unwrap();
    let cases: Value = serde_json::from_slice(&std::fs::read(f).unwrap()).unwrap();
    let manager = RemoteManager::default();
    for (i, case) in cases.as_array().unwrap().iter().enumerate() {
        assert_eq!(
            manager.ingest_at(&case["payload"], "http", case["time"].as_i64().unwrap()),
            case["expected"],
            "caso {i}"
        );
    }
}
#[test]
fn ttl_capacity_sort_and_remove() {
    let mut m = RemoteManager::default();
    for n in 0..201 {
        m.ingest_at(
            &json!({"sessionId":n.to_string(),"updatedAt":n}),
            "ssh",
            1000 + n,
        );
    }
    assert_eq!(m.sessions_at(2000).len(), 200);
    assert!(!m.sessions_at(2000).iter().any(|s| s["sessionId"] == "0"));
    assert_eq!(m.sessions_at(2000)[0]["sessionId"], "200");
    m.remove(&json!("remote:remoto:claude:200"));
    assert_eq!(m.sessions_at(2000).len(), 199);
    assert_eq!(m.sessions_at(301199).len(), 1);
    assert!(m.sessions_at(301200).is_empty());
}
#[test]
fn hmac_window_replay_case_and_outbound_filter() {
    let cfg = json!({"remoteAuthToken":"fixture-key"});
    let time = 1800000000000;
    let mut cmd = json!({"type":"remote_reply","sessionId":"claude:á","text":"sí | hola","quickAction":"","ts":time});
    let mut mac = Hmac::<Sha256>::new_from_slice(b"fixture-key").unwrap();
    mac.update(canonical(&cmd).as_bytes());
    let signature = hex::encode(mac.finalize().into_bytes());
    // Firma independiente calculada con crypto.createHmac de Node.
    assert_eq!(
        signature,
        "67ca4956d1a4114825b2c96b98ec3fae296646edc6b89c0b4a6314c10bbc220b"
    );
    assert_eq!(
        canonical(&cmd),
        "v1|remote_reply|Y2xhdWRlOsOh|c8OtIHwgaG9sYQ==||1800000000000"
    );
    cmd["sig"] = json!(signature.to_uppercase());
    let mut i = Inner::default();
    assert!(verify(&mut i, &cfg, &cmd, time));
    assert!(!verify(&mut i, &cfg, &cmd, time));
    assert!(!verify(&mut Inner::default(), &cfg, &cmd, time + 120001));
    let mut bad = cmd.clone();
    bad["text"] = json!("alterado");
    assert!(!verify(&mut Inner::default(), &cfg, &bad, time));
    let evt = json!({"event":"message","title":"AI Pulse 4G Listo","message":"{}"});
    process_ntfy(&mut i, &cfg, &evt, time);
    assert!(i.sessions.is_empty());
    process_ntfy(
        &mut i,
        &cfg,
        &json!({"event":"message","message":cmd.to_string()}),
        time,
    );
    assert!(i.commands.is_empty());
    process_ntfy(
        &mut i,
        &cfg,
        &json!({"event":"message","title":"remoto","message":"respuesta"}),
        time,
    );
    assert_eq!(i.sessions.len(), 1);
}
#[test]
fn ssh_paths_network_priority_and_push_privacy() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("key");
    std::fs::write(&file, "fixture").unwrap();
    assert_eq!(resolve_ssh_key(&json!("~/key"), dir.path()).unwrap(), file);
    assert!(resolve_ssh_key(&json!("-oProxyCommand=x"), dir.path()).is_err());
    assert!(resolve_ssh_key(&json!("bad\npath"), dir.path()).is_err());
    assert_eq!(
        resolve_ssh_key(&json!(dir.path()), dir.path()).unwrap_err(),
        "La ruta de la clave SSH no es un archivo"
    );
    let ips = prioritize_addresses(vec![
        json!({"interface":"vEthernet","address":"192.168.1.2"}),
        json!({"interface":"LAN","address":"10.0.0.1"}),
        json!({"interface":"LAN","address":"192.168.1.3"}),
        json!({"interface":"LAN","address":"169.254.1.1"}),
    ]);
    assert_eq!(ips.len(), 3);
    assert_eq!(ips[0]["address"], "192.168.1.3");
    let cfg = json!({"ntfyTopic":"test-topic","remoteAuthToken":"secret"});
    let a = json!({"provider":"claude","alertType":"waiting_approval","title":"private","message":"private","projectName":"private"});
    let (_, headers, body) = outbound_push(&cfg, &a, "").unwrap();
    assert_eq!(body, "Permiso");
    assert!(!format!("{headers:?}").contains("private"));
    assert!(!format!("{headers:?}").contains("secret"));
    let m = RemoteManager::default();
    let snippets = m.snippets(&json!({"ntfyTopic":"bad'$topic","port":19877}));
    assert_eq!(snippets["topic"], "TU_TOPICO_NTFY");
    assert!(snippets["bashRelayDaemon"]
        .as_str()
        .unwrap()
        .contains("https://ntfy.sh/TU_TOPICO_NTFY"));
}

#[test]
fn ssh_backoff_and_success_replace_only_this_hosts_ssh_sessions() {
    let mut inner = Inner::default();
    let host = json!({"target":"user@server","label":"servidor"});
    for (index, delay) in [20000, 60000, 180000, 300000, 300000].iter().enumerate() {
        apply_ssh_result(
            &mut inner,
            &host,
            "user@server".into(),
            Err("línea vieja\n error final \n".into()),
            1000,
        );
        assert_eq!(inner.backoff["user@server"].failures, index as u32 + 1);
        assert_eq!(inner.backoff["user@server"].next, 1000 + delay);
        assert_eq!(inner.updates.last().unwrap().1["lastError"], "error final");
    }
    ingest(
        &mut inner,
        &json!({"host":"servidor","sessionId":"old"}),
        "ssh",
        1000,
    );
    ingest(
        &mut inner,
        &json!({"host":"servidor","sessionId":"relay"}),
        "ntfy",
        1000,
    );
    ingest(
        &mut inner,
        &json!({"host":"other","sessionId":"other"}),
        "ssh",
        1000,
    );
    let stdout="banner\n{bad\n{\"provider\":\"agy\",\"sessionId\":\"new\",\"state\":\"running\",\"tokens\":{\"input\":12}}\n";
    apply_ssh_result(
        &mut inner,
        &host,
        "user@server".into(),
        Ok(stdout.into()),
        2000,
    );
    assert_eq!(inner.backoff["user@server"].failures, 0);
    assert_eq!(inner.backoff["user@server"].next, 22000);
    assert_eq!(inner.sessions.len(), 3);
    assert!(!inner.sessions.iter().any(|s| s["sessionId"] == "old"));
    let session = inner
        .sessions
        .iter()
        .find(|s| s["sessionId"] == "new")
        .unwrap();
    assert_eq!(session["providerLabel"], "AGY Remoto (servidor)");
    assert_eq!(session["workspace"], "ssh://user@server");
    assert_eq!(inner.updates.last().unwrap().1["nextRetryAt"], Value::Null);
}
#[tokio::test]
async fn sandbox_never_starts_ntfy_ssh_tunnel_or_input_scripts() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = json!({"ntfyTopic":"test-topic","ntfyEnabled":true,"tunnelEnabled":true,"port":19877,"sshHosts":[{"target":"user@server","enabled":true}]});
    let mut remote = RemoteManager::default();
    remote.configure(&cfg);
    remote.start();
    remote.poll_ssh(true);
    remote.send_alert(&json!({"provider":"claude"}), "https://example.test");
    assert!(remote.ntfy.is_none() && remote.ssh.is_none() && remote.polls.is_empty());
    assert!(!remote.ntfy_connected());
    assert!(remote.take_updates().is_empty());
    let mut tunnel = crate::services::tunnel_manager::TunnelManager::new(dir.path());
    assert_eq!(tunnel.start(&cfg)["status"], "stopped");
    assert!(!dir.path().join("bin").exists());
    let payload =
        json!({"id":"agy:example","provider":"agy","text":"sí, seguí","quickAction":"approve"});
    assert_eq!(
        crate::services::remote_responder::RemoteResponder
            .reply(&payload)
            .await["ok"],
        false
    );
    assert_eq!(
        crate::services::window_focuser::WindowFocuser
            .focus(&payload)
            .await["ok"],
        false
    );
    let script = crate::services::window_focuser::script(
        include_str!("../../services/scripts/reply.ps1"),
        &payload,
        true,
    );
    assert!(script.contains("$lockPath = ''"));
    let hooks = crate::services::hooks_manager::HooksManager::new(dir.path());
    assert_eq!(
        hooks.paths_for_test().0,
        crate::paths::data_dir().join("sandbox/claude-settings.json")
    );
}

#[tokio::test]
async fn local_addresses_cache_empty_results_run_outside_lock_and_use_native_ffi() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let manager = RemoteManager::default();
    let calls = Arc::new(AtomicUsize::new(0));
    for offset in [0, 1000, 30000, 59999] {
        let calls_ref = calls.clone();
        let inner_ref = manager.inner.clone();
        let list = manager.addresses_with(100_000 + offset, move || {
            assert!(
                inner_ref.try_lock().is_some(),
                "la consulta de IPs no debe mantener el lock tomado"
            );
            calls_ref.fetch_add(1, Ordering::SeqCst);
            vec![]
        });
        assert!(list.is_empty());
    }
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "lista vacía debe cachearse 60s sin repetir en cada refresh"
    );

    // Al vencer los 60 s con runtime de Tokio, refresca en segundo plano con spawn_blocking.
    let (tx, rx) = tokio::sync::oneshot::channel();
    let inner_ref = manager.inner.clone();
    let cached = manager.addresses_with(160_001, move || {
        assert!(inner_ref.try_lock().is_some());
        let res = vec![json!({"interface": "Ethernet", "address": "192.168.1.50"})];
        let _ = tx.send(());
        res
    });
    assert!(cached.is_empty());
    tokio::time::timeout(Duration::from_secs(2), rx)
        .await
        .unwrap()
        .unwrap();
    // Esperar a que termine de guardar en inner
    for _ in 0..20 {
        if !manager.inner.lock().addresses_inflight {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let updated = manager.addresses_with(160_002, || panic!("debe usar caché de 60s"));
    assert_eq!(updated.len(), 1);
    assert_eq!(updated[0]["address"], "192.168.1.50");

    // FFI nativo (GetAdaptersAddresses): sin powershell, sin loopback ni link-local.
    let native = system_addresses();
    for entry in &native {
        let ip = entry["address"].as_str().unwrap_or("");
        assert!(!ip.starts_with("127."));
        assert!(!ip.starts_with("169.254."));
        assert!(entry["priority"].is_number());
    }
}
#[test]
fn task13_unverified_push_stays_marked_with_private_text_disabled() {
    let cfg = serde_json::json!({"ntfyTopic":"fixture-topic","ntfyEnabled":true});
    for include in [false, true] {
        let mut cfg = cfg.clone();
        cfg["ntfyIncludeText"] = serde_json::json!(include);
        let alert = serde_json::json!({"alertType":"waiting_approval","unverifiedHook":true,"message":"Permiso"});
        let (_, headers, body) = super::outbound_push(&cfg, &alert, "").unwrap();
        assert!(headers
            .iter()
            .any(|(k, v)| *k == "Title" && v.contains("no verificado")));
        assert!(body.contains("no verificado"));
    }
}
