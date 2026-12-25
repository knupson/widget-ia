#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use ai_pulse::{config::Config, server};
use serde_json::json;
use std::process::Command;
use std::sync::{Arc, Mutex};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{LogicalSize, Manager, State, WebviewUrl, WebviewWindowBuilder};

const WIDTH: f64 = 736.0;
const PILL_H: f64 = 56.0;
const EXPANDED_H: f64 = 640.0;

struct AppState {
    mode: Mutex<String>,
    backend: server::AppState,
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
        .manage(AppState { mode: Mutex::new("pill".into()), backend: running.state.clone() })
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
                let visibility_handle = app.handle().clone();
                backend.is_renderer_visible = Some(Arc::new(move || {
                    visibility_handle.get_webview_window("main").is_some_and(|w| w.is_visible().unwrap_or(false))
                }));
                backend.on_window_control = Some(Arc::new(move |body| {
                    let Some(window) = handle.get_webview_window("main") else { return json!({"ok":false}); };
                    if let Some(mode) = body["mode"].as_str().filter(|m| ["pill", "expanded"].contains(m)) {
                        let h = if mode == "expanded" { EXPANDED_H } else { PILL_H };
                        let _ = window.set_size(LogicalSize::new(WIDTH, h));
                        *handle.state::<AppState>().mode.lock().unwrap() = mode.into();
                        let _ = window.eval(&format!("window.__aipulseModeChanged && window.__aipulseModeChanged({mode:?})"));
                    }
                    match body["action"].as_str().unwrap_or("") {
                        "ensureTopmost" => { let _ = window.set_always_on_top(true); }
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
                    if let Some(window) = handle.get_webview_window("main") {
                        let _ = window.set_always_on_top(cfg["alwaysOnTop"] != false);
                    }
                }));
            });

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
