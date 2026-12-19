//! JarvisSetup.exe: the installer. It carries Jarvis.exe inside it and installs it for the current
//! Windows user, the way per-user installers do (no administrator rights, no services):
//! `%LOCALAPPDATA%\Programs\Jarvis\Jarvis.exe`, a Start menu shortcut, an optional desktop
//! shortcut and start-with-Windows entry, and an entry in Settings > Apps whose Uninstall runs
//! `Jarvis.exe --uninstall`. A running Jarvis is asked to close first, so upgrading just works.
//! The copy is checked byte for byte (SHA-256) before it is used.
//!
//! Usage: double-click for the wizard, or `JarvisSetup.exe /S` (or `--silent`) to install with
//! the defaults and no window (desktop icon and start with Windows on; add `--no-desktop` or
//! `--no-startup` to leave them off).
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::window::WindowBuilder;
use windows::core::{Interface, HSTRING, PCWSTR};
use windows::Win32::System::Com::*;
use windows::Win32::System::Registry::*;
use windows::Win32::UI::Shell::*;

static JARVIS: &[u8] = include_bytes!(env!("JARVIS_EXE_PATH"));
const VERSION: &str = env!("JARVIS_VERSION");
const WIZARD: &str = include_str!("wizard.html");
const UNINSTALL_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Jarvis";
const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";

fn local() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir)
}
fn install_dir() -> PathBuf {
    local().join("Programs").join("Jarvis")
}
fn data_dir() -> PathBuf {
    std::env::var_os("JARVIS_DATA_DIR").map(PathBuf::from).unwrap_or_else(|| local().join("Jarvis"))
}
fn sha(b: &[u8]) -> String {
    Sha256::digest(b).iter().map(|x| format!("{x:02x}")).collect()
}

/// Writes a line to the install log next to Jarvis's own logs.
fn log(line: &str) {
    let dir = data_dir().join("logs");
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("setup.log")) {
        let _ = writeln!(f, "{} {line}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0));
    }
}

fn reg_get(key: &str, name: &str) -> Option<String> {
    unsafe {
        let mut buf = [0u16; 512];
        let mut len = (buf.len() * 2) as u32;
        let r = RegGetValueW(HKEY_CURRENT_USER, &HSTRING::from(key), &HSTRING::from(name), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut len));
        r.is_ok().then(|| String::from_utf16_lossy(&buf[..(len as usize / 2).saturating_sub(1)]))
    }
}
fn reg_set(key: &str, values: &[(&str, Result<&str, u32>)]) -> Result<(), String> {
    unsafe {
        let mut k = HKEY::default();
        RegCreateKeyExW(HKEY_CURRENT_USER, &HSTRING::from(key), None, PCWSTR::null(), REG_OPTION_NON_VOLATILE, KEY_WRITE, None, &mut k, None).ok().map_err(|e| e.to_string())?;
        for (name, v) in values {
            let r = match v {
                Ok(s) => {
                    let w: Vec<u16> = s.encode_utf16().chain(Some(0)).collect();
                    RegSetValueExW(k, &HSTRING::from(*name), None, REG_SZ, Some(std::slice::from_raw_parts(w.as_ptr() as *const u8, w.len() * 2)))
                }
                Err(d) => RegSetValueExW(k, &HSTRING::from(*name), None, REG_DWORD, Some(&d.to_le_bytes())),
            };
            if r.is_err() {
                let _ = RegCloseKey(k);
                return Err(format!("could not write {name}"));
            }
        }
        let _ = RegCloseKey(k);
        Ok(())
    }
}
fn reg_delete_value(key: &str, name: &str) {
    unsafe {
        let mut k = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, &HSTRING::from(key), None, KEY_SET_VALUE, &mut k).is_ok() {
            let _ = RegDeleteValueW(k, &HSTRING::from(name));
            let _ = RegCloseKey(k);
        }
    }
}

fn shortcut(link: &Path, target: &Path) -> Result<(), String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let sl: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(|e| e.to_string())?;
        sl.SetPath(&HSTRING::from(target.as_os_str())).map_err(|e| e.to_string())?;
        sl.SetWorkingDirectory(&HSTRING::from(target.parent().unwrap_or(Path::new("")).as_os_str())).map_err(|e| e.to_string())?;
        sl.SetDescription(&HSTRING::from("Jarvis: tell your PC what to do")).map_err(|e| e.to_string())?;
        sl.SetIconLocation(&HSTRING::from(target.as_os_str()), 0).map_err(|e| e.to_string())?;
        if let Some(d) = link.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let pf: IPersistFile = sl.cast().map_err(|e| e.to_string())?;
        pf.Save(&HSTRING::from(link.as_os_str()), true).map_err(|e| e.to_string())
    }
}

/// Asks a running Jarvis to close (through its local API, found in runtime.json).
fn close_running() -> bool {
    let Ok(t) = std::fs::read_to_string(data_dir().join("runtime.json")) else { return false };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&t) else { return false };
    let (Some(port), Some(token)) = (v["port"].as_u64(), v["token"].as_str()) else { return false };
    let Ok(mut s) = std::net::TcpStream::connect_timeout(&([127, 0, 0, 1], port as u16).into(), Duration::from_millis(800)) else { return false };
    let body = r#"{"action":"quit"}"#;
    let req = format!("POST /api/window HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nx-jarvis-token: {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
    let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
    let ok = s.write_all(req.as_bytes()).is_ok();
    let mut resp = String::new();
    let _ = s.read_to_string(&mut resp);
    ok && resp.starts_with("HTTP/1.1 200")
}

pub struct Opts {
    desktop: bool,
    startup: bool,
}

/// The install, step by step. `step(name, state, detail)` reports progress ("run", "ok", "err").
fn install(o: &Opts, step: &dyn Fn(&str, &str, &str)) -> Result<PathBuf, String> {
    let dir = install_dir();
    let exe = dir.join("Jarvis.exe");
    let want = sha(JARVIS);
    log(&format!("install {VERSION} to {} (sha256 {want}), desktop {}, startup {}", dir.display(), o.desktop, o.startup));

    step("Closing Jarvis if it is running", "run", "");
    let was_running = close_running();
    // Wait until the old program file can be replaced (the running copy has let go of it).
    let t = Instant::now();
    while exe.exists() && t.elapsed() < Duration::from_secs(12) {
        let probe = dir.join("Jarvis.old.exe");
        let _ = std::fs::remove_file(&probe);
        if std::fs::rename(&exe, &probe).is_ok() {
            let _ = std::fs::remove_file(&probe);
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    if exe.exists() && std::fs::remove_file(&exe).is_err() {
        step("Closing Jarvis if it is running", "err", "");
        return Err("Jarvis is still running and its file is in use. Close Jarvis (Ctrl+Alt+K) and run Setup again.".into());
    }
    step("Closing Jarvis if it is running", "ok", if was_running { "closed" } else { "it was not running" });

    step("Copying Jarvis", "run", "");
    std::fs::create_dir_all(&dir).map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    std::fs::write(&exe, JARVIS).map_err(|e| format!("could not write {}: {e}", exe.display()))?;
    let got = std::fs::read(&exe).map(|b| sha(&b)).unwrap_or_default();
    if got != want {
        let _ = std::fs::remove_file(&exe);
        step("Copying Jarvis", "err", "");
        return Err(format!("the copied file does not match (sha256 {got} instead of {want}); nothing was installed"));
    }
    step("Copying Jarvis", "ok", &format!("{:.1} MB, checked", JARVIS.len() as f64 / 1_048_576.0));

    step("Adding the Start menu entry", "run", "");
    let start_menu = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_default().join("Microsoft\\Windows\\Start Menu\\Programs\\Jarvis.lnk");
    shortcut(&start_menu, &exe)?;
    step("Adding the Start menu entry", "ok", "");

    let desktop_link = std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default().join("Desktop\\Jarvis.lnk");
    if o.desktop {
        step("Adding the desktop icon", "run", "");
        shortcut(&desktop_link, &exe)?;
        step("Adding the desktop icon", "ok", "");
    } else {
        let _ = std::fs::remove_file(&desktop_link);
    }

    step("Registering in Settings > Apps", "run", "");
    let q = format!("\"{}\"", exe.display());
    let kb = (JARVIS.len() / 1024) as u32;
    reg_set(UNINSTALL_KEY, &[
        ("DisplayName", Ok("Jarvis")),
        ("DisplayVersion", Ok(VERSION)),
        ("Publisher", Ok("Jarvis")),
        ("DisplayIcon", Ok(&format!("{q},0"))),
        ("InstallLocation", Ok(&dir.display().to_string())),
        ("UninstallString", Ok(&format!("{q} --uninstall"))),
        ("QuietUninstallString", Ok(&format!("{q} --uninstall --quiet"))),
        ("NoModify", Err(1)),
        ("NoRepair", Err(1)),
        ("EstimatedSize", Err(kb)),
    ])?;
    step("Registering in Settings > Apps", "ok", "");

    if o.startup {
        reg_set(RUN_KEY, &[("Jarvis", Ok(&format!("{q} --background")))])?;
        step("Starting with Windows", "ok", "on");
    } else {
        reg_delete_value(RUN_KEY, "Jarvis");
    }
    log(&format!("installed {VERSION}: program, Start menu{}, Apps entry{}", if o.desktop { ", desktop" } else { "" }, if o.startup { ", start with Windows" } else { "" }));
    Ok(exe)
}

enum Msg {
    Eval(String),
    Close,
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).map(|a| a.to_lowercase()).collect();
    let has = |a: &str| args.iter().any(|x| x == a);
    if has("/s") || has("--silent") || has("/silent") {
        let o = Opts { desktop: !has("--no-desktop"), startup: !has("--no-startup") };
        match install(&o, &|_, _, _| {}) {
            Ok(_) => std::process::exit(0),
            Err(e) => {
                log(&format!("silent install failed: {e}"));
                std::process::exit(1)
            }
        }
    }

    let event_loop = EventLoopBuilder::<Msg>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    let icon = {
        use tao::platform::windows::IconExtWindows;
        tao::window::Icon::from_resource(1, None).ok()
    };
    let window = WindowBuilder::new()
        .with_title("Jarvis Setup")
        .with_inner_size(tao::dpi::LogicalSize::new(720.0, 470.0))
        .with_resizable(false)
        .with_window_icon(icon)
        .build(&event_loop)
        .expect("window");
    let data = std::env::temp_dir().join("JarvisSetup-webview");
    let mut ctx = wry::WebContext::new(Some(data));
    let p2 = proxy.clone();
    let webview = wry::WebViewBuilder::with_web_context(&mut ctx)
        .with_html(WIZARD)
        .with_ipc_handler(move |req| {
            let v: serde_json::Value = serde_json::from_str(req.body()).unwrap_or_default();
            match v["do"].as_str().unwrap_or("") {
                "ready" => {
                    let installed = reg_get(UNINSTALL_KEY, "DisplayVersion");
                    let info = serde_json::json!({ "version": VERSION, "dir": install_dir().display().to_string(), "installed": installed });
                    let _ = p2.send_event(Msg::Eval(format!("setupInfo({info})")));
                }
                "install" => {
                    let o = Opts { desktop: v["desktop"].as_bool().unwrap_or(true), startup: v["startup"].as_bool().unwrap_or(true) };
                    let p3 = p2.clone();
                    std::thread::spawn(move || {
                        let p4 = p3.clone();
                        let step = move |name: &str, state: &str, detail: &str| {
                            let _ = p4.send_event(Msg::Eval(format!("setupStep({}, {}, {})", serde_json::json!(name), serde_json::json!(state), serde_json::json!(detail))));
                        };
                        let r = install(&o, &step);
                        if let Err(e) = &r {
                            log(&format!("install failed: {e}"));
                        }
                        let _ = p3.send_event(Msg::Eval(format!("setupDone({}, {})", r.is_ok(), serde_json::json!(r.err().unwrap_or_default()))));
                    });
                }
                "finish" => {
                    if v["launch"].as_bool().unwrap_or(true) {
                        let _ = std::process::Command::new(install_dir().join("Jarvis.exe")).spawn();
                    }
                    let _ = p2.send_event(Msg::Close);
                }
                _ => {
                    let _ = p2.send_event(Msg::Close);
                }
            }
        })
        .build(&window)
        .unwrap_or_else(|e| {
            // No WebView2 runtime (very old Windows 10): Jarvis itself needs it too, so say so.
            log(&format!("setup window failed: {e}"));
            unsafe {
                windows::Win32::UI::WindowsAndMessaging::MessageBoxW(
                    None,
                    &HSTRING::from("Jarvis needs the Microsoft Edge WebView2 Runtime, which is part of Windows 11. Install it from https://go.microsoft.com/fwlink/p/?LinkId=2124703 and run Setup again."),
                    &HSTRING::from("Jarvis Setup"),
                    windows::Win32::UI::WindowsAndMessaging::MB_ICONERROR,
                );
            }
            std::process::exit(1)
        });
    event_loop.run(move |event, _, flow| {
        *flow = ControlFlow::Wait;
        let _keep = &webview;
        match event {
            Event::UserEvent(Msg::Eval(js)) => {
                let _ = webview.evaluate_script(&js);
            }
            Event::UserEvent(Msg::Close) | Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => *flow = ControlFlow::Exit,
            _ => {}
        }
    });
}
