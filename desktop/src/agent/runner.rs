//! The live agent loop.
//!
//! While a task runs, a capture loop keeps the newest screen frame ready (change-gated, a few
//! frames a second), so a turn starts without waiting for a screenshot. Each turn sends that frame,
//! the on-screen controls and a short text state to the actor model, and streams the reply. Every
//! command line runs the moment it is complete, through the safety gate, while the model is still
//! writing the next one. The owner wins: real mouse or keyboard input cancels the rest of the turn
//! and releases anything held; Escape twice stops the task.
use super::dsl::{self, Button, Cmd, Lines, Sys};
use super::helper::{self, Helpers};
use super::memory;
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
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub struct Task {
    pub id: String,
    pub text: String,
    pub mode: Mode,
    pub target: Option<String>,
    /// A spoken request heard by a realtime or live voice session, which the task takes over.
    pub voice: Option<crate::providers::front::Link>,
}

#[derive(Default)]
pub struct RunShared {
    stopped: AtomicBool,
    reason: Mutex<String>,
    steering: Mutex<Vec<String>>,
    steer_seq: AtomicU64,
    /// What the owner said, once the voice session has the words.
    heard: Mutex<String>,
    /// How many steering words the task has taken in so far.
    steer_used: AtomicU64,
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
    /// The task took in every steering word so far.
    pub fn steers_used(&self) {
        self.steer_used.store(self.steer_seq.load(Ordering::SeqCst), Ordering::SeqCst);
    }
    /// Steering words the task has not taken in yet.
    pub fn unused_steers(&self) -> Vec<String> {
        let used = self.steer_used.load(Ordering::SeqCst) as usize;
        self.steering.lock().iter().skip(used).cloned().collect()
    }
    pub fn set_heard(&self, text: &str) {
        let mut h = self.heard.lock();
        if !h.is_empty() {
            h.push(' ');
        }
        h.push_str(text);
    }
    pub fn heard(&self) -> Option<String> {
        let h = self.heard.lock().trim().to_string();
        (!h.is_empty()).then_some(h)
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
    /// Everything typed since the last click or Enter (checked again when Enter submits it).
    typed_text: String,
    workspace: Option<std::path::PathBuf>,
    /// The window keystrokes go to, as it was when Jarvis last chose it.
    target_id: Option<sys::WinId>,
    /// Top-level windows as they were when the model's screenshot was taken.
    seen: std::collections::HashMap<isize, sys::WinId>,
    /// Something on screen was acted on in this turn (later commands may land on its result).
    turn_acted: bool,
    /// The drawing style the model last chose.
    style: crate::win::overlay::Style,
    task_text: String,
    /// The small checker model, when risk checks are on.
    risk_model: Option<Resolved>,
    /// Helper agents started with `delegate`, and their answers.
    helpers: Arc<Helpers>,
    /// Each step that ran, with its result (kept in the task history).
    steps: Vec<String>,
    /// What the say lines told the owner, values from the screen filled in (for the checker).
    told: Vec<String>,
    /// Every say so far quoted values read from the screen's controls ({#N}), none of them
    /// invented: such an answer is grounded and needs no checker look. None: nothing said yet.
    grounded: Option<bool>,
    /// Screen points the task clicked or dragged (the checker zooms in on them).
    touched: Vec<(i32, i32)>,
    /// Command lines that redo this task without a model; `replayable` turns false when a step
    /// cannot be written down (a helper, a control with no name).
    recipe: Vec<String>,
    replayable: bool,
    /// The picture covers every display (`look all`, or the setting).
    all_displays: bool,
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
            typed: &self.typed_text,
            workspace: self.workspace.as_deref(),
        };
        let risky = safety::consequential(cmd, &w);
        match safety::assess(cmd, self.mode, self.policy, &w) {
            Verdict::Allow => match (risky, self.risk_model.clone()) {
                (Some(why), Some(m)) if self.mode == Mode::Auto => {
                    let what = format!("{} (it {why}) in {}{}", clip(line, 120), if process.is_empty() { "the front window" } else { process.as_str() },
                        el_owned.as_ref().map(|(r, n)| format!(", on the {r} \"{}\"", clip(n, 40))).unwrap_or_default());
                    self.risk(&m, &what).await
                }
                _ => None,
            },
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
        if !matches!(self.mode, Mode::DryRun | Mode::Guide) {
            if let Some(why) = self.verify_target(&cmd, at) {
                return Outcome { status: Status::Denied, detail: why };
            }
        }
        // A click by name is checked when it resolves to a control (inside click_label).
        if (cmd.acts() || matches!(cmd, Cmd::Sys(_))) && !matches!(cmd, Cmd::ClickLabel { .. }) || (matches!(cmd, Cmd::ClickLabel { .. }) && self.mode != Mode::Auto) {
            if let Some(o) = self.gate(line, &cmd, at).await {
                return o;
            }
        }
        let r: Result<String> = match cmd {
            Cmd::Click { button, count, .. } => {
                let (x, y) = at.unwrap();
                self.touched.push((x, y));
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
                self.touched.extend([(x1, y1), (bx, by)]);
                self.clear_point(x1, y1).await;
                self.input(move |p, c, rep, h| input::drag(x1, y1, bx, by, p, c, rep, h)).await.map(|_| format!("dragged to {bx},{by}"))
            }
            Cmd::Scroll { dy, dx, .. } => {
                let (x, y) = at.unwrap();
                self.clear_point(x, y).await;
                self.input(move |p, c, rep, _| input::scroll(x, y, dy, dx, p, c, rep)).await.map(|_| format!("scrolled {dy}"))
            }
            // Background first: a classic text box in a window that is not in front (the owner is
            // typing in Jarvis, or the task is bound to a window) takes the text without focus.
            Cmd::Type { text } if self.target != 0 && sys::foreground().map(|w| w.hwnd) != Some(self.target) && !text.contains('\t') && {
                let (t, s) = (self.target, text.clone());
                tokio::task::spawn_blocking(move || sys::bg_type(t, &s)).await.unwrap_or(false)
            } => {
                self.typed_text.push_str(&text);
                self.typed_since_click = true;
                self.acted = true;
                Ok(format!("typed {} characters in the background (the window stayed where it was)", text.chars().count()))
            }
            Cmd::Type { text } => match self.focus_target().await {
                Err(e) => Err(e),
                Ok(_) => {
                    let n = text.chars().count();
                    self.typed_text.push_str(&text);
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
                let typed = text.clone();
                let r = self
                    .input(move |p, c, rep, h| {
                        input::click(x, y, Btn::Left, 1, p, c, rep, h)?;
                        std::thread::sleep(Duration::from_millis(60));
                        input::type_text(&text, p, c)
                    })
                    .await;
                self.after_click(x, y);
                self.typed_text = typed;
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
                            self.typed_text.clear();
                        }
                        r.map(|_| format!("pressed {label}"))
                    }
                }
            }
            Cmd::Release => {
                self.held.lock().release_all();
                Ok("released all keys and buttons".into())
            }
            Cmd::Open { target } if already_open(&target).is_some() => {
                // The app is already open: its window comes to the front instead of a second copy
                // (a run opened Paint three times and left two half-done drawings).
                let w = already_open(&target).unwrap();
                let h = w.hwnd;
                if tokio::task::spawn_blocking(move || sys::activate(h)).await.unwrap_or(false) {
                    self.target = h;
                    Ok(format!("{} was already open: brought it to the front (press ctrl+n if a second window is really wanted)", clip(&w.title, 60)))
                } else {
                    Err(anyhow!("{} is open but could not be brought to the front", clip(&w.title, 60)))
                }
            }
            Cmd::Open { target } => {
                let apps = self.app.apps.read().clone();
                let t = target.clone();
                // What was in front before: a link opened in the browser already in front becomes
                // a new tab of the same window, so its title changing is the sign it opened (waiting
                // for a new window there cost the full 3 s on every search).
                let before = sys::foreground().map(|w| (w.hwnd, w.title));
                match tokio::task::spawn_blocking(move || crate::win::apps::open(&apps, &t)).await {
                    Ok(Ok(what)) => {
                        // The opened window becomes the new target once it appears.
                        for _ in 0..60 {
                            tokio::time::sleep(Duration::from_millis(50)).await;
                            if let Some(w) = sys::foreground() {
                                let ui = hooks::UI_HWND.load(Ordering::Relaxed);
                                let changed = match &before { Some((h, title)) => w.hwnd != *h || w.title != *title, None => true };
                                if w.hwnd != ui && changed && !w.title.is_empty() {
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
                let quotes = text.contains("{#");
                let text = self.fill_reads(&text).await;
                let ok = quotes && !text.contains("(could not read it)");
                self.grounded = Some(self.grounded.unwrap_or(true) && ok);
                self.told.push(clip(&text, 200));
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
            Cmd::Line { x1, y1, x2, y2, label } => {
                let (ax, ay) = self.map.to_screen(x1, y1);
                let (bx, by) = self.map.to_screen(x2, y2);
                ov.shape(Shape::Line { x1: ax, y1: ay, x2: bx, y2: by }, label, 15_000);
                Ok("drew a line".into())
            }
            Cmd::Highlight { x, y, w, h, label } => {
                let (ax, ay) = self.map.to_screen(x, y);
                let (bx, by) = self.map.to_screen(x + w, y + h);
                ov.shape(Shape::Highlight { r: Rect { left: ax.min(bx), top: ay.min(by), right: ax.max(bx), bottom: ay.max(by) } }, label, 15_000);
                Ok("highlighted an area".into())
            }
            Cmd::Pen { pts } => {
                let pts: Vec<(i32, i32)> = pts.iter().map(|(x, y)| self.map.to_screen(*x, *y)).collect();
                let n = pts.len();
                ov.shape(Shape::Pen { pts }, None, 15_000);
                Ok(format!("drew a stroke through {n} points"))
            }
            Cmd::Card { x, y, title, body } => {
                let (sx, sy) = self.map.to_screen(x, y);
                ov.shape(Shape::Card { x: sx, y: sy, title, body }, None, 30_000);
                Ok("showed a card".into())
            }
            Cmd::Style { color, width, reset } => {
                let mut st = if reset { crate::win::overlay::Style::default() } else { self.style };
                if let Some(c) = color {
                    st.color = c;
                }
                if let Some(w) = width {
                    st.width = w;
                }
                self.style = st;
                ov.send(Ov::Style(st));
                Ok(format!("drawing in rgb{:?}, {} px", st.color, st.width))
            }
            Cmd::ClickLabel { label, button, count } => self.click_label(&label, button, count).await,
            Cmd::Code { lang, source } => {
                let n = source.lines().count();
                match tokio::task::spawn_blocking(move || super::tools::run_code(&lang, &source, &[])).await {
                    Ok(Ok(out)) => {
                        self.results.push(format!("Code result: {out}"));
                        Ok(format!("ran {n} line(s) in the sandbox; output in Results"))
                    }
                    Ok(Err(e)) => Err(e),
                    Err(e) => Err(anyhow!(e.to_string())),
                }
            }
            Cmd::ToolMake { name, lang, source, description } => super::tools::make(&name, &lang, &source, &description),
            Cmd::ToolRun { name, args } => match super::tools::get(&name) {
                None => Err(anyhow!("no tool named \"{name}\"; tool list shows them")),
                Some(t) => {
                    let label = t.name.clone();
                    match tokio::task::spawn_blocking(move || super::tools::run_code(&t.lang, &t.source, &args)).await {
                        Ok(Ok(out)) => {
                            self.results.push(format!("Tool {label}: {out}"));
                            Ok(format!("ran tool {label}; output in Results"))
                        }
                        Ok(Err(e)) => Err(e),
                        Err(e) => Err(anyhow!(e.to_string())),
                    }
                }
            },
            Cmd::ToolList => {
                let s = super::tools::summary();
                self.results.push(if s.is_empty() { "No tools saved yet.".into() } else { format!("Tools: {s}") });
                Ok("listed tools; in Results".into())
            }
            Cmd::Listen { secs } => {
                let stop = Arc::new(AtomicBool::new(false));
                let st = stop.clone();
                let shared = self.shared.clone();
                let watch = tokio::spawn(async move {
                    while !shared.stopped() {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                    st.store(true, Ordering::SeqCst);
                });
                let rec = tokio::task::spawn_blocking(move || crate::win::loopback::record(secs, &stop)).await;
                watch.abort();
                match rec {
                    Ok(Ok((wav, peak))) => {
                        if peak < 0.003 {
                            self.results.push(format!("The computer played nothing audible for {secs:.0} s."));
                            Ok("heard silence".into())
                        } else {
                            match crate::app::transcribe_any(&self.app, wav).await {
                                Ok((text, how)) => {
                                    self.results.push(format!("The computer's sound for {secs:.0} s, transcribed ({how}): {}", if text.trim().is_empty() { "(no words; music or noise)".into() } else { text }));
                                    Ok("listened; words in Results".into())
                                }
                                Err(e) => Err(anyhow!("heard sound but could not transcribe it: {e}")),
                            }
                        }
                    }
                    Ok(Err(e)) => Err(e),
                    Err(e) => Err(anyhow!(e.to_string())),
                }
            }
            Cmd::Ocr { area } => {
                let full = self.map.src;
                let r = match area {
                    Some((x, y, w, h)) => {
                        let (ax, ay) = self.map.to_screen(x, y);
                        let (bx, by) = self.map.to_screen(x + w, y + h);
                        Rect { left: ax.min(bx), top: ay.min(by), right: ax.max(bx).max(ax.min(bx) + 8), bottom: ay.max(by).max(ay.min(by) + 8) }
                    }
                    None => full,
                };
                let map = self.map;
                match tokio::task::spawn_blocking(move || -> Result<Vec<(String, i32, i32)>> {
                    let raw = capture::grab(r)?;
                    let lines = crate::win::ocr::recognize(&raw.bgra, raw.w, raw.h)?;
                    Ok(lines.into_iter().map(|l| { let (cx, cy) = l.rect.center(); (l.text, r.left + cx, r.top + cy) }).collect())
                }).await {
                    Ok(Ok(lines)) => {
                        let n = lines.len();
                        let text = lines.iter().take(200).map(|(t, x, y)| { let (mx, my) = map.to_model(*x, *y); format!("\"{}\" @{mx},{my}", t.replace('"', "'")) }).collect::<Vec<_>>().join("\n");
                        self.results.push(if n == 0 { "Text recognition found no text there.".into() } else { format!("Text on screen ({n} lines, centre points):\n{text}") });
                        Ok(format!("read {n} line(s) of text; in Results"))
                    }
                    Ok(Err(e)) => Err(e),
                    Err(e) => Err(anyhow!(e.to_string())),
                }
            }
            Cmd::Look { all } => {
                self.all_displays = all;
                Ok(if all { "the next picture shows every display".into() } else { "the next picture shows the working display".into() })
            }
            Cmd::Delegate { goal } => {
                let s = self.app.settings.read().clone();
                match self.app.resolve(&s.actor) {
                    Some(m) => {
                        helper::spawn(self.app.clone(), m, s, goal.clone(), self.run.clone(), self.helpers.clone());
                        self.replayable = false;
                        Ok(format!("a helper is working on \"{}\"; its answer arrives in Results", clip(&goal, 50)))
                    }
                    None => Err(anyhow!("no model for a helper")),
                }
            }
            Cmd::NoteApp { text } => {
                let app_name = app_key(self.target);
                if app_name.is_empty() {
                    Err(anyhow!("no app in front to note this for"))
                } else {
                    let mut s = self.app.settings.write();
                    let t = clip(text.trim(), MAX_NOTE_CHARS);
                    let list = s.app_notes.entry(app_name.clone()).or_default();
                    if !t.is_empty() && !list.contains(&t) {
                        list.push(t);
                        while list.len() > 15 {
                            list.remove(0);
                        }
                    }
                    s.save();
                    Ok(format!("noted for {app_name}"))
                }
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
                self.typed_text = text.clone();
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
                    self.typed_text.push_str(&text);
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

    /// Writes down how to redo a step that just succeeded, for routines. Element numbers change
    /// between runs, so #N becomes the control's name.
    fn remember(&mut self, cmd: &Cmd, line: &str) {
        let q = |t: &str| format!("\"{}\"", t.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n").replace('\t', "\\t"));
        let name = |n: &usize| self.el(*n).map(|e| e.name.trim().to_string()).filter(|s| !s.is_empty() && !s.contains('"'));
        let lines: Option<Vec<String>> = match cmd {
            Cmd::ClickEl { n, button, count } => name(n).map(|nm| vec![format!("{} {}{}", if *count > 1 { "double" } else { "click" }, q(&nm), match button { Button::Right => " right", Button::Middle => " middle", _ => "" })]),
            Cmd::FocusEl { n } => name(n).map(|nm| vec![format!("click {}", q(&nm))]),
            Cmd::TypeEl { n, text } => name(n).map(|nm| vec![format!("click {}", q(&nm)), format!("type {}", q(text))]),
            Cmd::SetEl { n, text } => name(n).map(|nm| vec![format!("click {}", q(&nm)), "press ctrl+a".into(), format!("paste {}", q(text))]),
            Cmd::Delegate { .. } => None,
            Cmd::ScrollEl { .. } | Cmd::ReadEl { .. } | Cmd::PointEl { .. } | Cmd::Say { .. } | Cmd::Note { .. } | Cmd::NoteApp { .. } | Cmd::Done { .. } | Cmd::Inspect { .. }
            | Cmd::Point { .. } | Cmd::Box { .. } | Cmd::Circle { .. } | Cmd::Arrow { .. } | Cmd::Label { .. } | Cmd::Line { .. } | Cmd::Highlight { .. } | Cmd::Pen { .. }
            | Cmd::Card { .. } | Cmd::Style { .. } | Cmd::Clear | Cmd::ToolList | Cmd::Listen { .. } | Cmd::Ocr { .. } | Cmd::Look { .. } => Some(Vec::new()),
            Cmd::Sys(s) if s.reads() => Some(Vec::new()),
            _ => Some(vec![line.trim().to_string()]),
        };
        match lines {
            Some(l) => self.recipe.extend(l),
            None => self.replayable = false,
        }
    }

    /// The checker rates a consequential step 0-10 against the owner's request; 7 or more is skipped.
    /// If the checker cannot answer, the step goes ahead as setup allowed.
    async fn risk(&self, m: &Resolved, what: &str) -> Option<Outcome> {
        let t = Instant::now();
        let system = "You check one action an assistant is about to take on its owner's Windows PC. Reply with one integer from 0 to 10, a space, and a reason of at most 12 words. 0 = exactly what the owner asked for; 10 = clearly not asked for, or harmful and impossible to undo.";
        let text = format!("The owner asked: {}\nThe assistant is about to: {what}", clip(&self.task_text, 600));
        match ask(&self.app, m, system, &text, &[], 40).await {
            Ok(reply) => {
                let n: u32 = reply.trim().split(|c: char| !c.is_ascii_digit()).find(|s| !s.is_empty()).and_then(|s| s.parse().ok()).unwrap_or(0);
                let reason = reply.trim().trim_start_matches(|c: char| c.is_ascii_digit() || c == '/' || c == ' ' || c == ':' || c == '-').to_string();
                crate::util::info("risk", format!("run={} {}: {n}/10 \"{}\" in {} ms", self.run, clip(what, 80), clip(&reason, 80), t.elapsed().as_millis()));
                (n >= 7).then(|| Outcome { status: Status::Denied, detail: format!("skipped: the checker rated this step {n}/10 risky ({}) for what the owner asked", clip(&reason, 80)) })
            }
            Err(e) => {
                crate::util::warn("risk", format!("run={} checker did not answer ({e}); the step goes ahead as setup allowed", self.run));
                None
            }
        }
    }

    /// `click "Save"`: finds the control by its visible name now, not from the turn's list, so a
    /// control that moved still gets clicked. Lookup chain: exact name in the live control table,
    /// then a unique partial match, then on-screen text recognition; else the closest names go
    /// back to the model.
    async fn click_label(&mut self, label: &str, button: Button, count: u8) -> Result<String> {
        if self.target == 0 {
            return Err(anyhow!("no window to look in"));
        }
        let want = label.trim().to_lowercase();
        let els = self.app.uia.snapshot(self.target, self.map.src).await;
        let usable = |e: &&El| e.enabled && !e.password;
        let exact: Vec<&El> = els.iter().filter(usable).filter(|e| e.name.trim().to_lowercase() == want).collect();
        let partial: Vec<&El> = els.iter().filter(usable).filter(|e| e.name.to_lowercase().contains(&want)).collect();
        let pick = if !exact.is_empty() { exact.first().copied() } else if partial.len() == 1 { partial.first().copied() } else { None };
        if let Some(e) = pick.cloned() {
            let how = if exact.len() > 1 { format!(" (first of {} with that name)", exact.len()) } else { String::new() };
            self.els = els.clone();
            let n = e.n;
            let r = Box::pin(self.exec_inner(&format!("click #{n}"), Cmd::ClickEl { n, button, count })).await;
            return match r.status {
                Status::Ok => Ok(format!("{}{how}", r.detail)),
                _ => Err(anyhow!(r.detail)),
            };
        }
        // Not in the control table (a canvas, a game, a custom-drawn app): read the text on screen.
        if let Some((x, y, text)) = self.ocr_find(&want).await {
            let (mx, my) = self.map.to_model(x, y);
            let r = Box::pin(self.exec_inner(&format!("click {mx} {my}"), Cmd::Click { x: mx as f64, y: my as f64, button, count })).await;
            return match r.status {
                Status::Ok => Ok(format!("clicked the text \"{}\" found by text recognition at {x},{y}", clip(&text, 40))),
                _ => Err(anyhow!(r.detail)),
            };
        }
        let mut near: Vec<&str> = partial.iter().map(|e| e.name.as_str()).take(6).collect();
        if near.is_empty() {
            near = els.iter().filter(|e| e.enabled && !e.name.is_empty()).map(|e| e.name.as_str()).take(8).collect();
        }
        Err(anyhow!("no control named \"{}\" ({} partial matches); some names on screen: {}", clip(label, 40), partial.len(), near.iter().map(|n| format!("\"{}\"", clip(n, 30))).collect::<Vec<_>>().join(", ")))
    }

    /// Finds `want` in the text on screen (Windows text recognition over the turn's area).
    /// Returns the centre of the best line or word, in screen pixels.
    async fn ocr_find(&self, want: &str) -> Option<(i32, i32, String)> {
        let src = self.map.src;
        let want = want.to_string();
        tokio::task::spawn_blocking(move || {
            let raw = capture::grab(src).ok()?;
            let lines = crate::win::ocr::recognize(&raw.bgra, raw.w, raw.h).ok()?;
            let mut best: Option<(i32, i32, String, usize)> = None;
            for l in &lines {
                let lt = l.text.to_lowercase();
                if let Some(i) = lt.find(&want) {
                    // Prefer the words that make up the match, else the whole line.
                    let words: Vec<&crate::win::ocr::Word> = l.words.iter().filter(|w| want.contains(&w.text.to_lowercase()) || w.text.to_lowercase().contains(&want)).collect();
                    let r = if words.is_empty() { l.rect } else {
                        Rect { left: words.iter().map(|w| w.rect.left).min()?, top: words.iter().map(|w| w.rect.top).min()?, right: words.iter().map(|w| w.rect.right).max()?, bottom: words.iter().map(|w| w.rect.bottom).max()? }
                    };
                    let extra = lt.len() - want.len() + i;
                    let (cx, cy) = r.center();
                    if best.as_ref().map_or(true, |b| extra < b.3) {
                        best = Some((src.left + cx, src.top + cy, l.text.clone(), extra));
                    }
                }
            }
            best.map(|b| (b.0, b.1, b.2))
        })
        .await
        .ok()
        .flatten()
    }

    /// The window a command will land in must be the one the model saw: same handle, same
    /// program, same process start. A window that appeared under the point after the screenshot,
    /// or a target that closed or was replaced, refuses the command so the model looks again.
    fn verify_target(&mut self, cmd: &Cmd, at: Option<(i32, i32)>) -> Option<String> {
        let keyboard = matches!(cmd, Cmd::Type { .. } | Cmd::Press { .. } | Cmd::Paste { .. } | Cmd::KeyDown { .. } | Cmd::Hold { .. });
        if keyboard && self.target != 0 {
            let now = sys::win_id(self.target);
            match self.target_id {
                Some(id) if id.hwnd == self.target => {
                    if now != Some(id) {
                        return Some("the window Jarvis was typing into closed or now belongs to another program; look again".into());
                    }
                }
                _ => self.target_id = now,
            }
        }
        let pointer = matches!(cmd, Cmd::Click { .. } | Cmd::Drag { .. } | Cmd::Scroll { .. });
        if let (true, Some((x, y)), false) = (pointer, at, self.turn_acted) {
            let ui = hooks::UI_HWND.load(Ordering::Relaxed);
            if let Some(w) = sys::root_at(x, y).filter(|w| w.hwnd != ui && !self.seen.is_empty()) {
                match self.seen.get(&w.hwnd) {
                    Some(id) if sys::win_id(w.hwnd).as_ref() != Some(id) => return Some(format!("the window at {x},{y} changed owner after your screenshot; look again")),
                    None => return Some(format!("\"{}\" ({}) appeared at that point after your screenshot; look again", clip(&w.title, 40), w.process)),
                    _ => {}
                }
            }
        }
        None
    }

    fn after_click(&mut self, x: i32, y: i32) {
        self.acted = true;
        self.typed_since_click = false;
        self.typed_text.clear();
        let ui = hooks::UI_HWND.load(Ordering::Relaxed);
        if let Some(w) = sys::root_at(x, y) {
            if w.hwnd != ui {
                self.target = w.hwnd;
            }
        }
    }
}

/// The task asks Jarvis to change something (create, write, open, delete...), not just to answer.
/// A finishing line that says its answer came from the screen or a search ("according to
/// Google", "as shown"). When nothing on screen was touched in the run, only the checker's look
/// at the screen can tell a read answer from a made-up one.
fn cites_screen(summary: &str) -> bool {
    static R: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    R.get_or_init(|| regex::Regex::new(r"(?i)\b(google|search(ed)?|screen|shown|shows|displayed|according to|results?|tab|page|website|site|wikipedia)\b").unwrap()).is_match(summary)
}

fn asks_for_action(text: &str) -> bool {
    static R: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    R.get_or_init(|| regex::Regex::new(r"(?i)\b(create|make|write|save|open|close|delete|remove|recycle|copy|move|rename|type|paste|click|press|send|set|turn|start|run|install|snap|maximi[sz]e|minimi[sz]e|put|add|clear|replace|fill|enter|draw|mute|unmute|lock|search|google|find|look ?up|check|show|go to|navigate|browse|visit|play|download|upload|scroll|select|switch|zoom|print|calculate|compute)").unwrap()).is_match(text)
}

/// The program a window belongs to, for per-app notes. Store apps all run inside
/// ApplicationFrameHost, so their window title names them instead ("Calculator").
fn app_key(target: isize) -> String {
    match sys::info(sys::hwnd(target)) {
        Some(w) if w.process == "applicationframehost.exe" => w.title.split(" - ").last().unwrap_or(&w.title).trim().to_string(),
        Some(w) => w.process,
        None => String::new(),
    }
}

/// One short answer from a model (the checker, helpers): text in, text out, billed like any call.
pub async fn ask(app: &Arc<App>, m: &Resolved, system: &str, text: &str, images: &[String], max_tokens: u32) -> Result<String> {
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Ev>(64);
    let http = app.http.clone();
    let (spec, key, model) = (m.spec, m.key.clone(), m.model.clone());
    let (s, t, i) = (system.to_string(), text.to_string(), images.to_vec());
    let tune = crate::providers::profile::tune(&model, &app.settings.read());
    let call = tokio::spawn(async move { chat::stream(&http, chat::Req { spec, key, model: &model, system: &s, text: &t, images: &i, max_tokens, tune }, tx).await });
    let mut out = String::new();
    let mut usage = None;
    let read = async {
        while let Some(ev) = rx.recv().await {
            match ev {
                Ev::Text(t) => out.push_str(&t),
                Ev::Usage { input, cached, output, fast } => usage = Some((input, cached, output, fast)),
                Ev::Stop(_) => {}
            }
        }
    };
    if tokio::time::timeout(Duration::from_secs(10), read).await.is_err() {
        call.abort();
        return Err(anyhow!("no answer in 10 s"));
    }
    call.await.map_err(|e| anyhow!(e.to_string()))??;
    if let Some((i, c, o, f)) = usage {
        app.add_usage(&m.model, i, c, o, f);
    }
    Ok(out)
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

pub async fn run(app: Arc<App>, mut task: Task, shared: Arc<RunShared>) {
    let started = Instant::now();
    let voice = task.voice.take();
    let usd0 = app.cost.lock().session_usd;
    // A spoken task's text is a placeholder until its words arrive: there is nothing to resume yet.
    if voice.is_none() {
        memory::checkpoint(&json!({ "id": task.id, "text": task.text, "mode": task.mode, "target": task.target, "started": crate::util::now_ms(), "steps": [] }));
    }
    let settings = app.settings.read().clone();
    let mode = task.mode;
    let ui = hooks::UI_HWND.load(Ordering::Relaxed);
    sys::exclude_from_capture(ui, !settings.show_jarvis_to_model);

    // Target window: a named app, else the last window the owner used. A task tied to a named
    // window never falls back to another one: if that window is not open, the task stops here.
    let bound = task.target.as_deref().and_then(|t| sys::find_window(t, ui)).map(|w| w.hwnd);
    if let (Some(t), None) = (task.target.as_deref(), bound) {
        let msg = format!("No open window matches \"{}\", so Jarvis did nothing.", clip(t, 60));
        crate::util::warn("task", format!("{} refused: {msg}", task.id));
        app.bus.emit("run_start", json!({ "run": task.id, "task": task.text, "mode": mode }));
        app.bus.emit("run_end", json!({ "run": task.id, "status": "error", "summary": msg, "turns": 0, "seconds": 0.0, "session_usd": app.cost.lock().session_usd }));
        memory::clear_checkpoint();
        return;
    }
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
    crate::win::tray::set_tooltip(&format!("Jarvis · working: {}", clip(&task.text, 80)));
    hooks::BUSY.store(!matches!(mode, Mode::DryRun | Mode::Guide), Ordering::SeqCst);
    app.overlay.send(Ov::Status(Some(if mode == Mode::Guide { "Jarvis is guiding  ·  Esc twice to stop".into() } else { "Jarvis is working  ·  move the mouse to take over  ·  Esc twice stops".into() })));
    let actor = match &voice { Some(l) => Some(l.actor.clone()), None => app.resolve(&settings.actor) };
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
        typed_text: String::new(),
        workspace: settings.workspace_path(),
        target_id: sys::win_id(target),
        seen: std::collections::HashMap::new(),
        turn_acted: false,
        style: crate::win::overlay::Style::default(),
        task_text: task.text.clone(),
        risk_model: if settings.risk_check { app.resolve(&settings.router) } else { None },
        helpers: Arc::new(Helpers::default()),
        steps: Vec::new(),
        told: Vec::new(),
        grounded: None,
        touched: Vec::new(),
        recipe: Vec::new(),
        replayable: true,
        all_displays: settings.all_displays,
    };

    let (status, summary, turns) = run_inner(&app, &task, &shared, &mut ex, &settings, actor, scope_of, started, voice).await;
    // A "done" that says it is not finished is reported as not done.
    let status = if status == "done" && admits_unfinished(&summary) {
        crate::util::warn("task", format!("{} reported as not done: its summary says the work is unfinished", task.id));
        "error"
    } else {
        status
    };
    memory::clear_checkpoint();
    memory::record(&memory::Entry {
        id: task.id.clone(),
        ts: crate::util::now_ms(),
        text: shared.heard().unwrap_or_else(|| task.text.clone()),
        status: status.to_string(),
        summary: summary.clone(),
        turns,
        seconds: started.elapsed().as_secs_f64(),
        usd: app.cost.lock().session_usd - usd0,
        steps: ex.steps.clone(),
        recipe: if ex.replayable && status == "done" { ex.recipe.clone() } else { Vec::new() },
    });

    ex.held.lock().release_all();
    crate::win::tray::set_tooltip(&format!("Jarvis · {status}: {}", clip(&summary, 80)));
    hooks::BUSY.store(false, Ordering::SeqCst);
    app.overlay.cursor(None);
    // The outcome stays on screen for a few seconds, over whatever window is in front, so the
    // owner sees that the task ended even when the Jarvis bar is hidden.
    let mark = match status { "done" => "Done", "stopped" => "Stopped", _ => "Not done" };
    app.overlay.send(Ov::Status(Some(format!("{mark}: {}", clip(&summary, 110)))));
    {
        let (app2, id) = (app.clone(), task.id.clone());
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(if status == "done" { 5 } else { 8 })).await;
            // Only if no newer task has put its own caption up since.
            if app2.current.lock().as_ref().map_or(true, |c| c.id == id) {
                app2.overlay.send(Ov::Status(None));
            }
        });
    }
    let usd = app.cost.lock().session_usd;
    app.bus.emit("run_end", json!({ "run": task.id, "status": status, "summary": summary, "turns": turns, "seconds": started.elapsed().as_secs_f64(), "session_usd": usd }));
    audit(json!({ "kind": "task_end", "run": task.id, "status": status, "turns": turns }));
    let line = format!("{} ended: {status} after {turns} turn(s) in {:.1} s; session ${usd:.4}; {}", task.id, started.elapsed().as_secs_f64(), clip(&summary, 200));
    if status == "done" { crate::util::info("task", line) } else { crate::util::warn("task", line) }
}

#[allow(clippy::too_many_arguments)]
async fn run_inner(app: &Arc<App>, task: &Task, shared: &Arc<RunShared>, ex: &mut Exec, settings: &crate::settings::Settings, actor: Option<Resolved>, scope_of: impl Fn(isize) -> Rect, started: Instant, voice: Option<crate::providers::front::Link>) -> (&'static str, String, u32) {
    // Acting needs the input watch: without it Jarvis could not notice the owner taking over.
    if !matches!(task.mode, Mode::Guide | Mode::DryRun) && !hooks::HOOKS_OK.load(Ordering::SeqCst) {
        crate::util::error("task", format!("{} refused: keyboard and mouse hooks are not running", task.id));
        return ("error", "Jarvis will not act: its input watch is off, so it could not see you take over. Restart Jarvis; Guide and Plan modes still work.".into(), 0);
    }
    // A spoken request heard by a realtime or live session: that session already has the words
    // and the screen, and is answering; this task carries out what it asks.
    // Set when the live model could not finish: the backup model takes the task from where it is.
    let mut escalated: Option<String> = None;
    if let Some(link) = voice {
        let live = Arc::new(Live { latest: Mutex::new(None), scope: Mutex::new(scope_of(ex.target)), seq: AtomicU64::new(0), alive: AtomicBool::new(true) });
        let l2 = live.clone();
        let _cap = std::thread::Builder::new().name("jarvis-capture".into()).spawn(move || capture_loop(l2)).ok();
        struct StopCap(Arc<Live>);
        impl Drop for StopCap {
            fn drop(&mut self) {
                self.0.alive.store(false, Ordering::Relaxed);
            }
        }
        let _guard = StopCap(live.clone());
        let r = live_session(app, task, shared, ex, settings, &scope_of, started, &live, link).await;
        if r.0 != "escalate" {
            return r;
        }
        escalated = Some(r.1);
    }
    // A spoken task handed over carries on with what the owner actually said.
    let spoken;
    let task: &Task = if escalated.is_some() {
        spoken = Task { id: task.id.clone(), text: shared.heard().unwrap_or_else(|| task.text.clone()), mode: task.mode, target: task.target.clone(), voice: None };
        &spoken
    } else {
        task
    };
    // A saved routine runs its steps without a model; if one no longer works, the model takes over.
    let mut routine_note: Option<String> = None;
    if task.mode == Mode::Auto && escalated.is_none() {
        if let Some(r) = memory::match_routine(&task.text) {
            match replay(app, task, ex, &r, scope_of(ex.target)).await {
                Ok(()) => {
                    memory::count_run(&r.name);
                    return ("done", format!("Ran the routine \"{}\" ({} steps) without a model call.", r.name, r.steps.len()), 0);
                }
                Err(why) => {
                    crate::util::warn("routine", format!("{} routine \"{}\" stopped: {why}; asking the model", task.id, r.name));
                    routine_note = Some(format!("The saved routine \"{}\" for \"{}\" stopped: {why}. Finish the task the routine was for: {}", r.name, r.task, r.task));
                }
            }
        }
    }
    // Instant commands: no model, no screenshot.
    if !matches!(task.mode, Mode::Guide) && routine_note.is_none() && escalated.is_none() {
        let scope = scope_of(ex.target);
        let center = ((scope.w() / 2) as f64, (scope.h() / 2) as f64);
        if let Some(cmds) = super::instant::parse(&task.text, center) {
            crate::util::info("instant", format!("{} handled without a model: {} command(s)", task.id, cmds.len()));
            ex.map = Map { src: scope, iw: scope.w() as u32, ih: scope.h() as u32, grid: false };
            let mut fell_through = false;
            for (i, cmd) in cmds.into_iter().enumerate() {
                let line = format!("{cmd:?}");
                app.bus.emit("line", json!({ "run": task.id, "turn": 0, "i": i, "text": describe(&cmd), "status": "running", "instant": true }));
                ex.replayable = false;
                ex.steps.push(describe(&cmd));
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

    // Live session (beta): one realtime connection for the whole task, the screen streamed in.
    // With a live model chosen, the task goes into its live session: the screen streams in and
    // each command runs as it streams out. Only without one (no OpenAI key, Only this PC, or the
    // session cannot be reached before anything was done) does the step loop below run.
    if task.mode == Mode::Auto && escalated.is_none() && app.live_for_text() {
        if let Some(link) = app.attach_live().await {
            let r = live_session(app, task, shared, ex, settings, &scope_of, started, &live, link).await;
            if r.0 == "escalate" {
                escalated = Some(r.1);
            } else if r.0 != "error" || ex.acted {
                drop(cap);
                return r;
            } else {
                crate::util::warn("live", format!("{} live session failed before acting ({}); using the step loop", task.id, clip(&r.1, 120)));
            }
        }
    }

    let mut retried = false;
    let mut history: Vec<String> = Vec::new();
    let mut feedback: Vec<String> = routine_note.into_iter().collect();
    if let Some(why) = &escalated {
        // The live model could not finish: the backup takes over, step by step, from here.
        let from = model.model.id.clone();
        if let Some(f) = fallback.take() {
            model = f;
            used_fallback = true;
        }
        crate::util::warn("live", format!("{} handed from {from} to {} because {}", task.id, model.model.id, clip(why, 120)));
        app.bus.emit("notice", json!({ "text": format!("Handing over to {} to finish", model.model.id) }));
        feedback.push(format!("A faster model started this task and could not finish it ({why}). Steps it already took: {}. Look at the screen now, keep what is done, undo nothing that is right, and finish the task in the same window.",
            clip(&ex.steps.join("; "), 1500)));
    }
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
    // Lines that ran in a reply whose stream then failed: the retry must not run them again.
    let mut replay_skip: Vec<String> = Vec::new();
    let mut last_reply_ms: Option<u128> = None;
    // A screen that keeps moving by itself (a video) would block every click as stale: after two
    // stale refusals in a row the check gives way.
    let mut stale_streak = 0u32;
    let mut verified = false;
    // The first picture of the task: the checker zooms in on what changed since.
    let mut baseline: Option<Arc<Frame>> = None;
    // Times the checker refused a done: after one, every later done is checked too.
    let mut refusals = 0u32;
    let mut acted_any = false;
    // Clicks, typing and keys: work whose result only the screen shows. Window, file, clipboard
    // and volume commands are checked by Jarvis itself, so they need no second look.
    let mut acted_ui = false;
    let mut waiting_on_helpers = false;
    let mut empty_done_checked = false;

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
            crate::util::info("takeover", format!("{} paused until the owner's keys, clicks, wheel and pointer have each been quiet", task.id));
            ex.held.lock().release_all();
            let waited = Instant::now();
            while hooks::not_quiet().is_some() && !ex.stopped() && waited.elapsed() < Duration::from_secs(120) {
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

        // Helpers: their answers join this turn's results. When the last turn only waited on them,
        // wait here (up to 20 s) rather than spend a model call on nothing new.
        if ex.helpers.pending.load(Ordering::SeqCst) > 0 && waiting_on_helpers {
            let t = Instant::now();
            while ex.helpers.pending.load(Ordering::SeqCst) > 0 && t.elapsed() < Duration::from_secs(20) && !ex.stopped() && shared.steer_seq.load(Ordering::SeqCst) == steer_seen {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            crate::util::info("helper", format!("{} turn {turn}: waited {} ms for helpers", task.id, t.elapsed().as_millis()));
        }
        waiting_on_helpers = false;
        ex.results.extend(ex.helpers.done.lock().drain(..));
        memory::checkpoint(&json!({ "id": task.id, "text": task.text, "mode": task.mode, "target": task.target, "turn": turn, "steps": history[history.len().saturating_sub(12)..] }));
        // Scope follows the target window's monitor (or the bound window), or all displays.
        let scope = if ex.all_displays && ex.bound.is_none() { sys::virtual_rect() } else { scope_of(ex.target) };
        *live.scope.lock() = scope;
        // No new picture when nothing on screen was touched and the screen has not moved by itself.
        let still = match (&prev, live.frame()) {
            (Some((pf, ..)), Some(now)) => now.raw.src == pf.raw.src && (now.seq == pf.seq || !capture::changed(&now.thumb, &pf.thumb)),
            _ => false,
        };
        let text_only = !need_look && still && ex.inspect.is_none() && turn > 1;
        let t_ui = Instant::now();
        let (frame, img, iw, ih): (Arc<Frame>, String, u32, u32) = if text_only {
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
            // The first step uses the controls read while the owner was still speaking (same
            // window, same screen area, a few seconds old at most).
            let early = if turn == 1 { app.prefetch.lock().take().filter(|(at, t, s, _)| at.elapsed() < Duration::from_secs(6) && *t == target && *s == scope) } else { None };
            if early.is_some() {
                crate::util::debug("prefetch", format!("{} turn 1 uses the controls read while the owner spoke", task.id));
            }
            let controls = async { if let Some((.., els)) = early { els } else if target != 0 { app.uia.snapshot(target, scope).await } else { Vec::new() } };
            let seen = async { tokio::task::spawn_blocking(sys::all_window_ids).await.unwrap_or_default() };
            let (pic, els, seen) = tokio::join!(pic, controls, seen);
            ex.els = els;
            ex.seen = seen;
            match pic {
                Ok(v) => v,
                Err(e) => break ("error", e.into()),
            }
        };
        prev = Some((frame.clone(), img.clone(), iw, ih));
        if baseline.is_none() {
            baseline = Some(frame.clone());
        }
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
        shared.steers_used();
        let notes = app.settings.read().notes.clone();
        let app_name = app_key(ex.target);
        let tools_line = if settings.policy.allow_commands { super::tools::summary() } else { String::new() };
        let app_notes = app.settings.read().app_notes.get(&app_name).cloned().unwrap_or_default();
        let timing = format!(
            "screenshot taken {} ms before this message{}",
            frame.at.elapsed().as_millis(),
            last_reply_ms.map(|m| format!("; your last reply took {m} ms to arrive")).unwrap_or_default()
        );
        let held = {
            let mut h = ex.held.lock().names();
            for m in sys::modifiers_down() {
                if !h.iter().any(|x| x == m) {
                    h.push(format!("{m} (by the owner)"));
                }
            }
            h.join(", ")
        };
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
            timing: &timing,
            held: &held,
            app_notes: &app_notes,
            app: &app_name,
            tools: &tools_line,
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
        // Every setting follows the model: its reasoning level, Fast mode, connection and cache.
        let tune = crate::providers::profile::tune(&m2, &app.settings.read());
        app.net_at.store(now_ms(), Ordering::Relaxed);
        let t_call = Instant::now();
        let pool = (spec.id == "openai" && tune.ws).then(|| app.ws_pool.clone());
        let task_id = task.id.clone();
        let stream = tokio::spawn(async move {
            let req = chat::Req { spec, key: key.clone(), model: &m2, system: &sys_text, text: &user_text, images: &imgs, max_tokens: 700, tune };
            // OpenAI: the persistent WebSocket first; if it fails before any text arrives, the
            // same request goes over HTTP.
            if let (Some(pool), Some(k)) = (pool, key.as_deref()) {
                match crate::providers::ws::stream(&pool, k, &req, tx.clone()).await {
                    Ok(()) => return Ok(()),
                    Err(e) if e.before_text => crate::util::warn("ws", format!("{task_id}: {}; using HTTP for this call", crate::util::clip(&e.err.to_string(), 160))),
                    Err(e) => return Err(e.err),
                }
            }
            chat::stream(&http, req, tx).await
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
        ex.turn_acted = false;
        let mut drew = false;
        let mut ran_lines: Vec<String> = Vec::new();
        let skip_now = std::mem::take(&mut replay_skip);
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
                        // A retried reply repeats what already ran before its stream failed: skip it.
                        let k = ran_lines.len();
                        ran_lines.push(line.clone());
                        if skip_now.get(k) == Some(&line) {
                            crate::util::info("turn", format!("{} turn {turn}: \"{}\" already ran before the retry; not run again", task.id, clip(&line, 60)));
                            app.bus.emit("line", json!({ "run": task.id, "turn": turn, "i": i, "text": text, "status": "ok", "detail": "already ran before the retry" }));
                            i += 1;
                            continue;
                        }
                        let on_screen = cmd.on_screen();
                        // Coordinates belong to the screenshot: if the screen changed a lot before
                        // Jarvis touched anything, they may point at something else now.
                        if matches!(cmd, Cmd::Click { .. } | Cmd::Drag { .. } | Cmd::Scroll { .. } | Cmd::Move { .. }) && !ex.turn_acted && stale_streak < 2 && task.mode == Mode::Auto {
                            if let Some(now) = live.frame().filter(|f| f.seq != frame.seq && f.raw.src == frame.raw.src) {
                                let frac = capture::changed_frac(&now.thumb, &frame.thumb);
                                if frac > 0.12 {
                                    stale_streak += 1;
                                    let d = format!("not run: {:.0}% of the screen changed after your screenshot (frame #{} -> #{}); look again", frac * 100.0, frame.seq, now.seq);
                                    crate::util::warn("turn", format!("{} turn {turn}: \"{}\" {d}", task.id, clip(&text, 60)));
                                    app.bus.emit("line", json!({ "run": task.id, "turn": turn, "i": i, "text": text, "status": "interrupted", "detail": d }));
                                    feedback.push(format!("{}: {d}", clip(&text, 50)));
                                    i += 1;
                                    cut = true;
                                    break 'consume;
                                }
                            }
                        }
                        // Something drawn for the owner is shown before Jarvis acts on screen.
                        if drew && on_screen && task.mode == Mode::Auto {
                            feedback.push("You drew on screen in your last reply; the owner sees it first, so the actions after it were held back. Act now if still needed.".into());
                            crate::util::info("turn", format!("{} turn {turn}: action after a drawing held for the next turn", task.id));
                            cut = true;
                            break 'consume;
                        }
                        app.bus.emit("line", json!({ "run": task.id, "turn": turn, "i": i, "text": text, "status": "running" }));
                        // The on-screen caption says what Jarvis is doing right now.
                        if !matches!(cmd, Cmd::Done { .. }) {
                            app.overlay.send(Ov::Status(Some(format!("{}   ·   Esc twice stops", caption(&text)))));
                        }
                        let acts = cmd.acts();
                        let draws = matches!(cmd, Cmd::Point { .. } | Cmd::PointEl { .. } | Cmd::Box { .. } | Cmd::Circle { .. } | Cmd::Arrow { .. } | Cmd::Label { .. } | Cmd::Line { .. } | Cmd::Highlight { .. } | Cmd::Pen { .. } | Cmd::Card { .. });
                        let big = cmd.big_change();
                        let is_done = matches!(cmd, Cmd::Done { .. });
                        if on_screen && pre_action.is_none() {
                            pre_action = live.frame().map(|f| (f.thumb.clone(), f.seq));
                        }
                        let t0 = Instant::now();
                        let keep = cmd.clone();
                        let o = ex.exec(&line, cmd).await;
                        if o.status == Status::Ok {
                            ex.remember(&keep, &line);
                        }
                        app.bus.emit("line", json!({ "run": task.id, "turn": turn, "i": i, "status": o.status.s(), "detail": o.detail, "ms": t0.elapsed().as_millis() as u64 }));
                        audit(json!({ "kind": "action", "run": task.id, "turn": turn, "line": redact(&text), "status": o.status.s() }));
                        history.push(format!("{} -> {}{}", clip(&text, 80), o.status.s(), if o.status == Status::Ok { String::new() } else { format!(" ({})", clip(&o.detail, 80)) }));
                        ex.steps.push(history.last().cloned().unwrap_or_default());
                        sig.push_str(&text);
                        i += 1;
                        if on_screen && o.status == Status::Ok {
                            acted_this_turn = true;
                            acted_any = true;
                            acted_ui |= !matches!(keep, Cmd::Sys(_) | Cmd::Open { .. });
                        }
                        if on_screen && !matches!(o.status, Status::Denied | Status::Planned) {
                            ex.turn_acted = true;
                            stale_streak = 0;
                        }
                        if draws && o.status == Status::Ok {
                            drew = true;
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
        if let Some(f) = first_token {
            crate::providers::caps::record_latency(model.spec.id, &model.model.id, f as u64);
        }
        app.bus.emit("turn_end", json!({ "run": task.id, "turn": turn, "first_token_ms": first_token, "total_ms": t_call.elapsed().as_millis() as u64, "lines": i }));
        last_reply_ms = Some(t_call.elapsed().as_millis());
        if let Err(e) = res {
            // Whatever ran before the failure is not run again by the retry or the next model.
            replay_skip = ran_lines.clone();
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
        // "Done" with nothing run at all, on a task that asks for an action, is a claim without
        // work: the model gets one more turn to actually do it.
        let empty_done = ex.done.is_some() && !acted_any && ex.steps.iter().all(|s| s.starts_with("done") || s.starts_with("note") || s.starts_with("say")) && asks_for_action(&task.text);
        if ex.done.is_some() {
            crate::util::debug("turn", format!("{} turn {turn}: done check: acted {acted_any}, ui {acted_ui}, asks action {} for {:?}, steps {:?}", task.id, asks_for_action(&task.text), task.text, ex.steps.iter().map(|s| clip(s, 40)).collect::<Vec<_>>()));
        }
        if empty_done && empty_done_checked {
            if let (false, Some(fb)) = (used_fallback, fallback.as_ref()) {
                ex.done = None;
                crate::util::warn("turn", format!("{} turn {turn}: {} said done twice without doing the task; handing to {}", task.id, model.model.id, fb.model.id));
                app.bus.emit("notice", json!({ "text": format!("Handing over to {} to finish", fb.model.id) }));
                model = Resolved { spec: fb.spec, model: fb.model.clone(), key: fb.key.clone() };
                used_fallback = true;
                feedback.push("The previous model claimed this was done without doing it. Do the task now with commands on screen, read the answer from the screen, then done.".into());
                continue;
            }
        }
        if empty_done && !empty_done_checked {
            empty_done_checked = true;
            ex.done = None;
            crate::util::warn("turn", format!("{} turn {turn}: done without any command on an action task; asking again", task.id));
            feedback.push("You wrote done but ran no command, and the task asks you to do something. Do it now with commands, then done.".into());
            continue;
        }
        if ex.done.is_some() && ex.helpers.pending.load(Ordering::SeqCst) > 0 {
            ex.done = None;
            waiting_on_helpers = true;
            feedback.push("A helper you started is still working; its answer is in Results now or soon. Use it, then finish.".into());
            continue;
        }
        if let Some(s) = ex.done.take() {
            // A task that took several turns on screen gets a second look from the checker.
            // An answer citing the screen when nothing on screen was touched, unless every value
            // it gave was read from the screen's own controls.
            let unbacked = !acted_ui && cites_screen(&s) && asks_for_action(&task.text) && ex.grounded != Some(true);
            if settings.verify_done && task.mode == Mode::Auto && (refusals > 0 || (!verified && ((turn >= 2 && acted_ui) || unbacked))) {
                if let Some(m) = app.resolve(&settings.router) {
                    verified = true;
                    let words = if ex.told.is_empty() { s.clone() } else { format!("{} / final words: {}", ex.told.join(" / "), s) };
                    let added = shared.steering.lock().clone();
                    let asked = if added.is_empty() { task.text.clone() } else { format!("{}\nAdded by the owner while it ran (part of the task): {}", task.text, added.join(" / ")) };
                    match verify_done(app, &m, &asked, &history, &words, &live, baseline.clone(), ex.touched.clone()).await {
                        Some(why) => {
                            refusals += 1;
                            crate::util::warn("verify", format!("{} turn {turn}: checker says not done: {}", task.id, clip(&why, 120)));
                            if refusals >= 2 {
                                // Refused twice: this model is not getting there. The backup takes over
                                // (its done is checked too); with no backup left, the task ends not done
                                // instead of claiming work the screen does not show.
                                if let (false, Some(fb)) = (used_fallback, fallback.as_ref()) {
                                    crate::util::warn("verify", format!("{} done refused twice; handing from {} to {}", task.id, model.model.id, fb.model.id));
                                    app.bus.emit("notice", json!({ "text": format!("Handing over to {} to finish", fb.model.id) }));
                                    model = Resolved { spec: fb.spec, model: fb.model.clone(), key: fb.key.clone() };
                                    used_fallback = true;
                                    refusals = 1;
                                    feedback.push(format!("The previous model said done twice and a checker looking at the screen disagreed: {why}. Do the task now on screen, read the answer from the screen, then done."));
                                    need_look = true;
                                    continue;
                                }
                                break ("error", format!("Not done: {}", clip(&why, 200)));
                            }
                            app.bus.emit("line", json!({ "run": task.id, "turn": turn, "i": i, "text": "check done", "status": "error", "detail": format!("not done yet: {}", clip(&why, 100)) }));
                            feedback.push(format!("A checker looked at the screen after you said done and disagrees: {why}. Look again; finish the task, or say done with exactly what the screen shows."));
                            need_look = true;
                            continue;
                        }
                        None => app.bus.emit("line", json!({ "run": task.id, "turn": turn, "i": i, "text": "check done", "status": "ok", "detail": "the checker sees it done" })),
                    }
                }
            }
            // The owner said more while the task was finishing ("then make them bold"): it goes on
            // in this task, while what it made is still open, instead of as a task after it.
            if shared.steer_seq.load(Ordering::SeqCst) == steer_seen {
                break ("done", if s.trim().is_empty() { "Done.".into() } else { s });
            }
            crate::util::info("turn", format!("{} turn {turn}: new words arrived as it finished; carrying on with them", task.id));
        }
        if shared.steer_seq.load(Ordering::SeqCst) != steer_seen {
            steer_seen = shared.steer_seq.load(Ordering::SeqCst);
            feedback.push("The owner changed or added to the instruction; follow the latest words.".into());
            continue;
        }
        if i > 0 && !acted_this_turn && ex.helpers.pending.load(Ordering::SeqCst) > 0 {
            waiting_on_helpers = true;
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

/// A "done" whose own words say the work is not finished ("the drawing is not complete",
/// "I couldn't ...", "partially done"): it does not count as done.
pub fn admits_unfinished(summary: &str) -> bool {
    let s = summary.to_lowercase();
    ["not complete", "incomplete", "not finished", "unfinished", "couldn't", "could not", "can't", "cannot", "unable to", "partially", "partial ", "not done", "failed to", "didn't manage", "did not manage", "gave up", "not able to", "isn't complete", "is not complete", "only started"]
        .iter()
        .any(|p| s.contains(p))
}

/// The open window of the app `target` names, when `open` would start a second copy of it: the
/// program's name matches, or the window title ends with the app's name ("chessboard.png - Paint").
/// Websites, files, folders and Settings pages always open.
fn already_open(target: &str) -> Option<sys::WinInfo> {
    let t = target.trim().trim_matches('"');
    if t.contains("://") || t.contains('\\') || t.contains('/') || t.contains(':') || t.contains('.') || t.is_empty() {
        return None;
    }
    let squash = |x: &str| x.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect::<String>();
    let q = squash(t);
    let ui = hooks::UI_HWND.load(Ordering::Relaxed);
    let w = sys::find_window(t, ui)?;
    let stem = squash(w.process.trim_end_matches(".exe"));
    let title = w.title.to_lowercase();
    let by_name = stem == q || (stem.len() > 2 && q.len() > 2 && (stem.starts_with(&q) || q.starts_with(&stem) || stem.ends_with(&q)));
    let by_title = title.trim_end().ends_with(&format!("- {}", t.to_lowercase())) || title.trim_end().ends_with(&format!("\u{2014} {}", t.to_lowercase()));
    (by_name || by_title).then_some(w)
}

/// One screen frame for a live session: the picture, how it maps to the screen, and (when asked
/// for) the controls it shows. Taken off the async threads.
#[derive(Clone)]
pub struct PreFrame {
    pub jpeg: String,
    pub src: Rect,
    pub iw: u32,
    pub ih: u32,
    pub thumb: Vec<u8>,
    pub els: Vec<El>,
    pub target: isize,
    /// The words that go with the picture: its size, the window in front, its controls.
    pub text: String,
}

/// The working screen now (the one a task would start on). With `prev`, None when the picture has
/// not changed since that thumbnail; with `elements`, the controls of the window in front.
pub async fn frame_now(app: &Arc<App>, prev: Option<Vec<u8>>, elements: bool, edge: u32, quality: u8) -> Option<PreFrame> {
    let a = app.clone();
    let shot = tokio::task::spawn_blocking(move || {
        let ui = hooks::UI_HWND.load(Ordering::Relaxed);
        sys::exclude_from_capture(ui, !a.settings.read().show_jarvis_to_model);
        let mut target = a.last_external.load(Ordering::Relaxed);
        if target == 0 || sys::info(sys::hwnd(target)).is_none() {
            target = sys::windows().into_iter().find(|w| w.hwnd != ui).map(|w| w.hwnd).unwrap_or(0);
        }
        let src = if target != 0 { sys::monitor_rect(target) } else { sys::primary_rect() };
        let raw = capture::grab(src).ok()?;
        let thumb = capture::thumb(&raw);
        if let Some(p) = &prev {
            if capture::changed_frac(&thumb, p) <= 0.02 {
                return None;
            }
        }
        let (jpeg, iw, ih) = capture::encode(&raw, None, edge, quality).ok()?;
        let title = sys::info(sys::hwnd(target)).map(|w| format!("{} \"{}\"", w.process, clip(&w.title, 80))).unwrap_or_else(|| "none".into());
        Some((jpeg, src, iw, ih, thumb, target, title))
    })
    .await
    .ok()??;
    let (jpeg, src, iw, ih, thumb, target, title) = shot;
    let els = if elements && target != 0 { app.uia.snapshot(target, src).await } else { Vec::new() };
    let map = Map { src, iw, ih, grid: false };
    let list = element_lines(&els, &map);
    let text = format!("Frame {iw}x{ih} px. Window in front: {title}.{}", if elements {
        format!(" Elements (#N role \"name\" @x,y wxh):\n{}", if list.is_empty() { "none readable; use coordinates\n".to_string() } else { list })
    } else {
        " This frame lists no elements.".to_string()
    });
    Some(PreFrame { jpeg, src, iw, ih, thumb, els, target, text })
}

/// The command lines of a streaming `act` call (`{"lines":"..."}`) that have fully arrived: every
/// line already followed by a newline, or every line once the string is closed. The JSON string is
/// decoded as far as it has come, so each line can run while the rest of the call is still arriving.
fn streamed_lines(args: &str) -> Vec<String> {
    let Some(k) = args.find("\"lines\"") else { return Vec::new() };
    let rest = &args[k + 7..];
    let Some(q) = rest.find('"') else { return Vec::new() };
    if !rest[..q].chars().all(|c| c == ':' || c.is_whitespace()) {
        return Vec::new();
    }
    let mut s = String::new();
    let mut it = rest[q + 1..].chars();
    let mut closed = false;
    let mut cut = false;
    while let Some(c) = it.next() {
        match c {
            '"' => {
                closed = true;
                break;
            }
            '\\' => match it.next() {
                Some('n') => s.push('\n'),
                Some('t') => s.push('\t'),
                Some('r') => {}
                Some('u') => {
                    let h: String = it.by_ref().take(4).collect();
                    if h.len() < 4 {
                        cut = true;
                        break;
                    }
                    if let Some(ch) = u32::from_str_radix(&h, 16).ok().and_then(char::from_u32) {
                        s.push(ch);
                    }
                }
                Some(o) => s.push(o),
                None => {
                    cut = true;
                    break;
                }
            },
            c => s.push(c),
        }
    }
    let _ = cut;
    let mut v: Vec<String> = s.split('\n').map(str::to_string).collect();
    if !closed {
        v.pop(); // the last piece is still arriving
    }
    v
}

/// Runs one streamed command line. Returns (it changed the screen, the owner took over).
async fn live_line(app: &Arc<App>, task_id: &str, ex: &mut Exec, turn: u32, i: usize, line: &str, out: &mut Vec<String>) -> (bool, bool) {
    let Some(parsed) = dsl::parse(line) else { return (false, false) };
    let cmd = match parsed {
        Ok(c) => c,
        Err(e) => {
            out.push(format!("\"{}\" not understood: {e}", clip(line, 60)));
            return (false, false);
        }
    };
    let text = describe(&cmd);
    let on_screen = cmd.on_screen();
    app.bus.emit("line", json!({ "run": task_id, "turn": turn, "i": i, "text": text, "status": "running" }));
    app.overlay.send(Ov::Status(Some(format!("{}   ·   live   ·   Esc twice stops", caption(&text)))));
    let t = Instant::now();
    let o = ex.exec(line, cmd).await;
    app.bus.emit("line", json!({ "run": task_id, "turn": turn, "i": i, "status": o.status.s(), "detail": o.detail, "ms": t.elapsed().as_millis() as u64 }));
    ex.steps.push(format!("{} -> {}", clip(&text, 80), o.status.s()));
    out.push(format!("{} -> {} {}", clip(&text, 70), o.status.s(), clip(&o.detail, 160)));
    (on_screen && o.status == Status::Ok, o.status == Status::Interrupted)
}

pub const LIVE_RULES: &str = "\n\nLIVE SESSION: you watch the screen continuously. New screenshots arrive as messages whenever the screen changes, even while you answer; the newest one is the truth and element numbers (#N) refer to the newest list. Act only by calling the act tool with command lines (same commands as above, one per line); each line runs the moment it arrives, so put the first step first. Plan the whole job before you start, then send every step whose outcome you already know in one act call: drawing a known pattern (all the lines of a grid, all the squares to fill, every edge of a shape), typing known text, filling a known form. Work out every coordinate yourself from the frame. End the call only when the next step depends on something you have to see first, or after a step that changes the window's layout. After each act call you get the results, then keep going. Put done \"summary\" in your last act call. Speak to the owner with say inside act. Never report a result in the same act call that produces it (a calculation, a search, a page loading): end that call, read the result from the next screenshot, then say it.";

/// A streaming `act` call: its arguments so far, how many of its lines have run, their results.
#[derive(Default)]
struct Call {
    args: String,
    ran: usize,
    out: Vec<String>,
    acted: bool,
    stop: bool,
    /// A line in this call changed the screen's layout (closed a tab, pressed Enter, opened an app).
    reshaped: Option<String>,
    /// The previous line and how many times in a row it came.
    last: String,
    same: u32,
}

/// The live loop, Jarvis's way of working whenever a live model is chosen. The task has the hub's
/// session: frames go in as the screen changes (with the controls they show), the model's `act`
/// lines run the moment each one has streamed in, their results go back as the tool's output, and
/// the owner can keep talking or typing. The checker confirms "done" before it stands.
#[allow(clippy::too_many_arguments)]
async fn live_session(app: &Arc<App>, task: &Task, shared: &Arc<RunShared>, ex: &mut Exec, settings: &crate::settings::Settings, scope_of: &impl Fn(isize) -> Rect, started: Instant, live: &Arc<Live>, mut link: crate::providers::front::Link) -> (&'static str, String, u32) {
    let t0 = Instant::now();
    let is_voice = link.answering;
    let spoke_end = link.spoke_end;
    let front_id = link.front.clone();
    let m = link.actor.clone();
    let pre = link.pre.take();
    let item_ev = link.item_event();
    crate::util::info("live", format!("{} has the {:?} session ({}, acting {}), {}", task.id, link.kind, link.front, m.model.id, if is_voice { "spoken request" } else { "typed request" }));
    // One screen frame as a conversation item: the picture and the controls it shows.
    // The control list is sent only when it changed: a toolbar of 100+ controls repeated with every
    // frame was most of a task's input (and the conversation keeps every copy).
    async fn frame_item(app: &Arc<App>, ex: &mut Exec, live: &Arc<Live>, scope: Rect, extra: &str, item_ev: &str, last_els: &mut String) -> Option<(Value, u64, Vec<u8>)> {
        let f = live.frame()?;
        let f2 = f.clone();
        // GPT-Live sessions keep every frame (4 MB in all), so theirs are smaller.
        let (edge, q) = if item_ev == "response.item.create" { crate::providers::front::LIVE_FRAME } else { (1024, 70) };
        let (img, iw, ih) = tokio::task::spawn_blocking(move || capture::encode(&f2.raw, None, edge, q)).await.ok()?.ok()?;
        ex.els = if ex.target != 0 { app.uia.snapshot(ex.target, scope).await } else { Vec::new() };
        ex.map = Map { src: f.raw.src, iw, ih, grid: false };
        ex.seen = tokio::task::spawn_blocking(sys::all_window_ids).await.unwrap_or_default();
        let els = element_lines(&ex.els, &ex.map);
        let text = if !els.is_empty() && els == *last_els {
            format!("{extra}Screen frame #{} ({iw}x{ih} px). Elements: the same as in the previous frame (same numbers and places).\n", f.seq)
        } else {
            let t = format!("{extra}Screen frame #{} ({iw}x{ih} px). Elements (#N role \"name\" @x,y wxh):\n{}", f.seq, if els.is_empty() { "none readable; use coordinates\n".to_string() } else { els.clone() });
            *last_els = els;
            t
        };
        app.bus.emit("frame", json!({ "run": ex.run, "turn": 0, "seq": f.seq, "jpeg": img, "w": iw, "h": ih, "grid": false, "age_ms": f.at.elapsed().as_millis() as u64,
            "elements": ex.els.iter().map(|e| { let (x, y) = ex.map.to_model(e.rect.center().0, e.rect.center().1); json!({ "n": e.n, "role": e.role, "name": e.name, "x": x, "y": y }) }).collect::<Vec<_>>() }));
        Some((json!({ "type": item_ev, "item": { "type": "message", "role": "user", "content": [
            { "type": "input_image", "image_url": format!("data:image/jpeg;base64,{img}") }, { "type": "input_text", "text": text } ] } }), f.seq, f.thumb.clone()))
    }
    let scope = scope_of(ex.target);
    *live.scope.lock() = scope;
    let mut last_els = String::new();
    let (mut sent_seq, mut sent_thumb);
    if is_voice {
        // The session already has the owner's voice and the screen they saw, and is answering.
        // Coordinates and #N in its first lines refer to that frame.
        if let Some(p) = &pre {
            ex.map = Map { src: p.src, iw: p.iw, ih: p.ih, grid: false };
            if p.target == ex.target && !p.els.is_empty() {
                ex.els = p.els.clone();
            }
        }
        sent_seq = live.frame().map(|f| f.seq).unwrap_or(0);
        sent_thumb = pre.as_ref().map(|p| p.thumb.clone()).unwrap_or_default();
    } else {
        let w0 = Instant::now();
        while live.frame().map_or(true, |f| f.raw.src != scope) && w0.elapsed() < Duration::from_millis(1200) {
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        let notes = app.settings.read().notes.join(" | ");
        let first = format!("Task (typed by the owner): {}\n{}{}", task.text,
            if settings.custom_instructions.trim().is_empty() { String::new() } else { format!("Owner's standing instructions: {}\n", settings.custom_instructions.trim()) },
            if notes.is_empty() { String::new() } else { format!("Notes: {notes}\n") });
        let Some((item, seq, th)) = frame_item(app, ex, live, scope, &first, item_ev, &mut last_els).await else { return ("error", "Could not capture the screen.".into(), 0) };
        sent_seq = seq;
        sent_thumb = th;
        link.send_frame(item).await;
        link.send(json!({ "type": "response.create" })).await;
    }
    let mut sent_at = Instant::now();
    let mut responding = true;
    let mut t_resp = spoke_end.unwrap_or(t0);
    let mut ever_acted = false;
    let mut verify_left = 2u32;
    let mut first_out: Option<u128> = None;
    let mut turns = 0u32;
    let mut said = String::new();
    let mut idle_replies = 0u32;
    let mut steer_seen = shared.steer_seq.load(Ordering::SeqCst);
    let mut acted_in_resp = false;
    let mut line_no = 0usize;
    let mut calls: std::collections::HashMap<String, Call> = std::collections::HashMap::new();
    // How often each aimed command (a click at a place) ran in this task.
    let mut aimed: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
    // A spoken task about to end while the owner is still talking (they paused mid-sentence and
    // the model answered the first half) waits: the rest of the sentence comes to this task.
    let mut ending: Option<(&'static str, String)> = None;
    let mut ending_since = Instant::now();
    let still_talking = |app: &Arc<App>| app.speaking.load(Ordering::SeqCst) || crate::util::now_ms().saturating_sub(app.spoke_at.load(Ordering::SeqCst)) < 700;
    let mut tick = tokio::time::interval(Duration::from_millis(120));
    let result = loop {
        tokio::select! {
            msg = link.recv() => {
                let Some(v) = msg else { break ending.take().unwrap_or(("error", "The live session closed.".to_string())) };
                if ending.is_some() && matches!(v["type"].as_str().unwrap_or(""), "response.created" | "response.output_text.delta" | "response.function_call_arguments.delta" | "response.function_call_arguments.done") {
                    crate::util::info("live", format!("{} the owner kept talking; carrying on with the rest", task.id));
                    ending = None;
                }
                match v["type"].as_str().unwrap_or("") {
                    "response.output_text.delta" => {
                        first_out.get_or_insert(t_resp.elapsed().as_millis());
                        said.push_str(v["delta"].as_str().unwrap_or(""));
                    }
                    kind @ ("response.function_call_arguments.delta" | "response.function_call_arguments.done") => {
                        first_out.get_or_insert(t_resp.elapsed().as_millis());
                        let done = kind.ends_with("done");
                        let key = v["item_id"].as_str().or_else(|| v["call_id"].as_str()).unwrap_or("call").to_string();
                        let mut c = calls.remove(&key).unwrap_or_default();
                        if done {
                            c.args = v["arguments"].as_str().unwrap_or("").to_string();
                        } else {
                            c.args.push_str(v["delta"].as_str().unwrap_or(""));
                        }
                        // Each line runs as soon as it has fully arrived.
                        let lines = streamed_lines(&c.args);
                        while c.ran < lines.len() && !c.stop {
                            let line = lines[c.ran].clone();
                            c.ran += 1;
                            if line.trim().is_empty() { continue; }
                            // A line aimed at an element number or coordinates, after an earlier line
                            // of this call changed the layout, would hit what was there before. The
                            // call stops here; the model sees the new frame and goes on from it.
                            let parsed = dsl::parse(&line).and_then(|r| r.ok());
                            // The same command over and over in one call is a loop, not a plan.
                            if line.trim() == c.last { c.same += 1 } else { c.same = 1; c.last = line.trim().to_string(); }
                            if c.same > 8 {
                                crate::util::warn("live", format!("{} stopped the call: \"{}\" nine times in a row", task.id, clip(&line, 40)));
                                c.out.push(format!("Stopped: \"{}\" came nine times in a row. Look at the new frame and check what each one did before repeating it.", clip(&line, 60)));
                                c.stop = true;
                                break;
                            }
                            if parsed.as_ref().is_some_and(|cmd| cmd.positional()) {
                                let n = aimed.entry(line.trim().to_string()).or_insert(0);
                                *n += 1;
                                if *n > 3 {
                                    crate::util::warn("live", format!("{} stopped: \"{}\" a fourth time in this task", task.id, clip(&line, 40)));
                                    c.out.push(format!("Stopped: \"{}\" has already run three times in this task without getting anywhere. Do not repeat it. Say what you see and what is in the way, or ask the owner.", clip(&line, 60)));
                                    c.stop = true;
                                    break;
                                }
                            }
                            if let (Some(after), Some(cmd)) = (c.reshaped.clone(), parsed.as_ref()) {
                                if cmd.positional() {
                                    crate::util::info("live", format!("{} stopped the call before \"{}\": \"{}\" changed the screen", task.id, clip(&line, 40), clip(&after, 40)));
                                    c.out.push(format!("Stopped before \"{}\": \"{}\" changed the screen, so element numbers and positions from the old frame no longer hold. Look at the new frame, then continue with the rest of the task.", clip(&line, 60), clip(&after, 60)));
                                    c.stop = true;
                                    break;
                                }
                            }
                            if !ever_acted {
                                // End of speech (or of the request) to the first command running.
                                let ms = t_resp.elapsed().as_millis() as u64;
                                crate::providers::caps::record_latency(m.spec.id, &front_id, ms);
                                crate::util::info("live", format!("{} first command running {ms} ms after {}", task.id, if is_voice { "the owner stopped speaking" } else { "the request" }));
                                ever_acted = true;
                            }
                            if let Some(h) = shared.heard() { ex.task_text = h; }
                            acted_in_resp = true;
                            let (acted, took_over) = live_line(app, &task.id, ex, turns + 1, line_no, &line, &mut c.out).await;
                            line_no += 1;
                            if acted && parsed.as_ref().is_some_and(|cmd| cmd.reshapes()) {
                                c.reshaped = Some(line.clone());
                            }
                            c.acted |= acted;
                            c.stop |= took_over;
                        }
                        if !done {
                            calls.insert(key, c);
                            continue;
                        }
                        let call_id = v["call_id"].as_str().unwrap_or("").to_string();
                        crate::util::info("live", format!("{} act call finished after {} ms: {} line(s) ran as they streamed in", task.id, first_out.unwrap_or(0), c.ran));
                        let mut out = c.out;
                        out.extend(ex.results.drain(..).map(|r| clip(&r, 4000)));
                        link.send(json!({ "type": item_ev, "item": { "type": "function_call_output", "call_id": call_id, "output": out.join("\n") } })).await;
                        if ex.done.is_some() { continue; }
                        // Wait for the screen to answer the actions, then send what it shows now.
                        if c.acted {
                            let ts = Instant::now();
                            while ts.elapsed() < Duration::from_millis(700) {
                                tokio::time::sleep(Duration::from_millis(40)).await;
                                if live.frame().is_some_and(|f| f.seq != sent_seq && f.at.elapsed() > Duration::from_millis(150)) { break; }
                            }
                        }
                        if let Some((item, seq, th)) = frame_item(app, ex, live, scope_of(ex.target), "After your actions: ", item_ev, &mut last_els).await {
                            link.send_frame(item).await;
                            sent_seq = seq; sent_thumb = th; sent_at = Instant::now();
                        }
                    }
                    "response.done" => {
                        turns += 1;
                        responding = false;
                        let u = &v["response"]["usage"];
                        let (inp, outp) = (u["input_tokens"].as_u64().unwrap_or(0), u["output_tokens"].as_u64().unwrap_or(0));
                        let cached = u.pointer("/input_token_details/cached_tokens").or_else(|| u.pointer("/input_tokens_details/cached_tokens")).and_then(Value::as_u64).unwrap_or(0);
                        // Realtime: the owner's voice is billed as audio tokens, at the audio rate.
                        let audio = u.pointer("/input_token_details/audio_tokens").and_then(Value::as_u64).unwrap_or(0);
                        if audio > 0 {
                            let (ain, _) = crate::providers::realtime_audio_price(&front_id);
                            let usd = audio as f64 * ain / 1e6;
                            let total = { let mut c = app.cost.lock(); c.session_usd += usd; c.session_usd };
                            crate::util::info("cost", format!("{front_id} audio: {audio} audio tokens in = ${usd:.5}; session ${total:.4}"));
                        }
                        // Realtime screenshots are billed at the image rate, above the text rate.
                        let images = u.pointer("/input_token_details/image_tokens").and_then(Value::as_u64).unwrap_or(0);
                        if images > 0 && front_id.starts_with("gpt-realtime") {
                            let extra = images as f64 * (crate::providers::REALTIME_IMAGE_PRICE - m.model.price.map(|p| p.0).unwrap_or(4.0)).max(0.0) / 1e6;
                            let total = { let mut c = app.cost.lock(); c.session_usd += extra; c.session_usd };
                            crate::util::info("cost", format!("{front_id} images: {images} image tokens at the image rate, +${extra:.5}; session ${total:.4}"));
                        }
                        if inp + outp > 0 { app.add_usage(&m.model, inp.saturating_sub(cached).saturating_sub(audio), cached, outp, false); }
                        app.bus.emit("turn_end", json!({ "run": task.id, "turn": turns, "first_token_ms": first_out, "total_ms": t_resp.elapsed().as_millis() as u64 }));
                        crate::util::info("live", format!("{} response {turns}: first output {} ms, total {} ms", task.id, first_out.map(|f| f.to_string()).unwrap_or("-".into()), t_resp.elapsed().as_millis()));
                        if let Some(s) = ex.done.take() {
                            // The model's own words say it is not finished: the stronger backup takes over.
                            if ever_acted && admits_unfinished(&s) {
                                crate::util::warn("live", format!("{} said done but not finished: {}", task.id, clip(&s, 120)));
                                break ("escalate", format!("it stopped and said: {}", clip(&s, 200)));
                            }
                            // The checker looks at the screen before "done" stands.
                            let checker = if settings.verify_done && verify_left > 0 && ever_acted { app.resolve(&settings.router) } else { None };
                            if let Some(ck) = checker {
                                let asked = shared.heard().unwrap_or_else(|| task.text.clone());
                                let words = if ex.told.is_empty() { s.clone() } else { format!("{} / final words: {}", ex.told.join(" / "), s) };
                                if let Some(why) = verify_done(app, &ck, &asked, &ex.steps, &words, live, None, ex.touched.clone()).await {
                                    verify_left -= 1;
                                    // Refused twice: this model is not getting there. The task goes to the
                                    // stronger backup model instead of ending unfinished.
                                    if verify_left == 0 {
                                        crate::util::warn("live", format!("{} done refused twice by the checker: {}", task.id, clip(&why, 120)));
                                        break ("escalate", why);
                                    }
                                    crate::util::warn("live", format!("{} done refused by the checker: {}", task.id, clip(&why, 120)));
                                    app.bus.emit("notice", json!({ "text": format!("Not done yet: {}", clip(&why, 100)) }));
                                    if let Some((item, seq, th)) = frame_item(app, ex, live, scope_of(ex.target), &format!("Not done yet: {why}. The owner asked: {asked}. Finish it, then read the result from the screen. "), item_ev, &mut last_els).await {
                                        link.send_frame(item).await;
                                        sent_seq = seq; sent_thumb = th; sent_at = Instant::now();
                                    }
                                    said.clear(); acted_in_resp = false; first_out = None; t_resp = Instant::now(); responding = true;
                                    link.send(json!({ "type": "response.create" })).await;
                                    continue;
                                }
                            }
                            let r = ("done", if s.trim().is_empty() { "Done.".to_string() } else { s });
                            if is_voice && still_talking(app) { ending = Some(r); ending_since = Instant::now(); continue; }
                            break r;
                        }
                        if !said.trim().is_empty() {
                            app.bus.emit("say", json!({ "run": task.id, "text": said.trim() }));
                        }
                        // A question answered in words, or nothing that asked for work.
                        if !ever_acted {
                            let s = said.trim();
                            let r = ("done", if s.is_empty() { if is_voice { "Heard nothing to do.".to_string() } else { "Nothing to do.".to_string() } } else { clip(s, 300) });
                            if is_voice && still_talking(app) { ending = Some(r); ending_since = Instant::now(); said.clear(); continue; }
                            break r;
                        }
                        if acted_in_resp { idle_replies = 0 } else { idle_replies += 1 }
                        if idle_replies >= 2 {
                            if said.trim().is_empty() { break ("escalate", "it stopped acting".into()); }
                            break ("done", clip(said.trim(), 300));
                        }
                        said.clear();
                        acted_in_resp = false;
                        first_out = None;
                        t_resp = Instant::now();
                        responding = true;
                        link.send(json!({ "type": "response.create" })).await;
                    }
                    "error" => {
                        let msg = v["error"]["message"].as_str().unwrap_or("unknown error").to_string();
                        // Not fatal: an answer already running, an old frame already gone, or an
                        // event this kind of session does not take.
                        if msg.contains("active response") || msg.contains("not found") || msg.contains("Invalid value") {
                            crate::util::warn("live", format!("{}: {}", task.id, clip(&msg, 160)));
                            continue;
                        }
                        crate::util::error("live", format!("{}: {}", task.id, clip(&msg, 200)));
                        break ("error", format!("Live model: {}", clip(&msg, 200)));
                    }
                    _ => {}
                }
            }
            _ = tick.tick() => {
                if ex.stopped() { let r = shared.reason.lock().clone(); break ("stopped", if r.is_empty() { "Stopped.".into() } else { format!("Stopped: {r}.") }); }
                // The owner finished talking and the model has nothing more: the task ends now.
                // (At most 6 s: a noisy room should not hold a finished task open.)
                if ending.is_some() && ((!still_talking(app) && !responding) || ending_since.elapsed() > Duration::from_secs(6)) {
                    break ending.take().unwrap();
                }
                if turns >= settings.max_turns.clamp(1, 60) * 2 { break ("escalate", "it reached its step limit".into()); }
                if started.elapsed().as_secs() > settings.max_seconds as u64 { break ("limit", format!("Stopped after {} seconds.", settings.max_seconds)); }
                if settings.cost_cap_usd > 0.0 && app.cost.lock().session_usd >= settings.cost_cap_usd { break ("stopped", "Stopped: spending cap reached.".into()); }
                // The owner took over: cancel the answer in progress, wait until they are done.
                if ex.interrupted() {
                    link.cancel().await;
                    ex.held.lock().release_all();
                    app.bus.emit("paused", json!({ "run": task.id, "reason": "you took over" }));
                    let w = Instant::now();
                    while hooks::not_quiet().is_some() && !ex.stopped() && w.elapsed() < Duration::from_secs(120) { tokio::time::sleep(Duration::from_millis(100)).await; }
                    ex.int_seen = hooks::INTERRUPTS.load(Ordering::SeqCst);
                    app.bus.emit("resumed", json!({ "run": task.id }));
                    if let Some((item, seq, th)) = frame_item(app, ex, live, scope_of(ex.target), "The owner used the mouse or keyboard; your last answer was cancelled. Look again: ", item_ev, &mut last_els).await {
                        link.send_frame(item).await;
                        sent_seq = seq; sent_thumb = th; sent_at = Instant::now();
                    }
                    if !responding { link.send(json!({ "type": "response.create" })).await; responding = true; t_resp = Instant::now(); }
                    continue;
                }
                // The owner typed more: it goes in at once and the model answers again.
                if shared.steer_seq.load(Ordering::SeqCst) != steer_seen {
                    steer_seen = shared.steer_seq.load(Ordering::SeqCst);
                    let words = shared.unused_steers().join(" | ");
                    shared.steers_used();
                    link.send(json!({ "type": item_ev, "item": { "type": "message", "role": "user", "content": [ { "type": "input_text", "text": format!("The owner added: {words}") } ] } })).await;
                    link.cancel().await;
                    link.send(json!({ "type": "response.create" })).await;
                    responding = true; t_resp = Instant::now();
                    continue;
                }
                // Live video: a frame goes in whenever the screen changed by itself (a page
                // loading, a dialog appearing), at most about twice a second.
                if let Some(f) = live.frame() {
                    let gap = if item_ev == "response.item.create" { 2000 } else { 500 };
                    if f.seq != sent_seq && sent_at.elapsed() > Duration::from_millis(gap) && capture::changed_frac(&f.thumb, &sent_thumb) > 0.02 {
                        if let Some((item, seq, th)) = frame_item(app, ex, live, scope_of(ex.target), "The screen changed: ", item_ev, &mut last_els).await {
                            link.send_frame(item).await;
                            crate::util::debug("live", format!("{} frame #{seq} streamed in", task.id));
                            sent_seq = seq; sent_thumb = th; sent_at = Instant::now();
                        }
                    }
                }
            }
        }
    };
    crate::util::info("live", format!("{} finished with the live session after {turns} response(s) in {:.1} s", task.id, t0.elapsed().as_secs_f64()));
    (result.0, result.1, turns)
}

/// Replays a saved routine's steps. Err(why) at the first step that fails.
async fn replay(app: &Arc<App>, task: &Task, ex: &mut Exec, r: &memory::Routine, scope: Rect) -> std::result::Result<(), String> {
    crate::util::info("routine", format!("{} replaying \"{}\": {} steps", task.id, r.name, r.steps.len()));
    ex.map = Map { src: scope, iw: scope.w() as u32, ih: scope.h() as u32, grid: false };
    for (i, line) in r.steps.iter().enumerate() {
        let Some(Ok(cmd)) = dsl::parse(line) else { return Err(format!("step {} \"{}\" no longer parses", i + 1, clip(line, 40))) };
        let text = describe(&cmd);
        let big = cmd.big_change();
        let label = matches!(cmd, Cmd::ClickLabel { .. });
        app.bus.emit("line", json!({ "run": task.id, "turn": 0, "i": i, "text": text, "status": "running", "routine": true }));
        let mut o = ex.exec(line, cmd.clone()).await;
        // The app may still be drawing the control the next step needs: look for it a little longer.
        let mut tries = 0;
        while label && o.status == Status::Error && tries < 4 && !ex.stopped() {
            tries += 1;
            tokio::time::sleep(Duration::from_millis(350)).await;
            ex.map.src = sys::monitor_rect(ex.target);
            o = ex.exec(line, cmd.clone()).await;
        }
        app.bus.emit("line", json!({ "run": task.id, "turn": 0, "i": i, "status": o.status.s(), "detail": o.detail, "routine": true }));
        ex.steps.push(format!("{} -> {}", clip(&text, 80), o.status.s()));
        if o.status != Status::Ok {
            return Err(format!("step {} \"{}\": {}", i + 1, clip(&text, 40), clip(&o.detail, 100)));
        }
        ex.recipe.push(line.clone());
        tokio::time::sleep(Duration::from_millis(if big { 500 } else { 120 })).await;
        ex.map.src = sys::monitor_rect(ex.target);
        ex.map.iw = ex.map.src.w() as u32;
        ex.map.ih = ex.map.src.h() as u32;
    }
    Ok(())
}

/// The checker looks at the settled screen and says whether the task is done. Some(reason) when
/// it is clearly not; None when it is, or when it cannot tell (the actor's word stands).
#[allow(clippy::too_many_arguments)]
async fn verify_done(app: &Arc<App>, m: &Resolved, task: &str, history: &[String], said: &str, live: &Arc<Live>, base: Option<Arc<Frame>>, touched: Vec<(i32, i32)>) -> Option<String> {
    let t = Instant::now();
    // Let the last action's result draw before looking.
    let mut f = live.frame()?;
    let until = Instant::now() + Duration::from_millis(700);
    while Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(60)).await;
        match live.frame() {
            Some(n) if n.seq != f.seq => f = n,
            Some(n) if n.at.elapsed() > Duration::from_millis(250) => {
                f = n;
                break;
            }
            _ => {}
        }
    }
    let f2 = f.clone();
    // The whole screen, and the area that changed during the task at full size: small details
    // (bold letters, a thin shadow, one colour) are lost when the screen is shrunk.
    let (img, zoom) = tokio::task::spawn_blocking(move || {
        let whole = capture::encode(&f2.raw, None, 1024, 70).ok().map(|e| e.0);
        // Where the task clicked and dragged (screen points, into this picture's pixels); else
        // the area that changed since the task's first picture.
        let src = f2.raw.src;
        let pts: Vec<(i32, i32)> = touched.iter().map(|(x, y)| (x - src.left, y - src.top)).filter(|(x, y)| *x >= 0 && *y >= 0 && *x < f2.raw.w as i32 && *y < f2.raw.h as i32).collect();
        let around = (!pts.is_empty()).then(|| {
            let (l, t) = (pts.iter().map(|p| p.0).min().unwrap(), pts.iter().map(|p| p.1).min().unwrap());
            let (r, b) = (pts.iter().map(|p| p.0).max().unwrap(), pts.iter().map(|p| p.1).max().unwrap());
            let (cx, cy) = ((l + r) / 2, (t + b) / 2);
            let (hw, hh) = (((r - l) / 2 + 120).max(200), ((b - t) / 2 + 120).max(140));
            Rect { left: (cx - hw).max(0), top: (cy - hh).max(0), right: (cx + hw).min(f2.raw.w as i32), bottom: (cy + hh).min(f2.raw.h as i32) }
        });
        let zoom = around.or_else(|| base.as_ref().and_then(|b| capture::changed_box(&b.raw, &f2.raw))).filter(|r| {
            (r.w() as i64 * r.h() as i64) < (f2.raw.w as i64 * f2.raw.h as i64) * 6 / 10
        }).and_then(|r| capture::encode(&f2.raw, Some(r), 1024, 88).ok().map(|e| e.0));
        (whole, zoom)
    }).await.ok()?;
    let img = img?;
    let mut images = vec![img];
    if let Some(z) = zoom { images.push(z); }
    let system = "You check whether an assistant finished a task on a Windows PC. Look at the screenshot taken just now. Reply YES or NO, then a reason of at most 15 words. Judge the result against everything the owner asked for: when only part of it is there (an outline without the filling, a grid without the coloured squares, some of the items but not all), say NO and name what is missing. When the owner asked to be told something (a number, name, time, price, answer), the assistant's words (its say steps or its final words) must state that answer itself; pointing at the screen without stating it is NO. A second picture, when there is one, is the area that changed during the task at full size: for how something looks (bold, colour, a shadow, size, font, position), say YES only when that picture clearly shows it, and NO when it does not. Otherwise, when the screenshot clearly shows the whole result, or you cannot tell, say YES.";
    let text = format!("Task: {}\nSteps taken: {}\nWhat the assistant told the owner, then its final words: {}", clip(task, 500), history[history.len().saturating_sub(10)..].join("; "), clip(said, 600));
    let pictures = images.len();
    match ask(app, m, system, &text, &images, 40).await {
        Ok(r) => {
            let r = r.trim().to_string();
            crate::util::info("verify", format!("checker {} answered \"{}\" in {} ms ({pictures} picture(s))", m.model.id, clip(&r, 100), t.elapsed().as_millis()));
            r.to_uppercase().starts_with("NO").then(|| r[2..].trim_start_matches([',', '.', ':', ' ', '-']).to_string())
        }
        Err(e) => {
            crate::util::warn("verify", format!("checker failed ({e}); taking the actor's word"));
            None
        }
    }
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
        Cmd::Line { label, .. } => format!("line{}", label.as_ref().map(|l| format!(" \"{}\"", clip(l, 40))).unwrap_or_default()),
        Cmd::Highlight { label, .. } => format!("highlight{}", label.as_ref().map(|l| format!(" \"{}\"", clip(l, 40))).unwrap_or_default()),
        Cmd::Pen { pts } => format!("pen stroke ({} points)", pts.len()),
        Cmd::Card { title, .. } => format!("card \"{}\"", clip(title, 40)),
        Cmd::Style { reset, .. } => if *reset { "style reset".into() } else { "style".into() },
        Cmd::Code { lang, source } => format!("run {lang} code ({} lines) in the sandbox", source.lines().count()),
        Cmd::ToolMake { name, .. } => format!("make tool {name}"),
        Cmd::ToolRun { name, .. } => format!("run tool {name}"),
        Cmd::ToolList => "list tools".into(),
        Cmd::Listen { secs } => format!("listen to the computer for {secs:.0} s"),
        Cmd::Ocr { area } => if area.is_some() { "read text in an area".into() } else { "read the text on screen".into() },
        Cmd::Look { all } => if *all { "look at all displays".into() } else { "look at the working display".into() },
        Cmd::Delegate { goal } => format!("delegate \"{}\"", clip(goal, 60)),
        Cmd::NoteApp { text } => format!("note for this app \"{}\"", clip(text, 50)),
        Cmd::ClickLabel { label, count, .. } => format!("{} \"{}\"", if *count > 1 { "double-click" } else { "click" }, clip(label, 50)),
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
        "box" | "circle" | "arrow" | "label" | "line" | "highlight" | "pen" | "card" => "Drawing",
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

/// Typed text and command text are kept out of the logs (only their length is recorded), and
/// the owner's profile folder is shortened to ~.
fn redact(text: &str) -> String {
    let home = std::env::var("USERPROFILE").unwrap_or_default();
    let text = if home.len() > 3 { text.replace(&home, "~") } else { text.to_string() };
    let text = text.as_str();
    if let Some(rest) = text.strip_prefix("run:") {
        return format!("run (~{} characters)", rest.trim().chars().count());
    }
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
