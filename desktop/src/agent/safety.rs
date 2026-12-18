//! The safety gate, enforced in code below the model. Order:
//! 1. Mode: guide never acts; dry run plans only.
//! 2. Hard deny: destructive commands in typed text or `run`; input into shells, system dialogs and
//!    password managers; typing into password fields; system shortcuts that leave the app.
//! 3. Policy chosen once at setup: consequential actions (send, delete, pay, install, close) and
//!    running commands are allowed or skipped. Jarvis never asks during a task.
use super::dsl::{Cmd, Sys};
use crate::win::control;
use crate::settings::{Mode, Policy};
use regex::Regex;
use std::sync::OnceLock;

#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    Allow,
    Deny(String),
    Plan,
}

pub const BLOCKED_PROCESSES: &[&str] = &[
    "cmd.exe", "powershell.exe", "pwsh.exe", "powershell_ise.exe", "windowsterminal.exe", "wt.exe", "conhost.exe", "openconsole.exe", "wsl.exe",
    "bash.exe", "mintty.exe", "wscript.exe", "cscript.exe", "mshta.exe", "regedit.exe", "mmc.exe", "taskmgr.exe", "consent.exe",
    "credentialuibroker.exe", "lockapp.exe", "1password.exe", "bitwarden.exe", "keepass.exe", "keepassxc.exe", "lastpass.exe",
    "dashlane.exe", "nordpass.exe", "proton pass.exe", "protonpass.exe", "enpass.exe", "roboform.exe", "keeper.exe",
];

fn deny_text() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(
            r"(?ix)
            \brm\s+-[a-z]*[rf]|\bsudo\b|\bmkfs\b|\bdd\s+if=|
            \bformat(\.com)?\s+[a-z]:|\bdiskpart\b|\b(del|erase)\s+(/[a-z]\s+)*[a-z]:\\|\b(rd|rmdir)\s+/s|
            \bshutdown\b|\bstop-computer\b|\brestart-computer\b|\bbcdedit\b|\bvssadmin\b|\bwbadmin\b|
            \breg(\.exe)?\s+delete\b|\bremove-item\b.*-recurse.*([a-z]:\\|~)|\bset-mppreference\b|\bdisable(-|\s)?(windows)?defender|
            \b(iex|invoke-expression)\b|-enc(odedcommand)?\s|\bcipher\s+/w|\bclear-disk\b|\bformat-volume\b|\btakeown\b|\bicacls\b.*/grant|
            \bnet\s+user\b.*/add|\bcertutil\b.*-urlcache|\bschtasks\b.*/create|\bbitsadmin\b",
        )
        .unwrap()
    })
}

fn risky_name() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r"(?i)\b(send|reply all|forward|delete|remove|discard|erase|empty (recycle|trash)|pay|payment|purchase|buy|checkout|check out|place order|order now|subscribe|submit|post|publish|tweet|transfer|withdraw|uninstall|install|format|reset|deactivate|close account|sign out|log ?out|merge|deploy)\b").unwrap()
    })
}

fn message_field() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"(?i)\b(message|reply|comment|chat|post|tweet|email|e-mail|compose|to|subject|write)\b").unwrap())
}

/// File names that usually hold secrets. Their contents go to the model only if setup allowed it.
pub fn secret_name(name: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r"(?i)(^|[\\/])\.env(\.|$)|(\.pem|\.pfx|\.p12|\.kdbx|\.key|\.ppk)$|id_rsa|id_ed25519|credential|secret|passw(or)?d|api[ _-]?key|[_-]keys?(\.|$)|wallet|seed|recovery|backup.?code|token")
            .unwrap()
    })
    .is_match(name)
}

const SCRIPT_EXT: &[&str] = &["bat", "cmd", "ps1", "psm1", "vbs", "vbe", "js", "jse", "wsf", "wsh", "hta", "reg", "lnk", "scr", "exe", "msi", "com", "pif"];

/// Checks for the direct Windows commands that hold whatever the policy says.
fn sys_hard(s: &Sys, policy: Policy) -> Option<String> {
    let path_of = |p: &str| control::resolve(p);
    let guard_change = |p: &str| -> Option<String> {
        let path = path_of(p);
        control::protected(&path).then(|| format!("{} is a system or protected location; Jarvis never changes it", path.display()))
    };
    match s {
        Sys::FileRead { path } | Sys::FileList { path } => {
            let p = path_of(path);
            if !policy.send_sensitive_windows && secret_name(&p.to_string_lossy()) {
                return Some(format!("{} looks like it holds secrets, and setup chose not to send such content", p.display()));
            }
            None
        }
        Sys::FileWrite { path, text, .. } => {
            let p = path_of(path);
            let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
            if SCRIPT_EXT.contains(&ext.as_str()) && !policy.allow_commands {
                return Some(format!("writing a .{ext} file creates something runnable, and setup turned commands off"));
            }
            if let Some(r) = deny_typed(text) {
                return Some(r);
            }
            guard_change(path)
        }
        Sys::FileMkdir { path } | Sys::FileDelete { path } => guard_change(path),
        Sys::FileCopy { to, .. } => guard_change(to),
        Sys::FileMove { from, to } => guard_change(from).or_else(|| guard_change(to)),
        Sys::Kill { name } => control::critical(name).then(|| format!("{name} is part of Windows or Jarvis and is never ended")),
        _ => None,
    }
}

/// Direct commands that change or remove the owner's things: allowed only if setup allowed them.
fn sys_consequential(s: &Sys) -> Option<String> {
    match s {
        Sys::WinState { op: control::WinOp::Close, .. } => Some("closes a window (unsaved work could be lost)".into()),
        Sys::FileDelete { .. } => Some("deletes files (to the Recycle Bin)".into()),
        Sys::FileMove { .. } => Some("moves or renames files".into()),
        Sys::FileWrite { path, append: false, .. } if control::resolve(path).exists() => Some("overwrites an existing file".into()),
        Sys::Kill { .. } => Some("ends a running program".into()),
        Sys::Lock => Some("locks the PC".into()),
        _ => None,
    }
}

pub fn deny_typed(text: &str) -> Option<String> {
    deny_text().is_match(text).then(|| "the text contains a destructive system command".to_string())
}

pub fn blocked_process(p: &str) -> bool {
    BLOCKED_PROCESSES.contains(&p.to_lowercase().as_str())
}

fn canon(keys: &[String]) -> Vec<String> {
    let mut v: Vec<String> = keys
        .iter()
        .map(|k| match k.as_str() {
            "control" => "ctrl".into(),
            "option" => "alt".into(),
            "return" => "enter".into(),
            "windows" | "cmd" | "meta" | "super" => "win".into(),
            "del" => "delete".into(),
            "esc" => "escape".into(),
            other => other.to_string(),
        })
        .collect();
    v.sort();
    v
}

fn is(keys: &[String], want: &[&str]) -> bool {
    let mut w: Vec<String> = want.iter().map(|s| s.to_string()).collect();
    w.sort();
    canon(keys) == w
}

/// Where an action lands.
pub struct Where<'a> {
    pub process: &'a str,
    /// (role, name) of the control under the action.
    pub element: Option<(&'a str, &'a str)>,
    /// Name of the field the last typing went into.
    pub last_field: Option<&'a str>,
    pub typed_since_click: bool,
}

pub fn assess(cmd: &Cmd, mode: Mode, policy: Policy, w: &Where) -> Verdict {
    // Reading files can send secrets to the model, so it is checked even though it does not act.
    if let Cmd::Sys(s) = cmd {
        if let Some(r) = sys_hard(s, policy) {
            return Verdict::Deny(r);
        }
    }
    if !cmd.acts() {
        return Verdict::Allow;
    }
    if mode == Mode::Guide {
        return Verdict::Deny("guide mode never acts".into());
    }
    // Hard denials hold in every mode, dry run included, so a plan never shows them as allowed.
    match cmd {
        Cmd::Type { text } | Cmd::TypeEl { text, .. } | Cmd::SetEl { text, .. } | Cmd::Paste { text } => {
            if let Some(r) = deny_typed(text) {
                return Verdict::Deny(r);
            }
        }
        Cmd::Run { command } => {
            if let Some(r) = deny_typed(command) {
                return Verdict::Deny(r);
            }
        }
        _ => {}
    }
    if !matches!(cmd, Cmd::Open { .. } | Cmd::Run { .. } | Cmd::Sys(_)) && blocked_process(w.process) {
        return Verdict::Deny(format!("input into {} is not allowed (shells, system dialogs and password managers are off limits)", w.process));
    }
    if matches!(w.element, Some((_, "(password)"))) && matches!(cmd, Cmd::Type { .. } | Cmd::TypeEl { .. } | Cmd::SetEl { .. } | Cmd::Paste { .. }) {
        return Verdict::Deny("Jarvis never types into password fields".into());
    }
    if let Cmd::Press { keys } = cmd {
        if is(keys, &["ctrl", "alt", "delete"]) || is(keys, &["ctrl", "shift", "escape"]) || is(keys, &["alt", "tab"]) {
            return Verdict::Deny("that shortcut reaches the system, not the app".into());
        }
    }
    if mode == Mode::DryRun {
        return Verdict::Plan;
    }
    let mut reason: Option<String> = None;
    match cmd {
        Cmd::Run { .. } => reason = Some("runs a command on this PC".into()),
        Cmd::Press { keys } => {
            let close: [&[&str]; 4] = [&["alt", "f4"], &["ctrl", "w"], &["ctrl", "q"], &["ctrl", "shift", "w"]];
            let send: [&[&str]; 2] = [&["ctrl", "enter"], &["alt", "s"]];
            let sys: [&[&str]; 3] = [&["win", "r"], &["win", "l"], &["win", "x"]];
            if close.iter().any(|c| is(keys, c)) {
                reason = Some("closes a window or tab (unsaved work could be lost)".into());
            } else if send.iter().any(|c| is(keys, c)) {
                reason = Some("probably sends a message".into());
            } else if sys.iter().any(|c| is(keys, c)) {
                reason = Some("opens Run, locks the PC or opens the system menu".into());
            } else if is(keys, &["shift", "delete"]) || (is(keys, &["delete"]) && w.process == "explorer.exe") {
                reason = Some("deletes files".into());
            } else if is(keys, &["enter"]) && w.typed_since_click {
                if let Some(f) = w.last_field {
                    if message_field().is_match(f) && !f.to_lowercase().contains("search") {
                        reason = Some(format!("submits \"{}\"", crate::util::clip(f, 40)));
                    }
                }
            }
        }
        Cmd::Click { .. } | Cmd::ClickEl { .. } => {
            if let Some((_, name)) = w.element {
                if risky_name().is_match(name) {
                    reason = Some(format!("clicks \"{}\"", crate::util::clip(name, 50)));
                }
            }
        }
        Cmd::Sys(s) => reason = sys_consequential(s),
        Cmd::Hold { keys, .. } => {
            if keys.iter().any(|k| matches!(k.as_str(), "win" | "windows")) && keys.iter().any(|k| k == "l") {
                reason = Some("locks the PC".into());
            }
        }
        _ => {}
    }
    if let Some(r) = reason {
        let allowed = if matches!(cmd, Cmd::Run { .. }) { policy.allow_commands } else { policy.allow_consequential };
        if !allowed {
            let hint = if matches!(cmd, Cmd::Run { .. }) { " Use the file, window, clip, volume, processes or open commands instead; they need no shell." } else { "" };
            return Verdict::Deny(format!("skipped: it {r}, and setup did not allow that.{hint}"));
        }
    }
    Verdict::Allow
}
