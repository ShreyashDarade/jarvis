//! Mouse and keyboard through SendInput. Every event carries TAG in dwExtraInfo so the hooks can
//! tell Jarvis's input from the user's. Anything held is tracked and released on every exit path.
use super::sys::{virtual_rect, cursor};
use crate::settings::Speed;
use anyhow::{anyhow, Result};
use std::time::{Duration, Instant};
use windows::Win32::UI::Input::KeyboardAndMouse::*;

pub const TAG: usize = 0x4A52_5653; // "JRVS"

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Btn {
    Left,
    Right,
    Middle,
}

pub struct Pace {
    pub glide_ms: u64,
    pub dwell_ms: u64,
    pub type_gap_ms: u64,
}

pub fn pace(s: Speed) -> Pace {
    match s {
        Speed::Deliberate => Pace { glide_ms: 420, dwell_ms: 220, type_gap_ms: 28 },
        Speed::Balanced => Pace { glide_ms: 140, dwell_ms: 40, type_gap_ms: 12 },
        Speed::Fast => Pace { glide_ms: 0, dwell_ms: 8, type_gap_ms: 6 },
    }
}

/// Called between steps. Returns Err when the user took over or stopped the task.
pub type Check<'a> = &'a dyn Fn() -> Result<()>;
/// Reports the agent cursor position for the overlay.
pub type Report<'a> = &'a dyn Fn(i32, i32);

fn send(inputs: &[INPUT]) -> Result<()> {
    let n = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    if n as usize != inputs.len() {
        return Err(anyhow!("Windows blocked the input (the target may be running as administrator)"));
    }
    Ok(())
}

fn mouse(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: TAG } },
    }
}

fn abs(x: i32, y: i32) -> INPUT {
    let v = virtual_rect();
    let nx = ((x - v.left) as i64 * 65535 / (v.w() - 1).max(1) as i64) as i32;
    let ny = ((y - v.top) as i64 * 65535 / (v.h() - 1).max(1) as i64) as i32;
    mouse(MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK, nx, ny, 0)
}

fn sleep(ms: u64) {
    if ms > 0 {
        std::thread::sleep(Duration::from_millis(ms));
    }
}

/// Moves the pointer, gliding when the pace asks for it.
pub fn move_to(x: i32, y: i32, p: &Pace, check: Check, report: Report) -> Result<()> {
    let (sx, sy) = cursor();
    if p.glide_ms == 0 || (sx == x && sy == y) {
        report(x, y);
        return send(&[abs(x, y)]);
    }
    let dist = (((x - sx).pow(2) + (y - sy).pow(2)) as f64).sqrt();
    let ms = (p.glide_ms as f64 * (0.45 + (dist / 1400.0).min(1.0) * 0.55)) as u64;
    let start = Instant::now();
    loop {
        check()?;
        let t = (start.elapsed().as_millis() as f64 / ms.max(1) as f64).min(1.0);
        let e = 1.0 - (1.0 - t).powi(3);
        let cx = sx + ((x - sx) as f64 * e).round() as i32;
        let cy = sy + ((y - sy) as f64 * e).round() as i32;
        send(&[abs(cx, cy)])?;
        report(cx, cy);
        if t >= 1.0 {
            return Ok(());
        }
        sleep(8);
    }
}

fn down_up(b: Btn) -> (MOUSE_EVENT_FLAGS, MOUSE_EVENT_FLAGS) {
    match b {
        Btn::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
        Btn::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
        Btn::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
    }
}

#[derive(Default)]
pub struct Held {
    keys: Vec<VIRTUAL_KEY>,
    buttons: Vec<Btn>,
}

impl Held {
    pub fn press_button(&mut self, b: Btn) -> Result<()> {
        send(&[mouse(down_up(b).0, 0, 0, 0)])?;
        self.buttons.push(b);
        Ok(())
    }
    pub fn release_button(&mut self, b: Btn) -> Result<()> {
        self.buttons.retain(|x| *x != b);
        send(&[mouse(down_up(b).1, 0, 0, 0)])
    }
    pub fn hold_key(&mut self, vk: VIRTUAL_KEY) -> Result<()> {
        send(&[key(vk, false)])?;
        self.keys.push(vk);
        Ok(())
    }
    pub fn release_key(&mut self, vk: VIRTUAL_KEY) -> Result<()> {
        self.keys.retain(|k| *k != vk);
        send(&[key(vk, true)])
    }
    /// What Jarvis is holding down right now, for the model's state line.
    pub fn names(&self) -> Vec<String> {
        let mut v: Vec<String> = self.keys.iter().map(|k| key_name(*k)).collect();
        v.extend(self.buttons.iter().map(|b| format!("{b:?} mouse button").to_lowercase()));
        v
    }
    /// Releases everything Jarvis holds. Safe to call any number of times.
    pub fn release_all(&mut self) {
        for b in std::mem::take(&mut self.buttons) {
            let _ = send(&[mouse(down_up(b).1, 0, 0, 0)]);
        }
        for k in std::mem::take(&mut self.keys).into_iter().rev() {
            let _ = send(&[key(k, true)]);
        }
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.release_all();
    }
}

pub fn click(x: i32, y: i32, b: Btn, count: u8, p: &Pace, check: Check, report: Report, held: &mut Held) -> Result<()> {
    move_to(x, y, p, check, report)?;
    sleep(p.dwell_ms);
    check()?;
    let (d, u) = down_up(b);
    for i in 0..count.max(1) {
        held.buttons.push(b);
        send(&[mouse(d, 0, 0, 0)])?;
        sleep(12);
        held.buttons.retain(|x| *x != b);
        send(&[mouse(u, 0, 0, 0)])?;
        if i + 1 < count {
            sleep(45);
        }
    }
    Ok(())
}

pub fn drag(x1: i32, y1: i32, x2: i32, y2: i32, p: &Pace, check: Check, report: Report, held: &mut Held) -> Result<()> {
    move_to(x1, y1, p, check, report)?;
    sleep(p.dwell_ms.max(30));
    held.press_button(Btn::Left)?;
    sleep(40);
    let slow = Pace { glide_ms: p.glide_ms.max(180), dwell_ms: 0, type_gap_ms: 0 };
    let r = move_to(x2, y2, &slow, check, report);
    sleep(40);
    held.release_button(Btn::Left)?;
    r
}

/// dy > 0 scrolls down. Units are wheel notches.
pub fn scroll(x: i32, y: i32, dy: i32, dx: i32, p: &Pace, check: Check, report: Report) -> Result<()> {
    move_to(x, y, &Pace { glide_ms: p.glide_ms / 2, dwell_ms: 0, type_gap_ms: 0 }, check, report)?;
    let steps = dy.abs().max(dx.abs()).clamp(1, 60);
    for _ in 0..steps {
        check()?;
        if dy != 0 {
            send(&[mouse(MOUSEEVENTF_WHEEL, 0, 0, -dy.signum() * 120)])?;
        }
        if dx != 0 {
            send(&[mouse(MOUSEEVENTF_HWHEEL, 0, 0, dx.signum() * 120)])?;
        }
        sleep(p.type_gap_ms.max(14));
    }
    Ok(())
}

fn extended(vk: VIRTUAL_KEY) -> bool {
    matches!(vk, VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_HOME | VK_END | VK_PRIOR | VK_NEXT | VK_INSERT | VK_DELETE | VK_RCONTROL | VK_RMENU | VK_LWIN | VK_RWIN | VK_APPS | VK_DIVIDE)
}

fn key(vk: VIRTUAL_KEY, up: bool) -> INPUT {
    let scan = unsafe { MapVirtualKeyW(vk.0 as u32, MAPVK_VK_TO_VSC) } as u16;
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    if extended(vk) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: TAG } } }
}

/// Key names the model may use: "enter", "ctrl", "f5", "a", "pagedown", "=", ...
pub fn vk_named(name: &str) -> Option<VIRTUAL_KEY> {
    let n = name.trim().to_lowercase();
    let vk = match n.as_str() {
        "enter" | "return" => VK_RETURN,
        "tab" => VK_TAB,
        "esc" | "escape" => VK_ESCAPE,
        "space" | "spacebar" => VK_SPACE,
        "backspace" | "back" => VK_BACK,
        "delete" | "del" => VK_DELETE,
        "insert" | "ins" => VK_INSERT,
        "home" => VK_HOME,
        "end" => VK_END,
        "pageup" | "pgup" | "page_up" => VK_PRIOR,
        "pagedown" | "pgdn" | "page_down" => VK_NEXT,
        "up" | "arrowup" => VK_UP,
        "down" | "arrowdown" => VK_DOWN,
        "left" | "arrowleft" => VK_LEFT,
        "right" | "arrowright" => VK_RIGHT,
        "ctrl" | "control" => VK_LCONTROL,
        "shift" => VK_LSHIFT,
        "alt" | "option" => VK_LMENU,
        "win" | "windows" | "cmd" | "meta" | "super" => VK_LWIN,
        "capslock" => VK_CAPITAL,
        "printscreen" | "prtsc" => VK_SNAPSHOT,
        "menu" | "apps" | "contextmenu" => VK_APPS,
        "plus" => VK_OEM_PLUS,
        "minus" => VK_OEM_MINUS,
        "=" | "equals" => VK_OEM_PLUS,
        "-" => VK_OEM_MINUS,
        "comma" | "," => VK_OEM_COMMA,
        "period" | "." | "dot" => VK_OEM_PERIOD,
        "slash" | "/" => VK_OEM_2,
        "backtick" | "`" => VK_OEM_3,
        "semicolon" | ";" => VK_OEM_1,
        "quote" | "'" => VK_OEM_7,
        "[" | "bracketleft" => VK_OEM_4,
        "]" | "bracketright" => VK_OEM_6,
        "\\" | "backslash" => VK_OEM_5,
        "volumeup" => VK_VOLUME_UP,
        "volumedown" => VK_VOLUME_DOWN,
        "mute" | "volumemute" => VK_VOLUME_MUTE,
        "playpause" | "play" | "pause" => VK_MEDIA_PLAY_PAUSE,
        "nexttrack" | "next" => VK_MEDIA_NEXT_TRACK,
        "prevtrack" | "previous" | "prev" => VK_MEDIA_PREV_TRACK,
        "stopmedia" | "mediastop" => VK_MEDIA_STOP,
        "rctrl" | "rightctrl" => VK_RCONTROL,
        "rshift" | "rightshift" => VK_RSHIFT,
        "ralt" | "rightalt" | "altgr" => VK_RMENU,
        "rwin" => VK_RWIN,
        "numlock" => VK_NUMLOCK,
        "scrolllock" => VK_SCROLL,
        "pausebreak" | "break" => VK_PAUSE,
        "browserback" => VK_BROWSER_BACK,
        "browserforward" => VK_BROWSER_FORWARD,
        "browserrefresh" => VK_BROWSER_REFRESH,
        "browserhome" => VK_BROWSER_HOME,
        // Symbols as models write them for Calculator and arithmetic: the numeric-pad keys type the
        // same characters in a text field.
        "multiply" | "numpad*" | "*" | "×" | "times" => VK_MULTIPLY,
        "add" | "numpad+" | "+" => VK_ADD,
        "÷" => VK_DIVIDE,
        "subtract" | "numpad-" => VK_SUBTRACT,
        "divide" | "numpad/" => VK_DIVIDE,
        "decimal" | "numpad." => VK_DECIMAL,
        _ => {
            if let Some(d) = n.strip_prefix("numpad").or_else(|| n.strip_prefix("num")).and_then(|d| d.parse::<u16>().ok()) {
                if d <= 9 {
                    return Some(VIRTUAL_KEY(VK_NUMPAD0.0 + d));
                }
            }
            if let Some(num) = n.strip_prefix('f').and_then(|d| d.parse::<u16>().ok()) {
                if (1..=24).contains(&num) {
                    return Some(VIRTUAL_KEY(VK_F1.0 + num - 1));
                }
            }
            let mut cs = n.chars();
            match (cs.next(), cs.next()) {
                (Some(c), None) if c.is_ascii_alphanumeric() => VIRTUAL_KEY(c.to_ascii_uppercase() as u16),
                _ => return None,
            }
        }
    };
    Some(vk)
}

/// A readable name for a key Jarvis holds.
pub fn key_name(vk: VIRTUAL_KEY) -> String {
    for n in ["shift", "ctrl", "alt", "win", "lshift", "rshift", "lctrl", "rctrl", "lalt", "ralt", "space", "enter", "tab", "up", "down", "left", "right"] {
        if vk_named(n) == Some(vk) {
            return n.to_string();
        }
    }
    match vk.0 {
        0x30..=0x39 | 0x41..=0x5A => ((vk.0 as u8) as char).to_ascii_lowercase().to_string(),
        v => format!("key 0x{v:02x}"),
    }
}

pub fn is_modifier(vk: VIRTUAL_KEY) -> bool {
    matches!(vk, VK_LCONTROL | VK_LSHIFT | VK_LMENU | VK_LWIN | VK_CONTROL | VK_SHIFT | VK_MENU | VK_RWIN)
}

/// Presses a chord such as ctrl+shift+t: modifiers down, key tap, modifiers up in reverse.
pub fn chord(keys: &[VIRTUAL_KEY], held: &mut Held) -> Result<()> {
    let (mods, rest): (Vec<_>, Vec<_>) = keys.iter().partition(|k| is_modifier(**k));
    for m in &mods {
        held.hold_key(*m)?;
    }
    let r = (|| -> Result<()> {
        for k in &rest {
            send(&[key(*k, false)])?;
            sleep(10);
            send(&[key(*k, true)])?;
        }
        if rest.is_empty() {
            sleep(30);
        }
        Ok(())
    })();
    held.release_all();
    r
}

/// Types literal text one UTF-16 unit at a time, checking for the user between characters.
pub fn type_text(text: &str, p: &Pace, check: Check) -> Result<()> {
    for _ in 0..40 {
        if !super::sys::user_modifiers_down() {
            break;
        }
        sleep(25);
    }
    if super::sys::user_modifiers_down() {
        return Err(anyhow!("a modifier key is held down; release Shift, Ctrl, Alt and Win first"));
    }
    for unit in text.encode_utf16() {
        check()?;
        match unit {
            0x0A => {
                send(&[key(VK_RETURN, false), key(VK_RETURN, true)])?;
            }
            0x09 => {
                send(&[key(VK_TAB, false), key(VK_TAB, true)])?;
            }
            0x0D => continue,
            u => {
                let mk = |f| INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(0), wScan: u, dwFlags: f, time: 0, dwExtraInfo: TAG } },
                };
                send(&[mk(KEYEVENTF_UNICODE), mk(KEYEVENTF_UNICODE | KEYEVENTF_KEYUP)])?;
            }
        }
        sleep(p.type_gap_ms);
    }
    Ok(())
}
