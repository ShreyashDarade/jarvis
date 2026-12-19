//! Code the model writes, run in the sandbox (a low-integrity process in a job object: it cannot
//! change the owner's files, is killed after 30 s and capped at 512 MB), and tools the model
//! makes at run time: a named script saved in `%LOCALAPPDATA%\Jarvis\tools` and run later with
//! arguments, in the same sandbox.
use crate::util::{clip, data_dir};
use crate::win::sandbox;
use anyhow::{anyhow, Result};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

/// One sandbox run at a time (the sandbox's pipes must not leak into a second child).
static ONE: Mutex<()> = Mutex::new(());

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Tool {
    pub name: String,
    pub lang: String,
    pub source: String,
    pub description: String,
}

pub fn lang_ok(l: &str) -> Option<&'static str> {
    match l.to_lowercase().as_str() {
        "python" | "py" => Some("python"),
        "powershell" | "ps" | "ps1" | "pwsh" => Some("powershell"),
        _ => None,
    }
}

/// Runs `source` in a fresh sandbox folder. Blocking.
pub fn run_code(lang: &str, source: &str, args: &[String]) -> Result<String> {
    let lang = lang_ok(lang).ok_or_else(|| anyhow!("code runs python or powershell"))?;
    let _one = ONE.lock();
    let id = format!("run{}", crate::util::now_ms());
    let dir = sandbox::workdir(&id)?;
    let (program, mut argv) = match lang {
        "python" => {
            let py = sandbox::find_python().ok_or_else(|| anyhow!("no Python is installed on this PC; use powershell"))?;
            std::fs::write(dir.join("main.py"), source)?;
            (py, vec!["-I".to_string(), "main.py".to_string()])
        }
        _ => {
            // A BOM keeps non-ASCII text intact in Windows PowerShell 5.
            let mut bytes = vec![0xEF, 0xBB, 0xBF];
            bytes.extend_from_slice(source.as_bytes());
            std::fs::write(dir.join("main.ps1"), bytes)?;
            let ps = std::path::PathBuf::from(std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into())).join("System32\\WindowsPowerShell\\v1.0\\powershell.exe");
            (ps, vec!["-NoProfile".into(), "-NonInteractive".into(), "-ExecutionPolicy".into(), "Bypass".into(), "-File".into(), "main.ps1".into()])
        }
    };
    argv.extend(args.iter().cloned());
    let out = sandbox::run(&program, &argv, &dir, 30, 512);
    let files: Vec<String> = std::fs::read_dir(&dir).map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().to_string()).filter(|n| n != "main.py" && n != "main.ps1").collect()).unwrap_or_default();
    let out = out?;
    let mut s = format!("exit {}{} in {} ms", out.code, if out.timed_out { " (stopped after 30 s)" } else { "" }, out.ms);
    if !out.stdout.trim().is_empty() {
        s.push_str(&format!("\noutput:\n{}", clip(out.stdout.trim(), 4000)));
    }
    if !out.stderr.trim().is_empty() {
        s.push_str(&format!("\nerrors:\n{}", clip(out.stderr.trim(), 1500)));
    }
    if !files.is_empty() {
        s.push_str(&format!("\nfiles it made (in {}): {}", dir.display(), files.join(", ")));
    }
    Ok(s)
}

fn tools_dir() -> std::path::PathBuf {
    let d = data_dir().join("tools");
    let _ = std::fs::create_dir_all(&d);
    d
}

fn safe_name(n: &str) -> Option<String> {
    let n = n.trim().to_lowercase();
    (!n.is_empty() && n.len() <= 40 && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')).then_some(n)
}

pub fn make(name: &str, lang: &str, source: &str, description: &str) -> Result<String> {
    let name = safe_name(name).ok_or_else(|| anyhow!("a tool name uses letters, digits, - and _ (at most 40)"))?;
    let lang = lang_ok(lang).ok_or_else(|| anyhow!("a tool is python or powershell"))?;
    if source.trim().is_empty() || source.len() > 20_000 {
        return Err(anyhow!("a tool needs source code (at most 20 000 characters)"));
    }
    let t = Tool { name: name.clone(), lang: lang.into(), source: source.into(), description: clip(description.trim(), 200) };
    std::fs::write(tools_dir().join(format!("{name}.json")), serde_json::to_string_pretty(&t)?)?;
    Ok(format!("tool \"{name}\" saved; run it with: tool {name} \"arguments\""))
}

pub fn list() -> Vec<Tool> {
    let mut v: Vec<Tool> = std::fs::read_dir(tools_dir())
        .map(|rd| rd.flatten().filter_map(|e| std::fs::read_to_string(e.path()).ok()).filter_map(|t| serde_json::from_str(&t).ok()).collect())
        .unwrap_or_default();
    v.sort_by(|a: &Tool, b: &Tool| a.name.cmp(&b.name));
    v
}

pub fn get(name: &str) -> Option<Tool> {
    let n = safe_name(name)?;
    std::fs::read_to_string(tools_dir().join(format!("{n}.json"))).ok().and_then(|t| serde_json::from_str(&t).ok())
}

pub fn delete(name: &str) -> bool {
    safe_name(name).map(|n| std::fs::remove_file(tools_dir().join(format!("{n}.json"))).is_ok()).unwrap_or(false)
}

/// One line per tool for the model's prompt.
pub fn summary() -> String {
    list().iter().map(|t| format!("{} ({}): {}", t.name, t.lang, t.description)).collect::<Vec<_>>().join("; ")
}
