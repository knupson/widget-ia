// Contrato de preload.js: los alias y los nombres públicos se conservan.
pub const SHIM: &str = r#"
(() => {
  const inv = (cmd, args) => window.__TAURI_INTERNALS__.invoke(cmd, args || {});
  const listeners = [];
  window.__aipulseModeChanged = (mode) => listeners.forEach(cb => cb(mode));
  const api = {
    isElectron: true,
    setMode: mode => inv('set_mode', {mode: String(mode)}),
    getMode: () => inv('get_mode'),
    setAlwaysOnTop: flag => inv('set_always_on_top', {flag: Boolean(flag)}),
    setOpacity: val => inv('set_opacity', {val: Math.max(0.4, Math.min(1, Number(val) || 1))}),
    openExternal: url => inv('open_external', {url: String(url || '')}),
    copyText: text => inv('copy_text', {text: String(text || '')}),
    hideToTray: () => inv('hide_to_tray'),
    quitApp: () => inv('quit_app'),
    onModeChanged: callback => { listeners.push(callback); }
  };
  api.setWindowMode = api.setMode;
  api.getWindowMode = api.getMode;
  api.copyToClipboard = api.copyText;
  api.onWindowModeChanged = api.onModeChanged;
  window.electronAPI = api;
})();
"#;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exposes_every_preload_channel_and_alias() {
        for name in [
            "isElectron",
            "setMode",
            "setWindowMode",
            "getMode",
            "getWindowMode",
            "setAlwaysOnTop",
            "setOpacity",
            "openExternal",
            "copyText",
            "copyToClipboard",
            "hideToTray",
            "quitApp",
            "onModeChanged",
            "onWindowModeChanged",
        ] {
            assert!(SHIM.contains(name), "{name}");
        }
        assert!(SHIM.contains("inv('copy_text'"));
        assert!(SHIM.contains("inv('set_opacity'"));
    }
    #[test]
    fn task12_cookie_is_injected_only_in_the_main_frame_at_the_expected_origin() {
        let script = initialization_script("fixture-token", "http://127.0.0.1:19877");
        assert!(script.contains("window === window.top"));
        assert!(script.contains("location.origin === \"http://127.0.0.1:19877\""));
        assert!(script.contains("ai_pulse_token=fixture-token; SameSite=Strict; Path=/"));
        assert!(!script.contains("localStorage"));
        assert!(!script.contains("Max-Age"));
    }
}

/// Sólo se instala en la ventana principal, antes de cargar los scripts públicos.
pub fn initialization_script(token: &str, origin: &str) -> String {
    format!(
        "if (window === window.top && location.origin === {}) {{ document.cookie = {}; }}\n{}",
        serde_json::to_string(origin).unwrap(),
        serde_json::to_string(&format!("ai_pulse_token={token}; SameSite=Strict; Path=/")).unwrap(),
        SHIM
    )
}
