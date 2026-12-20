//! OpenAI Responses over one persistent WebSocket (`wss://api.openai.com/v1/responses`).
//! Every turn is still stateless (`store: false`, no previous response): the gain is the open
//! connection itself. Measured on this PC with gpt-6.1-terra, Fast mode and a 1280x720 screenshot,
//! the first token came in a median 526 ms against 1020 ms for the same request over HTTP.
//!
//! A connection carries one response at a time, and the same connection is reused turn after
//! turn: OpenAI keeps per-connection state that makes later requests on it faster (a fresh
//! connection per call measured no faster than HTTP). A reply cut short (the owner took over,
//! the screen changed) drops its connection, because the rest of that reply would otherwise
//! arrive on the next call; a replacement opens in the background at once.
use super::chat::{Ev, Req};
use anyhow::{anyhow, Result};
use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::Sender;
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message};

pub type Conn = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Connections live up to 60 minutes; one older than this is replaced.
const MAX_AGE: Duration = Duration::from_secs(50 * 60);

#[derive(Default)]
pub struct Pool {
    slot: Mutex<Option<(Conn, Instant)>>,
    opening: AtomicBool,
}

pub async fn open(key: &str) -> Result<Conn> {
    let mut req = "wss://api.openai.com/v1/responses".into_client_request()?;
    req.headers_mut().insert("Authorization", format!("Bearer {key}").parse()?);
    let (ws, _) = tokio::time::timeout(Duration::from_secs(8), tokio_tungstenite::connect_async(req)).await.map_err(|_| anyhow!("no answer in 8 s"))??;
    Ok(ws)
}

impl Pool {
    /// Opens a standby connection in the background when none is ready.
    pub fn refill(self: &Arc<Self>, key: String) {
        if self.slot.lock().as_ref().is_some_and(|(_, at)| at.elapsed() < MAX_AGE) || self.opening.swap(true, Ordering::SeqCst) {
            return;
        }
        let me = self.clone();
        tokio::spawn(async move {
            let t = Instant::now();
            match open(&key).await {
                Ok(c) => {
                    crate::util::debug("ws", format!("connection ready in {} ms", t.elapsed().as_millis()));
                    let mut s = me.slot.lock();
                    if s.is_none() {
                        *s = Some((c, Instant::now()));
                    }
                }
                Err(e) => crate::util::warn("ws", format!("could not open a connection: {e}")),
            }
            me.opening.store(false, Ordering::SeqCst);
        });
    }

    fn take(&self) -> Option<Conn> {
        self.slot.lock().take().filter(|(_, at)| at.elapsed() < MAX_AGE).map(|(c, _)| c)
    }

    fn put(&self, c: Conn) {
        let mut s = self.slot.lock();
        if s.is_none() {
            *s = Some((c, Instant::now()));
        }
    }
}

/// Why a WebSocket call failed: `before_text` means nothing reached the caller yet, so the same
/// request can safely go over HTTP instead.
pub struct WsError {
    pub err: anyhow::Error,
    pub before_text: bool,
}

fn body(r: &Req) -> Value {
    let mut content = vec![json!({ "type": "input_text", "text": r.text })];
    for img in r.images {
        content.push(json!({ "type": "input_image", "image_url": format!("data:image/jpeg;base64,{img}") }));
    }
    let level = r.tune.level.as_deref();
    let mut b = json!({
        "type": "response.create",
        "model": r.model.id,
        "store": false,
        "instructions": r.system,
        "input": [ { "type": "message", "role": "user", "content": content } ],
        "max_output_tokens": match level { None | Some("none") => r.max_tokens, Some("minimal") | Some("low") => r.max_tokens * 3, Some("medium") => r.max_tokens * 6, _ => r.max_tokens * 12 },
    });
    if let Some(l) = level {
        b["reasoning"] = json!({ "effort": l });
    }
    if r.tune.fast {
        b["service_tier"] = json!("priority");
    }
    if r.tune.cache {
        b["prompt_cache_key"] = json!(format!("jarvis-{}", r.model.id));
    }
    b
}

/// Streams one reply. Text arrives as `Ev::Text`; usage and the tier come at the end.
pub async fn stream(pool: &Arc<Pool>, key: &str, r: &Req<'_>, tx: Sender<Ev>) -> std::result::Result<(), WsError> {
    let pre = |e: anyhow::Error| WsError { err: e, before_text: true };
    let mut ws = match pool.take() {
        Some(c) => c,
        None => open(key).await.map_err(pre)?,
    };
    // If this call ends without a clean finish (cut short, failed), a replacement opens.
    struct Refill<'a>(&'a Arc<Pool>, String, bool);
    impl Drop for Refill<'_> {
        fn drop(&mut self) {
            if !self.2 {
                self.0.refill(std::mem::take(&mut self.1));
            }
        }
    }
    let mut guard = Refill(pool, key.to_string(), false);
    ws.send(Message::Text(body(r).to_string().into())).await.map_err(|e| pre(anyhow!("send: {e}")))?;
    let mut sent_text = false;
    loop {
        let msg = match tokio::time::timeout(Duration::from_secs(120), ws.next()).await {
            Err(_) => return Err(WsError { err: anyhow!("OpenAI: no reply in 120 s"), before_text: !sent_text }),
            Ok(None) => return Err(WsError { err: anyhow!("OpenAI closed the connection"), before_text: !sent_text }),
            Ok(Some(Err(e))) => return Err(WsError { err: anyhow!("stream broke: {e}"), before_text: !sent_text }),
            Ok(Some(Ok(m))) => m,
        };
        let Message::Text(t) = msg else { continue };
        let Ok(v) = serde_json::from_str::<Value>(&t) else { continue };
        match v["type"].as_str().unwrap_or("") {
            "response.output_text.delta" => {
                let d = v["delta"].as_str().unwrap_or("");
                if !d.is_empty() {
                    sent_text = true;
                    if tx.send(Ev::Text(d.to_string())).await.is_err() {
                        // The caller stopped listening mid-reply: this connection is not reusable.
                        return Ok(());
                    }
                }
            }
            "response.completed" | "response.incomplete" => {
                let resp = &v["response"];
                let u = &resp["usage"];
                let input = u["input_tokens"].as_u64().unwrap_or(0);
                let cached = u.pointer("/input_tokens_details/cached_tokens").and_then(Value::as_u64).unwrap_or(0);
                let output = u["output_tokens"].as_u64().unwrap_or(0);
                let fast = matches!(resp["service_tier"].as_str(), Some("priority") | Some("fast"));
                if let Some(reason) = resp.pointer("/incomplete_details/reason").and_then(Value::as_str) {
                    let _ = tx.send(Ev::Stop(reason.to_string())).await;
                }
                let _ = tx.send(Ev::Usage { input: input.saturating_sub(cached), cached, output, fast }).await;
                guard.2 = true;
                pool.put(ws);
                return Ok(());
            }
            "error" | "response.failed" => {
                let e = v.pointer("/error/message").or_else(|| v.pointer("/response/error/message")).and_then(Value::as_str).unwrap_or("request failed");
                // Learn what the model refused, so the next call fits it (this one goes over HTTP).
                let low = e.to_lowercase();
                let (p, m) = (r.spec.id, r.model.id.as_str());
                if !sent_text {
                    if low.contains("service_tier") || low.contains("priority") {
                        super::caps::learn(p, m, |c| c.fast = Some(false));
                    } else if low.contains("reasoning") || low.contains("effort") {
                        // The level was refused: the HTTP retry learns the next level it takes.
                        if let Some(l) = r.tune.level.clone() {
                            super::caps::learn(p, m, |c| if !c.refused.contains(&l) { c.refused.push(l.clone()) });
                            if super::profile::next_level(r.model, &l).is_none() {
                                super::caps::learn(p, m, |c| c.effort = Some("off".into()));
                            }
                        }
                    } else if low.contains("not supported") || low.contains("unsupported") || low.contains("does not exist") {
                        super::caps::learn(p, m, |c| c.ws = Some(false));
                    }
                }
                return Err(WsError { err: anyhow!("OpenAI: {e}"), before_text: !sent_text });
            }
            _ => {}
        }
    }
}
