#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::net::TcpStream;
use std::process::{Child, Command};
use std::sync::Mutex;
use std::time::Duration;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{LogicalSize, Manager, State, WebviewUrl, WebviewWindowBuilder};

const PORT: u16 = 19876;
const WIDTH: f64 = 736.0;
const PILL_H: f64 = 56.0;
const EXPANDED_H: f64 = 640.0;

struct AppState {
    mode: Mutex<String>,
    sidecar: Mutex<Option<Child>>,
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

fn port_open() -> bool {
    TcpStream::connect_timeout(&([127, 0, 0, 1], PORT).into(), Duration::from_millis(300)).is_ok()
}

#[tauri::command]
fn set_mode(mode: String, window: tauri::WebviewWindow, state: State<AppState>) -> String {
    let h = if mode == "expanded" { EXPANDED_H } else { PILL_H };
    let _ = window.set_size(LogicalSize::new(WIDTH, h));
    *state.mode.lock().unwrap() = mode.clone();
    let _ = window.eval(&format!("window.__aipulseModeChanged && window.__aipulseModeChanged({:?})", mode));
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
    Command::new("rundll32").args(["url.dll,FileProtocolHandler", &url]).spawn().is_ok()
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
    tauri::Builder::default()
        .manage(AppState { mode: Mutex::new("pill".into()), sidecar: Mutex::new(None) })
        .invoke_handler(tauri::generate_handler![
            set_mode, get_mode, set_always_on_top, open_external, hide_to_tray, quit_app
        ])
        .setup(|app| {
            // Sidecar: si no hay server en el puerto, levanta el src/server.js del repo.
            if !port_open() {
                let repo = std::env::var("AIPULSE_REPO").unwrap_or_else(|_| "..".into());
                let child = Command::new("node").arg("src/server.js").current_dir(&repo).spawn()?;
                *app.state::<AppState>().sidecar.lock().unwrap() = Some(child);
                for _ in 0..50 {
                    if port_open() { break; }
                    std::thread::sleep(Duration::from_millis(200));
                }
            }

            let url = format!("http://127.0.0.1:{PORT}/").parse().unwrap();
            let win = WebviewWindowBuilder::new(app, "main", WebviewUrl::External(url))
                .title("AI Pulse (Tauri)")
                .inner_size(WIDTH, PILL_H)
                .decorations(false)
                .always_on_top(true)
                .skip_taskbar(true)
                .initialization_script(SHIM)
                .build()?;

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
                if let Some(mut c) = app.state::<AppState>().sidecar.lock().unwrap().take() {
                    let _ = c.kill();
                }
            }
        });
}
