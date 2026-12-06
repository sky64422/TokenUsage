//! ConPTY quota transport adapted from CodeNotch (MIT); see third-party/codenotch.
use std::path::{Path, PathBuf};
use std::time::Duration;

#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;
#[cfg(windows)]
const DISABLE_AUTO_UPDATE: &str = "AGY_CLI_DISABLE_AUTO_UPDATE";

#[cfg(windows)]
fn quota_environment(entries: impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>) -> Vec<u16> {
    let mut entries: Vec<_> = entries
        .into_iter()
        .filter(|(k, _)| !k.to_string_lossy().eq_ignore_ascii_case(DISABLE_AUTO_UPDATE))
        .collect();
    // AGY requires the literal "true", not "1".
    entries.push((DISABLE_AUTO_UPDATE.into(), "true".into()));
    entries.sort_by_cached_key(|(k, _)| k.to_string_lossy().to_uppercase());
    let mut block = Vec::new();
    for (k, v) in entries {
        block.extend(k.encode_wide());
        block.push(b'=' as u16);
        block.extend(v.encode_wide());
        block.push(0);
    }
    block.push(0);
    block
}

/// Discover installed official Antigravity CLI (`agy.exe`).
pub fn find_agy() -> Option<PathBuf> {
    let local = dirs::data_local_dir().map(|d| d.join("agy/bin"));
    let path_dirs = std::env::var_os("PATH")
        .map(|v| std::env::split_paths(&v).filter(|p| p.is_absolute()).collect::<Vec<_>>())
        .unwrap_or_default();
    local.into_iter().chain(path_dirs).map(|d| d.join("agy.exe")).find(|p| p.is_file())
}

/// Strips ANSI escape sequences (CSI, OSC, 2-char Fe) and normalizes line endings.
pub(super) fn sanitize_terminal_output(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => match chars.peek() {
                Some(&'[') => {
                    chars.next();
                    for n in chars.by_ref() {
                        if ('\x40'..='\x7e').contains(&n) { break; }
                    }
                }
                Some(&']') => {
                    chars.next();
                    while let Some(n) = chars.next() {
                        if n == '\x07' || (n == '\x1b' && chars.peek() == Some(&'\\') && chars.next().is_some()) {
                            break;
                        }
                    }
                }
                Some(&n) if ('\x40'..='\x5f').contains(&n) => { chars.next(); }
                _ => {}
            },
            '\r' if chars.peek() == Some(&'\n') => {}
            '\r' => out.push('\n'),
            _ => out.push(c),
        }
    }
    out
}

fn quote_arg(arg: &str) -> String {
    if arg.is_empty() { return "\"\"".into(); }
    if !arg.contains([' ', '\t', '\n', '\x0b', '"']) { return arg.into(); }
    let mut res = String::with_capacity(arg.len() + 2);
    res.push('"');
    let mut bs = 0;
    for c in arg.chars() {
        if c == '\\' {
            bs += 1;
        } else {
            for _ in 0..(if c == '"' { bs * 2 + 1 } else { bs }) { res.push('\\'); }
            bs = 0;
            res.push(c);
        }
    }
    for _ in 0..bs * 2 { res.push('\\'); }
    res.push('"');
    res
}

/// Spawns a hidden process in a Windows ConPTY inside a JobObject, draining <=64 KB with timeout.
#[cfg(windows)]
pub(super) fn run_cmd_conpty(program: &Path, args: &[&str], cwd: Option<&Path>, timeout: Duration) -> Result<String, String> {
    use std::io::Read;
    use std::os::windows::io::FromRawHandle;
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
    use windows::Win32::System::Console::{ClosePseudoConsole, CreatePseudoConsole, COORD, HPCON};
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows::Win32::System::Pipes::CreatePipe;
    use windows::Win32::System::Threading::{
        CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess,
        InitializeProcThreadAttributeList, ResumeThread, TerminateProcess, UpdateProcThreadAttribute,
        WaitForSingleObject, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT,
        EXTENDED_STARTUPINFO_PRESENT, LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION,
        PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, STARTF_USESHOWWINDOW, STARTF_USESTDHANDLES,
        STARTUPINFOEXW,
    };

    if !program.is_file() {
        return Err(format!("Program not found: {}", program.display()));
    }
    struct HandleGuard(HANDLE);
    impl Drop for HandleGuard { fn drop(&mut self) { unsafe { let _ = CloseHandle(self.0); } } }
    struct PtyGuard(HPCON);
    impl Drop for PtyGuard { fn drop(&mut self) { unsafe { ClosePseudoConsole(self.0); } } }
    struct AttrGuard(LPPROC_THREAD_ATTRIBUTE_LIST);
    impl Drop for AttrGuard { fn drop(&mut self) { unsafe { DeleteProcThreadAttributeList(self.0); } } }

    let job = unsafe {
        let j = HandleGuard(CreateJobObjectW(None, PCWSTR::null()).map_err(|e| format!("Cannot create CLI process job: {e}"))?);
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(j.0, JobObjectExtendedLimitInformation, &limits as *const _ as *const _, std::mem::size_of_val(&limits) as u32)
            .map_err(|e| format!("Cannot configure CLI process job limits: {e}"))?;
        j
    };

    let (mut in_r, mut in_w, mut out_r, mut out_w) = (HANDLE::default(), HANDLE::default(), HANDLE::default(), HANDLE::default());
    unsafe {
        CreatePipe(&mut in_r, &mut in_w, None, 0).map_err(|e| format!("CreatePipe(in) failed: {e}"))?;
        if let Err(e) = CreatePipe(&mut out_r, &mut out_w, None, 0) {
            let _ = CloseHandle(in_r);
            let _ = CloseHandle(in_w);
            return Err(format!("CreatePipe(out) failed: {e}"));
        }
    }
    let hpc_res = unsafe { CreatePseudoConsole(COORD { X: 160, Y: 60 }, in_r, out_w, 0) };
    unsafe { let _ = CloseHandle(in_r); let _ = CloseHandle(out_w); }
    let hpc = match hpc_res {
        Ok(h) => h,
        Err(e) => {
            unsafe { let _ = CloseHandle(in_w); let _ = CloseHandle(out_r); }
            return Err(format!("CreatePseudoConsole failed: {e}"));
        }
    };
    let _in_guard = HandleGuard(in_w);
    let pty = PtyGuard(hpc);

    let mut file = unsafe { std::fs::File::from_raw_handle(out_r.0 as _) };
    let reader = std::thread::spawn(move || {
        let (mut buf, mut chunk) = (Vec::new(), [0u8; 4096]);
        while let Ok(n) = file.read(&mut chunk) {
            if n == 0 { break; }
            let keep = n.min(65537usize.saturating_sub(buf.len()));
            buf.extend_from_slice(&chunk[..keep]);
        }
        buf
    });

    let mut attr_size = 0usize;
    let _ = unsafe { InitializeProcThreadAttributeList(None, 1, None, &mut attr_size) };
    let mut attr_buf = vec![0usize; attr_size.div_ceil(std::mem::size_of::<usize>())];
    let attr_list = LPPROC_THREAD_ATTRIBUTE_LIST(attr_buf.as_mut_ptr() as *mut _);
    let _attr_guard = unsafe {
        InitializeProcThreadAttributeList(Some(attr_list), 1, None, &mut attr_size)
            .map_err(|e| format!("InitializeProcThreadAttributeList failed: {e}"))?;
        AttrGuard(attr_list)
    };
    unsafe {
        UpdateProcThreadAttribute(attr_list, 0, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize, Some(hpc.0 as *const _), std::mem::size_of::<HPCON>(), None, None)
            .map_err(|e| format!("UpdateProcThreadAttribute failed: {e}"))?;
    }

    let mut cmd_str = quote_arg(program.to_str().unwrap_or_default());
    for a in args { cmd_str.push(' '); cmd_str.push_str(&quote_arg(a)); }
    let program_u16: Vec<u16> = program.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut cmd_u16: Vec<u16> = cmd_str.encode_utf16().chain(Some(0)).collect();
    let cwd_u16: Option<Vec<u16>> = cwd.map(|p| p.as_os_str().encode_wide().chain(Some(0)).collect());
    let env_u16 = quota_environment(std::env::vars_os());

    let mut si = STARTUPINFOEXW::default();
    si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
    si.StartupInfo.dwFlags = STARTF_USESTDHANDLES | STARTF_USESHOWWINDOW;
    si.StartupInfo.wShowWindow = 0;
    si.lpAttributeList = attr_list;

    let mut pi = PROCESS_INFORMATION::default();
    unsafe {
        CreateProcessW(
            PCWSTR(program_u16.as_ptr()),
            Some(PWSTR(cmd_u16.as_mut_ptr())),
            None, None, false,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT,
            Some(env_u16.as_ptr() as *const _),
            cwd_u16.as_ref().map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr())),
            &si.StartupInfo,
            &mut pi,
        ).map_err(|e| format!("CreateProcessW failed: {e}"))?;
    }
    if unsafe { AssignProcessToJobObject(job.0, pi.hProcess).is_err() } {
        unsafe { let _ = TerminateProcess(pi.hProcess, 1); let _ = CloseHandle(pi.hThread); let _ = CloseHandle(pi.hProcess); }
        return Err("Cannot attach CLI process to job object".into());
    }
    let resumed = unsafe { let r = ResumeThread(pi.hThread); let _ = CloseHandle(pi.hThread); r != u32::MAX };
    let _proc_guard = HandleGuard(pi.hProcess);
    if !resumed { drop(job); return Err("Cannot resume CLI process".into()); }

    let (started, mut exit_code, mut timed_out) = (std::time::Instant::now(), 0u32, false);
    loop {
        if unsafe { WaitForSingleObject(pi.hProcess, 100) } == WAIT_OBJECT_0 {
            let _ = unsafe { GetExitCodeProcess(pi.hProcess, &mut exit_code) };
            break;
        }
        if started.elapsed() >= timeout {
            timed_out = true;
            unsafe { let _ = TerminateJobObject(job.0, 1); }
            break;
        }
    }
    drop(job);
    drop(pty);
    let raw = reader.join().map_err(|_| "CLI output reader thread panicked")?;
    if timed_out { return Err("Antigravity CLI quota request timed out".into()); }
    if exit_code != 0 { return Err(format!("Antigravity CLI failed with exit code {exit_code}")); }
    if raw.len() > 65536 { return Err("CLI quota output is too large".into()); }
    Ok(sanitize_terminal_output(&String::from_utf8_lossy(&raw)))
}

#[cfg(not(windows))]
pub(super) fn run_cmd_conpty(_: &Path, _: &[&str], _: Option<&Path>, _: Duration) -> Result<String, String> {
    Err("Antigravity CLI runner requires Windows".into())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    #[test]
    fn quota_environment_overrides_case_insensitively() {
        let block = quota_environment([("Path".into(), "C:\\도구".into()), ("agy_cli_disable_auto_update".into(), "false".into()), ("EMPTY".into(), "".into())]);
        assert_eq!(String::from_utf16(&block).unwrap(), format!("{DISABLE_AUTO_UPDATE}=true\0EMPTY=\0Path=C:\\도구\0\0"));
        assert_eq!(String::from_utf16(&quota_environment([])).unwrap(), format!("{DISABLE_AUTO_UPDATE}=true\0\0"));
    }
}
