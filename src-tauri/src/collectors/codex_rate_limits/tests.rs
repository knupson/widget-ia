use super::*;
use std::{
    fs,
    io::{BufRead, Write},
    path::Path,
};

// Se ejecuta en otro proceso del binario de tests; jamás invoca al Codex instalado.
#[test]
fn servidor_simulado() {
    let Some(path) = std::env::var_os("AIPULSE_CODEX_TEST_FIXTURE") else {
        return;
    };
    let scenario: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let log = PathBuf::from(path).with_extension("jsonl");
    let mut log = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(log)
        .unwrap();
    writeln!(log, "{{\"started\":{}}}", std::process::id()).unwrap();
    log.flush().unwrap();
    let mode = scenario["mode"].as_str().unwrap();
    let mut reads = 0;
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { return };
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        writeln!(log, "{v}").unwrap();
        log.flush().unwrap();
        let method = v["method"].as_str().unwrap_or("");
        if mode == "timeout" {
            continue;
        }
        if mode == "exit" {
            return;
        }
        if method == "initialized" {
            continue;
        }
        if method == "initialize" {
            println!("ruido no JSON");
            println!("null");
            println!("{{\"id\":999,\"result\":{{}}}}");
            println!("{}", json!({"id":v["id"],"result":{}}));
        } else if method == "account/rateLimits/read" {
            reads += 1;
            match mode {
                "error" => println!("{}", json!({"id":v["id"],"error":{"message":"sin cuota"}})),
                "invalid" => println!("{}", json!({"id":v["id"],"result":{"rateLimits":42}})),
                "missing" => println!("{}", json!({"id":v["id"],"result":{}})),
                "legacy" => println!(
                    "{}",
                    json!({"id":v["id"],"result":{"rateLimits":{"primary":{"usedPercent":reads}}}})
                ),
                _ => {
                    println!(
                        "{}",
                        json!({"id":v["id"],"result":{"rateLimits":{"primary":{"usedPercent":99}},"rateLimitsByLimitId":{"codex":{"primary":{"usedPercent":reads}}}}})
                    );
                    if reads <= 2 {
                        println!(
                            "{}",
                            json!({"method":if reads == 1 {"account/rateLimitsUpdated"} else {"account/rateLimits/updated"}})
                        );
                    }
                }
            }
        }
        std::io::stdout().flush().unwrap();
    }
}
fn fixture(mode: &str) -> (tempfile::TempDir, Launch, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("scenario.json");
    fs::write(&path, json!({"mode":mode}).to_string()).unwrap();
    // El argumento extra se ignora por el harness; el helper recibe la ruta por entorno.
    let launch = Launch {
        program: std::env::current_exe().unwrap().into_os_string(),
        args: vec![
            "--exact".into(),
            "collectors::codex_rate_limits::tests::servidor_simulado".into(),
            "--nocapture".into(),
        ],
        fixture: Some(path.clone()),
    };
    (dir, launch, path)
}
fn spawn_mock(launch: &Launch, path: &Path) -> Child {
    launch
        .command()
        .env("AIPULSE_CODEX_TEST_FIXTURE", path)
        .spawn()
        .unwrap()
        .into()
}
#[test]
fn resolucion_windows_ejecutable_npm_y_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a");
    let b = dir.path().join("b");
    fs::create_dir_all(a.join("node_modules/@openai/codex/bin")).unwrap();
    fs::create_dir_all(&b).unwrap();
    assert_eq!(
        windows_launch(vec![a.clone(), b.clone()], "runtime.exe".into()),
        Launch::new("cmd.exe", &["/d", "/s", "/c", "codex", "app-server"])
    );
    fs::write(b.join("codex.exe"), "").unwrap();
    assert_eq!(
        windows_launch(vec![a.clone(), b.clone()], "runtime.exe".into()),
        Launch::new(b.join("codex.exe").into_os_string(), &["app-server"])
    );
    let js = a.join("node_modules/@openai/codex/bin/codex.js");
    fs::write(&js, "").unwrap();
    assert_eq!(
        windows_launch(vec![a.clone(), b.clone()], "runtime.exe".into()),
        Launch {
            program: "runtime.exe".into(),
            args: vec![js.into_os_string(), "app-server".into()],
            fixture: None
        }
    );
    fs::write(a.join("codex.exe"), "").unwrap();
    assert_eq!(
        windows_launch(vec![a.clone(), b], "runtime.exe".into()),
        Launch::new(a.join("codex.exe").into_os_string(), &["app-server"])
    );
}
#[test]
fn tiempos_backoff_y_seleccion_de_limites() {
    assert_eq!(REQUEST_TIMEOUT, Duration::from_millis(8000));
    assert_eq!(POLL_INTERVAL, Duration::from_secs(60));
    assert_eq!(KILL_TIMEOUT, Duration::from_millis(1500));
    let mut b = 1000;
    for ms in [1000, 2000, 4000, 8000, 16000, 32000, 60000, 60000] {
        assert_eq!(next_backoff(&mut b), Duration::from_millis(ms));
    }
    assert_eq!(
        extract_limits(
            &json!({"rateLimitsByLimitId":{"codex":{"planType":"plus"}},"rateLimits":{}})
        )
        .unwrap()["planType"],
        "plus"
    );
    assert_eq!(
        extract_limits(&json!({"rateLimits":{"primary":{}}})).unwrap(),
        json!({"primary":{}})
    );
    assert!(extract_limits(&json!({"rateLimits":null})).is_err());
    assert!(extract_limits(&json!({"rateLimits":"invalid"})).is_err());
}
#[tokio::test]
async fn protocolo_notificaciones_poll_y_cierre_del_proceso() {
    let (_dir, launch, path) = fixture("good");
    let mut child = spawn_mock(&launch, &path);
    let snapshot = RwLock::new(None);
    let mut backoff = 32000;
    let timing = Timing {
        request: Duration::from_secs(5),
        poll: Duration::from_millis(100),
    };
    tokio::select! {
        r = connection(&mut child,&snapshot,&mut backoff,&timing) => panic!("Conexión cerrada: {r:?}"),
        _ = async {
            time::timeout(Duration::from_secs(5),async {
                loop { if snapshot.read().as_ref().is_some_and(|s| s["limits"]["primary"]["usedPercent"].as_u64().unwrap_or(0) >= 4) { break } time::sleep(Duration::from_millis(10)).await; }
            }).await.unwrap();
        } => {}
    }
    assert_eq!(backoff, 1000);
    assert!(
        snapshot.read().as_ref().unwrap()["fetchedAt"]
            .as_i64()
            .unwrap()
            > 0
    );
    kill_child(&mut child).await;
    assert!(child.try_wait().unwrap().is_some());
    let entries: Vec<Value> = fs::read_to_string(path.with_extension("jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(
        entries[1],
        json!({"id":1,"method":"initialize","params":{"clientInfo":{"name":"ai-pulse-widget","title":"AI Pulse","version":"0.0.1"}}})
    );
    assert_eq!(entries[2], json!({"method":"initialized"}));
    assert_eq!(
        entries[3],
        json!({"id":2,"method":"account/rateLimits/read","params":{"excludeResetCreditDetails":true}})
    );
}
#[tokio::test]
async fn errores_respuestas_invalidas_eof_y_timeout() {
    for mode in ["error", "invalid", "missing", "exit", "timeout"] {
        let (_dir, launch, path) = fixture(mode);
        let mut child = spawn_mock(&launch, &path);
        let snapshot = RwLock::new(None);
        let mut backoff = 1000;
        let timing = Timing {
            request: Duration::from_millis(500),
            poll: Duration::from_secs(60),
        };
        let start = Instant::now();
        let r = time::timeout(
            Duration::from_secs(5),
            connection(&mut child, &snapshot, &mut backoff, &timing),
        )
        .await
        .unwrap();
        assert!(r.is_err(), "{mode}");
        assert!(snapshot.read().is_none());
        if mode == "timeout" {
            assert!(start.elapsed() >= timing.request);
        }
        kill_child(&mut child).await;
        assert!(child.try_wait().unwrap().is_some());
    }
}
#[tokio::test]
async fn respuesta_legacy_y_retencion_del_snapshot_tras_desconexion() {
    let (_dir, launch, path) = fixture("legacy");
    let mut child = spawn_mock(&launch, &path);
    let snapshot = RwLock::new(None);
    let mut backoff = 1000;
    let timing = Timing::default();
    tokio::select! {
        r = connection(&mut child,&snapshot,&mut backoff,&timing) => panic!("Conexión cerrada: {r:?}"),
        _ = async { time::timeout(Duration::from_secs(5),async { while snapshot.read().is_none() { time::sleep(Duration::from_millis(10)).await; } }).await.unwrap(); } => {}
    }
    kill_child(&mut child).await;
    assert_eq!(
        snapshot.read().as_ref().unwrap()["limits"]["primary"]["usedPercent"],
        1
    );
}
#[test]
fn inicio_perezoso_unico_y_stop_idempotente() {
    let rates = RateLimits::default();
    assert!(rates.worker.lock().is_none());
    // No se lanza nada al construirlo, ni después de detenerlo.
    rates.stop();
    rates.stop();
    assert!(rates
        .snapshot_with(|| panic!("No debe volver a iniciar"))
        .is_none());
}
#[test]
fn worker_reconecta_despues_del_cierre_y_stop_cancela_el_reintento() {
    let (_dir, launch, path) = fixture("exit");
    let rates = RateLimits::default();
    assert!(rates.snapshot_with(|| launch.clone()).is_none());
    // La segunda lectura reutiliza el mismo worker.
    rates.snapshot_with(|| panic!("Se inició dos veces"));
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let log = fs::read_to_string(path.with_extension("jsonl")).unwrap_or_default();
        if log.lines().filter(|l| l.contains("started")).count() >= 2 {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "No reconectó");
        std::thread::sleep(Duration::from_millis(20));
    }
    rates.stop();
    rates.stop();
    assert!(rates.worker.lock().is_none());
    assert!(rates
        .snapshot_with(|| panic!("Reinició después de stop"))
        .is_none());
}
#[test]
fn worker_publica_snapshot_y_drop_cierra_el_proceso() {
    let (_dir, launch, path) = fixture("legacy");
    let rates = RateLimits::default();
    rates.snapshot_with(|| launch.clone());
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        if rates
            .snapshot_with(|| panic!("Se inició dos veces"))
            .is_some()
        {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "No recibió cuota");
        std::thread::sleep(Duration::from_millis(10));
    }
    let before = rates.snapshot.read().clone();
    rates.stop();
    assert_eq!(
        rates.snapshot_with(|| panic!("Reinició después de stop")),
        before
    );
    drop(rates);
    let log = fs::read_to_string(path.with_extension("jsonl")).unwrap();
    assert_eq!(log.lines().filter(|l| l.contains("started")).count(), 1);
}
