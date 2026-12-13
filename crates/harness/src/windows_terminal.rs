//! Windows ConPTY terminal sessions (milestone W6 of the port).
//!
//! A terminal session runs one worker command inside a pseudoconsole
//! (ConPTY) so the child sees a real console, assigned to a Job object so
//! stop, timeout, cancel and drop end the whole tree. The portable parts
//! here -- the session script builder and the state-file parser -- are pure
//! functions tested on every platform; only the ConPTY machinery is
//! Windows-only.
// The portable pieces are referenced only by the Windows session code and by
// the Linux test module, so a build without either would flag them dead.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::Path;

#[cfg(windows)]
pub use conpty::Session;

/// A cancel token that is already stopped, for a native test that observes
/// the cancel path without a session registry.
#[cfg(windows)]
pub fn stopped_cancellation() -> crate::subagents::Cancellation {
    crate::subagents::Cancellation::stopped_for_test()
}

/// Single-quote one value for a PowerShell script.
fn ps_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// The PowerShell script one terminal session runs: restore the saved
/// session state, run the command, then record the state that changed so
/// the next command in the session resumes from it.
///
/// ConPTY merges stdout and stderr into one console stream, so the session
/// captures one output stream; the exit code travels through `exit`.
pub fn session_script(
    cwd: Option<&str>,
    env: &BTreeMap<String, Option<String>>,
    command: &str,
    state_file: &Path,
) -> String {
    let mut script = String::from(
        "$ErrorActionPreference = 'Continue'\n\
         $entropyBaseline = @{}\n\
         foreach ($entropyKey in [Environment]::GetEnvironmentVariables().Keys) { $entropyBaseline[\"$entropyKey\"] = [Environment]::GetEnvironmentVariable(\"$entropyKey\") }\n",
    );
    if let Some(cwd) = cwd {
        script.push_str(&format!(
            "if (Test-Path -LiteralPath {} -PathType Container) {{ Set-Location -LiteralPath {} -ErrorAction SilentlyContinue }}\n",
            ps_quote(cwd),
            ps_quote(cwd)
        ));
    }
    for (name, value) in env {
        if let Some(value) = value {
            script.push_str(&format!(
                "[Environment]::SetEnvironmentVariable({}, {})\n",
                ps_quote(name),
                ps_quote(value)
            ));
        } else {
            script.push_str(&format!(
                "[Environment]::SetEnvironmentVariable({}, $null)\n",
                ps_quote(name)
            ));
        }
    }
    script.push_str(&format!(
        "$entropyCode = 0\n\
         try {{\n& {{ {command}\n}} | Out-Default\n\
         if ($null -ne $LASTEXITCODE) {{ $entropyCode = $LASTEXITCODE }}\n\
         }} finally {{\n\
         $entropyCurrent = [Environment]::GetEnvironmentVariables()\n\
         $entropyState = [ordered]@{{ cwd = (Get-Location).ProviderPath; env = [ordered]@{{}} }}\n\
         foreach ($entropyKey in $entropyCurrent.Keys) {{ $entropyValue = [Environment]::GetEnvironmentVariable(\"$entropyKey\"); if (-not $entropyBaseline.ContainsKey(\"$entropyKey\") -or \"$($entropyBaseline[\"$entropyKey\"])\" -ne \"$entropyValue\") {{ $entropyState.env[\"$entropyKey\"] = $entropyValue }} }}\n\
         foreach ($entropyKey in $entropyBaseline.Keys) {{ if (-not $entropyCurrent.ContainsKey(\"$entropyKey\")) {{ $entropyState.env[\"$entropyKey\"] = $null }} }}\n\
         [IO.File]::WriteAllText({}, ($entropyState | ConvertTo-Json -Depth 4 -Compress))\n\
         }}\n\
         exit $entropyCode\n",
        ps_quote(&state_file.to_string_lossy())
    ));
    script
}

/// Build the UTF-16 environment block for `CreateProcessW`: entries sorted
/// by name (case-insensitive, the order the Windows environment routines
/// expect), each `NAME=value` followed by one NUL, and a final empty entry
/// so the block ends with a double NUL. Entries whose name carries an
/// embedded NUL are dropped, because such a NUL would split the block and
/// corrupt every entry after it.
pub fn process_env_block(env: &[(String, String)]) -> Vec<u16> {
    let mut sorted: Vec<&(String, String)> = env
        .iter()
        .filter(|(name, _)| !name.contains('\0'))
        .collect();
    sorted.sort_by(|a, b| a.0.to_ascii_uppercase().cmp(&b.0.to_ascii_uppercase()));
    let mut block: Vec<u16> = Vec::new();
    for (name, value) in sorted {
        block.extend(name.encode_utf16());
        block.push('=' as u16);
        block.extend(value.encode_utf16());
        block.push(0);
    }
    block.push(0);
    block
}

/// The parsed state of one Windows terminal session: the fields the session
/// store keeps, plus the secret-shaped values found in the environment so
/// the caller can redact them from the output.
pub struct ParsedState {
    pub cwd: String,
    pub env: BTreeMap<String, Option<String>>,
    pub sensitive: Vec<String>,
}

/// Parse the session state file the script wrote. Returns `None` when the
/// file is not the expected JSON shape. Mirrors the Linux recorder's rules:
/// secret-named variables are dropped, values that could leak a secret are
/// dropped and recorded for redaction, and the cwd only survives when it is
/// inside the workspace or the home directory.
pub fn parse_session_state(
    data: &[u8],
    root: &Path,
    home: Option<&Path>,
    secrets: &[(&str, &str)],
) -> Option<ParsedState> {
    let parsed: serde_json::Value = serde_json::from_slice(data).ok()?;
    let cwd = parsed.get("cwd")?.as_str()?;
    let env = parsed.get("env")?;
    let mut sensitive: Vec<String> = secrets
        .iter()
        .map(|(_, value)| (*value).to_string())
        .filter(|value| !value.is_empty())
        .collect();
    let mut kept: BTreeMap<String, Option<String>> = BTreeMap::new();
    if let serde_json::Value::Object(entries) = env {
        for (name, value) in entries {
            let name = name.as_str();
            let value = match value {
                serde_json::Value::Null => None,
                serde_json::Value::String(value) => Some(value.as_str().to_owned()),
                _ => continue,
            };
            if !crate::terminal::env_name(name) || name.starts_with("__entropy_") {
                continue;
            }
            if crate::terminal::secret_name(name) || secrets.iter().any(|(key, _)| *key == name) {
                if let Some(value) = value.filter(|value| !value.is_empty()) {
                    sensitive.push(value);
                }
                continue;
            }
            if crate::sandbox::reserved_env(name)
                || matches!(
                    name,
                    "_" | "SHLVL" | "PWD" | "OLDPWD" | "CDPATH" | "PROMPT_COMMAND" | "IFS"
                )
            {
                continue;
            }
            if let Some(value) = &value {
                if value
                    .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                    .any(crate::terminal::secret_name)
                {
                    sensitive.push(value.clone());
                    continue;
                }
                if crate::traces::TraceStore::redact(value) != *value {
                    sensitive.push(value.clone());
                    continue;
                }
            }
            kept.insert(name.to_owned(), value);
        }
    }
    let cwd_ok = {
        let path = Path::new(cwd);
        !cwd.is_empty()
            && !path.components().any(|part| {
                matches!(
                    part,
                    std::path::Component::ParentDir | std::path::Component::CurDir
                )
            })
            && (path.starts_with(root) || home.is_some_and(|home| path.starts_with(home)))
            && sensitive
                .iter()
                .all(|secret| !cwd.contains(secret.as_str()))
            && crate::traces::TraceStore::redact(cwd) == cwd
    };
    Some(ParsedState {
        cwd: if cwd_ok {
            cwd.to_owned()
        } else {
            String::new()
        },
        env: kept,
        sensitive: {
            sensitive.sort_unstable_by_key(|value| std::cmp::Reverse(value.len()));
            sensitive
        },
    })
}

#[cfg(windows)]
mod conpty {
    use std::ffi::c_void;
    use std::io;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    };
    use std::time::{Duration, Instant};
    use windows_sys::Win32::{
        Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0},
        Storage::FileSystem::{ReadFile, WriteFile},
        System::{
            Console::{ClosePseudoConsole, CreatePseudoConsole, ResizePseudoConsole, COORD, HPCON},
            Pipes::CreatePipe,
            Threading::{
                CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess,
                InitializeProcThreadAttributeList, ResumeThread, TerminateProcess,
                UpdateProcThreadAttribute, WaitForSingleObject, CREATE_SUSPENDED,
                CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT, PROCESS_INFORMATION,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, STARTF_USESTDHANDLES, STARTUPINFOEXW,
            },
            IO::OVERLAPPED,
        },
    };

    /// Quote one argument for a Windows command line (the MSVC rules:
    /// quotes are escaped, runs of backslashes before a quote are doubled).
    fn quote_cli(arg: &str) -> String {
        if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
            return arg.to_string();
        }
        let mut out = String::from("\"");
        let mut backslashes = 0usize;
        for ch in arg.chars() {
            match ch {
                '\\' => backslashes += 1,
                '"' => {
                    out.push_str(&"\\".repeat(backslashes * 2 + 1));
                    out.push('"');
                    backslashes = 0;
                }
                _ => {
                    if backslashes > 0 {
                        out.push_str(&"\\".repeat(backslashes));
                        backslashes = 0;
                    }
                    out.push(ch);
                }
            }
        }
        out.push_str(&"\\".repeat(backslashes * 2));
        out.push('"');
        out
    }

    /// The console output a session retains before the reader stops
    /// collecting; a chatty child cannot grow the buffer without bound.
    const MAX_RETAINED_OUTPUT: usize = 16 * 1024 * 1024;

    // Available from Windows 11 24H2 / Server 2025. Resolve at runtime so
    // earlier ConPTY hosts can still load the controller.
    fn release_console(pc: HPCON) -> bool {
        use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
        unsafe {
            let module = GetModuleHandleA(c"kernel32.dll".as_ptr().cast());
            if module.is_null() {
                return false;
            }
            let Some(proc) = GetProcAddress(module, c"ReleasePseudoConsole".as_ptr().cast()) else {
                return false;
            };
            // The exported WINAPI function takes one HPCON and returns HRESULT.
            let release: unsafe extern "system" fn(HPCON) -> i32 = std::mem::transmute(proc);
            release(pc) == 0
        }
    }

    /// A ConPTY terminal session: one child attached to a pseudoconsole,
    /// confined to a Job object. Closing the session ends the pseudoconsole
    /// and the job, so the whole tree dies with it.
    pub struct Session {
        pc: HPCON,
        /// The input pipe end we write into; the pseudoconsole reads it.
        input: HANDLE,
        /// The output pipe end we read from; the pseudoconsole writes it.
        output: HANDLE,
        child: HANDLE,
        job: crate::windows_exec::Job,
        /// The console output the reader thread collected, once it finished.
        buffer: Arc<Mutex<Option<Vec<u8>>>>,
        done: Arc<AtomicBool>,
    }

    impl Session {
        pub fn spawn(
            program: &str,
            args: &[&str],
            cwd: &std::path::Path,
            env: &[(String, String)],
            cols: u16,
            rows: u16,
        ) -> io::Result<Self> {
            let job = crate::windows_exec::Job::create()?;
            let mut input_read: HANDLE = std::ptr::null_mut();
            let mut input_write: HANDLE = std::ptr::null_mut();
            let mut output_read: HANDLE = std::ptr::null_mut();
            let mut output_write: HANDLE = std::ptr::null_mut();
            let fail = |input_read: HANDLE,
                        input_write: HANDLE,
                        output_read: HANDLE,
                        output_write: HANDLE,
                        pc: HPCON| {
                unsafe {
                    if !input_read.is_null() {
                        CloseHandle(input_read);
                    }
                    if !input_write.is_null() {
                        CloseHandle(input_write);
                    }
                    if !output_read.is_null() {
                        CloseHandle(output_read);
                    }
                    if !output_write.is_null() {
                        CloseHandle(output_write);
                    }
                    if pc != 0 {
                        ClosePseudoConsole(pc);
                    }
                }
            };
            if unsafe { CreatePipe(&mut input_read, &mut input_write, std::ptr::null(), 0) } == 0 {
                return Err(io::Error::last_os_error());
            }
            if unsafe { CreatePipe(&mut output_read, &mut output_write, std::ptr::null(), 0) } == 0
            {
                fail(input_read, input_write, output_read, output_write, 0);
                return Err(io::Error::last_os_error());
            }
            let mut pc: HPCON = 0;
            let hr = unsafe {
                CreatePseudoConsole(
                    COORD {
                        X: cols as i16,
                        Y: rows as i16,
                    },
                    input_read,
                    output_write,
                    0,
                    &mut pc,
                )
            };
            if hr != 0 {
                fail(input_read, input_write, output_read, output_write, 0);
                return Err(io::Error::other(format!(
                    "CreatePseudoConsole: HRESULT {hr:#x}"
                )));
            }
            unsafe {
                CloseHandle(input_read);
                CloseHandle(output_write);
            }
            // The attribute list carries the pseudoconsole handle into the
            // child, so the child's console is the pseudoconsole.
            let mut list_size = 0usize;
            unsafe {
                InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut list_size)
            };
            if list_size == 0 {
                fail(
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    pc,
                );
                return Err(io::Error::other(
                    "InitializeProcThreadAttributeList returned no size",
                ));
            }
            let layout =
                std::alloc::Layout::from_size_align(list_size, std::mem::align_of::<usize>())
                    .map_err(|err| {
                        fail(
                            std::ptr::null_mut(),
                            std::ptr::null_mut(),
                            std::ptr::null_mut(),
                            std::ptr::null_mut(),
                            pc,
                        );
                        io::Error::new(io::ErrorKind::InvalidInput, err)
                    })?;
            let list = unsafe { std::alloc::alloc(layout) } as *mut c_void;
            if list.is_null() {
                std::alloc::handle_alloc_error(layout);
            }
            if unsafe { InitializeProcThreadAttributeList(list, 1, 0, &mut list_size) } == 0 {
                let err = io::Error::last_os_error();
                unsafe { std::alloc::dealloc(list.cast(), layout) };
                fail(
                    std::ptr::null_mut(),
                    input_write,
                    output_read,
                    std::ptr::null_mut(),
                    pc,
                );
                return Err(io::Error::other(format!(
                    "InitializeProcThreadAttributeList: {err}"
                )));
            }
            if unsafe {
                UpdateProcThreadAttribute(
                    list,
                    0,
                    PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                    pc as *const c_void,
                    std::mem::size_of::<HPCON>(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            } == 0
            {
                let err = io::Error::last_os_error();
                unsafe {
                    DeleteProcThreadAttributeList(list);
                    std::alloc::dealloc(list as *mut u8, layout);
                }
                fail(
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    pc,
                );
                return Err(err);
            }
            let mut command_line = String::new();
            command_line.push_str(&quote_cli(program));
            for arg in args {
                command_line.push(' ');
                command_line.push_str(&quote_cli(arg));
            }
            let wide = |text: &str| -> Vec<u16> {
                text.encode_utf16().chain(std::iter::once(0)).collect()
            };
            let mut command_wide = wide(&command_line);
            let cwd_wide = wide(&cwd.to_string_lossy());
            // The block is sorted and double-NUL terminated so the child's
            // environment routines read it exactly as the parent intended.
            let mut environment = env.to_vec();
            for key in crate::windows_exec::RUNTIME_KEYS.iter().copied() {
                if !environment
                    .iter()
                    .any(|(name, _)| name.eq_ignore_ascii_case(key))
                {
                    if let Ok(value) = std::env::var(key) {
                        environment.push((key.to_owned(), value));
                    }
                }
            }
            let env_wide = crate::windows_terminal::process_env_block(&environment);
            let mut info = STARTUPINFOEXW::default();
            info.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
            // Explicit null standard handles prevent Windows from copying
            // the controller's redirected streams over the ConPTY console.
            // bInheritHandles=false alone does not suppress this copy.
            info.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            info.lpAttributeList = list;
            let mut pi = PROCESS_INFORMATION::default();
            let created = unsafe {
                CreateProcessW(
                    std::ptr::null(),
                    command_wide.as_mut_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    // No broad handle inheritance: the child reaches the
                    // pseudoconsole through the attribute list, and no stdio
                    // handle is placed in its STARTUPINFO, so nothing here
                    // needs an inherited handle.
                    0,
                    // The environment block is UTF-16, so the flag is set;
                    // the child starts suspended and joins the job before
                    // its first instruction runs.
                    CREATE_SUSPENDED | EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                    env_wide.as_ptr() as *const c_void,
                    cwd_wide.as_ptr(),
                    &info.StartupInfo as *const windows_sys::Win32::System::Threading::STARTUPINFOW,
                    &mut pi,
                )
            };
            let create_error = (created == 0).then(io::Error::last_os_error);
            unsafe {
                DeleteProcThreadAttributeList(list);
                std::alloc::dealloc(list as *mut u8, layout);
            }
            if let Some(err) = create_error {
                fail(
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    output_read,
                    std::ptr::null_mut(),
                    pc,
                );
                unsafe {
                    CloseHandle(input_write);
                }
                return Err(err);
            }
            // The child starts suspended, joins the job before its first
            // instruction runs, so no descendant can escape the cleanup.
            if let Err(err) = job.assign(pi.hProcess) {
                unsafe {
                    TerminateProcess(pi.hProcess, 1);
                    WaitForSingleObject(pi.hProcess, u32::MAX);
                    CloseHandle(pi.hProcess);
                    CloseHandle(pi.hThread);
                }
                fail(
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    output_read,
                    std::ptr::null_mut(),
                    pc,
                );
                unsafe {
                    CloseHandle(input_write);
                }
                return Err(err);
            }
            // ResumeThread returns the previous suspend count; the child was
            // created with exactly one suspension, so any other value (or
            // 0xFFFFFFFF) means the resume failed and the child stays
            // frozen. Treat that as a spawn failure and tear the tree down.
            let resumed = unsafe { ResumeThread(pi.hThread) };
            unsafe {
                CloseHandle(pi.hThread);
            }
            if resumed != 1 {
                unsafe {
                    TerminateProcess(pi.hProcess, 1);
                    WaitForSingleObject(pi.hProcess, u32::MAX);
                    CloseHandle(pi.hProcess);
                }
                fail(
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    pc,
                );
                unsafe {
                    CloseHandle(input_write);
                }
                return Err(io::Error::other(format!(
                    "ResumeThread returned {resumed}, expected 1"
                )));
            }
            let buffer = Arc::new(Mutex::new(None));
            let done = Arc::new(AtomicBool::new(false));
            let (buffer2, done2) = (buffer.clone(), done.clone());
            // A raw handle value is not `Send`; the thread rebuilds it.
            let output_read = output_read as usize;
            std::thread::spawn(move || {
                let output_read = output_read as HANDLE;
                let mut data = Vec::new();
                let mut buf = [0u8; 4096];
                loop {
                    let mut read = 0u32;
                    let ok = unsafe {
                        ReadFile(
                            output_read,
                            buf.as_mut_ptr(),
                            buf.len() as u32,
                            &mut read,
                            std::ptr::null_mut::<OVERLAPPED>(),
                        )
                    };
                    if ok == 0 || read == 0 {
                        break;
                    }
                    // The retained output is bounded: past the cap the rest
                    // is dropped instead of growing without limit, so a
                    // chatty child cannot exhaust memory before the deadline.
                    let keep = read.min((MAX_RETAINED_OUTPUT - data.len()) as u32) as usize;
                    data.extend_from_slice(&buf[..keep]);
                }
                unsafe {
                    CloseHandle(output_read);
                }
                *buffer2.lock().unwrap_or_else(|error| error.into_inner()) = Some(data);
                done2.store(true, Ordering::Release);
            });
            Ok(Self {
                pc,
                input: input_write,
                output: std::ptr::null_mut(),
                child: pi.hProcess,
                job,
                buffer,
                done,
            })
        }

        /// Resize the pseudoconsole the child is attached to.
        pub fn resize(&self, cols: u16, rows: u16) -> io::Result<()> {
            let hr = unsafe {
                ResizePseudoConsole(
                    self.pc,
                    COORD {
                        X: cols as i16,
                        Y: rows as i16,
                    },
                )
            };
            if hr != 0 {
                return Err(io::Error::other(format!(
                    "ResizePseudoConsole: HRESULT {hr:#x}"
                )));
            }
            Ok(())
        }

        /// Write terminal input into the child's console input buffer.
        pub fn write_input(&self, data: &[u8]) -> io::Result<()> {
            let mut offset = 0usize;
            while offset < data.len() {
                let mut written = 0u32;
                let ok = unsafe {
                    WriteFile(
                        self.input,
                        data[offset..].as_ptr(),
                        (data.len() - offset) as u32,
                        &mut written,
                        std::ptr::null_mut::<OVERLAPPED>(),
                    )
                };
                if ok == 0 {
                    return Err(io::Error::last_os_error());
                }
                if written == 0 {
                    break;
                }
                offset += written as usize;
            }
            Ok(())
        }

        /// Wait for the session to end, watching the deadline, the stop and
        /// the cancel token. Ending the job ends the whole tree, exactly as
        /// the Unix process-group kill does on the same paths. The exit code
        /// is the child's; the second element is the merged console output.
        pub fn wait(
            &mut self,
            cancellation: Option<&crate::subagents::Cancellation>,
            deadline: Option<Instant>,
        ) -> io::Result<(u32, Vec<u8>, Option<&'static str>)> {
            let mut output: Option<Vec<u8>> = None;
            let mut reason: Option<&'static str> = None;
            let mut killed = false;
            let mut released = false;
            let result = loop {
                if output.is_none() && self.done.load(Ordering::Acquire) {
                    let mut buffer = self
                        .buffer
                        .lock()
                        .unwrap_or_else(|error| error.into_inner());
                    output = Some(buffer.take().unwrap_or_default());
                }
                let exited = unsafe { WaitForSingleObject(self.child, 0) } == WAIT_OBJECT_0;
                // A released console drains its final frame and signals EOF
                // when the last client disconnects. End leftover descendants
                // before waiting for EOF, as on the legacy close path.
                if exited && !released && self.pc != 0 && !self.done.load(Ordering::Acquire) {
                    released = release_console(self.pc);
                    if released {
                        if !killed {
                            self.job.terminate(1);
                            killed = true;
                        }
                    } else {
                        unsafe { ClosePseudoConsole(self.pc) };
                        self.pc = 0;
                    }
                }
                if output.is_some() && exited {
                    let mut code = 0u32;
                    // A failed reap is an error, not a silent zero exit.
                    if unsafe { GetExitCodeProcess(self.child, &mut code) } == 0 {
                        return Err(io::Error::last_os_error());
                    }
                    break (code, output.take().unwrap_or_default(), reason);
                }
                if !killed {
                    if let Some(deadline) = deadline {
                        if Instant::now() >= deadline {
                            // The wall-clock limit reports the same exit code
                            // the coreutils `timeout` wrapper produces.
                            self.job.terminate(crate::windows_exec::TIMEOUT_EXIT_CODE);
                            killed = true;
                        }
                    }
                }
                if !killed {
                    if let Some(message) = cancellation.and_then(|token| token.reason()) {
                        reason = Some(message);
                        self.job.terminate(1);
                        killed = true;
                    }
                }
                std::thread::sleep(Duration::from_millis(25));
            };
            self.close();
            Ok(result)
        }

        fn close(&mut self) {
            if !self.child.is_null() {
                unsafe {
                    CloseHandle(self.child);
                }
                self.child = std::ptr::null_mut();
            }
            if self.pc != 0 {
                unsafe {
                    ClosePseudoConsole(self.pc);
                }
                self.pc = 0;
            }
            if !self.input.is_null() {
                unsafe {
                    CloseHandle(self.input);
                }
                self.input = std::ptr::null_mut();
            }
            if !self.output.is_null() {
                unsafe {
                    CloseHandle(self.output);
                }
                self.output = std::ptr::null_mut();
            }
        }
    }

    impl Drop for Session {
        fn drop(&mut self) {
            self.close();
            // The job closes here: every process still in it dies with the
            // session, so a dropped session never leaves a tree behind.
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn command_line_quoting_follows_the_msvc_rules() {
            assert_eq!(quote_cli("plain"), "plain");
            assert_eq!(quote_cli("two words"), "\"two words\"");
            assert_eq!(quote_cli("say \"hi\""), "\"say \\\"hi\\\"\"");
            assert_eq!(quote_cli("trail\\"), "\"trail\\\\\"");
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod session_tests {
    use super::*;

    #[test]
    fn script_restores_state_runs_the_command_and_records_state() {
        let root = Path::new("/workspace/project");
        let state_file = root.join("state.json");
        let mut env = BTreeMap::new();
        env.insert("FOO".to_string(), Some("bar".to_string()));
        env.insert("GONE".to_string(), None);
        let script = session_script(Some("/workspace/project"), &env, "git status", &state_file);
        assert!(script.contains("Set-Location -LiteralPath '/workspace/project'"));
        assert!(script.contains("[Environment]::SetEnvironmentVariable('FOO', 'bar')"));
        assert!(script.contains("[Environment]::SetEnvironmentVariable('GONE', $null)"));
        assert!(script.contains("& { git status\n} | Out-Default"));
        assert!(script.contains("exit $entropyCode"));
        assert!(script.contains(&state_file.to_string_lossy().replace('\'', "")));
        // ConPTY merges the streams; the session never splits stderr.
        assert!(!script.contains("2>"));
    }

    #[test]
    fn script_quotes_single_quotes_in_paths_and_names() {
        let mut env = BTreeMap::new();
        env.insert("A'B".to_string(), Some("it's".to_string()));
        let script = session_script(None, &env, "echo hi", Path::new("/tmp/s' t.json"));
        assert!(script.contains("'A''B'"));
        assert!(script.contains("'it''s'"));
        assert!(script.contains("/tmp/s'' t.json"));
        assert!(!script.contains("Set-Location"));
    }

    #[test]
    fn state_parse_keeps_session_env_and_flags_secrets() {
        let root = Path::new("/workspace/project");
        let data = br#"{"cwd":"/workspace/project/sub","env":{"FOO":"bar","API_TOKEN":"tok123","MY_SECRET":"shh-secret","PATH-ish":"x","__entropy_x":"y"}}"#;
        let parsed = parse_session_state(data, root, None, &[("OTHER", "tok123")]).unwrap();
        assert_eq!(parsed.cwd, "/workspace/project/sub");
        assert_eq!(parsed.env.get("FOO").unwrap().as_deref(), Some("bar"));
        assert!(!parsed.env.contains_key("API_TOKEN"));
        assert!(!parsed.env.contains_key("MY_SECRET"));
        assert!(!parsed.env.contains_key("__entropy_x"));
        assert!(parsed.sensitive.contains(&"tok123".to_string()));
        assert!(parsed.sensitive.contains(&"shh-secret".to_string()));
    }

    #[test]
    fn state_parse_refuses_unsafe_cwd_and_malformed_files() {
        let root = Path::new("/workspace/project");
        let outside = br#"{"cwd":"/etc","env":{}}"#;
        let parsed = parse_session_state(outside, root, None, &[]).unwrap();
        assert_eq!(parsed.cwd, "");
        assert!(parse_session_state(b"not json", root, None, &[]).is_none());
        assert!(parse_session_state(br#"{"env":{}}"#, root, None, &[]).is_none());
    }

    #[test]
    fn env_block_sorts_entries_and_terminates_with_a_double_nul() {
        // The CreateProcessW environment block must be sorted by name, hold
        // one NUL after each NAME=value, end with an empty entry, and never
        // carry an embedded NUL inside a name.
        let env = vec![
            ("ZED".to_string(), "1".to_string()),
            ("alpha".to_string(), "héllo".to_string()),
            ("Beta".to_string(), "2".to_string()),
            ("BAD\0NAME".to_string(), "dropped".to_string()),
        ];
        let block = crate::windows_terminal::process_env_block(&env);
        assert!(
            block.ends_with(&[0u16, 0]),
            "the block ends with the required empty entry"
        );
        let mut segments: Vec<Vec<u16>> = Vec::new();
        let mut current: Vec<u16> = Vec::new();
        for &unit in &block {
            if unit == 0 {
                if !current.is_empty() {
                    segments.push(std::mem::take(&mut current));
                }
            } else {
                current.push(unit);
            }
        }
        let entries: Vec<String> = segments
            .iter()
            .map(|seg| String::from_utf16(seg).expect("each entry is valid UTF-16"))
            .collect();
        assert_eq!(
            entries.len(),
            3,
            "the embedded-NUL name was dropped: {entries:?}"
        );
        assert_eq!(
            entries[0], "alpha=héllo",
            "case-insensitive sort, Unicode survives"
        );
        assert_eq!(entries[1], "Beta=2");
        assert_eq!(entries[2], "ZED=1");
    }

    #[test]
    fn state_parse_drops_values_that_look_like_secrets() {
        let root = Path::new("/workspace/project");
        let data = br#"{"cwd":"/workspace/project","env":{"A":"sk-proj-abc123","B":"plain"}}"#;
        let parsed = parse_session_state(data, root, None, &[]).unwrap();
        assert!(!parsed.env.contains_key("A"));
        assert!(parsed.sensitive.contains(&"sk-proj-abc123".to_string()));
        assert_eq!(parsed.env.get("B").unwrap().as_deref(), Some("plain"));
    }
}
