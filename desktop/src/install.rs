//! Install, uninstall and update for this Windows user (no administrator rights, no services,
//! no drivers): the installer only copies `Jarvis.exe` into `%LOCALAPPDATA%\Programs\Jarvis`,
//! adds Start menu and desktop shortcuts and an entry in Settings > Apps, and checks that the
//! copy is byte-for-byte the file it came from. Uninstall removes exactly those things (and the
//! start-with-Windows entry); the owner's settings, keys and logs stay unless they ask to purge.
use anyhow::{anyhow, Result};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use windows::core::{Interface, HSTRING, PCWSTR};
use windows::Win32::System::Com::*;
use windows::Win32::System::Registry::*;
use windows::Win32::UI::Shell::*;

const UNINSTALL_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Jarvis";

pub fn install_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("Programs").join("Jarvis")
}

pub fn installed_exe() -> PathBuf {
    install_dir().join("Jarvis.exe")
}

fn current_exe() -> PathBuf {
    std::env::current_exe().unwrap_or_default()
}

/// True when this copy runs from the install folder.
pub fn installed() -> bool {
    let (a, b) = (current_exe(), installed_exe());
    a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

pub fn sha256_file(p: &Path) -> Result<String> {
    let bytes = std::fs::read(p)?;
    Ok(Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect())
}

fn start_menu() -> PathBuf {
    std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_default().join("Microsoft\\Windows\\Start Menu\\Programs\\Jarvis.lnk")
}
fn desktop_link() -> PathBuf {
    std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default().join("Desktop\\Jarvis.lnk")
}

fn shortcut(link: &Path, target: &Path, desc: &str) -> Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let sl: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        sl.SetPath(&HSTRING::from(target.as_os_str()))?;
        sl.SetWorkingDirectory(&HSTRING::from(target.parent().unwrap_or(Path::new("")).as_os_str()))?;
        sl.SetDescription(&HSTRING::from(desc))?;
        sl.SetIconLocation(&HSTRING::from(target.as_os_str()), 0)?;
        let pf: IPersistFile = sl.cast()?;
        if let Some(d) = link.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        pf.Save(&HSTRING::from(link.as_os_str()), true)?;
    }
    Ok(())
}

fn set_str(key: HKEY, name: &str, value: &str) -> Result<()> {
    let data: Vec<u16> = value.encode_utf16().chain(Some(0)).collect();
    let bytes = unsafe { std::slice::from_raw_parts(data.as_ptr() as *const u8, data.len() * 2) };
    unsafe { RegSetValueExW(key, &HSTRING::from(name), None, REG_SZ, Some(bytes)).ok()? };
    Ok(())
}
fn set_dword(key: HKEY, name: &str, v: u32) -> Result<()> {
    unsafe { RegSetValueExW(key, &HSTRING::from(name), None, REG_DWORD, Some(&v.to_le_bytes())).ok()? };
    Ok(())
}

fn uninstall_entry(exe: &Path, size_kb: u32) -> Result<()> {
    unsafe {
        let mut key = HKEY::default();
        RegCreateKeyExW(HKEY_CURRENT_USER, &HSTRING::from(UNINSTALL_KEY), None, PCWSTR::null(), REG_OPTION_NON_VOLATILE, KEY_WRITE, None, &mut key, None).ok()?;
        let q = format!("\"{}\"", exe.display());
        let r = (|| -> Result<()> {
            set_str(key, "DisplayName", "Jarvis")?;
            set_str(key, "DisplayVersion", crate::app::VERSION)?;
            set_str(key, "Publisher", "Jarvis")?;
            set_str(key, "DisplayIcon", &format!("{q},0"))?;
            set_str(key, "InstallLocation", &install_dir().display().to_string())?;
            set_str(key, "UninstallString", &format!("{q} --uninstall"))?;
            set_str(key, "QuietUninstallString", &format!("{q} --uninstall"))?;
            set_dword(key, "NoModify", 1)?;
            set_dword(key, "NoRepair", 1)?;
            set_dword(key, "EstimatedSize", size_kb)
        })();
        let _ = RegCloseKey(key);
        r
    }
}

/// Copies this exe into the install folder and registers it. Returns the installed path.
pub fn install(desktop: bool) -> Result<PathBuf> {
    let src = current_exe();
    let dst = installed_exe();
    std::fs::create_dir_all(install_dir())?;
    if !installed() {
        // A running older copy cannot be overwritten, but it can be renamed out of the way.
        if dst.exists() && std::fs::remove_file(&dst).is_err() {
            let old = dst.with_extension("old.exe");
            let _ = std::fs::remove_file(&old);
            std::fs::rename(&dst, &old)?;
        }
        std::fs::copy(&src, &dst)?;
        let (a, b) = (sha256_file(&src)?, sha256_file(&dst)?);
        if a != b {
            let _ = std::fs::remove_file(&dst);
            return Err(anyhow!("the copied file does not match the original (sha256 {a} vs {b})"));
        }
        crate::util::info("install", format!("copied to {} (sha256 {a})", dst.display()));
    }
    shortcut(&start_menu(), &dst, "Jarvis: tell your PC what to do")?;
    if desktop {
        shortcut(&desktop_link(), &dst, "Jarvis: tell your PC what to do")?;
    }
    let kb = (std::fs::metadata(&dst).map(|m| m.len()).unwrap_or(0) / 1024) as u32;
    uninstall_entry(&dst, kb)?;
    let checks = verify();
    crate::util::info("install", format!("installed for this user: {checks}"));
    Ok(dst)
}

/// What is in place right now, as one line (used after install and uninstall to check them).
pub fn verify() -> String {
    let key = unsafe {
        let mut k = HKEY::default();
        let ok = RegOpenKeyExW(HKEY_CURRENT_USER, &HSTRING::from(UNINSTALL_KEY), None, KEY_READ, &mut k).is_ok();
        if ok {
            let _ = RegCloseKey(k);
        }
        ok
    };
    format!(
        "program {}, Start menu {}, desktop {}, Apps entry {}, start with Windows {}",
        if installed_exe().exists() { "present" } else { "absent" },
        if start_menu().exists() { "present" } else { "absent" },
        if desktop_link().exists() { "present" } else { "absent" },
        if key { "present" } else { "absent" },
        if crate::win::tray::startup_enabled() { "on" } else { "off" }
    )
}

/// Removes what `install` added. The program folder is deleted a moment after this process
/// exits (a running exe cannot delete itself). `purge` also deletes settings, keys and logs.
pub fn uninstall(purge: bool) -> Result<String> {
    let _ = crate::win::tray::set_startup(false);
    let _ = std::fs::remove_file(start_menu());
    let _ = std::fs::remove_file(desktop_link());
    unsafe {
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(UNINSTALL_KEY));
    }
    let mut targets = vec![install_dir()];
    if purge {
        targets.push(crate::util::data_dir().clone());
    }
    let script = targets.iter().map(|d| format!("rmdir /s /q \"{}\"", d.display())).collect::<Vec<_>>().join(" & ");
    use std::os::windows::process::CommandExt;
    // cmd.exe reads its own quoting, so the command line goes to it verbatim.
    std::process::Command::new("cmd.exe")
        .raw_arg(format!("/d /c \"ping -n 3 127.0.0.1 >nul & {script}\""))
        .creation_flags(0x0800_0000)
        .spawn()?;
    let state = verify();
    crate::util::info("install", format!("uninstalled{}: {state} (program folder removed after exit)", if purge { " with data" } else { "" }));
    Ok(state)
}

// ---------- updates ----------

pub struct Update {
    pub version: String,
    pub url: String,
    pub sha256: Option<String>,
    pub notes: String,
}

fn newer(a: &str, b: &str) -> bool {
    let p = |s: &str| s.trim_start_matches('v').split('.').map(|x| x.chars().take_while(char::is_ascii_digit).collect::<String>().parse::<u64>().unwrap_or(0)).collect::<Vec<_>>();
    p(a) > p(b)
}

/// Asks the update address for the latest version. Ok(None) when this one is current.
pub async fn check(http: &reqwest::Client, url: &str) -> Result<Option<Update>> {
    let url = if url.trim().is_empty() { "https://api.github.com/repos/ShreyashDarade/jarvis/releases/latest" } else { url.trim() };
    if !url.starts_with("https://") {
        return Err(anyhow!("updates come only over https"));
    }
    let r = http.get(url).header("Accept", "application/vnd.github+json").timeout(std::time::Duration::from_secs(10)).send().await?;
    if r.status().as_u16() == 404 {
        return Err(anyhow!("the release address answered 404 (a private repository needs an update address in Settings)"));
    }
    let v: serde_json::Value = r.error_for_status()?.json().await?;
    // A GitHub release, or a plain manifest {"version", "url", "sha256", "notes"}.
    let (version, exe, sha, notes) = if let Some(tag) = v["tag_name"].as_str() {
        let assets = v["assets"].as_array().cloned().unwrap_or_default();
        let exe = assets.iter().find(|a| a["name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case("jarvis.exe"))).and_then(|a| a["browser_download_url"].as_str()).map(String::from);
        let body = v["body"].as_str().unwrap_or("").to_string();
        let sha = regex::Regex::new(r"(?i)\b([0-9a-f]{64})\b").ok().and_then(|re| re.captures(&body).map(|c| c[1].to_lowercase()));
        (tag.to_string(), exe, sha, body)
    } else {
        (v["version"].as_str().unwrap_or("").to_string(), v["url"].as_str().map(String::from), v["sha256"].as_str().map(|s| s.to_lowercase()), v["notes"].as_str().unwrap_or("").to_string())
    };
    if version.is_empty() || !newer(&version, crate::app::VERSION) {
        return Ok(None);
    }
    let url = exe.ok_or_else(|| anyhow!("release {version} has no Jarvis.exe"))?;
    Ok(Some(Update { version, url, sha256: sha, notes: crate::util::clip(&notes, 600) }))
}

/// Downloads the new exe, checks its SHA-256 against the published one, and swaps it in.
/// The running copy is renamed (Windows allows that), so the next start runs the new one.
pub async fn apply(http: &reqwest::Client, u: &Update) -> Result<PathBuf> {
    let want = u.sha256.clone().ok_or_else(|| anyhow!("the release does not publish a SHA-256, so Jarvis will not install it"))?;
    let bytes = http.get(&u.url).timeout(std::time::Duration::from_secs(300)).send().await?.error_for_status()?.bytes().await?;
    let got: String = Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
    if got != want {
        return Err(anyhow!("download does not match the published SHA-256 ({got} vs {want}); not installed"));
    }
    let me = current_exe();
    let staged = me.with_extension("new.exe");
    std::fs::write(&staged, &bytes)?;
    let old = me.with_extension("old.exe");
    let _ = std::fs::remove_file(&old);
    std::fs::rename(&me, &old)?;
    if let Err(e) = std::fs::rename(&staged, &me) {
        let _ = std::fs::rename(&old, &me);
        return Err(anyhow!("could not put the new version in place: {e}"));
    }
    crate::util::info("update", format!("updated to {} (sha256 {got}); restart to use it", u.version));
    Ok(me)
}
