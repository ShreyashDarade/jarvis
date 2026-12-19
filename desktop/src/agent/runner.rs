//! The live agent loop.
//!
//! While a task runs, a capture loop keeps the newest screen frame ready (change-gated, a few
//! frames a second), so a turn starts without waiting for a screenshot. Each turn sends that frame,
//! the on-screen controls and a short text state to the actor model, and streams the reply. Every
//! command line runs the moment it is complete, through the safety gate, while the model is still
//! writing the next one. The owner wins: real mouse or keyboard input cancels the rest of the turn
//! and releases anything held; Escape twice stops the task.
use super::dsl::{self, Button, Cmd, Lines, Sys};
use crate::win::control;
use super::prompt;
use super::safety::{self, Verdict, Where};
use crate::app::{App, Resolved, UiCmd};
use crate::providers::chat::{self, Ev};
use crate::settings::{Mode, MAX_NOTES, MAX_NOTE_CHARS};
use crate::util::{audit, clip, now_ms};
use crate::win::capture::{self, Raw};
use crate::win::input::{self, Btn, Held, Pace};
use crate::win::overlay::{Ov, Shape};
use crate::win::sys::{self, Rect};
use crate::win::uia::{El, ElAction};
use crate::win::hooks;
use anyhow::{anyhow, Result};
use parking_lot::Mutex;
use serde_json::json;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub struct Task {
    pub id: String,
    pub text: String,
    pub mode: Mode,
    pub target: Option<String>,
}

#[derive(Default)]
pub struct RunShared {
    stopped: AtomicBool,
    reason: Mutex<String>,
    steering: Mutex<Vec<String>>,
    steer_seq: AtomicU64,
}

impl RunShared {
    pub fn stop(&self, why: &str) {
        *self.reason.lock() = why.to_string();
        self.stopped.store(true, Ordering::SeqCst);
    }
    pub fn stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }
    pub fn steer(&self, text: String) {
        self.steering.lock().push(text);
        self.steer_seq.fetch_add(1, Ordering::SeqCst);
    }
}

/// How a screenshot maps to the screen.
#[derive(Clone, Copy)]
struct Map {
    src: Rect,
    iw: u32,
    ih: u32,
    grid: bool,
}

impl Map {
    fn to_screen(&self, x: f64, y: f64) -> (i32, i32) {
        let (px, py) = if self.grid { (x / 1000.0 * self.iw as f64, y / 1000.0 * self.ih as f64) } else { (x, y) };
        let sx = self.src.left + (px * self.src.w() as f64 / self.iw.max(1) as f64).round() as i32;
        let sy = self.src.top + (py * self.src.h() as f64 / self.ih.max(1) as f64).round() as i32;
        (sx.clamp(self.src.left, self.src.right - 1), sy.clamp(self.src.top, self.src.bottom - 1))
    }
    fn to_model(&self, sx: i32, sy: i32) -> (i32, i32) {
        let px = (sx - self.src.left) as f64 * self.iw as f64 / self.src.w().max(1) as f64;
        let py = (sy - self.src.top) as f64 * self.ih as f64 / self.src.h().max(1) as f64;
        if self.grid {
            ((px / self.iw.max(1) as f64 * 1000.0).round() as i32, (py / self.ih.max(1) as f64 * 1000.0).round() as i32)
        } else {
            (px.round() as i32, py.round() as i32)
        }
    }
    fn len_to_screen(&self, v: f64) -> i32 {
        let scale = self.src.w() as f64 / self.iw.max(1) as f64;
        (if self.grid { v / 1000.0 * self.iw as f64 } else { v } * scale).round() as i32
    }
}

/// The newest frame, kept fresh by the capture loop.
struct Frame {
    raw: Raw,
    thumb: Vec<u8>,
    at: Instant,
    seq: u64,
}

struct Live {
    latest: Mutex<Option<Arc<Frame>>>,
    scope: Mutex<Rect>,
    seq: AtomicU64,
    alive: AtomicBool,
}

impl Live {
    fn frame(&self) -> Option<Arc<Frame>> {
        self.latest.lock().clone()
    }
}

/// Keeps `live.latest` current: a copy about every 110 ms, stored only when the picture changed or
/// the last one is older than 2 s.
fn capture_loop(live: Arc<Live>) {
    let mut last_thumb: Vec<u8> = Vec::new();
    let mut last_store = Instant::now() - Duration::from_secs(10);
    let mut failures = 0u32;
    while live.alive.load(Ordering::Relaxed) {
        let scope = *live.scope.lock();
        let grabbed = capture::grab(scope);
        if let Err(e) = &grabbed {
            failures += 1;
            if failures == 1 || failures % 20 == 0 {
                crate::util::warn("capture", format!("screen copy failed ({failures}x): {e}"));
            }
        }
        if let Ok(raw) = grabbed {
            failures = 0;
            let thumb = capture::thumb(&raw);
            if capture::changed(&thumb, &last_thumb) || last_store.elapsed() > Duration::from_secs(2) {
                let seq = live.seq.fetch_add(1, Ordering::SeqCst) + 1;
                last_thumb = thumb.clone();
                last_store = Instant::now();
                *live.latest.lock() = Some(Arc::new(Frame { raw, thumb, at: Instant::now(), seq }));
            }
        }
        std::thread::sleep(Duration::from_millis(110));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    Ok,
    Error,
    Denied,
    Planned,
    Interrupted,
}

impl Status {
    fn s(&self) -> &'static str {
        match self {
            Status::Ok => "ok",
            Status::Error => "error",
            Status::Denied => "denied",
            Status::Planned => "planned",
            Status::Interrupted => "interrupted",
        }
    }
}

struct Outcome {
    status: Status,
    detail: String,
}

fn ok(d: impl Into<String>) -> Outcome {
    Outcome { status: Status::Ok, detail: d.into() }
}
fn err(d: impl Into<String>) -> Outcome {
    Outcome { status: Status::Error, detail: d.into() }
}

struct Exec {
    app: Arc<App>,
    shared: Arc<RunShared>,
    run: String,
    mode: Mode,
    policy: crate::settings::Policy,
    pace: Arc<Pace>,
    map: Map,
    els: Vec<El>,
    target: isize,
    bound: Option<isize>,
    held: Arc<Mutex<Held>>,
    last_field: Option<String>,
    typed_since_click: bool,
    int_seen: u64,
    stop_seen: u64,
    inspect: Option<Rect>,
    done: Option<String>,
    acted: bool,
    /// Text that read-type commands produced this turn; it goes to the model next turn.
    results: Vec<String>,
}

fn btn(b: Button) -> Btn {
    match b {
        Button::Left => Btn::Left,
        Button::Right => Btn::Right,
        Button::Middle => Btn::Middle,
    }
}

impl Exec {
    fn interrupted(&self) -> bool {
        // Dry run and guide never act, so the owner's input does not interrupt them.
        !matches!(self.mode, Mode::DryRun | Mode::Guide) && hooks::INTERRUPTS.load(Ordering::SeqCst) != self.int_seen
    }
    fn stopped(&self) -> bool {
        self.shared.stopped() || hooks::STOPS.load(Ordering::SeqCst) != self.stop_seen
    }

    /// Runs blocking input on a worker thread with interruption checks and cursor reports.
    async fn input<F>(&self, f: F) -> Result<()>
    where
        F: FnOnce(&Pace, input::Check, input::Report, &mut Held) -> Result<()> + Send + 'static,
    {
        let (int0, stop0) = (self.int_seen, self.stop_seen);
        let shared = self.shared.clone();
        let held = self.held.clone();
        let pace = self.pace.clone();
        let ov = self.app.overlay.clone();
        tokio::task::spawn_blocking(move || {
            let check = move || -> Result<()> {
                if hooks::INTERRUPTS.load(Ordering::SeqCst) != int0 {
                    return Err(anyhow!("interrupted: you used the mouse or keyboard"));
                }
                if shared.stopped() || hooks::STOPS.load(Ordering::SeqCst) != stop0 {
                    return Err(anyhow!("stopped"));
                }
                Ok(())
            };
            let report = move |x: i32, y: i32| ov.cursor(Some((x, y)));
            let mut h = held.lock();
            let r = f(&pace, &check, &report, &mut h);
            if r.is_err() {
                h.release_all();
            }
            r
        })
        .await
        .map_err(|e| anyhow!("input thread failed: {e}"))?
    }

    fn el(&self, n: usize) -> Option<&El> {
        self.els.iter().find(|e| e.n == n)
    }

    fn element_at(&self, x: i32, y: i32) -> Option<&El> {
        self.els.iter().filter(|e| e.rect.contains(x, y)).min_by_key(|e| e.rect.w() as i64 * e.rect.h() as i64)
    }

    /// Makes sure keystrokes go to the target app, not to Jarvis.
    async fn focus_target(&mut self) -> Result<()> {
        let fg = sys::foreground().map(|w| w.hwnd).unwrap_or(0);
        let ui = hooks::UI_HWND.load(Ordering::Relaxed);
        if self.target != 0 && fg != self.target && (fg == ui || fg == 0 || self.bound.is_some()) {
            let t = self.target;
            let okf = tokio::task::spawn_blocking(move || sys::activate(t)).await.unwrap_or(false);
            if !okf {
                return Err(anyhow!("could not bring the target window to the front"));
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        Ok(())
    }

    /// Keeps the Jarvis window out from under a point the agent is about to use.
    async fn clear_point(&self, x: i32, y: i32) {
        let ui = hooks::UI_HWND.load(Ordering::Relaxed);
        if ui == 0 {
            return;
        }
        if let Some(r) = sys::window_rect(sys::hwnd(ui)) {
            if r.contains(x, y) {
                self.app.ui(UiCmd::MoveAside);
                tokio::time::sleep(Duration::from_millis(140)).await;
            }
        }
    }

    fn within_scope(&self, x: i32, y: i32) -> bool {
        self.bound.is_none() || self.map.src.contains(x, y)
    }

    async fn gate(&mut self, line: &str, cmd: &Cmd, at: Option<(i32, i32)>) -> Option<Outcome> {
        let (process, el_owned): (String, Option<(String, String)>) = match at {
            Some((x, y)) => {
                let process = sys::root_at(x, y).map(|w| w.process).unwrap_or_default();
                let el = match self.element_at(x, y) {
                    Some(e) => Some((e.role.clone(), if e.password { "(password)".into() } else { e.name.clone() })),
                    None if matches!(cmd, Cmd::Click { .. } | Cmd::Type { .. }) => self.app.uia.at_point(x, y).await,
                    None => None,
                };
                (process, el)
            }
            None => (sys::info(sys::hwnd(self.target)).map(|w| w.process).unwrap_or_default(), None),
        };
        let w = Where {
            process: &process,
            element: el_owned.as_ref().map(|(r, n)| (r.as_str(), n.as_str())),
            last_field: self.last_field.as_deref(),
            typed_since_click: self.typed_since_click,
        };
        match safety::assess(cmd, self.mode, self.policy, &w) {
            Verdict::Allow => None,
            Verdict::Deny(r) => Some(Outcome { status: Status::Denied, detail: r }),
            Verdict::Plan => {
                if let Some((x, y)) = at {
                    self.app.overlay.shape(Shape::Target { x, y }, Some(clip(line, 60)), 6000);
                }
                Some(Outcome { status: Status::Planned, detail: "dry run: not executed".into() })
            }
        }
    }

    async fn exec(&mut self, line: &str, cmd: Cmd) -> Outcome {
        if self.stopped() {
            return Outcome { status: Status::Interrupted, detail: "stopped".into() };
        }
        if self.interrupted() {
            return Outcome { status: Status::Interrupted, detail: "you took over".into() };
        }
        let text = describe(&cmd);
        let acts = cmd.acts();
        let at = match &cmd {
            Cmd::Click { x, y, .. } | Cmd::Move { x, y } | Cmd::Scroll { x, y, .. } => Some(self.map.to_screen(*x, *y)),
            Cmd::Drag { x1, y1, .. } => Some(self.map.to_screen(*x1, *y1)),
            Cmd::ClickEl { n, .. } | Cmd::TypeEl { n, .. } | Cmd::FocusEl { n } | Cmd::SetEl { n, .. } | Cmd::ScrollEl { n, .. } => self.el(*n).map(|e| e.rect.center()),
            _ => None,
        };
        let el_name = match &cmd {
            Cmd::ClickEl { n, .. } | Cmd::TypeEl { n, .. } | Cmd::FocusEl { n } | Cmd::SetEl { n, .. } | Cmd::ScrollEl { n, .. } | Cmd::ReadEl { n } => self.el(*n).map(|e| format!("{} \"{}\"", e.role, if e.password { "(password)".into() } else { clip(&e.name, 40) })),
            _ => at.and_then(|(x, y)| self.element_at(x, y)).map(|e| format!("{} \"{}\"", e.role, clip(&e.name, 40))),
        };
        let t0 = Instant::now();
        let mut res = self.exec_inner(line, cmd).await;
        if res.status == Status::Error && (self.interrupted() || self.stopped()) {
            res = Outcome { status: Status::Interrupted, detail: res.detail };
        }
        let ms = t0.elapsed().as_millis();
        if acts {
            let fg = sys::foreground().map(|w| format!("{} \"{}\"", w.process, clip(&w.title, 40))).unwrap_or_default();
            crate::util::action(format!(
                "run={} {} | at={} | control={} | window={} | mode={:?} | {} {} | {} ms",
                self.run, redact(&text), at.map(|(x, y)| format!("{x},{y}")).unwrap_or_else(|| "-".into()),
                el_name.unwrap_or_else(|| "-".into()), fg, self.mode, res.status.s(), clip(&res.detail, 140), ms
            ));
        } else {
            crate::util::debug("line", format!("run={} {} -> {} {} ({ms} ms)", self.run, redact(&text), res.status.s(), clip(&res.detail, 100)));
        }
        res
    }

    async fn exec_inner(&mut self, line: &str, cmd: Cmd) -> Outcome {
        let ov = self.app.overlay.clone();
        // Points in screen coordinates, and the target point for the gate.
        let el_center = |e: &El| e.rect.center();
        let at: Option<(i32, i32)> = match &cmd {
            Cmd::Click { x, y, .. } | Cmd::Move { x, y } | Cmd::Scroll { x, y, .. } => Some(self.map.to_screen(*x, *y)),
            Cmd::Drag { x1, y1, .. } => Some(self.map.to_screen(*x1, *y1)),
            Cmd::ClickEl { n, .. } | Cmd::TypeEl { n, .. } | Cmd::FocusEl { n } | Cmd::SetEl { n, .. } | Cmd::ScrollEl { n, .. } => match self.el(*n) {
                Some(e) => Some(el_center(e)),
                None => return err(format!("no element #{n} on screen now")),
            },
            _ => None,
        };
        if let Some((x, y)) = at {
            if !self.within_scope(x, y) {
                return Outcome { status: Status::Denied, detail: "outside the app Jarvis is bound to".into() };
            }
        }
        if cmd.acts() || matches!(cmd, Cmd::Sys(_)) {
            if let Some(o) = self.gate(line, &cmd, at).await {
                return o;
            }
        }
        let r: Result<String> = match cmd {
            Cmd::Click { button, count, .. } => {
                let (x, y) = at.unwrap();
                self.clear_point(x, y).await;
                let b = btn(button);
                let r = self.input(move |p, c, rep, h| input::click(x, y, b, count, p, c, rep, h)).await;
                self.after_click(x, y);
                r.map(|_| format!("clicked at {x},{y}"))
            }
            Cmd::ClickEl { n, button, count } => {
                let e = self.el(n).cloned().unwrap();
                let (x, y) = e.rect.center();
                // Background first: invoke the control without moving the pointer.
                let via = if button == Button::Left && count == 1 && e.enabled { self.app.uia.act(n, ElAction::Invoke).await.ok() } else { None };
                let r = match via {
                    Some(v) => {
                        ov.shape(Shape::Point { x, y }, None, 900);
                        Ok(format!("{v} #{n} \"{}\" without moving the pointer", clip(&e.name, 40)))
                    }
                    None => {
                        self.clear_point(x, y).await;
                        let b = btn(button);
                        self.input(move |p, c, rep, h| input::click(x, y, b, count, p, c, rep, h)).await.map(|_| format!("clicked #{n} \"{}\"", clip(&e.name, 40)))
                    }
                };
                self.after_click(x, y);
                if e.role == "field" || e.role == "combobox" || e.role == "document" {
                    self.last_field = Some(e.name.clone());
                }
                r
            }
            Cmd::FocusEl { n } => {
                let e = self.el(n).cloned().unwrap();
                match self.app.uia.act(n, ElAction::Focus).await {
                    Ok(_) => {
                        self.last_field = Some(e.name.clone());
                        self.typed_since_click = false;
                        Ok(format!("focused #{n}"))
                    }
                    Err(_) => {
                        let (x, y) = e.rect.center();
                        self.clear_point(x, y).await;
                        let r = self.input(move |p, c, rep, h| input::click(x, y, Btn::Left, 1, p, c, rep, h)).await;
                        self.after_click(x, y);
                        self.last_field = Some(e.name.clone());
                        r.map(|_| format!("clicked #{n} to focus it"))
                    }
                }
            }
            Cmd::Move { .. } => {
                let (x, y) = at.unwrap();
                self.input(move |p, c, rep, _| input::move_to(x, y, p, c, rep)).await.map(|_| format!("pointer at {x},{y}"))
            }
            Cmd::Drag { x2, y2, .. } => {
                let (x1, y1) = at.unwrap();
                let (bx, by) = self.map.to_screen(x2, y2);
                if !self.within_scope(bx, by) {
                    return Outcome { status: Status::Denied, detail: "drag ends outside the bound app".into() };
                }
                self.clear_point(x1, y1).await;
                self.input(move |p, c, rep, h| input::drag(x1, y1, bx, by, p, c, rep, h)).await.map(|_| format!("dragged to {bx},{by}"))
            }
            Cmd::Scroll { dy, dx, .. } => {
                let (x, y) = at.unwrap();
                self.clear_point(x, y).await;
                self.input(move |p, c, rep, _| input::scroll(x, y, dy, dx, p, c, rep)).await.map(|_| format!("scrolled {dy}"))
            }
            Cmd::Type { text } => match self.focus_target().await {
                Err(e) => Err(e),
                Ok(_) => {
                    let n = text.chars().count();
                    let r = self.input(move |p, c, _, _| input::type_text(&text, p, c)).await;
                    self.typed_since_click = true;
                    r.map(|_| format!("typed {n} characters"))
                }
            },
            Cmd::TypeEl { n, text } => {
                let e = self.el(n).cloned().unwrap();
                let (x, y) = e.rect.center();
                self.clear_point(x, y).await;
                let len = text.chars().count();
                let r = self
                    .input(move |p, c, rep, h| {
                        input::click(x, y, Btn::Left, 1, p, c, rep, h)?;
                        std::thread::sleep(Duration::from_millis(60));
                        input::type_text(&text, p, c)
                    })
                    .await;
                self.after_click(x, y);
                self.last_field = Some(e.name.clone());
                self.typed_since_click = true;
                r.map(|_| format!("typed {len} characters into #{n}"))
            }
            Cmd::Press { keys } => {
                let mut vks = Vec::new();
                for k in &keys {
                    match input::vk_named(k) {
                        Some(v) => vks.push(v),
                        None => return err(format!("unknown key \"{k}\"")),
                    }
                }
                match self.focus_target().await {
                    Err(e) => Err(e),
                    Ok(_) => {
                        let label = keys.join("+");
                        let enter = keys.len() == 1 && (keys[0] == "enter" || keys[0] == "return");
                        let r = self.input(move |_, c, _, h| {
                            c()?;
                            input::chord(&vks, h)
                        })
                        .await;
                        if enter {
                            self.typed_since_click = false;
                        }
                        r.map(|_| format!("pressed {label}"))
                    }
                }
            }
            Cmd::Release => {
                self.held.lock().release_all();
                Ok("released all keys and buttons".into())
            }
            Cmd::Open { target } => {
                let apps = self.app.apps.read().clone();
                let t = target.clone();
                match tokio::task::spawn_blocking(move || crate::win::apps::open(&apps, &t)).await {
                    Ok(Ok(what)) => {
                        // The opened window becomes the new target once it appears.
                        for _ in 0..30 {
                            tokio::time::sleep(Duration::from_millis(100)).await;
                            if let Some(w) = sys::foreground() {
                                let ui = hooks::UI_HWND.load(Ordering::Relaxed);
                                if w.hwnd != ui && w.hwnd != self.target {
                                    self.target = w.hwnd;
                                    break;
                                }
                            }
                        }
                        Ok(format!("opened {what}"))
                    }
                    Ok(Err(e)) => Err(anyhow!(e)),
                    Err(e) => Err(anyhow!(e.to_string())),
                }
            }
            Cmd::Run { command } => run_shell(&command).await,
            Cmd::Wait { ms } => {
                let until = Instant::now() + Duration::from_millis(ms);
                while Instant::now() < until {
                    if self.interrupted() || self.stopped() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Ok(format!("waited {ms} ms"))
            }
            Cmd::Inspect { x, y, w, h } => {
                let (ax, ay) = self.map.to_screen(x, y);
                let (bx, by) = self.map.to_screen(x + w, y + h);
                let r = Rect { left: ax.min(bx), top: ay.min(by), right: ax.max(bx).max(ax.min(bx) + 8), bottom: ay.max(by).max(ay.min(by) + 8) };
                self.inspect = Some(r);
                Ok("zoomed area will be attached next turn".into())
            }
            Cmd::Say { text } => {
                let text = self.fill_reads(&text).await;
                self.app.bus.emit("say", json!({ "run": self.run, "text": text }));
                Ok(format!("said \"{}\"", clip(&text, 120)))
            }
            Cmd::Note { text } => {
                let mut s = self.app.settings.write();
                let t = clip(text.trim(), MAX_NOTE_CHARS);
                if !t.is_empty() && !s.notes.contains(&t) {
                    s.notes.push(t);
                    while s.notes.len() > MAX_NOTES {
                        s.notes.remove(0);
                    }
                    s.save();
                }
                Ok("noted".into())
            }
            Cmd::Point { x, y, label } => {
                let (sx, sy) = self.map.to_screen(x, y);
                ov.shape(Shape::Point { x: sx, y: sy }, label, 15_000);
                Ok("pointed".into())
            }
            Cmd::PointEl { n, label } => match self.el(n) {
                Some(e) => {
                    let (x, y) = e.rect.center();
                    ov.shape(Shape::Box { r: e.rect }, label.or(Some(e.name.clone())), 15_000);
                    let _ = (x, y);
                    Ok(format!("pointed at #{n}"))
                }
                None => Err(anyhow!("no element #{n}")),
            },
            Cmd::Box { x, y, w, h, label } => {
                let (ax, ay) = self.map.to_screen(x, y);
                let (bx, by) = self.map.to_screen(x + w, y + h);
                ov.shape(Shape::Box { r: Rect { left: ax, top: ay, right: bx, bottom: by } }, label, 15_000);
                Ok("drew a box".into())
            }
            Cmd::Circle { x, y, r, label } => {
                let (cx, cy) = self.map.to_screen(x, y);
                ov.shape(Shape::Circle { x: cx, y: cy, r: self.map.len_to_screen(r) }, label, 15_000);
                Ok("drew a circle".into())
            }
            Cmd::Arrow { x1, y1, x2, y2, label } => {
                let (ax, ay) = self.map.to_screen(x1, y1);
                let (bx, by) = self.map.to_screen(x2, y2);
                ov.shape(Shape::Arrow { x1: ax, y1: ay, x2: bx, y2: by }, label, 15_000);
                Ok("drew an arrow".into())
            }
            Cmd::Label { x, y, text } => {
                let (sx, sy) = self.map.to_screen(x, y);
                ov.shape(Shape::Label { x: sx, y: sy }, Some(text), 15_000);
                Ok("wrote a label".into())
            }
            Cmd::Clear => {
                ov.send(Ov::Clear);
                Ok("cleared drawings".into())
            }
            Cmd::Done { summary } => {
                self.done = Some(summary);
                Ok("done".into())
            }
            Cmd::SetEl { n, text } => {
                let e = self.el(n).cloned().unwrap();
                let len = text.chars().count();
                self.acted = true;
                self.last_field = Some(e.name.clone());
                self.typed_since_click = true;
                match self.app.uia.act(n, ElAction::SetValue(text.clone())).await {
                    Ok(_) => Ok(format!("set #{n} to {len} characters without typing")),
                    Err(_) => {
                        // No value pattern: click, select all, type over it.
                        let (x, y) = e.rect.center();
                        self.clear_point(x, y).await;
                        let r = self
                            .input(move |p, c, rep, h| {
                                input::click(x, y, Btn::Left, 1, p, c, rep, h)?;
                                std::thread::sleep(Duration::from_millis(50));
                                input::chord(&[input::vk_named("ctrl").unwrap(), input::vk_named("a").unwrap()], h)?;
                                input::type_text(&text, p, c)
                            })
                            .await;
                        self.after_click(x, y);
                        r.map(|_| format!("typed {len} characters over #{n}"))
                    }
                }
            }
            Cmd::ScrollEl { n, dy } => {
                let e = self.el(n).cloned().unwrap();
                self.acted = true;
                match self.app.uia.act(n, ElAction::Scroll(dy)).await {
                    Ok(_) => Ok(format!("scrolled #{n} by {dy} without the pointer")),
                    Err(_) => {
                        let (x, y) = e.rect.center();
                        self.clear_point(x, y).await;
                        self.input(move |p, c, rep, _| input::scroll(x, y, dy, 0, p, c, rep)).await.map(|_| format!("scrolled over #{n}"))
                    }
                }
            }
            Cmd::ReadEl { n } => match self.app.uia.read(n).await {
                Ok(v) => {
                    self.results.push(format!("#{n} shows: {v}"));
                    Ok(format!("#{n}: {}", clip(&v, 100)))
                }
                Err(e) => Err(anyhow!(e)),
            },
            Cmd::KeyDown { key } => match input::vk_named(&key) {
                None => Err(anyhow!("unknown key \"{key}\"")),
                Some(vk) => match self.focus_target().await {
                    Err(e) => Err(e),
                    Ok(_) => {
                        self.acted = true;
                        self.input(move |_, c, _, h| {
                            c()?;
                            h.hold_key(vk)
                        })
                        .await
                        .map(|_| format!("holding {key} (released at the end of the task, or with keyup)"))
                    }
                },
            },
            Cmd::KeyUp { key } => match input::vk_named(&key) {
                None => Err(anyhow!("unknown key \"{key}\"")),
                Some(vk) => self.input(move |_, _, _, h| h.release_key(vk)).await.map(|_| format!("released {key}")),
            },
            Cmd::Hold { keys, ms } => {
                let mut vks = Vec::new();
                for k in &keys {
                    match input::vk_named(k) {
                        Some(v) => vks.push(v),
                        None => return err(format!("unknown key \"{k}\"")),
                    }
                }
                match self.focus_target().await {
                    Err(e) => Err(e),
                    Ok(_) => {
                        self.acted = true;
                        self.input(move |_, c, _, h| {
                            for vk in &vks {
                                h.hold_key(*vk)?;
                            }
                            let until = Instant::now() + Duration::from_millis(ms);
                            let r = loop {
                                if let Err(e) = c() {
                                    break Err(e);
                                }
                                if Instant::now() >= until {
                                    break Ok(());
                                }
                                std::thread::sleep(Duration::from_millis(20));
                            };
                            h.release_all();
                            r
                        })
                        .await
                        .map(|_| format!("held {} for {ms} ms", keys.join("+")))
                    }
                }
            }
            Cmd::Paste { text } => match self.focus_target().await {
                Err(e) => Err(e),
                Ok(_) => {
                    let n = text.chars().count();
                    self.acted = true;
                    self.typed_since_click = true;
                    self.input(move |_, c, _, h| {
                        c()?;
                        let old = control::clip_get().ok().flatten();
                        control::clip_set(&text)?;
                        let r = input::chord(&[input::vk_named("ctrl").unwrap(), input::vk_named("v").unwrap()], h);
                        // Give the app time to read the clipboard before the owner's text goes back.
                        std::thread::sleep(Duration::from_millis(150));
                        if let Some(o) = old {
                            let _ = control::clip_set(&o);
                        }
                        r
                    })
                    .await
                    .map(|_| format!("pasted {n} characters"))
                }
            },
            Cmd::Sys(s) => self.sys(s).await,
        };
        match r {
            Ok(d) => ok(d),
            Err(e) => err(e.to_string()),
        }
    }

    /// Replaces each {#N} with what control #N shows now. After an action the control may take a
    /// moment to update, so it is read again until it differs from the turn's snapshot (600 ms at most).
    async fn fill_reads(&self, text: &str) -> String {
        static R: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
        let re = R.get_or_init(|| regex::Regex::new(r"\{#(\d{1,3})\}").unwrap());
        let mut out = text.to_string();
        for cap in re.captures_iter(text) {
            let n: usize = cap[1].parse().unwrap_or(0);
            let before = self.el(n).map(|e| e.name.clone()).unwrap_or_default();
            let t = Instant::now();
            let mut value = self.app.uia.read(n).await;
            while self.acted && t.elapsed() < Duration::from_millis(600) && value.as_deref().map(|v| v == before || v.is_empty()).unwrap_or(true) {
                tokio::time::sleep(Duration::from_millis(40)).await;
                value = self.app.uia.read(n).await;
            }
            let v = match value {
                Ok(v) => v,
                Err(e) => {
                    crate::util::warn("read", format!("run={} could not read #{n}: {e}", self.run));
                    "(could not read it)".into()
                }
            };
            // Controls often name themselves in their text ("Display is 851"): keep the value.
            static P: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
            let p = P.get_or_init(|| regex::Regex::new(r"(?i)^(display|result|value|answer|output|total|expression)\s+is\s+").unwrap());
            let v = p.replace(&v, "").to_string();
            crate::util::debug("read", format!("run={} #{n} reads \"{}\" after {} ms", self.run, clip(&v, 80), t.elapsed().as_millis()));
            out = out.replace(&cap[0], &v);
        }
        out
    }

    /// Direct Windows control. Results of reads also go to `results` for the next turn.
    async fn sys(&mut self, s: Sys) -> Result<String> {
        let ui = hooks::UI_HWND.load(Ordering::Relaxed);
        let target = self.target;
        let pick = |title: &Option<String>| -> Result<isize> {
            match title {
                Some(t) => sys::find_window(t, ui).map(|w| w.hwnd).ok_or_else(|| anyhow!("no open window matches \"{t}\"")),
                None if target != 0 => Ok(target),
                None => Err(anyhow!("no window to act on; name one")),
            }
        };
        let blocking = |f: Box<dyn FnOnce() -> Result<String> + Send>| async move { tokio::task::spawn_blocking(f).await.map_err(|e| anyhow!(e.to_string()))? };
        let reads = s.reads();
        let r: Result<String> = match s {
            Sys::WinList => Ok(control::list_windows(ui)),
            Sys::WinFocus { title } => {
                let h = pick(&Some(title))?;
                let ok = tokio::task::spawn_blocking(move || sys::activate(h)).await.unwrap_or(false);
                if !ok {
                    return Err(anyhow!("Windows would not bring that window to the front"));
                }
                self.target = h;
                self.acted = true;
                Ok(format!("brought \"{}\" to the front", sys::info(sys::hwnd(h)).map(|w| clip(&w.title, 50)).unwrap_or_default()))
            }
            Sys::WinState { op, title } => {
                let h = pick(&title)?;
                self.acted = true;
                control::window_op(h, op).map(|s| format!("{s} \"{}\"", sys::info(sys::hwnd(h)).map(|w| clip(&w.title, 50)).unwrap_or_default()))
            }
            Sys::WinPlace { pos, size, title } => {
                let h = pick(&title)?;
                self.acted = true;
                control::place_window(h, pos, size)
            }
            Sys::WinSnap { dir, title } => {
                let h = pick(&title)?;
                let _ = tokio::task::spawn_blocking(move || sys::activate(h)).await;
                tokio::time::sleep(Duration::from_millis(60)).await;
                self.target = h;
                self.acted = true;
                let (win, arrow) = (input::vk_named("win").unwrap(), input::vk_named(&dir).unwrap());
                self.input(move |_, c, _, held| {
                    c()?;
                    input::chord(&[win, arrow], held)
                })
                .await
                .map(|_| format!("snapped {dir}"))
            }
            Sys::ShowDesktop => {
                self.acted = true;
                let (win, d) = (input::vk_named("win").unwrap(), input::vk_named("d").unwrap());
                self.input(move |_, c, _, held| {
                    c()?;
                    input::chord(&[win, d], held)
                })
                .await
                .map(|_| "showed the desktop".into())
            }
            Sys::ClipGet => blocking(Box::new(|| {
                Ok(match control::clip_get()? {
                    None => "the clipboard holds no text".into(),
                    Some(t) => format!("clipboard ({} characters): {}", t.chars().count(), clip(&t, 4000)),
                })
            }))
            .await
            .map(|t| {
                // A long unbroken token on the clipboard is probably a key or password.
                static K: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
                let k = K.get_or_init(|| regex::Regex::new(r"[A-Za-z0-9_\-]{32,}").unwrap());
                if !self.policy.send_sensitive_windows && k.is_match(&t) { "the clipboard holds what looks like a key or password; not read (setup policy)".into() } else { t }
            }),
            Sys::ClipSet { text } => {
                let n = text.chars().count();
                blocking(Box::new(move || control::clip_set(&text).map(|_| format!("copied {n} characters to the clipboard")))).await
            }
            Sys::FileList { path } => blocking(Box::new(move || control::list_dir(&control::resolve(&path)))).await,
            Sys::FileRead { path } => blocking(Box::new(move || control::read_file(&control::resolve(&path), 6000))).await,
            Sys::FileWrite { path, text, append } => {
                self.acted = true;
                blocking(Box::new(move || control::write_file(&control::resolve(&path), &text, append))).await
            }
            Sys::FileMkdir { path } => blocking(Box::new(move || {
                let p = control::resolve(&path);
                std::fs::create_dir_all(&p)?;
                Ok(format!("folder ready: {}", p.display()))
            }))
            .await,
            Sys::FileCopy { from, to } => blocking(Box::new(move || control::copy(&control::resolve(&from), &control::resolve(&to)))).await,
            Sys::FileMove { from, to } => blocking(Box::new(move || control::rename(&control::resolve(&from), &control::resolve(&to)))).await,
            Sys::FileDelete { path } => blocking(Box::new(move || control::recycle(&control::resolve(&path)))).await,
            Sys::FileFind { root, pattern } => blocking(Box::new(move || control::find(&control::resolve(&root), &pattern))).await,
            Sys::FileReveal { path } => {
                self.acted = true;
                blocking(Box::new(move || control::reveal(&control::resolve(&path)))).await
            }
            Sys::Volume { v } => blocking(Box::new(move || control::volume(v))).await,
            Sys::Processes => blocking(Box::new(|| Ok(control::processes()))).await,
            Sys::Kill { name } => blocking(Box::new(move || control::kill(&name))).await,
            Sys::Lock => control::lock().map(|s| s.to_string()),
            Sys::Info => blocking(Box::new(|| Ok(control::sysinfo()))).await,
        };
        if let (true, Ok(text)) = (reads, &r) {
            self.results.push(text.clone());
            return Ok(format!("read {} line(s); the text is in Results next turn", text.lines().count()));
        }
        r
    }

    fn after_click(&mut self, x: i32, y: i32) {
        self.acted = true;
        self.typed_since_click = false;
        let ui = hooks::UI_HWND.load(Ordering::Relaxed);
        if let Some(w) = sys::root_at(x, y) {
            if w.hwnd != ui {
                self.target = w.hwnd;
            }
        }
    }
}

async fn run_shell(command: &str) -> Result<String> {
    let mut cmd = tokio::process::Command::new("powershell.exe");
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", command]).creation_flags(0x0800_0000).kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(60), cmd.output()).await.map_err(|_| anyhow!("command timed out after 60 s"))??;
    let mut text = String::from_utf8_lossy(&out.stdout).to_string();
    let errtext = String::from_utf8_lossy(&out.stderr);
    if !errtext.trim().is_empty() {
        text.push_str("\nerrors: ");
        text.push_str(errtext.trim());
    }
    Ok(format!("exit {} output: {}", out.status.code().unwrap_or(-1), clip(text.trim(), 700)))
}

fn element_lines(els: &[El], map: &Map) -> String {
    let mut s = String::new();
    for e in els {
        let (cx, cy) = e.rect.center();
        let (x, y) = map.to_model(cx, cy);
        let w = map.to_model(e.rect.right, e.rect.bottom);
        let o = map.to_model(e.rect.left, e.rect.top);
        let name = if e.password { "(password field)".to_string() } else { e.name.replace('"', "'") };
        let off = if e.enabled { "" } else { " disabled" };
        s.push_str(&format!("#{} {} \"{}\" @{},{} {}x{}{}\n", e.n, e.role, name, x, y, (w.0 - o.0).max(1), (w.1 - o.1).max(1), off));
    }
    s
}

fn window_list(skip: isize) -> String {
    sys::windows()
        .into_iter()
        .filter(|w| w.hwnd != skip && !safety::blocked_process(&w.process))
        .take(8)
        .map(|w| format!("{} ({})", clip(&w.title, 40), w.process.trim_end_matches(".exe")))
        .collect::<Vec<_>>()
        .join("; ")
}

pub async fn run(app: Arc<App>, task: Task, shared: Arc<RunShared>) {
    let started = Instant::now();
    let settings = app.settings.read().clone();
    let mode = task.mode;
    let ui = hooks::UI_HWND.load(Ordering::Relaxed);
    sys::exclude_from_capture(ui, !settings.show_jarvis_to_model);

    // Target window: a named app, else the last window the owner used.
    let bound = task.target.as_deref().and_then(|t| sys::find_window(t, ui)).map(|w| w.hwnd);
    let mut target = bound.unwrap_or_else(|| app.last_external.load(Ordering::Relaxed));
    if target == 0 || sys::info(sys::hwnd(target)).is_none() {
        target = sys::windows().into_iter().find(|w| w.hwnd != ui).map(|w| w.hwnd).unwrap_or(0);
    }
    let scope_of = |t: isize| -> Rect {
        match bound {
            Some(b) => sys::window_rect(sys::hwnd(b)).and_then(|r| r.intersect(&sys::virtual_rect())).unwrap_or_else(sys::primary_rect),
            None => if t != 0 { sys::monitor_rect(t) } else { sys::primary_rect() },
        }
    };

    // A task tied to a window starts with that window in front, so its screenshot shows it.
    if let Some(b) = bound {
        if sys::foreground().map(|w| w.hwnd) != Some(b) {
            let ok = tokio::task::spawn_blocking(move || sys::activate(b)).await.unwrap_or(false);
            crate::util::debug("task", format!("{} brought the bound window to the front: {ok}", task.id));
            tokio::time::sleep(Duration::from_millis(120)).await;
        }
    }
    app.ui(UiCmd::Compact);
    hooks::BUSY.store(!matches!(mode, Mode::DryRun | Mode::Guide), Ordering::SeqCst);
    app.overlay.send(Ov::Status(Some(if mode == Mode::Guide { "Jarvis is guiding  ·  Esc twice to stop".into() } else { "Jarvis is working  ·  move the mouse to take over  ·  Esc twice stops".into() })));
    let actor = app.resolve(&settings.actor);
    app.bus.emit("run_start", json!({
        "run": task.id, "task": task.text, "mode": mode,
        "model": actor.as_ref().map(|a| json!({ "provider": a.spec.name, "model": a.model.id })),
        "bound": bound.and_then(|b| sys::info(sys::hwnd(b))).map(|w| w.title),
    }));
    audit(json!({ "kind": "task_start", "run": task.id, "chars": task.text.chars().count(), "mode": mode }));
    let tw = sys::info(sys::hwnd(target));
    crate::util::info("task", format!(
        "{} started: mode {:?}, {} characters, model {}, target {}{}, scope {:?}, hooks {}",
        task.id, mode, task.text.chars().count(),
        actor.as_ref().map(|a| format!("{}/{}", a.spec.id, a.model.id)).unwrap_or_else(|| "none".into()),
        tw.as_ref().map(|w| format!("{} \"{}\"", w.process, clip(&w.title, 50))).unwrap_or_else(|| "none".into()),
        if bound.is_some() { " (bound)" } else { "" }, scope_of(target), if hooks::HOOKS_OK.load(Ordering::Relaxed) { "on" } else { "OFF" }
    ));

    let mut ex = Exec {
        app: app.clone(),
        shared: shared.clone(),
        run: task.id.clone(),
        mode,
        policy: settings.policy,
        pace: Arc::new(input::pace(settings.speed)),
        map: Map { src: scope_of(target), iw: 1, ih: 1, grid: false },
        els: Vec::new(),
        target,
        bound,
        held: Arc::new(Mutex::new(Held::default())),
        last_field: None,
        typed_since_click: false,
        int_seen: hooks::INTERRUPTS.load(Ordering::SeqCst),
        stop_seen: hooks::STOPS.load(Ordering::SeqCst),
        inspect: None,
        done: None,
        acted: false,
        results: Vec::new(),
    };

    let (status, summary, turns) = run_inner(&app, &task, &shared, &mut ex, &settings, actor, scope_of, started).await;

    ex.held.lock().release_all();
    hooks::BUSY.store(false, Ordering::SeqCst);
    app.overlay.cursor(None);
    app.overlay.send(Ov::Status(None));
    let usd = app.cost.lock().session_usd;
    app.bus.emit("run_end", json!({ "run": task.id, "status": status, "summary": summary, "turns": turns, "seconds": started.elapsed().as_secs_f64(), "session_usd": usd }));
    audit(json!({ "kind": "task_end", "run": task.id, "status": status, "turns": turns }));
    let line = format!("{} ended: {status} after {turns} turn(s) in {:.1} s; session ${usd:.4}; {}", task.id, started.elapsed().as_secs_f64(), clip(&summary, 200));
    if status == "done" { crate::util::info("task", line) } else { crate::util::warn("task", line) }
}

#[allow(clippy::too_many_arguments)]
async fn run_inner(app: &Arc<App>, task: &Task, shared: &Arc<RunShared>, ex: &mut Exec, settings: &crate::settings::Settings, actor: Option<Resolved>, scope_of: impl Fn(isize) -> Rect, started: Instant) -> (&'static str, String, u32) {
    // Instant commands: no model, no screenshot.
    if !matches!(task.mode, Mode::Guide) {
        let scope = scope_of(ex.target);
        let center = ((scope.w() / 2) as f64, (scope.h() / 2) as f64);
        if let Some(cmds) = super::instant::parse(&task.text, center) {
            crate::util::info("instant", format!("{} handled without a model: {} command(s)", task.id, cmds.len()));
            ex.map = Map { src: scope, iw: scope.w() as u32, ih: scope.h() as u32, grid: false };
            let mut fell_through = false;
            for (i, cmd) in cmds.into_iter().enumerate() {
                let line = format!("{cmd:?}");
                app.bus.emit("line", json!({ "run": task.id, "turn": 0, "i": i, "text": describe(&cmd), "status": "running", "instant": true }));
                let o = ex.exec(&line, cmd).await;
                app.bus.emit("line", json!({ "run": task.id, "turn": 0, "i": i, "status": o.status.s(), "detail": o.detail, "instant": true }));
                if o.status == Status::Error && i == 0 && !ex.acted {
                    // Nothing happened yet (say, no window by that name): let the model find a way.
                    crate::util::info("instant", format!("{} instant command failed ({}); asking the model", task.id, clip(&o.detail, 100)));
                    fell_through = true;
                    break;
                }
                if o.status != Status::Ok {
                    return ("error", o.detail, 0);
                }
            }
            if !fell_through {
                // A read (the volume level) is answered straight away.
                if !ex.results.is_empty() {
                    let said = ex.results.drain(..).map(|r| r.trim().to_string()).collect::<Vec<_>>().join("; ");
                    let said = match said.strip_prefix("volume ") { Some(v) => format!("The volume is {v}."), None => said };
                    ex.exec("say", Cmd::Say { text: said.clone() }).await;
                    return ("done", said, 0);
                }
                return ("done", "Done without a model call.".into(), 0);
            }
        } else if let Some(label) = super::instant::click_label(&task.text).filter(|_| ex.target != 0) {
            // "Click Save": when exactly one enabled control has that name, click it directly.
            let t0 = Instant::now();
            let els = app.uia.snapshot(ex.target, scope).await;
            let want = label.to_lowercase();
            let hits: Vec<usize> = els.iter().filter(|e| e.enabled && !e.password && e.name.trim().to_lowercase() == want).map(|e| e.n).collect();
            crate::util::info("instant", format!("{} click by label \"{}\": {} matching control(s) in {} ms", task.id, clip(&label, 40), hits.len(), t0.elapsed().as_millis()));
            if let [n] = hits[..] {
                ex.els = els;
                ex.map = Map { src: scope, iw: scope.w() as u32, ih: scope.h() as u32, grid: false };
                let cmd = Cmd::ClickEl { n, button: dsl::Button::Left, count: 1 };
                app.bus.emit("line", json!({ "run": task.id, "turn": 0, "i": 0, "text": describe(&cmd), "status": "running", "instant": true }));
                let o = ex.exec(&format!("click #{n}"), cmd).await;
                app.bus.emit("line", json!({ "run": task.id, "turn": 0, "i": 0, "status": o.status.s(), "detail": o.detail, "instant": true }));
                if o.status == Status::Ok {
                    return ("done", format!("Clicked \"{}\" without a model call.", clip(&label, 60)), 0);
                }
                if ex.acted {
                    return ("error", o.detail, 0);
                }
            }
        }
    }

    let mut model = match actor {
        Some(a) => a,
        None => return ("error", "No model can see the screen yet. Add an API key in Models; Jarvis lists what it unlocks.".into(), 0),
    };
    let mut fallback = app.resolve(&settings.fallback).filter(|f| f.model.id != model.model.id);
    let mut used_fallback = false;

    let live = Arc::new(Live { latest: Mutex::new(None), scope: Mutex::new(scope_of(ex.target)), seq: AtomicU64::new(0), alive: AtomicBool::new(true) });
    let cap = { let l = live.clone(); std::thread::Builder::new().name("jarvis-capture".into()).spawn(move || capture_loop(l)).ok() };
    struct StopLive(Arc<Live>);
    impl Drop for StopLive {
        fn drop(&mut self) {
            self.0.alive.store(false, Ordering::Relaxed);
        }
    }
    let _guard = StopLive(live.clone());

    let mut retried = false;
    let mut history: Vec<String> = Vec::new();
    let mut feedback: Vec<String> = Vec::new();
    // The last failed or refused command, until a later command succeeds. A task never ends as
    // done while one is open: the model may not claim work that did not happen.
    let mut unresolved: Option<String> = None;
    let mut last_sig = String::new();
    let mut stuck = 0u32;
    let mut empty_turns = 0u32;
    let mut steer_seen = shared.steer_seq.load(Ordering::SeqCst);
    let max_turns = settings.max_turns.clamp(1, 60);
    let mut turn = 0u32;
    let warn_at = settings.cost_warn_usd;
    // The last picture sent, and whether the next turn needs a new one. After a turn that only
    // read files, settings or text (nothing on screen moved), the follow-up goes without a
    // screenshot: smaller, so the model answers sooner.
    let mut prev: Option<(Arc<Frame>, String, u32, u32)> = None;
    let mut need_look = true;

    let result = loop {
        turn += 1;
        if turn > max_turns {
            break ("limit", format!("Stopped after {max_turns} turns without finishing."));
        }
        if ex.stopped() {
            let r = shared.reason.lock().clone();
            break ("stopped", if r.is_empty() { "Stopped.".into() } else { format!("Stopped: {r}.") });
        }
        if started.elapsed().as_secs() > settings.max_seconds as u64 {
            break ("limit", format!("Stopped after {} seconds.", settings.max_seconds));
        }
        {
            let usd = app.cost.lock().session_usd;
            if settings.cost_cap_usd > 0.0 && usd >= settings.cost_cap_usd {
                break ("stopped", format!("Stopped: this session reached your ${:.2} spending cap.", settings.cost_cap_usd));
            } else if warn_at > 0.0 && usd >= warn_at && !app.cost.lock().warned {
                app.cost.lock().warned = true;
                app.bus.emit("notice", json!({ "text": format!("This session has cost ${usd:.2}.") }));
            }
        }
        // The owner took over: wait until they let go, then look again.
        if ex.interrupted() {
            app.bus.emit("paused", json!({ "run": task.id, "reason": "you took over" }));
            crate::util::info("takeover", format!("{} paused until the owner is idle for 1.5 s", task.id));
            ex.held.lock().release_all();
            let waited = Instant::now();
            while hooks::idle_ms() < 1500 && !ex.stopped() && waited.elapsed() < Duration::from_secs(120) {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            ex.int_seen = hooks::INTERRUPTS.load(Ordering::SeqCst);
            if ex.stopped() {
                continue;
            }
            feedback.push("The owner used the mouse or keyboard, so the rest of your last turn was skipped and anything held was released. Look again before acting.".into());
            app.bus.emit("resumed", json!({ "run": task.id }));
            crate::util::info("takeover", format!("{} resumed after {} ms", task.id, waited.elapsed().as_millis()));
            if let Some(w) = sys::foreground() {
                if w.hwnd != hooks::UI_HWND.load(Ordering::Relaxed) && ex.bound.is_none() {
                    ex.target = w.hwnd;
                }
            }
        }

        // Scope follows the target window's monitor (or the bound window).
        let scope = scope_of(ex.target);
        *live.scope.lock() = scope;
        // No new picture when nothing on screen was touched and the screen has not moved by itself.
        let still = match (&prev, live.frame()) {
            (Some((pf, ..)), Some(now)) => now.raw.src == pf.raw.src && (now.seq == pf.seq || !capture::changed(&now.thumb, &pf.thumb)),
            _ => false,
        };
        let text_only = !need_look && still && ex.inspect.is_none() && turn > 1;
        let t_ui = Instant::now();
        let (frame, img, iw, ih) = if text_only {
            prev.clone().expect("text_only needs a previous frame")
        } else {
            // Capture, encode and read the controls at the same time.
            let edge = settings.image_edge.clamp(640, 1920);
            let target = ex.target;
            let pic = async {
                let mut f = live.frame();
                let wait = Instant::now();
                while f.as_ref().map_or(true, |fr| fr.raw.src != scope) && wait.elapsed() < Duration::from_millis(1200) {
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    f = live.frame();
                }
                let f = f.ok_or("Could not capture the screen.")?;
                let f2 = f.clone();
                match tokio::task::spawn_blocking(move || capture::encode(&f2.raw, None, edge, 72)).await {
                    Ok(Ok((img, iw, ih))) => Ok::<_, &'static str>((f, img, iw, ih)),
                    _ => Err("Could not encode the screenshot."),
                }
            };
            let controls = async { if target != 0 { app.uia.snapshot(target, scope).await } else { Vec::new() } };
            let (pic, els) = tokio::join!(pic, controls);
            ex.els = els;
            match pic {
                Ok(v) => v,
                Err(e) => break ("error", e.into()),
            }
        };
        prev = Some((frame.clone(), img.clone(), iw, ih));
        need_look = true;
        ex.map = Map { src: frame.raw.src, iw, ih, grid: model.model.coords_1000 };
        let mut images = if text_only { Vec::new() } else { vec![img.clone()] };
        let inspecting = if let Some(r) = ex.inspect.take() {
            let local = Rect { left: r.left - frame.raw.src.left, top: r.top - frame.raw.src.top, right: r.right - frame.raw.src.left, bottom: r.bottom - frame.raw.src.top };
            let bounds = Rect { left: 0, top: 0, right: frame.raw.w as i32, bottom: frame.raw.h as i32 };
            match local.intersect(&bounds).map(|c| capture::encode(&frame.raw, Some(c), 1024, 85)) {
                Some(Ok((b64, _, _))) => {
                    images.push(b64);
                    true
                }
                _ => false,
            }
        } else {
            false
        };
        if text_only {
            crate::util::info("turn", format!("{} turn {turn}: screen unchanged since the last look; no screenshot, {} controls kept", task.id, ex.els.len()));
        } else {
            crate::util::info("turn", format!(
                "{} turn {turn}: frame #{} {}x{} ({} KB, {} ms old), {} controls; picture and controls ready in {} ms{}",
                task.id, frame.seq, iw, ih, img.len() * 3 / 4 / 1024, frame.at.elapsed().as_millis(), ex.els.len(), t_ui.elapsed().as_millis(),
                if inspecting { ", plus a zoomed crop" } else { "" }
            ));
        }
        let els_text = element_lines(&ex.els, &ex.map);
        let cur = sys::cursor();
        let cursor = frame.raw.src.contains(cur.0, cur.1).then(|| ex.map.to_model(cur.0, cur.1));
        let scope_label = match (ex.bound, sys::info(sys::hwnd(ex.target))) {
            (Some(_), Some(w)) => format!("the window \"{}\" ({})", clip(&w.title, 50), w.process.trim_end_matches(".exe")),
            (None, Some(w)) => format!("the screen; front window \"{}\" ({})", clip(&w.title, 50), w.process.trim_end_matches(".exe")),
            _ => "the screen".into(),
        };
        if !text_only { app.bus.emit("frame", json!({
            "run": task.id, "turn": turn, "seq": frame.seq, "jpeg": img, "w": iw, "h": ih, "grid": ex.map.grid,
            "age_ms": frame.at.elapsed().as_millis() as u64,
            "elements": ex.els.iter().map(|e| { let (x, y) = ex.map.to_model(e.rect.center().0, e.rect.center().1); json!({ "n": e.n, "role": e.role, "name": e.name, "x": x, "y": y }) }).collect::<Vec<_>>(),
        })); }
        let steering = shared.steering.lock().clone();
        let notes = app.settings.read().notes.clone();
        let user = prompt::user(&prompt::Ctx {
            task: &task.text,
            steering: &steering,
            turn,
            max_turns,
            elapsed_s: started.elapsed().as_secs_f64(),
            img_w: iw,
            img_h: ih,
            coords_1000: ex.map.grid,
            scope: &scope_label,
            cursor,
            elements: &els_text,
            history: &history[history.len().saturating_sub(12)..],
            feedback: &feedback,
            notes: &notes,
            instructions: &settings.custom_instructions,
            windows: &window_list(hooks::UI_HWND.load(Ordering::Relaxed)),
            inspect: inspecting,
            results: &ex.results,
            fresh: !text_only,
        });
        feedback.clear();
        ex.results.clear();
        let system = prompt::system(model.model.coords_1000, task.mode, settings.policy);

        // Privacy: ask before a screenshot of a window that looks like it holds secrets leaves the PC.
        if let Some(w) = sys::info(sys::hwnd(ex.target)) {
            if sensitive_window(&w.title, &w.process) && !settings.policy.send_sensitive_windows {
                crate::util::warn("privacy", format!("{} turn {turn}: window \"{}\" ({}) looks like it holds secrets; not sent (setup policy)", task.id, clip(&w.title, 60), w.process));
                break ("stopped", format!("Not sent: \"{}\" looks like it holds secrets, and setup chose not to send such windows. Switch to another window and try again.", clip(&w.title, 60)));
            }
        }
        // Stream the reply and act on each line as it completes.
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Ev>(256);
        let http = app.http.clone();
        let (spec, key, m2) = (model.spec, model.key.clone(), model.model.clone());
        let (sys_text, user_text, imgs) = (system.clone(), user.clone(), images.clone());
        let fast = settings.fast_mode;
        app.net_at.store(now_ms(), Ordering::Relaxed);
        let t_call = Instant::now();
        let stream = tokio::spawn(async move {
            chat::stream(&http, chat::Req { spec, key, model: &m2, system: &sys_text, text: &user_text, images: &imgs, max_tokens: 700, fast }, tx).await
        });
        app.bus.emit("thinking", json!({ "run": task.id, "turn": turn, "model": model.model.id }));
        crate::util::debug("model", format!("{} turn {turn}: calling {}/{} with {} prompt characters and {} image(s)", task.id, model.spec.id, model.model.id, system.len() + user.len(), images.len()));
        let mut lines = Lines::default();
        let mut sig = String::new();
        let mut acted_this_turn = false;
        let mut cut = false;
        let mut first_token: Option<u128> = None;
        let mut i = 0usize;
        let mut usage = (0u64, 0u64, 0u64);
        let mut tier_fast = false;
        let mut stop_reason = String::new();
        let mut raw_text = String::new();
        let mut failed_this_turn = false;
        let mut pre_action: Option<(Vec<u8>, u64)> = None;
        'consume: loop {
            let ev = tokio::select! {
                ev = rx.recv() => ev,
                _ = tokio::time::sleep(Duration::from_millis(50)) => {
                    if ex.interrupted() || ex.stopped() || shared.steer_seq.load(Ordering::SeqCst) != steer_seen { cut = true; break 'consume; }
                    continue 'consume;
                }
            };
            let mut todo: Vec<String> = Vec::new();
            match ev {
                Some(Ev::Text(t)) => {
                    if first_token.is_none() {
                        first_token = Some(t_call.elapsed().as_millis());
                    }
                    raw_text.push_str(&t);
                    todo = lines.push(&t);
                }
                Some(Ev::Usage { input, cached, output, fast }) => { usage = (input, cached, output); tier_fast = fast; }
                Some(Ev::Stop(s)) => stop_reason = s,
                None => {
                    if let Some(last) = lines.flush() {
                        todo.push(last);
                    }
                    if todo.is_empty() {
                        break 'consume;
                    }
                }
            }
            for line in todo {
                let Some(parsed) = dsl::parse(&line) else { continue };
                match parsed {
                    Err(e) => {
                        crate::util::warn("parse", format!("{} turn {turn}: could not parse \"{}\": {e}", task.id, clip(&line, 100)));
                        feedback.push(format!("\"{}\" was not understood: {e}", clip(&line, 60)));
                        app.bus.emit("line", json!({ "run": task.id, "turn": turn, "i": i, "text": line, "status": "error", "detail": e }));
                        i += 1;
                    }
                    Ok(cmd) => {
                        let text = describe(&cmd);
                        app.bus.emit("line", json!({ "run": task.id, "turn": turn, "i": i, "text": text, "status": "running" }));
                        // The on-screen caption says what Jarvis is doing right now.
                        if !matches!(cmd, Cmd::Done { .. }) {
                            app.overlay.send(Ov::Status(Some(format!("{}   ·   Esc twice stops", caption(&text)))));
                        }
                        let acts = cmd.acts();
                        let on_screen = cmd.on_screen();
                        let big = cmd.big_change();
                        let is_done = matches!(cmd, Cmd::Done { .. });
                        if on_screen && pre_action.is_none() {
                            pre_action = live.frame().map(|f| (f.thumb.clone(), f.seq));
                        }
                        let t0 = Instant::now();
                        let o = ex.exec(&line, cmd).await;
                        app.bus.emit("line", json!({ "run": task.id, "turn": turn, "i": i, "status": o.status.s(), "detail": o.detail, "ms": t0.elapsed().as_millis() as u64 }));
                        audit(json!({ "kind": "action", "run": task.id, "turn": turn, "line": redact(&text), "status": o.status.s() }));
                        history.push(format!("{} -> {}{}", clip(&text, 80), o.status.s(), if o.status == Status::Ok { String::new() } else { format!(" ({})", clip(&o.detail, 80)) }));
                        sig.push_str(&text);
                        i += 1;
                        if on_screen && o.status == Status::Ok {
                            acted_this_turn = true;
                        }
                        if matches!(o.status, Status::Error | Status::Denied) {
                            failed_this_turn = true;
                            unresolved = Some(format!("{}: {}", clip(&text, 60), clip(&o.detail, 160)));
                        } else if o.status == Status::Ok && (acts || matches!(text.as_str(), t if t.starts_with("read") || t.starts_with("list"))) {
                            unresolved = None;
                        }
                        if o.status != Status::Ok && o.status != Status::Planned {
                            feedback.push(format!("{}: {}", clip(&text, 50), o.detail));
                        }
                        if o.status == Status::Interrupted {
                            cut = true;
                            break 'consume;
                        }
                        if is_done {
                            break 'consume;
                        }
                        if big && o.status == Status::Ok {
                            cut = true;
                            break 'consume;
                        }
                        if shared.steer_seq.load(Ordering::SeqCst) != steer_seen {
                            cut = true;
                            break 'consume;
                        }
                    }
                }
            }
        }
        drop(rx);
        let res = if cut {
            stream.abort();
            Ok(())
        } else {
            stream.await.unwrap_or_else(|e| Err(anyhow!(e.to_string())))
        };
        if usage.0 + usage.1 + usage.2 > 0 {
            app.add_usage(&model.model, usage.0, usage.1, usage.2, tier_fast);
        }
        crate::util::info("model", format!(
            "{} turn {turn}: {} first token {} ms, total {} ms, {} line(s){}{}, tokens in {} cached {} out {}",
            task.id, model.model.id, first_token.map(|t| t.to_string()).unwrap_or_else(|| "-".into()), t_call.elapsed().as_millis(), i,
            if cut { ", cut short" } else { "" }, if stop_reason.is_empty() { String::new() } else { format!(", stop {stop_reason}") },
            usage.0, usage.1, usage.2
        ));
        app.bus.emit("turn_end", json!({ "run": task.id, "turn": turn, "first_token_ms": first_token, "total_ms": t_call.elapsed().as_millis() as u64, "lines": i }));
        if let Err(e) = res {
            crate::util::error("model", format!("{} turn {turn}: {}/{} failed: {e}", task.id, model.spec.id, model.model.id));
            let msg = e.to_string().to_lowercase();
            let account = crate::providers::chat::is_account_error(&msg);
            let transport = !account && (msg.contains("error sending request") || msg.contains("stream broke") || msg.contains("timed out") || msg.contains("connection"));
            if transport && !retried {
                retried = true;
                crate::util::info("model", format!("{} turn {turn}: retrying once after a network error", task.id));
                continue;
            }
            if account {
                // The provider refuses calls: drop it from the roles and carry on with what the
                // factory picks from the providers that work.
                app.mark_blocked(model.spec.id, &clip(&e.to_string(), 160));
                let s2 = app.settings.read().clone();
                if let Some(next) = app.resolve(&s2.actor).filter(|n| n.spec.id != model.spec.id) {
                    app.bus.emit("notice", json!({ "text": format!("{} refuses calls ({}). Switched to {}.", model.spec.name, clip(&e.to_string(), 90), next.model.id) }));
                    crate::util::info("model", format!("{} switching actor to {}/{} after an account error", task.id, next.spec.id, next.model.id));
                    fallback = app.resolve(&s2.fallback).filter(|f| f.model.id != next.model.id);
                    model = next;
                    continue;
                }
            }
            let fb_usable = fallback.as_ref().filter(|fb| !(account && fb.spec.id == model.spec.id));
            if let (false, Some(fb)) = (used_fallback, fb_usable) {
                app.bus.emit("notice", json!({ "text": format!("{} failed ({}). Switching to {}.", model.model.id, clip(&e.to_string(), 120), fb.model.id) }));
                model = Resolved { spec: fb.spec, model: fb.model.clone(), key: fb.key.clone() };
                used_fallback = true;
                continue;
            }
            break ("error", format!("The model call failed: {}", clip(&e.to_string(), 300)));
        }
        if stop_reason == "refusal" {
            break ("error", "The model declined this request.".into());
        }
        if failed_this_turn && ex.done.is_some() {
            // A command failed in the turn that claimed to finish: look again instead of trusting it.
            ex.done = None;
            feedback.push("A command in your last reply failed, so the task is not finished; look at the screen and continue.".into());
            crate::util::info("turn", format!("{} turn {turn}: done ignored because a command failed", task.id));
        }
        if ex.done.is_some() {
            if let Some(u) = unresolved.take() {
                ex.done = None;
                crate::util::warn("turn", format!("{} turn {turn}: done refused, a command was never completed: {u}", task.id));
                break ("error", format!("Not done: {u}"));
            }
        }
        if let Some(s) = ex.done.take() {
            break ("done", if s.trim().is_empty() { "Done.".into() } else { s });
        }
        if shared.steer_seq.load(Ordering::SeqCst) != steer_seen {
            steer_seen = shared.steer_seq.load(Ordering::SeqCst);
            feedback.push("The owner changed or added to the instruction; follow the latest words.".into());
            continue;
        }
        if i == 0 {
            empty_turns += 1;
            if empty_turns >= 2 {
                let said = clip(raw_text.trim(), 200);
                break ("error", if said.is_empty() { "The model returned no commands.".into() } else { format!("The model replied without commands: {said}") });
            }
            feedback.push("Your last reply had no command lines. Reply with commands only, one per line.".into());
            continue;
        }
        // The next turn looks again after anything on screen was touched, a failure, an
        // interruption, or a turn that went without a picture and did not finish.
        need_look = acted_this_turn || cut || failed_this_turn || text_only;
        // Settle: wait for the screen to change after acting, then the next turn starts at once.
        if acted_this_turn && !cut {
            // Compare with the picture from just before the first action, then wait for it to stop moving.
            let (before, base_seq) = pre_action.clone().unwrap_or_else(|| (frame.thumb.clone(), frame.seq));
            let t = Instant::now();
            let mut changed = false;
            // Frames are stored only when the picture changes, so "finished drawing" means no new
            // frame for 200 ms after the change (600 ms at most).
            let mut last_seq = base_seq;
            let mut last_move = t;
            while t.elapsed() < Duration::from_millis(1200) {
                tokio::time::sleep(Duration::from_millis(30)).await;
                let Some(f) = live.frame() else { continue };
                if f.seq > last_seq {
                    last_seq = f.seq;
                    if !changed {
                        changed = capture::changed(&f.thumb, &before);
                        if changed {
                            last_move = Instant::now();
                        }
                    } else {
                        last_move = Instant::now();
                    }
                }
                if changed && (last_move.elapsed() >= Duration::from_millis(200) || t.elapsed() >= Duration::from_millis(600)) {
                    break;
                }
            }
            crate::util::debug("settle", format!("{} turn {turn}: screen {} after {} ms", task.id, if changed { "changed" } else { "unchanged" }, t.elapsed().as_millis()));
            if !changed {
                feedback.push("The screen did not visibly change after your last commands.".into());
                if sig == last_sig {
                    stuck += 1;
                    if stuck >= 2 {
                        break ("stuck", "Stopped: the same actions repeated with no visible change.".into());
                    }
                }
            } else {
                stuck = 0;
            }
        }
        last_sig = sig;
    };
    drop(cap);
    (result.0, result.1, turn.min(max_turns))
}

/// Window titles and apps whose screenshots should not leave the PC without a yes.
fn sensitive_window(title: &str, process: &str) -> bool {
    static R: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let r = R.get_or_init(|| {
        regex::Regex::new(r"(?i)(\.env\b|\bkeys?\b|[_-]key\b|api[ _-]?key|secret|passw(or)?d|credential|\btokens?\b|\.pem\b|\.pfx\b|\.p12\b|\.kdbx\b|id_rsa|id_ed25519|wallet|seed phrase|recovery code|backup code|2fa|private key)").unwrap()
    });
    r.is_match(title) || safety::blocked_process(process) && process.contains("pass")
}

/// Human-readable command text for the UI and audit log.
pub fn describe(c: &Cmd) -> String {
    match c {
        Cmd::Click { x, y, button, count } => format!("{} {x:.0},{y:.0}{}", match count { 2 => "double-click", 3 => "triple-click", _ => "click" }, match button { Button::Right => " (right)", Button::Middle => " (middle)", _ => "" }),
        Cmd::ClickEl { n, count, .. } => format!("{} #{n}", if *count > 1 { "double-click" } else { "click" }),
        Cmd::Move { x, y } => format!("move to {x:.0},{y:.0}"),
        Cmd::Drag { x1, y1, x2, y2 } => format!("drag {x1:.0},{y1:.0} → {x2:.0},{y2:.0}"),
        Cmd::Scroll { dy, dx, .. } => format!("scroll {}{}", if *dy >= 0 { format!("down {dy}") } else { format!("up {}", -dy) }, if *dx != 0 { format!(", sideways {dx}") } else { String::new() }),
        Cmd::Type { text } => format!("type \"{}\"", clip(text, 60)),
        Cmd::TypeEl { n, text } => format!("type into #{n}: \"{}\"", clip(text, 50)),
        Cmd::FocusEl { n } => format!("focus #{n}"),
        Cmd::Press { keys } => format!("press {}", keys.join("+")),
        Cmd::Release => "release all".into(),
        Cmd::Open { target } => format!("open {target}"),
        Cmd::Run { command } => format!("run: {}", clip(command, 70)),
        Cmd::Wait { ms } => format!("wait {ms} ms"),
        Cmd::Inspect { .. } => "inspect an area".into(),
        Cmd::Say { text } => format!("say \"{}\"", clip(text, 80)),
        Cmd::Note { text } => format!("note \"{}\"", clip(text, 60)),
        Cmd::Point { label, .. } | Cmd::PointEl { label, .. } => format!("point{}", label.as_ref().map(|l| format!(" \"{}\"", clip(l, 40))).unwrap_or_default()),
        Cmd::Box { label, .. } => format!("box{}", label.as_ref().map(|l| format!(" \"{}\"", clip(l, 40))).unwrap_or_default()),
        Cmd::Circle { label, .. } => format!("circle{}", label.as_ref().map(|l| format!(" \"{}\"", clip(l, 40))).unwrap_or_default()),
        Cmd::Arrow { label, .. } => format!("arrow{}", label.as_ref().map(|l| format!(" \"{}\"", clip(l, 40))).unwrap_or_default()),
        Cmd::Label { text, .. } => format!("label \"{}\"", clip(text, 50)),
        Cmd::Clear => "clear drawings".into(),
        Cmd::Done { summary } => format!("done: {}", clip(summary, 90)),
        Cmd::SetEl { n, text } => format!("set #{n} to \"{}\"", clip(text, 50)),
        Cmd::ScrollEl { n, dy } => format!("scroll #{n} {}", if *dy >= 0 { format!("down {dy}") } else { format!("up {}", -dy) }),
        Cmd::ReadEl { n } => format!("read #{n}"),
        Cmd::KeyDown { key } => format!("hold down {key}"),
        Cmd::KeyUp { key } => format!("let go of {key}"),
        Cmd::Hold { keys, ms } => format!("hold {} for {ms} ms", keys.join("+")),
        Cmd::Paste { text } => format!("paste \"{}\"", clip(text, 50)),
        Cmd::Sys(s) => match s {
            Sys::WinList => "list open windows".into(),
            Sys::WinFocus { title } => format!("bring \"{}\" to the front", clip(title, 40)),
            Sys::WinState { op, title } => format!("{} {}", match op { control::WinOp::Minimize => "minimise", control::WinOp::Maximize => "maximise", control::WinOp::Restore => "restore", control::WinOp::Close => "close" }, title.as_deref().map(|t| format!("\"{}\"", clip(t, 40))).unwrap_or_else(|| "the window".into())),
            Sys::WinPlace { pos, size, .. } => format!("place window{}{}", pos.map(|(x, y)| format!(" at {x},{y}")).unwrap_or_default(), size.map(|(w, h)| format!(" size {w}x{h}")).unwrap_or_default()),
            Sys::WinSnap { dir, .. } => format!("snap window {dir}"),
            Sys::ShowDesktop => "show the desktop".into(),
            Sys::ClipGet => "read the clipboard".into(),
            Sys::ClipSet { text } => format!("copy \"{}\" to the clipboard", clip(text, 40)),
            Sys::FileList { path } => format!("list {}", clip(path, 60)),
            Sys::FileRead { path } => format!("read file {}", clip(path, 60)),
            Sys::FileWrite { path, append, .. } => format!("{} {}", if *append { "add to" } else { "write" }, clip(path, 60)),
            Sys::FileMkdir { path } => format!("make folder {}", clip(path, 60)),
            Sys::FileCopy { from, to } => format!("copy {} → {}", clip(from, 40), clip(to, 40)),
            Sys::FileMove { from, to } => format!("move {} → {}", clip(from, 40), clip(to, 40)),
            Sys::FileDelete { path } => format!("recycle {}", clip(path, 60)),
            Sys::FileFind { root, pattern } => format!("find \"{}\" in {}", clip(pattern, 30), clip(root, 40)),
            Sys::FileReveal { path } => format!("show {} in Explorer", clip(path, 60)),
            Sys::Volume { v } => match v {
                control::Vol::Get => "check the volume".into(),
                control::Vol::Set(x) => format!("set volume to {:.0}%", x * 100.0),
                control::Vol::Step(d) => format!("volume {} {:.0}", if *d >= 0.0 { "up" } else { "down" }, d.abs() * 100.0),
                control::Vol::Mute(m) => if *m { "mute".into() } else { "unmute".into() },
            },
            Sys::Processes => "list running programs".into(),
            Sys::Kill { name } => format!("end {}", clip(name, 40)),
            Sys::Lock => "lock the PC".into(),
            Sys::Info => "read system facts".into(),
        },
    }
}

/// A step as a short sentence for the on-screen caption: "click #4" reads "Clicking #4".
fn caption(text: &str) -> String {
    let t = clip(text, 70);
    let (verb, rest) = t.split_once(' ').unwrap_or((t.as_str(), ""));
    let ing = match verb {
        "click" | "double-click" | "triple-click" => "Clicking",
        "type" => "Typing",
        "press" => "Pressing",
        "open" => "Opening",
        "scroll" => "Scrolling",
        "drag" => "Dragging",
        "move" => "Moving",
        "say" => "Saying",
        "set" => "Filling in",
        "paste" => "Pasting",
        "read" => "Reading",
        "list" => "Listing",
        "write" => "Writing",
        "copy" => "Copying",
        "recycle" => "Recycling",
        "find" => "Finding",
        "focus" => "Focusing",
        "wait" => "Waiting",
        "snap" => "Snapping",
        "bring" => "Bringing",
        "minimise" => "Minimising",
        "maximise" => "Maximising",
        "close" => "Closing",
        "make" => "Making",
        "show" => "Showing",
        "end" => "Ending",
        "lock" => "Locking",
        "point" => "Pointing",
        "box" | "circle" | "arrow" | "label" => "Drawing",
        _ => "",
    };
    if ing.is_empty() {
        let mut c = t.chars();
        c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
    } else if matches!(ing, "Drawing") {
        format!("{ing} {verb} {rest}").trim().to_string()
    } else {
        format!("{ing} {rest}").trim().to_string()
    }
}

/// Typed text is kept out of the audit log; only its length is recorded.
fn redact(text: &str) -> String {
    for p in ["paste", "set #", "copy \""] {
        if text.starts_with(p) {
            let n = text.chars().filter(|c| *c != '"').count();
            return format!("{} (~{n} characters)", p.trim_end_matches([' ', '#', '"']));
        }
    }
    if let Some(rest) = text.strip_prefix("type") {
        let n = rest.chars().filter(|c| *c != '"').count();
        return format!("type (~{n} characters)");
    }
    text.to_string()
}
