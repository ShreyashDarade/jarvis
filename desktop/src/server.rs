//! The local HTTP and WebSocket API the app window talks to. Loopback only; every request must
//! carry the per-launch token and the right Host header.
use crate::app::{App, UiCmd};
use crate::providers;
use crate::settings::{Mode, RoleChoice, Speed};
use axum::body::Body;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;

const INDEX: &str = include_str!("../ui/index.html");
const CSS: &str = include_str!("../ui/app.css");
const JS: &str = include_str!("../ui/app.js");
const MIC: &str = include_str!("../ui/mic-worklet.js");
const F_OUTFIT: &[u8] = include_bytes!("../ui/fonts/Outfit-300_700.woff2");
const F_MONO4: &[u8] = include_bytes!("../ui/fonts/DMMono-400.woff2");
const F_MONO5: &[u8] = include_bytes!("../ui/fonts/DMMono-500.woff2");

type S = State<Arc<App>>;

fn bad(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(json!({ "error": msg.into() }))).into_response()
}

async fn guard(State(app): S, req: Request, next: Next) -> Response {
    let host = req.headers().get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("");
    if host != format!("127.0.0.1:{}", app.port) && host != format!("localhost:{}", app.port) {
        crate::util::warn("api", format!("refused request with Host \"{host}\""));
        return bad(StatusCode::FORBIDDEN, "wrong host");
    }
    let path = req.uri().path().to_string();
    let public = path.starts_with("/fonts/") || path == "/app.css" || path == "/app.js" || path == "/mic-worklet.js" || path == "/favicon.ico";
    if !public {
        let q = req.uri().query().unwrap_or("");
        let qt = q.split('&').find_map(|kv| kv.strip_prefix("t=")).unwrap_or("");
        let ht = req.headers().get("x-jarvis-token").and_then(|h| h.to_str().ok()).unwrap_or("");
        if qt != app.token && ht != app.token {
            crate::util::warn("api", format!("refused {path}: missing or wrong token"));
            return bad(StatusCode::FORBIDDEN, "missing token");
        }
        if let Some(origin) = req.headers().get(header::ORIGIN).and_then(|h| h.to_str().ok()) {
            if origin != format!("http://127.0.0.1:{}", app.port) && origin != format!("http://localhost:{}", app.port) {
                return bad(StatusCode::FORBIDDEN, "wrong origin");
            }
        }
    }
    let method = req.method().clone();
    let t = std::time::Instant::now();
    let resp = next.run(req).await;
    if !public && path != "/ws" && path != "/api/ui-log" {
        let st = resp.status();
        let line = format!("{method} {path} -> {} in {} ms", st.as_u16(), t.elapsed().as_millis());
        if st.is_success() { crate::util::debug("api", line) } else { crate::util::warn("api", line) }
    }
    resp
}

fn asset(body: &'static [u8], ct: &'static str) -> Response {
    ([(header::CONTENT_TYPE, ct), (header::CACHE_CONTROL, "no-store")], body).into_response()
}

async fn index(State(app): S) -> Response {
    let page = INDEX.replace("__TOKEN__", &app.token);
    ([(header::CONTENT_TYPE, "text/html; charset=utf-8"), (header::CACHE_CONTROL, "no-store")], page).into_response()
}

async fn font(Path(name): Path<String>) -> Response {
    match name.as_str() {
        "Outfit.woff2" => asset(F_OUTFIT, "font/woff2"),
        "DMMono-400.woff2" => asset(F_MONO4, "font/woff2"),
        "DMMono-500.woff2" => asset(F_MONO5, "font/woff2"),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn state(State(app): S) -> Json<Value> {
    Json(json!({ "state": app.state_json(), "models": app.catalog_json() }))
}

async fn setup(State(app): S, Json(p): Json<crate::settings::Policy>) -> Json<Value> {
    app.grant_setup(p);
    Json(app.state_json())
}
async fn revoke(State(app): S) -> Json<Value> {
    app.revoke_setup();
    Json(app.state_json())
}

#[derive(Deserialize)]
struct KeyBody {
    provider: String,
    key: Option<String>,
}
async fn set_key(State(app): S, Json(b): Json<KeyBody>) -> Response {
    match app.set_key(&b.provider, b.key.as_deref().unwrap_or("")).await {
        Ok(st) => Json(json!({ "provider": st })).into_response(),
        Err(e) => bad(StatusCode::BAD_REQUEST, e),
    }
}
async fn del_key(State(app): S, Json(b): Json<KeyBody>) -> Json<Value> {
    app.delete_key(&b.provider).await;
    Json(app.catalog_json())
}

async fn refresh(State(app): S) -> Json<Value> {
    app.refresh_all().await;
    Json(json!({ "state": app.state_json(), "models": app.catalog_json() }))
}

#[derive(Deserialize)]
struct RoleBody {
    role: String,
    provider: String,
    model: String,
}
async fn set_role(State(app): S, Json(b): Json<RoleBody>) -> Response {
    let c = Some(RoleChoice { provider: b.provider.clone(), model: b.model.clone() });
    let Some(r) = app.resolve(&c) else { return bad(StatusCode::BAD_REQUEST, "that model is not in the discovered list") };
    let fits = match b.role.as_str() {
        "actor" | "fallback" => r.model.actor_ok(),
        "stt" => r.model.stt,
        "tts" => r.model.tts,
        _ => return bad(StatusCode::BAD_REQUEST, "unknown role"),
    };
    if !fits {
        return bad(StatusCode::BAD_REQUEST, "that model cannot fill this role");
    }
    if let Some(why) = app.catalog.read().get(&b.provider).and_then(|p| p.blocked.clone()) {
        return bad(StatusCode::CONFLICT, &format!("{} refuses calls: {why}", r.spec.name));
    }
    crate::util::info("roles", format!("{} set to {}/{} from the console", b.role, b.provider, b.model));
    {
        let mut s = app.settings.write();
        match b.role.as_str() {
            "actor" => s.actor = c,
            "fallback" => s.fallback = c,
            "stt" => s.stt = c,
            _ => s.tts = c,
        }
        s.save();
    }
    app.bus.emit("state", app.state_json());
    let me = app.clone();
    tokio::spawn(async move { me.check_roles().await });
    Json(app.state_json()).into_response()
}

async fn set_settings(State(app): S, Json(v): Json<Value>) -> Json<Value> {
    {
        let mut s = app.settings.write();
        if let Some(m) = v.get("mode").and_then(|m| serde_json::from_value::<Mode>(m.clone()).ok()) {
            s.mode = m;
        }
        if let Some(m) = v.get("speed").and_then(|m| serde_json::from_value::<Speed>(m.clone()).ok()) {
            s.speed = m;
        }
        if let Some(b) = v.get("show_jarvis_to_model").and_then(Value::as_bool) {
            s.show_jarvis_to_model = b;
            app.ui(UiCmd::CaptureVisible(b));
        }
        if let Some(b) = v.get("fast_mode").and_then(Value::as_bool) {
            s.fast_mode = b;
        }
        if let Some(b) = v.get("speak_replies").and_then(Value::as_bool) {
            s.speak_replies = b;
        }
        if let Some(n) = v.get("max_turns").and_then(Value::as_u64) {
            s.max_turns = n.clamp(1, 60) as u32;
        }
        if let Some(n) = v.get("max_seconds").and_then(Value::as_u64) {
            s.max_seconds = n.clamp(20, 1800) as u32;
        }
        if let Some(n) = v.get("image_edge").and_then(Value::as_u64) {
            s.image_edge = n.clamp(640, 1920) as u32;
        }
        if let Some(f) = v.get("cost_warn_usd").and_then(Value::as_f64) {
            s.cost_warn_usd = f.max(0.0);
        }
        if let Some(f) = v.get("cost_cap_usd").and_then(Value::as_f64) {
            s.cost_cap_usd = f.max(0.0);
        }
        if let Some(t) = v.get("custom_instructions").and_then(Value::as_str) {
            s.custom_instructions = crate::util::clip(t, 4000);
        }
        s.save();
    }
    app.bus.emit("state", app.state_json());
    Json(app.state_json())
}

async fn clear_notes(State(app): S) -> Json<Value> {
    {
        let mut s = app.settings.write();
        s.notes.clear();
        s.save();
    }
    crate::util::audit(json!({ "kind": "memory_reset" }));
    app.bus.emit("state", app.state_json());
    Json(app.state_json())
}

#[derive(Deserialize)]
struct TaskBody {
    text: String,
    mode: Option<Mode>,
    target: Option<String>,
}
async fn warm(State(app): S) -> StatusCode {
    app.warm();
    StatusCode::NO_CONTENT
}
async fn task(State(app): S, Json(b): Json<TaskBody>) -> Response {
    match app.start_task(b.text, b.mode, b.target.filter(|t| !t.trim().is_empty())) {
        Ok(v) => Json(v).into_response(),
        Err(e) => bad(StatusCode::CONFLICT, e),
    }
}
async fn stop(State(app): S) -> Json<Value> {
    Json(json!({ "stopped": app.stop_task("stopped from the app") }))
}

/// Clicks and errors in the Jarvis window, one log line each. The page sends what was clicked
/// (its label and where), never what was typed.
#[derive(Deserialize)]
struct UiEvent {
    kind: String,
    what: String,
    #[serde(default)]
    place: String,
}
async fn ui_log(Json(e): Json<UiEvent>) -> StatusCode {
    let clean = |s: &str, n: usize| crate::util::clip(&s.replace(['\n', '\r'], " "), n);
    let line = format!("{} {}{}", clean(&e.kind, 16), clean(&e.what, 120), if e.place.is_empty() { String::new() } else { format!(" | {}", clean(&e.place, 60)) });
    match e.kind.as_str() {
        "error" => crate::util::warn("ui", line),
        _ => crate::util::info("ui", line),
    }
    StatusCode::NO_CONTENT
}

/// Speech-to-text: the window posts 16 kHz WAV; partial text streams over the WebSocket.
async fn transcribe(State(app): S, headers: HeaderMap, body: axum::body::Bytes) -> Response {
    let choice = app.settings.read().stt.clone();
    let Some(r) = app.resolve(&choice) else { return bad(StatusCode::PRECONDITION_FAILED, "No speech model yet. Add an OpenAI, Groq, Gemini or Mistral key in Models.") };
    let Some(key) = r.key.clone() else { return bad(StatusCode::PRECONDITION_FAILED, "The speech model has no key.") };
    if body.len() < 2000 {
        return bad(StatusCode::BAD_REQUEST, "no speech recorded");
    }
    let seconds = (body.len() as f64 - 44.0) / 32000.0;
    let auto = headers.get("x-jarvis-autorun").and_then(|h| h.to_str().ok()) == Some("1");
    let bus = app.bus.clone();
    let t = std::time::Instant::now();
    crate::util::info("voice", format!("transcribing {seconds:.1} s of audio with {}/{}", r.spec.id, r.model.id));
    let res = providers::voice::transcribe(&app.http, r.spec, &key, &r.model.id, body.to_vec(), |partial| bus.emit("transcript", json!({ "partial": partial }))).await;
    match res {
        Ok(text) => {
            {
                let mut c = app.cost.lock();
                c.audio_s += seconds;
                if let Some(p) = providers::stt_price_per_min(&r.model.id) {
                    c.session_usd += p * seconds / 60.0;
                }
            }
            crate::util::info("voice", format!("transcript in {} ms: {} characters", t.elapsed().as_millis(), text.chars().count()));
            app.bus.emit("transcript", json!({ "final": text, "ms": t.elapsed().as_millis() as u64, "model": r.model.id }));
            let mut out = json!({ "text": text, "model": r.model.id });
            if auto && !text.trim().is_empty() {
                out["task"] = match app.start_task(text, None, None) {
                    Ok(v) => v,
                    Err(e) => json!({ "error": e }),
                };
            }
            Json(out).into_response()
        }
        Err(e) => {
            crate::util::error("voice", format!("transcription failed: {e}"));
            bad(StatusCode::BAD_GATEWAY, e.to_string())
        }
    }
}

/// Text-to-speech, streamed straight through as MP3 so playback starts at once.
async fn speak(State(app): S, Query(q): Query<HashMap<String, String>>) -> Response {
    let text = q.get("q").cloned().unwrap_or_default();
    let choice = app.settings.read().tts.clone();
    let Some(r) = app.resolve(&choice) else { return bad(StatusCode::PRECONDITION_FAILED, "no voice model") };
    let Some(key) = r.key.clone() else { return bad(StatusCode::PRECONDITION_FAILED, "no key") };
    match providers::voice::speak(&app.http, r.spec, &key, &r.model.id, &text).await {
        Ok(resp) => ([(header::CONTENT_TYPE, "audio/mpeg"), (header::CACHE_CONTROL, "no-store")], Body::from_stream(resp.bytes_stream())).into_response(),
        Err(e) => bad(StatusCode::BAD_GATEWAY, e.to_string()),
    }
}

#[derive(Deserialize)]
struct WindowBody {
    action: String,
}
async fn window(State(app): S, Json(b): Json<WindowBody>) -> Json<Value> {
    let c = match b.action.as_str() {
        "compact" => UiCmd::Compact,
        "expand" => UiCmd::Expand,
        "hide" => UiCmd::Hide,
        "quit" => UiCmd::Quit,
        _ => UiCmd::Show,
    };
    app.ui(c);
    Json(json!({ "ok": true }))
}

async fn ws(State(app): S, up: WebSocketUpgrade) -> Response {
    up.on_upgrade(move |socket| pump(app, socket))
}

async fn pump(app: Arc<App>, socket: WebSocket) {
    crate::util::info("api", "window connected (WebSocket)");
    let (mut tx, mut rx) = socket.split();
    let mut sub = app.bus.subscribe();
    let hello = json!({ "type": "hello", "data": { "state": app.state_json(), "models": app.catalog_json() } }).to_string();
    if tx.send(Message::Text(hello.into())).await.is_err() {
        return;
    }
    // Live microphone: binary frames are 24 kHz 16-bit mono PCM; the first one opens a listening
    // session, {"type":"mic","on":false} (or the window closing) ends it.
    let mut mic: Option<tokio::sync::mpsc::Sender<Vec<u8>>> = None;
    let mut mic_opening = false;
    let (mic_ready_tx, mut mic_ready_rx) = tokio::sync::mpsc::channel::<Result<tokio::sync::mpsc::Sender<Vec<u8>>, String>>(2);
    let mut pending: Vec<Vec<u8>> = Vec::new();
    loop {
        tokio::select! {
            m = sub.recv() => match m {
                Ok(s) => if tx.send(Message::Text(s.into())).await.is_err() { break },
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            },
            r = mic_ready_rx.recv() => {
                mic_opening = false;
                match r {
                    Some(Ok(s)) => {
                        // Audio spoken while the session opened is sent first, in order.
                        for f in pending.drain(..) {
                            let _ = s.send(f).await;
                        }
                        mic = Some(s);
                    }
                    Some(Err(e)) => {
                        pending.clear();
                        crate::util::warn("voice", format!("could not start listening: {e}"));
                        app.bus.emit("notice", json!({ "text": format!("Could not start listening: {e}") }));
                        app.bus.emit("listening", json!({ "on": false }));
                    }
                    None => {}
                }
            }
            m = rx.next() => match m {
                Some(Ok(Message::Binary(b))) => {
                    if let Some(s) = &mic {
                        if s.send(b.to_vec()).await.is_err() {
                            mic = None;
                        }
                    } else {
                        if pending.len() < 250 {
                            pending.push(b.to_vec());
                        }
                        if !mic_opening {
                            mic_opening = true;
                            let (app2, ready) = (app.clone(), mic_ready_tx.clone());
                            tokio::spawn(async move {
                                let r = match live_choice(&app2) {
                                    Some((key, model)) => providers::live_stt::start(app2.clone(), key, model).await.map_err(|e| e.to_string()),
                                    None => Err("live listening needs an OpenAI speech-to-text model in Models".into()),
                                };
                                let _ = ready.send(r).await;
                            });
                        }
                    }
                }
                Some(Ok(Message::Text(t))) => {
                    if let Ok(v) = serde_json::from_str::<Value>(&t) {
                        if v["type"] == "mic" && v["on"] == false {
                            mic = None;
                            pending.clear();
                        }
                    }
                }
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                _ => {}
            }
        }
    }
}

/// The key and model for live listening: the chosen speech-to-text model when it supports the
/// realtime session.
fn live_choice(app: &App) -> Option<(String, String)> {
    let s = app.settings.read().stt.clone()?;
    if !providers::live_stt::supports(&s.provider, &s.model) {
        return None;
    }
    let key = app.keys.read().get(&s.provider)?;
    Some((key, s.model))
}

async fn health(State(app): S) -> Json<Value> {
    Json(json!({ "ok": true, "version": crate::app::VERSION, "hooks": crate::win::hooks::HOOKS_OK.load(std::sync::atomic::Ordering::Relaxed), "running": app.current.lock().as_ref().map(|c| c.id.clone()) }))
}

pub async fn serve(app: Arc<App>, listener: tokio::net::TcpListener) {
    let r = Router::new()
        .route("/", get(index))
        .route("/app.css", get(|| async { ([(header::CONTENT_TYPE, "text/css; charset=utf-8"), (header::CACHE_CONTROL, "no-store")], CSS) }))
        .route("/app.js", get(|| async { ([(header::CONTENT_TYPE, "text/javascript; charset=utf-8"), (header::CACHE_CONTROL, "no-store")], JS) }))
        .route("/mic-worklet.js", get(|| async { ([(header::CONTENT_TYPE, "text/javascript; charset=utf-8")], MIC) }))
        .route("/fonts/{name}", get(font))
        .route("/api/health", get(health))
        .route("/api/state", get(state))
        .route("/api/setup", post(setup).delete(revoke))
        .route("/api/keys", post(set_key).delete(del_key))
        .route("/api/models/refresh", post(refresh))
        .route("/api/roles", post(set_role))
        .route("/api/settings", post(set_settings))
        .route("/api/memory", axum::routing::delete(clear_notes))
        .route("/api/task", post(task))
        .route("/api/stop", post(stop))
        .route("/api/warm", post(warm))
        .route("/api/ui-log", post(ui_log))
        .route("/api/voice", post(transcribe))
        .route("/api/speak", get(speak))
        .route("/api/window", post(window))
        .route("/ws", get(ws))
        .layer(axum::extract::DefaultBodyLimit::max(12 * 1024 * 1024))
        .layer(middleware::from_fn_with_state(app.clone(), guard))
        .with_state(app);
    if let Err(e) = axum::serve(listener, r).await {
        crate::util::error("api", format!("server stopped: {e}"));
    }
}
