//! Los ejecutables del usuario nunca heredan el token elevado del widget.
use std::{io, process::ExitStatus};
use tokio::process::{ChildStderr, ChildStdin, ChildStdout, Command};

pub struct Child {
    pub stdin: Option<ChildStdin>,
    pub stdout: Option<ChildStdout>,
    pub stderr: Option<ChildStderr>,
    inner: Inner,
}
enum Inner {
    Direct(tokio::process::Child),
    #[cfg(windows)]
    Shell(native::Process),
}
impl From<tokio::process::Child> for Child {
    fn from(mut c: tokio::process::Child) -> Self {
        Self {
            stdin: c.stdin.take(),
            stdout: c.stdout.take(),
            stderr: c.stderr.take(),
            inner: Inner::Direct(c),
        }
    }
}
impl Child {
    #[cfg(test)]
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        match &mut self.inner {
            Inner::Direct(c) => c.try_wait(),
            #[cfg(windows)]
            Inner::Shell(c) => c.try_wait(),
        }
    }
    pub fn id(&self) -> Option<u32> {
        match &self.inner {
            Inner::Direct(c) => c.id(),
            #[cfg(windows)]
            Inner::Shell(c) => Some(c.pid),
        }
    }
    pub async fn wait(&mut self) -> io::Result<ExitStatus> {
        match &mut self.inner {
            Inner::Direct(c) => c.wait().await,
            #[cfg(windows)]
            Inner::Shell(c) => c.wait().await,
        }
    }
    pub async fn kill(&mut self) -> io::Result<()> {
        match &mut self.inner {
            Inner::Direct(c) => c.kill().await,
            #[cfg(windows)]
            Inner::Shell(c) => c.kill(),
        }
    }
    pub async fn wait_with_output(mut self) -> io::Result<std::process::Output> {
        use tokio::io::AsyncReadExt;
        self.stdin.take();
        let mut stdout = self.stdout.take();
        let mut stderr = self.stderr.take();
        let out = async {
            let mut v = Vec::new();
            if let Some(s) = &mut stdout {
                s.read_to_end(&mut v).await?;
            }
            Ok::<_, io::Error>(v)
        };
        let err = async {
            let mut v = Vec::new();
            if let Some(s) = &mut stderr {
                s.read_to_end(&mut v).await?;
            }
            Ok::<_, io::Error>(v)
        };
        let (status, stdout, stderr) = tokio::try_join!(self.wait(), out, err)?;
        Ok(std::process::Output {
            status,
            stdout,
            stderr,
        })
    }
}

/// Un error consultando elevación también cierra el acceso: no hay fallback.
pub fn elevated() -> io::Result<bool> {
    #[cfg(windows)]
    {
        native::elevated()
    }
    #[cfg(not(windows))]
    {
        Ok(false)
    }
}
fn spawn_with_policy(
    elevation: io::Result<bool>,
    direct: impl FnOnce() -> io::Result<Child>,
    shell: impl FnOnce() -> io::Result<Child>,
) -> io::Result<Child> {
    if elevation? {
        shell()
    } else {
        direct()
    }
}
pub fn spawn(cmd: &mut Command) -> io::Result<Child> {
    let cmd = std::cell::RefCell::new(cmd);
    let result = spawn_with_policy(
        elevated(),
        || {
            // Esta rama se alcanza exclusivamente si TokenElevation confirmó false.
            cmd.borrow_mut().spawn().map(Child::from)
        },
        || {
            #[cfg(windows)]
            {
                native::spawn(cmd.borrow().as_std())
            }
            #[cfg(not(windows))]
            {
                unreachable!()
            }
        },
    );
    if let Err(e) = &result {
        eprintln!("[seguridad] No se inició el proceso sin elevación: {e}");
    }
    result
}

#[cfg(windows)]
mod native {
    use super::*;
    use std::{
        ffi::{OsStr, OsString},
        os::windows::{
            ffi::OsStrExt,
            io::{FromRawHandle, OwnedHandle},
            process::ExitStatusExt,
        },
        path::PathBuf,
    };
    use windows::{
        core::{PCWSTR, PWSTR},
        Win32::{
            Foundation::*,
            Security::*,
            System::{Pipes::*, Threading::*},
            UI::WindowsAndMessaging::*,
        },
    };

    struct Handle(HANDLE);
    // Los handles son propiedad exclusiva y Windows permite usarlos entre hilos.
    unsafe impl Send for Handle {}
    impl Drop for Handle {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
    impl Handle {
        fn owned(self) -> OwnedHandle {
            let h = self.0;
            std::mem::forget(self);
            unsafe { OwnedHandle::from_raw_handle(h.0) }
        }
    }
    fn win(e: windows::core::Error) -> io::Error {
        io::Error::from_raw_os_error(e.code().0 & 0xffff)
    }
    fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
        s.as_ref().encode_wide().chain(Some(0)).collect()
    }
    fn token(process: HANDLE, rights: TOKEN_ACCESS_MASK) -> io::Result<Handle> {
        let mut h = HANDLE::default();
        unsafe {
            OpenProcessToken(process, rights, &mut h).map_err(win)?;
        }
        Ok(Handle(h))
    }
    fn token_elevated(h: HANDLE) -> io::Result<bool> {
        let mut elevation = TOKEN_ELEVATION::default();
        let mut len = 0;
        unsafe {
            GetTokenInformation(
                h,
                TokenElevation,
                Some((&mut elevation as *mut TOKEN_ELEVATION).cast()),
                std::mem::size_of_val(&elevation) as u32,
                &mut len,
            )
            .map_err(win)?;
        }
        Ok(elevation.TokenIsElevated != 0)
    }
    pub(super) fn elevated() -> io::Result<bool> {
        token_elevated(token(unsafe { GetCurrentProcess() }, TOKEN_QUERY)?.0)
    }
    pub(super) struct Process {
        handle: Handle,
        pub pid: u32,
        done: bool,
    }
    impl Process {
        pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
            unsafe {
                match WaitForSingleObject(self.handle.0, 0) {
                    WAIT_OBJECT_0 => {
                        let mut status = 0;
                        GetExitCodeProcess(self.handle.0, &mut status).map_err(win)?;
                        self.done = true;
                        Ok(Some(ExitStatus::from_raw(status)))
                    }
                    WAIT_TIMEOUT => Ok(None),
                    _ => Err(io::Error::last_os_error()),
                }
            }
        }
        pub async fn wait(&mut self) -> io::Result<ExitStatus> {
            loop {
                if let Some(status) = self.try_wait()? {
                    return Ok(status);
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        }
        pub fn kill(&mut self) -> io::Result<()> {
            if !self.done {
                unsafe {
                    TerminateProcess(self.handle.0, 1).map_err(win)?;
                }
            }
            Ok(())
        }
    }
    impl Drop for Process {
        fn drop(&mut self) {
            let _ = self.kill();
        }
    }

    // Tokio envuelve los handles de stdio de Windows con IO bloqueante en su
    // pool. Los extremos del padre nunca son heredables.
    fn pipe(parent_writes: bool) -> io::Result<(OwnedHandle, Handle)> {
        let sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            bInheritHandle: true.into(),
            ..Default::default()
        };
        let mut read = HANDLE::default();
        let mut write = HANDLE::default();
        unsafe {
            CreatePipe(&mut read, &mut write, Some(&sa), 65536).map_err(win)?;
        }
        let (parent, child) = if parent_writes {
            (Handle(write), Handle(read))
        } else {
            (Handle(read), Handle(write))
        };
        unsafe {
            SetHandleInformation(parent.0, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0)).map_err(win)?;
        }
        Ok((parent.owned(), child))
    }
    // Cotización de argv según CommandLineToArgvW/CRT; nunca se arma un shell.
    pub(super) fn quote(value: &OsStr) -> Vec<u16> {
        let mut out = vec![34];
        let mut slashes = 0;
        for c in value.encode_wide() {
            if c == 92 {
                slashes += 1;
                continue;
            }
            out.extend(std::iter::repeat_n(
                92,
                if c == 34 { 2 * slashes + 1 } else { slashes },
            ));
            slashes = 0;
            out.push(c);
        }
        out.extend(std::iter::repeat_n(92, 2 * slashes));
        out.push(34);
        out
    }
    fn executable(program: &OsStr) -> io::Result<PathBuf> {
        let p = PathBuf::from(program);
        if p.is_absolute() {
            return Ok(p);
        }
        // Sólo se resuelve un binario para ejecutarlo con el token del shell.
        for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
            if !dir.is_absolute() {
                continue;
            }
            for name in [
                OsString::from(program),
                OsString::from(format!("{}.exe", program.to_string_lossy())),
            ] {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Ok(candidate);
                }
            }
        }
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "No se encontró el ejecutable del usuario",
        ))
    }
    pub(super) fn spawn(cmd: &std::process::Command) -> io::Result<Child> {
        unsafe {
            let shell = GetShellWindow();
            if shell.0.is_null() {
                return Err(io::Error::other("No hay shell de usuario"));
            }
            let mut pid = 0;
            GetWindowThreadProcessId(shell, Some(&mut pid));
            let shell_process =
                Handle(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).map_err(win)?);
            let shell_token = token(shell_process.0, TOKEN_QUERY | TOKEN_DUPLICATE)?;
            if token_elevated(shell_token.0)? {
                return Err(io::Error::other(
                    "El shell está elevado; lanzamiento rechazado",
                ));
            }
            let mut primary = HANDLE::default();
            DuplicateTokenEx(
                shell_token.0,
                TOKEN_QUERY
                    | TOKEN_DUPLICATE
                    | TOKEN_ASSIGN_PRIMARY
                    | TOKEN_ADJUST_DEFAULT
                    | TOKEN_ADJUST_SESSIONID,
                None,
                SecurityImpersonation,
                TokenPrimary,
                &mut primary,
            )
            .map_err(win)?;
            let primary = Handle(primary);
            let (input, input_child) = pipe(true)?;
            let (output, output_child) = pipe(false)?;
            let (error, error_child) = pipe(false)?;
            let stdin = ChildStdin::from_std(std::process::ChildStdin::from(input))?;
            let stdout = ChildStdout::from_std(std::process::ChildStdout::from(output))?;
            let stderr = ChildStderr::from_std(std::process::ChildStderr::from(error))?;
            let executable = executable(cmd.get_program())?;
            let app = wide(&executable);
            let mut line = quote(executable.as_os_str());
            for arg in cmd.get_args() {
                line.push(32);
                line.extend(quote(arg));
            }
            line.push(0);
            if line.len() > 32767 {
                return Err(io::Error::other("Línea de comando demasiado larga"));
            }
            let current_dir = std::env::current_dir()?;
            let cwd = wide(cmd.get_current_dir().unwrap_or(&current_dir));
            let mut environment: std::collections::BTreeMap<OsString, OsString> =
                std::env::vars_os().collect();
            for (name, value) in cmd.get_envs() {
                environment.retain(|k, _| {
                    !k.to_string_lossy()
                        .eq_ignore_ascii_case(&name.to_string_lossy())
                });
                if let Some(v) = value {
                    environment.insert(name.into(), v.into());
                }
            }
            let mut environment_block = Vec::new();
            for (name, value) in environment {
                environment_block.extend(name.encode_wide());
                environment_block.push(61);
                environment_block.extend(value.encode_wide());
                environment_block.push(0);
            }
            environment_block.push(0);
            let startup = STARTUPINFOW {
                cb: std::mem::size_of::<STARTUPINFOW>() as u32,
                dwFlags: STARTF_USESTDHANDLES,
                hStdInput: input_child.0,
                hStdOutput: output_child.0,
                hStdError: error_child.0,
                ..Default::default()
            };
            let mut info = PROCESS_INFORMATION::default();
            CreateProcessWithTokenW(
                primary.0,
                CREATE_PROCESS_LOGON_FLAGS(0),
                PCWSTR(app.as_ptr()),
                Some(PWSTR(line.as_mut_ptr())),
                CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
                Some(environment_block.as_ptr().cast()),
                PCWSTR(cwd.as_ptr()),
                &startup,
                &mut info,
            )
            .map_err(win)?;
            let process = Process {
                handle: Handle(info.hProcess),
                pid: info.dwProcessId,
                done: false,
            };
            let _thread = Handle(info.hThread);
            Ok(Child {
                stdin: Some(stdin),
                stdout: Some(stdout),
                stderr: Some(stderr),
                inner: Inner::Shell(process),
            })
        }
    }
    #[test]
    fn quotes_spaces_quotes_and_trailing_backslashes() {
        let s = String::from_utf16(&quote(OsStr::new("a b\\\"c\\"))).unwrap();
        assert_eq!(s, "\"a b\\\\\\\"c\\\\\"");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn elevation_error_and_shell_failure_never_call_direct_spawn() {
        use std::cell::Cell;
        for elevation in [Ok(true), Err(io::Error::other("consulta fallida"))] {
            let called = Cell::new(false);
            assert!(spawn_with_policy(
                elevation,
                || {
                    called.set(true);
                    Err(io::Error::other("prohibido"))
                },
                || Err(io::Error::other("shell inaccesible"))
            )
            .is_err());
            assert!(!called.get());
        }
    }
    #[test]
    fn non_elevated_process_uses_direct_spawn() {
        let called = std::cell::Cell::new(false);
        let _ = spawn_with_policy(
            Ok(false),
            || {
                called.set(true);
                Err(io::Error::other("fixture"))
            },
            || panic!("shell innecesario"),
        );
        assert!(called.get());
    }
    #[tokio::test]
    #[cfg(windows)]
    async fn child_pipes_status_timeout_and_shell_token() {
        // Sólo ejecuta PowerShell de System32; nunca binarios instalados del usuario.
        let program =
            super::super::runtime::system_executable("WindowsPowerShell/v1.0/powershell.exe")
                .unwrap();
        let mut command = super::super::runtime::command(&program);
        command.args(["-NoProfile", "-NonInteractive", "-Command", "$s=[Console]::ReadLine(); [Console]::Out.WriteLine($s); [Console]::Error.WriteLine('stderr'); $p=([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator); [Console]::Out.WriteLine($p); exit 7"])
            .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
        let mut child = spawn(&mut command).unwrap();
        use tokio::io::AsyncWriteExt;
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(b"pipe-ok\n")
            .await
            .unwrap();
        let output =
            tokio::time::timeout(std::time::Duration::from_secs(10), child.wait_with_output())
                .await
                .unwrap()
                .unwrap();
        assert_eq!(output.status.code(), Some(7));
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("pipe-ok"), "{stdout}");
        assert!(stdout.contains("False"), "{stdout}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("stderr"));
        let mut command = super::super::runtime::command(program);
        command.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Start-Sleep -Seconds 30",
        ]);
        let mut child = spawn(&mut command).unwrap();
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), child.wait())
                .await
                .is_err()
        );
        child.kill().await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), child.wait())
            .await
            .unwrap()
            .unwrap();
    }
}
