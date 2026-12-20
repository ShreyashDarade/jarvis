//! Settings and provider keys, stored in `%LOCALAPPDATA%\Jarvis`.
//!
//! RULE (one-time permissions): every permission Jarvis needs is decided exactly once, on the
//! first-run setup screen, and recorded here as `setup` plus `policy`. After that Jarvis never asks
//! again: no approval prompt for any command, task, window or cost. Whatever the policy disallows is
//! skipped and logged. Running setup again (Safety > Run setup again) is the only way to change it.
//! Hard denials (destructive commands, password managers, shells, UAC) are safety rules, not
//! permissions, and always apply.
use crate::util::data_dir;
use crate::win::dpapi;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Acts within the policy chosen at setup.
    Auto,
    /// Never acts: answers, points and draws.
    Guide,
    /// Plans and reports; posts nothing.
    DryRun,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum Speed {
    Deliberate,
    Balanced,
    Fast,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct RoleChoice {
    pub provider: String,
    pub model: String,
}

/// The owner's choices for one model, set on its card in Models. Unset fields follow the model's
/// profile (its fastest reasoning level, Fast mode and the persistent connection when it takes
/// them, cached instructions on).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct ModelPref {
    /// Reasoning ("thinking") level; must be one the model takes.
    pub reasoning: Option<String>,
    pub fast: Option<bool>,
    /// OpenAI: the persistent WebSocket (true) or plain HTTP (false).
    pub ws: Option<bool>,
    /// Keep the fixed instructions in the provider's prompt cache.
    pub cache: Option<bool>,
}

/// What Jarvis may do, chosen once at setup.
#[derive(Serialize, Deserialize, Clone, Copy, Debug)]
#[serde(default)]
pub struct Policy {
    /// Send, delete, pay, install, close windows and tabs.
    pub allow_consequential: bool,
    /// Run PowerShell commands the model writes.
    pub allow_commands: bool,
    /// Send screenshots of windows whose titles look like they hold secrets.
    pub send_sensitive_windows: bool,
}

impl Default for Policy {
    fn default() -> Self {
        Self { allow_consequential: true, allow_commands: false, send_sensitive_windows: false }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SetupGrant {
    pub granted_at: u64,
    pub user: String,
    pub scopes: Vec<String>,
    pub version: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Settings {
    pub setup: Option<SetupGrant>,
    pub mode: Mode,
    pub policy: Policy,
    pub speed: Speed,
    pub actor: Option<RoleChoice>,
    pub fallback: Option<RoleChoice>,
    pub stt: Option<RoleChoice>,
    pub tts: Option<RoleChoice>,
    /// A small cheap model that double-checks "done" and rates risky steps.
    pub router: Option<RoleChoice>,
    /// After a multi-step task says done, the checker looks at the screen to confirm it.
    pub verify_done: bool,
    /// Before a step that sends, deletes, pays or runs a command, the checker rates its risk;
    /// a step it rates as clearly beyond the owner's request is skipped.
    pub risk_check: bool,
    pub speak_replies: bool,
    pub max_turns: u32,
    pub max_seconds: u32,
    pub show_jarvis_to_model: bool,
    pub cost_warn_usd: f64,
    pub cost_cap_usd: f64,
    pub custom_instructions: String,
    pub notes: Vec<String>,
    /// Notes kept per program ("excel.exe"), shown only while working in that program.
    pub app_notes: BTreeMap<String, Vec<String>>,
    pub image_edge: u32,
    /// OpenAI Fast mode for the acting model: a faster first reply at twice the token price.
    pub fast_mode: bool,
    /// Where to check for a newer Jarvis: a GitHub releases API address or a JSON manifest
    /// ({"version", "url", "sha256"}). Empty: the project's GitHub releases.
    pub update_url: String,
    /// OpenAI calls go over one persistent WebSocket (about half the time to the first word).
    pub ws_mode: bool,
    /// Live voice ends an utterance after 300 ms of silence instead of 450 ms (measured: final
    /// words 0.24 s after you stop instead of 0.41 s; a long pause may split a sentence).
    pub quick_endpoint: bool,
    /// Live session (beta): one realtime connection per task; the screen streams in as it
    /// changes and actions stream out, instead of one request per step.
    pub live_session: bool,
    /// Every display in one picture instead of the working one.
    pub all_displays: bool,
    /// Use only models and voices that run on this PC: no screenshots, audio or text leave it.
    pub local_only: bool,
    /// When set, file commands change files only inside this folder (reading stays possible anywhere).
    pub workspace: String,
    /// Per-model choices, keyed "provider/model".
    pub model_prefs: BTreeMap<String, ModelPref>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            setup: None,
            mode: Mode::Auto,
            policy: Policy::default(),
            speed: Speed::Balanced,
            actor: None,
            fallback: None,
            stt: None,
            tts: None,
            router: None,
            verify_done: true,
            risk_check: true,
            speak_replies: false,
            max_turns: 12,
            max_seconds: 240,
            show_jarvis_to_model: false,
            cost_warn_usd: 0.50,
            cost_cap_usd: 2.00,
            custom_instructions: String::new(),
            notes: Vec::new(),
            app_notes: BTreeMap::new(),
            image_edge: 1280,
            fast_mode: true,
            workspace: String::new(),
            all_displays: false,
            live_session: false,
            ws_mode: true,
            quick_endpoint: false,
            update_url: String::new(),
            local_only: false,
            model_prefs: BTreeMap::new(),
        }
    }
}

pub const MAX_NOTES: usize = 30;
pub const MAX_NOTE_CHARS: usize = 240;

impl Settings {
    /// The workspace folder, when one is set.
    pub fn workspace_path(&self) -> Option<std::path::PathBuf> {
        let w = self.workspace.trim();
        (!w.is_empty()).then(|| crate::win::control::resolve(w))
    }
    pub fn load() -> Self {
        let path = data_dir().join("settings.json");
        match std::fs::read_to_string(&path) {
            Ok(s) => serde_json::from_str(&s).unwrap_or_else(|e| {
                crate::util::error("settings", format!("settings unreadable, using defaults: {e}"));
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }
    pub fn save(&self) {
        let path = data_dir().join("settings.json");
        let tmp = data_dir().join("settings.json.tmp");
        if let Ok(s) = serde_json::to_string_pretty(self) {
            if std::fs::write(&tmp, s).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
    }
}

/// Where a key came from. Environment keys are used but never written to disk.
#[derive(Serialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum KeySource {
    Saved,
    Environment,
}

#[derive(Clone, Debug)]
pub struct Key {
    pub value: String,
    pub source: KeySource,
}

#[derive(Default)]
pub struct Keys {
    pub map: BTreeMap<String, Key>,
}

impl Keys {
    /// Saved keys (DPAPI, this Windows user only) override environment variables.
    pub fn load() -> Self {
        let mut map = BTreeMap::new();
        for spec in crate::providers::SPECS {
            for var in spec.env {
                if let Ok(v) = std::env::var(var) {
                    let v = v.trim().to_string();
                    if !v.is_empty() {
                        map.insert(spec.id.to_string(), Key { value: v, source: KeySource::Environment });
                        break;
                    }
                }
            }
        }
        if let Ok(blob) = std::fs::read(data_dir().join("keys.bin")) {
            match dpapi::unprotect(&blob).and_then(|b| Ok(serde_json::from_slice::<BTreeMap<String, String>>(&b)?)) {
                Ok(saved) => {
                    for (k, v) in saved {
                        map.insert(k, Key { value: v, source: KeySource::Saved });
                    }
                }
                Err(e) => crate::util::error("keys", format!("saved keys unreadable: {e}")),
            }
        }
        Self { map }
    }
    pub fn persist(&self) {
        let saved: BTreeMap<&String, &String> =
            self.map.iter().filter(|(_, k)| k.source == KeySource::Saved).map(|(p, k)| (p, &k.value)).collect();
        match serde_json::to_vec(&saved).map_err(anyhow::Error::from).and_then(|b| dpapi::protect(&b)) {
            Ok(blob) => {
                let _ = std::fs::write(data_dir().join("keys.bin"), blob);
            }
            Err(e) => crate::util::error("keys", format!("could not save keys: {e}")),
        }
    }
    pub fn get(&self, provider: &str) -> Option<String> {
        self.map.get(provider).map(|k| k.value.clone())
    }
}
