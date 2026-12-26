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
        if SHELL_CLASSES.contains(&class.as_str()) {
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
            let mut interval = tokio::time::interval(std::time::Duration::from_millis(2500));
            let mut last = None;
            loop {
                interval.tick().await;
                let info = foreground();
                if last.as_ref() != Some(&info) {
                    callback(info.clone());
                    last = Some(info);
                }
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
