//! Low-level keyboard and mouse hooks: the human always wins.
//!
//! Listen-only (events are passed on), except three global shortcuts that are swallowed:
//! Ctrl+Shift+Space summons Jarvis, Ctrl+Alt+X stops the running task (Jarvis stays open) and
//! Ctrl+Alt+K kills Jarvis. Events Jarvis injected carry TAG and
//! are ignored. While a task runs, a physical key, button, wheel or three quick mouse moves
//! interrupt it; Escape twice within one second stops it. Keys typed into Jarvis's own window are
//! steering, not a takeover.
use super::input::TAG;
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::OnceLock;
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub static BUSY: AtomicBool = AtomicBool::new(false);
pub static HOOKS_OK: AtomicBool = AtomicBool::new(false);
/// Increments on every user takeover; the runner compares against the value it last saw.
pub static INTERRUPTS: AtomicU64 = AtomicU64::new(0);
pub static STOPS: AtomicU64 = AtomicU64::new(0);
pub static LAST_INPUT_MS: AtomicU64 = AtomicU64::new(0);
/// The owner's last input of each kind; each kind has its own quiet period before Jarvis resumes.
static LAST_KEY_MS: AtomicU64 = AtomicU64::new(0);
static LAST_CLICK_MS: AtomicU64 = AtomicU64::new(0);
static LAST_WHEEL_MS: AtomicU64 = AtomicU64::new(0);
static LAST_MOVE_MS: AtomicU64 = AtomicU64::new(0);
pub static UI_HWND: AtomicIsize = AtomicIsize::new(0);
static LAST_ESC: AtomicU64 = AtomicU64::new(0);
static MOVES: Mutex<VecDeque<u64>> = Mutex::new(VecDeque::new());

#[derive(Debug, Clone, Copy)]
pub enum HookEvent {
    Interrupt(&'static str),
    EscTwice,
    /// Ctrl+Alt+X: stop the task, keep Jarvis open.
    StopKey,
    Summon,
    Kill,
}

static TX: OnceLock<Sender<HookEvent>> = OnceLock::new();

fn now() -> u64 {
    crate::util::now_ms()
}
fn emit(e: HookEvent) {
    if let Some(tx) = TX.get() {
        let _ = tx.send(e);
    }
}
fn down(vk: VIRTUAL_KEY) -> bool {
    unsafe { (GetAsyncKeyState(vk.0 as i32) as u16) & 0x8000 != 0 }
}
fn jarvis_focused() -> bool {
    let ui = UI_HWND.load(Ordering::Relaxed);
    ui != 0 && unsafe { GetForegroundWindow().0 as isize == ui }
}
fn interrupt(reason: &'static str) {
    if BUSY.load(Ordering::Relaxed) {
        INTERRUPTS.fetch_add(1, Ordering::SeqCst);
        emit(HookEvent::Interrupt(reason));
    }
}

unsafe extern "system" fn kb_proc(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let k = &*(l.0 as *const KBDLLHOOKSTRUCT);
        let injected = k.dwExtraInfo == TAG || (k.flags.0 & LLKHF_INJECTED.0) != 0;
        let is_down = w.0 as u32 == WM_KEYDOWN || w.0 as u32 == WM_SYSKEYDOWN;
        if !injected && is_down {
            LAST_INPUT_MS.store(now(), Ordering::Relaxed);
            let vk = VIRTUAL_KEY(k.vkCode as u16);
            let ctrl = down(VK_CONTROL);
            if !jarvis_focused() {
                LAST_KEY_MS.store(now(), Ordering::Relaxed);
            }
            if vk == VK_K && ctrl && down(VK_MENU) {
                emit(HookEvent::Kill);
                return LRESULT(1);
            }
            if vk == VK_X && ctrl && down(VK_MENU) {
                STOPS.fetch_add(1, Ordering::SeqCst);
                emit(HookEvent::StopKey);
                return LRESULT(1);
            }
            if vk == VK_SPACE && ctrl && down(VK_SHIFT) {
                emit(HookEvent::Summon);
                return LRESULT(1);
            }
            if vk == VK_ESCAPE {
                let t = now();
                let last = LAST_ESC.swap(t, Ordering::SeqCst);
                if t.saturating_sub(last) <= 1000 {
                    LAST_ESC.store(0, Ordering::SeqCst);
                    STOPS.fetch_add(1, Ordering::SeqCst);
                    emit(HookEvent::EscTwice);
                    return CallNextHookEx(None, code, w, l);
                }
            }
            if !jarvis_focused() {
                interrupt("keyboard");
            }
        }
    }
    CallNextHookEx(None, code, w, l)
}

unsafe extern "system" fn mouse_proc(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let m = &*(l.0 as *const MSLLHOOKSTRUCT);
        let injected = m.dwExtraInfo == TAG || (m.flags & 0x1) != 0;
        if !injected {
            let t = now();
            LAST_INPUT_MS.store(t, Ordering::Relaxed);
            match w.0 as u32 {
                WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN => {
                    LAST_CLICK_MS.store(t, Ordering::Relaxed);
                    interrupt("click")
                }
                WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                    LAST_WHEEL_MS.store(t, Ordering::Relaxed);
                    interrupt("scroll")
                }
                WM_MOUSEMOVE => {
                    LAST_MOVE_MS.store(t, Ordering::Relaxed);
                    let mut q = MOVES.lock();
                    q.push_back(t);
                    while q.front().is_some_and(|f| t - *f > 250) {
                        q.pop_front();
                    }
                    if q.len() >= 3 {
                        q.clear();
                        drop(q);
                        interrupt("pointer");
                    }
                }
                _ => {}
            }
        }
    }
    CallNextHookEx(None, code, w, l)
}

/// Starts the hook thread. Hook callbacks must return fast, so they only flip atomics and send.
pub fn start(tx: Sender<HookEvent>) {
    let _ = TX.set(tx);
    std::thread::Builder::new()
        .name("jarvis-hooks".into())
        .spawn(|| unsafe {
            let inst = GetModuleHandleW(None).ok().map(|m| HINSTANCE(m.0));
            let kb = SetWindowsHookExW(WH_KEYBOARD_LL, Some(kb_proc), inst, 0);
            let ms = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), inst, 0);
            let ok = kb.is_ok() && ms.is_ok();
            HOOKS_OK.store(ok, Ordering::SeqCst);
            if ok {
                crate::util::info("hooks", "keyboard and mouse hooks installed");
            } else {
                crate::util::error("hooks", format!("hooks failed: keyboard {:?}, mouse {:?}; takeover detection is off", kb.err(), ms.err()));
            }
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            HOOKS_OK.store(false, Ordering::SeqCst);
        })
        .expect("hook thread");
}

/// Quiet periods after the owner's own input, by kind: a key (they may still be typing) 2 s, a
/// click 1.5 s, the wheel 1 s, pointer movement 0.7 s.
const QUIET: [(&AtomicU64, u64, &str); 4] = [(&LAST_KEY_MS, 2000, "keyboard"), (&LAST_CLICK_MS, 1500, "click"), (&LAST_WHEEL_MS, 1000, "scroll"), (&LAST_MOVE_MS, 700, "pointer")];

/// None when every kind of input has been quiet for its period; else the kind still settling.
pub fn not_quiet() -> Option<&'static str> {
    let t = now();
    QUIET.iter().find(|(at, ms, _)| t.saturating_sub(at.load(Ordering::Relaxed)) < *ms).map(|q| q.2)
}
