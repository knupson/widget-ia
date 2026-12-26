//! Los ejecutables del usuario nunca heredan el token elevado del widget.
use std::{io, process::ExitStatus};
use tokio::process::{ChildStderr, ChildStdin, ChildStdout, Command};

#[cfg(any(windows, test))]
fn shell_environment(
    shell: impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
    explicit: impl IntoIterator<Item = (std::ffi::OsString, Option<std::ffi::OsString>)>,
) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    let mut values = std::collections::BTreeMap::new();
    for (name, value) in shell {
        values.insert(name.to_string_lossy().to_uppercase(), (name, value));
    }
    for (name, value) in explicit {
        let key = name.to_string_lossy().to_uppercase();
        if let Some(value) = value {
            values.insert(key, (name, value));
        } else {
            values.remove(&key);
        }
    }
    values.into_values().collect()
}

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
            ffi::{OsStrExt, OsStringExt},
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
            System::{Environment::*, JobObjects::*, Pipes::*, Threading::*},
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
        job: Handle,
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
            unsafe {
                TerminateJobObject(self.job.0, 1).map_err(win)?;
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
    fn create_job() -> io::Result<Handle> {
        unsafe {
            let job = Handle(CreateJobObjectW(None, None).map_err(win)?);
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of_val(&limits) as u32,
            )
            .map_err(win)?;
            Ok(job)
        }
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
            static SPAWN_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
            let spawn_guard = SPAWN_LOCK
                .lock()
                .map_err(|_| io::Error::other("Mutex de spawn envenenado"))?;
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
            struct Environment(*mut std::ffi::c_void);
            impl Drop for Environment {
                fn drop(&mut self) {
                    unsafe {
                        let _ = DestroyEnvironmentBlock(self.0);
                    }
                }
            }
            let mut block = std::ptr::null_mut();
            CreateEnvironmentBlock(&mut block, Some(primary.0), false).map_err(win)?;
            let block = Environment(block);
            let mut environment: std::collections::BTreeMap<OsString, OsString> =
                std::collections::BTreeMap::new();
            let mut cursor = block.0.cast::<u16>();
            while *cursor != 0 {
                let mut len = 0;
                while *cursor.add(len) != 0 {
                    len += 1;
                }
                let entry = std::slice::from_raw_parts(cursor, len);
                if let Some(eq) = entry
                    .iter()
                    .enumerate()
                    .skip(1)
                    .find(|(_, c)| **c == 61)
                    .map(|(i, _)| i)
                {
                    environment.insert(
                        OsString::from_wide(&entry[..eq]),
                        OsString::from_wide(&entry[eq + 1..]),
                    );
                }
                cursor = cursor.add(len + 1);
            }
            let environment = shell_environment(
                environment,
                cmd.get_envs()
                    .map(|(k, v)| (k.to_owned(), v.map(|v| v.to_owned()))),
            );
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
            let job = create_job()?;
            let mut info = PROCESS_INFORMATION::default();
            CreateProcessWithTokenW(
                primary.0,
                CREATE_PROCESS_LOGON_FLAGS(0),
                PCWSTR(app.as_ptr()),
                Some(PWSTR(line.as_mut_ptr())),
                CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT | CREATE_SUSPENDED,
                Some(environment_block.as_ptr().cast()),
                PCWSTR(cwd.as_ptr()),
                &startup,
                &mut info,
            )
            .map_err(win)?;
            drop(input_child);
            drop(output_child);
            drop(error_child);
            drop(spawn_guard);
            let handle = Handle(info.hProcess);
            let thread = Handle(info.hThread);
            if let Err(e) = AssignProcessToJobObject(job.0, handle.0) {
                let _ = TerminateProcess(handle.0, 1);
                return Err(win(e));
            }
            if ResumeThread(thread.0) == u32::MAX {
                return Err(io::Error::last_os_error());
            }
            let process = Process {
                handle,
                job,
                pid: info.dwProcessId,
                done: false,
            };

            Ok(Child {
                stdin: Some(stdin),
                stdout: Some(stdout),
                stderr: Some(stderr),
                inner: Inner::Shell(process),
            })
        }
    }
    #[test]
    fn job_kills_the_tree_on_close_and_parent_pipes_are_not_inheritable() {
        unsafe {
            let job = create_job().unwrap();
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            QueryInformationJobObject(
                Some(job.0),
                JobObjectExtendedLimitInformation,
                (&mut limits as *mut JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of_val(&limits) as u32,
                None,
            )
            .unwrap();
            assert_eq!(
                limits.BasicLimitInformation.LimitFlags,
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            );
            use std::os::windows::io::AsRawHandle;
            let (parent, child) = pipe(false).unwrap();
            let mut flags = 0;
            GetHandleInformation(HANDLE(parent.as_raw_handle()), &mut flags).unwrap();
            assert_eq!(flags & HANDLE_FLAG_INHERIT.0, 0);
            GetHandleInformation(child.0, &mut flags).unwrap();
            assert_ne!(flags & HANDLE_FLAG_INHERIT.0, 0);
            drop(child);
            let mut file = std::fs::File::from(parent);
            use std::io::Read;
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes).unwrap();
            assert!(bytes.is_empty());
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
    fn shell_environment_contains_only_shell_values_and_explicit_overrides() {
        let shell = vec![
            ("Path".into(), "shell-path".into()),
            ("TEMP".into(), "shell-temp".into()),
            ("remove".into(), "old".into()),
        ];
        let explicit = vec![
            ("path".into(), Some("explicit-path".into())),
            ("REMOVE".into(), None),
            ("fixture".into(), Some("value".into())),
        ];
        let result = shell_environment(shell, explicit);
        assert_eq!(
            result,
            vec![
                ("fixture".into(), "value".into()),
                ("path".into(), "explicit-path".into()),
                ("TEMP".into(), "shell-temp".into())
            ]
        );
    }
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
    async fn direct_child_pipes_status_and_timeout_with_injected_non_elevated_policy() {
        // Sólo ejecuta PowerShell de System32; nunca binarios instalados del usuario.
        let program =
            super::super::runtime::system_executable("WindowsPowerShell/v1.0/powershell.exe")
                .unwrap();
        let mut command = super::super::runtime::command(&program);
        command.args(["-NoProfile", "-NonInteractive", "-Command", "$s=[Console]::ReadLine(); [Console]::Out.WriteLine($s); [Console]::Error.WriteLine('stderr'); $p=([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator); [Console]::Out.WriteLine($p); exit 7"])
            .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
        let command = std::cell::RefCell::new(&mut command);
        let mut child = spawn_with_policy(
            Ok(false),
            || command.borrow_mut().spawn().map(Child::from),
            || panic!("Política no elevada inyectada"),
        )
        .unwrap();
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
        assert!(
            stdout.contains("True") || stdout.contains("False"),
            "{stdout}"
        );
        assert!(String::from_utf8_lossy(&output.stderr).contains("stderr"));
        let mut command = super::super::runtime::command(program);
        command.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Start-Sleep -Seconds 30",
        ]);
        let command = std::cell::RefCell::new(&mut command);
        let mut child = spawn_with_policy(
            Ok(false),
            || command.borrow_mut().spawn().map(Child::from),
            || panic!("Política no elevada inyectada"),
        )
        .unwrap();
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
