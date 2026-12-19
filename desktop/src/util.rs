//! Shared helpers: data folder, time, logs, audit trail, random tokens.
//!
//! Logs live in `%LOCALAPPDATA%\Jarvis\logs`, one file per day:
//! - `jarvis-YYYY-MM-DD.log`: every stage (startup, providers, capture, controls, model calls,
//!   parsing, safety, approvals, takeovers, API requests, errors), one tagged line each.
//! - `actions-YYYY-MM-DD.log`: one line per click, key press, scroll, drag and typing action, with
//!   screen coordinates, target app, control, verdict, result and duration. Typed text is recorded
//!   by length only.
//! `audit.jsonl` keeps grants, approvals and task outcomes as JSON.
use parking_lot::Mutex;
use std::io::Write;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

static DIR: OnceLock<PathBuf> = OnceLock::new();
static WRITE: Mutex<()> = Mutex::new(());

/// `%LOCALAPPDATA%\Jarvis`: settings, encrypted keys, logs. Created on first use.
pub fn data_dir() -> &'static PathBuf {
    DIR.get_or_init(|| {
        // JARVIS_DATA_DIR points a second copy (for example a test run) at its own folder.
        let dir = match std::env::var_os("JARVIS_DATA_DIR") {
            Some(d) => PathBuf::from(d),
            None => std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("Jarvis"),
        };
        let _ = std::fs::create_dir_all(dir.join("logs"));
        dir
    })
}

pub fn logs_dir() -> PathBuf {
    data_dir().join("logs")
}

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Local wall-clock time: ("2026-12-18", "23:55:01.123").
pub fn stamp() -> (String, String) {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    (
        format!("{:04}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay),
        format!("{:02}:{:02}:{:02}.{:03}", t.wHour, t.wMinute, t.wSecond, t.wMilliseconds),
    )
}

fn append(path: PathBuf, line: &str) {
    let _g = WRITE.lock();
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{line}");
    }
}

/// Anything shaped like an API key or bearer token is cut out of log lines, whatever wrote them
/// (provider error bodies, command text, file names).
pub fn scrub(msg: &str) -> std::borrow::Cow<'_, str> {
    static R: OnceLock<regex::Regex> = OnceLock::new();
    let r = R.get_or_init(|| {
        regex::Regex::new(r"(sk-(ant-|or-|proj-)?[A-Za-z0-9_\-]{16,}|AIza[0-9A-Za-z_\-]{30,}|gsk_[A-Za-z0-9]{20,}|xai-[A-Za-z0-9]{20,}|(?i:bearer)\s+[A-Za-z0-9._\-]{20,}|gh[pousr]_[A-Za-z0-9]{30,})").unwrap()
    });
    r.replace_all(msg, "[key removed]")
}

fn write_log(file: &str, level: &str, stage: &str, msg: &str) {
    let (day, time) = stamp();
    let line = format!("{day} {time} {level:<5} [{stage}] {}", scrub(msg).replace('\n', " ⏎ "));
    #[cfg(debug_assertions)]
    eprintln!("{line}");
    append(logs_dir().join(format!("{file}-{day}.log")), &line);
}

pub fn info(stage: &str, msg: impl AsRef<str>) {
    write_log("jarvis", "INFO", stage, msg.as_ref());
}
pub fn warn(stage: &str, msg: impl AsRef<str>) {
    write_log("jarvis", "WARN", stage, msg.as_ref());
}
pub fn error(stage: &str, msg: impl AsRef<str>) {
    write_log("jarvis", "ERROR", stage, msg.as_ref());
}
pub fn debug(stage: &str, msg: impl AsRef<str>) {
    write_log("jarvis", "DEBUG", stage, msg.as_ref());
}
/// Back-compatible general log line.
pub fn log(msg: impl AsRef<str>) {
    info("app", msg);
}
/// One line per input action in `actions-YYYY-MM-DD.log` (and a copy in the main log).
pub fn action(msg: impl AsRef<str>) {
    write_log("actions", "ACT", "input", msg.as_ref());
    write_log("jarvis", "ACT", "input", msg.as_ref());
}

/// One JSON line per grant, approval and task outcome. Typed text is recorded by length only.
pub fn audit(v: serde_json::Value) {
    let mut v = v;
    if let Some(obj) = v.as_object_mut() {
        obj.insert("ts".into(), serde_json::json!(now_ms()));
    }
    append(data_dir().join("audit.jsonl"), &scrub(&v.to_string()));
}

/// Deletes log files older than `days`.
pub fn prune_logs(days: u64) {
    let cutoff = std::time::SystemTime::now() - std::time::Duration::from_secs(days * 86_400);
    if let Ok(rd) = std::fs::read_dir(logs_dir()) {
        for e in rd.flatten() {
            if e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t < cutoff) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

pub fn token() -> String {
    use rand::RngCore;
    let mut b = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(n).collect();
        out.push('…');
        out
    }
}
