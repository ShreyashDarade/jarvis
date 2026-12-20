//! Voice front ends that hear the owner themselves, chosen on the "Hears you" card:
//!
//! - **Realtime** (gpt-realtime-*): one session hears the microphone and sees the screen. When the
//!   owner starts speaking, a screenshot goes into the conversation; when they stop, the session
//!   answers on its own and calls Jarvis's `act` tool. No transcription step, no second model.
//! - **Live** (gpt-live-*): the session hears the owner and hands the work to the acting model (a
//!   Responses model) with the same screenshot queued for it; that model calls `act`.
//!
//! Transcription models keep the other path (`live_stt`): words first, then the acting model reads
//! the screen. Here, the first sign of an answer starts a task, and from then on the session's
//! events go to that task (the runner's live loop), which sends tool results and new screenshots
//! back through `Link::out`. The owner can keep talking during the task: the session hears it.
//! When the task ends, a fresh session opens, so one task's screenshots do not pile up in the next.
use crate::app::{App, Resolved};
use crate::util::{clip, info, warn};
use anyhow::{anyhow, Result};
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Realtime,
    Live,
}

/// The screenshot sent as the owner began speaking, and how it maps to the screen.
#[derive(Clone, Debug)]
pub struct PreFrame {
    pub src: crate::win::sys::Rect,
    pub iw: u32,
    pub ih: u32,
}

/// A voice session handed to a task.
pub struct Link {
    pub kind: Kind,
    /// The model that acts: the realtime model, or the acting model a live session hands work to.
    pub actor: Resolved,
    /// The front model (realtime or live) itself.
    pub front: String,
    pub out: mpsc::Sender<String>,
    pub events: mpsc::Receiver<Value>,
    pub pre: Option<PreFrame>,
    /// When the owner stopped speaking, for the latency record.
    pub spoke_end: Option<Instant>,
}

impl Link {
    /// The event that adds an item (a screenshot, a tool result) to the conversation.
    pub fn item_event(&self) -> &'static str {
        match self.kind {
            Kind::Realtime => "conversation.item.create",
            Kind::Live => "response.item.create",
        }
    }
}

pub const TOOL_DESC: &str = "Run Jarvis command lines on this PC, one per line, in order.";

pub fn act_tool() -> Value {
    json!({ "type": "function", "name": "act", "description": TOOL_DESC,
        "parameters": { "type": "object", "properties": { "lines": { "type": "string", "description": "Command lines, one per line" } }, "required": ["lines"] } })
}

const VOICE_RULES: &str = "\n\nVOICE: the owner speaks to you. Each request arrives as their voice, after a screenshot taken as they began speaking. Do what they ask by calling act. If what you heard is not a request (noise, talk to someone else), call nothing and reply with nothing. If they say stop or cancel, call act with done \"Stopped.\". The first screenshot has no list of controls: after open, or anything that changes the window, end the act call and wait for the next screenshot and its element list before clicking or reading a control.";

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

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Opens and configures one session.
async fn open(app: &Arc<App>, kind: Kind, front: &Resolved) -> Result<(Ws, Resolved)> {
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
            // The transcription model only shows the owner's words; the realtime model hears the audio itself.
            let words = settings.stt.as_ref().filter(|c| c.provider == "openai" && super::live_stt::supports(&c.provider, &c.model)).map(|c| c.model.clone())
                .or_else(|| app.catalog.read().get("openai").and_then(|p| p.models.iter().find(|m| m.id == "gpt-live-transcribe" || m.id == "gpt-transcribe").map(|m| m.id.clone())));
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
            let d = delegate(app).ok_or_else(|| anyhow!("a live session needs an OpenAI model that sees the screen to hand the work to"))?;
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
    Ok((ws, actor))
}

fn audio_event(kind: Kind, pcm: &[u8]) -> String {
    let b = base64::engine::general_purpose::STANDARD.encode(pcm);
    match kind {
        Kind::Realtime => json!({ "type": "input_audio_buffer.append", "audio": b }),
        Kind::Live => json!({ "type": "session.input_audio.append", "audio": b }),
    }
    .to_string()
}

/// Live sessions wrap the acting model's events; this gives them the realtime names the runner reads.
fn normalize(kind: Kind, v: Value) -> Option<Value> {
    if kind == Kind::Realtime {
        return Some(v);
    }
    match v["type"].as_str().unwrap_or("") {
        "response.event" => {
            let e = &v["event"];
            match e["type"].as_str().unwrap_or("") {
                "response.output_item.done" if e["item"]["type"] == "function_call" => Some(json!({ "type": "response.function_call_arguments.done",
                    "call_id": e["item"]["call_id"], "arguments": e["item"]["arguments"] })),
                "response.output_text.delta" => Some(json!({ "type": "response.output_text.delta", "delta": e["delta"] })),
                "response.function_call_arguments.delta" => Some(json!({ "type": "response.function_call_arguments.delta" })),
                "response.completed" | "response.incomplete" => Some(json!({ "type": "response.done", "response": e["response"] })),
                "response.failed" | "error" => Some(json!({ "type": "error", "error": { "message": e.pointer("/response/error/message").or_else(|| e.pointer("/error/message")).cloned().unwrap_or(json!("the acting model failed")) } })),
                _ => None,
            }
        }
        "error" => Some(v),
        _ => None,
    }
}

/// Starts a front-end session for the microphone. Returns the sender for audio frames
/// (24 kHz 16-bit mono PCM); dropping it ends the session.
pub async fn start(app: Arc<App>, kind: Kind, front: Resolved) -> Result<mpsc::Sender<Vec<u8>>> {
    let t0 = Instant::now();
    let (ws, mut actor) = open(&app, kind, &front).await?;
    info("voice", format!("{:?} voice session open with {}{} in {} ms", kind, front.model.id,
        if kind == Kind::Live { format!(" (hands work to {})", actor.model.id) } else { String::new() }, t0.elapsed().as_millis()));
    app.bus.emit("listening", json!({ "on": true, "model": front.model.id }));
    let (tx, mut rx) = mpsc::channel::<Vec<u8>>(512);
    tokio::spawn(async move {
        let (mut up, mut down) = ws.split();
        let (out_tx, mut out_rx) = mpsc::channel::<String>(64);
        let (pre_tx, mut pre_rx) = mpsc::channel::<(String, PreFrame, String)>(4);
        let mut route: Option<mpsc::Sender<Value>> = None;
        let mut pre: Option<PreFrame> = None;
        let mut heard = String::new();
        let (mut in_speech, mut quiet_since, mut spoke_end): (bool, Option<Instant>, Option<Instant>) = (false, None, None);
        let mut speech_s = 0f64;
        let mut started_at = Instant::now();
        let pause_ms: u128 = if app.settings.read().quick_endpoint { 300 } else { 450 };
        loop {
            // A task that ended drops its receiver: start the next request with a fresh session.
            if route.as_ref().is_some_and(|r| r.is_closed()) {
                route = None;
                let _ = up.send(Message::Close(None)).await;
                match open(&app, kind, &front).await {
                    Ok((ws, a)) => {
                        let (u, d) = ws.split();
                        up = u;
                        down = d;
                        actor = a;
                        pre = None;
                        info("voice", "fresh voice session ready for the next request");
                    }
                    Err(e) => {
                        warn("voice", format!("could not reopen the voice session: {e}"));
                        app.bus.emit("notice", json!({ "text": format!("Voice: {e}") }));
                        break;
                    }
                }
            }
            tokio::select! {
                frame = rx.recv() => {
                    let Some(pcm) = frame else { break };
                    // Local speech detection only times the screenshot and the latency record;
                    // the session decides what is speech.
                    let n = (pcm.len() / 2).max(1);
                    let sum: f64 = pcm.chunks_exact(2).map(|b| { let v = i16::from_le_bytes([b[0], b[1]]) as f64 / 32768.0; v * v }).sum();
                    if (sum / n as f64).sqrt() > 0.012 {
                        if !in_speech {
                            in_speech = true;
                            started_at = Instant::now();
                            app.warm();
                            app.bus.emit("listening", json!({ "on": true, "speaking": true }));
                            // The screen as the owner starts to speak goes in before their words.
                            if route.is_none() && app.current.lock().is_none() {
                                let (app2, ptx) = (app.clone(), pre_tx.clone());
                                tokio::spawn(async move {
                                    if let Ok(Some(f)) = tokio::task::spawn_blocking(move || crate::agent::runner::pre_frame(&app2)).await {
                                        let _ = ptx.send(f).await;
                                    }
                                });
                            }
                        }
                        quiet_since = None;
                    } else if in_speech {
                        let q = *quiet_since.get_or_insert_with(Instant::now);
                        if q.elapsed().as_millis() >= pause_ms {
                            in_speech = false;
                            quiet_since = None;
                            spoke_end = Some(q);
                            speech_s += started_at.elapsed().as_secs_f64();
                            app.bus.emit("listening", json!({ "on": true, "speaking": false }));
                        }
                    }
                    if up.send(Message::Text(audio_event(kind, &pcm).into())).await.is_err() {
                        warn("voice", "voice session closed");
                        break;
                    }
                }
                Some((jpeg, f, title)) = pre_rx.recv() => {
                    let ev = json!({ "type": match kind { Kind::Realtime => "conversation.item.create", Kind::Live => "response.item.create" },
                        "item": { "type": "message", "role": "user", "content": [
                            { "type": "input_image", "image_url": format!("data:image/jpeg;base64,{jpeg}") },
                            { "type": "input_text", "text": format!("The screen as the owner began speaking ({}x{} px). Window in front: {title}", f.iw, f.ih) } ] } });
                    let _ = up.send(Message::Text(ev.to_string().into())).await;
                    pre = Some(f);
                }
                Some(o) = out_rx.recv() => {
                    let _ = up.send(Message::Text(o.into())).await;
                }
                msg = down.next() => {
                    let Some(Ok(msg)) = msg else { warn("voice", "voice session ended"); break };
                    let Message::Text(t) = msg else { continue };
                    let Ok(v) = serde_json::from_str::<Value>(&t) else { continue };
                    let ty = v["type"].as_str().unwrap_or("").to_string();
                    // The owner's words, shown as they are recognised.
                    if ty.ends_with("input_audio_transcription.delta") || ty == "session.input_transcript.delta" {
                        heard.push_str(v["delta"].as_str().unwrap_or(""));
                        app.bus.emit("transcript", json!({ "partial": heard }));
                        continue;
                    }
                    if ty.ends_with("input_audio_transcription.completed") || ty == "session.input_transcript.done" || ty == "session.input_transcript.completed" {
                        let text = v["transcript"].as_str().map(str::to_string).unwrap_or_else(|| heard.clone());
                        heard.clear();
                        if !text.trim().is_empty() {
                            app.bus.emit("transcript", json!({ "final": text.trim(), "model": front.model.id }));
                            if let Some(c) = app.current.lock().as_ref() {
                                c.shared.set_heard(text.trim());
                            }
                        }
                        continue;
                    }
                    if ty == "error" {
                        let m = v["error"]["message"].as_str().unwrap_or("").to_string();
                        if m.contains("active response") { continue; }
                        if route.is_none() {
                            warn("voice", format!("voice session error: {}", clip(&m, 200)));
                            app.bus.emit("notice", json!({ "text": format!("Voice: {}", clip(&m, 120)) }));
                            continue;
                        }
                    }
                    let answering = matches!(ty.as_str(), "response.created" | "session.delegation.created" | "response.event");
                    if route.is_none() && answering && app.current.lock().is_none() {
                        // The model began to answer the owner: a task takes the session from here.
                        let (etx, erx) = mpsc::channel::<Value>(256);
                        let link = Link { kind, actor: actor.clone(), front: front.model.id.clone(), out: out_tx.clone(), events: erx, pre: pre.take(), spoke_end: spoke_end.take() };
                        match app.start_voice_task(link) {
                            Ok(id) => {
                                info("voice", format!("{id}: the voice session answers; task started"));
                                route = Some(etx);
                                // Live sessions stream the owner's words without a final event: what
                                // was heard so far is the request.
                                let words = heard.trim().to_string();
                                if kind == Kind::Live && !words.is_empty() {
                                    app.bus.emit("transcript", json!({ "final": words, "model": front.model.id }));
                                    if let Some(c) = app.current.lock().as_ref() {
                                        c.shared.set_heard(&words);
                                    }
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
            }
        }
        // Billing: realtime sessions report tokens per response (counted by the task); live
        // sessions bill per minute of audio, counted here for the time the owner spoke.
        if kind == Kind::Live && speech_s > 0.0 {
            if let Some(p) = super::live_price_per_min(&front.model.id) {
                let mut c = app.cost.lock();
                c.audio_s += speech_s;
                c.session_usd += p * speech_s / 60.0;
            }
        }
        let _ = up.close().await;
        info("voice", "voice session closed");
        app.bus.emit("listening", json!({ "on": false }));
    });
    Ok(tx)
}
