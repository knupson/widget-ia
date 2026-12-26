use rand::RngCore;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().unwrap_or(0.) != 0.,
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}
pub fn text(v: &Value) -> String {
    crate::services::runtime::js_string(v)
}
pub fn number(v: &Value) -> Option<f64> {
    let n = match v {
        Value::Null => 0.,
        Value::Bool(b) => {
            if *b {
                1.
            } else {
                0.
            }
        }
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => {
            if s.trim().is_empty() {
                0.
            } else {
                s.trim().parse().ok()?
            }
        }
        _ => return None,
    };
    n.is_finite().then_some(n)
}
pub fn loopback(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1")
}

pub fn defaults() -> Value {
    let mut token = [0u8; 16];
    let mut topic = [0u8; 5];
    rand::rng().fill_bytes(&mut token);
    rand::rng().fill_bytes(&mut topic);
    json!({"port":19876,"bindHost":"127.0.0.1","remoteAuthToken":hex::encode(token),
        "tunnelEnabled":false,"ntfyPushLocalAlerts":true,"ntfyIncludeText":false,
        "soundEnabled":true,"soundTone":"chime","desktopNotifications":true,"alwaysOnTop":true,
        "autoHideFullscreen":true,"launchAtStartup":true,"opacity":1.0,"ntfyEnabled":true,
        "ntfyTopic":format!("ai-pulse-{}",hex::encode(topic)),"agyFiveHourLimitM":25,
        "agySevenDayLimitM":100,"sshHosts":[]})
}

pub fn strip_verbatim_prefix(raw: &str) -> String {
    let s = raw.trim();
    if let Some(rest) = s.strip_prefix(r"\\?\").or_else(|| s.strip_prefix("//?/")) {
        if rest.len() >= 4
            && rest[..3].eq_ignore_ascii_case("UNC")
            && matches!(rest.as_bytes()[3], b'\\' | b'/')
        {
            let tail = rest[4..].replace('/', r"\");
            return format!(r"\\{tail}");
        }
        return rest.to_owned();
    }
    s.to_owned()
}

fn collapse_components(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                }
            }
            Component::Normal(c) => out.push(c),
        }
    }
    out
}

pub fn normalize_path(path: &Path) -> PathBuf {
    let stripped = strip_verbatim_prefix(&path.to_string_lossy());
    let cleaned = Path::new(&stripped);
    let abs = if cleaned.is_absolute() {
        cleaned.to_path_buf()
    } else {
        std::path::absolute(cleaned).unwrap_or_else(|_| cleaned.to_path_buf())
    };
    let collapsed = collapse_components(&abs);
    let final_str = strip_verbatim_prefix(&collapsed.to_string_lossy());
    collapse_components(Path::new(&final_str))
}

fn canonicalize_dir(path: &Path) -> Option<PathBuf> {
    if path.as_os_str().is_empty() {
        return None;
    }
    Some(normalize_path(path))
}

/// La ruta se resuelve sin abrir la configuración. Los tests usan archivos aislados.
pub fn discover_home(home: Option<PathBuf>, exe: &Path, cwd: &Path) -> anyhow::Result<PathBuf> {
    if let Some(home) = home {
        if !home.as_os_str().is_empty() {
            let candidate = if home.is_relative() {
                cwd.join(&home)
            } else {
                home
            };
            if let Some(canon) = canonicalize_dir(&candidate) {
                if canon.join("config.example.json").is_file() {
                    return Ok(canon);
                }
            }
        }
        anyhow::bail!("No se encontró config.example.json; definí AIPULSE_HOME");
    }
    for start in [exe.parent().unwrap_or(exe), cwd] {
        for dir in start.ancestors() {
            if dir.join("config.example.json").is_file() {
                return Ok(canonicalize_dir(dir).unwrap_or_else(|| dir.to_path_buf()));
            }
        }
    }
    // Instalado fuera del repo (Program Files): el instalador deja la ruta del repo al lado del exe.
    let pointer = exe.parent().unwrap_or(exe).join("aipulse-home.txt");
    if let Ok(raw) = std::fs::read_to_string(&pointer) {
        let dir = PathBuf::from(raw.trim().trim_start_matches('\u{feff}'));
        if dir.is_absolute() && dir.join("config.example.json").is_file() {
            return Ok(canonicalize_dir(&dir).unwrap_or(dir));
        }
    }
    anyhow::bail!("No se encontró config.example.json; definí AIPULSE_HOME")
}

/// Quita la herencia y deja sólo Administradores (S-1-5-32-544) y SYSTEM (S-1-5-18).
fn restrict_to_admins(path: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let Ok(root) = crate::security::windows_directory() else {
            return;
        };
        let icacls = root.join("System32").join("icacls.exe");
        let _ = std::process::Command::new(icacls)
            .arg(path)
            .args([
                "/inheritance:r",
                "/grant:r",
                "*S-1-5-32-544:F",
                "*S-1-5-18:F",
            ])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(0x08000000)
            .status();
    }
    #[cfg(not(windows))]
    let _ = path;
}

pub fn resolve_home() -> anyhow::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    if crate::security::is_elevated() {
        let raw = std::fs::read_to_string(exe.parent().unwrap().join("aipulse-home.txt"))?;
        let home = PathBuf::from(raw.trim().trim_start_matches('\u{feff}'));
        anyhow::ensure!(home.is_absolute(), "Home instalado inválido");
        return Ok(normalize_path(&home));
    }
    discover_home(
        crate::security::aipulse_env("AIPULSE_HOME").map(PathBuf::from),
        &std::env::current_exe()?,
        &std::env::current_dir()?,
    )
}

#[derive(Clone)]
pub struct Config {
    pub value: Value,
    pub home: PathBuf,
    path: PathBuf,
    runtime_port: Option<u16>,
}

#[cfg(test)]
mod hardening_tests {
    use super::*;
    #[test]
    fn elevated_config_migrates_once_and_ignores_repo_and_port_afterward() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("repo");
        let install = dir.path().join("install");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&install).unwrap();
        std::fs::write(
            home.join("config.json"),
            r#"{"remoteAuthToken":"migration","port":12345}"#,
        )
        .unwrap();
        let exe = install.join("ai-pulse.exe");
        let mut cfg =
            Config::load_for_policy_with_acl(home.clone(), &exe, Some("1"), true, |_| {}).unwrap();
        assert_eq!(cfg.path, install.join("config.json"));
        assert_eq!(cfg.port().unwrap(), 12345);
        assert_ne!(cfg.value["remoteAuthToken"], "migration");
        assert!(cfg.value["remoteAuthToken"]
            .as_str()
            .is_some_and(|t| !t.is_empty()));
        cfg.value["remoteAuthToken"] = json!("installed");
        cfg.save();
        // El atacante puede reemplazar el repo entero, pero ya no es fuente de secretos.
        std::fs::rename(&home, dir.path().join("old-repo")).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            home.join("config.json"),
            r#"{"remoteAuthToken":"attacker"}"#,
        )
        .unwrap();
        let cfg = Config::load_for_policy_with_acl(home, &exe, Some("2"), true, |_| {}).unwrap();
        assert_eq!(cfg.value["remoteAuthToken"], "installed");
    }
    #[test]
    fn config_policy_supports_dev_and_fresh_install_without_actual_elevation() {
        for elevated in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let home = dir.path().join("repo");
            let install = dir.path().join("install");
            std::fs::create_dir_all(&home).unwrap();
            std::fs::create_dir_all(&install).unwrap();
            let acl_called = std::cell::Cell::new(false);
            let cfg = Config::load_for_policy_with_acl(
                home.clone(),
                &install.join("ai-pulse.exe"),
                Some("0"),
                elevated,
                |path| {
                    assert_eq!(path, install.join("config.json"));
                    acl_called.set(true);
                },
            )
            .unwrap();
            assert_eq!(acl_called.get(), elevated);
            assert_eq!(
                cfg.path,
                if elevated {
                    install.join("config.json")
                } else {
                    home.join("config.json")
                }
            );
            assert!(cfg.path.is_file());
            if !elevated {
                assert_eq!(cfg.port().unwrap(), 0);
            }
        }
    }
}
impl Config {
    pub fn load() -> anyhow::Result<Self> {
        let elevated = crate::security::is_elevated();
        let exe = std::env::current_exe()?;
        let home = resolve_home()?;
        let port =
            crate::security::aipulse_env("AIPULSE_PORT").map(|v| v.to_string_lossy().into_owned());
        Self::load_for_policy(
            home,
            &exe,
            port.as_deref().or(if cfg!(debug_assertions) {
                Some("19877")
            } else {
                None
            }),
            elevated,
        )
    }
    pub fn load_for_policy(
        home: PathBuf,
        exe: &Path,
        port: Option<&str>,
        elevated: bool,
    ) -> anyhow::Result<Self> {
        Self::load_for_policy_with_acl(home, exe, port, elevated, restrict_to_admins)
    }
    // Los tests inyectan tanto elevación como ACL: nunca quitan su propio acceso
    // al fixture ni requieren permisos de Administrador en la consola de pruebas.
    fn load_for_policy_with_acl(
        home: PathBuf,
        exe: &Path,
        port: Option<&str>,
        elevated: bool,
        protect: impl FnOnce(&Path),
    ) -> anyhow::Result<Self> {
        let path = if elevated {
            exe.parent()
                .ok_or_else(|| anyhow::anyhow!("Exe sin directorio"))?
                .join("config.json")
        } else {
            home.join("config.json")
        };
        if elevated && !path.exists() {
            let legacy = home.join("config.json");
            if legacy.is_file() {
                // Crear una sola vez; jamás sobrescribir una configuración instalada.
                use std::io::Write;
                // El token del repo pudo leerlo cualquier proceso del usuario: no se migra y
                // load_at genera uno nuevo (hay que volver a emparejar el celular).
                let mut legacy_value: Value =
                    crate::js::from_str(&std::fs::read_to_string(legacy)?).unwrap_or(json!({}));
                if let Some(obj) = legacy_value.as_object_mut() {
                    obj.remove("remoteAuthToken");
                }
                let bytes = serde_json::to_vec_pretty(&legacy_value)?;
                let mut file = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&path)?;
                file.write_all(&bytes)?;
                file.sync_all()?;
            }
        }
        if elevated {
            // Program Files da lectura a Usuarios: el token queda sólo para Administradores y SYSTEM.
            if !path.exists() {
                std::fs::write(&path, "{}")?;
            }
            protect(&path);
        }
        Self::load_at(path, home, if elevated { None } else { port })
    }
    pub fn load_at(path: PathBuf, home: PathBuf, port: Option<&str>) -> anyhow::Result<Self> {
        let mut value = defaults();
        let exists = path.exists();
        let mut save = !exists;
        if let Ok(raw) = std::fs::read_to_string(&path) {
            if let Ok(parsed) = crate::js::from_str::<Value>(&raw) {
                if let Some(obj) = parsed.as_object() {
                    for (k, v) in obj {
                        value[k] = v.clone();
                    }
                }
                for k in ["ntfyTopic", "remoteAuthToken"] {
                    if !truthy(&value[k]) {
                        value[k] = defaults()[k].clone();
                        save = true;
                    }
                }
                if !truthy(&value["bindHost"]) {
                    value["bindHost"] = json!("127.0.0.1");
                }
            }
        }
        let mut config = Self {
            value,
            home,
            path,
            runtime_port: None,
        };
        if save {
            config.save();
        }
        if let Some(port) = port {
            config.runtime_port = Some(
                port.parse::<u16>()
                    .map_err(|_| anyhow::anyhow!("AIPULSE_PORT inválido"))?,
            );
        }
        Ok(config)
    }
    pub fn port(&self) -> anyhow::Result<u16> {
        if let Some(port) = self.runtime_port {
            return Ok(port);
        }
        number(&self.value["port"])
            .filter(|p| p.fract() == 0.0 && (0.0..=65535.0).contains(p))
            .map(|p| p as u16)
            .ok_or_else(|| anyhow::anyhow!("Puerto inválido"))
    }
    pub fn set_runtime_port(&mut self, port: u16) {
        self.runtime_port = Some(port);
    }
    pub fn effective_value(&self) -> Value {
        let mut value = self.value.clone();
        if let Ok(port) = self.port() {
            value["port"] = json!(port);
        }
        value
    }
    pub fn save(&self) {
        if let Ok(s) = serde_json::to_string_pretty(&self.value) {
            let _ = std::fs::write(&self.path, s);
        }
    }
    pub fn update_config(&mut self, partial: &Value) -> Value {
        if let Some(obj) = partial.as_object() {
            for (k, v) in obj {
                self.value[k] = v.clone();
            }
            self.save();
        }
        self.value.clone()
    }
    pub fn apply_http(&mut self, body: &mut Value) -> Result<(), &'static str> {
        if body.get("ntfyTopic").is_some() {
            let topic = if truthy(&body["ntfyTopic"]) {
                text(&body["ntfyTopic"]).trim().to_owned()
            } else {
                String::new()
            };
            if !(8..=64).contains(&topic.len())
                || !topic
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
            {
                return Err("ntfyTopic inválido: 8-64 caracteres [A-Za-z0-9_-]");
            }
            body["ntfyTopic"] = json!(topic);
        }
        if let Some(hosts) = body["sshHosts"].as_array_mut() {
            for h in hosts {
                if let Some(obj) = h.as_object_mut() {
                    obj.remove("hasKeyPath");
                    obj.remove("keyName");
                    if !obj
                        .get("keyPath")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.trim().is_empty())
                    {
                        if let Some(old) = self.value["sshHosts"]
                            .as_array()
                            .and_then(|a| a.iter().find(|p| p["target"] == h["target"]))
                        {
                            if truthy(&old["keyPath"]) {
                                h["keyPath"] = old["keyPath"].clone();
                            }
                        }
                    }
                }
            }
        }
        let mut partial = json!({});
        for k in [
            "soundEnabled",
            "soundTone",
            "desktopNotifications",
            "alwaysOnTop",
            "autoHideFullscreen",
            "launchAtStartup",
            "opacity",
            "ntfyEnabled",
            "ntfyTopic",
            "ntfyPushLocalAlerts",
            "tunnelEnabled",
            "agyFiveHourLimitM",
            "agySevenDayLimitM",
            "sshHosts",
            "windowPosition",
        ] {
            if let Some(v) = body.get(k) {
                partial[k] = v.clone();
            }
        }
        self.update_config(&partial);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn runtime_port_does_not_reach_disk_and_numeric_strings_work() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("fixture.json");
        std::fs::write(
            &p,
            r#"{"port":"32123","remoteAuthToken":"test","ntfyTopic":"test-topic"}"#,
        )
        .unwrap();
        assert_eq!(
            Config::load_at(p.clone(), d.path().into(), None)
                .unwrap()
                .port()
                .unwrap(),
            32123
        );
        let mut c = Config::load_at(p.clone(), d.path().into(), Some("19877")).unwrap();
        assert_eq!(c.port().unwrap(), 19877);
        c.set_runtime_port(32124);
        c.update_config(&json!({"opacity":0.5}));
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap();
        assert_eq!(saved["port"], "32123");
        assert_eq!(c.effective_value()["port"], 32124);
        assert_eq!(text(&json!(97.0)), "97");
    }
    #[test]
    fn defaults_load_merge_repair_and_save() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("fixture.json");
        let c = Config::load_at(p.clone(), d.path().into(), Some("0")).unwrap();
        assert_eq!(c.port().unwrap(), 0);
        assert_eq!(c.value["remoteAuthToken"].as_str().unwrap().len(), 32);
        std::fs::write(
            &p,
            r#"{"remoteAuthToken":"","ntfyTopic":null,"bindHost":"","custom":7}"#,
        )
        .unwrap();
        let mut c = Config::load_at(p.clone(), d.path().into(), None).unwrap();
        assert_eq!(c.value["bindHost"], "127.0.0.1");
        assert_eq!(c.value["custom"], 7);
        c.update_config(&json!({"port":42,"custom":8}));
        assert_eq!(
            serde_json::from_str::<Value>(&std::fs::read_to_string(p).unwrap()).unwrap()["port"],
            42
        );
    }
    #[test]
    fn malformed_and_http_validation() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("fixture.json");
        std::fs::write(&p, "{").unwrap();
        let mut c = Config::load_at(p.clone(), d.path().into(), None).unwrap();
        assert_eq!(c.value["opacity"], 1.0);
        assert_eq!(std::fs::read_to_string(p).unwrap(), "{");
        assert!(c.apply_http(&mut json!({"ntfyTopic":"bad"})).is_err());
        c.value["sshHosts"] = json!([{"target":"host","keyPath":"C:/clave"}]);
        c.apply_http(&mut json!({"port":123,"sshHosts":[{"target":"host","keyName":"clave","hasKeyPath":true}]})).unwrap();
        assert_eq!(c.value["port"], 19876);
        assert_eq!(c.value["sshHosts"][0]["keyPath"], "C:/clave");
        assert!(c.value["sshHosts"][0].get("keyName").is_none());
    }
    #[test]
    fn locate_home_via_pointer_next_to_installed_exe() {
        let repo = tempfile::tempdir().unwrap();
        std::fs::write(repo.path().join("config.example.json"), "{}").unwrap();
        let install = tempfile::tempdir().unwrap();
        let exe = install.path().join("AI Pulse Widget.exe");
        let cwd = tempfile::tempdir().unwrap();
        assert!(discover_home(None, &exe, cwd.path()).is_err());
        std::fs::write(
            install.path().join("aipulse-home.txt"),
            format!("\u{feff}{}\r\n", repo.path().display()),
        )
        .unwrap();
        assert_eq!(
            discover_home(None, &exe, cwd.path()).unwrap(),
            normalize_path(repo.path())
        );
        std::fs::write(install.path().join("aipulse-home.txt"), "relativo").unwrap();
        assert!(discover_home(None, &exe, cwd.path()).is_err());
    }
    #[test]
    fn locate_exe_then_cwd_and_override() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("config.example.json"), "{}").unwrap();
        std::fs::create_dir_all(d.path().join("nested")).unwrap();
        assert_eq!(
            discover_home(None, &d.path().join("bin/app.exe"), Path::new("Z:/nada")).unwrap(),
            d.path()
        );
        let canon = discover_home(
            Some(PathBuf::from("nested/..")),
            Path::new("Z:/nada/app.exe"),
            d.path(),
        )
        .unwrap();
        assert!(canon.is_absolute());
        assert_eq!(canon, d.path());
        assert!(discover_home(Some("X:/custom".into()), Path::new("app"), d.path()).is_err());
        let empty_dir = tempfile::tempdir().unwrap();
        assert!(discover_home(Some(empty_dir.path().into()), Path::new("app"), d.path()).is_err());
        assert!(
            Config::load_at(d.path().join("fixture.json"), d.path().into(), Some("no")).is_err()
        );
    }
    #[test]
    fn task11_normalize_path_converts_verbatim_unc_and_preserves_drive_letter() {
        assert_eq!(
            normalize_path(Path::new(r"\\?\UNC\server\share\equipo\proyecto\sub\..")),
            PathBuf::from(r"\\server\share\equipo\proyecto")
        );
        assert_eq!(
            normalize_path(Path::new("//?/UNC/server/share/equipo/proyecto")),
            PathBuf::from(r"\\server\share\equipo\proyecto")
        );
        assert_eq!(
            normalize_path(Path::new(r"\\?\E:\Repositorios\widget\nested\..")),
            PathBuf::from(r"E:\Repositorios\widget")
        );
        // Unidades mapeadas (ej. Z:\) conservan la letra sin resolver a UNC
        assert_eq!(
            normalize_path(Path::new(r"Z:\unidad-mapeada\widget\nested\.\..")),
            PathBuf::from(r"Z:\unidad-mapeada\widget")
        );
    }
}
