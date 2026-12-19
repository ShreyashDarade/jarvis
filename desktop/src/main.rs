//! Jarvis for Windows: one executable holding the window, the local API, the agent and the
//! Windows control layer. The interface files and fonts are compiled in.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod agent;
mod app;
mod bus;
mod providers;
mod server;
mod settings;
mod util;
mod win;

use app::{App, UiCmd};
use std::sync::atomic::Ordering;
use tao::dpi::{LogicalSize, PhysicalPosition};
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::platform::windows::{WindowBuilderExtWindows, WindowExtWindows};
use tao::window::WindowBuilder;
use win::{hooks, sys};
use wry::{WebContext, WebViewBuilder};

const PILL: (f64, f64) = (680.0, 64.0);
const CONSOLE: (f64, f64) = (1120.0, 720.0);
/// Fixed port so the window's origin (and its one-time microphone permission) stays the same
/// between launches. Falls back to any free port if taken.
const PORT: u16 = 47821;

fn main() {
    sys::set_dpi_aware();
    if !sys::single_instance() {
        return;
    }
    util::prune_logs(14);
    std::panic::set_hook(Box::new(|p| {
        let loc = p.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
        let msg = p.payload().downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.payload().downcast_ref::<String>().cloned()).unwrap_or_default();
        util::error("panic", format!("{msg} at {loc}"));
    }));
    util::info("startup", format!("Jarvis {} starting; pid {}; data in {}", app::VERSION, std::process::id(), util::data_dir().display()));

    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().expect("runtime");
    let listener = rt.block_on(async {
        match tokio::net::TcpListener::bind(("127.0.0.1", PORT)).await {
            Ok(l) => l,
            Err(_) => tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.expect("bind"),
        }
    });
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(PORT);
    util::info("startup", format!("API listening on 127.0.0.1:{port}"));
    let token = util::token();

    let event_loop = EventLoopBuilder::<UiCmd>::with_user_event().build();
    let app = App::new(port, token.clone(), event_loop.create_proxy());
    // For tools on this PC (and live testing): where the API listens. Readable by this user only.
    let _ = std::fs::write(util::data_dir().join("runtime.json"), serde_json::json!({ "port": port, "token": token, "pid": std::process::id() }).to_string());
    {
        let _g = rt.enter();
        tokio::spawn(server::serve(app.clone(), listener));
        app.spawn_background();
    }

    let window = WindowBuilder::new()
        .with_title("Jarvis")
        .with_decorations(false)
        .with_undecorated_shadow(true)
        .with_always_on_top(true)
        .with_resizable(false)
        .with_inner_size(LogicalSize::new(PILL.0, PILL.1))
        .with_visible(false)
        .build(&event_loop)
        .expect("window");
    let hwnd = window.hwnd() as isize;
    hooks::UI_HWND.store(hwnd, Ordering::SeqCst);
    sys::round_corners(hwnd);
    sys::exclude_from_capture(hwnd, !app.settings.read().show_jarvis_to_model);

    let place = |w: &tao::window::Window, size: (f64, f64), top: bool| {
        if let Some(m) = w.current_monitor().or_else(|| w.primary_monitor()) {
            let scale = m.scale_factor();
            let (mw, mh) = (m.size().width as f64, m.size().height as f64);
            let (px, py) = (m.position().x as f64, m.position().y as f64);
            let (ww, wh) = (size.0 * scale, size.1 * scale);
            let y = if top { py + 14.0 * scale } else { py + (mh - wh) / 2.0 };
            w.set_outer_position(PhysicalPosition::new(px + (mw - ww) / 2.0, y));
        }
    };
    let first_run = app.settings.read().setup.is_none();
    if first_run {
        window.set_inner_size(LogicalSize::new(CONSOLE.0, CONSOLE.1));
        place(&window, CONSOLE, false);
    } else {
        place(&window, PILL, true);
    }

    let mut ctx = WebContext::new(Some(util::data_dir().join("webview")));
    let proxy = event_loop.create_proxy();
    let url = format!("http://127.0.0.1:{port}/?t={token}{}", if first_run { "&view=console" } else { "" });
    let webview = WebViewBuilder::with_web_context(&mut ctx)
        .with_url(&url)
        .with_background_color((18, 21, 22, 255))
        .with_devtools(cfg!(debug_assertions))
        .with_ipc_handler(move |req| {
            let c = match req.body().as_str() {
                "drag" => UiCmd::Drag,
                "compact" => UiCmd::Compact,
                "expand" => UiCmd::Expand,
                "hide" => UiCmd::Hide,
                "quit" => UiCmd::Quit,
                other => match other.strip_prefix("pill:").and_then(|h| h.parse::<u32>().ok()) {
                    Some(h) => UiCmd::PillHeight(h.clamp(56, 260)),
                    None => return,
                },
            };
            let _ = proxy.send_event(c);
        })
        .build(&window)
        .expect("webview (needs the Microsoft Edge WebView2 runtime)");
    window.set_visible(true);
    util::info("startup", format!("window ready ({}); WebView2 {}", if first_run { "first run: setup" } else { "pill" }, wry::webview_version().unwrap_or_else(|_| "unknown".into())));

    let mut expanded = first_run;
    let app2 = app.clone();
    event_loop.run(move |event, _, flow| {
        *flow = ControlFlow::Wait;
        let _keep = (&rt, &webview);
        match event {
            Event::UserEvent(cmd) => match cmd {
                UiCmd::Drag => {
                    let _ = window.drag_window();
                }
                UiCmd::Compact => {
                    if expanded {
                        expanded = false;
                        window.set_inner_size(LogicalSize::new(PILL.0, PILL.1));
                        place(&window, PILL, true);
                    }
                    let _ = webview.evaluate_script("window.jarvisView && window.jarvisView('pill')");
                    window.set_visible(true);
                }
                UiCmd::Expand => {
                    expanded = true;
                    window.set_inner_size(LogicalSize::new(CONSOLE.0, CONSOLE.1));
                    place(&window, CONSOLE, false);
                    let _ = webview.evaluate_script("window.jarvisView && window.jarvisView('console')");
                    window.set_visible(true);
                    window.set_focus();
                }
                UiCmd::Hide => window.set_visible(false),
                UiCmd::Show => {
                    window.set_visible(true);
                }
                UiCmd::Toggle => {
                    if window.is_visible() && window.is_focused() {
                        window.set_visible(false);
                    } else {
                        window.set_visible(true);
                        window.set_focus();
                        let _ = webview.evaluate_script("window.jarvisFocus && window.jarvisFocus()");
                    }
                }
                UiCmd::MoveAside => {
                    // Jump to the opposite vertical edge of its monitor so it is out of the way.
                    if let (Some(m), Ok(pos)) = (window.current_monitor(), window.outer_position()) {
                        let (my, mh) = (m.position().y, m.size().height as i32);
                        let h = window.outer_size().height as i32;
                        let y = if pos.y < my + mh / 2 { my + mh - h - 60 } else { my + 14 };
                        window.set_outer_position(PhysicalPosition::new(pos.x, y));
                    }
                }
                UiCmd::CaptureVisible(v) => sys::exclude_from_capture(hwnd, !v),
                UiCmd::PillHeight(h) => {
                    // Grows downward from where the owner put it; the top edge stays.
                    if !expanded {
                        window.set_inner_size(LogicalSize::new(PILL.0, h as f64));
                    }
                }
                UiCmd::Quit => {
                    util::info("shutdown", "quit from the window");
                    app2.stop_task("Jarvis closed");
                    *flow = ControlFlow::Exit;
                }
            },
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => {
                app2.stop_task("Jarvis closed");
                *flow = ControlFlow::Exit;
            }
            _ => {}
        }
    });
}
