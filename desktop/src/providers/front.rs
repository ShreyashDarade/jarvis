//! The live hub: Jarvis's one way of working with a live model, as Skydive does. One session per
//! live model stays open; three streams run through it at the same time:
//!
//! - **Live video.** While the microphone is on, the screen goes in as frames whenever it changes
//!   (at most about two a second) and as the owner starts to speak; during a task the task streams
//!   them with the controls they show. Only the newest few frames stay in the conversation (older
//!   ones are deleted), so the context and the cost stay flat however long the session runs.
//! - **Live audio.** The microphone streams in continuously; the session decides what is speech.
//! - **Actions.** The model calls `act` whenever it decides to. The task carries out each command
//!   line the moment that line has streamed in, while the rest of the call is still arriving.
//!
//! Spoken requests start a task when the model begins to answer; typed requests attach a task to
//! the same session. While a task runs, the owner can keep talking: the session hears it.
//!
//! Kinds of live model: **Realtime** (gpt-realtime-*) hears, sees and acts itself. **Live**
//! (gpt-live-*) hears and hands the work, with the frames, to the acting model through Responses
//! delegation (the frames go in as images; GPT-Live's own video needs WebRTC, which is not used).
use crate::app::{App, Resolved};
use crate::util::{clip, info, warn};
use anyhow::{anyhow, Result};
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message};

pub use crate::agent::runner::PreFrame;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Realtime,
    Live,
}

/// GPT-Live keeps every item of a session (at most 128 items and 4 MB, its error says), so its
/// frames are smaller and it gets no frames while idle: one as the owner starts to speak, then the
/// task's frames. Frames past this budget are left out until the next session.
pub const LIVE_FRAME: (u32, u8) = (768, 60);
const LIVE_BUDGET_BYTES: usize = 3_400_000;
const LIVE_BUDGET_ITEMS: usize = 100;

/// Frames kept in the conversation; older ones are deleted.
const FRAME_WINDOW: usize = 3;
/// A session older than this, or one whose context grew past `ROTATE_TOKENS`, is replaced between tasks.
const ROTATE_AGE: Duration = Duration::from_secs(25 * 60);
const ROTATE_TOKENS: u64 = 24_000;
/// With the microphone off and no task, the session closes after this long.
const IDLE_CLOSE: Duration = Duration::from_secs(10 * 60);

/// The conversation's screen frames, newest last, shared by the hub and the task.
#[derive(Default)]
pub struct Frames {
    ids: Mutex<VecDeque<String>>,
    seq: AtomicU64,
}

/// A session handed to a task.
pub struct Link {
    pub kind: Kind,
    /// The model that acts: the realtime model, or the acting model a live session hands work to.
    pub actor: Resolved,
    /// The live model itself.
    pub front: String,
    pub out: mpsc::Sender<String>,
    pub events: mpsc::Receiver<Value>,
    /// The frame the owner saw as they began speaking (spoken requests).
    pub pre: Option<PreFrame>,
    /// When the owner stopped speaking (spoken requests), for the latency record.
    pub spoke_end: Option<Instant>,
    /// True when the model is already answering (spoken); false for a typed request.
    pub answering: bool,
    pub frames: Arc<Frames>,
}

impl Link {
    /// The event that adds an item (a frame, a tool result, words) to the conversation.
    pub fn item_event(&self) -> &'static str {
        item_event(self.kind)
    }
    pub async fn send(&self, v: Value) -> bool {
        self.out.send(v.to_string()).await.is_ok()
    }
    /// Stops the answer in progress. GPT-Live has no such event (its client events are listed in
    /// its error for an unknown type): there the answer runs out and the next request follows it.
    pub async fn cancel(&self) {
        if self.kind == Kind::Realtime {
            let _ = self.out.send(json!({ "type": "response.cancel" }).to_string()).await;
        }
    }
    /// The next event; None when the session closed.
    pub async fn recv(&mut self) -> Option<Value> {
        self.events.recv().await
    }
    /// Adds a screen frame (a message item with an image) and deletes frames beyond the window.
    pub async fn send_frame(&self, item: Value) {
        for m in frame_messages(self.kind, &self.frames, item) {
            let _ = self.out.send(m).await;
        }
    }
}

fn item_event(kind: Kind) -> &'static str {
    match kind {
        Kind::Realtime => "conversation.item.create",
        Kind::Live => "response.item.create",
    }
}

/// The messages that add one frame and drop the oldest past the window. Live sessions hand frames
/// to the acting model, whose items cannot be deleted; there each frame is only added.
fn frame_messages(kind: Kind, frames: &Frames, mut item: Value) -> Vec<String> {
    let mut out = Vec::new();
    if kind == Kind::Realtime {
        let id = format!("jf{}", frames.seq.fetch_add(1, Ordering::SeqCst) + 1);
        item["item"]["id"] = json!(id);
        out.push(item.to_string());
        let mut q = frames.ids.lock();
        q.push_back(id);
        while q.len() > FRAME_WINDOW {
            if let Some(old) = q.pop_front() {
                out.push(json!({ "type": "conversation.item.delete", "item_id": old }).to_string());
            }
        }
    } else {
        out.push(item.to_string());
    }
    out
}

pub fn frame_item(kind: Kind, f: &PreFrame, lead: &str) -> Value {
    json!({ "type": item_event(kind), "item": { "type": "message", "role": "user", "content": [
        { "type": "input_image", "image_url": format!("data:image/jpeg;base64,{}", f.jpeg) },
        { "type": "input_text", "text": format!("{lead}{}", f.text) } ] } })
}

pub const TOOL_DESC: &str = "Run Jarvis command lines on this PC, one per line, in order. Each line runs as soon as it arrives.";

pub fn act_tool() -> Value {
    json!({ "type": "function", "name": "act", "description": TOOL_DESC,
        "parameters": { "type": "object", "properties": { "lines": { "type": "string", "description": "Command lines, one per line" } }, "required": ["lines"] } })
}

const VOICE_RULES: &str = "\n\nLIVE: the owner talks to you and you watch their screen. Screen frames arrive whenever the screen changes; the newest frame is the truth. Requests arrive as their voice or as typed text. Do what they ask by calling act. If what you heard is not a request (noise, talk to someone else), call nothing and reply with nothing. If they say stop or cancel, call act with done \"Stopped.\". Element numbers (#N) refer to the newest frame that lists elements; when the newest frame lists none, use visible names or coordinates, or end the act call and wait for the next frame.";

/// The acting model a live session hands work to: the chosen acting model when it is an OpenAI
/// model that sees, else the best OpenAI model that does.
pub fn delegate(app: &App) -> Option<Resolved> {
    let s = app.settings.read().clone();
    if let Some(a) = app.resolve(&s.actor).filter(|a| a.spec.id == "openai" && a.model.actor_ok()) {
        return Some(a);
    }
    let cat = app.catalog.read();
    let p = cat.get("openai").filter(|p| p.ok && p.blocked.is_none())?;
    let refs: Vec<&super::ModelInfo> = p.models.iter().collect();
    let m = super::default_actor(&refs, None)?.clone();
    drop(cat);
    Some(Resolved { spec: super::spec("openai")?, model: m, key: app.keys.read().get("openai") })
}

/// What the hub is asked to do. (Microphone audio now goes to the always-on listener, which turns
/// every sentence into an instruction; the hub keeps its audio path for a session fed with sound.)
#[allow(dead_code)]
pub enum Cmd {
    /// Microphone audio, 24 kHz 16-bit mono PCM.
    Audio(Vec<u8>),
    MicOff,
    /// Open the session now (the owner is about to speak or type).
    Warm,
    /// A typed request: hand the session to a task.
    Attach(oneshot::Sender<std::result::Result<Link, String>>),
}

/// A running hub (one per live model).
pub struct Hub {
    pub tx: mpsc::Sender<Cmd>,
    pub model: String,
}

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;
type Up = futures_util::stream::SplitSink<Ws, Message>;
type Down = futures_util::stream::SplitStream<Ws>;

/// Opens and configures one session.
async fn open(app: &Arc<App>, kind: Kind, front: &Resolved) -> Result<(Up, Down, Resolved)> {
    let key = front.key.clone().ok_or_else(|| anyhow!("no OpenAI key"))?;
    let settings = app.settings.read().clone();
    let system = format!("{}{}{VOICE_RULES}", crate::agent::prompt::system(false, settings.mode, settings.policy), crate::agent::runner::LIVE_RULES);
    let url = match kind {
        Kind::Realtime => format!("wss://api.openai.com/v1/realtime?model={}", front.model.id),
        Kind::Live => "wss://api.openai.com/v1/live/sessions".to_string(),
    };
    let mut req = url.into_client_request()?;
    req.headers_mut().insert("Authorization", format!("Bearer {key}").parse()?);
    let (mut ws, _) = tokio::time::timeout(Duration::from_secs(10), tokio_tungstenite::connect_async(req)).await.map_err(|_| anyhow!("no answer in 10 s"))??;
    let pause = if settings.quick_endpoint { 300 } else { 450 };
    let (config, actor) = match kind {
        Kind::Realtime => {
            // A transcription model shows the owner's words; the realtime model hears the audio itself.
            let words = app.catalog.read().get("openai").and_then(|p| {
                ["gpt-live-transcribe", "gpt-transcribe", "gpt-realtime-whisper", "gpt-4o-mini-transcribe"].iter().find_map(|w| p.models.iter().find(|m| m.id == *w).map(|m| m.id.clone()))
            });
            let mut input = json!({ "format": { "type": "audio/pcm", "rate": 24000 }, "noise_reduction": { "type": "near_field" },
                "turn_detection": { "type": "server_vad", "threshold": 0.5, "prefix_padding_ms": 300, "silence_duration_ms": pause, "create_response": true, "interrupt_response": true } });
            if let Some(w) = words {
                input["transcription"] = json!({ "model": w });
            }
            let mut sess = json!({ "type": "realtime", "output_modalities": ["text"], "instructions": system, "tools": [act_tool()], "tool_choice": "auto", "audio": { "input": input } });
            if let Some(l) = super::profile::tune(&front.model, &settings).level {
                sess["reasoning"] = json!({ "effort": l });
            }
            (json!({ "type": "session.update", "session": sess }), front.clone())
        }
        Kind::Live => {
            let d = delegate(app).ok_or_else(|| anyhow!("a live model needs an OpenAI model that sees the screen to hand the work to"))?;
            let mut resp = json!({ "model": d.model.id, "instructions": system, "tools": [act_tool()], "tool_choice": "auto", "parallel_tool_calls": false });
            if let Some(l) = super::profile::tune(&d.model, &settings).level {
                resp["reasoning"] = json!({ "effort": l });
            }
            (json!({ "type": "session.start", "event_id": "start", "session": { "model": front.model.id,
                "instructions": "You are the voice of Jarvis, an assistant that works the owner's Windows PC. Hand every request about the PC, its screen, its apps or files, or anything to look up, to the backend at once. Keep anything you say to a few words.",
                "audio": { "format": { "type": "audio/pcm", "rate": 24000 }, "output": { "voice": "marin" } },
                "delegation": { "type": "responses", "responses": resp } } }), d)
        }
    };
    ws.send(Message::Text(config.to_string().into())).await?;
    let (up, down) = ws.split();
    Ok((up, down, actor))
}

fn audio_event(kind: Kind, pcm: &[u8]) -> String {
    let b = base64::engine::general_purpose::STANDARD.encode(pcm);
    match kind {
        Kind::Realtime => json!({ "type": "input_audio_buffer.append", "audio": b }),
        Kind::Live => json!({ "type": "session.input_audio.append", "audio": b }),
    }
    .to_string()
}

/// Live sessions wrap the acting model's events; this gives them the realtime names the task reads.
/// Function-call events carry `item_id` in both kinds, so a call's streamed lines can be followed.
fn normalize(kind: Kind, v: Value) -> Option<Value> {
    if kind == Kind::Realtime {
        return Some(v);
    }
    match v["type"].as_str().unwrap_or("") {
        "response.event" => {
            let e = &v["event"];
            match e["type"].as_str().unwrap_or("") {
                "response.output_item.done" if e["item"]["type"] == "function_call" => Some(json!({ "type": "response.function_call_arguments.done",
                    "item_id": e["item"]["id"], "call_id": e["item"]["call_id"], "arguments": e["item"]["arguments"] })),
                "response.function_call_arguments.delta" => Some(json!({ "type": "response.function_call_arguments.delta", "item_id": e["item_id"], "delta": e["delta"] })),
                "response.output_text.delta" => Some(json!({ "type": "response.output_text.delta", "delta": e["delta"] })),
                "response.created" => Some(json!({ "type": "response.created" })),
                "response.completed" | "response.incomplete" => Some(json!({ "type": "response.done", "response": e["response"] })),
                "response.failed" | "error" => Some(json!({ "type": "error", "error": { "message": e.pointer("/response/error/message").or_else(|| e.pointer("/error/message")).cloned().unwrap_or(json!("the acting model failed")) } })),
                _ => None,
            }
        }
        "error" => Some(v),
        _ => None,
    }
}

/// Starts the hub for one live model. It opens its session on the first command.
pub fn spawn(app: Arc<App>, kind: Kind, front: Resolved) -> Hub {
    let (tx, rx) = mpsc::channel::<Cmd>(1024);
    let model = front.model.id.clone();
    tokio::spawn(run(app, kind, front, rx));
    Hub { tx, model }
}

struct Session {
    up: Up,
    down: Down,
    actor: Resolved,
    opened: Instant,
}

async fn run(app: Arc<App>, kind: Kind, front: Resolved, mut rx: mpsc::Receiver<Cmd>) {
    let frames = Arc::new(Frames::default());
    let (out_tx, mut out_rx) = mpsc::channel::<String>(256);
    // Screen shots taken off the loop: (frame or None when nothing changed, taken as speech began).
    let (shot_tx, mut shot_rx) = mpsc::channel::<(Option<PreFrame>, bool)>(4);
    let mut sess: Option<Session> = None;
    let mut route: Option<mpsc::Sender<Value>> = None;
    let mut heard = String::new();
    let mut mic_on = false;
    let mut pending: Vec<Vec<u8>> = Vec::new();
    let mut last_frame: Option<PreFrame> = None;
    let mut speech_frame: Option<PreFrame> = None;
    let mut last_sent = Instant::now() - Duration::from_secs(60);
    let mut shooting = false;
    let mut last_used = Instant::now();
    let mut ctx_tokens = 0u64;
    let (mut in_speech, mut quiet_since, mut spoke_end, mut started_at): (bool, Option<Instant>, Option<Instant>, Instant) = (false, None, None, Instant::now());
    let pause_ms: u128 = if app.settings.read().quick_endpoint { 300 } else { 450 };
    let mut tick = tokio::time::interval(Duration::from_millis(350));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    info("live", format!("{kind:?} hub ready for {}", front.model.id));

    // What this GPT-Live session holds so far (items added, their size).
    let (mut held_items, mut held_bytes) = (0usize, 0usize);
    macro_rules! ensure_open {
        () => {
            if sess.is_none() {
                let t0 = Instant::now();
                match open(&app, kind, &front).await {
                    Ok((up, down, actor)) => {
                        info("live", format!("{kind:?} session open with {}{} in {} ms", front.model.id,
                            if kind == Kind::Live { format!(" (hands work to {})", actor.model.id) } else { String::new() }, t0.elapsed().as_millis()));
                        frames.ids.lock().clear();
                        ctx_tokens = 0;
                        held_items = 0;
                        held_bytes = 0;
                        sess = Some(Session { up, down, actor, opened: Instant::now() });
                    }
                    Err(e) => {
                        warn("live", format!("could not open the {kind:?} session: {e}"));
                        app.bus.emit("notice", json!({ "text": format!("Live model: {e}") }));
                    }
                }
            }
        };
    }
    macro_rules! send {
        ($m:expr) => {
            let m: String = $m;
            let mut skip = false;
            if kind == Kind::Live && m.starts_with("{\"type\":\"response.item.create\"") || kind == Kind::Live && m.contains("\"type\":\"response.item.create\"") {
                if m.contains("input_image") && (held_items >= LIVE_BUDGET_ITEMS || held_bytes + m.len() > LIVE_BUDGET_BYTES) {
                    crate::util::debug("live", format!("frame left out: the session holds {held_items} items, {held_bytes} bytes"));
                    skip = true;
                } else {
                    held_items += 1;
                    held_bytes += m.len();
                }
            }
            if !skip { if let Some(s) = sess.as_mut() {
                if s.up.send(Message::Text(m.into())).await.is_err() {
                    warn("live", "the session closed while sending");
                    sess = None;
                }
            } }
        };
    }

    loop {
        // A task that ended drops its receiver. A long or large session is replaced between tasks.
        if route.as_ref().is_some_and(|r| r.is_closed()) {
            route = None;
            heard.clear();
            last_used = Instant::now();
            // A GPT-Live session that has carried a task stops hearing new speech (seen in
            // Jarvis's tests), so each request gets a fresh one; a realtime session is kept
            // until it is old or large.
            if kind == Kind::Live || sess.as_ref().is_some_and(|s| s.opened.elapsed() > ROTATE_AGE) || ctx_tokens > ROTATE_TOKENS {
                info("live", format!("replacing the session after the task (context {ctx_tokens} tokens)"));
                if let Some(mut s) = sess.take() {
                    let _ = s.up.send(Message::Close(None)).await;
                }
                if mic_on {
                    ensure_open!();
                }
            }
        }
        let has_sess = sess.is_some();
        tokio::select! {
            cmd = rx.recv() => {
                let Some(cmd) = cmd else { break };
                last_used = Instant::now();
                match cmd {
                    Cmd::Audio(pcm) => {
                        if !mic_on {
                            mic_on = true;
                            app.bus.emit("listening", json!({ "on": true, "model": front.model.id }));
                        }
                        // The local level only times the frames and the latency record; the session
                        // decides what is speech.
                        let n = (pcm.len() / 2).max(1);
                        let sum: f64 = pcm.chunks_exact(2).map(|b| { let v = i16::from_le_bytes([b[0], b[1]]) as f64 / 32768.0; v * v }).sum();
                        if (sum / n as f64).sqrt() > 0.012 {
                            if !in_speech {
                                in_speech = true;
                                app.speaking.store(true, Ordering::SeqCst);
                                started_at = Instant::now();
                                app.bus.emit("listening", json!({ "on": true, "speaking": true }));
                                // The screen as the owner starts to speak, with its controls.
                                if route.is_none() && !shooting {
                                    shooting = true;
                                    let (a, t) = (app.clone(), shot_tx.clone());
                                    tokio::spawn(async move {
                                        let (edge, q) = if kind == Kind::Live { LIVE_FRAME } else { (1024, 70) };
                                        let f = crate::agent::runner::frame_now(&a, None, true, edge, q).await;
                                        let _ = t.send((f, true)).await;
                                    });
                                }
                            }
                            quiet_since = None;
                        } else if in_speech {
                            let q = *quiet_since.get_or_insert_with(Instant::now);
                            if q.elapsed().as_millis() >= pause_ms {
                                in_speech = false;
                                app.speaking.store(false, Ordering::SeqCst);
                                app.spoke_at.store(crate::util::now_ms(), Ordering::SeqCst);
                                quiet_since = None;
                                spoke_end = Some(q);
                                // GPT-Live bills per minute of audio: counted per utterance.
                                let secs = started_at.elapsed().as_secs_f64();
                                if let (Kind::Live, Some(p)) = (kind, super::live_price_per_min(&front.model.id)) {
                                    let usd = p * secs / 60.0;
                                    let total = { let mut c = app.cost.lock(); c.audio_s += secs; c.session_usd += usd; c.session_usd };
                                    info("cost", format!("{} speech: {secs:.1} s at ${p}/min = ${usd:.5}; session ${total:.4}", front.model.id));
                                }
                                app.bus.emit("listening", json!({ "on": true, "speaking": false }));
                            }
                        }
                        if sess.is_none() {
                            if pending.len() < 400 { pending.push(pcm); }
                            ensure_open!();
                            if sess.is_some() {
                                for p in std::mem::take(&mut pending) { send!(audio_event(kind, &p)); }
                            }
                        } else {
                            send!(audio_event(kind, &pcm));
                        }
                    }
                    Cmd::MicOff => {
                        mic_on = false;
                        in_speech = false;
                        app.speaking.store(false, Ordering::SeqCst);
                        pending.clear();
                        if kind == Kind::Realtime { send!(json!({ "type": "input_audio_buffer.clear" }).to_string()); }
                        app.bus.emit("listening", json!({ "on": false }));
                    }
                    Cmd::Warm => { ensure_open!(); }
                    Cmd::Attach(reply) => {
                        ensure_open!();
                        let r = match sess.as_ref() {
                            None => Err("the live model is not reachable".to_string()),
                            Some(s) if route.is_none() => {
                                let (etx, erx) = mpsc::channel::<Value>(512);
                                route = Some(etx);
                                Ok(Link { kind, actor: s.actor.clone(), front: front.model.id.clone(), out: out_tx.clone(), events: erx,
                                    pre: None, spoke_end: None, answering: false, frames: frames.clone() })
                            }
                            Some(_) => Err("a task already has the live session".to_string()),
                        };
                        let _ = reply.send(r);
                    }
                }
            }
            Some((f, at_speech)) = shot_rx.recv() => {
                shooting = false;
                if let Some(f) = f {
                    if has_sess && route.is_none() {
                        let lead = if at_speech { "The screen as the owner began speaking. " } else { "The screen changed. " };
                        for m in frame_messages(kind, &frames, frame_item(kind, &f, lead)) { send!(m); }
                        last_sent = Instant::now();
                    }
                    if at_speech { speech_frame = Some(f.clone()); }
                    last_frame = Some(f);
                }
            }
            Some(o) = out_rx.recv() => { send!(o); }
            msg = async { match sess.as_mut() { Some(s) => s.down.next().await, None => std::future::pending().await } } => {
                let Some(Ok(msg)) = msg else {
                    warn("live", "the live session ended; it reopens on the next request");
                    sess = None;
                    route = None;
                    continue;
                };
                let Message::Text(t) = msg else { continue };
                let Ok(v) = serde_json::from_str::<Value>(&t) else { continue };
                let ty = v["type"].as_str().unwrap_or("").to_string();
                // What the session sends, for the log (audio and word deltas aside).
                let inner = v.pointer("/event/type").and_then(Value::as_str).unwrap_or("");
                if !ty.ends_with(".delta") && !inner.ends_with(".delta") && ty != "session.usage.updated" {
                    crate::util::debug("live", format!("event {ty}{}{}", if inner.is_empty() { String::new() } else { format!(" / {inner}") }, if route.is_some() { " (to the task)" } else { "" }));
                }
                if ty == "session.closed" {
                    info("live", format!("the live model closed the session ({}); it reopens on the next request", v["reason"].as_str().unwrap_or("no reason given")));
                    sess = None;
                    route = None;
                    continue;
                }
                // The owner's words, shown as they are recognised.
                if ty.ends_with("input_audio_transcription.delta") || ty == "session.input_transcript.delta" {
                    heard.push_str(v["delta"].as_str().unwrap_or(""));
                    app.bus.emit("transcript", json!({ "partial": heard }));
                    continue;
                }
                if ty.ends_with("input_audio_transcription.completed") {
                    let text = v["transcript"].as_str().map(str::to_string).unwrap_or_else(|| heard.clone());
                    heard.clear();
                    if !text.trim().is_empty() {
                        app.bus.emit("transcript", json!({ "final": text.trim(), "model": front.model.id }));
                        if let Some(c) = app.current.lock().as_ref() { c.shared.set_heard(text.trim()); }
                    }
                    continue;
                }
                if ty == "response.done" {
                    if let Some(n) = v.pointer("/response/usage/input_tokens").and_then(Value::as_u64) { ctx_tokens = n; }
                }
                if ty == "error" && route.is_none() {
                    let m = v["error"]["message"].as_str().unwrap_or("").to_string();
                    if !m.contains("active response") && !m.contains("not found") {
                        warn("live", format!("live session error: {}", clip(&m, 200)));
                        app.bus.emit("notice", json!({ "text": format!("Live model: {}", clip(&m, 120)) }));
                    }
                    continue;
                }
                let answering = matches!(ty.as_str(), "response.created" | "session.delegation.created" | "response.event");
                if route.is_none() && answering && app.current.lock().is_none() {
                    // The model began to answer something the owner said: a task takes it from here.
                    let (etx, erx) = mpsc::channel::<Value>(512);
                    let actor = sess.as_ref().map(|s| s.actor.clone()).unwrap_or_else(|| front.clone());
                    let link = Link { kind, actor, front: front.model.id.clone(), out: out_tx.clone(), events: erx,
                        pre: speech_frame.take().or_else(|| last_frame.clone()), spoke_end: spoke_end.take(), answering: true, frames: frames.clone() };
                    match app.start_voice_task(link) {
                        Ok(id) => {
                            info("live", format!("{id}: the live model answers the owner; task started"));
                            route = Some(etx);
                            let words = heard.trim().to_string();
                            if kind == Kind::Live && !words.is_empty() {
                                app.bus.emit("transcript", json!({ "final": words, "model": front.model.id }));
                                if let Some(c) = app.current.lock().as_ref() { c.shared.set_heard(&words); }
                                heard.clear();
                            }
                        }
                        Err(e) => app.bus.emit("notice", json!({ "text": e })),
                    }
                }
                if let (Some(r), Some(ev)) = (route.as_ref(), normalize(kind, v)) {
                    let _ = r.send(ev).await;
                }
            }
            _ = tick.tick() => {
                // Live video while the owner is present: a frame whenever the screen changed, at most
                // about two a second. During a task the task streams frames with their controls.
                if kind == Kind::Realtime && has_sess && mic_on && route.is_none() && !shooting && app.current.lock().is_none() && last_sent.elapsed() > Duration::from_millis(500) {
                    shooting = true;
                    let (a, t, prev) = (app.clone(), shot_tx.clone(), last_frame.as_ref().map(|f| f.thumb.clone()));
                    tokio::spawn(async move {
                        let f = crate::agent::runner::frame_now(&a, prev, false, 1024, 70).await;
                        let _ = t.send((f, false)).await;
                    });
                }
                // GPT-Live closes a session after about 33 s with no audio ("expired"). While a task
                // holds it with the microphone off (a typed request), silence keeps it open; idle,
                // it may expire and reopens on the next request (about 0.3 s).
                if kind == Kind::Live && !mic_on && route.is_some() && sess.is_some() {
                    send!(audio_event(kind, &[0u8; 16_800]));
                }
                if !mic_on && route.is_none() && sess.is_some() && last_used.elapsed() > IDLE_CLOSE {
                    info("live", "closing the idle live session");
                    if let Some(mut s) = sess.take() { let _ = s.up.send(Message::Close(None)).await; }
                }
            }
        }
    }
    if let Some(mut s) = sess.take() {
        let _ = s.up.send(Message::Close(None)).await;
    }
    info("live", format!("{kind:?} hub for {} stopped", front.model.id));
}
