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
use tauri::{LogicalSize, Manager, PhysicalPosition, State, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_clipboard_manager::ClipboardExt;
use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_opener::OpenerExt;
const WIDTH: f64 = 736.;
const PILL_H: f64 = 56.;
const EXPANDED_H: f64 = 640.;
const MODE_CHANGE_GUARD_MS: u64 = 500;
const POSITION_DEBOUNCE_MS: u64 = 400;
const APP_USER_MODEL_ID: &str = "com.knupson.aipulse";
const APP_DISPLAY_NAME: &str = "AI Pulse Widget";
const AUMID_REG_KEY: &str = r"HKCU\Software\Classes\AppUserModelId\com.knupson.aipulse";
const EMBEDDED_ICON_ICO: &[u8] = include_bytes!("../icons/icon.ico");

#[cfg(windows)]
#[link(name = "shell32")]
extern "system" {
    fn SetCurrentProcessExplicitAppUserModelID(app_id: *const u16) -> i32;
}

fn set_process_aumid(app_id: &str) -> i32 {
    #[cfg(windows)]
    {
        let wide: Vec<u16> = app_id.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe { SetCurrentProcessExplicitAppUserModelID(wide.as_ptr()) }
    }
    #[cfg(not(windows))]
    {
        let _ = app_id;
        0
    }
}

fn home_icon_path(home: &std::path::Path) -> std::path::PathBuf {
    let repo_icon = home.join("assets").join("icon.ico");
    if repo_icon.is_file() {
        return repo_icon;
    }
    let fallback = ai_pulse::paths::data_dir().join("icon.ico");
    if !start_electron::sandbox() && !fallback.is_file() {
        if let Some(parent) = fallback.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&fallback, EMBEDDED_ICON_ICO);
    }
    if fallback.is_file() {
        fallback
    } else {
        repo_icon
    }
}

fn aumid_reg_args(home: &std::path::Path) -> [Vec<String>; 2] {
    let icon = home_icon_path(home);
    [
        vec![
            "add".into(),
            AUMID_REG_KEY.into(),
            "/v".into(),
            "DisplayName".into(),
            "/t".into(),
            "REG_SZ".into(),
            "/d".into(),
            APP_DISPLAY_NAME.into(),
            "/f".into(),
        ],
        vec![
            "add".into(),
            AUMID_REG_KEY.into(),
            "/v".into(),
            "IconUri".into(),
            "/t".into(),
            "REG_SZ".into(),
            "/d".into(),
            icon.to_string_lossy().into_owned(),
            "/f".into(),
        ],
    ]
}

fn register_app_user_model_id(home: &std::path::Path) {
    let _ = set_process_aumid(APP_USER_MODEL_ID);
    #[cfg(windows)]
    if !start_electron::sandbox() {
        for args in aumid_reg_args(home) {
            let refs: Vec<&str> = args.iter().map(String::as_str).collect();
            start_electron::quiet("reg", &refs);
        }
    }
    #[cfg(not(windows))]
    let _ = home;
}

fn busy_port_message(port: u16) -> String {
    format!("Otra instancia de AI Pulse ocupa el puerto {port}")
}

fn is_headless_args(args: impl IntoIterator<Item = impl AsRef<str>>) -> bool {
    args.into_iter().any(|a| a.as_ref() == "--headless")
}

fn should_show_message_box(headless: bool, sandbox: bool, is_test: bool) -> bool {
    !headless && !sandbox && !is_test
}

fn show_error_dialog(message: &str, headless: bool) {
    eprintln!("[AI Pulse] {message}");
    #[cfg(windows)]
    if should_show_message_box(headless, start_electron::sandbox(), cfg!(test)) {
        let wide_msg: Vec<u16> = message.encode_utf16().chain(std::iter::once(0)).collect();
        let wide_title: Vec<u16> = "AI Pulse Widget\0".encode_utf16().collect();
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
            let _ = MessageBoxW(
                None,
                windows::core::PCWSTR(wide_msg.as_ptr()),
                windows::core::PCWSTR(wide_title.as_ptr()),
                MB_OK | MB_ICONERROR,
            );
        }
    }
    #[cfg(not(windows))]
    let _ = headless;
}

fn fatal_exit_with_mode(message: &str, headless: bool) -> ! {
    show_error_dialog(message, headless);
    std::process::exit(1);
}

fn fatal_exit(message: &str) -> ! {
    fatal_exit_with_mode(message, is_headless_args(std::env::args()))
}

#[cfg(test)]
fn load_config_or_error(
    home: Option<std::path::PathBuf>,
    exe: &std::path::Path,
    cwd: &std::path::Path,
    port: Option<&str>,
) -> Result<Config, (i32, String)> {
    let resolved =
        ai_pulse::config::discover_home(home, exe, cwd).map_err(|e| (1, e.to_string()))?;
    Config::load_at(resolved.join("config.json"), resolved, port).map_err(|e| (1, e.to_string()))
}

#[cfg(test)]
fn run_headless_start(
    home: Option<std::path::PathBuf>,
    exe: &std::path::Path,
    cwd: &std::path::Path,
    port: Option<&str>,
) -> Result<server::RunningServer, (i32, String)> {
    let config = load_config_or_error(home, exe, cwd, port)?;
    tauri::async_runtime::block_on(async { server::start(server::Core::new(config, true)).await })
        .map_err(|e| (1, e.to_string()))
}

fn load_runtime_config() -> Config {
    Config::load().unwrap_or_else(|e| fatal_exit(&e.to_string()))
}

struct AppState {
    home: std::path::PathBuf,
    mode: Mutex<String>,
    backend: server::AppState,
    config: Mutex<Value>,
    hidden_by_fullscreen: AtomicBool,
    manual_gaming_hide: AtomicBool,
    visible: AtomicBool,
    loaded_once: AtomicBool,
    last_foreground: Mutex<Option<String>>,
    pill_position: Mutex<Option<(f64, f64)>>,
    mode_changed_at: Mutex<Instant>,
    position_dirty: AtomicBool,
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
fn write_position_to_backend(state: &AppState, patch: &Value) {
    if let Some(obj) = patch.as_object() {
        let mut cfg = state.config.lock().unwrap();
        for (k, v) in obj {
            cfg[k] = v.clone();
        }
    }
    if let Ok(mut core) = state.backend.try_write() {
        core.config.update_config(patch);
    } else {
        tauri::async_runtime::block_on(async {
            let mut core = state.backend.write().await;
            core.config.update_config(patch);
        });
    }
}
fn persist_position(app: &tauri::AppHandle, immediate: bool) {
    let state = app.state::<AppState>();
    let generation = state.position_generation.fetch_add(1, Ordering::Relaxed) + 1;
    let handle = app.clone();
    if immediate {
        tauri::async_runtime::block_on(save_position_generation(handle, generation, true));
        return;
    }
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(POSITION_DEBOUNCE_MS)).await;
        save_position_generation(handle, generation, false).await;
    });
}
async fn save_position_generation(handle: tauri::AppHandle, generation: u64, _immediate: bool) {
    let state = handle.state::<AppState>();
    if state.position_generation.load(Ordering::Relaxed) != generation {
        return;
    }
    if !state.position_dirty.load(Ordering::Relaxed) {
        return;
    }
    let Some(w) = handle.get_webview_window("main") else {
        return;
    };
    let (_, monitors) = window_move_check(&w, &state);
    let specs = monitor_specs(&w);
    let position = *state.pill_position.lock().unwrap();
    let Some((x, y)) = position else {
        return;
    };
    if !position_in_monitors((x, y), &monitors) {
        return;
    }
    let (lx, ly) = physical_to_logical_position((x, y), &specs);
    let patch = position_patch(lx, ly);
    let mut core = state.backend.write().await;
    if state.position_generation.load(Ordering::Relaxed) != generation {
        return;
    }
    if !state.position_dirty.swap(false, Ordering::Relaxed) {
        return;
    }
    if let Some(obj) = patch.as_object() {
        let mut cfg = state.config.lock().unwrap();
        for (k, v) in obj {
            cfg[k] = v.clone();
        }
    }
    core.config.update_config(&patch);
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
#[derive(Clone, Copy, Debug, PartialEq)]
struct MonitorSpec {
    bounds: Rect,
    work_area: Rect,
    scale: f64,
}
#[derive(Clone, Copy, Debug, PartialEq)]
struct ModeLogicalSizes {
    size: LogicalSize<f64>,
    min_size: LogicalSize<f64>,
    max_size: LogicalSize<f64>,
    resizable: bool,
}
fn mode_logical_sizes(mode: &str) -> ModeLogicalSizes {
    if mode == "pill" {
        let size = LogicalSize::new(WIDTH, PILL_H);
        ModeLogicalSizes {
            size,
            min_size: size,
            max_size: size,
            resizable: false,
        }
    } else {
        ModeLogicalSizes {
            size: LogicalSize::new(WIDTH, EXPANDED_H),
            min_size: LogicalSize::new(WIDTH, 380.),
            max_size: LogicalSize::new(WIDTH, 1200.),
            resizable: true,
        }
    }
}
fn apply_mode_logical_sizes(w: &tauri::WebviewWindow, mode: &str, set_current_size: bool) {
    let sizes = mode_logical_sizes(mode);
    let _ = w.set_max_size(None::<LogicalSize<f64>>);
    let _ = w.set_min_size(None::<LogicalSize<f64>>);
    let _ = w.set_resizable(sizes.resizable);
    let _ = w.set_min_size(Some(sizes.min_size));
    let _ = w.set_max_size(Some(sizes.max_size));
    if set_current_size {
        let _ = w.set_size(sizes.size);
    }
}
#[derive(Clone, Copy, Debug)]
struct MoveCheck {
    minimized: bool,
    visible: bool,
    since_mode_change: Duration,
    position: (f64, f64),
}
fn rect_intersection_area(a: Rect, b: Rect) -> f64 {
    if !a.x.is_finite()
        || !a.y.is_finite()
        || !a.width.is_finite()
        || !a.height.is_finite()
        || a.width <= 0.
        || a.height <= 0.
    {
        return 0.;
    }
    let dx = (a.x + a.width).min(b.x + b.width) - a.x.max(b.x);
    let dy = (a.y + a.height).min(b.y + b.height) - a.y.max(b.y);
    if dx > 0. && dy > 0. {
        dx * dy
    } else {
        0.
    }
}
fn rect_in_work_areas(rect: Rect, work_areas: &[Rect]) -> bool {
    work_areas
        .iter()
        .any(|&wa| rect_intersection_area(rect, wa) > 0.)
}
fn position_in_monitors((x, y): (f64, f64), monitors: &[Rect]) -> bool {
    x.is_finite()
        && y.is_finite()
        && rect_in_work_areas(
            Rect {
                x,
                y,
                width: WIDTH,
                height: PILL_H,
            },
            monitors,
        )
}
fn should_persist_before_exit(check: MoveCheck, monitors: &[Rect]) -> bool {
    !check.minimized && check.visible && position_in_monitors(check.position, monitors)
}
fn should_persist_user_move(check: MoveCheck, monitors: &[Rect]) -> bool {
    should_persist_before_exit(check, monitors)
        && check.since_mode_change >= Duration::from_millis(MODE_CHANGE_GUARD_MS)
}
fn valid_scale(scale: f64) -> f64 {
    if scale.is_finite() && scale > 0. {
        scale
    } else {
        1.
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
struct LogicalMonitor {
    bounds: Rect,
    work_area: Rect,
    physical: MonitorSpec,
}
fn logical_monitors(monitors: &[MonitorSpec]) -> Vec<LogicalMonitor> {
    let n = monitors.len();
    if n == 0 {
        return Vec::new();
    }
    let mut placed: Vec<Option<LogicalMonitor>> = vec![None; n];
    let root_idx = monitors
        .iter()
        .position(|m| m.bounds.x == 0. && m.bounds.y == 0.)
        .or_else(|| {
            monitors.iter().position(|m| {
                m.bounds.x <= 0.
                    && m.bounds.x + m.bounds.width > 0.
                    && m.bounds.y <= 0.
                    && m.bounds.y + m.bounds.height > 0.
            })
        })
        .unwrap_or(0);
    let root = monitors[root_idx];
    let s_root = valid_scale(root.scale);
    let root_bounds = Rect {
        x: root.bounds.x / s_root,
        y: root.bounds.y / s_root,
        width: root.bounds.width / s_root,
        height: root.bounds.height / s_root,
    };
    let root_wa = Rect {
        x: root_bounds.x + (root.work_area.x - root.bounds.x) / s_root,
        y: root_bounds.y + (root.work_area.y - root.bounds.y) / s_root,
        width: root.work_area.width / s_root,
        height: root.work_area.height / s_root,
    };
    placed[root_idx] = Some(LogicalMonitor {
        bounds: root_bounds,
        work_area: root_wa,
        physical: root,
    });
    while placed.iter().any(Option::is_none) {
        let mut best: Option<(usize, LogicalMonitor, (i32, f64, f64))> = None;
        for u_idx in 0..n {
            if placed[u_idx].is_some() {
                continue;
            }
            let u = monitors[u_idx].bounds;
            for p in placed.iter().flatten() {
                let b = p.physical.bounds;
                let gx = if u.x >= b.x + b.width {
                    u.x - (b.x + b.width)
                } else if u.x + u.width <= b.x {
                    b.x - (u.x + u.width)
                } else {
                    0.
                };
                let gy = if u.y >= b.y + b.height {
                    u.y - (b.y + b.height)
                } else if u.y + u.height <= b.y {
                    b.y - (u.y + u.height)
                } else {
                    0.
                };
                let ov_y = ((u.y + u.height).min(b.y + b.height) - u.y.max(b.y)).max(0.);
                let ov_x = ((u.x + u.width).min(b.x + b.width) - u.x.max(b.x)).max(0.);
                let shared_edge = (gx <= 1. && ov_y > 0.) || (gy <= 1. && ov_x > 0.);
                let overlap = if gx <= 1. && ov_y > 0. {
                    ov_y
                } else if gy <= 1. && ov_x > 0. {
                    ov_x
                } else {
                    0.
                };
                let key = (if shared_edge { 1 } else { 0 }, -(gx + gy), overlap);
                let replace = best.as_ref().is_none_or(|(_, _, cur)| {
                    key.partial_cmp(cur) == Some(std::cmp::Ordering::Greater)
                });
                if replace {
                    best = Some((u_idx, *p, key));
                }
            }
        }
        let Some((u_idx, p, _)) = best else {
            break;
        };
        let u = monitors[u_idx];
        let s = valid_scale(u.scale);
        let w = u.bounds.width / s;
        let h = u.bounds.height / s;
        let pb = p.physical.bounds;
        let lx = if u.bounds.x >= pb.x + pb.width - 1. {
            p.bounds.x + p.bounds.width + (u.bounds.x - (pb.x + pb.width)) / s
        } else if u.bounds.x + u.bounds.width <= pb.x + 1. {
            p.bounds.x - w + ((u.bounds.x + u.bounds.width) - pb.x) / s
        } else {
            p.bounds.x + (u.bounds.x - pb.x) / s
        };
        let ly = if u.bounds.y >= pb.y + pb.height - 1. {
            p.bounds.y + p.bounds.height + (u.bounds.y - (pb.y + pb.height)) / s
        } else if u.bounds.y + u.bounds.height <= pb.y + 1. {
            p.bounds.y - h + ((u.bounds.y + u.bounds.height) - pb.y) / s
        } else {
            p.bounds.y + (u.bounds.y - pb.y) / s
        };
        let bounds = Rect {
            x: lx,
            y: ly,
            width: w,
            height: h,
        };
        let work_area = Rect {
            x: lx + (u.work_area.x - u.bounds.x) / s,
            y: ly + (u.work_area.y - u.bounds.y) / s,
            width: u.work_area.width / s,
            height: u.work_area.height / s,
        };
        placed[u_idx] = Some(LogicalMonitor {
            bounds,
            work_area,
            physical: u,
        });
    }
    placed.into_iter().flatten().collect()
}
fn monitor_for_physical_point(
    (px, py): (f64, f64),
    monitors: &[LogicalMonitor],
) -> Option<LogicalMonitor> {
    if let Some(m) = monitors.iter().copied().find(|m| {
        px >= m.physical.bounds.x
            && px < m.physical.bounds.x + m.physical.bounds.width
            && py >= m.physical.bounds.y
            && py < m.physical.bounds.y + m.physical.bounds.height
    }) {
        return Some(m);
    }
    let work_areas: Vec<Rect> = monitors.iter().map(|m| m.physical.work_area).collect();
    let rect = Rect {
        x: px,
        y: py,
        width: WIDTH,
        height: PILL_H,
    };
    let idx = best_monitor_index(&work_areas, rect)?;
    monitors.get(idx).copied()
}
fn physical_to_logical_position((px, py): (f64, f64), monitors: &[MonitorSpec]) -> (f64, f64) {
    let log_mons = logical_monitors(monitors);
    if let Some(m) = monitor_for_physical_point((px, py), &log_mons) {
        let s = valid_scale(m.physical.scale);
        return (
            m.bounds.x + (px - m.physical.bounds.x) / s,
            m.bounds.y + (py - m.physical.bounds.y) / s,
        );
    }
    (px, py)
}
fn logical_rect(r: Rect, scale: f64) -> Rect {
    let s = valid_scale(scale);
    Rect {
        x: r.x / s,
        y: r.y / s,
        width: r.width / s,
        height: r.height / s,
    }
}
fn resolve_initial_pill_bounds(
    saved_logical: Option<(f64, f64)>,
    default_mon: MonitorSpec,
    monitors: &[MonitorSpec],
) -> Rect {
    let current = Rect {
        x: 0.,
        y: 0.,
        width: WIDTH,
        height: PILL_H,
    };
    if let Some((raw_x, raw_y)) = saved_logical.filter(|(x, y)| x.is_finite() && y.is_finite()) {
        let (lx, ly) = (js_round(raw_x), js_round(raw_y));
        let log_mons = logical_monitors(monitors);
        let logical_was: Vec<Rect> = log_mons.iter().map(|m| m.work_area).collect();
        let pill_log = Rect {
            x: lx,
            y: ly,
            width: WIDTH,
            height: PILL_H,
        };
        if rect_in_work_areas(pill_log, &logical_was) {
            let log_mon = best_monitor_index(&logical_was, pill_log)
                .and_then(|idx| log_mons.get(idx).copied())
                .unwrap_or_else(|| {
                    let s = valid_scale(default_mon.scale);
                    LogicalMonitor {
                        bounds: logical_rect(default_mon.bounds, s),
                        work_area: logical_rect(default_mon.work_area, s),
                        physical: default_mon,
                    }
                });
            let mon = log_mon.physical;
            let s = valid_scale(mon.scale);
            let phys_pos = (
                (mon.bounds.x + (lx - log_mon.bounds.x) * s).round(),
                (mon.bounds.y + (ly - log_mon.bounds.y) * s).round(),
            );
            return mode_bounds_scaled("pill", current, Some(phys_pos), mon.work_area, s);
        }
    }
    mode_bounds_scaled(
        "pill",
        current,
        None,
        default_mon.work_area,
        default_mon.scale,
    )
}
fn record_user_move_position(
    check: MoveCheck,
    monitors: &[Rect],
    pill_position: &mut Option<(f64, f64)>,
    dirty: &AtomicBool,
) -> bool {
    if should_persist_user_move(check, monitors) {
        *pill_position = Some(check.position);
        dirty.store(true, Ordering::Relaxed);
        true
    } else {
        false
    }
}
fn record_mode_transition_position(
    from_mode: &str,
    to_mode: &str,
    check: MoveCheck,
    monitors: &[MonitorSpec],
    pill_position: &mut Option<(f64, f64)>,
    mut persist_immediate: impl FnMut(Value),
) -> bool {
    let work_areas: Vec<Rect> = monitors.iter().map(|m| m.work_area).collect();
    if from_mode == "pill"
        && to_mode == "expanded"
        && should_persist_before_exit(check, &work_areas)
    {
        *pill_position = Some(check.position);
        let (lx, ly) = physical_to_logical_position(check.position, monitors);
        persist_immediate(position_patch(lx, ly));
        return true;
    }
    false
}
fn flush_exit_position(
    dirty: &AtomicBool,
    pill_position: Option<(f64, f64)>,
    _check: MoveCheck,
    monitors: &[MonitorSpec],
    mut persist: impl FnMut(Value),
) -> bool {
    if !dirty.load(Ordering::Relaxed) {
        return false;
    }
    let Some((x, y)) = pill_position else {
        return false;
    };
    let work_areas: Vec<Rect> = monitors.iter().map(|m| m.work_area).collect();
    if !position_in_monitors((x, y), &work_areas) {
        return false;
    }
    if !dirty.swap(false, Ordering::Relaxed) {
        return false;
    }
    let (lx, ly) = physical_to_logical_position((x, y), monitors);
    persist(position_patch(lx, ly));
    true
}
fn monitor_specs(w: &tauri::WebviewWindow) -> Vec<MonitorSpec> {
    w.available_monitors()
        .unwrap_or_default()
        .iter()
        .map(|m| MonitorSpec {
            bounds: monitor_rect(m, false),
            work_area: monitor_rect(m, true),
            scale: m.scale_factor(),
        })
        .collect()
}
fn window_move_check(w: &tauri::WebviewWindow, state: &AppState) -> (MoveCheck, Vec<Rect>) {
    let b = bounds(w);
    let visible = w.is_visible().unwrap_or(false)
        && state.visible.load(Ordering::Relaxed)
        && !state.hidden_by_fullscreen.load(Ordering::Relaxed)
        && !state.manual_gaming_hide.load(Ordering::Relaxed);
    let minimized = w.is_minimized().unwrap_or(false);
    let since_mode_change = state.mode_changed_at.lock().unwrap().elapsed();
    let monitors = w
        .available_monitors()
        .unwrap_or_default()
        .iter()
        .map(|m| monitor_rect(m, true))
        .collect();
    (
        MoveCheck {
            minimized,
            visible,
            since_mode_change,
            position: (b.x, b.y),
        },
        monitors,
    )
}
fn monitor_rect(m: &tauri::Monitor, work: bool) -> Rect {
    if work {
        let r = m.work_area();
        Rect {
            x: r.position.x as f64,
            y: r.position.y as f64,
            width: r.size.width as f64,
            height: r.size.height as f64,
        }
    } else {
        Rect {
            x: m.position().x as f64,
            y: m.position().y as f64,
            width: m.size().width as f64,
            height: m.size().height as f64,
        }
    }
}
fn best_monitor_index(monitors: &[Rect], r: Rect) -> Option<usize> {
    monitors
        .iter()
        .enumerate()
        .max_by(|(_, a), (_, b)| {
            let score = |b: &Rect| {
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
        .map(|(i, _)| i)
}
fn matching_monitor(w: &tauri::WebviewWindow, r: Rect) -> Option<tauri::Monitor> {
    let list = w.available_monitors().ok()?;
    let rects: Vec<Rect> = list.iter().map(|m| monitor_rect(m, false)).collect();
    let idx = best_monitor_index(&rects, r)?;
    list.into_iter().nth(idx)
}
fn bounds(w: &tauri::WebviewWindow) -> Rect {
    let p = w.outer_position().unwrap_or_default();
    let size = w.outer_size().unwrap_or_default();
    Rect {
        x: p.x as f64,
        y: p.y as f64,
        width: size.width as f64,
        height: size.height as f64,
    }
}
#[cfg(test)]
fn mode_bounds(mode: &str, current: Rect, pill: Option<(f64, f64)>, wa: Rect) -> Rect {
    mode_bounds_scaled(mode, current, pill, wa, 1.)
}
fn mode_bounds_scaled(
    mode: &str,
    current: Rect,
    pill: Option<(f64, f64)>,
    wa: Rect,
    scale: f64,
) -> Rect {
    let s = if scale.is_finite() && scale > 0. {
        scale
    } else {
        1.
    };
    let width = (WIDTH * s).round();
    let pill_h = (PILL_H * s).round();
    let exp_h = (EXPANDED_H * s).round();
    let margin_x = (20. * s).round();
    let margin_y = (16. * s).round();
    let pad = (8. * s).round();
    let (mut x, mut y) = pill.unwrap_or((wa.x + wa.width - width - margin_x, wa.y + margin_y));
    if mode == "pill" {
        x = x.min(wa.x + wa.width - width).max(wa.x);
        y = y.min(wa.y + wa.height - pill_h).max(wa.y);
        Rect {
            x,
            y,
            width,
            height: pill_h,
        }
    } else {
        x = current.x;
        y = current.y;
        if x < wa.x + pad {
            x = wa.x + pad;
        }
        if x + width > wa.x + wa.width - pad {
            x = wa.x + wa.width - width - pad;
        }
        if y + exp_h > wa.y + wa.height - pad {
            y = (wa.y + wa.height - exp_h - pad).max(wa.y + pad);
        }
        Rect {
            x,
            y,
            width,
            height: exp_h,
        }
    }
}
fn change_mode(app: &tauri::AppHandle, mode: &str) -> String {
    let state = app.state::<AppState>();
    let Some(w) = app.get_webview_window("main") else {
        return state.mode.lock().unwrap().clone();
    };
    let current = bounds(&w);
    let (check, _) = window_move_check(&w, &state);
    let specs = monitor_specs(&w);
    let prev_mode = state.mode.lock().unwrap().clone();
    {
        let mut pill_pos = state.pill_position.lock().unwrap();
        record_mode_transition_position(
            &prev_mode,
            mode,
            MoveCheck {
                position: (current.x, current.y),
                ..check
            },
            &specs,
            &mut pill_pos,
            |patch| {
                state.position_dirty.store(false, Ordering::Relaxed);
                write_position_to_backend(&state, &patch);
            },
        );
    }
    *state.mode.lock().unwrap() = mode.into();
    *state.mode_changed_at.lock().unwrap() = Instant::now();
    state.position_generation.fetch_add(1, Ordering::Relaxed);
    if let Some(mon) = matching_monitor(&w, current) {
        let scale = mon.scale_factor();
        let target = mode_bounds_scaled(
            mode,
            current,
            *state.pill_position.lock().unwrap(),
            monitor_rect(&mon, true),
            scale,
        );
        apply_mode_logical_sizes(&w, mode, true);
        let _ = w.set_position(PhysicalPosition::new(
            target.x.round() as i32,
            target.y.round() as i32,
        ));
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
    if ai_pulse::security::is_elevated() {
        ai_pulse::security::open_url_unelevated(raw).is_ok()
    } else {
        app.opener().open_url(raw, None::<&str>).is_ok()
    }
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
fn fullscreen_reference_rect(pill_position: Option<(f64, f64)>, current_bounds: Rect) -> Rect {
    let width = if current_bounds.width > 0. {
        current_bounds.width
    } else {
        WIDTH
    };
    let height = if current_bounds.height > 0. {
        current_bounds.height
    } else {
        PILL_H
    };
    match pill_position {
        Some((x, y)) => Rect {
            x,
            y,
            width,
            height,
        },
        None => Rect {
            x: current_bounds.x,
            y: current_bounds.y,
            width,
            height,
        },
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
    let reference = fullscreen_reference_rect(pos, b);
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
        "pair_request" => field("title").to_owned(),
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
    let title = if alert["unverifiedHook"] == true {
        format!("[no verificado] {title}")
    } else {
        title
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
    let icon = home_icon_path(&app.state::<AppState>().home);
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
fn stop_backend(backend: &server::AppState) {
    tauri::async_runtime::block_on(async {
        backend.write().await.stop();
        tokio::task::yield_now().await;
    });
}
trait WindowControlOps {
    fn set_mode(&mut self, mode: &str);
    fn ensure_topmost(&mut self);
    fn hide(&mut self);
    fn quit(&mut self);
    fn reload(&mut self);
    fn unregister_shortcuts(&mut self);
    fn save_before_exit(&mut self);
    fn backend(&self) -> &server::AppState;
    fn restart(&mut self);
}
fn dispatch_window_control(body: &Value, ops: &mut impl WindowControlOps) {
    if let Some(mode) = body["mode"]
        .as_str()
        .filter(|m| ["pill", "expanded"].contains(m))
    {
        ops.set_mode(mode);
    }
    match body["action"].as_str().unwrap_or("") {
        "ensureTopmost" => ops.ensure_topmost(),
        "hide" => ops.hide(),
        "quit" => {
            ops.save_before_exit();
            ops.quit();
        }
        "shutdown" => {
            ops.unregister_shortcuts();
            ops.save_before_exit();
            stop_backend(ops.backend());
            ops.quit();
        }
        "reload" => ops.reload(),
        "relaunch" => {
            ops.unregister_shortcuts();
            ops.save_before_exit();
            stop_backend(ops.backend());
            ops.restart();
        }
        _ => {}
    }
}
struct AppWindowControlOps<'a> {
    app: &'a tauri::AppHandle,
    w: tauri::WebviewWindow,
    backend: server::AppState,
}
impl WindowControlOps for AppWindowControlOps<'_> {
    fn set_mode(&mut self, mode: &str) {
        change_mode(self.app, mode);
    }
    fn ensure_topmost(&mut self) {
        enforce_topmost(&self.w, &self.app.state::<AppState>());
        delayed_topmost(self.app, 80);
        delayed_topmost(self.app, 300);
    }
    fn hide(&mut self) {
        hide_window(&self.w);
    }
    fn quit(&mut self) {
        let app = self.app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            app.exit(0);
        });
    }
    fn reload(&mut self) {
        let _ = self.w.eval("location.reload()");
    }
    fn unregister_shortcuts(&mut self) {
        let _ = self.app.global_shortcut().unregister_all();
    }
    fn save_before_exit(&mut self) {
        save_before_exit(self.app);
    }
    fn backend(&self) -> &server::AppState {
        &self.backend
    }
    fn restart(&mut self) {
        self.app.restart();
    }
}
fn window_control(app: &tauri::AppHandle, body: &Value) {
    let Some(w) = app.get_webview_window("main") else {
        return;
    };
    let backend = app.state::<AppState>().backend.clone();
    let mut ops = AppWindowControlOps { app, w, backend };
    dispatch_window_control(body, &mut ops);
}
fn save_before_exit(app: &tauri::AppHandle) {
    let state = app.state::<AppState>();
    state.position_generation.fetch_add(1, Ordering::Relaxed);
    let Some(w) = app.get_webview_window("main") else {
        return;
    };
    let (check, _) = window_move_check(&w, &state);
    let specs = monitor_specs(&w);
    let pos = *state.pill_position.lock().unwrap();
    flush_exit_position(&state.position_dirty, pos, check, &specs, |patch| {
        write_position_to_backend(&state, &patch);
    });
}
const WM_CLOSE_MSG: u32 = 0x0010;
const WM_QUERYENDSESSION_MSG: u32 = 0x0011;
const WM_ENDSESSION_MSG: u32 = 0x0016;
fn is_close_or_session_end_message(msg: u32, wparam: usize) -> bool {
    match msg {
        WM_CLOSE_MSG | WM_QUERYENDSESSION_MSG => true,
        WM_ENDSESSION_MSG => wparam != 0,
        _ => false,
    }
}
#[cfg(windows)]
static PREV_MAIN_WNDPROC: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
#[cfg(windows)]
static MAIN_CLOSE_CALLBACK: Mutex<Option<Arc<dyn Fn() + Send + Sync>>> = Mutex::new(None);
#[cfg(windows)]
unsafe extern "system" fn main_window_proc(
    hwnd: windows::Win32::Foundation::HWND,
    msg: u32,
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    if is_close_or_session_end_message(msg, wparam.0) {
        let cb = MAIN_CLOSE_CALLBACK.lock().unwrap().clone();
        if let Some(cb) = cb {
            cb();
        }
    }
    let prev = PREV_MAIN_WNDPROC.load(Ordering::Relaxed);
    if prev != 0 {
        let proc_fn: windows::Win32::UI::WindowsAndMessaging::WNDPROC =
            Some(std::mem::transmute(prev));
        windows::Win32::UI::WindowsAndMessaging::CallWindowProcW(proc_fn, hwnd, msg, wparam, lparam)
    } else {
        windows::Win32::UI::WindowsAndMessaging::DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}
fn install_close_session_hook(w: &tauri::WebviewWindow, on_close: Arc<dyn Fn() + Send + Sync>) {
    #[cfg(windows)]
    if let Ok(hwnd) = w.hwnd() {
        *MAIN_CLOSE_CALLBACK.lock().unwrap() = Some(on_close);
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{SetWindowLongPtrW, GWLP_WNDPROC};
            let prev = SetWindowLongPtrW(
                windows::Win32::Foundation::HWND(hwnd.0),
                GWLP_WNDPROC,
                main_window_proc as *const () as usize as isize,
            );
            if prev != 0 {
                PREV_MAIN_WNDPROC.store(prev, Ordering::Relaxed);
            }
        }
    }
    #[cfg(not(windows))]
    let _ = (w, on_close);
}
/// Qué hacer cuando WebView2 avisa que se cayó un proceso suyo.
#[derive(Debug, PartialEq, Eq)]
enum WebviewFailureAction {
    /// Se cayó el proceso principal: la ventana queda negra y sólo se arregla reiniciando.
    Relaunch,
    /// Se cayó o se colgó la página: alcanza con recargarla.
    Reload,
    /// GPU, utilidades, etc.: WebView2 los vuelve a levantar solo.
    Ignore,
}

/// Máximo de reinicios por caída de WebView2 dentro de la ventana, para no entrar en un bucle
/// si se cae en cada arranque.
const WEBVIEW_RELAUNCH_LIMIT: usize = 3;
const WEBVIEW_RELAUNCH_WINDOW_SECS: u64 = 600;

/// `kind` es COREWEBVIEW2_PROCESS_FAILED_KIND: 0 browser, 1 render exited, 2 render unresponsive.
fn webview_failure_action(kind: i32, recent_relaunches: &[u64], now: u64) -> WebviewFailureAction {
    match kind {
        0 => {
            let recent = recent_relaunches
                .iter()
                .filter(|t| **t <= now && now - **t < WEBVIEW_RELAUNCH_WINDOW_SECS)
                .count();
            if recent < WEBVIEW_RELAUNCH_LIMIT {
                WebviewFailureAction::Relaunch
            } else {
                WebviewFailureAction::Ignore
            }
        }
        1 | 2 => WebviewFailureAction::Reload,
        _ => WebviewFailureAction::Ignore,
    }
}

/// Elevado, el registro va al lado del exe (Program Files, sólo Administradores, como
/// config.json): en la carpeta del usuario, un enlace haría escribir al widget elevado donde
/// quisiera otro proceso. Sin elevar no hay frontera que cruzar.
fn webview_relaunch_log() -> Option<std::path::PathBuf> {
    if ai_pulse::security::is_elevated() {
        Some(std::env::current_exe().ok()?.parent()?.join("webview-relaunches.txt"))
    } else {
        Some(ai_pulse::paths::data_dir().join("webview-relaunches.txt"))
    }
}

fn read_webview_relaunches() -> Vec<u64> {
    webview_relaunch_log()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.trim().parse().ok())
        .collect()
}

/// Devuelve false si no se pudo anotar: entonces no se reinicia, para no arriesgar un bucle.
fn record_webview_relaunch(previous: &[u64], now: u64) -> bool {
    let mut keep: Vec<String> = previous
        .iter()
        .filter(|t| **t <= now && now - **t < WEBVIEW_RELAUNCH_WINDOW_SECS)
        .map(u64::to_string)
        .collect();
    keep.push(now.to_string());
    webview_relaunch_log().is_some_and(|p| std::fs::write(p, keep.join("\n")).is_ok())
}

/// Si el WebView2 se cae (p. ej. por una DLL inyectada, como RivaTuner), la ventana quedaba
/// como un rectángulo negro hasta reiniciar a mano. Esto la recupera sola.
fn install_webview_crash_recovery(win: &tauri::WebviewWindow) {
    #[cfg(windows)]
    {
        let app = win.app_handle().clone();
        let _ = win.with_webview(move |wv| unsafe {
            use webview2_com::{
                Microsoft::Web::WebView2::Win32::COREWEBVIEW2_PROCESS_FAILED_KIND,
                ProcessFailedEventHandler,
            };
            let Ok(core) = wv.controller().CoreWebView2() else {
                return;
            };
            let handler = ProcessFailedEventHandler::create(Box::new(move |_, args| {
                let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
                if let Some(args) = args {
                    let _ = args.ProcessFailedKind(&mut kind);
                }
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                let recent = read_webview_relaunches();
                let action = webview_failure_action(kind.0, &recent, now);
                eprintln!("[AI Pulse] WebView2 falló (kind {}): {action:?}", kind.0);
                match action {
                    WebviewFailureAction::Relaunch => {
                        if record_webview_relaunch(&recent, now) {
                            window_control(&app, &json!({"action": "relaunch"}));
                        } else {
                            eprintln!("[AI Pulse] No se pudo anotar el reinicio de WebView2: no se reinicia");
                        }
                    }
                    WebviewFailureAction::Reload => {
                        if let Some(w) = app.get_webview_window("main") {
                            let _ = w.reload();
                        }
                    }
                    WebviewFailureAction::Ignore => {}
                }
                Ok(())
            }));
            let mut token = 0i64;
            let _ = core.add_ProcessFailed(&handler, &mut token);
        });
    }
    #[cfg(not(windows))]
    let _ = win;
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
    let loaded_cfg = load_runtime_config();
    let home = loaded_cfg.home.clone();
    register_app_user_model_id(&home);
    let initial_alerts = Arc::new(Mutex::new(Vec::<(Value, Value)>::new()));
    let pending = initial_alerts.clone();
    let mut core = server::Core::new(loaded_cfg, false);
    core.is_renderer_visible = Some(Arc::new(|| false));
    core.on_alert = Some(Arc::new(move |alert, cfg| {
        pending.lock().unwrap().push((alert.clone(), cfg.clone()))
    }));
    let running = match tauri::async_runtime::block_on(server::start(core)) {
        Ok(r) => r,
        Err(err) => fatal_exit(&err.to_string()),
    };
    if running.already_running {
        fatal_exit(&busy_port_message(running.port));
    }
    let cfg =
        tauri::async_runtime::block_on(async { running.state.read().await.config.value.clone() });
    let port = running.port;
    app.manage(AppState {
        home,
        mode: Mutex::new("pill".into()),
        backend: running.state.clone(),
        config: Mutex::new(cfg.clone()),
        hidden_by_fullscreen: AtomicBool::new(false),
        manual_gaming_hide: AtomicBool::new(false),
        visible: AtomicBool::new(false),
        loaded_once: AtomicBool::new(false),
        last_foreground: Mutex::new(None),
        pill_position: Mutex::new(None),
        mode_changed_at: Mutex::new(Instant::now()),
        position_dirty: AtomicBool::new(false),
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
    .initialization_script(preload::initialization_script(
        &tauri::async_runtime::block_on(async {
            running.state.read().await.local_ui_token.clone()
        }),
        &origin,
    ))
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
    install_webview_crash_recovery(&win);
    let close_hook_handle = app.handle().clone();
    install_close_session_hook(
        &win,
        Arc::new(move || {
            save_before_exit(&close_hook_handle);
        }),
    );
    if let Some(primary) = win.primary_monitor()? {
        let specs = monitor_specs(&win);
        let default_mon = MonitorSpec {
            bounds: monitor_rect(&primary, false),
            work_area: monitor_rect(&primary, true),
            scale: primary.scale_factor(),
        };
        let saved_logical = cfg["windowPosition"]["x"]
            .as_f64()
            .zip(cfg["windowPosition"]["y"].as_f64());
        let target = resolve_initial_pill_bounds(saved_logical, default_mon, &specs);
        *app.state::<AppState>().pill_position.lock().unwrap() = Some((target.x, target.y));
        *app.state::<AppState>().mode_changed_at.lock().unwrap() = Instant::now();
        apply_mode_logical_sizes(&win, "pill", true);
        let _ = win.set_position(PhysicalPosition::new(
            target.x.round() as i32,
            target.y.round() as i32,
        ));
    }
    let window_handle = app.handle().clone();
    win.on_window_event(move |event| {
        let state = window_handle.state::<AppState>();
        match event {
            tauri::WindowEvent::Moved(_) => {
                if let Some(w) = window_handle.get_webview_window("main") {
                    let (check, monitors) = window_move_check(&w, &state);
                    let mut pill_pos = state.pill_position.lock().unwrap();
                    if record_user_move_position(
                        check,
                        &monitors,
                        &mut pill_pos,
                        &state.position_dirty,
                    ) {
                        drop(pill_pos);
                        persist_position(&window_handle, false);
                    }
                }
            }
            tauri::WindowEvent::ScaleFactorChanged { .. } => {
                if let Some(w) = window_handle.get_webview_window("main") {
                    let mode = state.mode.lock().unwrap().clone();
                    apply_mode_logical_sizes(&w, &mode, mode == "pill");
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
                    if !alert.is_null()&&alert["alertType"]!="quota_threshold"&&alert["alertType"]!="quota_reset"&&alert["alertType"]!="pair_request"{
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
                let backend = app.state::<AppState>().backend.clone();
                let code = tauri::async_runtime::block_on(async {
                    backend
                        .write()
                        .await
                        .issue_browser_code(chrono::Utc::now().timestamp_millis())
                });
                open_external(
                    format!(
                        "http://localhost:{}?mode=web#code={code}",
                        app.state::<AppState>().port
                    ),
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
    ai_pulse::security::scrub_environment(ai_pulse::security::is_elevated());
    if std::env::args().any(|a| a == "--start-desktop") {
        if let Err(error) = start_electron::launch_desktop() {
            eprintln!("No se pudo iniciar AI Pulse Widget: {error}");
            std::process::exit(1);
        }
        return;
    }
    let headless = is_headless_args(std::env::args());
    if headless {
        let running = match Config::load()
            .map_err(|e| (1, e.to_string()))
            .and_then(|config| {
                tauri::async_runtime::block_on(async {
                    server::start(server::Core::new(config, true)).await
                })
                .map_err(|e| (1, e.to_string()))
            }) {
            Ok(r) => r,
            Err((code, msg)) => {
                eprintln!("[AI Pulse] {msg}");
                std::process::exit(code.max(1));
            }
        };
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
    if let Err(err) = ai_pulse::config::resolve_home() {
        fatal_exit(&err.to_string());
    }
    let _ = set_process_aumid(APP_USER_MODEL_ID);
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
                    stop_backend(&state.backend);
                }
            }
        });
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn webview_browser_crash_relaunches_until_limit() {
        let now = 10_000;
        assert_eq!(webview_failure_action(0, &[], now), WebviewFailureAction::Relaunch);
        let three_recent = [now - 10, now - 100, now - 500];
        assert_eq!(webview_failure_action(0, &three_recent, now), WebviewFailureAction::Ignore);
        let future = [now + 10, now + 100, now + 500];
        assert_eq!(webview_failure_action(0, &future, now), WebviewFailureAction::Relaunch);
        let old = [now - 700, now - 800, now - 900];
        assert_eq!(webview_failure_action(0, &old, now), WebviewFailureAction::Relaunch);
    }
    #[test]
    fn webview_render_failure_reloads_and_others_are_ignored() {
        assert_eq!(webview_failure_action(1, &[], 0), WebviewFailureAction::Reload);
        assert_eq!(webview_failure_action(2, &[], 0), WebviewFailureAction::Reload);
        for kind in [3, 4, 5, 6, 7, 8] {
            assert_eq!(webview_failure_action(kind, &[], 0), WebviewFailureAction::Ignore);
        }
    }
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
    fn skip_comment_or_literal(bytes: &[u8], i: usize) -> Option<usize> {
        if bytes.get(i..i + 2) == Some(b"//") {
            let mut j = i + 2;
            while j < bytes.len() && bytes[j] != b'\n' {
                j += 1;
            }
            return Some(j);
        }
        if bytes.get(i..i + 2) == Some(b"/*") {
            let mut j = i + 2;
            let mut depth = 1usize;
            while j < bytes.len() && depth > 0 {
                if bytes.get(j..j + 2) == Some(b"/*") {
                    depth += 1;
                    j += 2;
                } else if bytes.get(j..j + 2) == Some(b"*/") {
                    depth -= 1;
                    j += 2;
                } else {
                    j += 1;
                }
            }
            return Some(j);
        }
        if bytes.get(i) == Some(&b'r') || bytes.get(i..i + 2) == Some(b"br") {
            let start = if bytes.get(i) == Some(&b'b') {
                i + 2
            } else {
                i + 1
            };
            let mut hashes = 0usize;
            while bytes.get(start + hashes) == Some(&b'#') {
                hashes += 1;
            }
            if bytes.get(start + hashes) == Some(&b'"') {
                let mut j = start + hashes + 1;
                while j < bytes.len() {
                    if bytes[j] == b'"'
                        && bytes
                            .get(j + 1..j + 1 + hashes)
                            .is_some_and(|s| s.iter().all(|&b| b == b'#'))
                    {
                        return Some(j + 1 + hashes);
                    }
                    j += 1;
                }
                return Some(bytes.len());
            }
        }
        if bytes.get(i) == Some(&b'"') {
            let mut j = i + 1;
            while j < bytes.len() {
                if bytes[j] == b'\\' {
                    j = (j + 2).min(bytes.len());
                } else if bytes[j] == b'"' {
                    return Some(j + 1);
                } else {
                    j += 1;
                }
            }
            return Some(bytes.len());
        }
        if bytes.get(i) == Some(&b'\'') {
            if bytes.get(i + 1) == Some(&b'\\') {
                let mut j = i + 3;
                while j < bytes.len() && j <= i + 10 {
                    if bytes[j] == b'\'' {
                        return Some(j + 1);
                    }
                    j += 1;
                }
            } else if bytes.get(i + 2) == Some(&b'\'') {
                return Some(i + 3);
            }
        }
        None
    }

    fn strip_cfg_test_items(src: &str) -> String {
        let bytes = src.as_bytes();
        let mut out = String::with_capacity(src.len());
        let mut last = 0usize;
        let mut i = 0usize;
        let marker = b"#[cfg(test)]";
        while i < bytes.len() {
            if let Some(next) = skip_comment_or_literal(bytes, i) {
                i = next;
                continue;
            }
            if bytes.get(i..i + marker.len()) == Some(marker) {
                out.push_str(&src[last..i]);
                i += marker.len();
                loop {
                    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                        i += 1;
                    }
                    if let Some(next) = skip_comment_or_literal(bytes, i) {
                        i = next;
                        continue;
                    }
                    if bytes.get(i..i + 2) == Some(b"#[") {
                        let mut depth = 0usize;
                        while i < bytes.len() {
                            if let Some(next) = skip_comment_or_literal(bytes, i) {
                                i = next;
                                continue;
                            }
                            if bytes[i] == b'[' {
                                depth += 1;
                            } else if bytes[i] == b']' {
                                depth = depth.saturating_sub(1);
                                if depth == 0 {
                                    i += 1;
                                    break;
                                }
                            }
                            i += 1;
                        }
                        continue;
                    }
                    break;
                }
                let mut paren_depth = 0usize;
                let mut bracket_depth = 0usize;
                let mut brace_depth = 0usize;
                let mut saw_brace = false;
                while i < bytes.len() {
                    if let Some(next) = skip_comment_or_literal(bytes, i) {
                        i = next;
                        continue;
                    }
                    match bytes[i] {
                        b'(' if !saw_brace => {
                            paren_depth += 1;
                            i += 1;
                        }
                        b')' if !saw_brace => {
                            paren_depth = paren_depth.saturating_sub(1);
                            i += 1;
                        }
                        b'[' if !saw_brace => {
                            bracket_depth += 1;
                            i += 1;
                        }
                        b']' if !saw_brace => {
                            bracket_depth = bracket_depth.saturating_sub(1);
                            i += 1;
                        }
                        b';' | b',' if !saw_brace && paren_depth == 0 && bracket_depth == 0 => {
                            i += 1;
                            break;
                        }
                        b'{' if paren_depth == 0 && bracket_depth == 0 => {
                            saw_brace = true;
                            brace_depth += 1;
                            i += 1;
                        }
                        b'}' if saw_brace => {
                            brace_depth = brace_depth.saturating_sub(1);
                            i += 1;
                            if brace_depth == 0 {
                                break;
                            }
                        }
                        _ => {
                            i += 1;
                        }
                    }
                }
                last = i;
                continue;
            }
            i += 1;
        }
        out.push_str(&src[last..]);
        out
    }

    #[test]
    fn task9_no_compile_time_manifest_dir_in_production_code_and_embedded_icon_present() {
        assert!(!EMBEDDED_ICON_ICO.is_empty());
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        for entry in walkdir::WalkDir::new(&src_dir)
            .into_iter()
            .filter_map(Result::ok)
        {
            if entry.path().extension().is_none_or(|ext| ext != "rs") {
                continue;
            }
            if entry.path().file_name().is_some_and(|n| n == "tests.rs") {
                continue;
            }
            let content = std::fs::read_to_string(entry.path()).unwrap();
            let prod_part = strip_cfg_test_items(&content);
            assert!(
                !prod_part.contains("CARGO_MANIFEST_DIR"),
                "{} contiene CARGO_MANIFEST_DIR en código no-test",
                entry.path().display()
            );
        }
        let server_mod = std::fs::read_to_string(src_dir.join("server").join("mod.rs")).unwrap();
        let stripped_server = strip_cfg_test_items(&server_mod);
        assert!(
            stripped_server.contains("pub fn new(config: Config, standalone: bool) -> Self"),
            "strip_cfg_test_items no debe truncar Core::new tras #[cfg(test)] mod tests;"
        );
        let injected = server_mod.replacen(
            "pub fn new(config: Config, standalone: bool) -> Self {",
            "pub fn new(config: Config, standalone: bool) -> Self { let _ = env!(\"CARGO_MANIFEST_DIR\");",
            1,
        );
        assert!(
            strip_cfg_test_items(&injected).contains("CARGO_MANIFEST_DIR"),
            "debe detectar CARGO_MANIFEST_DIR dentro de Core::new"
        );

        let d = tempfile::tempdir().unwrap();
        let icon_file = d.path().join("assets").join("icon.ico");
        std::fs::create_dir_all(icon_file.parent().unwrap()).unwrap();
        std::fs::write(&icon_file, EMBEDDED_ICON_ICO).unwrap();
        assert_eq!(home_icon_path(d.path()), icon_file);
    }
    #[test]
    fn task9_missing_home_and_busy_port_produce_fatal_error_messages() {
        let d = tempfile::tempdir().unwrap();
        let err = load_config_or_error(
            None,
            &d.path().join("AI Pulse Widget.exe"),
            d.path(),
            Some("19877"),
        )
        .err()
        .expect("debe fallar sin config.example.json");
        assert_ne!(err.0, 0);
        assert!(err.1.contains("config.example.json"));

        let invalid_home = d.path().join("no-existe");
        let err_invalid_home = load_config_or_error(
            Some(invalid_home),
            &d.path().join("AI Pulse Widget.exe"),
            d.path(),
            Some("19877"),
        )
        .err()
        .expect("debe fallar si AIPULSE_HOME no contiene config.example.json");
        assert_ne!(err_invalid_home.0, 0);
        assert!(err_invalid_home.1.contains("config.example.json"));

        assert_eq!(
            busy_port_message(19877),
            "Otra instancia de AI Pulse ocupa el puerto 19877"
        );
    }
    #[test]
    fn task9_aumid_registration_and_tauri_conf_metadata() {
        let conf: Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).expect("tauri.conf.json");
        assert_eq!(conf["identifier"], "com.knupson.aipulse");
        assert_eq!(conf["productName"], "AI Pulse Widget");

        let d = tempfile::tempdir().unwrap();
        let icon = d.path().join("assets").join("icon.ico");
        std::fs::create_dir_all(icon.parent().unwrap()).unwrap();
        std::fs::write(&icon, b"ico").unwrap();
        let [display_cmd, icon_cmd] = aumid_reg_args(d.path());
        assert_eq!(
            display_cmd,
            vec![
                "add",
                r"HKCU\Software\Classes\AppUserModelId\com.knupson.aipulse",
                "/v",
                "DisplayName",
                "/t",
                "REG_SZ",
                "/d",
                "AI Pulse Widget",
                "/f"
            ]
        );
        assert_eq!(
            icon_cmd,
            vec![
                "add",
                r"HKCU\Software\Classes\AppUserModelId\com.knupson.aipulse",
                "/v",
                "IconUri",
                "/t",
                "REG_SZ",
                "/d",
                &icon.to_string_lossy(),
                "/f"
            ]
        );
        assert_eq!(set_process_aumid(APP_USER_MODEL_ID), 0);
    }
    #[test]
    fn task9_position_persistence_filters_non_user_and_offscreen_moves() {
        assert!(POSITION_DEBOUNCE_MS >= 400);
        assert_eq!(MODE_CHANGE_GUARD_MS, 500);
        let monitors = [
            Rect {
                x: 0.,
                y: 0.,
                width: 1920.,
                height: 1040.,
            },
            Rect {
                x: 1920.,
                y: 0.,
                width: 3840.,
                height: 2088.,
            },
        ];
        let base = MoveCheck {
            minimized: false,
            visible: true,
            since_mode_change: Duration::from_millis(600),
            position: (2500., 120.),
        };
        assert!(should_persist_user_move(base, &monitors));
        // Parcialmente fuera por la izquierda pero intersectando el work area (736 - 100 = 636px visibles)
        assert!(should_persist_user_move(
            MoveCheck {
                position: (-100., 50.),
                ..base
            },
            &monitors
        ));
        assert!(!should_persist_user_move(
            MoveCheck {
                minimized: true,
                ..base
            },
            &monitors
        ));
        assert!(!should_persist_user_move(
            MoveCheck {
                visible: false,
                ..base
            },
            &monitors
        ));
        assert!(!should_persist_user_move(
            MoveCheck {
                since_mode_change: Duration::from_millis(499),
                ..base
            },
            &monitors
        ));
        for offscreen in [
            (-32000., -32000.),
            (-800., 50.),
            (6000., 100.),
            (100., 3000.),
        ] {
            assert!(!should_persist_user_move(
                MoveCheck {
                    position: offscreen,
                    ..base
                },
                &monitors
            ));
        }
    }
    #[test]
    fn task9_multimonitor_physical_scaling_matches_destination_monitor() {
        let mon_primary = Rect {
            x: 0.,
            y: 0.,
            width: 1920.,
            height: 1080.,
        };
        let mon_hidpi = Rect {
            x: 1920.,
            y: 0.,
            width: 3840.,
            height: 2160.,
        };
        let wa_hidpi = Rect {
            x: 1920.,
            y: 0.,
            width: 3840.,
            height: 2088.,
        };
        let monitors = [mon_primary, mon_hidpi];
        let win_on_hidpi = Rect {
            x: 2200.,
            y: 100.,
            width: 1104.,
            height: 84.,
        };
        assert_eq!(best_monitor_index(&monitors, win_on_hidpi), Some(1));

        let pill_default = mode_bounds_scaled("pill", win_on_hidpi, None, wa_hidpi, 1.5);
        assert_eq!(
            pill_default,
            Rect {
                x: 1920. + 3840. - 1104. - 30.,
                y: 24.,
                width: 1104.,
                height: 84.,
            }
        );
        let expanded = mode_bounds_scaled(
            "expanded",
            Rect {
                x: 5000.,
                y: 1800.,
                width: 1104.,
                height: 84.,
            },
            None,
            wa_hidpi,
            1.5,
        );
        assert_eq!(
            expanded,
            Rect {
                x: 1920. + 3840. - 1104. - 12.,
                y: 2088. - 960. - 12.,
                width: 1104.,
                height: 960.,
            }
        );
    }
    #[test]
    fn task9_relaunch_stops_backend_before_restart() {
        let d = tempfile::tempdir().unwrap();
        let cfg =
            Config::load_at(d.path().join("fixture.json"), d.path().into(), Some("0")).unwrap();
        let running =
            tauri::async_runtime::block_on(server::start(server::Core::new(cfg, false))).unwrap();
        let state = running.state.clone();
        let mut wait_opt = Some(running);
        let mut order = Vec::new();
        struct TestOps {
            state: server::AppState,
            wait_opt: Option<server::RunningServer>,
            order: Vec<&'static str>,
        }
        impl WindowControlOps for TestOps {
            fn set_mode(&mut self, _mode: &str) {
                self.order.push("set_mode");
            }
            fn ensure_topmost(&mut self) {
                self.order.push("ensure_topmost");
            }
            fn hide(&mut self) {
                self.order.push("hide");
            }
            fn quit(&mut self) {
                self.order.push("quit");
            }
            fn reload(&mut self) {
                self.order.push("reload");
            }
            fn unregister_shortcuts(&mut self) {
                self.order.push("unregister_shortcuts");
            }
            fn save_before_exit(&mut self) {
                self.order.push("save_before_exit");
            }
            fn backend(&self) -> &server::AppState {
                &self.state
            }
            fn restart(&mut self) {
                let running = self.wait_opt.take().expect("running instance");
                tauri::async_runtime::block_on(async {
                    tokio::time::timeout(Duration::from_millis(200), running.wait())
                        .await
                        .expect("stop_backend debe haber cerrado el servidor ANTES de restart()");
                });
                self.order.push("restart");
            }
        }
        let mut ops = TestOps {
            state,
            wait_opt: wait_opt.take(),
            order: Vec::new(),
        };
        dispatch_window_control(&json!({"mode":"expanded","action":"relaunch"}), &mut ops);
        order.extend(ops.order);
        assert_eq!(
            order,
            vec![
                "set_mode",
                "unregister_shortcuts",
                "save_before_exit",
                "restart"
            ]
        );
    }
    #[test]
    fn task10_logical_sizes_for_modes_and_logical_position_roundtrip_and_clamp() {
        let pill_sizes = mode_logical_sizes("pill");
        assert_eq!(pill_sizes.size, LogicalSize::new(736., 56.));
        assert_eq!(pill_sizes.min_size, LogicalSize::new(736., 56.));
        assert_eq!(pill_sizes.max_size, LogicalSize::new(736., 56.));
        assert!(!pill_sizes.resizable);

        let exp_sizes = mode_logical_sizes("expanded");
        assert_eq!(exp_sizes.size, LogicalSize::new(736., 640.));
        assert_eq!(exp_sizes.min_size, LogicalSize::new(736., 380.));
        assert_eq!(exp_sizes.max_size, LogicalSize::new(736., 1200.));
        assert!(exp_sizes.resizable);

        let mon_primary = MonitorSpec {
            bounds: Rect {
                x: 0.,
                y: 0.,
                width: 1920.,
                height: 1080.,
            },
            work_area: Rect {
                x: 0.,
                y: 0.,
                width: 1920.,
                height: 1040.,
            },
            scale: 1.0,
        };
        let mon_hidpi = MonitorSpec {
            bounds: Rect {
                x: 1920.,
                y: 0.,
                width: 3840.,
                height: 2160.,
            },
            work_area: Rect {
                x: 1920.,
                y: 0.,
                width: 3840.,
                height: 2088.,
            },
            scale: 1.5,
        };
        let specs = [mon_primary, mon_hidpi];

        // Posición física en monitor HiDPI (1.5x) se guarda en coordenadas lógicas (DIP) de Chromium/Electron
        let phys_on_hidpi = (2700., 150.);
        let logical = physical_to_logical_position(phys_on_hidpi, &specs);
        assert_eq!(logical, (2440., 100.));
        assert_eq!(
            position_patch(logical.0, logical.1),
            json!({"windowPosition":{"x":2440.0,"y":100.0}})
        );

        // Al leer windowPosition lógica (2440, 100) vuelve a física (2700, 150) en el monitor 1.5x
        let restored = resolve_initial_pill_bounds(Some(logical), mon_primary, &specs);
        assert_eq!(
            restored,
            Rect {
                x: 2700.,
                y: 150.,
                width: 1104.,
                height: 84.,
            }
        );

        // Si la posición guardada cae parcialmente fuera del work area (-100, 50), hace clamp a (0, 50) en vez de caer al default
        let partially_outside =
            resolve_initial_pill_bounds(Some((-100., 50.)), mon_primary, &specs);
        assert_eq!(
            partially_outside,
            Rect {
                x: 0.,
                y: 50.,
                width: 736.,
                height: 56.,
            }
        );

        // Si cae totalmente fuera (-32000, -32000), cae al default del monitor primario
        let completely_outside =
            resolve_initial_pill_bounds(Some((-32000., -32000.)), mon_primary, &specs);
        assert_eq!(
            completely_outside,
            Rect {
                x: 1920. - 736. - 20.,
                y: 16.,
                width: 736.,
                height: 56.,
            }
        );
    }
    #[test]
    fn task10_mode_transition_and_exit_persist_position_without_losing_last_move() {
        let mon_hidpi = MonitorSpec {
            bounds: Rect {
                x: 0.,
                y: 0.,
                width: 3840.,
                height: 2160.,
            },
            work_area: Rect {
                x: 0.,
                y: 0.,
                width: 3840.,
                height: 2088.,
            },
            scale: 1.5,
        };
        let specs = [mon_hidpi];
        let mut pill_pos = None;
        let mut saved_patches = Vec::new();
        let check = MoveCheck {
            minimized: false,
            visible: true,
            since_mode_change: Duration::from_millis(100), // < 500ms guard
            position: (1500., 300.),
        };
        // Al pasar pill -> expanded guarda la posición en el acto en coordenadas lógicas
        assert!(record_mode_transition_position(
            "pill",
            "expanded",
            check,
            &specs,
            &mut pill_pos,
            |patch| saved_patches.push(patch),
        ));
        assert_eq!(pill_pos, Some((1500., 300.)));
        assert_eq!(
            saved_patches,
            vec![json!({"windowPosition":{"x":1000.0,"y":200.0}})]
        );

        // En save_before_exit (flush_exit_position) no descarta una posición pendiente válida por el guard de 500 ms
        let dirty = AtomicBool::new(true);
        let mut exit_patches = Vec::new();
        assert!(flush_exit_position(
            &dirty,
            Some((1800., 450.)),
            MoveCheck {
                since_mode_change: Duration::from_millis(50),
                ..check
            },
            &specs,
            |patch| exit_patches.push(patch),
        ));
        assert!(!dirty.load(Ordering::Relaxed));
        assert_eq!(
            exit_patches,
            vec![json!({"windowPosition":{"x":1200.0,"y":300.0}})]
        );

        // Mensajes Win32 WM_CLOSE / WM_QUERYENDSESSION / WM_ENDSESSION disparan guardado
        assert!(is_close_or_session_end_message(WM_CLOSE_MSG, 0));
        assert!(is_close_or_session_end_message(WM_QUERYENDSESSION_MSG, 0));
        assert!(is_close_or_session_end_message(WM_ENDSESSION_MSG, 1));
        assert!(!is_close_or_session_end_message(WM_ENDSESSION_MSG, 0));
        assert!(!is_close_or_session_end_message(0x000F, 0));

        let script = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .unwrap()
                .join("scripts")
                .join("instalar-widget.ps1"),
        )
        .unwrap();
        assert!(
            installer_script_follows_shutdown_order(&script),
            "instalar-widget.ps1 debe llamar /api/admin/shutdown, luego CloseMainWindow(), esperar 5000 ms y recién Stop-Process -Force fuera de comentarios"
        );
    }
    fn installer_script_follows_shutdown_order(script: &str) -> bool {
        let code = script
            .lines()
            .filter(|line| !line.trim_start().starts_with('#'))
            .collect::<Vec<_>>()
            .join("\n");
        let Some(token_idx) = code.find("ConvertFrom-Json") else {
            return false;
        };
        let Some(auth_idx) = code.find("remoteAuthToken") else {
            return false;
        };
        let Some(shutdown_idx) = code.find("/api/admin/shutdown") else {
            return false;
        };
        let Some(close_idx) = code.find("CloseMainWindow()") else {
            return false;
        };
        let Some(wait_idx) = code[close_idx..].find("5000").map(|rel| close_idx + rel) else {
            return false;
        };
        let Some(force_idx) = code[wait_idx..]
            .find("Stop-Process -Force")
            .map(|rel| wait_idx + rel)
        else {
            return false;
        };
        token_idx < shutdown_idx
            && auth_idx < close_idx
            && shutdown_idx < close_idx
            && close_idx < wait_idx
            && wait_idx < force_idx
            && !code.contains("Write-Host $cfg.remoteAuthToken")
            && !code.contains("Write-Output $cfg.remoteAuthToken")
    }
    #[test]
    fn task11_chromium_dip_multimonitor_no_overlap_and_left_top_hidpi() {
        let mon_primary = MonitorSpec {
            bounds: Rect {
                x: 0.,
                y: 0.,
                width: 1920.,
                height: 1080.,
            },
            work_area: Rect {
                x: 0.,
                y: 0.,
                width: 1920.,
                height: 1040.,
            },
            scale: 1.0,
        };
        let mon_right_hidpi = MonitorSpec {
            bounds: Rect {
                x: 1920.,
                y: 0.,
                width: 3840.,
                height: 2160.,
            },
            work_area: Rect {
                x: 1920.,
                y: 0.,
                width: 3840.,
                height: 2088.,
            },
            scale: 1.5,
        };
        let specs_right = [mon_primary, mon_right_hidpi];
        let log_right = logical_monitors(&specs_right);
        assert_eq!(
            log_right[0].bounds,
            Rect {
                x: 0.,
                y: 0.,
                width: 1920.,
                height: 1080.
            }
        );
        assert_eq!(
            log_right[1].bounds,
            Rect {
                x: 1920.,
                y: 0.,
                width: 2560.,
                height: 1440.
            }
        );
        assert_eq!(
            rect_intersection_area(log_right[0].bounds, log_right[1].bounds),
            0.
        );
        assert_eq!(
            rect_intersection_area(log_right[0].work_area, log_right[1].work_area),
            0.
        );
        // Una ventana en primario en x=1300 (que antes caía en 1280..3840 del secundario mal escalado) se queda en primario
        let on_primary =
            resolve_initial_pill_bounds(Some((1180., 100.)), mon_primary, &specs_right);
        assert_eq!(
            on_primary,
            Rect {
                x: 1180.,
                y: 100.,
                width: 736.,
                height: 56.
            }
        );
        // Posición guardada por Electron en el secundario (DIP x=2440, y=100) se restaura en físico (2700, 150)
        assert_eq!(
            physical_to_logical_position((2700., 150.), &specs_right),
            (2440., 100.)
        );
        assert_eq!(
            resolve_initial_pill_bounds(Some((2440., 100.)), mon_primary, &specs_right),
            Rect {
                x: 2700.,
                y: 150.,
                width: 1104.,
                height: 84.
            }
        );

        // Escenario directo: monitor de mayor escala (150%, 3840x2160) inmediatamente a la izquierda y arriba del primario (100%, 1920x1080)
        let mon_direct_left_hidpi = MonitorSpec {
            bounds: Rect {
                x: -3840.,
                y: 0.,
                width: 3840.,
                height: 2160.,
            },
            work_area: Rect {
                x: -3840.,
                y: 0.,
                width: 3840.,
                height: 2088.,
            },
            scale: 1.5,
        };
        let mon_direct_top_hidpi = MonitorSpec {
            bounds: Rect {
                x: 0.,
                y: -2160.,
                width: 3840.,
                height: 2160.,
            },
            work_area: Rect {
                x: 0.,
                y: -2160.,
                width: 3840.,
                height: 2088.,
            },
            scale: 1.5,
        };
        let specs_direct_lt = [mon_primary, mon_direct_left_hidpi, mon_direct_top_hidpi];
        let log_direct_lt = logical_monitors(&specs_direct_lt);
        assert_eq!(
            log_direct_lt[1].bounds,
            Rect {
                x: -2560.,
                y: 0.,
                width: 2560.,
                height: 1440.
            }
        );
        assert_eq!(
            log_direct_lt[2].bounds,
            Rect {
                x: 0.,
                y: -1440.,
                width: 2560.,
                height: 1440.
            }
        );
        assert_eq!(
            rect_intersection_area(log_direct_lt[0].bounds, log_direct_lt[1].bounds),
            0.
        );
        assert_eq!(
            rect_intersection_area(log_direct_lt[0].bounds, log_direct_lt[2].bounds),
            0.
        );
        assert_eq!(
            physical_to_logical_position((-1800., 150.), &specs_direct_lt),
            (-1200., 100.)
        );
        assert_eq!(
            resolve_initial_pill_bounds(Some((-1200., 100.)), mon_primary, &specs_direct_lt),
            Rect {
                x: -1800.,
                y: 150.,
                width: 1104.,
                height: 84.
            }
        );
        assert_eq!(
            physical_to_logical_position((300., -900.), &specs_direct_lt),
            (200., -600.)
        );
        assert_eq!(
            resolve_initial_pill_bounds(Some((200., -600.)), mon_primary, &specs_direct_lt),
            Rect {
                x: 300.,
                y: -900.,
                width: 1104.,
                height: 84.
            }
        );

        // Escenario con monitor de mayor escala (150%) a la izquierda y arriba en cadena tras monitores 100%
        let mon_left_100 = MonitorSpec {
            bounds: Rect {
                x: -1920.,
                y: 0.,
                width: 1920.,
                height: 1080.,
            },
            work_area: Rect {
                x: -1920.,
                y: 0.,
                width: 1920.,
                height: 1040.,
            },
            scale: 1.0,
        };
        let mon_far_left_hidpi = MonitorSpec {
            bounds: Rect {
                x: -5760.,
                y: 0.,
                width: 3840.,
                height: 2160.,
            },
            work_area: Rect {
                x: -5760.,
                y: 0.,
                width: 3840.,
                height: 2088.,
            },
            scale: 1.5,
        };
        let mon_top_100 = MonitorSpec {
            bounds: Rect {
                x: 0.,
                y: -1080.,
                width: 1920.,
                height: 1080.,
            },
            work_area: Rect {
                x: 0.,
                y: -1080.,
                width: 1920.,
                height: 1040.,
            },
            scale: 1.0,
        };
        let mon_far_top_hidpi = MonitorSpec {
            bounds: Rect {
                x: 0.,
                y: -3240.,
                width: 3840.,
                height: 2160.,
            },
            work_area: Rect {
                x: 0.,
                y: -3240.,
                width: 3840.,
                height: 2088.,
            },
            scale: 1.5,
        };
        let specs_chain = [
            mon_primary,
            mon_left_100,
            mon_far_left_hidpi,
            mon_top_100,
            mon_far_top_hidpi,
        ];
        let log_chain = logical_monitors(&specs_chain);
        for i in 0..log_chain.len() {
            for j in (i + 1)..log_chain.len() {
                assert_eq!(
                    rect_intersection_area(log_chain[i].bounds, log_chain[j].bounds),
                    0.,
                    "superposición entre monitores {i} y {j}"
                );
            }
        }
        assert_eq!(
            log_chain[2].bounds,
            Rect {
                x: -4480.,
                y: 0.,
                width: 2560.,
                height: 1440.
            }
        );
        assert_eq!(
            log_chain[4].bounds,
            Rect {
                x: 0.,
                y: -2520.,
                width: 2560.,
                height: 1440.
            }
        );
        let log_on_far_left = physical_to_logical_position((-4260., 150.), &specs_chain);
        assert_eq!(log_on_far_left, (-3480., 100.));
        assert_eq!(
            resolve_initial_pill_bounds(Some(log_on_far_left), mon_primary, &specs_chain),
            Rect {
                x: -4260.,
                y: 150.,
                width: 1104.,
                height: 84.
            }
        );
        let log_on_far_top = physical_to_logical_position((300., -2340.), &specs_chain);
        assert_eq!(log_on_far_top, (200., -1920.));
        assert_eq!(
            resolve_initial_pill_bounds(Some(log_on_far_top), mon_primary, &specs_chain),
            Rect {
                x: 300.,
                y: -2340.,
                width: 1104.,
                height: 84.
            }
        );

        // Y cuando el monitor de mayor escala (150%) está en (0,0) a la izquierda y arriba de monitores 100%
        let mon_root_hidpi = MonitorSpec {
            bounds: Rect {
                x: 0.,
                y: 0.,
                width: 3840.,
                height: 2160.,
            },
            work_area: Rect {
                x: 0.,
                y: 0.,
                width: 3840.,
                height: 2088.,
            },
            scale: 1.5,
        };
        let mon_right_100 = MonitorSpec {
            bounds: Rect {
                x: 3840.,
                y: 0.,
                width: 1920.,
                height: 1080.,
            },
            work_area: Rect {
                x: 3840.,
                y: 0.,
                width: 1920.,
                height: 1040.,
            },
            scale: 1.0,
        };
        let mon_bottom_100 = MonitorSpec {
            bounds: Rect {
                x: 0.,
                y: 2160.,
                width: 1920.,
                height: 1080.,
            },
            work_area: Rect {
                x: 0.,
                y: 2160.,
                width: 1920.,
                height: 1040.,
            },
            scale: 1.0,
        };
        let specs_root_hidpi = [mon_root_hidpi, mon_right_100, mon_bottom_100];
        let log_root_hidpi = logical_monitors(&specs_root_hidpi);
        assert_eq!(log_root_hidpi[1].bounds.x, 2560.);
        assert_eq!(log_root_hidpi[2].bounds.y, 1440.);
        assert_eq!(
            physical_to_logical_position((4000., 120.), &specs_root_hidpi),
            (2720., 120.)
        );
        assert_eq!(
            resolve_initial_pill_bounds(Some((2720., 120.)), mon_root_hidpi, &specs_root_hidpi),
            Rect {
                x: 4000.,
                y: 120.,
                width: 736.,
                height: 56.
            }
        );
        assert_eq!(
            physical_to_logical_position((150., 2300.), &specs_root_hidpi),
            (150., 1580.)
        );
        assert_eq!(
            resolve_initial_pill_bounds(Some((150., 1580.)), mon_root_hidpi, &specs_root_hidpi),
            Rect {
                x: 150.,
                y: 2300.,
                width: 736.,
                height: 56.
            }
        );
    }
    #[test]
    fn task11_installer_test_ignores_comments_and_verifies_real_code_order() {
        let only_in_comment = "# ConvertFrom-Json remoteAuthToken /api/admin/shutdown CloseMainWindow() 5000 Stop-Process -Force\nWrite-Host 'nada'\n";
        assert!(!installer_script_follows_shutdown_order(only_in_comment));

        let wrong_order_with_deceptive_comment = concat!(
            "# ConvertFrom-Json remoteAuthToken /api/admin/shutdown CloseMainWindow() 5000 Stop-Process -Force\n",
            "$cfg = Get-Content config.json | ConvertFrom-Json\n",
            "Invoke-RestMethod http://127.0.0.1:19876/api/admin/shutdown -Headers @{ Authorization = \"Bearer $($cfg.remoteAuthToken)\" }\n",
            "Stop-Process -Force\n",
            "$p.CloseMainWindow()\n",
            "while ($sw.ElapsedMilliseconds -lt 5000) {}\n",
        );
        assert!(!installer_script_follows_shutdown_order(
            wrong_order_with_deceptive_comment
        ));

        let d = tempfile::tempdir().unwrap();
        let cfg =
            Config::load_at(d.path().join("fixture.json"), d.path().into(), Some("0")).unwrap();
        let running =
            tauri::async_runtime::block_on(server::start(server::Core::new(cfg, false))).unwrap();
        let state = running.state.clone();
        struct ShutdownOps {
            state: server::AppState,
            wait_opt: Option<server::RunningServer>,
            order: Vec<&'static str>,
        }
        impl WindowControlOps for ShutdownOps {
            fn set_mode(&mut self, _: &str) {}
            fn ensure_topmost(&mut self) {}
            fn hide(&mut self) {}
            fn reload(&mut self) {}
            fn restart(&mut self) {}
            fn unregister_shortcuts(&mut self) {
                self.order.push("unregister_shortcuts");
            }
            fn save_before_exit(&mut self) {
                self.order.push("save_before_exit");
            }
            fn backend(&self) -> &server::AppState {
                &self.state
            }
            fn quit(&mut self) {
                let running = self.wait_opt.take().expect("running instance");
                tauri::async_runtime::block_on(async {
                    tokio::time::timeout(Duration::from_millis(200), running.wait())
                        .await
                        .expect("stop_backend debe haber cerrado el servidor ANTES de quit()");
                });
                self.order.push("quit");
            }
        }
        let mut ops = ShutdownOps {
            state,
            wait_opt: Some(running),
            order: Vec::new(),
        };
        dispatch_window_control(&json!({"action":"shutdown"}), &mut ops);
        assert_eq!(
            ops.order,
            vec!["unregister_shortcuts", "save_before_exit", "quit"]
        );
    }
    #[test]
    fn task11_move_then_hide_before_debounce_persists_on_exit_and_invalid_keeps_dirty() {
        let mon = MonitorSpec {
            bounds: Rect {
                x: 0.,
                y: 0.,
                width: 1920.,
                height: 1080.,
            },
            work_area: Rect {
                x: 0.,
                y: 0.,
                width: 1920.,
                height: 1040.,
            },
            scale: 1.0,
        };
        let specs = [mon];
        let work_areas = [mon.work_area];
        let dirty = AtomicBool::new(false);
        let mut pill_pos = Some((1164., 16.));

        // 1. Usuario mueve la ventana visible
        assert!(record_user_move_position(
            MoveCheck {
                minimized: false,
                visible: true,
                since_mode_change: Duration::from_millis(800),
                position: (420., 260.),
            },
            &work_areas,
            &mut pill_pos,
            &dirty,
        ));
        assert_eq!(pill_pos, Some((420., 260.)));
        assert!(dirty.load(Ordering::Relaxed));

        // 2. Antes de 400 ms se oculta la ventana (y llega un Moved espurio estando oculta)
        assert!(!record_user_move_position(
            MoveCheck {
                minimized: false,
                visible: false,
                since_mode_change: Duration::from_millis(850),
                position: (-32000., -32000.),
            },
            &work_areas,
            &mut pill_pos,
            &dirty,
        ));
        assert_eq!(pill_pos, Some((420., 260.)));

        // 3. Si flush_exit_position recibe una posición inválida, NO limpia dirty antes de validar
        assert!(!flush_exit_position(
            &dirty,
            Some((-32000., -32000.)),
            MoveCheck {
                minimized: false,
                visible: false,
                since_mode_change: Duration::from_millis(900),
                position: (-32000., -32000.),
            },
            &specs,
            |_| panic!("no debe persistir posición fuera de pantalla"),
        ));
        assert!(
            dirty.load(Ordering::Relaxed),
            "dirty debe seguir en true cuando la validación falla"
        );

        // 4. Al salir con la ventana oculta antes de los 400 ms, flush_exit_position persiste la última posición válida conocida
        let mut saved = Vec::new();
        assert!(flush_exit_position(
            &dirty,
            pill_pos,
            MoveCheck {
                minimized: false,
                visible: false,
                since_mode_change: Duration::from_millis(900),
                position: (-32000., -32000.),
            },
            &specs,
            |patch| saved.push(patch),
        ));
        assert!(!dirty.load(Ordering::Relaxed));
        assert_eq!(saved, vec![json!({"windowPosition":{"x":420.0,"y":260.0}})]);
    }
    #[test]
    fn task10_fullscreen_reference_uses_real_physical_outer_size_and_headless_never_shows_messagebox(
    ) {
        let mon_primary = Rect {
            x: 0.,
            y: 0.,
            width: 1920.,
            height: 1080.,
        };
        let mon_hidpi = Rect {
            x: 1920.,
            y: 0.,
            width: 3840.,
            height: 2160.,
        };
        let monitors = [mon_primary, mon_hidpi];
        let real_bounds = Rect {
            x: 1400.,
            y: 100.,
            width: 1472.,
            height: 112.,
        };
        let reference = fullscreen_reference_rect(Some((1400., 100.)), real_bounds);
        assert_eq!(reference.width, 1472.);
        assert_eq!(reference.height, 112.);
        assert_eq!(best_monitor_index(&monitors, reference), Some(1));

        assert!(!should_show_message_box(true, false, false));
        assert!(!should_show_message_box(false, true, false));
        assert!(!should_show_message_box(false, false, true));
        assert!(should_show_message_box(false, false, false));
        assert!(is_headless_args(["ai-pulse.exe", "--headless"]));
        assert!(!is_headless_args(["ai-pulse.exe"]));

        let d = tempfile::tempdir().unwrap();
        let err = run_headless_start(
            Some(d.path().join("invalido")),
            &d.path().join("ai-pulse.exe"),
            d.path(),
            Some("19877"),
        )
        .err()
        .expect("headless con AIPULSE_HOME inválido debe devolver error sin MessageBox");
        assert_ne!(err.0, 0);
        assert!(err.1.contains("config.example.json"));
    }
}
