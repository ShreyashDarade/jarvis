//! The provider factory. Give it a key and it asks that provider which models the key can use,
//! sorts them into roles (actor needs image input; voice needs speech-to-text; speech needs
//! text-to-speech) and picks sensible defaults. Nothing is typed by hand: a model appears only if
//! the provider listed it in this run.
pub mod chat;
pub mod voice;
pub mod live_stt;
pub mod ws;
pub mod caps;
pub mod profile;
pub mod front;

use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// OpenAI-compatible: /models and /chat/completions.
    OpenAi,
    Anthropic,
    Gemini,
    Ollama,
}

pub struct Spec {
    pub id: &'static str,
    pub name: &'static str,
    pub kind: Kind,
    pub base: &'static str,
    pub env: &'static [&'static str],
    pub local: bool,
    pub key_url: &'static str,
}

pub const SPECS: &[Spec] = &[
    Spec { id: "anthropic", name: "Anthropic", kind: Kind::Anthropic, base: "https://api.anthropic.com/v1", env: &["ANTHROPIC_API_KEY"], local: false, key_url: "https://console.anthropic.com/settings/keys" },
    Spec { id: "openai", name: "OpenAI", kind: Kind::OpenAi, base: "https://api.openai.com/v1", env: &["OPENAI_API_KEY"], local: false, key_url: "https://platform.openai.com/api-keys" },
    Spec { id: "gemini", name: "Google Gemini", kind: Kind::Gemini, base: "https://generativelanguage.googleapis.com/v1beta", env: &["GEMINI_API_KEY", "GOOGLE_API_KEY"], local: false, key_url: "https://aistudio.google.com/apikey" },
    Spec { id: "openrouter", name: "OpenRouter", kind: Kind::OpenAi, base: "https://openrouter.ai/api/v1", env: &["OPENROUTER_API_KEY"], local: false, key_url: "https://openrouter.ai/keys" },
    Spec { id: "groq", name: "Groq", kind: Kind::OpenAi, base: "https://api.groq.com/openai/v1", env: &["GROQ_API_KEY"], local: false, key_url: "https://console.groq.com/keys" },
    Spec { id: "xai", name: "xAI", kind: Kind::OpenAi, base: "https://api.x.ai/v1", env: &["XAI_API_KEY"], local: false, key_url: "https://console.x.ai" },
    Spec { id: "mistral", name: "Mistral", kind: Kind::OpenAi, base: "https://api.mistral.ai/v1", env: &["MISTRAL_API_KEY"], local: false, key_url: "https://console.mistral.ai/api-keys" },
    Spec { id: "deepseek", name: "DeepSeek", kind: Kind::OpenAi, base: "https://api.deepseek.com", env: &["DEEPSEEK_API_KEY"], local: false, key_url: "https://platform.deepseek.com/api_keys" },
    Spec { id: "ollama", name: "Ollama (this PC)", kind: Kind::Ollama, base: "http://127.0.0.1:11434", env: &[], local: true, key_url: "https://ollama.com/download" },
    Spec { id: "lmstudio", name: "LM Studio (this PC)", kind: Kind::OpenAi, base: "http://127.0.0.1:1234/v1", env: &[], local: true, key_url: "https://lmstudio.ai" },
];

pub fn spec(id: &str) -> Option<&'static Spec> {
    SPECS.iter().find(|s| s.id == id)
}

/// Base URL, honouring ANTHROPIC_BASE_URL for Anthropic (https only, or loopback).
pub fn base_url(s: &Spec) -> String {
    if s.id == "anthropic" {
        if let Ok(b) = std::env::var("ANTHROPIC_BASE_URL") {
            let b = b.trim_end_matches('/');
            if b.starts_with("https://") || b.starts_with("http://127.0.0.1") || b.starts_with("http://localhost") {
                return if b.ends_with("/v1") { b.to_string() } else { format!("{b}/v1") };
            }
        }
    }
    s.base.to_string()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Vision {
    /// The provider says the model takes images.
    Yes,
    /// The model family is known to take images; the provider does not say.
    Likely,
    No,
    Unknown,
}

#[derive(Clone, Debug, Serialize)]
pub struct ModelInfo {
    pub provider: String,
    pub id: String,
    pub label: String,
    pub chat: bool,
    pub vision: Vision,
    pub stt: bool,
    pub stt_stream: bool,
    pub tts: bool,
    pub context: Option<u64>,
    /// USD per 1M input and output tokens.
    pub price: Option<(f64, f64)>,
    pub effort: bool,
    pub thinking_off: bool,
    pub coords_1000: bool,
    pub deprecated: bool,
    /// Takes a persistent realtime session (screen frames and audio in, actions out).
    pub realtime: bool,
    /// GPT-Live: hears the owner and hands the work to a Responses model it calls with tools.
    pub live: bool,
    /// The reasoning ("thinking") levels the model takes, fastest first; empty: no such setting.
    pub levels: Vec<String>,
    /// Anthropic: takes adaptive thinking.
    pub thinking_adaptive: bool,
}

impl ModelInfo {
    fn new(provider: &str, id: &str) -> Self {
        Self {
            provider: provider.into(),
            id: id.into(),
            label: id.into(),
            chat: true,
            vision: Vision::Unknown,
            stt: false,
            stt_stream: false,
            tts: false,
            context: None,
            price: price_for(id),
            effort: false,
            thinking_off: false,
            coords_1000: false,
            deprecated: false,
            realtime: false,
            live: false,
            levels: family_levels(provider, id),
            thinking_adaptive: false,
        }
    }
    pub fn actor_ok(&self) -> bool {
        self.chat && !self.deprecated && matches!(self.vision, Vision::Yes | Vision::Likely)
    }
}

const PRICES: &[(&str, f64, f64)] = &[
    ("claude-haiku-5-5", 0.10, 0.50), ("claude-sonnet-5-5", 2.0, 10.0), ("claude-opus-5-5", 4.0, 20.0),
    ("claude-fable-5-2", 8.0, 40.0), ("claude-fable-5-1", 10.0, 50.0), ("claude-fable-5", 10.0, 50.0),
    ("claude-opus-5", 5.0, 25.0), ("claude-sonnet-5", 2.0, 10.0), ("claude-opus-4-8", 5.0, 25.0),
    ("claude-opus-4-7", 5.0, 25.0), ("claude-opus-4-6", 5.0, 25.0), ("claude-sonnet-4-6", 3.0, 15.0),
    ("claude-opus-4-5", 5.0, 25.0), ("claude-haiku-4-5", 1.0, 5.0),
    ("gpt-6.3-astra", 8.0, 40.0), ("gpt-6.2-astra", 8.0, 40.0), ("gpt-6-astra", 10.0, 50.0),
    ("gpt-6.2-sol", 2.0, 10.0), ("gpt-6.1-sol", 2.0, 10.0), ("gpt-6-sol", 2.0, 10.0),
    // Realtime (live session), text rates from OpenAI's pricing page; screen images bill at $5/1M in.
    ("gpt-realtime", 4.0, 16.0), ("gpt-realtime-2", 4.0, 24.0), ("gpt-realtime-2.1", 4.0, 24.0), ("gpt-realtime-mini", 0.6, 2.4),
    ("gpt-5.4-nano", 0.2, 1.25),
    ("gpt-6.1-terra", 1.0, 5.0), ("gpt-6-luna", 0.10, 0.50), ("gpt-5.6-sol", 5.0, 30.0),
    ("gpt-5.6-terra", 2.0, 12.0), ("gpt-5.5", 5.0, 30.0), ("gpt-5.4-mini", 0.75, 4.50), ("gpt-4.1-mini", 0.40, 1.60), ("gpt-4.1-nano", 0.10, 0.40),
    ("gpt-4.1", 2.0, 8.0), ("gpt-4o-mini", 0.15, 0.60), ("gpt-4o", 2.50, 10.0),
    ("gemini-4-carbon", 4.0, 20.0), ("gemini-4-neon", 3.0, 15.0), ("gemini-4-hydrogen", 1.5, 7.5),
    ("gemini-3.8-flash", 0.75, 3.75), ("gemini-3.6-flash", 0.75, 3.75), ("gemini-3.5-flash-lite", 0.30, 2.50),
    ("gemini-3.1-flash-lite", 0.25, 1.50), ("gemini-3-flash", 0.50, 3.00),
];

/// Longest known prefix wins, so dated snapshots inherit their family's price.
pub fn price_for(id: &str) -> Option<(f64, f64)> {
    let id = id.rsplit('/').next().unwrap_or(id);
    // A smaller variant ("-mini", "-nano") never takes the full model's price.
    let small = |s: &str| s.contains("mini") || s.contains("nano");
    PRICES.iter().filter(|(p, _, _)| id.starts_with(p) && small(p) == small(id)).max_by_key(|(p, _, _)| p.len()).map(|(_, i, o)| (*i, *o))
}

/// USD per 1M cached (re-read) input tokens, from OpenAI's pricing page (2026-12-20). Models not
/// listed here are taken at a tenth of their input price.
const CACHED: &[(&str, f64)] = &[
    ("gpt-6.2-sol", 0.10), ("gpt-6.1-terra", 0.05), ("gpt-6-luna", 0.01), ("gpt-5.4-nano", 0.02),
    ("gpt-realtime", 0.40), ("gpt-realtime-2", 0.40), ("gpt-realtime-2.1", 0.40),
];
pub fn cached_price(id: &str, input: f64) -> f64 {
    let id = id.rsplit('/').next().unwrap_or(id);
    let small = |s: &str| s.contains("mini") || s.contains("nano");
    CACHED.iter().filter(|(p, _)| id.starts_with(p) && small(p) == small(id)).max_by_key(|(p, _)| p.len()).map(|(_, c)| *c).unwrap_or(input * 0.1)
}

/// USD per 1M image input tokens on realtime models (text input is $4).
pub const REALTIME_IMAGE_PRICE: f64 = 5.0;

/// USD per minute of active audio for GPT-Live sessions, from OpenAI's pricing page.
pub fn live_price_per_min(id: &str) -> Option<f64> {
    id.starts_with("gpt-live").then_some(0.05)
}

/// Realtime audio tokens, USD per 1M (input, output), from OpenAI's pricing page.
pub fn realtime_audio_price(id: &str) -> (f64, f64) {
    if id.contains("mini") { (10.0, 20.0) } else { (32.0, 64.0) }
}

/// USD per minute of audio for speech-to-text models, where published.
pub fn stt_price_per_min(id: &str) -> Option<f64> {
    [("gpt-4o-mini-transcribe", 0.003), ("gpt-4o-transcribe", 0.006), ("gpt-transcribe", 0.0045), ("gpt-live-transcribe", 0.017), ("whisper-1", 0.006)]
        .iter()
        .find(|(p, _)| id.starts_with(p))
        .map(|(_, v)| *v)
}

#[derive(Clone, Debug, Serialize, Default)]
pub struct ProviderState {
    pub id: String,
    pub name: String,
    pub local: bool,
    pub key_url: String,
    pub configured: bool,
    pub key_source: Option<crate::settings::KeySource>,
    pub key_hint: Option<String>,
    pub ok: bool,
    pub error: Option<String>,
    pub checked_ms: u64,
    pub latency_ms: u64,
    pub models: Vec<ModelInfo>,
    /// Set when the provider lists models but refuses calls (no credit, revoked key).
    pub blocked: Option<String>,
}

fn get(http: &reqwest::Client, url: &str, local: bool) -> reqwest::RequestBuilder {
    http.get(url).timeout(if local { Duration::from_millis(900) } else { Duration::from_secs(12) })
}

async fn json(rb: reqwest::RequestBuilder) -> Result<Value> {
    let r = rb.send().await.map_err(|e| anyhow!(short_err(&e)))?;
    let status = r.status();
    let body = r.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(anyhow!("{} {}", status.as_u16(), crate::util::clip(&error_message(&body), 220)));
    }
    serde_json::from_str(&body).map_err(|e| anyhow!("unexpected reply: {e}"))
}

pub fn short_err(e: &reqwest::Error) -> String {
    let mut chain = String::new();
    let mut src = std::error::Error::source(e);
    while let Some(s) = src {
        chain.push_str(": ");
        chain.push_str(&s.to_string());
        src = s.source();
    }
    if e.is_timeout() {
        format!("timed out{chain}")
    } else if e.is_connect() {
        format!("not reachable{chain}")
    } else {
        format!("{e}{chain}")
    }
}

/// Pulls the human-readable message out of a provider error body.
pub fn error_message(body: &str) -> String {
    let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let m = v.pointer("/error/message").or_else(|| v.pointer("/message")).or_else(|| v.pointer("/error")).and_then(|m| m.as_str());
    m.map(str::to_string).unwrap_or_else(|| body.trim().to_string())
}

fn openai_chat_like(id: &str) -> bool {
    let id = id.to_lowercase();
    let ok = id.starts_with("gpt-") || id.starts_with("chatgpt-") || (id.starts_with('o') && id.chars().nth(1).is_some_and(|c| c.is_ascii_digit()));
    let bad = ["audio", "realtime", "tts", "transcribe", "search", "image", "embedding", "moderation", "instruct", "live", "whisper", "dall-e", "translate", "codex", "computer-use", "deep-research", "cyber"];
    ok && !bad.iter().any(|b| id.contains(b))
}

fn vision_by_family(id: &str) -> Vision {
    let id = id.to_lowercase();
    let yes = ["gpt-4o", "gpt-4.1", "gpt-4.5", "gpt-5", "gpt-6", "o1", "o3", "o4", "claude-", "gemini", "grok-4", "grok-5", "grok-2-vision", "vision", "llama-4", "pixtral", "qwen2.5-vl", "qwen3-vl", "llava", "gemma3", "gemma-3", "mistral-medium", "mistral-small-3"];
    if yes.iter().any(|y| id.contains(y)) {
        Vision::Likely
    } else if id.contains("deepseek") || id.contains("gpt-3.5") || id.contains("whisper") {
        Vision::No
    } else {
        Vision::Unknown
    }
}

/// The reasoning levels a model family takes, fastest first, from the providers' published API
/// references. Older families (GPT-4.x, GPT-3.5, Gemini 2.0 and earlier) take none, so the setting
/// is off for them. Anthropic and OpenRouter models are filled from what their API lists.
pub fn family_levels(provider: &str, id: &str) -> Vec<String> {
    let id = id.rsplit('/').next().unwrap_or(id).to_lowercase();
    let v = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    match provider {
        "openai" => {
            if id.starts_with("gpt-realtime") || id.starts_with("gpt-live") || id.contains("transcribe") || id.contains("tts") || id.contains("whisper") {
                Vec::new()
            } else if id == "gpt-5" || id.starts_with("gpt-5-") {
                // The first GPT-5 release: "minimal" is its fastest level.
                v(&["minimal", "low", "medium", "high"])
            } else if id.starts_with("gpt-5") || id.starts_with("gpt-6") {
                v(&["none", "low", "medium", "high", "xhigh"])
            } else if id.starts_with('o') && id.chars().nth(1).is_some_and(|c| c.is_ascii_digit()) {
                v(&["low", "medium", "high"])
            } else {
                Vec::new()
            }
        }
        "gemini" => {
            if id.starts_with("gemini-3") || id.starts_with("gemini-4") {
                if id.contains("flash") { v(&["minimal", "low", "medium", "high"]) } else { v(&["low", "high"]) }
            } else if id.starts_with("gemini-2.5") {
                if id.contains("pro") { v(&["low", "medium", "high"]) } else { v(&["none", "low", "medium", "high"]) }
            } else {
                Vec::new()
            }
        }
        "xai" if id.starts_with("grok-3-mini") => v(&["low", "high"]),
        _ => Vec::new(),
    }
}

/// Asks one provider for its models. `key` is None for local servers.
pub async fn discover(http: &reqwest::Client, s: &Spec, key: Option<&str>) -> Result<Vec<ModelInfo>> {
    let base = base_url(s);
    let mut out = Vec::new();
    match s.kind {
        Kind::Anthropic => {
            let key = key.ok_or_else(|| anyhow!("no key"))?;
            let v = json(get(http, &format!("{base}/models?limit=1000"), false).header("x-api-key", key).header("anthropic-version", "2023-06-01")).await?;
            for m in v["data"].as_array().into_iter().flatten() {
                let id = m["id"].as_str().unwrap_or_default();
                let mut mi = ModelInfo::new(s.id, id);
                mi.label = m["display_name"].as_str().unwrap_or(id).to_string();
                mi.vision = match m.pointer("/capabilities/image_input/supported").and_then(Value::as_bool) {
                    Some(true) => Vision::Yes,
                    Some(false) => Vision::No,
                    None => Vision::Likely,
                };
                mi.context = m["max_input_tokens"].as_u64();
                mi.effort = m.pointer("/capabilities/effort/low/supported").and_then(Value::as_bool).unwrap_or(false);
                mi.thinking_off = m.pointer("/capabilities/thinking/types/disabled/supported").and_then(Value::as_bool).unwrap_or(false);
                mi.thinking_adaptive = m.pointer("/capabilities/thinking/types/adaptive/supported").and_then(Value::as_bool).unwrap_or(false);
                // Levels as the API lists them: "off" (thinking disabled), then each effort level.
                let mut lv = Vec::new();
                if mi.thinking_off {
                    lv.push("off".to_string());
                }
                for l in ["low", "medium", "high", "xhigh", "max"] {
                    if m.pointer(&format!("/capabilities/effort/{l}/supported")).and_then(Value::as_bool).unwrap_or(false) {
                        lv.push(l.to_string());
                    }
                }
                mi.levels = if lv.iter().any(|l| l != "off") { lv } else { Vec::new() };
                mi.deprecated = m["lifecycle"].as_str().is_some_and(|l| l != "active");
                out.push(mi);
            }
        }
        Kind::Gemini => {
            let key = key.ok_or_else(|| anyhow!("no key"))?;
            let v = json(get(http, &format!("{base}/models?pageSize=1000"), false).header("x-goog-api-key", key)).await?;
            let bad = ["embedding", "aqa", "imagen", "image", "tts", "live", "native-audio", "transcribe", "robotics", "veo", "lyria", "genie", "decision", "nano-banana", "omni", "learnlm", "translate"];
            for m in v["models"].as_array().into_iter().flatten() {
                let name = m["name"].as_str().unwrap_or_default().trim_start_matches("models/").to_string();
                let methods: Vec<&str> = m["supportedGenerationMethods"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                let lname = name.to_lowercase();
                if lname.contains("tts") && methods.contains(&"generateContent") {
                    let mut mi = ModelInfo::new(s.id, &name);
                    mi.chat = false;
                    mi.tts = false; // Gemini speech returns raw PCM; not wired as a voice yet.
                    continue;
                }
                if !methods.contains(&"generateContent") || bad.iter().any(|b| lname.contains(b)) {
                    continue;
                }
                let mut mi = ModelInfo::new(s.id, &name);
                mi.label = m["displayName"].as_str().unwrap_or(&name).to_string();
                mi.vision = Vision::Likely;
                mi.context = m["inputTokenLimit"].as_u64();
                mi.coords_1000 = true;
                mi.stt = lname.contains("flash");
                mi.stt_stream = mi.stt;
                mi.deprecated = lname.contains("preview") && lname.contains("2.0");
                out.push(mi);
            }
        }
        Kind::Ollama => {
            let v = json(get(http, &format!("{base}/api/tags"), true)).await?;
            for m in v["models"].as_array().into_iter().flatten() {
                let id = m["name"].as_str().unwrap_or_default();
                let mut mi = ModelInfo::new(s.id, id);
                mi.price = Some((0.0, 0.0));
                let show = http.post(format!("{base}/api/show")).timeout(Duration::from_secs(3)).json(&serde_json::json!({ "model": id }));
                mi.vision = match json(show).await {
                    Ok(sv) => {
                        let caps: Vec<&str> = sv["capabilities"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                        if caps.contains(&"vision") { Vision::Yes } else if caps.is_empty() { vision_by_family(id) } else { Vision::No }
                    }
                    Err(_) => vision_by_family(id),
                };
                out.push(mi);
            }
        }
        Kind::OpenAi => {
            let mut rb = get(http, &format!("{base}/models"), s.local);
            if let Some(k) = key {
                rb = rb.bearer_auth(k);
            } else if !s.local && s.id != "openrouter" {
                return Err(anyhow!("no key"));
            }
            let v = json(rb).await?;
            for m in v["data"].as_array().into_iter().flatten() {
                let id = m["id"].as_str().unwrap_or_default();
                let lid = id.to_lowercase();
                let mut mi = ModelInfo::new(s.id, id);
                mi.context = m["context_length"].as_u64().or_else(|| m["context_window"].as_u64()).or_else(|| m["max_context_length"].as_u64());
                match s.id {
                    "openai" => {
                        if lid.contains("transcribe") || lid.contains("whisper") {
                            // Every speech-to-text model, newest included (gpt-live-transcribe,
                            // gpt-realtime-whisper); speaker-labelling ones are not for commands.
                            mi.chat = false;
                            mi.stt = !lid.contains("diarize");
                            mi.stt_stream = lid.contains("transcribe") || lid.contains("realtime-whisper");
                            mi.vision = Vision::No;
                        } else if lid.starts_with("gpt-realtime") && !lid.contains("translate") && !lid.contains("whisper") {
                            // Realtime: hears the owner and sees the screen in one session, acts itself.
                            mi.chat = false;
                            mi.realtime = true;
                            mi.vision = Vision::Yes;
                        } else if lid.starts_with("gpt-live") && !lid.contains("translate") {
                            // GPT-Live: hears the owner; hands the work, with screenshots, to a
                            // Responses model that calls Jarvis's tools.
                            mi.chat = false;
                            mi.live = true;
                            mi.vision = Vision::Yes;
                        } else if lid.contains("tts") {
                            mi.chat = false;
                            mi.tts = true;
                            mi.vision = Vision::No;
                        } else if openai_chat_like(&lid) {
                            mi.vision = vision_by_family(&lid);
                        } else {
                            continue;
                        }
                    }
                    "openrouter" => {
                        let ins: Vec<&str> = m.pointer("/architecture/input_modalities").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect();
                        let outs: Vec<&str> = m.pointer("/architecture/output_modalities").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect();
                        if !outs.is_empty() && !outs.contains(&"text") {
                            continue;
                        }
                        mi.vision = if ins.contains(&"image") { Vision::Yes } else { Vision::No };
                        let p = |k: &str| m.pointer(&format!("/pricing/{k}")).and_then(Value::as_str).and_then(|x| x.parse::<f64>().ok());
                        if let (Some(i), Some(o)) = (p("prompt"), p("completion")) {
                            mi.price = Some((i * 1e6, o * 1e6));
                        }
                        mi.label = m["name"].as_str().unwrap_or(id).to_string();
                        let params: Vec<&str> = m["supported_parameters"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                        if params.contains(&"reasoning") {
                            mi.levels = ["off", "low", "medium", "high"].iter().map(|s| s.to_string()).collect();
                        }
                        if id.starts_with("google/") {
                            mi.coords_1000 = true;
                        }
                    }
                    "groq" => {
                        if lid.contains("whisper") {
                            mi.chat = false;
                            mi.stt = true;
                            mi.vision = Vision::No;
                        } else if lid.contains("tts") || lid.contains("guard") || lid.contains("orpheus") {
                            continue;
                        } else {
                            mi.vision = vision_by_family(&lid);
                        }
                    }
                    "mistral" => {
                        if lid.contains("voxtral") && (lid.contains("transcribe") || lid.contains("mini")) {
                            mi.chat = !lid.contains("transcribe");
                            mi.stt = true;
                        }
                        if lid.contains("embed") || lid.contains("moderation") || lid.contains("ocr") {
                            continue;
                        }
                        mi.vision = match m.pointer("/capabilities/vision").and_then(Value::as_bool) {
                            Some(true) => Vision::Yes,
                            Some(false) => Vision::No,
                            None => vision_by_family(&lid),
                        };
                    }
                    "lmstudio" => {
                        if lid.contains("embed") {
                            continue;
                        }
                        mi.price = Some((0.0, 0.0));
                        mi.vision = vision_by_family(&lid);
                    }
                    _ => {
                        if lid.contains("embed") || lid.contains("image") || lid.contains("tts") {
                            continue;
                        }
                        mi.vision = vision_by_family(&lid);
                    }
                }
                out.push(mi);
            }
            if s.id == "lmstudio" {
                if let Ok(v) = json(get(http, &format!("{}/api/v0/models", base.trim_end_matches("/v1")), true)).await {
                    for m in v["data"].as_array().into_iter().flatten() {
                        if let (Some(id), Some(t)) = (m["id"].as_str(), m["type"].as_str()) {
                            if let Some(mi) = out.iter_mut().find(|x| x.id == id) {
                                mi.vision = if t == "vlm" { Vision::Yes } else { Vision::No };
                            }
                        }
                    }
                }
            }
        }
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out.dedup_by(|a, b| a.id == b.id);
    Ok(out)
}

/// The acting model. Measured on this PC (screenshot + 7 KB prompt, reasoning off): gpt-6.1-terra
/// first word 1.1-1.4 s and follows the command language reliably; gpt-5.4-mini is faster
/// (0.9-1.3 s) but claimed work it had not done in live tests, so it ranks low.
/// The first one a key unlocks wins.
const ACTOR_PREF: &[&str] = &[
    "claude-haiku-5-5", "gpt-6.1-terra", "gemini-3.8-flash", "gpt-6-luna", "gpt-5.6-terra", "gemini-3.5-flash-lite", "claude-sonnet-5-5",
    "gpt-4.1", "gpt-5.4-mini", "gpt-4.1-mini", "gpt-4o",
];
/// The backup takes over when the actor fails or gets stuck, so it is a stronger model.
const FALLBACK_PREF: &[&str] = &[
    "claude-sonnet-5-5", "gpt-6.2-sol", "gemini-4-hydrogen", "gpt-5.5", "gpt-6.1-terra", "gpt-5.6-terra", "gpt-4.1",
    "claude-haiku-5-5", "gemini-3.8-flash", "gpt-6-luna", "gpt-4o",
];
/// Newest first: gpt-live-transcribe heard every request down to 10% volume in Jarvis's tests and
/// gave its words 0.19-0.44 s after speech ended.
const STT_PREF: &[&str] = &["gpt-live-transcribe", "gpt-transcribe", "gpt-realtime-whisper", "gpt-4o-mini-transcribe", "gpt-4o-transcribe", "whisper-large-v3-turbo", "whisper-large-v3", "gemini-3.5-flash-lite", "gemini-3.8-flash", "voxtral", "whisper-1"];
const TTS_PREF: &[&str] = &["gpt-4o-mini-tts", "tts-1", "tts-1-hd"];
/// The checker: a small, cheap model that sees a screenshot and answers in a word or two
/// (is the task done, is this step risky). Smallest and fastest first.
const ROUTER_PREF: &[&str] = &[
    "gpt-5.4-nano", "gemini-3.5-flash-lite", "claude-haiku-5-5", "gpt-5.4-mini", "gpt-4.1-mini", "gemini-3.8-flash", "gpt-4o-mini", "gpt-6-luna",
];

/// A listed id is the preferred model itself, or a dated or tagged release of it
/// ("gpt-4.1-mini-2025-04-14", "llama3:8b", "-latest"); never a specialised variant
/// that only shares the prefix ("gpt-6.1-terra-healthcare").
fn is_release_of(id: &str, p: &str) -> bool {
    let id = id.rsplit('/').next().unwrap_or(id);
    let Some(rest) = id.strip_prefix(p) else { return false };
    rest.is_empty()
        || rest.starts_with(':')
        || rest.starts_with('@')
        || rest == "-latest"
        || rest.strip_prefix('-').is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit()))
}

fn pick<'a>(models: &[&'a ModelInfo], pref: &[&str], skip: Option<&str>) -> Option<&'a ModelInfo> {
    for p in pref {
        let mut hits: Vec<&&ModelInfo> = models.iter().filter(|m| is_release_of(&m.id, p) && Some(m.id.as_str()) != skip && !m.deprecated).collect();
        // The undated alias first: it tracks the provider's current release.
        hits.sort_by_key(|m| m.id.len());
        if let Some(m) = hits.first() {
            return Some(m);
        }
    }
    let mut v: Vec<&&ModelInfo> = models.iter().filter(|m| Some(m.id.as_str()) != skip).collect();
    v.sort_by(|a, b| {
        let pa = a.price.map(|p| p.0).unwrap_or(f64::MAX);
        let pb = b.price.map(|p| p.0).unwrap_or(f64::MAX);
        (a.vision != Vision::Yes).cmp(&(b.vision != Vision::Yes)).then(pa.partial_cmp(&pb).unwrap_or(std::cmp::Ordering::Equal))
    });
    v.first().map(|m| **m)
}

pub fn default_actor<'a>(all: &[&'a ModelInfo], skip: Option<&str>) -> Option<&'a ModelInfo> {
    let actors: Vec<&ModelInfo> = all.iter().copied().filter(|m| m.actor_ok()).collect();
    pick(&actors, ACTOR_PREF, skip)
}
pub fn default_fallback<'a>(all: &[&'a ModelInfo], actor: Option<&str>) -> Option<&'a ModelInfo> {
    let actors: Vec<&ModelInfo> = all.iter().copied().filter(|m| m.actor_ok()).collect();
    pick(&actors, FALLBACK_PREF, actor)
}
pub fn default_stt<'a>(all: &[&'a ModelInfo]) -> Option<&'a ModelInfo> {
    let v: Vec<&ModelInfo> = all.iter().copied().filter(|m| m.stt).collect();
    pick(&v, STT_PREF, None)
}
/// The live model. In Jarvis's spoken comparison (the same 8 tasks on each), gpt-live-1.2 handing
/// the work to the acting model finished in a median 7.8 s for $0.07 with better answers;
/// gpt-realtime-2.1 acted 0.1 s sooner but took 13.1 s and $0.86, and three answers came back empty.
const LIVE_PREF: &[&str] = &["gpt-live-1.2", "gpt-live-1.1", "gpt-realtime-2.1", "gpt-realtime-2", "gpt-realtime"];
pub fn default_live<'a>(all: &[&'a ModelInfo]) -> Option<&'a ModelInfo> {
    let v: Vec<&ModelInfo> = all.iter().copied().filter(|m| m.realtime || m.live).collect();
    if v.is_empty() {
        return None;
    }
    pick(&v, LIVE_PREF, None)
}
pub fn default_router<'a>(all: &[&'a ModelInfo]) -> Option<&'a ModelInfo> {
    let v: Vec<&ModelInfo> = all.iter().copied().filter(|m| m.actor_ok()).collect();
    pick(&v, ROUTER_PREF, None)
}
pub fn default_tts<'a>(all: &[&'a ModelInfo]) -> Option<&'a ModelInfo> {
    let v: Vec<&ModelInfo> = all.iter().copied().filter(|m| m.tts).collect();
    pick(&v, TTS_PREF, None)
}
