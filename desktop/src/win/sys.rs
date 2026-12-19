//! Windows: window lookup, focus, monitors, DPI, single instance, capture exclusion.
use serde::Serialize;
use std::ffi::c_void;
use windows::core::{BOOL, HSTRING, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub fn hwnd(v: isize) -> HWND {
    HWND(v as *mut c_void)
}
pub fn hval(h: HWND) -> isize {
    h.0 as isize
}

#[derive(Clone, Copy, Debug, Default, Serialize, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}
impl Rect {
    pub fn w(&self) -> i32 {
        self.right - self.left
    }
    pub fn h(&self) -> i32 {
        self.bottom - self.top
    }
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }
    pub fn intersect(&self, o: &Rect) -> Option<Rect> {
        let r = Rect { left: self.left.max(o.left), top: self.top.max(o.top), right: self.right.min(o.right), bottom: self.bottom.min(o.bottom) };
        (r.w() > 0 && r.h() > 0).then_some(r)
    }
    pub fn center(&self) -> (i32, i32) {
        ((self.left + self.right) / 2, (self.top + self.bottom) / 2)
    }
    fn from(r: RECT) -> Rect {
        Rect { left: r.left, top: r.top, right: r.right, bottom: r.bottom }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct WinInfo {
    pub hwnd: isize,
    pub title: String,
    pub process: String,
    pub pid: u32,
    pub rect: Rect,
}

pub fn set_dpi_aware() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

/// Returns false when another Jarvis is already running.
/// One Jarvis per profile: a second launch with the same data folder finds the first one. A copy
/// with its own data folder (JARVIS_DATA_DIR, for example a test profile) runs beside it.
pub fn single_instance() -> bool {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    crate::util::data_dir().to_string_lossy().to_lowercase().hash(&mut h);
    let name = format!("Local\\JarvisDesktop.Singleton.{:016x}", h.finish());
    unsafe {
        match windows::Win32::System::Threading::CreateMutexW(None, true, &HSTRING::from(name.as_str())) {
            Ok(h) => {
                let first = GetLastError() != ERROR_ALREADY_EXISTS;
                let _ = h; // held open for the life of the process
                first
            }
            Err(_) => true,
        }
    }
}

pub fn process_name(pid: u32) -> String {
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return String::new() };
        let mut buf = [0u16; 512];
        let mut size = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut size).is_ok();
        let _ = CloseHandle(h);
        if !ok {
            return String::new();
        }
        let path = String::from_utf16_lossy(&buf[..size as usize]);
        path.rsplit('\\').next().unwrap_or("").to_lowercase()
    }
}

pub fn window_rect(h: HWND) -> Option<Rect> {
    unsafe {
        let mut r = RECT::default();
        if DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as *mut c_void, std::mem::size_of::<RECT>() as u32).is_ok() {
            return Some(Rect::from(r));
        }
        GetWindowRect(h, &mut r).ok().map(|_| Rect::from(r))
    }
}

pub fn info(h: HWND) -> Option<WinInfo> {
    unsafe {
        if h.0.is_null() || !IsWindow(Some(h)).as_bool() {
            return None;
        }
        let mut buf = [0u16; 512];
        let n = GetWindowTextW(h, &mut buf);
        let title = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut pid));
        Some(WinInfo { hwnd: hval(h), title, process: process_name(pid), pid, rect: window_rect(h).unwrap_or_default() })
    }
}

pub fn foreground() -> Option<WinInfo> {
    unsafe { info(GetForegroundWindow()) }
}

fn cloaked(h: HWND) -> bool {
    unsafe {
        let mut v: u32 = 0;
        DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut v as *mut _ as *mut c_void, 4).is_ok() && v != 0
    }
}

unsafe extern "system" fn enum_cb(h: HWND, l: LPARAM) -> BOOL {
    let list = &mut *(l.0 as *mut Vec<WinInfo>);
    if IsWindowVisible(h).as_bool() && !cloaked(h) {
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
        if ex & WS_EX_TOOLWINDOW.0 == 0 {
            if let Some(i) = info(h) {
                if !i.title.is_empty() && i.rect.w() > 80 && i.rect.h() > 60 {
                    list.push(i);
                }
            }
        }
    }
    BOOL(1)
}

/// Visible top-level app windows, front to back.
pub fn windows() -> Vec<WinInfo> {
    let mut list: Vec<WinInfo> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(enum_cb), LPARAM(&mut list as *mut _ as isize));
    }
    list
}

/// The top-level window under a screen point.
pub fn root_at(x: i32, y: i32) -> Option<WinInfo> {
    unsafe {
        let h = WindowFromPoint(POINT { x, y });
        if h.0.is_null() {
            return None;
        }
        info(GetAncestor(h, GA_ROOT))
    }
}

fn norm(s: &str) -> String {
    s.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect()
}

/// Finds an open window by app or title words ("notepad", "chrome", "Q3 report").
pub fn find_window(name: &str, skip: isize) -> Option<WinInfo> {
    let q = norm(name);
    if q.is_empty() {
        return None;
    }
    let mut best: Option<(i32, WinInfo)> = None;
    for w in windows() {
        if w.hwnd == skip {
            continue;
        }
        let proc_stem = norm(w.process.trim_end_matches(".exe"));
        let title = norm(&w.title);
        let score = if proc_stem == q {
            100
        } else if title == q {
            95
        } else if proc_stem.starts_with(&q) || q.starts_with(&proc_stem) && proc_stem.len() > 2 {
            80
        } else if title.contains(&q) {
            70
        } else {
            0
        };
        if score > 0 && best.as_ref().map_or(true, |(s, _)| score > *s) {
            best = Some((score, w));
        }
    }
    best.map(|(_, w)| w)
}

pub fn send_tagged_alt() {
    let mk = |flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VK_MENU, wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: crate::win::input::TAG } },
    };
    unsafe {
        SendInput(&[mk(KEYBD_EVENT_FLAGS(0)), mk(KEYEVENTF_KEYUP)], std::mem::size_of::<INPUT>() as i32);
    }
}

/// Brings a window to the front. Windows only lets the foreground process do this reliably, so it
/// borrows the foreground thread's input state first.
pub fn activate(hv: isize) -> bool {
    let h = hwnd(hv);
    unsafe {
        if !IsWindow(Some(h)).as_bool() {
            return false;
        }
        if IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
        let fg = GetForegroundWindow();
        if fg == h {
            return true;
        }
        let fg_thread = GetWindowThreadProcessId(fg, None);
        let me = GetCurrentThreadId();
        let attached = fg_thread != 0 && fg_thread != me && AttachThreadInput(me, fg_thread, true).as_bool();
        let _ = BringWindowToTop(h);
        let mut ok = SetForegroundWindow(h).as_bool();
        if attached {
            let _ = AttachThreadInput(me, fg_thread, false);
        }
        if !ok {
            send_tagged_alt();
            ok = SetForegroundWindow(h).as_bool();
        }
        for _ in 0..20 {
            if GetForegroundWindow() == h {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        ok
    }
}

pub fn monitor_rect(hv: isize) -> Rect {
    unsafe {
        let m = MonitorFromWindow(hwnd(hv), MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(m, &mut mi).as_bool() {
            Rect::from(mi.rcMonitor)
        } else {
            primary_rect()
        }
    }
}

pub fn primary_rect() -> Rect {
    unsafe { Rect { left: 0, top: 0, right: GetSystemMetrics(SM_CXSCREEN), bottom: GetSystemMetrics(SM_CYSCREEN) } }
}

pub fn virtual_rect() -> Rect {
    unsafe {
        let l = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let t = GetSystemMetrics(SM_YVIRTUALSCREEN);
        Rect { left: l, top: t, right: l + GetSystemMetrics(SM_CXVIRTUALSCREEN), bottom: t + GetSystemMetrics(SM_CYVIRTUALSCREEN) }
    }
}

pub fn cursor() -> (i32, i32) {
    unsafe {
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        (p.x, p.y)
    }
}

pub fn exclude_from_capture(hv: isize, exclude: bool) {
    unsafe {
        let _ = SetWindowDisplayAffinity(hwnd(hv), if exclude { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE });
    }
}

pub fn round_corners(hv: isize) {
    unsafe {
        let pref: i32 = 2; // DWMWCP_ROUND
        let _ = DwmSetWindowAttribute(hwnd(hv), DWMWA_WINDOW_CORNER_PREFERENCE, &pref as *const _ as *const c_void, 4);
    }
}

/// Types into a window's focused text box without bringing the window to the front: the focused
/// control of its thread must be a classic edit box (Edit, RichEdit, Scintilla), which accepts
/// WM_CHAR. Returns false (nothing typed) for anything else, so the caller falls back to focus
/// and real keystrokes.
pub fn bg_type(target: isize, text: &str) -> bool {
    unsafe {
        let h = hwnd(target);
        if h.0.is_null() || !IsWindow(Some(h)).as_bool() {
            return false;
        }
        let tid = GetWindowThreadProcessId(h, None);
        let mut gi = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        if GetGUIThreadInfo(tid, &mut gi).is_err() || gi.hwndFocus.0.is_null() {
            return false;
        }
        let mut cls = [0u16; 64];
        let n = GetClassNameW(gi.hwndFocus, &mut cls);
        let class = String::from_utf16_lossy(&cls[..n.max(0) as usize]).to_lowercase();
        if !(class == "edit" || class.starts_with("richedit") || class.contains("scintilla")) {
            return false;
        }
        for c in text.chars() {
            let c = if c == '\n' { '\r' } else { c };
            let mut buf = [0u16; 2];
            for u in c.encode_utf16(&mut buf) {
                let mut res = 0usize;
                if SendMessageTimeoutW(gi.hwndFocus, WM_CHAR, WPARAM(*u as usize), LPARAM(1), SMTO_ABORTIFHUNG, 500, Some(&mut res)).0 == 0 {
                    return false;
                }
            }
        }
        true
    }
}

/// When a process started (100 ns ticks since 1601), so a window's owner can be told apart from a
/// later process that reused its id. 0 when it cannot be read.
pub fn process_start(pid: u32) -> u64 {
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return 0 };
        let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        let ok = GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u).is_ok();
        let _ = CloseHandle(h);
        if ok { ((c.dwHighDateTime as u64) << 32) | c.dwLowDateTime as u64 } else { 0 }
    }
}

/// A window's identity: handle, owning process and that process's start time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WinId {
    pub hwnd: isize,
    pub pid: u32,
    pub started: u64,
}

pub fn win_id(hv: isize) -> Option<WinId> {
    unsafe {
        let h = hwnd(hv);
        if h.0.is_null() || !IsWindow(Some(h)).as_bool() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut pid));
        Some(WinId { hwnd: hv, pid, started: process_start(pid) })
    }
}

unsafe extern "system" fn enum_all(h: HWND, l: LPARAM) -> BOOL {
    let list = &mut *(l.0 as *mut Vec<isize>);
    if IsWindowVisible(h).as_bool() {
        list.push(hval(h));
    }
    BOOL(1)
}

/// Every visible top-level window, menus and popups included, with its identity.
pub fn all_window_ids() -> std::collections::HashMap<isize, WinId> {
    let mut list: Vec<isize> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(enum_all), LPARAM(&mut list as *mut _ as isize));
    }
    let mut starts: std::collections::HashMap<u32, u64> = std::collections::HashMap::new();
    list.into_iter()
        .filter_map(|hv| {
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(hwnd(hv), Some(&mut pid)) };
            let started = *starts.entry(pid).or_insert_with(|| process_start(pid));
            Some((hv, WinId { hwnd: hv, pid, started }))
        })
        .collect()
}

/// Which modifier keys are physically down right now (the owner's or Jarvis's).
pub fn modifiers_down() -> Vec<&'static str> {
    let keys = [(VK_SHIFT, "shift"), (VK_CONTROL, "ctrl"), (VK_MENU, "alt"), (VK_LWIN, "win"), (VK_RWIN, "win")];
    let mut out: Vec<&'static str> = Vec::new();
    for (vk, name) in keys {
        if unsafe { (GetAsyncKeyState(vk.0 as i32) as u16) & 0x8000 != 0 } && !out.contains(&name) {
            out.push(name);
        }
    }
    out
}

/// True when a physical modifier key is held (the user's, not ours).
pub fn user_modifiers_down() -> bool {
    unsafe {
        [VK_SHIFT, VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN].iter().any(|vk| (GetAsyncKeyState(vk.0 as i32) as u16) & 0x8000 != 0)
    }
}
