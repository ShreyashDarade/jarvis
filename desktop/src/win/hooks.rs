//! Low-level keyboard and mouse hooks: the human always wins.
//!
//! Listen-only (events are passed on), except two global shortcuts that are swallowed:
//! Ctrl+Shift+Space summons Jarvis and Ctrl+Alt+K kills it. Events Jarvis injected carry TAG and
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
pub static UI_HWND: AtomicIsize = AtomicIsize::new(0);
static LAST_ESC: AtomicU64 = AtomicU64::new(0);
static MOVES: Mutex<VecDeque<u64>> = Mutex::new(VecDeque::new());

#[derive(Debug, Clone, Copy)]
pub enum HookEvent {
    Interrupt(&'static str),
    EscTwice,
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
            if vk == VK_K && ctrl && down(VK_MENU) {
                emit(HookEvent::Kill);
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
                WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN => interrupt("click"),
                WM_MOUSEWHEEL | WM_MOUSEHWHEEL => interrupt("scroll"),
                WM_MOUSEMOVE => {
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

pub fn idle_ms() -> u64 {
    now().saturating_sub(LAST_INPUT_MS.load(Ordering::Relaxed))
}
