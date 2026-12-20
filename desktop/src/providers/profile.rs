//! A model's profile: what it can do (see the screen, hear the owner, reason at which levels, take
//! Fast mode, the persistent connection, a prompt cache), what the owner chose for it on its card,
//! and from both, exactly how each request to it is built. Every call goes through `tune`, so
//! picking another model changes every setting with it: a GPT-4.1 gets no reasoning field at all,
//! a GPT-6 its chosen level, Claude its effort and thinking, Gemini its thinking level or budget.
use super::{caps, ModelInfo};
use crate::settings::Settings;
use serde_json::{json, Value};

/// How one request to a model is built.
#[derive(Clone, Debug, Default)]
pub struct Tune {
    /// Reasoning level to send; None: send no reasoning field.
    pub level: Option<String>,
    pub fast: bool,
    pub ws: bool,
    pub cache: bool,
}

pub fn pref_key(provider: &str, model: &str) -> String {
    format!("{provider}/{model}")
}

/// What the model is for in Jarvis.
pub fn kind(m: &ModelInfo) -> &'static str {
    if m.realtime {
        "realtime"
    } else if m.live {
        "live"
    } else if m.stt && !m.chat {
        "transcribe"
    } else if m.tts {
        "voice"
    } else {
        "chat"
    }
}

/// The levels the model takes now: what its family or its provider lists, less what it refused.
pub fn levels(m: &ModelInfo) -> Vec<String> {
    let c = caps::get(&m.provider, &m.id);
    if c.effort.as_deref() == Some("off") || c.extras == Some(false) {
        return Vec::new();
    }
    let mut v = m.levels.clone();
    if c.effort.as_deref() == Some("low") {
        v.retain(|l| l != "none" && l != "minimal");
    }
    v.retain(|l| !c.refused.contains(l));
    v
}

pub fn takes_fast(m: &ModelInfo) -> bool {
    m.provider == "openai" && m.chat && caps::get(&m.provider, &m.id).fast != Some(false)
}

pub fn takes_ws(m: &ModelInfo) -> bool {
    m.provider == "openai" && m.chat && caps::get(&m.provider, &m.id).ws != Some(false)
}

/// How the provider caches the fixed instructions, if it does.
pub fn cache_kind(m: &ModelInfo) -> Option<&'static str> {
    match m.provider.as_str() {
        "openai" if m.chat => Some("prompt cache key"),
        "openai" if m.realtime || m.live => Some("automatic"),
        "anthropic" => Some("cache breakpoint"),
        "gemini" => Some("implicit"),
        "openrouter" | "deepseek" | "xai" | "groq" => Some("automatic"),
        _ => None,
    }
}

pub fn tune(m: &ModelInfo, s: &Settings) -> Tune {
    let p = s.model_prefs.get(&pref_key(&m.provider, &m.id)).cloned().unwrap_or_default();
    let lv = levels(m);
    let level = match p.reasoning {
        Some(l) if lv.contains(&l) => Some(l),
        _ => lv.first().cloned(),
    };
    Tune {
        level,
        fast: takes_fast(m) && p.fast.unwrap_or(s.fast_mode),
        ws: takes_ws(m) && p.ws.unwrap_or(s.ws_mode),
        cache: p.cache.unwrap_or(true),
    }
}

/// The next level after `l` that the model still takes (one step slower), for a retry after a refusal.
pub fn next_level(m: &ModelInfo, l: &str) -> Option<String> {
    let lv = levels(m);
    let all = &m.levels;
    let at = all.iter().position(|x| x == l)?;
    all[at + 1..].iter().find(|x| lv.contains(x)).cloned()
}

/// One line for a role: how Jarvis calls this model now.
pub fn summary(m: &ModelInfo, s: &Settings) -> String {
    let t = tune(m, s);
    let mut parts = Vec::new();
    match kind(m) {
        "realtime" => parts.push("hears you and sees the screen itself".to_string()),
        "live" => parts.push("hears you, hands the work with screenshots to the acting model".to_string()),
        "transcribe" => {
            parts.push("words, then the acting model reads the screen".to_string());
            if let Some(v) = caps::get(&m.provider, &m.id).server_vad {
                parts.push(if v { "service ends each utterance".into() } else { "Jarvis ends each utterance".into() });
            }
        }
        _ => {}
    }
    if m.chat {
        parts.push(match &t.level {
            Some(l) => format!("reasoning {l}"),
            None => "no reasoning setting".to_string(),
        });
        if takes_fast(m) {
            parts.push(if t.fast { "Fast mode".into() } else { "standard tier".into() });
        }
        if m.provider == "openai" {
            parts.push(if t.ws { "persistent WebSocket".into() } else { "HTTP".into() });
        }
    }
    if cache_kind(m).is_some() && t.cache {
        parts.push("cached instructions".into());
    }
    parts.join(" · ")
}

/// Everything the Models page shows on a model's card.
pub fn card(m: &ModelInfo, s: &Settings) -> Value {
    let t = tune(m, s);
    let p = s.model_prefs.get(&pref_key(&m.provider, &m.id)).cloned().unwrap_or_default();
    let c = caps::get(&m.provider, &m.id);
    let lat = caps::latency(&m.provider, &m.id);
    json!({
        "kind": kind(m),
        "sees": m.actor_ok() || m.realtime || m.live,
        "hears": m.realtime || m.live || m.stt,
        "levels": levels(m),
        "level": t.level,
        "fast_ok": takes_fast(m),
        "fast": t.fast,
        "ws_ok": takes_ws(m),
        "ws": t.ws,
        "cache_kind": cache_kind(m),
        // Only where Jarvis sends something for the cache can the owner turn it off.
        "cache_ctl": matches!(cache_kind(m), Some("prompt cache key") | Some("cache breakpoint")),
        "cache": t.cache,
        "custom": p != Default::default(),
        "learned": c.refused,
        "latency_ms": lat.map(|l| l.0),
        "latency_n": lat.map(|l| l.1),
        "audio_min": super::live_price_per_min(&m.id).or_else(|| super::stt_price_per_min(&m.id)),
        "summary": summary(m, s),
    })
}
