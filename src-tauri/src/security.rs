//! Frontera entre datos del usuario y ejecución con privilegios.
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

pub fn is_elevated() -> bool {
    crate::services::unelevated::elevated().unwrap_or(true)
}

pub fn aipulse_env(name: &str) -> Option<OsString> {
    env_with_policy(is_elevated(), name, |name| std::env::var_os(name))
}

fn env_with_policy(
    elevated: bool,
    name: &str,
    read: impl FnOnce(&str) -> Option<OsString>,
) -> Option<OsString> {
    if elevated {
        None
    } else {
        read(name)
    }
}

pub fn dangerous_environment(name: &str) -> bool {
    let n = name.to_ascii_uppercase();
    n.starts_with("AIPULSE_")
        || n.starts_with("WEBVIEW2_")
        || n == "COR_ENABLE_PROFILING"
        || n.starts_with("COR_PROFILER")
        || n.starts_with("COMPLUS_")
        || n.starts_with("CORECLR_")
        || n == "DOTNET_STARTUP_HOOKS"
        || n.starts_with("DOTNET_") && (n.contains("PROFIL") || n.contains("STARTUP_HOOK"))
}

/// Se llama antes de inicializar Tauri/WebView2 o crear cualquier hilo.
pub fn scrub_environment(elevated: bool) {
    if elevated {
        let names: Vec<_> = std::env::vars_os()
            .map(|(k, _)| k)
            .filter(|k| dangerous_environment(&k.to_string_lossy()))
            .collect();
        for name in names {
            std::env::remove_var(name);
        }
    }
}

pub fn windows_directory() -> std::io::Result<PathBuf> {
    #[cfg(windows)]
    {
        let mut buf = [0u16; 32768];
        let n = unsafe {
            windows::Win32::System::SystemInformation::GetWindowsDirectoryW(Some(&mut buf))
        } as usize;
        if n == 0 || n >= buf.len() {
            return Err(std::io::Error::last_os_error());
        }
        Ok(PathBuf::from(String::from_utf16_lossy(&buf[..n])))
    }
    #[cfg(not(windows))]
    {
        Err(std::io::Error::other("Sólo Windows"))
    }
}

#[cfg(windows)]
fn machine_value(key: &str, value: &str) -> std::io::Result<String> {
    use windows::{core::PCWSTR, Win32::System::Registry::*};
    let key: Vec<u16> = key.encode_utf16().chain(Some(0)).collect();
    let value: Vec<u16> = value.encode_utf16().chain(Some(0)).collect();
    let mut buf = vec![0u16; 32768];
    let mut size = (buf.len() * 2) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(key.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND | RRF_SUBKEY_WOW6464KEY,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    if status.0 != 0 {
        return Err(std::io::Error::from_raw_os_error(status.0 as i32));
    }
    Ok(String::from_utf16_lossy(
        &buf[..(size as usize / 2).saturating_sub(1)],
    ))
}

/// Expande exclusivamente referencias de máquina; nunca consulta HKCU ni el entorno heredado.
fn expand_machine(raw: &str, values: &[(String, String)]) -> std::io::Result<String> {
    let mut result = raw.to_owned();
    for _ in 0..16 {
        let Some(start) = result.find('%') else {
            return Ok(result);
        };
        let tail = &result[start + 1..];
        let end = tail
            .find('%')
            .ok_or_else(|| std::io::Error::other("Variable de máquina inválida"))?;
        let value = values
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&tail[..end]))
            .ok_or_else(|| std::io::Error::other("Variable de máquina desconocida"))?;
        result.replace_range(start..start + end + 2, &value.1);
    }
    Err(std::io::Error::other("Expansión de máquina recursiva"))
}

pub fn powershell_environment(
    cmd: &mut tokio::process::Command,
    elevated: bool,
) -> std::io::Result<()> {
    if !elevated {
        return Ok(());
    }
    #[cfg(windows)]
    {
        let root = windows_directory()?;
        let current = r"SOFTWARE\Microsoft\Windows\CurrentVersion";
        let program_files = machine_value(current, "ProgramFilesDir")?;
        let program_data = machine_value(
            r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList",
            "ProgramData",
        )?;
        let drive = root
            .components()
            .next()
            .unwrap()
            .as_os_str()
            .to_string_lossy()
            .into_owned();
        let values = vec![
            ("SystemRoot".into(), root.display().to_string()),
            ("windir".into(), root.display().to_string()),
            ("SystemDrive".into(), drive.clone()),
            ("ProgramFiles".into(), program_files.clone()),
            ("ProgramData".into(), program_data.clone()),
        ];
        let path = expand_machine(
            &machine_value(
                r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
                "Path",
            )?,
            &values,
        )?;
        let program_data = expand_machine(&program_data, &values)?;
        // SystemRoot\Temp tiene ACL de máquina y evita el TEMP elegido por HKCU.
        let temp = root.join("Temp");
        cmd.env_clear()
            .env("PATH", path)
            .env("TEMP", &temp)
            .env("TMP", &temp)
            .env("SystemRoot", &root)
            .env("windir", &root)
            .env("SystemDrive", drive)
            .env("ComSpec", root.join("System32/cmd.exe"))
            .env("ProgramFiles", &program_files)
            .env("ProgramW6432", &program_files)
            .env("ProgramData", program_data)
            .env(
                "PSModulePath",
                format!(
                    "{};{}",
                    root.join("System32/WindowsPowerShell/v1.0/Modules")
                        .display(),
                    Path::new(&program_files)
                        .join("WindowsPowerShell/Modules")
                        .display()
                ),
            )
            .env("PATHEXT", ".COM;.EXE;.BAT;.CMD")
            .env("OS", "Windows_NT")
            .current_dir(root.join("System32"));
        for name in [
            "USERPROFILE",
            "USERNAME",
            "LOCALAPPDATA",
            "APPDATA",
            "HOMEDRIVE",
            "HOMEPATH",
            "PROCESSOR_ARCHITECTURE",
            "PROCESSOR_IDENTIFIER",
            "PROCESSOR_LEVEL",
            "PROCESSOR_REVISION",
            "NUMBER_OF_PROCESSORS",
        ] {
            if let Some(value) = std::env::var_os(name) {
                cmd.env(name, value);
            }
        }
        if let Ok(p) = machine_value(current, "ProgramFilesDir (x86)") {
            cmd.env("ProgramFiles(x86)", p);
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
        Err(std::io::Error::other("Sólo Windows"))
    }
}

fn explorer_command(root: &Path, url: &str) -> tokio::process::Command {
    let mut cmd = crate::services::runtime::command(root.join("explorer.exe"));
    cmd.arg(url);
    cmd
}

pub fn open_url_unelevated(url: &str) -> std::io::Result<()> {
    let mut cmd = explorer_command(&windows_directory()?, url);
    let mut child = crate::services::unelevated::spawn(&mut cmd)?;
    // Conservar el Job hasta que Explorer haya transferido la solicitud.
    tauri::async_runtime::spawn(async move {
        let _ = child.wait().await;
    });
    Ok(())
}

fn trusted_image(
    image: &Path,
    own: &Path,
    program_files: &Path,
    elevated: bool,
    protected: bool,
) -> bool {
    let normalize = |p: &Path| {
        crate::config::normalize_path(p)
            .to_string_lossy()
            .to_ascii_lowercase()
    };
    if normalize(image) == normalize(own) {
        return true;
    }
    if elevated || !protected {
        return false;
    }
    let image = crate::config::normalize_path(image);
    let parent = image.parent().map(normalize).unwrap_or_default();
    let root = normalize(program_files);
    let name = image.file_name().unwrap_or_default().to_string_lossy();
    (name.eq_ignore_ascii_case("AI Pulse Widget.exe") || name.eq_ignore_ascii_case("ai-pulse.exe"))
        && (parent == root || parent.starts_with(&(root + "\\")))
}

/// Se usa exclusivamente desde un proceso no elevado. Comprueba cada ancestro,
/// porque poder renombrar el directorio padre también permite sustituir el exe.
#[cfg(windows)]
fn protected_image_path(image: &Path, root: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows::{
        core::PCWSTR,
        Win32::{Foundation::CloseHandle, Storage::FileSystem::*},
    };
    let image = crate::config::normalize_path(image);
    let root = crate::config::normalize_path(root);
    let Ok(relative) = image.strip_prefix(&root) else {
        return false;
    };
    let mut paths = vec![root.clone()];
    let mut path = root;
    for component in relative.components() {
        path.push(component);
        paths.push(path.clone());
    }
    for path in paths {
        let wide: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        unsafe {
            let attrs = GetFileAttributesW(PCWSTR(wide.as_ptr()));
            if attrs == INVALID_FILE_ATTRIBUTES || attrs & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
                return false;
            }
            // Probar permisos individualmente, sin crear ni modificar nada.
            for access in [0x2u32, 0x4, 0x40, 0x10000, 0x40000, 0x80000] {
                match CreateFileW(
                    PCWSTR(wide.as_ptr()),
                    access,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    None,
                    OPEN_EXISTING,
                    FILE_FLAG_BACKUP_SEMANTICS,
                    None,
                ) {
                    Ok(handle) => {
                        let _ = CloseHandle(handle);
                        return false;
                    }
                    Err(error) if error.code().0 as u32 & 0xffff == 5 => {}
                    Err(_) => return false,
                }
            }
        }
    }
    true
}

pub fn trusted_listener(port: u16, client_port: u16) -> std::io::Result<bool> {
    #[cfg(windows)]
    {
        use windows::{
            core::PWSTR,
            Win32::{
                Foundation::CloseHandle, NetworkManagement::IpHelper::*,
                Networking::WinSock::AF_INET, System::Threading::*,
            },
        };
        unsafe {
            let mut size = 0;
            let _ = GetExtendedTcpTable(
                None,
                &mut size,
                false,
                AF_INET.0 as u32,
                TCP_TABLE_OWNER_PID_ALL,
                0,
            );
            if size == 0 {
                return Ok(false);
            }
            // Vec<u64> mantiene la alineación requerida por MIB_TCPTABLE_OWNER_PID.
            let mut table = vec![0u64; (size as usize).div_ceil(8)];
            let status = GetExtendedTcpTable(
                Some(table.as_mut_ptr().cast()),
                &mut size,
                false,
                AF_INET.0 as u32,
                TCP_TABLE_OWNER_PID_ALL,
                0,
            );
            if status != 0 {
                return Err(std::io::Error::from_raw_os_error(status as i32));
            }
            let table = &*(table.as_ptr().cast::<MIB_TCPTABLE_OWNER_PID>());
            let rows =
                std::slice::from_raw_parts(table.table.as_ptr(), table.dwNumEntries as usize);
            for row in rows {
                if row.dwLocalAddr.to_ne_bytes() != [127, 0, 0, 1]
                    || u16::from_be(row.dwLocalPort as u16) != port
                    || row.dwState != 2
                {
                    continue;
                }
                // Verificar también el socket ya conectado: cerrar/reabrir el listener
                // entre la consulta y el envío no puede redirigir el bearer a otro PID.
                if !rows.iter().any(|connection| {
                    connection.dwOwningPid == row.dwOwningPid
                        && connection.dwLocalAddr == row.dwLocalAddr
                        && connection.dwLocalPort == row.dwLocalPort
                        && connection.dwRemoteAddr.to_ne_bytes() == [127, 0, 0, 1]
                        && u16::from_be(connection.dwRemotePort as u16) == client_port
                        && connection.dwState == 5
                }) {
                    continue;
                }
                let process =
                    OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, row.dwOwningPid)
                        .map_err(|e| std::io::Error::other(e.to_string()))?;
                let mut buf = vec![0u16; 32768];
                let mut len = buf.len() as u32;
                let result = QueryFullProcessImageNameW(
                    process,
                    PROCESS_NAME_WIN32,
                    PWSTR(buf.as_mut_ptr()),
                    &mut len,
                );
                let _ = CloseHandle(process);
                result.map_err(|e| std::io::Error::other(e.to_string()))?;
                let image = PathBuf::from(String::from_utf16_lossy(&buf[..len as usize]));
                let own = std::env::current_exe()?;
                let program_files = PathBuf::from(machine_value(
                    r"SOFTWARE\Microsoft\Windows\CurrentVersion",
                    "ProgramFilesDir",
                )?);
                let elevated = is_elevated();
                let protected = !elevated && protected_image_path(&image, &program_files);
                return Ok(trusted_image(
                    &image,
                    &own,
                    &program_files,
                    elevated,
                    protected,
                ));
            }
            Ok(false)
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (port, client_port);
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn explorer_receives_an_absolute_executable_and_one_literal_argument() {
        let root = tempfile::tempdir().unwrap();
        let url = "https://example.invalid/a?q=space%20quote%22&other=1#fragment";
        let cmd = explorer_command(root.path(), url);
        assert_eq!(cmd.as_std().get_program(), root.path().join("explorer.exe"));
        assert_eq!(
            cmd.as_std().get_args().collect::<Vec<_>>(),
            vec![std::ffi::OsStr::new(url)]
        );
    }
    #[test]
    fn environment_policy_is_injected() {
        for name in [
            "AIPULSE_HOME",
            "AIPULSE_PORT",
            "AIPULSE_DATA_DIR",
            "AIPULSE_SANDBOX",
            "AIPULSE_NO_HANDOVER",
            "AIPULSE_FUTURE",
        ] {
            assert!(env_with_policy(true, name, |_| panic!("No leer HKCU")).is_none());
            assert_eq!(
                env_with_policy(false, name, |_| Some("fixture".into())),
                Some("fixture".into())
            );
        }
    }
    #[test]
    fn injection_environment_names_are_case_insensitive() {
        for name in [
            "webview2_browser_executable_folder",
            "COR_ENABLE_PROFILING",
            "COR_PROFILER_PATH_64",
            "COMPLUS_Version",
            "CORECLR_ENABLE_PROFILING",
            "DOTNET_STARTUP_HOOKS",
            "DOTNET_PROFILER",
            "DOTNET_ENABLE_PROFILING",
        ] {
            assert!(dangerous_environment(name), "{name}");
        }
        assert!(!dangerous_environment("USERPROFILE"));
    }
    #[test]
    fn machine_expansion_never_uses_user_environment() {
        let vars = vec![("SystemRoot".into(), "C:\\Windows".into())];
        assert_eq!(
            expand_machine("%systemroot%\\System32", &vars).unwrap(),
            "C:\\Windows\\System32"
        );
        assert!(expand_machine("%USERPROFILE%\\bin", &vars).is_err());
    }
    #[test]
    fn handover_image_policy_injects_elevation() {
        let own = Path::new(r"C:\Program Files\AI Pulse Widget\AI Pulse Widget.exe");
        let pf = Path::new(r"C:\Program Files");
        for elevated in [false, true] {
            assert!(trusted_image(own, own, pf, elevated, false));
            for untrusted in [
                r"E:\repo\AI Pulse Widget.exe",
                r"C:\Users\user\ai-pulse.exe",
                r"C:\Program FilesFake\AI Pulse Widget.exe",
                r"C:\Program Files\Other\evil.exe",
            ] {
                assert!(!trusted_image(
                    Path::new(untrusted),
                    own,
                    pf,
                    elevated,
                    true
                ));
            }
        }
        let other = Path::new(r"C:\Program Files\Other\ai-pulse.exe");
        assert!(!trusted_image(other, own, pf, true, true));
        assert!(trusted_image(other, own, pf, false, true));
        assert!(!trusted_image(other, own, pf, false, false));
    }
    #[test]
    #[cfg(windows)]
    fn elevated_powershell_gets_explicit_machine_environment() {
        let mut cmd = tokio::process::Command::new("unused.exe");
        cmd.env("WEBVIEW2_BROWSER_EXECUTABLE_FOLDER", "attacker")
            .env("COR_PROFILER_PATH", "attacker");
        powershell_environment(&mut cmd, true).unwrap();
        let vars: std::collections::HashMap<_, _> = cmd
            .as_std()
            .get_envs()
            .filter_map(|(k, v)| {
                v.map(|v| {
                    (
                        k.to_string_lossy().to_ascii_uppercase(),
                        v.to_string_lossy().into_owned(),
                    )
                })
            })
            .collect();
        assert!(!vars.contains_key("COR_PROFILER_PATH"));
        assert!(!vars.contains_key("WEBVIEW2_BROWSER_EXECUTABLE_FOLDER"));
        let root = windows_directory().unwrap();
        assert_eq!(Path::new(&vars["TEMP"]), root.join("Temp"));
        assert_eq!(vars["TEMP"], vars["TMP"]);
        assert_eq!(vars["PSMODULEPATH"].split(';').count(), 2);
        assert!(!vars["PATH"].contains('%'));
        assert!(vars["PSMODULEPATH"].contains("System32"));
        let mut dev = tokio::process::Command::new("unused.exe");
        dev.env("fixture", "preserved");
        powershell_environment(&mut dev, false).unwrap();
        assert_eq!(dev.as_std().get_envs().count(), 1);
    }
}
