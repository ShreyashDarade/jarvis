//! Runs a program (Python or PowerShell the model wrote) as a low-integrity process inside a
//! Job Object. Low integrity cannot write to the owner's normal folders; the job caps memory and
//! process count, kills the whole tree on timeout and blocks clipboard/desktop/system changes.
//! Network is NOT blocked. The only writable place is `workdir()` under LocalLow.
use anyhow::{anyhow, bail, Result};
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::Instant;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Security::Authorization::ConvertStringSidToSidW;
use windows::Win32::Security::*;
use windows::Win32::Storage::FileSystem::ReadFile;
use windows::Win32::System::JobObjects::*;
use windows::Win32::System::Pipes::CreatePipe;
use windows::Win32::System::Threading::*;

const CAP: usize = 64 * 1024;

pub struct Output { pub code: i32, pub stdout: String, pub stderr: String, pub timed_out: bool, pub ms: u64 }

/// A fresh working folder for one run: %USERPROFILE%\AppData\LocalLow\Jarvis\sandbox\<id> (low integrity may write there). Created empty.
pub fn workdir(id: &str) -> Result<PathBuf> {
    let id: String = id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    if id.is_empty() { bail!("empty sandbox id"); }
    let home = std::env::var_os("USERPROFILE").ok_or_else(|| anyhow!("USERPROFILE is not set"))?;
    let dir = PathBuf::from(home).join(r"AppData\LocalLow\Jarvis\sandbox").join(id);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// python.exe if one is installed (first on PATH, skipping the Microsoft Store stub in WindowsApps).
pub fn find_python() -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|d| !d.to_string_lossy().to_lowercase().contains("windowsapps"))
        .map(|d| d.join("python.exe"))
        .find(|p| p.is_file())
}

fn wide(s: &std::ffi::OsStr) -> Vec<u16> { s.encode_wide().chain(Some(0)).collect() }

fn quote(a: &str) -> String {
    if !a.is_empty() && !a.contains([' ', '\t', '"']) { return a.to_string(); }
    let (mut out, mut bs) = (String::from("\""), 0);
    for c in a.chars() {
        match c {
            '\\' => bs += 1,
            '"' => { out.push_str(&"\\".repeat(bs * 2 + 1)); out.push('"'); bs = 0; }
            _ => { out.push_str(&"\\".repeat(bs)); out.push(c); bs = 0; }
        }
    }
    out.push_str(&"\\".repeat(bs * 2));
    out.push('"');
    out
}

/// Closes a handle when dropped, so every early return cleans up.
struct H(HANDLE);
impl Drop for H { fn drop(&mut self) { if !self.0.is_invalid() { unsafe { let _ = CloseHandle(self.0); } } } }

/// Anonymous pipe; returns (read, write). Only the end the child uses stays inheritable.
fn pipe(child_reads: bool) -> Result<(H, H)> {
    let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: std::ptr::null_mut(), bInheritHandle: true.into() };
    let (mut r, mut w) = (HANDLE::default(), HANDLE::default());
    unsafe {
        CreatePipe(&mut r, &mut w, Some(&sa), 0)?;
        let (r, w) = (H(r), H(w));
        SetHandleInformation(if child_reads { w.0 } else { r.0 }, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0))?;
        Ok((r, w))
    }
}

/// Reads a pipe to the end on a helper thread; keeps the first 64 KB and drains the rest.
fn drain(h: H) -> std::thread::JoinHandle<String> {
    let raw = h.0 .0 as isize;
    std::mem::forget(h); // ownership moves into the thread
    std::thread::spawn(move || {
        let h = H(HANDLE(raw as *mut c_void));
        let (mut buf, mut chunk) = (Vec::new(), [0u8; 8192]);
        loop {
            let mut n = 0u32;
            if unsafe { ReadFile(h.0, Some(&mut chunk), Some(&mut n), None) }.is_err() || n == 0 { break; }
            if buf.len() < CAP { buf.extend_from_slice(&chunk[..(n as usize).min(CAP - buf.len())]); }
        }
        String::from_utf8_lossy(&buf).into_owned()
    })
}

/// A primary copy of this process's token lowered to Low integrity (S-1-16-4096).
fn low_token() -> Result<H> {
    unsafe {
        let mut cur = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_DUPLICATE | TOKEN_QUERY, &mut cur)?;
        let cur = H(cur);
        let mut tok = HANDLE::default();
        DuplicateTokenEx(cur.0, TOKEN_ALL_ACCESS, None, SecurityImpersonation, TokenPrimary, &mut tok)?;
        let tok = H(tok);
        let mut sid = PSID::default();
        ConvertStringSidToSidW(PCWSTR(wide("S-1-16-4096".as_ref()).as_ptr()), &mut sid)?;
        let tml = TOKEN_MANDATORY_LABEL { Label: SID_AND_ATTRIBUTES { Sid: sid, Attributes: 0x20 /* SE_GROUP_INTEGRITY */ } };
        let r = SetTokenInformation(tok.0, TokenIntegrityLevel, &tml as *const _ as *const c_void, (std::mem::size_of::<TOKEN_MANDATORY_LABEL>() + GetLengthSid(sid) as usize) as u32);
        let _ = LocalFree(Some(HLOCAL(sid.0)));
        r?;
        Ok(tok)
    }
}

/// Environment block (UTF-16) with TEMP and TMP pointed at the work folder.
fn env_block(dir: &Path) -> Vec<u16> {
    let mut vars: Vec<(String, String)> = std::env::vars().filter(|(k, _)| !k.eq_ignore_ascii_case("TEMP") && !k.eq_ignore_ascii_case("TMP")).collect();
    for k in ["TEMP", "TMP"] { vars.push((k.into(), dir.to_string_lossy().into_owned())); }
    vars.sort_by_key(|(k, _)| k.to_uppercase());
    let mut b: Vec<u16> = vars.iter().flat_map(|(k, v)| format!("{k}={v}\0").encode_utf16().collect::<Vec<_>>()).collect();
    b.push(0);
    b
}

fn make_job(mem_mb: u64) -> Result<H> {
    unsafe {
        let job = H(CreateJobObjectW(None, PCWSTR::null())?);
        let mut lim = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        lim.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_PROCESS_MEMORY | JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
        lim.BasicLimitInformation.ActiveProcessLimit = 8;
        lim.ProcessMemoryLimit = (mem_mb.max(16) as usize).saturating_mul(1024 * 1024);
        SetInformationJobObject(job.0, JobObjectExtendedLimitInformation, &lim as *const _ as *const c_void, std::mem::size_of_val(&lim) as u32)?;
        let ui = JOBOBJECT_BASIC_UI_RESTRICTIONS { UIRestrictionsClass: JOB_OBJECT_UILIMIT_READCLIPBOARD | JOB_OBJECT_UILIMIT_WRITECLIPBOARD | JOB_OBJECT_UILIMIT_DESKTOP | JOB_OBJECT_UILIMIT_GLOBALATOMS | JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS | JOB_OBJECT_UILIMIT_EXITWINDOWS };
        SetInformationJobObject(job.0, JobObjectBasicUIRestrictions, &ui as *const _ as *const c_void, std::mem::size_of_val(&ui) as u32)?;
        Ok(job)
    }
}

/// Runs `program` with `args` in `dir` at low integrity inside a job; see the module docs. Blocking: call from a worker thread.
pub fn run(program: &Path, args: &[String], dir: &Path, secs: u64, mem_mb: u64) -> Result<Output> {
    let started = Instant::now();
    let secs = secs.clamp(1, 120);
    let token = low_token()?;
    let job = make_job(mem_mb)?;
    let (in_r, in_w) = pipe(true)?;
    let (out_r, out_w) = pipe(false)?;
    let (err_r, err_w) = pipe(false)?;
    drop(in_w); // stdin is empty: the child sees end-of-file at once

    let mut cmd = vec![quote(&program.to_string_lossy())];
    cmd.extend(args.iter().map(|a| quote(a)));
    let mut cmdline = wide(cmd.join(" ").as_ref());
    let (prog, cwd, env) = (wide(program.as_os_str()), wide(dir.as_os_str()), env_block(dir));
    let si = STARTUPINFOW { cb: std::mem::size_of::<STARTUPINFOW>() as u32, dwFlags: STARTF_USESTDHANDLES, hStdInput: in_r.0, hStdOutput: out_w.0, hStdError: err_w.0, ..Default::default() };
    let mut pi = PROCESS_INFORMATION::default();
    unsafe {
        CreateProcessAsUserW(Some(token.0), PCWSTR(prog.as_ptr()), Some(PWSTR(cmdline.as_mut_ptr())), None, None, true,
            CREATE_SUSPENDED | CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT, Some(env.as_ptr() as *const c_void), PCWSTR(cwd.as_ptr()), &si, &mut pi)
            .map_err(|e| anyhow!("could not start {}: {e}", program.display()))?;
    }
    let (proc_h, thread_h) = (H(pi.hProcess), H(pi.hThread));
    drop((in_r, out_w, err_w)); // the child owns its ends now; closing ours lets the readers see EOF
    let readers = (drain(out_r), drain(err_r));

    let mut timed_out = false;
    let mut code = -1i32;
    unsafe {
        if let Err(e) = AssignProcessToJobObject(job.0, proc_h.0).and_then(|_| if ResumeThread(thread_h.0) == u32::MAX { Err(windows::core::Error::from_win32()) } else { Ok(()) }) {
            let _ = TerminateProcess(proc_h.0, 1);
            bail!("could not place the process in its job: {e}");
        }
        if WaitForSingleObject(proc_h.0, (secs * 1000) as u32) == WAIT_TIMEOUT { timed_out = true; }
        let _ = TerminateJobObject(job.0, 1); // also reaps any children left behind
        let _ = WaitForSingleObject(proc_h.0, 5000);
        let mut c = 0u32;
        if GetExitCodeProcess(proc_h.0, &mut c).is_ok() { code = c as i32; }
    }
    let stdout = readers.0.join().unwrap_or_default();
    let stderr = readers.1.join().unwrap_or_default();
    Ok(Output { code, stdout, stderr, timed_out, ms: started.elapsed().as_millis() as u64 })
}
