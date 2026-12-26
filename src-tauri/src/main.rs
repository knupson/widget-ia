#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod preload;
mod start_electron;
use ai_pulse::services::fullscreen_watcher::{evaluate_visibility, ForegroundState};
use ai_pulse::{config::Config, server};
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex,
};
use std::time::{Duration, Instant};
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{LogicalPosition, LogicalSize, Manager, State, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_clipboard_manager::ClipboardExt;
use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_opener::OpenerExt;
const WIDTH: f64 = 736.;
const PILL_H: f64 = 56.;
const EXPANDED_H: f64 = 640.;
struct AppState {
    mode: Mutex<String>,
    backend: server::AppState,
    config: Mutex<Value>,
    hidden_by_fullscreen: AtomicBool,
    manual_gaming_hide: AtomicBool,
    visible: AtomicBool,
    loaded_once: AtomicBool,
    last_foreground: Mutex<Option<String>>,
    pill_position: Mutex<Option<(f64, f64)>>,
    programmatic_until: Mutex<Instant>,
    position_generation: AtomicU64,
    last_opacity: Mutex<f64>,
    port: u16,
}
fn dispatch(app: &tauri::AppHandle, f: impl FnOnce(tauri::AppHandle) + Send + 'static) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || f(handle));
}
fn config(app: &tauri::AppHandle) -> Value {
    app.state::<AppState>().config.lock().unwrap().clone()
}
fn broadcast(app: &tauri::AppHandle) {
    let backend = app.state::<AppState>().backend.clone();
    tauri::async_runtime::spawn(async move {
        backend
            .write()
            .await
            .refresh(true, chrono::Utc::now().timestamp_millis());
    });
}
fn patch_config(app: &tauri::AppHandle, partial: Value, force: bool) {
    let backend = app.state::<AppState>().backend.clone();
    if let Some(obj) = partial.as_object() {
        let state = app.state::<AppState>();
        let mut cfg = state.config.lock().unwrap();
        for (k, v) in obj {
            cfg[k] = v.clone();
        }
    }
    tauri::async_runtime::block_on(async move {
        let mut core = backend.write().await;
        core.config.update_config(&partial);
        if force {
            core.refresh(true, chrono::Utc::now().timestamp_millis());
        }
    });
}
fn persist_position(app: &tauri::AppHandle, immediate: bool) {
    let state = app.state::<AppState>();
    let generation = state.position_generation.fetch_add(1, Ordering::Relaxed) + 1;
    let handle = app.clone();
    if immediate {
        tauri::async_runtime::block_on(save_position_generation(handle, generation));
        return;
    }
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(250)).await;
        save_position_generation(handle, generation).await;
    });
}
async fn save_position_generation(handle: tauri::AppHandle, generation: u64) {
    let state = handle.state::<AppState>();
    let mut core = state.backend.write().await;
    if state.position_generation.load(Ordering::Relaxed) != generation {
        return;
    }
    let position = *state.pill_position.lock().unwrap();
    if let Some((x, y)) = position {
        core.config.update_config(&position_patch(x, y));
    }
}
fn position_patch(x: f64, y: f64) -> Value {
    json!({"windowPosition":{"x":js_round(x),"y":js_round(y)}})
}
fn js_round(v: f64) -> f64 {
    (v + 0.5).floor()
}
#[derive(Clone, Copy, Debug, PartialEq)]
struct Rect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}
fn monitor_rect(m: &tauri::Monitor, work: bool) -> Rect {
    let s = m.scale_factor();
    if work {
        let r = m.work_area();
        Rect {
            x: r.position.x as f64 / s,
            y: r.position.y as f64 / s,
            width: r.size.width as f64 / s,
            height: r.size.height as f64 / s,
        }
    } else {
        Rect {
            x: m.position().x as f64 / s,
            y: m.position().y as f64 / s,
            width: m.size().width as f64 / s,
            height: m.size().height as f64 / s,
        }
    }
}
fn matching_monitor(w: &tauri::WebviewWindow, r: Rect) -> Option<tauri::Monitor> {
    w.available_monitors().ok()?.into_iter().max_by(|a, b| {
        let score = |m: &tauri::Monitor| {
            let b = monitor_rect(m, false);
            let area = ((r.x + r.width).min(b.x + b.width) - r.x.max(b.x)).max(0.)
                * ((r.y + r.height).min(b.y + b.height) - r.y.max(b.y)).max(0.);
            let dx = (r.x + r.width / 2.) - (b.x + b.width / 2.);
            let dy = (r.y + r.height / 2.) - (b.y + b.height / 2.);
            (area, -(dx * dx + dy * dy))
        };
        score(a)
            .partial_cmp(&score(b))
            .unwrap_or(std::cmp::Ordering::Equal)
    })
}
fn bounds(w: &tauri::WebviewWindow) -> Rect {
    let scale = w.scale_factor().unwrap_or(1.);
    let p = w
        .outer_position()
        .unwrap_or_default()
        .to_logical::<f64>(scale);
    let size = w.outer_size().unwrap_or_default().to_logical::<f64>(scale);
    Rect {
        x: p.x,
        y: p.y,
        width: size.width,
        height: size.height,
    }
}
fn mode_bounds(mode: &str, current: Rect, pill: Option<(f64, f64)>, wa: Rect) -> Rect {
    let (mut x, mut y) = pill.unwrap_or((wa.x + wa.width - WIDTH - 20., wa.y + 16.));
    if mode == "pill" {
        x = x.min(wa.x + wa.width - WIDTH).max(wa.x);
        y = y.min(wa.y + wa.height - PILL_H).max(wa.y);
        Rect {
            x,
            y,
            width: WIDTH,
            height: PILL_H,
        }
    } else {
        x = current.x;
        y = current.y;
        if x < wa.x + 8. {
            x = wa.x + 8.;
        }
        if x + WIDTH > wa.x + wa.width - 8. {
            x = wa.x + wa.width - WIDTH - 8.;
        }
        if y + EXPANDED_H > wa.y + wa.height - 8. {
            y = (wa.y + wa.height - EXPANDED_H - 8.).max(wa.y + 8.);
        }
        Rect {
            x,
            y,
            width: WIDTH,
            height: EXPANDED_H,
        }
    }
}
fn change_mode(app: &tauri::AppHandle, mode: &str) -> String {
    let state = app.state::<AppState>();
    let Some(w) = app.get_webview_window("main") else {
        return state.mode.lock().unwrap().clone();
    };
    let current = bounds(&w);
    if *state.mode.lock().unwrap() == "pill" && mode == "expanded" {
        *state.pill_position.lock().unwrap() = Some((current.x, current.y));
        persist_position(app, true);
    }
    *state.mode.lock().unwrap() = mode.into();
    *state.programmatic_until.lock().unwrap() = Instant::now() + Duration::from_millis(80);
    if let Some(mon) = matching_monitor(&w, current) {
        let target = mode_bounds(
            mode,
            current,
            *state.pill_position.lock().unwrap(),
            monitor_rect(&mon, true),
        );
        let _ = w.set_max_size(None::<LogicalSize<f64>>);
        let _ = w.set_min_size(None::<LogicalSize<f64>>);
        let _ = w.set_resizable(mode != "pill");
        let _ = w.set_min_size(Some(LogicalSize::new(
            WIDTH,
            if mode == "pill" { PILL_H } else { 380. },
        )));
        let _ = w.set_max_size(Some(LogicalSize::new(
            WIDTH,
            if mode == "pill" { PILL_H } else { 1200. },
        )));
        let _ = w.set_size(LogicalSize::new(target.width, target.height));
        let _ = w.set_position(LogicalPosition::new(target.x, target.y));
    }
    let _ = w.set_skip_taskbar(true);
    enforce_topmost(&w, &state);
    let _=w.eval(format!("window.__aipulseModeChanged && window.__aipulseModeChanged({}); document.body && document.body.getBoundingClientRect();",json!(mode)));
    repaint(&w);
    mode.into()
}
#[tauri::command]
fn set_mode(mode: String, app: tauri::AppHandle) -> String {
    change_mode(&app, &mode)
}
#[tauri::command]
fn get_mode(state: State<AppState>) -> String {
    state.mode.lock().unwrap().clone()
}
#[tauri::command]
fn set_always_on_top(flag: bool, app: tauri::AppHandle) -> bool {
    patch_config(&app, json!({"alwaysOnTop":flag}), false);
    if let Some(w) = app.get_webview_window("main") {
        enforce_topmost(&w, &app.state::<AppState>());
    }
    update_tray(&app);
    true
}
fn opacity_target(val: f64, last: f64) -> Option<f64> {
    let value = if val.is_nan() { 1. } else { val.clamp(0.4, 1.) };
    if value >= 0.999 {
        if last < 0.999 {
            Some(1.)
        } else {
            None
        }
    } else if (value - last).abs() > 0.005 {
        Some(value)
    } else {
        None
    }
}
fn apply_opacity(w: &tauri::WebviewWindow, state: &AppState, val: f64) {
    let mut last = state.last_opacity.lock().unwrap();
    if let Some(target) = opacity_target(val, *last) {
        #[cfg(windows)]
        if let Ok(hwnd) = w.hwnd() {
            unsafe {
                use windows::Win32::UI::WindowsAndMessaging::*;
                let hwnd = windows::Win32::Foundation::HWND(hwnd.0);
                let style = GetWindowLongW(hwnd, GWL_EXSTYLE);
                SetWindowLongW(hwnd, GWL_EXSTYLE, style | WS_EX_LAYERED.0 as i32);
                let _ = SetLayeredWindowAttributes(
                    hwnd,
                    windows::Win32::Foundation::COLORREF(0),
                    (target * 255.).round() as u8,
                    LWA_ALPHA,
                );
            }
        }
        *last = target;
    }
    if val >= 0.999 {
        *last = 1.;
    }
}
#[tauri::command]
fn set_opacity(val: f64, window: tauri::WebviewWindow, state: State<AppState>) -> bool {
    apply_opacity(&window, &state, if val == 0. { 1. } else { val });
    true
}
fn valid_external(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}
#[tauri::command]
fn open_external(url: String, app: tauri::AppHandle) -> bool {
    let raw = url.trim();
    if !valid_external(raw) {
        return false;
    }
    let _ = app.opener().open_url(raw, None::<&str>);
    true
}
#[tauri::command]
fn copy_text(text: String, app: tauri::AppHandle) -> Result<bool, String> {
    app.clipboard()
        .write_text(text)
        .map(|_| true)
        .map_err(|e| e.to_string())
}
#[tauri::command]
fn hide_to_tray(window: tauri::WebviewWindow) -> bool {
    hide_window(&window);
    true
}
#[tauri::command]
fn quit_app(app: tauri::AppHandle) {
    app.exit(0);
}
fn enforce_topmost(w: &tauri::WebviewWindow, state: &AppState) {
    if state.hidden_by_fullscreen.load(Ordering::Relaxed)
        || state.manual_gaming_hide.load(Ordering::Relaxed)
    {
        return;
    }
    let enabled = state.config.lock().unwrap()["alwaysOnTop"] != false;
    let _ = w.set_always_on_top(false);
    if enabled {
        let _ = w.set_always_on_top(true);
        // Equivalente Win32 de screen-saver y moveTop sin robar foco.
        #[cfg(windows)]
        if let Ok(hwnd) = w.hwnd() {
            unsafe {
                use windows::Win32::UI::WindowsAndMessaging::*;
                let _ = SetWindowPos(
                    windows::Win32::Foundation::HWND(hwnd.0),
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
        }
    }
}
fn delayed_topmost(app: &tauri::AppHandle, ms: u64) {
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(ms)).await;
        dispatch(&handle, |a| {
            if let Some(w) = a.get_webview_window("main") {
                enforce_topmost(&w, &a.state::<AppState>());
            }
        });
    });
}
fn show_window(w: &tauri::WebviewWindow) {
    if w.show().is_ok() {
        w.state::<AppState>().visible.store(true, Ordering::Relaxed);
        let _ = w.set_skip_taskbar(true);
        enforce_topmost(w, &w.state::<AppState>());
    }
}
fn rounded_corners(w: &tauri::WebviewWindow) {
    #[cfg(windows)]
    if let Ok(hwnd) = w.hwnd() {
        unsafe {
            use windows::Win32::Graphics::Dwm::*;
            let preference = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                windows::Win32::Foundation::HWND(hwnd.0),
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&preference as *const DWM_WINDOW_CORNER_PREFERENCE).cast(),
                std::mem::size_of_val(&preference) as u32,
            );
        }
    }
}
fn repaint(w: &tauri::WebviewWindow) {
    #[cfg(windows)]
    if let Ok(hwnd) = w.hwnd() {
        unsafe {
            use windows::Win32::Graphics::Gdi::*;
            let _ = RedrawWindow(
                Some(windows::Win32::Foundation::HWND(hwnd.0)),
                None,
                None,
                RDW_INVALIDATE | RDW_UPDATENOW | RDW_ALLCHILDREN,
            );
        }
    }
}
fn hide_window(w: &tauri::WebviewWindow) {
    if w.hide().is_ok() {
        w.state::<AppState>()
            .visible
            .store(false, Ordering::Relaxed);
    }
}
fn show_inactive(w: &tauri::WebviewWindow) {
    w.state::<AppState>().visible.store(true, Ordering::Relaxed);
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
    show_window(&w);
}
fn reveal(app: &tauri::AppHandle, mode: Option<&str>, focus: bool) {
    let state = app.state::<AppState>();
    state.manual_gaming_hide.store(false, Ordering::Relaxed);
    state.hidden_by_fullscreen.store(false, Ordering::Relaxed);
    if let Some(w) = app.get_webview_window("main") {
        show_window(&w);
        if let Some(mode) = mode {
            change_mode(app, mode);
        }
        enforce_topmost(&w, &state);
        if focus {
            let _ = w.set_focus();
        }
    }
    if mode.is_none() {
        broadcast(app);
    }
    update_tray(app);
}
fn tray_click(app: &tauri::AppHandle) {
    let Some(w) = app.get_webview_window("main") else {
        return;
    };
    if !w.is_visible().unwrap_or(false) {
        reveal(app, None, true);
        return;
    }
    #[cfg(windows)]
    if let Ok(hwnd) = w.hwnd() {
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::*;
            let _ = SetWindowPos(
                windows::Win32::Foundation::HWND(hwnd.0),
                Some(HWND_TOP),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }
    let _ = w.set_focus();
    enforce_topmost(&w, &app.state::<AppState>());
    let _ = w.eval("document.body && document.body.getBoundingClientRect()");
    repaint(&w);
}
fn toggle_manual(app: &tauri::AppHandle, hide: bool) {
    let state = app.state::<AppState>();
    state.manual_gaming_hide.store(hide, Ordering::Relaxed);
    if let Some(w) = app.get_webview_window("main") {
        if hide {
            let _ = w.set_always_on_top(false);
            hide_window(&w);
        } else {
            state.hidden_by_fullscreen.store(false, Ordering::Relaxed);
            show_inactive(&w);
            enforce_topmost(&w, &state);
            broadcast(app);
        }
    }
    update_tray(app);
}
fn status_icon(approval: bool) -> tauri::image::Image<'static> {
    let mut rgba = vec![0; 16 * 16 * 4];
    let color = if approval {
        [245, 158, 11, 255]
    } else {
        [16, 185, 129, 255]
    };
    for y in 0..16 {
        for x in 0..16 {
            let d = ((x as f64 - 7.5).powi(2) + (y as f64 - 7.5).powi(2)).sqrt();
            let c = if d <= 6.2 {
                color
            } else if d <= 7.2 {
                [35, 30, 30, 220]
            } else {
                [0; 4]
            };
            rgba[(y * 16 + x) * 4..(y * 16 + x) * 4 + 4].copy_from_slice(&c);
        }
    }
    tauri::image::Image::new_owned(rgba, 16, 16)
}
fn tray_menu(app: &tauri::AppHandle) -> tauri::Result<Menu<tauri::Wry>> {
    let cfg = config(app);
    let state = app.state::<AppState>();
    let pill = MenuItem::with_id(
        app,
        "pill",
        "Modo Píldora Compacta (HUD)",
        true,
        None::<&str>,
    )?;
    let expanded = MenuItem::with_id(
        app,
        "expanded",
        "Expandir Panel Completo",
        true,
        None::<&str>,
    )?;
    let top = CheckMenuItem::with_id(
        app,
        "top",
        "Siempre encima (Always on Top)",
        true,
        cfg["alwaysOnTop"] != false,
        None::<&str>,
    )?;
    let auto = CheckMenuItem::with_id(
        app,
        "auto",
        "Modo Juego Automático (Ocultar en Fullscreen)",
        true,
        cfg["autoHideFullscreen"] != false,
        None::<&str>,
    )?;
    let manual = CheckMenuItem::with_id(
        app,
        "manual",
        "Ocultar HUD temporalmente (Modo Juego Manual)",
        true,
        state.manual_gaming_hide.load(Ordering::Relaxed),
        None::<&str>,
    )?;
    let browser = MenuItem::with_id(
        app,
        "browser",
        format!("Abrir en Navegador (localhost:{})", state.port),
        true,
        None::<&str>,
    )?;
    let quit = MenuItem::with_id(app, "quit", "Salir del Widget", true, None::<&str>)?;
    Menu::with_items(
        app,
        &[
            &pill,
            &expanded,
            &PredefinedMenuItem::separator(app)?,
            &top,
            &auto,
            &manual,
            &PredefinedMenuItem::separator(app)?,
            &browser,
            &PredefinedMenuItem::separator(app)?,
            &quit,
        ],
    )
}
fn update_tray(app: &tauri::AppHandle) {
    if let Some(tray) = app.tray_by_id("status") {
        if let Ok(menu) = tray_menu(app) {
            let _ = tray.set_menu(Some(menu));
        }
    }
}
fn evaluate_fullscreen(app: &tauri::AppHandle, info: Value) {
    let state = app.state::<AppState>();
    let Some(w) = app.get_webview_window("main") else {
        return;
    };
    let foreground = info["hwnd"].as_str().map(str::to_owned);
    let changed = {
        let mut last = state.last_foreground.lock().unwrap();
        let c = foreground.is_some() && *last != foreground;
        *last = foreground;
        c
    };
    let pos = *state.pill_position.lock().unwrap();
    let b = bounds(&w);
    let reference = pos
        .map(|(x, y)| Rect {
            x,
            y,
            width: WIDTH,
            height: PILL_H,
        })
        .unwrap_or(b);
    let same = matching_monitor(&w, reference).is_some_and(|m| {
        let x = info["monX"].as_f64().unwrap_or(0.) + info["monWidth"].as_f64().unwrap_or(0.) / 2.;
        let y = info["monY"].as_f64().unwrap_or(0.) + info["monHeight"].as_f64().unwrap_or(0.) / 2.;
        let p = m.position();
        let size = m.size();
        x >= p.x as f64
            && x <= p.x as f64 + size.width as f64
            && y >= p.y as f64
            && y <= p.y as f64 + size.height as f64
    });
    let other = info["pid"].as_u64() != Some(std::process::id() as u64);
    let decision = evaluate_visibility(
        config(app)["autoHideFullscreen"] != false,
        state.hidden_by_fullscreen.load(Ordering::Relaxed),
        state.manual_gaming_hide.load(Ordering::Relaxed),
        ForegroundState {
            fullscreen: info["isFullscreen"] == true,
            foreign: other,
            same_monitor: same,
            changed,
        },
    );
    state
        .hidden_by_fullscreen
        .store(decision.hidden, Ordering::Relaxed);
    if decision.hide {
        let _ = w.set_always_on_top(false);
        if w.is_visible().unwrap_or(false) {
            hide_window(&w);
        }
    }
    if decision.reveal {
        show_inactive(&w);
        broadcast(app);
    }
    if decision.enforce_topmost {
        enforce_topmost(&w, &state);
    }
    if decision.update_menu {
        update_tray(app);
    }
}
fn notification_text(alert: &Value) -> (String, String) {
    let field = |k: &str| alert[k].as_str().unwrap_or("undefined");
    let kind = field("alertType");
    let title = match kind {
        "quota_threshold" => format!("⚠️ {}", field("title")),
        "quota_reset" => format!(
            "🎁 {}",
            alert["projectName"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("Reseteo de Cuota Claude")
        ),
        "waiting_approval" => format!("⚠️ Permiso requerido · {}", field("projectName")),
        _ => format!("✅ Terminó y espera respuesta · {}", field("projectName")),
    };
    let body = if kind == "quota_threshold" {
        field("message").to_owned()
    } else {
        format!(
            "{}: {}\n{}",
            field("providerLabel"),
            field("title"),
            alert["message"].as_str().unwrap_or("")
        )
    };
    let body = String::from_utf16_lossy(&body.encode_utf16().take(220).collect::<Vec<_>>());
    (title, body)
}
fn show_notification(app: &tauri::AppHandle, alert: &Value, cfg: &Value) {
    if let Some(tray) = app.tray_by_id("status") {
        let _ = tray.set_icon(Some(status_icon(alert["alertType"] == "waiting_approval")));
    }
    if start_electron::sandbox() || cfg["desktopNotifications"] == false {
        return;
    }
    let (title, body) = notification_text(alert);
    let mut notification = app
        .notification()
        .builder()
        .title(title)
        .body(body)
        .silent()
        .extra("aipulse", alert);
    let icon = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("assets/icon.ico");
    if icon.is_file() {
        notification = notification.icon(icon.to_string_lossy());
    }
    let _ = notification.show();
}
fn apply_config(app: &tauri::AppHandle, cfg: Value) {
    *app.state::<AppState>().config.lock().unwrap() = cfg.clone();
    let handle = app.clone();
    let enabled = cfg["launchAtStartup"] != false;
    tauri::async_runtime::spawn_blocking(move || start_electron::apply_login(&handle, enabled));
    if let Some(w) = app.get_webview_window("main") {
        enforce_topmost(&w, &app.state::<AppState>());
        if let Some(opacity) = cfg["opacity"].as_f64() {
            apply_opacity(&w, &app.state::<AppState>(), opacity);
        }
        if cfg["autoHideFullscreen"] == false
            && app
                .state::<AppState>()
                .hidden_by_fullscreen
                .load(Ordering::Relaxed)
        {
            evaluate_fullscreen(app, Value::Null);
        }
    }
    update_tray(app);
}
fn window_control(app: &tauri::AppHandle, body: &Value) {
    let Some(w) = app.get_webview_window("main") else {
        return;
    };
    if let Some(mode) = body["mode"]
        .as_str()
        .filter(|m| ["pill", "expanded"].contains(m))
    {
        change_mode(app, mode);
    }
    match body["action"].as_str().unwrap_or("") {
        "ensureTopmost" => {
            enforce_topmost(&w, &app.state::<AppState>());
            delayed_topmost(app, 80);
            delayed_topmost(app, 300);
        }
        "hide" => {
            hide_window(&w);
        }
        "quit" => app.exit(0),
        "reload" => {
            let _ = w.eval("location.reload()");
        }
        "relaunch" => {
            save_before_exit(app);
            app.restart();
        }
        _ => {}
    }
}
fn save_before_exit(app: &tauri::AppHandle) {
    let state = app.state::<AppState>();
    if *state.mode.lock().unwrap() == "pill" {
        if let Some(w) = app.get_webview_window("main") {
            let b = bounds(&w);
            *state.pill_position.lock().unwrap() = Some((b.x, b.y));
        }
    }
    state.position_generation.fetch_add(1, Ordering::Relaxed);
    let pos = *state.pill_position.lock().unwrap();
    tauri::async_runtime::block_on(async {
        let mut core = state.backend.write().await;
        if let Some((x, y)) = pos {
            core.config.update_config(&position_patch(x, y));
        }
    });
}
fn second_instance(app: &tauri::AppHandle, _args: Vec<String>, _cwd: String) {
    if app.try_state::<AppState>().is_none() {
        return;
    }
    let mode = app.state::<AppState>().mode.lock().unwrap().clone();
    reveal(app, Some(&mode), true);
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.eval("location.reload()");
    }
}
fn setup_app(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    if start_electron::relaunch_elevated(app.handle()) {
        app.handle().exit(0);
        return Ok(());
    }
    let initial_alerts = Arc::new(Mutex::new(Vec::<(Value, Value)>::new()));
    let pending = initial_alerts.clone();
    let mut core = server::Core::new(Config::load()?, false);
    core.is_renderer_visible = Some(Arc::new(|| false));
    core.on_alert = Some(Arc::new(move |alert, cfg| {
        pending.lock().unwrap().push((alert.clone(), cfg.clone()))
    }));
    let running = tauri::async_runtime::block_on(server::start(core))?;
    let cfg =
        tauri::async_runtime::block_on(async { running.state.read().await.config.value.clone() });
    let port = running.port;
    app.manage(AppState {
        mode: Mutex::new("pill".into()),
        backend: running.state.clone(),
        config: Mutex::new(cfg.clone()),
        hidden_by_fullscreen: AtomicBool::new(false),
        manual_gaming_hide: AtomicBool::new(false),
        visible: AtomicBool::new(false),
        loaded_once: AtomicBool::new(false),
        last_foreground: Mutex::new(None),
        pill_position: Mutex::new(None),
        programmatic_until: Mutex::new(Instant::now()),
        position_generation: AtomicU64::new(0),
        last_opacity: Mutex::new(1.),
        port,
    });
    let origin = format!("http://127.0.0.1:{port}");
    let allowed = origin.clone();
    let loaded = app.handle().clone();
    let win = WebviewWindowBuilder::new(
        app,
        "main",
        WebviewUrl::External(format!("{origin}/").parse()?),
    )
    .title("AI Pulse Widget")
    .inner_size(WIDTH, PILL_H)
    .decorations(false)
    .transparent(false)
    .shadow(true)
    .background_color(tauri::window::Color(9, 7, 5, 255))
    .resizable(false)
    .visible(false)
    .always_on_top(cfg["alwaysOnTop"] != false)
    .skip_taskbar(true)
    .additional_browser_args("--disable-features=CalculateNativeWinOcclusion")
    .initialization_script(preload::SHIM)
    .on_navigation(move |url| url.origin().ascii_serialization() == allowed)
    .on_new_window(|_, _| tauri::webview::NewWindowResponse::Deny)
    .on_page_load(move |_, payload| {
        if payload.event() == tauri::webview::PageLoadEvent::Finished {
            dispatch(&loaded, |a| {
                let state = a.state::<AppState>();
                if let Some(w) = a.get_webview_window("main") {
                    let _ = w.set_skip_taskbar(true);
                    enforce_topmost(&w, &state);
                    if !state.hidden_by_fullscreen.load(Ordering::Relaxed)
                        && !state.manual_gaming_hide.load(Ordering::Relaxed)
                    {
                        show_window(&w);
                        if !state.loaded_once.swap(true, Ordering::Relaxed) {
                            let _ = w.set_focus();
                        }
                    }
                    let mode = state.mode.lock().unwrap().clone();
                    let _ = w.eval(format!(
                        "window.__aipulseModeChanged && window.__aipulseModeChanged({})",
                        json!(mode)
                    ));
                }
            });
        }
    })
    .build()?;
    rounded_corners(&win);
    if let Some(primary) = win.primary_monitor()? {
        let default = monitor_rect(&primary, true);
        let saved = cfg["windowPosition"]["x"]
            .as_f64()
            .zip(cfg["windowPosition"]["y"].as_f64())
            .map(|(x, y)| (js_round(x), js_round(y)));
        let wa = saved
            .and_then(|(x, y)| {
                matching_monitor(
                    &win,
                    Rect {
                        x,
                        y,
                        width: WIDTH,
                        height: PILL_H,
                    },
                )
            })
            .map(|m| monitor_rect(&m, true))
            .unwrap_or(default);
        let target = mode_bounds("pill", bounds(&win), saved, wa);
        *app.state::<AppState>().pill_position.lock().unwrap() = Some((target.x, target.y));
        let _ = win.set_position(LogicalPosition::new(target.x, target.y));
        let _ = win.set_min_size(Some(LogicalSize::new(WIDTH, PILL_H)));
        let _ = win.set_max_size(Some(LogicalSize::new(WIDTH, PILL_H)));
    }
    let window_handle = app.handle().clone();
    win.on_window_event(move |event| {
        let state = window_handle.state::<AppState>();
        match event {
            tauri::WindowEvent::Moved(_) => {
                if Instant::now() >= *state.programmatic_until.lock().unwrap() {
                    if let Some(w) = window_handle.get_webview_window("main") {
                        let b = bounds(&w);
                        *state.pill_position.lock().unwrap() = Some((b.x, b.y));
                        persist_position(&window_handle, false);
                    }
                }
            }
            tauri::WindowEvent::Focused(false) => delayed_topmost(&window_handle, 450),
            tauri::WindowEvent::Focused(true) => {
                if let Some(w) = window_handle.get_webview_window("main") {
                    let _ = w.set_skip_taskbar(true);
                    enforce_topmost(&w, &state);
                }
            }
            tauri::WindowEvent::CloseRequested { .. } => save_before_exit(&window_handle),
            _ => {}
        }
    });
    tauri::async_runtime::block_on(async {
        let mut core = running.state.write().await;
        let handle = app.handle().clone();
        core.is_renderer_visible = Some(Arc::new(move || {
            let state = handle.state::<AppState>();
            !state.hidden_by_fullscreen.load(Ordering::Relaxed)
                && !state.manual_gaming_hide.load(Ordering::Relaxed)
                && state.visible.load(Ordering::Relaxed)
        }));
        let handle = app.handle().clone();
        core.on_window_control = Some(Arc::new(move |body| {
            if handle.get_webview_window("main").is_none() {
                return json!({"ok":false});
            }
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            let body = body.clone();
            dispatch(&handle, move |a| {
                window_control(&a, &body);
                let mode = a.state::<AppState>().mode.lock().unwrap().clone();
                let _ = tx.send(json!({"ok":true,"mode":mode}));
            });
            rx.recv().unwrap_or_else(|_| json!({"ok":false}))
        }));
        let handle = app.handle().clone();
        core.on_config_change = Some(Arc::new(move |cfg, _| {
            let cfg = cfg.clone();
            dispatch(&handle, move |a| apply_config(&a, cfg));
        }));
        let handle = app.handle().clone();
        core.on_alert = Some(Arc::new(move |alert, cfg| {
            let alert = alert.clone();
            let cfg = cfg.clone();
            dispatch(&handle, move |a| show_notification(&a, &alert, &cfg));
        }));
        let handle = app.handle().clone();
        core.fullscreen.start(move |info| {
            dispatch(&handle, move |a| evaluate_fullscreen(&a, info));
        });
    });
    let notification_handle = app.handle().clone();
    app.notification().on_action(move|action|{
                if start_electron::sandbox()||action.action_id()!="tap"{return;}
                let alert=action.notification().and_then(|n|n.extra().get("aipulse")).cloned().unwrap_or(Value::Null);
                dispatch(&notification_handle,move|a|{
                    if let Some(w)=a.get_webview_window("main"){show_window(&w);change_mode(&a,"expanded");let _=w.set_focus();}
                    if !alert.is_null()&&alert["alertType"]!="quota_threshold"&&alert["alertType"]!="quota_reset"{
                        tauri::async_runtime::spawn(async move{ai_pulse::services::window_focuser::WindowFocuser.focus(&json!({"id":alert["sessionId"],"provider":alert["provider"],"workspace":alert["workspace"],"title":alert["title"]})).await;});
                    }
                });
            })?;
    TrayIconBuilder::with_id("status")
        .icon(status_icon(false))
        .tooltip("AI Pulse Widget · Claude & AGY Monitor")
        .menu(&tray_menu(app.handle())?)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "pill" => reveal(app, Some("pill"), false),
            "expanded" => reveal(app, Some("expanded"), true),
            "top" => {
                let flag = config(app)["alwaysOnTop"] == false;
                set_always_on_top(flag, app.clone());
                broadcast(app);
            }
            "auto" => {
                let enabled = config(app)["autoHideFullscreen"] == false;
                patch_config(app, json!({"autoHideFullscreen":enabled}), false);
                if !enabled {
                    evaluate_fullscreen(app, Value::Null);
                }
                update_tray(app);
            }
            "manual" => {
                let hide = !app
                    .state::<AppState>()
                    .manual_gaming_hide
                    .load(Ordering::Relaxed);
                toggle_manual(app, hide);
            }
            "browser" => {
                open_external(
                    format!("http://localhost:{}?mode=web", app.state::<AppState>().port),
                    app.clone(),
                );
            }
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if matches!(
                event,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                }
            ) {
                tray_click(tray.app_handle());
            }
        })
        .build(app)?;
    if let Err(err) = app.global_shortcut().register("Alt+Shift+U") {
        eprintln!("No se pudo registrar el atajo Alt+Shift+U: {err}");
    }
    apply_config(app.handle(), cfg);
    for (alert, cfg) in initial_alerts.lock().unwrap().drain(..) {
        show_notification(app.handle(), &alert, &cfg);
    }
    enforce_topmost(&win, &app.state::<AppState>());
    Ok(())
}
fn main() {
    if std::env::args().any(|a| a == "--start-desktop") {
        if let Err(error) = start_electron::launch_desktop() {
            eprintln!("No se pudo iniciar AI Pulse Widget: {error}");
            std::process::exit(1);
        }
        return;
    }
    let headless = std::env::args().any(|a| a == "--headless");
    if headless {
        let running = tauri::async_runtime::block_on(async {
            server::start(server::Core::new(Config::load()?, true)).await
        })
        .expect("error al iniciar el servidor Rust");
        println!(
            "[AI Pulse] Servidor en http://127.0.0.1:{} (ya activo: {})",
            running.port, running.already_running
        );
        if !running.already_running {
            tauri::async_runtime::block_on(async {
                tokio::select! {_=running.wait()=>{},_=tokio::signal::ctrl_c()=>{running.state.write().await.stop();}}
            });
        }
        return;
    }
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(second_instance))
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(
            tauri_plugin_opener::Builder::new()
                .open_js_links_on_click(false)
                .build(),
        )
        .plugin(
            tauri_plugin_autostart::Builder::new()
                .app_name("AI Pulse Widget")
                .build(),
        )
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, _, event| {
                    if event.state != ShortcutState::Pressed {
                        return;
                    }
                    if let Some(w) = app.get_webview_window("main") {
                        if w.is_visible().unwrap_or(false) {
                            app.state::<AppState>()
                                .manual_gaming_hide
                                .store(true, Ordering::Relaxed);
                            hide_window(&w);
                            update_tray(app);
                        } else {
                            reveal(app, None, true);
                        }
                    }
                })
                .build(),
        )
        .invoke_handler(tauri::generate_handler![
            set_mode,
            get_mode,
            set_always_on_top,
            set_opacity,
            open_external,
            copy_text,
            hide_to_tray,
            quit_app
        ])
        .setup(setup_app)
        .build(tauri::generate_context!())
        .expect("error al iniciar Tauri")
        .run(|app, event| {
            if let tauri::RunEvent::Exit = event {
                if let Some(state) = app.try_state::<AppState>() {
                    let _ = app.global_shortcut().unregister_all();
                    save_before_exit(app);
                    tauri::async_runtime::block_on(async {
                        state.backend.write().await.stop();
                    });
                }
            }
        });
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mode_geometry_keeps_pill_and_expanded_margins() {
        let wa = Rect {
            x: -1920.,
            y: 0.,
            width: 1920.,
            height: 1040.,
        };
        let current = Rect {
            x: -740.,
            y: 1000.,
            width: WIDTH,
            height: PILL_H,
        };
        assert_eq!(
            mode_bounds("pill", current, Some((-3000., 2000.)), wa),
            Rect {
                x: -1920.,
                y: 984.,
                width: 736.,
                height: 56.
            }
        );
        assert_eq!(
            mode_bounds("expanded", current, None, wa),
            Rect {
                x: -744.,
                y: 392.,
                width: 736.,
                height: 640.
            }
        );
        assert_eq!(
            mode_bounds("pill", current, None, wa),
            Rect {
                x: -756.,
                y: 16.,
                width: 736.,
                height: 56.
            }
        );
        assert_eq!(mode_bounds("pill", current, Some((-1800., 50.)), wa).y, 50.);
    }
    #[test]
    fn opacity_matches_thresholds() {
        assert_eq!(opacity_target(f64::NAN, 0.5), Some(1.));
        assert_eq!(opacity_target(0.1, 1.), Some(0.4));
        assert_eq!(opacity_target(1., 1.), None);
        assert_eq!(opacity_target(0.503, 0.5), None);
        assert_eq!(opacity_target(0.51, 0.5), Some(0.51));
        assert_eq!(opacity_target(0.999, 0.8), Some(1.));
    }
    #[test]
    fn notifications_have_exact_text_and_utf16_limit() {
        let (title, body) = notification_text(
            &json!({"alertType":"waiting_approval","projectName":"demo","providerLabel":"Claude","title":"Permiso","message":"Hola"}),
        );
        assert_eq!(title, "⚠️ Permiso requerido · demo");
        assert_eq!(body, "Claude: Permiso\nHola");
        assert_eq!(
            notification_text(&json!({"alertType":"quota_reset"})).0,
            "🎁 Reseteo de Cuota Claude"
        );
        assert_eq!(
            notification_text(&json!({"projectName":"demo"})).0,
            "✅ Terminó y espera respuesta · demo"
        );
        let (title, body) = notification_text(
            &json!({"alertType":"quota_threshold","title":"90%","message":"a".repeat(300)}),
        );
        assert_eq!(title, "⚠️ 90%");
        assert_eq!(body.len(), 220);
    }
    #[test]
    fn position_persists_rounded_fixture_without_touching_home() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("fixture.json");
        let mut cfg = Config::load_at(path.clone(), d.path().into(), Some("19877")).unwrap();
        cfg.update_config(&position_patch(-4.5, 5.5));
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(saved["windowPosition"], json!({"x":-4.0,"y":6.0}));
    }
    #[test]
    fn external_urls_are_case_insensitive_and_reject_other_schemes() {
        assert!(valid_external("HTTPS://example.com"));
        assert!(valid_external("http://localhost:19877"));
        for url in ["file:///a", "javascript:alert(1)", "httpsx://a", ""] {
            assert!(!valid_external(url));
        }
    }
    #[test]
    fn tray_icon_matches_js_bgra_bitmap_after_rgba_conversion() {
        let icon = status_icon(false);
        assert_eq!(icon.rgba().len(), 1024);
        assert_eq!(&icon.rgba()[0..4], &[0, 0, 0, 0]);
        let center = (7 * 16 + 7) * 4;
        assert_eq!(&icon.rgba()[center..center + 4], &[16, 185, 129, 255]);
        assert_eq!(
            &status_icon(true).rgba()[center..center + 4],
            &[245, 158, 11, 255]
        );
    }
}
