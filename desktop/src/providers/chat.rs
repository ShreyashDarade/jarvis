//! One streaming call to any provider: system text + one user turn (text and JPEG images).
//! Text arrives as it is generated, so the runner can act on each completed line.
use super::{base_url, error_message, short_err, Kind, ModelInfo, Spec};
use anyhow::{anyhow, Result};
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::time::Duration;
use tokio::sync::mpsc::Sender;

#[derive(Debug)]
pub enum Ev {
    Text(String),
    /// `fast`: the provider confirmed Fast mode (priority processing), billed at its Fast rate.
    Usage { input: u64, cached: u64, output: u64, fast: bool },
    Stop(String),
}

pub struct Req<'a> {
    pub spec: &'static Spec,
    pub key: Option<String>,
    pub model: &'a ModelInfo,
    pub system: &'a str,
    pub text: &'a str,
    pub images: &'a [String],
    pub max_tokens: u32,
    /// How this model is called: reasoning level, Fast mode, cache (from its profile and card).
    pub tune: super::profile::Tune,
}

/// Optional request fields. A 400 that mentions one of them is retried without it.
#[derive(Clone)]
struct Opts {
    extras: bool,
    /// Reasoning level, as the model's profile says it takes; None: no reasoning field.
    level: Option<String>,
    /// OpenAI Fast mode (service_tier "priority"); dropped if the model refuses it.
    fast: bool,
    cache: bool,
}

/// Room for the answer: reasoning tokens count against the output limit, more at higher levels.
fn out_tokens(max: u32, level: Option<&str>) -> u32 {
    match level {
        None | Some("none") | Some("off") => max,
        Some("minimal") | Some("low") => max * 3,
        Some("medium") => max * 6,
        _ => max * 12,
    }
}

fn openai_body(r: &Req, o: &Opts) -> Value {
    let mut content = vec![json!({ "type": "text", "text": r.text })];
    for img in r.images {
        content.push(json!({ "type": "image_url", "image_url": { "url": format!("data:image/jpeg;base64,{img}") } }));
    }
    let mut b = json!({
        "model": r.model.id,
        "stream": true,
        "messages": [ { "role": "system", "content": r.system }, { "role": "user", "content": content } ],
    });
    let level = if o.extras { o.level.as_deref() } else { None };
    let room = out_tokens(r.max_tokens, level);
    if r.spec.id == "openai" {
        b["max_completion_tokens"] = json!(room);
    } else {
        b["max_tokens"] = json!(room);
    }
    if o.extras {
        if matches!(r.spec.id, "openai" | "openrouter" | "groq" | "xai" | "deepseek" | "mistral") {
            b["stream_options"] = json!({ "include_usage": true });
        }
        match (r.spec.id, level) {
            // OpenRouter: one switch for every model that reasons.
            ("openrouter", Some("off")) | ("openrouter", None) => b["reasoning"] = json!({ "enabled": false }),
            ("openrouter", Some(l)) => b["reasoning"] = json!({ "effort": l }),
            (_, Some(l)) => b["reasoning_effort"] = json!(l),
            _ => {}
        }
        if o.fast && r.spec.id == "openai" {
            b["service_tier"] = json!("priority");
        }
        // The fixed system prompt is the same on every call: a stable key keeps it in
        // OpenAI's prompt cache (cached input is billed at a tenth and answers sooner).
        if r.spec.id == "openai" && o.cache {
            b["prompt_cache_key"] = json!(format!("jarvis-{}", r.model.id));
        }
    }
    b
}

fn anthropic_body(r: &Req, o: &Opts) -> Value {
    let mut content: Vec<Value> = r
        .images
        .iter()
        .map(|img| json!({ "type": "image", "source": { "type": "base64", "media_type": "image/jpeg", "data": img } }))
        .collect();
    content.push(json!({ "type": "text", "text": r.text }));
    let level = if o.extras { o.level.as_deref() } else { None };
    let system = if o.cache {
        json!([ { "type": "text", "text": r.system, "cache_control": { "type": "ephemeral" } } ])
    } else {
        json!([ { "type": "text", "text": r.system } ])
    };
    let mut b = json!({
        "model": r.model.id,
        "max_tokens": out_tokens(r.max_tokens, level).max(1024),
        "stream": true,
        "system": system,
        "messages": [ { "role": "user", "content": content } ],
    });
    match level {
        // Thinking off, and the least effort the model takes.
        Some("off") => {
            b["thinking"] = json!({ "type": "disabled" });
            if r.model.effort {
                b["output_config"] = json!({ "effort": "low" });
            }
        }
        // A chosen effort: the model thinks as much as that level calls for.
        Some(l) => {
            b["output_config"] = json!({ "effort": l });
            if r.model.thinking_adaptive {
                b["thinking"] = json!({ "type": "adaptive" });
            }
        }
        None => {}
    }
    b
}

fn gemini_body(r: &Req, o: &Opts) -> Value {
    let mut parts: Vec<Value> = r.images.iter().map(|img| json!({ "inlineData": { "mimeType": "image/jpeg", "data": img } })).collect();
    parts.push(json!({ "text": r.text }));
    let mut b = json!({
        "systemInstruction": { "parts": [ { "text": r.system } ] },
        "contents": [ { "role": "user", "parts": parts } ],
        "generationConfig": { "maxOutputTokens": out_tokens(r.max_tokens * 2, o.level.as_deref()) },
    });
    if let (true, Some(l)) = (o.extras, o.level.as_deref()) {
        let id = r.model.id.to_lowercase();
        // Gemini 3 and later take a thinking level; 2.5 a token budget (0 turns it off on Flash).
        b["generationConfig"]["thinkingConfig"] = if id.starts_with("gemini-2.5") {
            json!({ "thinkingBudget": match l { "none" => 0, "low" => 1024, "medium" => 8192, _ => 24576 } })
        } else {
            json!({ "thinkingLevel": l })
        };
    }
    b
}

fn request(http: &reqwest::Client, r: &Req, o: &Opts) -> reqwest::RequestBuilder {
    let base = base_url(r.spec);
    let rb = match r.spec.kind {
        Kind::Anthropic => http
            .post(format!("{base}/messages"))
            .header("x-api-key", r.key.clone().unwrap_or_default())
            .header("anthropic-version", "2023-06-01")
            .json(&anthropic_body(r, o)),
        Kind::Gemini => http
            .post(format!("{base}/models/{}:streamGenerateContent?alt=sse", r.model.id))
            .header("x-goog-api-key", r.key.clone().unwrap_or_default())
            .json(&gemini_body(r, o)),
        Kind::OpenAi | Kind::Ollama => {
            let url = if r.spec.kind == Kind::Ollama { format!("{base}/v1/chat/completions") } else { format!("{base}/chat/completions") };
            let mut rb = http.post(url).json(&openai_body(r, o));
            if let Some(k) = &r.key {
                rb = rb.bearer_auth(k);
            }
            if r.spec.id == "openrouter" {
                rb = rb.header("X-Title", "Jarvis");
            }
            rb
        }
    };
    rb.timeout(Duration::from_secs(if r.spec.local { 300 } else { 120 }))
}

/// True when an error means the provider will refuse every call (no credit, bad or revoked key),
/// as opposed to a passing network or request problem.
pub fn is_account_error(msg: &str) -> bool {
    let m = msg.to_lowercase();
    m.contains("credit balance") || m.contains("billing") || m.contains("quota") || m.contains(" 401") || m.contains(" 403")
        || m.contains("api key") || m.contains("insufficient_quota") || m.contains("payment")
}

/// The cheapest real call a model accepts: a few tokens of text. Used once per provider when a
/// role is assigned, so a key that lists models but cannot pay is found before a task needs it.
pub async fn probe(http: &reqwest::Client, spec: &'static Spec, key: Option<String>, model: &ModelInfo) -> Result<()> {
    let (tx, mut rx) = tokio::sync::mpsc::channel(32);
    let tune = super::profile::Tune { level: super::profile::levels(model).first().cloned(), ..Default::default() };
    let req = Req { spec, key, model, system: "Reply with OK.", text: "OK?", images: &[], max_tokens: 16, tune };
    let call = stream(http, req, tx);
    let drain = async { while rx.recv().await.is_some() {} };
    let (res, _) = tokio::join!(call, drain);
    res
}

/// Streams one reply into `tx`. Returns when the reply ends or `tx` is dropped by the caller.
pub async fn stream(http: &reqwest::Client, r: Req<'_>, tx: Sender<Ev>) -> Result<()> {
    // Start from the model's profile (what it takes, what the owner chose on its card), so a
    // refusal costs one call, once.
    let known = super::caps::get(r.spec.id, &r.model.id);
    let mut opts = Opts { extras: known.extras != Some(false), level: r.tune.level.clone(), fast: r.tune.fast, cache: r.tune.cache };
    let resp = loop {
        let resp = request(http, &r, &opts).send().await.map_err(|e| anyhow!("{}: {}", r.spec.name, short_err(&e)))?;
        if resp.status().is_success() {
            break resp;
        }
        let status = resp.status().as_u16();
        let body = resp.text().await.unwrap_or_default();
        let account = body.contains("credit balance") || body.contains("billing");
        if status == 400 && opts.fast && !account && body.contains("service_tier") {
            crate::util::info("model", format!("{} has no Fast mode; using the standard tier", r.model.id));
            opts.fast = false;
            super::caps::learn(r.spec.id, &r.model.id, |c| c.fast = Some(false));
            continue;
        }
        let low = body.to_lowercase();
        if status == 400 && opts.extras && !account && opts.level.is_some() && (low.contains("reasoning") || low.contains("thinking") || low.contains("effort")) {
            // The level was refused: remember it, and try the next level the model lists.
            let l = opts.level.take().unwrap_or_default();
            super::caps::learn(r.spec.id, &r.model.id, |c| if !c.refused.contains(&l) { c.refused.push(l.clone()) });
            opts.level = super::profile::next_level(r.model, &l);
            if opts.level.is_none() {
                super::caps::learn(r.spec.id, &r.model.id, |c| c.effort = Some("off".into()));
            }
            crate::util::info("model", format!("{} refused reasoning {l}; using {}", r.model.id, opts.level.as_deref().unwrap_or("no reasoning field")));
            continue;
        }
        if status == 400 && opts.extras && !account {
            crate::util::warn("model", format!("{} rejected optional fields, retrying plain: {}", r.model.id, crate::util::clip(&body, 200)));
            opts.extras = false;
            super::caps::learn(r.spec.id, &r.model.id, |c| c.extras = Some(false));
            continue;
        }
        return Err(anyhow!("{} {status}: {}", r.spec.name, crate::util::clip(&error_message(&body), 260)));
    };
    let mut bytes = resp.bytes_stream();
    let mut buf: Vec<u8> = Vec::new();
    let (mut usage_in, mut usage_cached, mut usage_out) = (0u64, 0u64, 0u64);
    let mut tier_fast = false;
    while let Some(chunk) = bytes.next().await {
        let chunk = chunk.map_err(|e| anyhow!("stream broke: {}", short_err(&e)))?;
        buf.extend_from_slice(&chunk);
        while let Some(pos) = buf.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = buf.drain(..=pos).collect();
            let line = String::from_utf8_lossy(&line);
            let line = line.trim();
            let Some(data) = line.strip_prefix("data:") else { continue };
            let data = data.trim();
            if data == "[DONE]" {
                break;
            }
            let Ok(v) = serde_json::from_str::<Value>(data) else { continue };
            let mut text = String::new();
            match r.spec.kind {
                Kind::Anthropic => match v["type"].as_str().unwrap_or("") {
                    "content_block_delta" => {
                        if v["delta"]["type"] == "text_delta" {
                            text = v["delta"]["text"].as_str().unwrap_or("").to_string();
                        }
                    }
                    "message_start" => {
                        let u = &v["message"]["usage"];
                        usage_in = u["input_tokens"].as_u64().unwrap_or(0) + u["cache_creation_input_tokens"].as_u64().unwrap_or(0);
                        usage_cached = u["cache_read_input_tokens"].as_u64().unwrap_or(0);
                    }
                    "message_delta" => {
                        usage_out = v["usage"]["output_tokens"].as_u64().unwrap_or(usage_out);
                        if let Some(s) = v["delta"]["stop_reason"].as_str() {
                            let _ = tx.send(Ev::Stop(s.to_string())).await;
                        }
                    }
                    "error" => return Err(anyhow!("{}: {}", r.spec.name, v["error"]["message"].as_str().unwrap_or("stream error"))),
                    _ => {}
                },
                Kind::Gemini => {
                    for p in v.pointer("/candidates/0/content/parts").and_then(Value::as_array).into_iter().flatten() {
                        if p["thought"].as_bool() != Some(true) {
                            text.push_str(p["text"].as_str().unwrap_or(""));
                        }
                    }
                    if let Some(u) = v.get("usageMetadata") {
                        usage_in = u["promptTokenCount"].as_u64().unwrap_or(usage_in);
                        usage_cached = u["cachedContentTokenCount"].as_u64().unwrap_or(usage_cached);
                        usage_out = u["candidatesTokenCount"].as_u64().unwrap_or(0) + u["thoughtsTokenCount"].as_u64().unwrap_or(0);
                    }
                }
                Kind::OpenAi | Kind::Ollama => {
                    if let Some(t) = v.get("service_tier").and_then(Value::as_str) {
                        tier_fast = matches!(t, "priority" | "fast");
                    }
                    if let Some(t) = v.pointer("/choices/0/delta/content").and_then(Value::as_str) {
                        text = t.to_string();
                    }
                    if let Some(u) = v.get("usage").filter(|u| u.is_object()) {
                        usage_in = u["prompt_tokens"].as_u64().unwrap_or(usage_in);
                        usage_out = u["completion_tokens"].as_u64().unwrap_or(usage_out);
                        usage_cached = u.pointer("/prompt_tokens_details/cached_tokens").and_then(Value::as_u64).unwrap_or(usage_cached);
                    }
                    if let Some(e) = v.get("error") {
                        return Err(anyhow!("{}: {}", r.spec.name, e["message"].as_str().unwrap_or("stream error")));
                    }
                }
            }
            if !text.is_empty() && tx.send(Ev::Text(text)).await.is_err() {
                return Ok(());
            }
        }
    }
    // Anthropic reports fresh and cached input separately; the others include cached in the total.
    let fresh = if r.spec.kind == Kind::Anthropic { usage_in } else { usage_in.saturating_sub(usage_cached) };
    let _ = tx.send(Ev::Usage { input: fresh, cached: usage_cached, output: usage_out, fast: tier_fast }).await;
    Ok(())
}
