//! Direct control of Windows without the pointer: windows, clipboard, files, sound, processes and
//! system facts. Every call is a Windows API call made here, never a shell command, so it is fast
//! and its result is exact. The safety gate (agent/safety.rs) decides what may run; this module
//! only does it.
use super::sys::{self, hwnd};
use anyhow::{anyhow, bail, Result};
use std::path::{Path, PathBuf};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HGLOBAL, LPARAM, WPARAM};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard, SetClipboardData};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::Shell::{SHFileOperationW, SHGetKnownFolderPath, FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music, FOLDERID_Pictures, FOLDERID_Videos, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FO_DELETE, KF_FLAG_DEFAULT, SHFILEOPSTRUCTW};
use windows::Win32::UI::WindowsAndMessaging::*;

const CF_UNICODETEXT: u32 = 13;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

// ---------------------------------------------------------------- windows

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WinOp {
    Minimize,
    Maximize,
    Restore,
    Close,
}

fn state(h: isize) -> &'static str {
    unsafe {
        if IsIconic(hwnd(h)).as_bool() {
            " [minimised]"
        } else if IsZoomed(hwnd(h)).as_bool() {
            " [maximised]"
        } else {
            ""
        }
    }
}

/// Every app window, front to back, with where it is and its state.
pub fn list_windows(skip: isize) -> String {
    let all: Vec<_> = sys::windows().into_iter().filter(|w| w.hwnd != skip).collect();
    let mut out = format!("{} windows, front first:", all.len());
    for w in all.iter().take(40) {
        out.push_str(&format!(
            "\n\"{}\" ({}) at {},{} size {}x{}{}",
            crate::util::clip(&w.title, 70), w.process, w.rect.left, w.rect.top, w.rect.w(), w.rect.h(), state(w.hwnd)
        ));
    }
    out
}

pub fn window_op(h: isize, op: WinOp) -> Result<&'static str> {
    let w = hwnd(h);
    unsafe {
        match op {
            WinOp::Minimize => {
                let _ = ShowWindow(w, SW_MINIMIZE);
                Ok("minimised")
            }
            WinOp::Maximize => {
                let _ = ShowWindow(w, SW_MAXIMIZE);
                Ok("maximised")
            }
            WinOp::Restore => {
                let _ = ShowWindow(w, SW_RESTORE);
                Ok("restored")
            }
            // WM_CLOSE asks the app to close, so it can still offer to save unsaved work.
            WinOp::Close => PostMessageW(Some(w), WM_CLOSE, WPARAM(0), LPARAM(0)).map(|_| "asked to close").map_err(|e| anyhow!("close failed: {e}")),
        }
    }
}

/// Moves and/or resizes a window in screen pixels; a maximised window is restored first.
pub fn place_window(h: isize, pos: Option<(i32, i32)>, size: Option<(i32, i32)>) -> Result<String> {
    let w = hwnd(h);
    unsafe {
        if IsZoomed(w).as_bool() || IsIconic(w).as_bool() {
            let _ = ShowWindow(w, SW_RESTORE);
        }
        let r = sys::window_rect(w).ok_or_else(|| anyhow!("the window is gone"))?;
        let (x, y) = pos.unwrap_or((r.left, r.top));
        let (cw, ch) = size.map(|(a, b)| (a.max(120), b.max(80))).unwrap_or((r.w(), r.h()));
        let mut flags = SWP_NOZORDER | SWP_NOACTIVATE;
        if pos.is_none() {
            flags |= SWP_NOMOVE;
        }
        if size.is_none() {
            flags |= SWP_NOSIZE;
        }
        SetWindowPos(w, None, x, y, cw, ch, flags).map_err(|e| anyhow!("could not place the window: {e}"))?;
        Ok(format!("now at {x},{y} size {cw}x{ch}"))
    }
}

// ---------------------------------------------------------------- clipboard

fn open_clipboard() -> Result<()> {
    for _ in 0..25 {
        if unsafe { OpenClipboard(None) }.is_ok() {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    bail!("another app is holding the clipboard")
}

/// The clipboard's text, or None when it holds no text.
pub fn clip_get() -> Result<Option<String>> {
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT).is_err() {
            return Ok(None);
        }
        open_clipboard()?;
        let r = (|| -> Result<Option<String>> {
            let h = GetClipboardData(CF_UNICODETEXT).map_err(|e| anyhow!("{e}"))?;
            let g = HGLOBAL(h.0);
            let p = GlobalLock(g) as *const u16;
            if p.is_null() {
                return Ok(None);
            }
            let max = GlobalSize(g) / 2;
            let mut n = 0usize;
            while n < max && *p.add(n) != 0 {
                n += 1;
            }
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, n));
            let _ = GlobalUnlock(g);
            Ok(Some(s))
        })();
        let _ = CloseClipboard();
        r
    }
}

pub fn clip_set(text: &str) -> Result<()> {
    let w = wide(text);
    unsafe {
        open_clipboard()?;
        let r = (|| -> Result<()> {
            EmptyClipboard().map_err(|e| anyhow!("{e}"))?;
            let g = GlobalAlloc(GMEM_MOVEABLE, w.len() * 2).map_err(|e| anyhow!("{e}"))?;
            let p = GlobalLock(g) as *mut u16;
            if p.is_null() {
                bail!("could not lock clipboard memory");
            }
            std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
            let _ = GlobalUnlock(g);
            SetClipboardData(CF_UNICODETEXT, Some(HANDLE(g.0))).map_err(|e| anyhow!("{e}"))?;
            Ok(())
        })();
        let _ = CloseClipboard();
        r
    }
}

// ---------------------------------------------------------------- files

fn known_folder(name: &str) -> Option<PathBuf> {
    let id = match name.to_lowercase().as_str() {
        "desktop" => FOLDERID_Desktop,
        "documents" | "my documents" => FOLDERID_Documents,
        "downloads" => FOLDERID_Downloads,
        "pictures" | "photos" => FOLDERID_Pictures,
        "music" => FOLDERID_Music,
        "videos" => FOLDERID_Videos,
        _ => return None,
    };
    unsafe {
        let p: PWSTR = SHGetKnownFolderPath(&id, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s.map(PathBuf::from)
    }
}

fn home() -> PathBuf {
    std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("C:\\"))
}

/// Turns what the model writes into a real path: %VARS%, ~, "Downloads\x" (the real known
/// folder, even when OneDrive moved it), and paths relative to the user's home.
pub fn resolve(p: &str) -> PathBuf {
    static R: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = R.get_or_init(|| regex::Regex::new(r"%([A-Za-z0-9_()]+)%").unwrap());
    let p = p.trim().trim_matches('"').trim();
    let p = re.replace_all(p, |c: &regex::Captures| std::env::var(&c[1]).unwrap_or_else(|_| c[0].to_string())).to_string();
    let p = p.replace('/', "\\");
    if let Some(rest) = p.strip_prefix('~') {
        return home().join(rest.trim_start_matches('\\'));
    }
    let (first, rest) = p.split_once('\\').unwrap_or((p.as_str(), ""));
    if let Some(k) = known_folder(first) {
        return if rest.is_empty() { k } else { k.join(rest) };
    }
    let path = PathBuf::from(&p);
    if path.is_absolute() {
        path
    } else {
        home().join(path)
    }
}

/// Places Jarvis never changes: Windows itself, installed programs, the drive roots, the recycle
/// bin and its own data folder.
pub fn protected(path: &Path) -> bool {
    let s = path.to_string_lossy().to_lowercase().trim_end_matches('\\').to_string();
    if s.len() <= 3 {
        return true; // "c:" or "c:\"
    }
    let env = |k: &str| std::env::var(k).ok().map(|v| v.to_lowercase().trim_end_matches('\\').to_string());
    let roots = [env("SystemRoot"), env("ProgramFiles"), env("ProgramFiles(x86)"), env("ProgramData"), Some(crate::util::data_dir().to_string_lossy().to_lowercase())];
    roots.iter().flatten().any(|r| s == *r || s.starts_with(&format!("{r}\\"))) || s.contains("\\$recycle.bin") || s.contains("\\system volume information")
}

fn human(n: u64) -> String {
    match n {
        n if n >= 1 << 30 => format!("{:.1} GB", n as f64 / (1u64 << 30) as f64),
        n if n >= 1 << 20 => format!("{:.1} MB", n as f64 / (1u64 << 20) as f64),
        n if n >= 1 << 10 => format!("{:.0} KB", n as f64 / 1024.0),
        n => format!("{n} B"),
    }
}

fn age(t: std::time::SystemTime) -> String {
    let s = std::time::SystemTime::now().duration_since(t).map(|d| d.as_secs()).unwrap_or(0);
    match s {
        s if s < 3600 => format!("{} min ago", s / 60),
        s if s < 86_400 => format!("{} h ago", s / 3600),
        s => format!("{} days ago", s / 86_400),
    }
}

pub fn list_dir(path: &Path) -> Result<String> {
    let mut rows: Vec<(bool, String, u64, Option<std::time::SystemTime>)> = Vec::new();
    for e in std::fs::read_dir(path).map_err(|e| anyhow!("cannot list {}: {e}", path.display()))?.flatten() {
        let md = e.metadata().ok();
        rows.push((md.as_ref().is_some_and(|m| m.is_dir()), e.file_name().to_string_lossy().to_string(), md.as_ref().map(|m| m.len()).unwrap_or(0), md.and_then(|m| m.modified().ok())));
    }
    rows.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.to_lowercase().cmp(&b.1.to_lowercase())));
    let mut out = format!("{} ({} items):", path.display(), rows.len());
    for (dir, name, size, m) in rows.iter().take(150) {
        let when = m.map(age).unwrap_or_default();
        if *dir {
            out.push_str(&format!("\n[folder] {name}  {when}"));
        } else {
            out.push_str(&format!("\n{name}  {}  {when}", human(*size)));
        }
    }
    if rows.len() > 150 {
        out.push_str(&format!("\n... {} more", rows.len() - 150));
    }
    Ok(out)
}

pub fn read_file(path: &Path, max_chars: usize) -> Result<String> {
    let md = std::fs::metadata(path).map_err(|e| anyhow!("cannot read {}: {e}", path.display()))?;
    if md.is_dir() {
        return list_dir(path);
    }
    if md.len() > 4 << 20 {
        bail!("{} is {}; only files up to 4 MB are read", path.display(), human(md.len()));
    }
    let bytes = std::fs::read(path)?;
    if bytes.iter().take(4096).any(|b| *b == 0) && !(bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF])) {
        return Ok(format!("{} is a binary file ({}); open it with its app instead", path.display(), human(md.len())));
    }
    let text = if bytes.starts_with(&[0xFF, 0xFE]) {
        let u: Vec<u16> = bytes[2..].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        String::from_utf16_lossy(&u)
    } else {
        String::from_utf8_lossy(bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes)).to_string()
    };
    let total = text.chars().count();
    let shown: String = text.chars().take(max_chars).collect();
    Ok(if total > max_chars { format!("{} ({total} characters, first {max_chars}):\n{shown}\n... {} more characters", path.display(), total - max_chars) } else { format!("{}:\n{shown}", path.display()) })
}

pub fn write_file(path: &Path, text: &str, append: bool) -> Result<String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if append {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
        f.write_all(text.as_bytes())?;
        Ok(format!("added {} characters to {}", text.chars().count(), path.display()))
    } else {
        std::fs::write(path, text)?;
        Ok(format!("wrote {} characters to {}", text.chars().count(), path.display()))
    }
}

fn copy_tree(from: &Path, to: &Path, budget: &mut u32) -> Result<()> {
    if from.is_dir() {
        std::fs::create_dir_all(to)?;
        for e in std::fs::read_dir(from)?.flatten() {
            *budget = budget.checked_sub(1).ok_or_else(|| anyhow!("more than 20000 items; copy it in Explorer instead"))?;
            copy_tree(&e.path(), &to.join(e.file_name()), budget)?;
        }
        Ok(())
    } else {
        std::fs::copy(from, to).map(|_| ()).map_err(|e| anyhow!("{e}"))
    }
}

/// Copies a file or folder. A destination that is an existing folder receives the item inside it.
pub fn copy(from: &Path, to: &Path) -> Result<String> {
    let dest = if to.is_dir() { to.join(from.file_name().unwrap_or_default()) } else { to.to_path_buf() };
    let mut budget = 20_000;
    copy_tree(from, &dest, &mut budget)?;
    Ok(format!("copied to {}", dest.display()))
}

pub fn rename(from: &Path, to: &Path) -> Result<String> {
    let dest = if to.is_dir() { to.join(from.file_name().unwrap_or_default()) } else { to.to_path_buf() };
    if dest.exists() {
        bail!("{} already exists", dest.display());
    }
    std::fs::rename(from, &dest).map_err(|e| anyhow!("could not move: {e}"))?;
    Ok(format!("moved to {}", dest.display()))
}

/// Sends a file or folder to the Recycle Bin, so the owner can restore it.
pub fn recycle(path: &Path) -> Result<String> {
    if !path.exists() {
        bail!("{} does not exist", path.display());
    }
    let mut from: Vec<u16> = path.as_os_str().encode_wide_vec();
    from.push(0);
    from.push(0);
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI).0 as u16,
        ..Default::default()
    };
    let r = unsafe { SHFileOperationW(&mut op) };
    if r != 0 || op.fAnyOperationsAborted.as_bool() {
        bail!("Windows could not recycle it (code {r})");
    }
    Ok(format!("moved {} to the Recycle Bin", path.display()))
}

trait WideVec {
    fn encode_wide_vec(&self) -> Vec<u16>;
}
impl WideVec for std::ffi::OsStr {
    fn encode_wide_vec(&self) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        self.encode_wide().collect()
    }
}

fn wildcard(pattern: &str, name: &str) -> bool {
    fn m(p: &[char], n: &[char]) -> bool {
        match (p.first(), n.first()) {
            (None, None) => true,
            (Some('*'), _) => m(&p[1..], n) || (!n.is_empty() && m(p, &n[1..])),
            (Some('?'), Some(_)) => m(&p[1..], &n[1..]),
            (Some(a), Some(b)) => a == b && m(&p[1..], &n[1..]),
            _ => false,
        }
    }
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let n: Vec<char> = name.to_lowercase().chars().collect();
    if pattern.contains(['*', '?']) {
        m(&p, &n)
    } else {
        name.to_lowercase().contains(&pattern.to_lowercase())
    }
}

/// Finds files and folders by name (a word or a pattern like *.pdf) under a folder, 6 levels deep.
pub fn find(root: &Path, pattern: &str) -> Result<String> {
    let started = std::time::Instant::now();
    let mut hits: Vec<String> = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0u8)];
    let mut seen = 0u32;
    while let Some((dir, depth)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            seen += 1;
            let name = e.file_name().to_string_lossy().to_string();
            let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
            if wildcard(pattern, &name) {
                hits.push(format!("{}{}", e.path().display(), if is_dir { "\\" } else { "" }));
            }
            if is_dir && depth < 6 && !name.starts_with('.') && !matches!(name.to_lowercase().as_str(), "node_modules" | "appdata" | "$recycle.bin" | "windows") {
                stack.push((e.path(), depth + 1));
            }
        }
        if hits.len() >= 60 || seen > 200_000 || started.elapsed().as_secs() > 6 {
            break;
        }
    }
    Ok(if hits.is_empty() {
        format!("nothing named like \"{pattern}\" under {} ({seen} items checked)", root.display())
    } else {
        format!("{} match(es) for \"{pattern}\" under {}:\n{}", hits.len(), root.display(), hits.join("\n"))
    })
}

pub fn reveal(path: &Path) -> Result<String> {
    std::process::Command::new("explorer.exe").arg(format!("/select,{}", path.display())).spawn().map_err(|e| anyhow!("{e}"))?;
    Ok(format!("showing {} in File Explorer", path.display()))
}

// ---------------------------------------------------------------- sound

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Vol {
    Set(f32),
    Step(f32),
    Mute(bool),
    Get,
}

/// The default speakers' volume through Core Audio: exact levels, not key taps.
pub fn volume(v: Vol) -> Result<String> {
    use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
    use windows::Win32::Media::Audio::{eConsole, eRender, IMMDeviceEnumerator, MMDeviceEnumerator};
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let dev = en.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let ep: IAudioEndpointVolume = dev.Activate(CLSCTX_ALL, None)?;
        let now = ep.GetMasterVolumeLevelScalar()?;
        match v {
            Vol::Set(x) => ep.SetMasterVolumeLevelScalar(x.clamp(0.0, 1.0), std::ptr::null())?,
            Vol::Step(d) => ep.SetMasterVolumeLevelScalar((now + d).clamp(0.0, 1.0), std::ptr::null())?,
            Vol::Mute(m) => ep.SetMute(m, std::ptr::null())?,
            Vol::Get => {}
        }
        if matches!(v, Vol::Set(_) | Vol::Step(_)) {
            ep.SetMute(false, std::ptr::null())?;
        }
        let level = (ep.GetMasterVolumeLevelScalar()? * 100.0).round();
        let muted = ep.GetMute()?.as_bool();
        Ok(format!("volume {level}%{}", if muted { ", muted" } else { "" }))
    }
}

// ---------------------------------------------------------------- processes

/// Processes Jarvis never ends: Windows itself, security software and Jarvis.
const CRITICAL: &[&str] = &[
    "system", "registry", "smss.exe", "csrss.exe", "wininit.exe", "winlogon.exe", "services.exe", "lsass.exe", "lsaiso.exe", "svchost.exe",
    "fontdrvhost.exe", "dwm.exe", "explorer.exe", "sihost.exe", "ctfmon.exe", "msmpeng.exe", "nissrv.exe", "securityhealthservice.exe",
    "memory compression", "audiodg.exe", "spoolsv.exe", "searchindexer.exe", "jarvis.exe", "taskhostw.exe", "runtimebroker.exe",
];

pub fn critical(name: &str) -> bool {
    let n = name.to_lowercase();
    CRITICAL.contains(&n.as_str()) || CRITICAL.contains(&format!("{n}.exe").as_str())
}

struct Proc {
    pid: u32,
    name: String,
    mem: u64,
}

fn procs() -> Vec<Proc> {
    use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
    use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    let mut out = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            let len = e.szExeFile.iter().position(|c| *c == 0).unwrap_or(e.szExeFile.len());
            let name = String::from_utf16_lossy(&e.szExeFile[..len]);
            let mut mem = 0;
            if let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, e.th32ProcessID) {
                let mut c = PROCESS_MEMORY_COUNTERS { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
                if K32GetProcessMemoryInfo(h, &mut c, c.cb).as_bool() {
                    mem = c.WorkingSetSize as u64;
                }
                let _ = CloseHandle(h);
            }
            out.push(Proc { pid: e.th32ProcessID, name, mem });
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    out
}

/// Running programs grouped by name, biggest memory first.
pub fn processes() -> String {
    let mut by: std::collections::BTreeMap<String, (u32, u64)> = Default::default();
    for p in procs() {
        let e = by.entry(p.name).or_default();
        e.0 += 1;
        e.1 += p.mem;
    }
    let mut v: Vec<_> = by.into_iter().collect();
    v.sort_by(|a, b| b.1 .1.cmp(&a.1 .1));
    let mut out = format!("{} programs running, by memory:", v.len());
    for (name, (n, mem)) in v.iter().take(30) {
        out.push_str(&format!("\n{name}{}  {}", if *n > 1 { format!(" x{n}") } else { String::new() }, human(*mem)));
    }
    out
}

/// Ends every process with this name (e.g. "notepad" or "notepad.exe").
pub fn kill(name: &str) -> Result<String> {
    use windows::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};
    let want = name.trim().trim_matches('"').to_lowercase();
    let want = if want.ends_with(".exe") { want } else { format!("{want}.exe") };
    if critical(&want) {
        bail!("{want} is part of Windows or Jarvis and is never ended");
    }
    let me = std::process::id();
    let (mut ended, mut failed) = (0, 0);
    for p in procs().into_iter().filter(|p| p.name.to_lowercase() == want && p.pid != me) {
        unsafe {
            match OpenProcess(PROCESS_TERMINATE, false, p.pid) {
                Ok(h) => {
                    if TerminateProcess(h, 1).is_ok() { ended += 1 } else { failed += 1 }
                    let _ = CloseHandle(h);
                }
                Err(_) => failed += 1,
            }
        }
    }
    match (ended, failed) {
        (0, 0) => bail!("no running program called {want}"),
        (0, _) => bail!("Windows refused to end {want} (it may need administrator rights)"),
        _ => Ok(format!("ended {ended} {want} process(es){}", if failed > 0 { format!(", {failed} refused") } else { String::new() })),
    }
}

pub fn lock() -> Result<&'static str> {
    unsafe { windows::Win32::System::Shutdown::LockWorkStation() }.map_err(|e| anyhow!("{e}"))?;
    Ok("locked the PC")
}

// ---------------------------------------------------------------- facts

pub fn sysinfo() -> String {
    use windows::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives};
    use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    use windows::Win32::System::SystemInformation::{GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut out = Vec::new();
    unsafe {
        out.push(format!("user {} on {}", std::env::var("USERNAME").unwrap_or_default(), std::env::var("COMPUTERNAME").unwrap_or_default()));
        let up = GetTickCount64() / 1000;
        out.push(format!("up {} h {} min", up / 3600, up / 60 % 60));
        let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        if GlobalMemoryStatusEx(&mut m).is_ok() {
            out.push(format!("memory {} free of {} ({}% used)", human(m.ullAvailPhys), human(m.ullTotalPhys), m.dwMemoryLoad));
        }
        let mut p = SYSTEM_POWER_STATUS::default();
        if GetSystemPowerStatus(&mut p).is_ok() && p.BatteryFlag != 128 && p.BatteryLifePercent != 255 {
            out.push(format!("battery {}%{}", p.BatteryLifePercent, if p.ACLineStatus == 1 { ", plugged in" } else { ", on battery" }));
        }
        let mask = GetLogicalDrives();
        for i in 0..26u32 {
            if mask & (1 << i) == 0 {
                continue;
            }
            let root = format!("{}:\\", (b'A' + i as u8) as char);
            let w = wide(&root);
            if GetDriveTypeW(PCWSTR(w.as_ptr())) != 3 {
                continue; // fixed disks only
            }
            let (mut free, mut total) = (0u64, 0u64);
            if GetDiskFreeSpaceExW(PCWSTR(w.as_ptr()), None, Some(&mut total), Some(&mut free)).is_ok() {
                out.push(format!("drive {root} {} free of {}", human(free), human(total)));
            }
        }
        let v = sys::virtual_rect();
        out.push(format!("screens span {}x{} (primary {}x{})", v.w(), v.h(), sys::primary_rect().w(), sys::primary_rect().h()));
    }
    out.join("\n")
}
