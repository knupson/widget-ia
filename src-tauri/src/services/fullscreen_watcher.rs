use serde_json::{json, Value};
use tokio::task::JoinHandle;
#[derive(Default)]
pub struct FullscreenWatcher {
    task: Option<JoinHandle<()>>,
}
const SHELL_CLASSES: [&str; 8] = [
    "Progman",
    "WorkerW",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "MultitaskingViewFrame",
    "XamlExplorerHostIslandWindow",
    "Windows.UI.Core.CoreWindow",
    "ForegroundStaging",
];
pub fn is_shell_class(class: &str) -> bool {
    SHELL_CLASSES.contains(&class)
}

/// Decisión de main.js independiente de las ventanas nativas.
#[derive(Debug, PartialEq)]
pub struct VisibilityDecision {
    pub hidden: bool,
    pub hide: bool,
    pub reveal: bool,
    pub enforce_topmost: bool,
    pub update_menu: bool,
}
pub struct ForegroundState {
    pub fullscreen: bool,
    pub foreign: bool,
    pub same_monitor: bool,
    pub changed: bool,
}
pub fn evaluate_visibility(
    auto_hide: bool,
    hidden: bool,
    manual: bool,
    fg: ForegroundState,
) -> VisibilityDecision {
    let should_hide = auto_hide && fg.fullscreen && fg.foreign && fg.same_monitor;
    VisibilityDecision {
        hidden: should_hide,
        hide: should_hide && !hidden,
        reveal: !should_hide && hidden && !manual,
        // Restaurar el HUD reaplica topmost incluso si ahora el foreground es el widget.
        enforce_topmost: !should_hide && !manual && (hidden || (fg.changed && fg.foreign)),
        update_menu: should_hide != hidden,
    }
}
pub fn covers_monitor(rect: [i32; 4], monitor: [i32; 4], maximized: bool) -> bool {
    rect[0] <= monitor[0] + 2
        && rect[1] <= monitor[1] + 2
        && rect[2] >= monitor[2] - 2
        && rect[3] >= monitor[3] - 2
        && !maximized
        && monitor[2] > monitor[0]
        && monitor[3] > monitor[1]
}
#[cfg(windows)]
pub fn foreground() -> Value {
    use windows::Win32::{Foundation::RECT, Graphics::Gdi::*, UI::WindowsAndMessaging::*};
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_invalid() || !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return Value::Null;
        }
        let mut r = RECT::default();
        if GetWindowRect(hwnd, &mut r).is_err() {
            return Value::Null;
        }
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let mut class = [0u16; 128];
        let len = GetClassNameW(hwnd, &mut class);
        let class = String::from_utf16_lossy(&class[..len.max(0) as usize]);
        if is_shell_class(&class) {
            return Value::Null;
        }
        let mut mon = r;
        let mut fullscreen = false;
        let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if !hmon.is_invalid() {
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(hmon, &mut info).as_bool() {
                mon = info.rcMonitor;
                fullscreen = covers_monitor(
                    [r.left, r.top, r.right, r.bottom],
                    [mon.left, mon.top, mon.right, mon.bottom],
                    (GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_MAXIMIZE.0) != 0,
                );
            }
        }
        json!({"hwnd":(hwnd.0 as usize).to_string(),"x":r.left,"y":r.top,"width":r.right-r.left,"height":r.bottom-r.top,"pid":pid,"isFullscreen":fullscreen,"monX":mon.left,"monY":mon.top,"monWidth":mon.right-mon.left,"monHeight":mon.bottom-mon.top,"className":class})
    }
}
#[cfg(not(windows))]
pub fn foreground() -> Value {
    Value::Null
}
impl FullscreenWatcher {
    pub fn is_renderer_visible(&self) -> bool {
        // El servidor sin GUI usa el default del JS; Tauri aporta su callback de visibilidad.
        true
    }
    pub fn start(&mut self, callback: impl Fn(Value) + Send + Sync + 'static) {
        self.stop();
        self.task = Some(tokio::spawn(async move {
            let mut last = None;
            loop {
                let info = foreground();
                if last.as_ref() != Some(&info) {
                    callback(info.clone());
                    last = Some(info);
                }
                tokio::time::sleep(std::time::Duration::from_millis(2500)).await;
            }
        }));
    }
    pub fn stop(&mut self) {
        if let Some(t) = self.task.take() {
            t.abort();
        }
    }
}
impl Drop for FullscreenWatcher {
    fn drop(&mut self) {
        self.stop();
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn foreground_filters_all_shell_classes_and_preserves_application_classes() {
        for class in [
            "Progman",
            "WorkerW",
            "Shell_TrayWnd",
            "Shell_SecondaryTrayWnd",
            "MultitaskingViewFrame",
            "XamlExplorerHostIslandWindow",
            "Windows.UI.Core.CoreWindow",
            "ForegroundStaging",
        ] {
            assert!(is_shell_class(class));
        }
        assert!(!is_shell_class("Chrome_WidgetWin_1"));
        assert!(!is_shell_class("CASCADIA_HOSTING_WINDOW_CLASS"));
    }
    #[test]
    fn fullscreen_sequence_preserves_manual_hide_and_only_hides_own_monitor() {
        let foreground = |same_monitor| ForegroundState {
            fullscreen: true,
            foreign: true,
            same_monitor,
            changed: true,
        };
        assert_eq!(
            evaluate_visibility(true, false, false, foreground(true)),
            VisibilityDecision {
                hidden: true,
                hide: true,
                reveal: false,
                enforce_topmost: false,
                update_menu: true
            }
        );
        let other_monitor = evaluate_visibility(true, false, false, foreground(false));
        assert!(!other_monitor.hidden);
        assert!(other_monitor.enforce_topmost);
        let restored = evaluate_visibility(false, true, false, foreground(true));
        assert!(restored.reveal);
        assert!(restored.enforce_topmost);
        assert!(restored.update_menu);
        let manual = evaluate_visibility(false, true, true, foreground(true));
        assert!(!manual.reveal);
        assert!(!manual.enforce_topmost);
        assert!(!manual.hidden);
        let own = evaluate_visibility(
            true,
            false,
            false,
            ForegroundState {
                foreign: false,
                ..foreground(true)
            },
        );
        assert!(!own.hidden);
        assert!(!own.enforce_topmost);
        let unchanged = evaluate_visibility(true, true, false, foreground(true));
        assert!(unchanged.hidden);
        assert!(!unchanged.hide);
        assert!(!unchanged.update_menu);
    }
    #[test]
    fn foreground_changes_enforce_topmost_only_after_actual_change() {
        let fg = ForegroundState {
            fullscreen: false,
            foreign: true,
            same_monitor: true,
            changed: false,
        };
        assert!(!evaluate_visibility(true, false, false, fg).enforce_topmost);
        let fg = ForegroundState {
            fullscreen: false,
            foreign: true,
            same_monitor: true,
            changed: true,
        };
        assert!(evaluate_visibility(true, false, false, fg).enforce_topmost);
    }
    #[test]
    fn matches_csharp_tolerance_maximization_and_secondary_monitor() {
        assert!(covers_monitor(
            [1922, 2, 3838, 1078],
            [1920, 0, 3840, 1080],
            false
        ));
        assert!(!covers_monitor(
            [1923, 2, 3838, 1078],
            [1920, 0, 3840, 1080],
            false
        ));
        assert!(!covers_monitor(
            [0, 0, 1920, 1080],
            [0, 0, 1920, 1080],
            true
        ));
        assert!(!covers_monitor(
            [0, 0, 1920, 1040],
            [0, 0, 1920, 1080],
            false
        ));
        assert!(covers_monitor(
            [-1920, 0, 0, 1080],
            [-1920, 0, 0, 1080],
            false
        ));
    }
}
