use std::path::{Path, PathBuf};
use std::process::Command;
#[cfg(not(windows))]
use tauri_plugin_autostart::ManagerExt;

pub const ELEVATED_STARTUP_TASK: &str = "AI Pulse Widget (elevado)";
pub const STARTED_MESSAGE: &str = "AI Pulse Widget iniciado en el escritorio.";
pub fn desktop_command(exe: &Path) -> Command {
    let mut command = Command::new(exe);
    command
        .env_remove("ELECTRON_RUN_AS_NODE")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x00000008 | 0x00000200);
    }
    command
}
pub fn launch_desktop() -> std::io::Result<()> {
    // Al soltar Child no se espera ni se termina el proceso, como child.unref().
    desktop_command(&std::env::current_exe()?).spawn()?;
    println!("{STARTED_MESSAGE}");
    Ok(())
}
fn login_policy(has_task: bool, enabled: bool) -> (Option<bool>, bool) {
    (has_task.then_some(enabled), !has_task && enabled)
}
pub fn sandbox() -> bool {
    ai_pulse::security::aipulse_env("AIPULSE_SANDBOX").as_deref() == Some(std::ffi::OsStr::new("1"))
}
pub fn quiet(program: &str, args: &[&str]) -> bool {
    let program = ai_pulse::security::windows_directory()
        .map(|root| root.join("System32").join(format!("{program}.exe")));
    let Ok(program) = program else {
        return false;
    };
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    cmd.status().is_ok_and(|s| s.success())
}

// El binario Rust reemplaza electron + directorio JS; no lleva ELECTRON_RUN_AS_NODE.
pub fn run_entry(root: &Path, exe: PathBuf) -> PathBuf {
    let packed = root.join("dist/win-unpacked/AI Pulse Widget.exe");
    if packed.is_file() {
        packed
    } else {
        exe
    }
}

pub fn apply_login(app: &tauri::AppHandle, enabled: bool) {
    if sandbox() {
        return;
    }
    #[cfg(windows)]
    {
        let has_task = quiet("schtasks", &["/Query", "/TN", ELEVATED_STARTUP_TASK]);
        let (task_enabled, run_enabled) = login_policy(has_task, enabled);
        if let Some(enabled) = task_enabled {
            quiet(
                "schtasks",
                &[
                    "/Change",
                    "/TN",
                    ELEVATED_STARTUP_TASK,
                    if enabled { "/ENABLE" } else { "/DISABLE" },
                ],
            );
        }
        let key = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
        if !run_enabled {
            quiet("reg", &["delete", key, "/v", "AI Pulse Widget", "/f"]);
        } else if let Ok(exe) = std::env::current_exe() {
            let root = ai_pulse::config::resolve_home()
                .unwrap_or_else(|_| exe.parent().unwrap_or(&exe).to_path_buf());
            let value = format!("\"{}\"", run_entry(&root, exe).display());
            quiet(
                "reg",
                &[
                    "add",
                    key,
                    "/v",
                    "AI Pulse Widget",
                    "/t",
                    "REG_SZ",
                    "/d",
                    &value,
                    "/f",
                ],
            );
        }
    }
    #[cfg(not(windows))]
    {
        if enabled {
            let _ = app.autolaunch().enable();
        } else {
            let _ = app.autolaunch().disable();
        }
    }
    let _ = app;
}

pub fn relaunch_elevated(app: &tauri::AppHandle) -> bool {
    #[cfg(windows)]
    {
        if sandbox()
            || ai_pulse::security::aipulse_env("AIPULSE_NO_ELEVATE").as_deref()
                == Some(std::ffi::OsStr::new("1"))
        {
            return false;
        }
        if quiet("net", &["session"])
            || !quiet("schtasks", &["/Query", "/TN", ELEVATED_STARTUP_TASK])
        {
            return false;
        }
        tauri_plugin_single_instance::destroy(app);
        if quiet("schtasks", &["/Run", "/TN", ELEVATED_STARTUP_TASK]) {
            return true;
        }
        // Si falla /Run se vuelve a adquirir la exclusión antes de continuar.
        if app
            .plugin(tauri_plugin_single_instance::init(crate::second_instance))
            .is_err()
        {
            return true;
        }
    }
    let _ = app;
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn elevated_task_excludes_run_entry_and_preserves_disabled_setting() {
        assert_eq!(login_policy(true, true), (Some(true), false));
        assert_eq!(login_policy(true, false), (Some(false), false));
        assert_eq!(login_policy(false, true), (None, true));
        assert_eq!(login_policy(false, false), (None, false));
    }
    #[test]
    fn desktop_launcher_removes_electron_node_mode_without_shell() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("AI Pulse Widget.exe");
        let cmd = desktop_command(&exe);
        assert_eq!(cmd.get_program(), exe.as_os_str());
        assert_eq!(cmd.get_args().count(), 0);
        assert!(cmd
            .get_envs()
            .any(|(key, value)| key == "ELECTRON_RUN_AS_NODE" && value.is_none()));
    }
    #[test]
    fn prefers_packed_executable_only_when_present() {
        let d = tempfile::tempdir().unwrap();
        let fallback = d.path().join("ai-pulse.exe");
        assert_eq!(run_entry(d.path(), fallback.clone()), fallback);
        let packed = d.path().join("dist/win-unpacked/AI Pulse Widget.exe");
        std::fs::create_dir_all(packed.parent().unwrap()).unwrap();
        std::fs::write(&packed, []).unwrap();
        assert_eq!(run_entry(d.path(), fallback), packed);
    }
}
