//! Notification-area (tray) icon so Jarvis stays visible while its window is hidden, plus the
//! "start with Windows" Run-key entry. The icon is drawn at runtime (the app's orb) and the
//! window lives on its own thread; clicks and menu choices go out as `TrayEvent`s.
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::OnceLock;
use tiny_skia::{FillRule, Paint, PathBuilder, Pixmap, Stroke, Transform};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Debug, Clone, Copy)]
pub enum TrayEvent {
    Toggle,
    Show,
    Stop,
    Quit,
}

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const VALUE_NAME: &str = "Jarvis";
const CALLBACK: u32 = WM_APP + 1;
const M_TIP: u32 = WM_APP + 2;
const M_REMOVE: u32 = WM_APP + 3;
const NIN_SELECT: u32 = 0x400;
const NIN_KEYSELECT: u32 = 0x401;
const ID_SHOW: usize = 1;
const ID_STOP: usize = 2;
const ID_STARTUP: usize = 3;
const ID_QUIT: usize = 4;

static HWND_RAW: AtomicIsize = AtomicIsize::new(0);
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
static LAST_TOGGLE: AtomicU64 = AtomicU64::new(0);
/// True while the icon is in the notification area (set from the result of NIM_ADD).
pub static ADDED: AtomicBool = AtomicBool::new(false);
static TIP: Mutex<String> = Mutex::new(String::new());
static TX: OnceLock<Sender<TrayEvent>> = OnceLock::new();
static ICON: AtomicIsize = AtomicIsize::new(0);

fn emit(e: TrayEvent) {
    if let Some(tx) = TX.get() {
        let _ = tx.send(e);
    }
}

/// Starts the tray icon on its own thread. Left click toggles; right click opens the menu.
pub fn start(tx: Sender<TrayEvent>) {
    let _ = TX.set(tx);
    std::thread::Builder::new().name("jarvis-tray".into()).spawn(|| unsafe { run() }).expect("tray thread");
}

/// Changes the hover text (max 127 characters). Safe from any thread, before or after `start`.
pub fn set_tooltip(text: &str) {
    *TIP.lock() = text.chars().take(127).collect();
    let h = HWND_RAW.load(Ordering::SeqCst);
    if h != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(h as *mut _)), M_TIP, WPARAM(0), LPARAM(0));
        }
    }
}

/// Removes the icon (call on exit). Blocks briefly so the icon is gone before the process ends.
pub fn remove() {
    let h = HWND_RAW.load(Ordering::SeqCst);
    if h != 0 {
        unsafe {
            let _ = SendMessageTimeoutW(HWND(h as *mut _), M_REMOVE, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 1000, None);
        }
    }
}

pub fn startup_enabled() -> bool {
    startup_enabled_as(VALUE_NAME)
}

pub fn set_startup(on: bool) -> anyhow::Result<()> {
    set_startup_as(VALUE_NAME, on)
}

pub(crate) fn startup_enabled_as(name: &str) -> bool {
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY, None, KEY_READ, &mut key).is_err() {
            return false;
        }
        let n = wide(name);
        let found = RegQueryValueExW(key, PCWSTR(n.as_ptr()), None, None, None, None).is_ok();
        let _ = RegCloseKey(key);
        found
    }
}

pub(crate) fn set_startup_as(name: &str, on: bool) -> anyhow::Result<()> {
    unsafe {
        let mut key = HKEY::default();
        RegCreateKeyExW(HKEY_CURRENT_USER, RUN_KEY, None, PCWSTR::null(), REG_OPTION_NON_VOLATILE, KEY_SET_VALUE, None, &mut key, None).ok()?;
        let n = wide(name);
        let res = if on {
            let exe = std::env::current_exe()?;
            let data: Vec<u8> = wide(&format!("\"{}\" --background", exe.display())).iter().flat_map(|u| u.to_le_bytes()).collect();
            RegSetValueExW(key, PCWSTR(n.as_ptr()), None, REG_SZ, Some(&data)).ok()
        } else {
            match RegDeleteValueW(key, PCWSTR(n.as_ptr())) {
                e if e == ERROR_FILE_NOT_FOUND => Ok(()),
                e => e.ok(),
            }
        };
        let _ = RegCloseKey(key);
        Ok(res?)
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The orb: a dark disc (#121516) with a teal (#2fd6c6) ring, as a premultiplied BGRA icon.
unsafe fn make_icon() -> Option<HICON> {
    let s = (GetSystemMetrics(SM_CXSMICON).max(16)) as u32;
    let mut pm = Pixmap::new(s, s)?;
    let c = s as f32 / 2.0;
    let paint = |r, g, b| {
        let mut p = Paint::default();
        p.set_color_rgba8(r, g, b, 255);
        p.anti_alias = true;
        p
    };
    let mut pb = PathBuilder::new();
    pb.push_circle(c, c, c - 0.5);
    pm.fill_path(&pb.finish()?, &paint(0x12, 0x15, 0x16), FillRule::Winding, Transform::identity(), None);
    let mut pb = PathBuilder::new();
    pb.push_circle(c, c, c * 0.68);
    pm.stroke_path(&pb.finish()?, &paint(0x2f, 0xd6, 0xc6), &Stroke { width: (s as f32 * 0.1).max(1.5), ..Default::default() }, Transform::identity(), None);

    let bi = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: s as i32, biHeight: -(s as i32), biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() }, ..Default::default() };
    let dc = GetDC(None);
    let mut bits = std::ptr::null_mut();
    let color = CreateDIBSection(Some(dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0);
    ReleaseDC(None, dc);
    let color = color.ok()?;
    let dst = std::slice::from_raw_parts_mut(bits as *mut u8, (s * s * 4) as usize);
    for (d, p) in dst.chunks_exact_mut(4).zip(pm.data().chunks_exact(4)) {
        d.copy_from_slice(&[p[2], p[1], p[0], p[3]]);
    }
    let mask_bits = vec![0u8; (s.div_ceil(16) * 2 * s) as usize];
    let mask = CreateBitmap(s as i32, s as i32, 1, 1, Some(mask_bits.as_ptr() as *const _));
    let icon = CreateIconIndirect(&ICONINFO { fIcon: TRUE, xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color }).ok();
    let _ = DeleteObject(color.into());
    let _ = DeleteObject(mask.into());
    icon
}

unsafe fn nid(h: HWND) -> NOTIFYICONDATAW {
    let mut n = NOTIFYICONDATAW { cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32, hWnd: h, uID: 1, ..Default::default() };
    n.Anonymous.uVersion = NOTIFYICON_VERSION_4;
    n
}

unsafe fn set_tip(n: &mut NOTIFYICONDATAW) {
    let tip = TIP.lock().clone();
    let t = if tip.is_empty() { "Jarvis".to_string() } else { tip };
    for (i, u) in t.encode_utf16().take(127).enumerate() {
        n.szTip[i] = u;
    }
}

unsafe fn add(h: HWND) {
    let mut n = nid(h);
    n.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
    n.uCallbackMessage = CALLBACK;
    n.hIcon = HICON(ICON.load(Ordering::SeqCst) as *mut _);
    set_tip(&mut n);
    let ok = Shell_NotifyIconW(NIM_ADD, &n).as_bool();
    if ok {
        let _ = Shell_NotifyIconW(NIM_SETVERSION, &n);
    }
    ADDED.store(ok, Ordering::SeqCst);
    crate::util::info("tray", format!("Shell_NotifyIconW(NIM_ADD) -> {ok}"));
}

unsafe fn menu(h: HWND) {
    let Ok(m) = CreatePopupMenu() else { return };
    let _ = AppendMenuW(m, MF_STRING, ID_SHOW, w!("Show Jarvis"));
    let _ = AppendMenuW(m, MF_STRING, ID_STOP, w!("Stop the task"));
    let _ = AppendMenuW(m, MF_SEPARATOR, 0, PCWSTR::null());
    let check = if startup_enabled() { MF_CHECKED } else { MF_UNCHECKED };
    let _ = AppendMenuW(m, MF_STRING | check, ID_STARTUP, w!("Start with Windows"));
    let _ = AppendMenuW(m, MF_SEPARATOR, 0, PCWSTR::null());
    let _ = AppendMenuW(m, MF_STRING, ID_QUIT, w!("Quit Jarvis"));
    let mut p = POINT::default();
    let _ = GetCursorPos(&mut p);
    let _ = SetForegroundWindow(h);
    let pick = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, p.x, p.y, None, h, None).0 as usize;
    let _ = PostMessageW(Some(h), WM_NULL, WPARAM(0), LPARAM(0));
    let _ = DestroyMenu(m);
    match pick {
        ID_SHOW => emit(TrayEvent::Show),
        ID_STOP => emit(TrayEvent::Stop),
        ID_QUIT => emit(TrayEvent::Quit),
        ID_STARTUP => {
            if let Err(e) = set_startup(!startup_enabled()) {
                crate::util::error("tray", format!("start with Windows could not be changed: {e}"));
            }
        }
        _ => {}
    }
}

unsafe extern "system" fn wndproc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match m {
        CALLBACK => match (lp.0 as u32) & 0xffff {
            NIN_SELECT | NIN_KEYSELECT => {
                // V4 may also deliver WM_LBUTTONUP for one click; collapse them into one Toggle.
                let t = crate::util::now_ms();
                if t.saturating_sub(LAST_TOGGLE.swap(t, Ordering::SeqCst)) > 250 {
                    emit(TrayEvent::Toggle);
                }
            }
            WM_CONTEXTMENU => menu(h),
            _ => {}
        },
        M_TIP => {
            let mut n = nid(h);
            n.uFlags = NIF_TIP | NIF_SHOWTIP;
            set_tip(&mut n);
            let _ = Shell_NotifyIconW(NIM_MODIFY, &n);
        }
        M_REMOVE => {
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid(h));
            ADDED.store(false, Ordering::SeqCst);
        }
        _ if m != 0 && m == TASKBAR_CREATED.load(Ordering::SeqCst) => add(h),
        _ => return DefWindowProcW(h, m, wp, lp),
    }
    LRESULT(0)
}

unsafe fn run() {
    let inst = GetModuleHandleW(None).ok().map(|m| HINSTANCE(m.0));
    let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: inst.unwrap_or_default(), lpszClassName: w!("JarvisTray"), ..Default::default() };
    RegisterClassW(&wc);
    // A hidden top-level window (not message-only) so it receives the TaskbarCreated broadcast.
    let Ok(h) = CreateWindowExW(WS_EX_TOOLWINDOW, w!("JarvisTray"), w!("Jarvis tray"), WS_POPUP, 0, 0, 0, 0, None, None, inst, None) else {
        crate::util::error("tray", "tray window could not be created");
        return;
    };
    TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), Ordering::SeqCst);
    match make_icon() {
        Some(i) => ICON.store(i.0 as isize, Ordering::SeqCst),
        None => crate::util::warn("tray", "icon could not be drawn; using the default icon"),
    }
    if ICON.load(Ordering::SeqCst) == 0 {
        if let Ok(i) = LoadIconW(None, IDI_APPLICATION) {
            ICON.store(i.0 as isize, Ordering::SeqCst);
        }
    }
    HWND_RAW.store(h.0 as isize, Ordering::SeqCst);
    add(h);
    let mut msg = MSG::default();
    while GetMessageW(&mut msg, None, 0, 0).as_bool() {
        let _ = TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
}
