#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use ai_pulse::{config::Config, server};
use serde_json::json;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{LogicalSize, Manager, State, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_notification::NotificationExt;

const WIDTH: f64 = 736.0;
const PILL_H: f64 = 56.0;
const EXPANDED_H: f64 = 640.0;

struct AppState {
    mode: Mutex<String>,
    backend: server::AppState,
    hidden_by_fullscreen: AtomicBool,
    always_on_top: AtomicBool,
    last_foreground: Mutex<Option<String>>,
    pill_position: Mutex<Option<tauri::PhysicalPosition<i32>>>,
}

// Misma API que preload.js expone como window.electronAPI, sobre el IPC de Tauri.
const SHIM: &str = r#"
(() => {
  const inv = (cmd, args) => window.__TAURI_INTERNALS__.invoke(cmd, args || {});
  const listeners = [];
  window.__aipulseModeChanged = (m) => listeners.forEach((cb) => cb(m));
  const api = {
    isElectron: true,
    setMode: (mode) => inv('set_mode', { mode }),
    getMode: () => inv('get_mode'),
    setAlwaysOnTop: (flag) => inv('set_always_on_top', { flag: !!flag }),
    setOpacity: () => Promise.resolve(true),
    openExternal: (url) => inv('open_external', { url: String(url || '') }),
    copyText: (text) => navigator.clipboard.writeText(String(text || '')).then(() => true),
    hideToTray: () => inv('hide_to_tray'),
    quitApp: () => inv('quit_app'),
    onModeChanged: (cb) => listeners.push(cb),
  };
  api.setWindowMode = api.setMode;
  api.getWindowMode = api.getMode;
  api.copyToClipboard = api.copyText;
  api.onWindowModeChanged = api.onModeChanged;
  window.electronAPI = api;
})();
"#;

#[tauri::command]
fn set_mode(mode: String, window: tauri::WebviewWindow, state: State<AppState>) -> String {
    if mode == "expanded" && *state.mode.lock().unwrap() == "pill" {
        *state.pill_position.lock().unwrap() = window.outer_position().ok();
    }
    let h = if mode == "expanded" {
        EXPANDED_H
    } else {
        PILL_H
    };
    let _ = window.set_size(LogicalSize::new(WIDTH, h));
    *state.mode.lock().unwrap() = mode.clone();
    let _ = window.eval(&format!(
        "window.__aipulseModeChanged && window.__aipulseModeChanged({:?})",
        mode
    ));
    mode
}

#[tauri::command]
fn get_mode(state: State<AppState>) -> String {
    state.mode.lock().unwrap().clone()
}

#[tauri::command]
fn set_always_on_top(flag: bool, window: tauri::WebviewWindow) -> bool {
    window.set_always_on_top(flag).is_ok()
}

#[tauri::command]
fn open_external(url: String) -> bool {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return false;
    }
    Command::new("rundll32")
        .args(["url.dll,FileProtocolHandler", &url])
        .spawn()
        .is_ok()
}

#[tauri::command]
fn hide_to_tray(window: tauri::WebviewWindow) -> bool {
    window.hide().is_ok()
}

#[tauri::command]
fn quit_app(app: tauri::AppHandle) {
    app.exit(0);
}

fn enforce_topmost(w: &tauri::WebviewWindow, state: &AppState) {
    if state.hidden_by_fullscreen.load(Ordering::Relaxed) {
        return;
    }
    let _ = w.set_always_on_top(false);
    let _ = w.set_always_on_top(state.always_on_top.load(Ordering::Relaxed));
}

fn show_inactive(w: &tauri::WebviewWindow) {
    #[cfg(windows)]
    if let Ok(hwnd) = w.hwnd() {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(
                windows::Win32::Foundation::HWND(hwnd.0),
                windows::Win32::UI::WindowsAndMessaging::SW_SHOWNOACTIVATE,
            );
        }
        return;
    }
    let _ = w.show();
}

fn main() {
    let headless = std::env::args().any(|a| a == "--headless");
    let running = tauri::async_runtime::block_on(async {
        server::start(server::Core::new(Config::load()?, headless)).await
    })
    .expect("error al iniciar el servidor Rust");
    if headless {
        println!(
            "[AI Pulse] Servidor en http://127.0.0.1:{} (ya activo: {})",
            running.port, running.already_running
        );
        if !running.already_running {
            tauri::async_runtime::block_on(async {
                tokio::select! { _ = running.wait() => {}, _ = tokio::signal::ctrl_c() => { running.state.write().await.stop(); } }
            });
        }
        return;
    }
    let port = running.port;
    tauri::Builder::default()
        .plugin(tauri_plugin_notification::init())
        .manage(AppState { mode: Mutex::new("pill".into()), backend: running.state.clone(), hidden_by_fullscreen: AtomicBool::new(false), always_on_top: AtomicBool::new(true), last_foreground: Mutex::new(None), pill_position: Mutex::new(None) })
        .invoke_handler(tauri::generate_handler![
            set_mode, get_mode, set_always_on_top, open_external, hide_to_tray, quit_app
        ])
        .setup(move |app| {
            let url = format!("http://127.0.0.1:{port}/").parse().unwrap();
            let win = WebviewWindowBuilder::new(app, "main", WebviewUrl::External(url))
                .title("AI Pulse (Tauri)")
                .inner_size(WIDTH, PILL_H)
                .decorations(false)
                .always_on_top(true)
                .skip_taskbar(true)
                .initialization_script(SHIM)
                .build()?;

            let handle = app.handle().clone();
            tauri::async_runtime::block_on(async {
                let state = app.state::<AppState>();
                let mut backend = state.backend.write().await;
                state.always_on_top.store(backend.config.value["alwaysOnTop"]!=false,Ordering::Relaxed);
                enforce_topmost(&win,&state);
                let visibility_handle = app.handle().clone();
                backend.is_renderer_visible = Some(Arc::new(move || {
                    visibility_handle.get_webview_window("main").is_some_and(|w| w.is_visible().unwrap_or(false))
                }));
                backend.on_window_control = Some(Arc::new(move |body| {
                    let Some(window) = handle.get_webview_window("main") else { return json!({"ok":false}); };
                    if let Some(mode) = body["mode"].as_str().filter(|m| ["pill", "expanded"].contains(m)) {
                        let state=handle.state::<AppState>();
                        if mode=="expanded" && *state.mode.lock().unwrap()=="pill" { *state.pill_position.lock().unwrap()=window.outer_position().ok(); }
                        let h = if mode == "expanded" { EXPANDED_H } else { PILL_H };
                        let _ = window.set_size(LogicalSize::new(WIDTH, h));
                        *handle.state::<AppState>().mode.lock().unwrap() = mode.into();
                        let _ = window.eval(&format!("window.__aipulseModeChanged && window.__aipulseModeChanged({mode:?})"));
                    }
                    match body["action"].as_str().unwrap_or("") {
                        "ensureTopmost" => { enforce_topmost(&window,&handle.state::<AppState>()); }
                        "hide" => { let _ = window.hide(); }
                        "quit" => handle.exit(0),
                        "reload" => { let _ = window.eval("location.reload()"); }
                        "relaunch" => handle.restart(),
                        _ => {}
                    }
                    json!({"ok":true,"mode":handle.state::<AppState>().mode.lock().unwrap().clone()})
                }));
                let handle = app.handle().clone();
                backend.on_config_change = Some(Arc::new(move |cfg, _| {
                    handle.state::<AppState>().always_on_top.store(cfg["alwaysOnTop"]!=false,Ordering::Relaxed);
                    if cfg["autoHideFullscreen"]==false && handle.state::<AppState>().hidden_by_fullscreen.swap(false,Ordering::Relaxed) {
                        if let Some(w)=handle.get_webview_window("main") {show_inactive(&w);}
                    }
                    if let Some(window) = handle.get_webview_window("main") {
                        if !handle.state::<AppState>().hidden_by_fullscreen.load(Ordering::Relaxed) {let _ = window.set_always_on_top(cfg["alwaysOnTop"] != false);}
                    }
                }));
                let handle=app.handle().clone();
                backend.on_alert=Some(Arc::new(move |alert,cfg| {
                    if std::env::var("AIPULSE_SANDBOX").as_deref()==Ok("1") || cfg["desktopNotifications"]==false {return;}
                    let field=|k:&str|alert[k].as_str().unwrap_or("");
                    let kind=field("alertType");
                    let title=match kind {
                        "quota_threshold"=>format!("⚠️ {}",field("title")),
                        "quota_reset"=>format!("🎁 {}",alert["projectName"].as_str().unwrap_or("Reseteo de Cuota Claude")),
                        "waiting_approval"=>format!("⚠️ Permiso requerido · {}",field("projectName")),
                        _=>format!("✅ Terminó y espera respuesta · {}",field("projectName")),
                    };
                    let body=if kind=="quota_threshold" {field("message").to_owned()}else{format!("{}: {}\n{}",field("providerLabel"),field("title"),field("message"))};
                    let _=handle.notification().builder().title(title).body(body.chars().take(220).collect::<String>()).extra("aipulse",alert).show();
                }));
                let handle=app.handle().clone();
                backend.fullscreen.start(move |info| {
                    let handle=handle.clone();
                    tauri::async_runtime::spawn(async move {
                        let state=handle.state::<AppState>();
                        let mut core=state.backend.write().await;
                        let Some(w)=handle.get_webview_window("main") else {return;};
                        let foreground=info["hwnd"].as_str().map(str::to_owned);
                        let foreground_changed={let mut last=state.last_foreground.lock().unwrap();let changed=foreground.is_some() && *last!=foreground;*last=foreground;changed};
                        let pill=*state.pill_position.lock().unwrap();
                        let reference=if *state.mode.lock().unwrap()=="expanded" {pill.or_else(||w.outer_position().ok())}else{w.outer_position().ok()};
                        let scale=w.scale_factor().unwrap_or(1.);
                        let widget_monitor=reference.and_then(|refpos|w.available_monitors().ok().and_then(|monitors|monitors.into_iter().max_by_key(|m| {
                            let p=m.position();let size=m.size();
                            let overlap_x=((refpos.x as f64+WIDTH*scale).min(p.x as f64+size.width as f64)-(refpos.x as f64).max(p.x as f64)).max(0.);
                            let overlap_y=((refpos.y as f64+PILL_H*scale).min(p.y as f64+size.height as f64)-(refpos.y as f64).max(p.y as f64)).max(0.);
                            (overlap_x*overlap_y) as u64
                        }))).or_else(||w.current_monitor().ok().flatten());
                        let same_monitor=widget_monitor.is_some_and(|m| {
                            let x=info["monX"].as_f64().unwrap_or(0.)+info["monWidth"].as_f64().unwrap_or(0.)/2.;
                            let y=info["monY"].as_f64().unwrap_or(0.)+info["monHeight"].as_f64().unwrap_or(0.)/2.;
                            let p=m.position();let size=m.size();x>=p.x as f64 && x<=(p.x as f64+size.width as f64) && y>=p.y as f64 && y<=(p.y as f64+size.height as f64)
                        });
                        let hide=core.config.value["autoHideFullscreen"]!=false && info["isFullscreen"]==true && info["pid"].as_u64()!=Some(std::process::id() as u64) && same_monitor;
                        let was=state.hidden_by_fullscreen.swap(hide,Ordering::Relaxed);
                        if hide && !was {let _=w.set_always_on_top(false);let _=w.hide();}
                        else if !hide {
                            if was {show_inactive(&w);core.refresh(true,chrono::Utc::now().timestamp_millis());}
                            if (was || foreground_changed) && info["pid"].as_u64()!=Some(std::process::id() as u64) {
                                let _=w.set_always_on_top(false);let _=w.set_always_on_top(core.config.value["alwaysOnTop"]!=false);
                            }
                        }
                    });
                });
            });

            let notification_handle=app.handle().clone();
            app.notification().on_action(move |action| {
                if std::env::var("AIPULSE_SANDBOX").as_deref()==Ok("1") || action.action_id()!="tap" {return;}
                let alert=action.notification().and_then(|n|n.extra().get("aipulse")).cloned().unwrap_or(serde_json::Value::Null);
                let handle=notification_handle.clone();
                tauri::async_runtime::spawn(async move {
                    let state=handle.state::<AppState>();
                    if let Some(w)=handle.get_webview_window("main") {
                        let _=w.show();
                        if *state.mode.lock().unwrap()=="pill" {*state.pill_position.lock().unwrap()=w.outer_position().ok();}
                        *state.mode.lock().unwrap()="expanded".into();
                        let _=w.set_size(LogicalSize::new(WIDTH,EXPANDED_H));
                        let _=w.eval("window.__aipulseModeChanged && window.__aipulseModeChanged('expanded')");
                        let _=w.set_focus();
                    }
                    if alert["alertType"]!="quota_threshold" && alert["alertType"]!="quota_reset" && !alert.is_null() {
                        let payload=json!({"id":alert["sessionId"],"provider":alert["provider"],"workspace":alert["workspace"],"title":alert["title"]});
                        ai_pulse::services::window_focuser::WindowFocuser.focus(&payload).await;
                        if let Some(w)=handle.get_webview_window("main") {enforce_topmost(&w,&state);}
                    }
                });
            })?;

            let show = MenuItem::with_id(app, "show", "Mostrar", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "Salir", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show, &quit])?;
            TrayIconBuilder::new()
                .icon(app.default_window_icon().unwrap().clone())
                .tooltip("AI Pulse (Tauri)")
                .menu(&menu)
                .on_menu_event(move |app, ev| match ev.id.as_ref() {
                    "show" => { if let Some(w) = app.get_webview_window("main") { let _ = w.show(); let _ = w.set_focus(); } }
                    "quit" => app.exit(0),
                    _ => {}
                })
                .build(app)?;
            let _ = win;
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error al iniciar Tauri")
        .run(|app, ev| {
            if let tauri::RunEvent::Exit = ev {
                tauri::async_runtime::block_on(async { app.state::<AppState>().backend.write().await.stop(); });
            }
        });
}
