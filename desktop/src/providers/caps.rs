//! What Jarvis has learned about each model it called, so every request fits the model without
//! a refused first try: the lowest reasoning level it accepts, whether it takes Fast mode and
//! the optional request fields, whether it works over the WebSocket, and (for speech models)
//! whether it detects the end of speech itself. A refusal is learned once and remembered in
//! `%LOCALAPPDATA%\Jarvis\model_caps.json`; a new key for that provider starts over.
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::OnceLock;

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Caps {
    /// "none", "low", or "off" (the model takes no reasoning setting at all).
    pub effort: Option<String>,
    /// Takes Fast mode (OpenAI service_tier "priority").
    pub fast: Option<bool>,
    /// Takes the optional fields (usage in the stream, reasoning, thinking settings).
    pub extras: Option<bool>,
    /// Works over the Responses WebSocket.
    pub ws: Option<bool>,
    /// Speech-to-text: the service detects the end of speech (false: Jarvis does it).
    pub server_vad: Option<bool>,
}

fn store() -> &'static Mutex<BTreeMap<String, Caps>> {
    static S: OnceLock<Mutex<BTreeMap<String, Caps>>> = OnceLock::new();
    S.get_or_init(|| {
        let m = std::fs::read_to_string(path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        Mutex::new(m)
    })
}

fn path() -> std::path::PathBuf {
    crate::util::data_dir().join("model_caps.json")
}

fn key(provider: &str, model: &str) -> String {
    format!("{provider}/{model}")
}

pub fn get(provider: &str, model: &str) -> Caps {
    store().lock().get(&key(provider, model)).cloned().unwrap_or_default()
}

/// Records something learned about a model (only when it changes anything).
pub fn learn(provider: &str, model: &str, f: impl FnOnce(&mut Caps)) {
    let mut s = store().lock();
    let e = s.entry(key(provider, model)).or_default();
    let before = e.clone();
    f(e);
    if *e != before {
        crate::util::info("models", format!("learned about {provider}/{model}: {:?}", e));
        if let Ok(t) = serde_json::to_string_pretty(&*s) {
            let _ = std::fs::write(path(), t);
        }
    }
}

/// Forgets a provider's models (its key changed: the new account may differ).
pub fn forget_provider(provider: &str) {
    let mut s = store().lock();
    let before = s.len();
    s.retain(|k, _| !k.starts_with(&format!("{provider}/")));
    if s.len() != before {
        if let Ok(t) = serde_json::to_string_pretty(&*s) {
            let _ = std::fs::write(path(), t);
        }
    }
}

/// One line for the Models page: how Jarvis calls this model.
pub fn describe(provider: &str, model: &str, reasoning_family: bool) -> String {
    let c = get(provider, model);
    let mut parts = Vec::new();
    if reasoning_family {
        parts.push(match c.effort.as_deref() {
            Some("off") => "no reasoning setting".to_string(),
            Some(e) => format!("reasoning {e}"),
            None => "reasoning none".to_string(),
        });
    }
    if provider == "openai" {
        parts.push(match c.fast {
            Some(false) => "standard tier (no Fast mode)".to_string(),
            _ => "Fast mode when on".to_string(),
        });
        parts.push(if c.ws == Some(false) { "HTTP".to_string() } else { "persistent WebSocket".to_string() });
        parts.push("cached instructions".to_string());
    }
    if c.extras == Some(false) {
        parts.push("plain request (optional fields refused)".to_string());
    }
    if let Some(v) = c.server_vad {
        parts.push(if v { "service ends each utterance".into() } else { "Jarvis ends each utterance".into() });
    }
    parts.join(" · ")
}
