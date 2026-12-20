//! Start Menu apps: read once at startup, matched by name with tolerance for mishearing, opened
//! through the shell. Links and folders open with their default handler.
use serde::{Deserialize, Serialize};
use std::os::windows::process::CommandExt;
use windows::core::HSTRING;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StartApp {
    #[serde(rename = "Name")]
    pub name: String,
    #[serde(rename = "AppID")]
    pub app_id: String,
}

pub fn load() -> Vec<StartApp> {
    let out = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", "Get-StartApps | Select-Object Name,AppID | ConvertTo-Json -Compress"])
        .creation_flags(0x0800_0000)
        .output();
    let Ok(out) = out else { return Vec::new() };
    let text = String::from_utf8_lossy(&out.stdout);
    serde_json::from_str::<Vec<StartApp>>(text.trim()).unwrap_or_default()
}

fn norm(s: &str) -> String {
    s.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect()
}
fn skeleton(s: &str) -> String {
    let mut out = String::new();
    for c in norm(s).chars() {
        if !"aeiouy".contains(c) && !out.ends_with(c) {
            out.push(c);
        }
    }
    out
}

pub fn best_match<'a>(apps: &'a [StartApp], q: &str) -> Option<&'a StartApp> {
    let nq = norm(q);
    if nq.is_empty() {
        return None;
    }
    let sq = skeleton(q);
    let mut best: Option<(u32, &StartApp)> = None;
    for a in apps {
        let na = norm(&a.name);
        let score: u32 = if na == nq {
            100
        } else if na.starts_with(&nq) {
            85
        } else if na.contains(&nq) {
            70
        } else if !sq.is_empty() && skeleton(&a.name) == sq {
            65
        } else if sq.len() >= 3 && skeleton(&a.name).starts_with(&sq) {
            55
        } else {
            0
        };
        let score = score.saturating_sub((na.len() as u32).saturating_sub(nq.len() as u32).min(15));
        if score > 40 && best.map_or(true, |(s, _)| score > s) {
            best = Some((score, a));
        }
    }
    best.map(|(_, a)| a)
}

fn shell_open(target: &str) -> bool {
    unsafe { ShellExecuteW(None, &HSTRING::from("open"), &HSTRING::from(target), None, None, SW_SHOWNORMAL).0 as isize > 32 }
}

pub fn looks_like_url(t: &str) -> bool {
    let t = t.trim();
    t.starts_with("http://") || t.starts_with("https://") || t.starts_with("mailto:") || (!t.contains(' ') && t.contains('.') && t.split('.').last().is_some_and(|tld| (2..=6).contains(&tld.len()) && tld.chars().all(|c| c.is_ascii_alphabetic())))
}

/// Opens an app, link or folder. Returns what was opened.
pub fn open(apps: &[StartApp], target: &str) -> Result<String, String> {
    let t = target.trim().trim_matches('"');
    if let Some(page) = t.strip_prefix("ms-settings:") {
        if !page.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            return Err("not a Settings page".into());
        }
        return if shell_open(t) { Ok(format!("Settings ({page})")) } else { Err(format!("could not open {t}")) };
    }
    // Named shell folders: "shell:RecycleBinFolder", "shell:Downloads", "shell:Startup".
    if let Some(name) = t.strip_prefix("shell:") {
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == ' ') {
            return Err("not a named shell folder".into());
        }
        return if shell_open(t) { Ok(format!("the {name} folder")) } else { Err(format!("Windows has no folder {t}")) };
    }
    // A real path on disk wins over a link guess ("report.pdf" is a file, not a website).
    let looks_path = t.contains('\\') || t.contains('/') && !t.contains("://") || t.starts_with('~') || t.starts_with('%') || (t.len() > 2 && t.as_bytes()[1] == b':');
    let file_ext = std::path::Path::new(t).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    const DOC_EXT: &[&str] = &["pdf", "txt", "md", "doc", "docx", "xls", "xlsx", "xlsm", "ppt", "pptx", "csv", "png", "jpg", "jpeg", "gif", "bmp", "webp", "svg", "mp3", "wav", "mp4", "mkv", "mov", "zip", "7z", "rar", "json", "xml", "log", "rtf", "odt", "ods", "epub", "heic"];
    if looks_path || DOC_EXT.contains(&file_ext.as_str()) {
        let p = crate::win::control::resolve(t);
        if p.is_dir() {
            let s = p.to_string_lossy().to_string();
            return if shell_open(&s) { Ok(s) } else { Err(format!("could not open {s}")) };
        }
        if p.is_file() {
            const RUNNABLE: &[&str] = &["exe", "bat", "cmd", "ps1", "psm1", "vbs", "vbe", "js", "jse", "wsf", "wsh", "hta", "reg", "lnk", "scr", "msi", "com", "pif", "appref-ms", "url"];
            if RUNNABLE.contains(&file_ext.as_str()) {
                return Err("programs and scripts are opened by app name, not by path".into());
            }
            let s = p.to_string_lossy().to_string();
            return if shell_open(&s) { Ok(format!("{s} in its app")) } else { Err(format!("Windows has no app to open {s}")) };
        }
        if looks_path {
            return Err(format!("{} does not exist", p.display()));
        }
    }
    if looks_like_url(t) {
        let url = if t.contains("://") || t.starts_with("mailto:") { t.to_string() } else { format!("https://{t}") };
        if !(url.starts_with("http://") || url.starts_with("https://") || url.starts_with("mailto:")) {
            return Err("only web and mail links can be opened".into());
        }
        return if shell_open(&url) { Ok(url) } else { Err(format!("could not open {url}")) };
    }
    if (t.len() > 2 && t.as_bytes()[1] == b':') || t.starts_with("\\\\") {
        if std::path::Path::new(t).is_dir() {
            return if shell_open(t) { Ok(t.to_string()) } else { Err(format!("could not open {t}")) };
        }
        return Err("only folders can be opened by path; files open from their app".into());
    }
    let app = best_match(apps, t).ok_or_else(|| format!("no installed app matches \"{t}\""))?;
    if shell_open(&format!("shell:AppsFolder\\{}", app.app_id)) {
        Ok(app.name.clone())
    } else {
        Err(format!("Windows could not start {}", app.name))
    }
}
