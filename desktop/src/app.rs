//! The application core: settings, keys, the model catalog, the running task and cost.
//! The HTTP server and the agent both work through this.
use crate::agent::runner::{self, RunShared, Task};
use crate::bus::Bus;
use crate::providers::{self, ModelInfo, ProviderState, Spec};
use crate::settings::{Key, KeySource, Keys, Mode, Policy, RoleChoice, SetupGrant, Settings};
use crate::util::{audit, log, now_ms};
use crate::win::{apps::StartApp, hooks, overlay::Overlay, sys, uia::Uia};
use parking_lot::{Mutex, RwLock};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::Arc;
use tao::event_loop::EventLoopProxy;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");



#[derive(Debug, Clone, Copy)]
pub enum UiCmd {
    Compact,
    Expand,
    Hide,
    Show,
    Toggle,
    /// Show the window and bring it to the front (a second launch of Jarvis.exe).
    Focus,
    Drag,
    MoveAside,
    Quit,
    CaptureVisible(bool),
    /// The bar's height in pill view: it grows a live-steps row while a task runs.
    PillHeight(u32),
}

#[derive(Default, Clone, serde::Serialize)]
pub struct Cost {
    pub session_usd: f64,
    pub calls: u64,
    pub input: u64,
    pub cached: u64,
    pub output: u64,
    pub audio_s: f64,
    pub warned: bool,
}

pub struct Current {
    pub id: String,
    pub shared: Arc<RunShared>,
}

pub struct App {
    pub port: u16,
    pub token: String,
    pub settings: RwLock<Settings>,
    pub keys: RwLock<Keys>,
    pub catalog: RwLock<BTreeMap<String, ProviderState>>,
    pub bus: Bus,
    pub http: reqwest::Client,
    pub uia: Uia,
    pub overlay: Overlay,
    pub apps: RwLock<Vec<StartApp>>,
    pub proxy: Mutex<EventLoopProxy<UiCmd>>,
    pub current: Mutex<Option<Current>>,
    pub cost: Mutex<Cost>,
    pub last_external: AtomicIsize,
    /// Providers whose current key passed (or failed) a real call check.
    pub probed: Mutex<std::collections::HashSet<String>>,
    /// When Jarvis last talked to the acting model's provider (ms since the epoch).
    pub net_at: std::sync::atomic::AtomicU64,
    /// Tasks waiting for the running one to finish ("then ...", or queued from the window).
    pub queue: Mutex<std::collections::VecDeque<String>>,
    /// The persistent OpenAI connection for the acting model.
    pub ws_pool: Arc<crate::providers::ws::Pool>,
    /// The live hub for the chosen live model: one open session with the screen and the
    /// microphone streaming in and actions streaming out.
    pub hub: Mutex<Option<providers::front::Hub>>,
    /// What the running task was asked to do, as the to-do list shows it.
    pub current_text: Mutex<Option<String>>,
    /// A spoken fragment waiting for the rest of its sentence ("Then, open" ... "Paint."), and its number.
    pending_words: Mutex<Option<(String, u64)>>,
    pending_seq: std::sync::atomic::AtomicU64,
    /// The owner is speaking now (the hub's local level), and when they last stopped (ms since the
    /// epoch). A spoken task does not end while the owner is still talking.
    pub speaking: std::sync::atomic::AtomicBool,
    pub spoke_at: std::sync::atomic::AtomicU64,
}

/// Speech to text for any audio Jarvis hears (the microphone upload, the computer's sound):
/// the chosen speech model, or the recogniser built into Windows when there is none or
/// local-only is on. Returns the words and how they were heard.
pub async fn transcribe_any(app: &Arc<App>, wav: Vec<u8>) -> Result<(String, String), String> {
    let (choice, local_only) = { let s = app.settings.read(); (s.stt.clone(), s.local_only) };
    if !local_only {
        if let Some(r) = app.resolve(&choice) {
            if let Some(key) = r.key.clone() {
                let secs = (wav.len() as f64 - 44.0) / 32000.0;
                let text = providers::voice::transcribe(&app.http, r.spec, &key, &r.model.id, wav, |_| {}).await.map_err(|e| e.to_string())?;
                let mut c = app.cost.lock();
                c.audio_s += secs;
                if let Some(p) = providers::stt_price_per_min(&r.model.id) {
                    c.session_usd += p * secs / 60.0;
                }
                return Ok((text, r.model.id.clone()));
            }
        }
    }
    local_stt(wav).await
}

/// The Windows speech recogniser, on this PC (no network).
pub async fn local_stt(wav: Vec<u8>) -> Result<(String, String), String> {
    tokio::task::spawn_blocking(move || crate::win::speech::to_16k_mono(&wav).and_then(|w| crate::win::speech::recognize_wav(&w)))
        .await
        .map_err(|e| e.to_string())?
        .map(|t| (t, "Windows speech recognition on this PC".to_string()))
        .map_err(|e| e.to_string())
}

/// A resolved model: its provider spec, its catalog entry and the key to call it with.
#[derive(Clone)]
pub struct Resolved {
    pub spec: &'static Spec,
    pub model: ModelInfo,
    pub key: Option<String>,
}

impl App {
    pub fn new(port: u16, token: String, proxy: EventLoopProxy<UiCmd>) -> Arc<App> {
        let http = reqwest::Client::builder()
            .user_agent(concat!("Jarvis/", env!("CARGO_PKG_VERSION")))
            .pool_idle_timeout(std::time::Duration::from_secs(90))
            .tcp_keepalive(std::time::Duration::from_secs(30))
            .build()
            .expect("http client");
        Arc::new(App {
            port,
            token,
            settings: RwLock::new(Settings::load()),
            keys: RwLock::new(Keys::load()),
            catalog: RwLock::new(BTreeMap::new()),
            bus: Bus::new(),
            http,
            uia: Uia::start(),
            overlay: Overlay::start(),
            apps: RwLock::new(Vec::new()),
            proxy: Mutex::new(proxy),
            current: Mutex::new(None),
            cost: Mutex::new(Cost::default()),
            last_external: AtomicIsize::new(0),
            probed: Mutex::new(Default::default()),
            net_at: std::sync::atomic::AtomicU64::new(0),
            queue: Mutex::new(Default::default()),
            ws_pool: Arc::new(Default::default()),
            hub: Mutex::new(None),
            current_text: Mutex::new(None),
            pending_words: Mutex::new(None),
            pending_seq: std::sync::atomic::AtomicU64::new(0),
            speaking: std::sync::atomic::AtomicBool::new(false),
            spoke_at: std::sync::atomic::AtomicU64::new(0),
        })
    }

    /// The live hub for the chosen live model, started when first needed. None when no live
    /// model is chosen or reachable (no OpenAI key, Only this PC).
    pub fn hub(self: &Arc<Self>) -> Option<tokio::sync::mpsc::Sender<providers::front::Cmd>> {
        let (kind, front) = self.voice_front()?;
        let mut h = self.hub.lock();
        if let Some(hub) = h.as_ref() {
            if hub.model == front.model.id && !hub.tx.is_closed() {
                return Some(hub.tx.clone());
            }
        }
        let hub = providers::front::spawn(self.clone(), kind, front);
        let tx = hub.tx.clone();
        *h = Some(hub);
        Some(tx)
    }

    /// Ends the hub (its session's instructions follow settings that changed). The next request
    /// starts a new one.
    pub fn reset_hub(&self) {
        *self.hub.lock() = None;
    }

    /// A typed request takes the live session. None when there is no live model or its session
    /// cannot be reached; the step loop runs then.
    pub async fn attach_live(self: &Arc<Self>) -> Option<providers::front::Link> {
        let hub = self.hub()?;
        let (tx, rx) = tokio::sync::oneshot::channel();
        hub.send(providers::front::Cmd::Attach(tx)).await.ok()?;
        match tokio::time::timeout(std::time::Duration::from_secs(12), rx).await {
            Ok(Ok(Ok(link))) => Some(link),
            Ok(Ok(Err(e))) => {
                crate::util::warn("live", format!("live session not available: {e}"));
                None
            }
            _ => None,
        }
    }

    /// The owner is about to speak or type: open the live session (or the acting model's
    /// connection) now, so the request skips connection set-up.
    pub fn warm(self: &Arc<Self>) {
        use std::sync::atomic::Ordering;
        if let Some(h) = self.hub() {
            let _ = h.try_send(providers::front::Cmd::Warm);
            return;
        }
        let now = now_ms();
        if now.saturating_sub(self.net_at.load(Ordering::Relaxed)) < 45_000 {
            return;
        }
        let Some(a) = self.resolve(&self.settings.read().actor) else { return };
        if a.spec.local {
            return;
        }
        if a.spec.id == "openai" && self.settings.read().ws_mode {
            if let Some(k) = a.key.clone() {
                self.ws_pool.refill(k);
            }
            return;
        }
        self.net_at.store(now, Ordering::Relaxed);
        let (http, url) = (self.http.clone(), providers::base_url(a.spec));
        tokio::spawn(async move {
            let t = std::time::Instant::now();
            let r = http.head(&url).timeout(std::time::Duration::from_secs(5)).send().await;
            crate::util::debug("warm", format!("{url}: {} in {} ms", r.map(|r| r.status().as_u16().to_string()).unwrap_or_else(|e| e.to_string()), t.elapsed().as_millis()));
        });
    }

    pub fn ui(&self, c: UiCmd) {
        let _ = self.proxy.lock().send_event(c);
    }

    /// Background work that runs for the life of the app.
    pub fn spawn_background(self: &Arc<Self>) {
        // Start Menu apps (PowerShell takes a second or two; nothing waits for it).
        let me = self.clone();
        tokio::task::spawn_blocking(move || {
            let apps = crate::win::apps::load();
            crate::util::info("apps", format!("{} Start Menu apps indexed", apps.len()));
            *me.apps.write() = apps;
        });
        // The last window the owner used that is not Jarvis: the default target of a task.
        let me = self.clone();
        tokio::spawn(async move {
            loop {
                if let Some(w) = sys::foreground() {
                    let ui = hooks::UI_HWND.load(Ordering::Relaxed);
                    if w.hwnd != ui && !w.process.is_empty() && w.process != "jarvis.exe" && w.process != "msedgewebview2.exe" && !w.title.is_empty() {
                        me.last_external.store(w.hwnd, Ordering::Relaxed);
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
        });
        // Hook events: takeover, Escape twice, summon, kill.
        let (tx, rx) = std::sync::mpsc::channel();
        hooks::start(tx);
        let me = self.clone();
        std::thread::spawn(move || {
            for e in rx {
                match e {
                    hooks::HookEvent::Kill => {
                        audit(json!({ "kind": "kill", "reason": "Ctrl+Alt+K" }));
                        log("kill switch pressed");
                        if let Some(c) = me.current.lock().as_ref() {
                            c.shared.stop("kill switch");
                        }
                        me.ui(UiCmd::Quit);
                        std::thread::sleep(std::time::Duration::from_millis(400));
                        std::process::exit(2);
                    }
                    hooks::HookEvent::Summon => {
                        crate::util::debug("hooks", "Ctrl+Shift+Space: toggle window");
                        me.ui(UiCmd::Toggle)
                    }
                    hooks::HookEvent::StopKey => {
                        crate::util::info("hooks", "Ctrl+Alt+X: stop the task");
                        let stopped = me.stop_task("Ctrl+Alt+X");
                        me.overlay.send(crate::win::overlay::Ov::Clear);
                        me.bus.emit("notice", json!({ "text": if stopped { "Ctrl+Alt+X: stopped. Jarvis stays open." } else { "Nothing is running." } }));
                    }
                    hooks::HookEvent::EscTwice => {
                        crate::util::info("hooks", "Escape pressed twice");
                        if let Some(c) = me.current.lock().as_ref() {
                            c.shared.stop("Escape pressed twice");
                        }
                        me.overlay.send(crate::win::overlay::Ov::Clear);
                        me.bus.emit("notice", json!({ "text": "Escape twice: stopped." }));
                    }
                    hooks::HookEvent::Interrupt(why) => {
                        // Every mouse move during a takeover is an event: log the first, then at
                        // most one line every 2 s with how many more came.
                        static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                        static MORE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                        let now = now_ms();
                        if now.saturating_sub(LAST.load(Ordering::Relaxed)) >= 2000 {
                            LAST.store(now, Ordering::Relaxed);
                            let more = MORE.swap(0, Ordering::Relaxed);
                            crate::util::warn("takeover", format!("owner input ({why}) while a task ran: turn cancelled, held input released{}",
                                if more > 0 { format!(" ({more} more input events in the last 2 s)") } else { String::new() }));
                        } else {
                            MORE.fetch_add(1, Ordering::Relaxed);
                        }
                        me.bus.emit("takeover", json!({ "by": why }))
                    }
                }
            }
        });
        let me = self.clone();
        tokio::spawn(async move { me.refresh_all().await });
    }

    // ---------- providers and models ----------

    fn provider_base_state(&self, s: &Spec) -> ProviderState {
        let keys = self.keys.read();
        let k = keys.map.get(s.id);
        ProviderState {
            id: s.id.into(),
            name: s.name.into(),
            local: s.local,
            key_url: s.key_url.into(),
            configured: k.is_some() || s.local,
            key_source: k.map(|k| k.source),
            key_hint: k.map(|k| format!("…{}", k.value.chars().rev().take(4).collect::<String>().chars().rev().collect::<String>())),
            ..Default::default()
        }
    }

    pub async fn refresh_one(self: &Arc<Self>, id: &str) -> ProviderState {
        let Some(spec) = providers::spec(id) else { return ProviderState::default() };
        let mut st = self.provider_base_state(spec);
        // A refusal found during a task holds until the key changes (set_key and delete_key clear it).
        st.blocked = self.catalog.read().get(id).and_then(|p| p.blocked.clone());
        let key = self.keys.read().get(id);
        if key.is_some() || spec.local {
            let t = std::time::Instant::now();
            match providers::discover(&self.http, spec, key.as_deref()).await {
                Ok(models) => {
                    st.ok = true;
                    st.models = models;
                }
                Err(e) => {
                    let e = e.to_string();
                    st.error = Some(if spec.local && (e.contains("not reachable") || e.contains("timed out")) { "not running on this PC".into() } else { e });
                }
            }
            st.latency_ms = t.elapsed().as_millis() as u64;
            st.checked_ms = now_ms();
            match &st.error {
                None => crate::util::info("providers", format!(
                    "{}: {} models ({} see the screen, {} speech-to-text, {} text-to-speech) in {} ms",
                    id, st.models.len(), st.models.iter().filter(|m| m.actor_ok()).count(),
                    st.models.iter().filter(|m| m.stt).count(), st.models.iter().filter(|m| m.tts).count(), st.latency_ms)),
                Some(e) => crate::util::warn("providers", format!("{id}: {e} ({} ms)", st.latency_ms)),
            }
        }
        self.catalog.write().insert(id.to_string(), st.clone());
        st
    }

    pub async fn refresh_all(self: &Arc<Self>) {
        let futs = providers::SPECS.iter().map(|s| {
            let me = self.clone();
            async move { me.refresh_one(s.id).await }
        });
        futures_util::future::join_all(futs).await;
        self.ensure_defaults();
        let n: usize = self.catalog.read().values().map(|p| p.models.len()).sum();
        crate::util::info("providers", format!("catalog refreshed: {n} models across all providers"));
        self.bus.emit("models", self.catalog_json());
        self.bus.emit("state", self.state_json());
        self.check_roles().await;
    }

    fn all_models(&self) -> Vec<ModelInfo> {
        self.catalog.read().values().filter(|p| p.ok && p.blocked.is_none()).flat_map(|p| p.models.iter().cloned()).collect()
    }

    /// Makes one tiny real call to the provider behind each model role that has not been checked
    /// since its key was set. A provider that refuses (no credit, revoked key) is marked blocked,
    /// the factory picks again, and the new pick is checked in turn.
    pub async fn check_roles(self: &Arc<Self>) {
        for _ in 0..providers::SPECS.len() {
            let s = self.settings.read().clone();
            let mut pending: Vec<Resolved> = [&s.actor, &s.fallback, &s.router]
                .into_iter()
                .filter_map(|c| self.resolve(c))
                .filter(|r| !r.spec.local && !self.probed.lock().contains(r.spec.id))
                .collect();
            // One call per provider: the account is what is being checked, not each model.
            pending.dedup_by(|a, b| a.spec.id == b.spec.id);
            if pending.is_empty() {
                return;
            }
            let mut blocked_any = false;
            for r in pending {
                self.probed.lock().insert(r.spec.id.to_string());
                let t = std::time::Instant::now();
                match providers::chat::probe(&self.http, r.spec, r.key.clone(), &r.model).await {
                    Ok(()) => crate::util::info("providers", format!("{}: call check passed with {} in {} ms", r.spec.id, r.model.id, t.elapsed().as_millis())),
                    Err(e) if providers::chat::is_account_error(&e.to_string()) => {
                        self.mark_blocked(r.spec.id, &crate::util::clip(&e.to_string(), 160));
                        blocked_any = true;
                    }
                    // A request-shape or network problem says nothing about the account: keep it.
                    Err(e) => crate::util::warn("providers", format!("{}: call check inconclusive with {}: {e}", r.spec.id, r.model.id)),
                }
            }
            if !blocked_any {
                return;
            }
        }
    }

    /// A provider lists models but refuses calls: take it out of every role until keys change.
    pub fn mark_blocked(&self, provider: &str, reason: &str) {
        if let Some(p) = self.catalog.write().get_mut(provider) {
            p.blocked = Some(reason.to_string());
        }
        crate::util::warn("providers", format!("{provider} refuses calls ({reason}); removed from roles until its key changes"));
        self.ensure_defaults();
        self.bus.emit("models", self.catalog_json());
        self.bus.emit("state", self.state_json());
    }

    fn exists(&self, c: &Option<RoleChoice>, pred: impl Fn(&ModelInfo) -> bool) -> bool {
        let Some(c) = c else { return false };
        self.catalog.read().get(&c.provider).is_some_and(|p| p.ok && p.blocked.is_none() && p.models.iter().any(|m| m.id == c.model && pred(m)))
    }

    /// Fills empty or vanished role choices with the factory's defaults.
    pub fn ensure_defaults(&self) {
        let all = self.all_models();
        let refs: Vec<&ModelInfo> = all.iter().collect();
        let mut s = self.settings.write();
        let mut changed = false;
        let choice = |m: &ModelInfo| Some(RoleChoice { provider: m.provider.clone(), model: m.id.clone() });
        if !self.exists(&s.actor, |m| m.actor_ok()) {
            let d = providers::default_actor(&refs, None).and_then(choice);
            changed |= d != s.actor;
            s.actor = d;
        }
        let actor_id = s.actor.as_ref().map(|a| a.model.clone());
        if !self.exists(&s.fallback, |m| m.actor_ok()) || s.fallback.as_ref().map(|f| &f.model) == actor_id.as_ref() {
            let d = providers::default_fallback(&refs, actor_id.as_deref()).and_then(choice);
            changed |= d != s.fallback;
            s.fallback = d;
        }
        // The live model hears and watches; a transcription model only where no live model exists.
        let has_live = refs.iter().any(|m| m.realtime || m.live);
        if !self.exists(&s.stt, |m| m.realtime || m.live || (m.stt && !has_live)) {
            let d = providers::default_live(&refs).or_else(|| providers::default_stt(&refs)).and_then(choice);
            changed |= d != s.stt;
            s.stt = d;
        }
        if !self.exists(&s.router, |m| m.actor_ok()) {
            let d = providers::default_router(&refs).and_then(choice);
            changed |= d != s.router;
            s.router = d;
        }
        if !self.exists(&s.tts, |m| m.tts) {
            let d = providers::default_tts(&refs).and_then(choice);
            changed |= d != s.tts;
            s.tts = d;
        }
        if changed {
            s.save();
            let f = |c: &Option<RoleChoice>| c.as_ref().map(|c| format!("{}/{}", c.provider, c.model)).unwrap_or_else(|| "none".into());
            crate::util::info("roles", format!("actor {} · fallback {} · checker {} · voice in {} · voice out {}", f(&s.actor), f(&s.fallback), f(&s.router), f(&s.stt), f(&s.tts)));
        }
    }

    /// How the microphone is wired, from the model on the "Hears you" card.
    pub fn voice_front(&self) -> Option<(providers::front::Kind, Resolved)> {
        let r = self.resolve(&self.settings.read().stt)?;
        r.key.as_ref()?;
        if r.model.realtime {
            Some((providers::front::Kind::Realtime, r))
        } else if r.model.live {
            Some((providers::front::Kind::Live, r))
        } else {
            None
        }
    }

    pub fn resolve(&self, c: &Option<RoleChoice>) -> Option<Resolved> {
        let c = c.as_ref()?;
        let spec = providers::spec(&c.provider)?;
        // Local only: nothing leaves this PC, so cloud providers fill no role.
        if !spec.local && self.settings.read().local_only {
            return None;
        }
        let model = self.catalog.read().get(&c.provider)?.models.iter().find(|m| m.id == c.model)?.clone();
        Some(Resolved { spec, model, key: self.keys.read().get(&c.provider) })
    }

    /// Every provider with its models; each model carries its card (what it can do, how Jarvis
    /// calls it, what the owner chose).
    pub fn catalog_json(&self) -> Value {
        let cat = self.catalog.read();
        let settings = self.settings.read().clone();
        let list: Vec<Value> = providers::SPECS
            .iter()
            .map(|s| match cat.get(s.id) {
                Some(p) => {
                    let mut v = serde_json::to_value(p).unwrap_or(Value::Null);
                    if let Some(ms) = v.get_mut("models").and_then(Value::as_array_mut) {
                        for (mv, m) in ms.iter_mut().zip(p.models.iter()) {
                            mv["profile"] = providers::profile::card(m, &settings);
                        }
                    }
                    v
                }
                None => serde_json::to_value(self.provider_base_state(s)).unwrap(),
            })
            .collect();
        json!(list)
    }

    pub async fn set_key(self: &Arc<Self>, provider: &str, key: &str) -> Result<ProviderState, String> {
        let spec = providers::spec(provider).ok_or("unknown provider")?;
        let key = key.trim();
        if key.len() < 8 || key.contains(char::is_whitespace) {
            return Err("that does not look like an API key".into());
        }
        // Check the key before keeping it: the provider must list models for it. That list is
        // the catalog entry too, so the provider is asked once.
        let t = std::time::Instant::now();
        let models = providers::discover(&self.http, spec, Some(key)).await.map_err(|e| format!("{} did not accept the key: {e}", spec.name))?;
        let latency = t.elapsed().as_millis() as u64;
        {
            let mut keys = self.keys.write();
            keys.map.insert(provider.to_string(), Key { value: key.to_string(), source: KeySource::Saved });
            keys.persist();
        }
        if let Some(p) = self.catalog.write().get_mut(provider) {
            p.blocked = None;
        }
        self.probed.lock().remove(provider);
        crate::providers::caps::forget_provider(provider);
        audit(json!({ "kind": "key_saved", "provider": provider, "models": models.len() }));
        crate::util::info("keys", format!("{provider}: key saved (DPAPI), {} models listed", models.len()));
        let mut st = self.provider_base_state(spec);
        st.ok = true;
        st.models = models;
        st.latency_ms = latency;
        st.checked_ms = now_ms();
        self.catalog.write().insert(provider.to_string(), st.clone());
        self.ensure_defaults();
        self.bus.emit("models", self.catalog_json());
        self.bus.emit("state", self.state_json());
        let me = self.clone();
        tokio::spawn(async move { me.check_roles().await });
        Ok(st)
    }

    pub async fn delete_key(self: &Arc<Self>, provider: &str) {
        {
            let mut keys = self.keys.write();
            if keys.map.get(provider).is_some_and(|k| k.source == KeySource::Saved) {
                keys.map.remove(provider);
                keys.persist();
            }
        }
        *self.keys.write() = Keys::load();
        if let Some(p) = self.catalog.write().get_mut(provider) {
            p.blocked = None;
        }
        self.probed.lock().remove(provider);
        audit(json!({ "kind": "key_removed", "provider": provider }));
        crate::util::info("keys", format!("{provider}: saved key removed"));
        self.refresh_one(provider).await;
        self.ensure_defaults();
        self.bus.emit("models", self.catalog_json());
        self.bus.emit("state", self.state_json());
        self.check_roles().await;
    }

    // ---------- state ----------

    pub fn state_json(&self) -> Value {
        let s = self.settings.read().clone();
        let running = self.current.lock().as_ref().map(|c| c.id.clone());
        let label = |c: &Option<RoleChoice>| -> Value {
            self.resolve(c).map(|r| {
                json!({ "provider": r.spec.id, "provider_name": r.spec.name, "model": r.model.id, "label": r.model.label, "price": r.model.price,
                    "kind": crate::providers::profile::kind(&r.model), "adapt": crate::providers::profile::summary(&r.model, &s) })
            }).unwrap_or(Value::Null)
        };
        json!({
            "version": VERSION,
            "user": std::env::var("USERNAME").unwrap_or_default(),
            "setup": s.setup,
            "settings": {
                "mode": s.mode, "policy": s.policy, "speed": s.speed,
                "max_turns": s.max_turns, "max_seconds": s.max_seconds, "show_jarvis_to_model": s.show_jarvis_to_model,
                "cost_warn_usd": s.cost_warn_usd, "cost_cap_usd": s.cost_cap_usd, "custom_instructions": s.custom_instructions,
                "speak_replies": s.speak_replies, "image_edge": s.image_edge, "fast_mode": s.fast_mode, "workspace": s.workspace, "all_displays": s.all_displays, "ws_mode": s.ws_mode, "quick_endpoint": s.quick_endpoint, "local_only": s.local_only, "update_url": s.update_url, "verify_done": s.verify_done, "risk_check": s.risk_check,
            },
            "notes": s.notes,
            "roles": { "actor": s.actor, "fallback": s.fallback, "router": s.router, "stt": s.stt, "tts": s.tts },
            "role_labels": { "actor": label(&s.actor), "fallback": label(&s.fallback), "router": label(&s.router), "stt": label(&s.stt), "tts": label(&s.tts) },
            "hooks_ok": hooks::HOOKS_OK.load(Ordering::Relaxed),
            "live_voice": s.stt.as_ref().is_some_and(|c| crate::providers::live_stt::supports(&c.provider, &c.model)) || self.voice_front().is_some(),
            "voice_front": self.voice_front().map(|(k, r)| json!({ "kind": format!("{k:?}").to_lowercase(), "model": r.model.id,
                "acting": if k == crate::providers::front::Kind::Live { crate::providers::front::delegate(self).map(|d| d.model.id) } else { Some(r.model.id.clone()) } })),
            "running": running,
            "queue": self.queue.lock().iter().cloned().collect::<Vec<_>>(),
            "interrupted": if running.is_none() { crate::agent::memory::interrupted() } else { None },
            "history_count": crate::agent::memory::history_count(),
            "routines": crate::agent::memory::routines(),
            "tools": crate::agent::tools::list().iter().map(|t| json!({ "name": t.name, "lang": t.lang, "description": t.description })).collect::<Vec<_>>(),
            "app_notes": s.app_notes,
            "installed": crate::install::installed(),
            "startup": crate::win::tray::startup_enabled(),
            "local_stt": crate::win::speech::recognizer_available(),
            "windows_voices": crate::win::speech::voices(),
            "cost": *self.cost.lock(),
            "apps": self.apps.read().len(),
            "data_dir": crate::util::data_dir().display().to_string(),
        })
    }

    /// RULE: every permission is decided once, here, at first-run setup. Nothing asks again.
    pub fn grant_setup(&self, policy: Policy) {
        let mut s = self.settings.write();
        if s.setup.is_some() {
            return;
        }
        let mut scopes = vec!["see the screen".to_string(), "control mouse and keyboard".into(), "open apps, links and folders".into(), "read on-screen controls".into(), "use the microphone".into()];
        if policy.allow_consequential {
            scopes.push("send, delete, pay, install and close".into());
        }
        if policy.allow_commands {
            scopes.push("run PowerShell commands".into());
        }
        if policy.send_sensitive_windows {
            scopes.push("send windows that look like they hold secrets".into());
        }
        s.setup = Some(SetupGrant { granted_at: now_ms(), user: std::env::var("USERNAME").unwrap_or_default(), scopes, version: VERSION.into() });
        s.policy = policy;
        s.mode = Mode::Auto;
        s.save();
        crate::util::info("setup", format!("permissions granted once by {}: {:?}", s.setup.as_ref().map(|g| g.user.as_str()).unwrap_or(""), policy));
        audit(json!({ "kind": "permissions_granted", "user": s.setup.as_ref().map(|g| g.user.clone()), "policy": policy }));
        drop(s);
        self.bus.emit("state", self.state_json());
    }

    pub fn revoke_setup(&self) {
        let mut s = self.settings.write();
        s.setup = None;
        s.save();
        audit(json!({ "kind": "full_access_revoked" }));
        crate::util::warn("setup", "full access revoked");
        drop(s);
        if let Some(c) = self.current.lock().as_ref() {
            c.shared.stop("access revoked");
        }
        self.bus.emit("state", self.state_json());
    }

    // ---------- tasks ----------

    pub fn start_task(self: &Arc<Self>, text: String, mode: Option<Mode>, target: Option<String>) -> Result<Value, String> {
        let text = text.trim().to_string();
        if text.is_empty() {
            return Err("say or type what Jarvis should do".into());
        }
        if self.settings.read().setup.is_none() {
            return Err("finish the one-time setup first".into());
        }
        // "stop", "cancel", "never mind": typed or spoken, they stop the task instead of steering it.
        if crate::agent::instant::is_stop(&text) {
            let stopped = self.stop_task("stopped by the owner's words");
            self.bus.emit("notice", json!({ "text": if stopped { "Stopped." } else { "Nothing is running." } }));
            return Ok(json!({ "stopped": stopped }));
        }
        // A task is running: the words go through the to-do sorter, never lost.
        if self.current.lock().is_some() {
            self.instruction(text, "typed");
            return Ok(json!({ "sorted": true }));
        }
        let id = format!("r{}", now_ms() % 10_000_000);
        let mode = mode.unwrap_or(self.settings.read().mode);
        let shared = Arc::new(RunShared::default());
        *self.current.lock() = Some(Current { id: id.clone(), shared: shared.clone() });
        *self.current_text.lock() = Some(text.clone());
        let task = Task { id: id.clone(), text, mode, target, voice: None };
        self.spawn_task(task, shared);
        self.queue_changed();
        Ok(json!({ "run": id }))
    }

    /// A spoken request a realtime or live voice session is already answering: the task takes
    /// the session over. Returns the task id.
    pub fn start_voice_task(self: &Arc<Self>, link: providers::front::Link) -> Result<String, String> {
        if self.settings.read().setup.is_none() {
            return Err("finish the one-time setup first".into());
        }
        if self.current.lock().is_some() {
            return Err("a task is running".into());
        }
        let id = format!("r{}", now_ms() % 10_000_000);
        let shared = Arc::new(RunShared::default());
        *self.current.lock() = Some(Current { id: id.clone(), shared: shared.clone() });
        let mode = self.settings.read().mode;
        *self.current_text.lock() = Some("Spoken request".into());
        let task = Task { id: id.clone(), text: format!("Spoken request ({})", link.front), mode, target: None, voice: Some(link) };
        self.spawn_task(task, shared);
        Ok(id)
    }

    fn spawn_task(self: &Arc<Self>, task: Task, shared: Arc<RunShared>) {
        let me = self.clone();
        tokio::spawn(async move {
            runner::run(me.clone(), task, shared).await;
            *me.current.lock() = None;
            *me.current_text.lock() = None;
            let next = me.queue.lock().pop_front();
            me.bus.emit("state", me.state_json());
            if let Some(t) = next {
                crate::util::info("todo", format!("next from the list: \"{}\" ({} more waiting)", crate::util::clip(&t, 100), me.queue.lock().len()));
                if let Err(e) = me.start_task(t, None, None) {
                    me.bus.emit("notice", json!({ "text": e }));
                }
            }
        });
    }

    /// The transcription model that listens all the time (every sentence becomes an instruction,
    /// also while a task runs): the "Live model" card's choice when it is one, else the best one the
    /// OpenAI key lists.
    pub fn transcriber(&self) -> Option<(String, String)> {
        if self.settings.read().local_only {
            return None;
        }
        let key = self.keys.read().get("openai")?;
        if let Some(c) = self.settings.read().stt.clone().filter(|c| c.provider == "openai" && providers::live_stt::supports(&c.provider, &c.model)) {
            return Some((key, c.model));
        }
        let cat = self.catalog.read();
        let p = cat.get("openai").filter(|p| p.ok && p.blocked.is_none())?;
        ["gpt-live-transcribe", "gpt-transcribe", "gpt-realtime-whisper", "gpt-4o-mini-transcribe", "gpt-4o-transcribe"]
            .iter()
            .find_map(|w| p.models.iter().find(|m| m.id == *w).map(|m| (key.clone(), m.id.clone())))
    }

    /// A finished stretch of speech from the listener. A short pause can end it mid-sentence, so a
    /// fragment ("Then, open") waits for what comes next ("Paint.") before it becomes an instruction.
    /// A complete sentence (ends in . ? ! and has three words or more), "stop" and "skip" go at once.
    pub fn spoken(self: &Arc<Self>, text: String) {
        let text = text.trim().to_string();
        if text.is_empty() {
            return;
        }
        let joined = match self.pending_words.lock().take() {
            Some((prev, _)) => format!("{prev} {text}"),
            None => text,
        };
        let low = joined.to_lowercase();
        let bare = low.trim_end_matches(['.', '!', '?', ',']).trim();
        let instant = crate::agent::instant::is_stop(&joined) || matches!(bare, "skip" | "skip it" | "skip this" | "skip that" | "next" | "next one" | "move on");
        let complete = joined.trim_end().ends_with(['.', '?', '!']) && joined.split_whitespace().count() >= 3;
        if instant || complete {
            self.instruction(joined, "spoken");
            return;
        }
        let seq = self.pending_seq.fetch_add(1, Ordering::SeqCst) + 1;
        crate::util::debug("todo", format!("holding \"{}\" for the rest of the sentence", crate::util::clip(&joined, 80)));
        *self.pending_words.lock() = Some((joined, seq));
        let me = self.clone();
        tokio::spawn(async move {
            // The rest of the sentence: 1.2 s after the owner stops talking (at most 8 s in all).
            let t0 = std::time::Instant::now();
            let mut quiet = std::time::Instant::now();
            while t0.elapsed() < std::time::Duration::from_secs(8) {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                if me.speaking.load(Ordering::SeqCst) {
                    quiet = std::time::Instant::now();
                } else if quiet.elapsed() >= std::time::Duration::from_millis(1200) {
                    break;
                }
            }
            let words = { let mut p = me.pending_words.lock(); if p.as_ref().is_some_and(|(_, s)| *s == seq) { p.take().map(|(w, _)| w) } else { None } };
            if let Some(w) = words {
                me.instruction(w, "spoken");
            }
        });
    }

    fn queue_changed(&self) {
        let q: Vec<String> = self.queue.lock().iter().cloned().collect();
        self.bus.emit("queue", json!({ "queue": q, "current": self.current_text.lock().clone() }));
    }

    /// Every instruction, spoken or typed, comes here. Nothing running: it starts. A task running:
    /// it is sorted into the to-do list (added at the end or the front, a change to the running
    /// task, a stop or skip, or the removal of a waiting item) and never dropped. When in doubt it is
    /// added to the end of the list.
    pub fn instruction(self: &Arc<Self>, text: String, from: &'static str) {
        let text = text.trim().to_string();
        if text.is_empty() {
            return;
        }
        crate::util::info("todo", format!("{from} instruction: \"{}\"", crate::util::clip(&text, 160)));
        self.bus.emit("instruction", json!({ "text": text, "from": from }));
        let busy = self.current.lock().is_some();
        if !busy {
            if let Err(e) = self.start_task(text, None, None) {
                self.bus.emit("notice", json!({ "text": e }));
            }
            return;
        }
        let low = text.to_lowercase();
        let low = low.trim_end_matches(['.', '!', '?']).trim();
        // Fast rules first: no model call for the clear cases.
        if crate::agent::instant::is_stop(&text) {
            let n = { let mut q = self.queue.lock(); let n = q.len(); q.clear(); n };
            self.stop_task("stopped by the owner's words");
            self.bus.emit("notice", json!({ "text": if n > 0 { format!("Stopped, and cleared {n} waiting.") } else { "Stopped.".to_string() } }));
            crate::util::info("todo", format!("stop: current task stopped, {n} waiting cleared"));
            self.queue_changed();
            return;
        }
        if matches!(low, "skip" | "skip it" | "skip this" | "skip that" | "next" | "next one" | "move on") {
            self.stop_task("skipped by the owner");
            self.bus.emit("notice", json!({ "text": "Skipped; moving to the next." }));
            crate::util::info("todo", "skip: current task stopped, the list goes on");
            return;
        }
        if let Some(next) = queued_words(&text) {
            self.queue.lock().push_back(next.clone());
            crate::util::info("todo", format!("added to the end: \"{}\"", crate::util::clip(&next, 100)));
            self.bus.emit("notice", json!({ "text": format!("Added: {}", crate::util::clip(&next, 80)) }));
            self.queue_changed();
            return;
        }
        // Otherwise the checker model decides what the words mean for the list.
        let me = self.clone();
        tokio::spawn(async move { me.sort_instruction(text).await });
    }

    async fn sort_instruction(self: &Arc<Self>, text: String) {
        let current = self.current_text.lock().clone().unwrap_or_default();
        let queue: Vec<String> = self.queue.lock().iter().cloned().collect();
        let list = queue.iter().enumerate().map(|(i, t)| format!("{}. {}", i + 1, t)).collect::<Vec<_>>().join("\n");
        let system = "You keep the to-do list of an assistant that works a Windows PC. The owner just said something while a task is running. Decide what it means and reply with one line of JSON only: {\"action\": \"add\" | \"add_first\" | \"change_current\" | \"stop_current\" | \"remove\", \"index\": <number of the waiting item, for remove>, \"text\": \"<the task in the owner's words>\"}. add: a new task after the others. add_first: a new task to do next, before the others (they say first, next, before that, urgent). change_current: it corrects or adds detail to the running task (\"no, the other folder\", \"make it bigger\", \"use black\"). stop_current: it says to stop or skip only the running task. remove: it cancels one waiting item.";
        let user = format!("Running task: {}\nWaiting:\n{}\nThe owner said: {}", if current.is_empty() { "(none)" } else { &current }, if list.is_empty() { "(nothing)".to_string() } else { list }, text);
        let checker = { let s = self.settings.read().clone(); self.resolve(&s.router).or_else(|| self.resolve(&s.actor)) };
        let t0 = std::time::Instant::now();
        let reply = match checker {
            Some(m) => crate::agent::runner::ask(self, &m, system, &user, &[], 120).await.ok(),
            None => None,
        };
        let v: Value = reply.as_deref().and_then(|r| { let a = r.find('{')?; let b = r.rfind('}')?; serde_json::from_str(&r[a..=b]).ok() }).unwrap_or(Value::Null);
        let action = v["action"].as_str().unwrap_or("add").to_string();
        let what = v["text"].as_str().filter(|t| !t.trim().is_empty()).unwrap_or(&text).to_string();
        crate::util::info("todo", format!("sorted in {} ms as {action}: \"{}\"", t0.elapsed().as_millis(), crate::util::clip(&what, 100)));
        match action.as_str() {
            "change_current" => {
                if let Some(c) = self.current.lock().as_ref() {
                    c.shared.steer(text.clone());
                    self.bus.emit("steer", json!({ "run": c.id, "text": text }));
                } else {
                    self.queue.lock().push_front(what.clone());
                }
                self.bus.emit("notice", json!({ "text": format!("Changing the current task: {}", crate::util::clip(&text, 80)) }));
            }
            "stop_current" => {
                self.stop_task("skipped by the owner");
                self.bus.emit("notice", json!({ "text": "Stopped the current task; moving to the next." }));
            }
            "remove" => {
                let i = v["index"].as_u64().unwrap_or(0) as usize;
                let removed = { let mut q = self.queue.lock(); if i >= 1 && i <= q.len() { q.remove(i - 1) } else { None } };
                self.bus.emit("notice", json!({ "text": match &removed { Some(r) => format!("Removed: {}", crate::util::clip(r, 80)), None => "Nothing like that is waiting.".to_string() } }));
            }
            "add_first" => {
                self.queue.lock().push_front(what.clone());
                self.bus.emit("notice", json!({ "text": format!("Next up: {}", crate::util::clip(&what, 80)) }));
            }
            _ => {
                self.queue.lock().push_back(what.clone());
                self.bus.emit("notice", json!({ "text": format!("Added: {}", crate::util::clip(&what, 80)) }));
            }
        }
        // The task may have ended while the words were being sorted: start what is waiting.
        if self.current.lock().is_none() {
            if let Some(t) = self.queue.lock().pop_front() {
                let _ = self.start_task(t, None, None);
            }
        }
        self.queue_changed();
    }

    /// Adds a task to the queue (it starts at once when nothing is running).
    pub fn enqueue(self: &Arc<Self>, text: String) -> Result<Value, String> {
        if self.current.lock().is_none() {
            return self.start_task(text, None, None);
        }
        self.queue.lock().push_back(text.trim().to_string());
        self.bus.emit("queue", json!({ "queue": self.queue.lock().iter().cloned().collect::<Vec<_>>() }));
        Ok(json!({ "queued": self.queue.lock().len() }))
    }

    /// Picks up the task that was running when Jarvis last closed.
    pub fn resume(self: &Arc<Self>) -> Result<Value, String> {
        let v = crate::agent::memory::interrupted().ok_or("nothing to resume")?;
        crate::agent::memory::clear_checkpoint();
        let text = v["text"].as_str().unwrap_or("").to_string();
        let steps: Vec<String> = v["steps"].as_array().map(|a| a.iter().filter_map(|s| s.as_str().map(String::from)).collect()).unwrap_or_default();
        let note = if steps.is_empty() { String::new() } else { format!(" (Jarvis closed part-way; steps already done: {}. Look at the screen, skip what is done, and finish.)", steps.join("; ")) };
        self.start_task(format!("{text}{note}"), None, v["target"].as_str().map(String::from))
    }

    pub fn stop_task(&self, reason: &str) -> bool {
        if let Some(c) = self.current.lock().as_ref() {
            crate::util::info("task", format!("stop requested for {}: {reason}", c.id));
            c.shared.stop(reason);
            return true;
        }
        false
    }

    /// `fast`: billed at OpenAI's Fast mode rate, which its pricing page lists at twice Standard.
    pub fn add_usage(&self, m: &ModelInfo, input: u64, cached: u64, output: u64, fast: bool) -> f64 {
        let mult = if fast { 2.0 } else { 1.0 };
        let usd = mult * m.price.map(|(i, o)| (input as f64 * i + cached as f64 * crate::providers::cached_price(&m.id, i) + output as f64 * o) / 1e6).unwrap_or(0.0);
        let mut c = self.cost.lock();
        c.calls += 1;
        c.input += input;
        c.cached += cached;
        c.output += output;
        c.session_usd += usd;
        crate::util::info("cost", format!("{}{}: {input} in, {cached} cached, {output} out = ${usd:.5}; session ${:.4}", m.id, if fast { " (Fast mode)" } else { "" }, c.session_usd));
        self.bus.emit("cost", json!({ "cost": *c, "last": { "model": m.id, "input": input, "cached": cached, "output": output, "usd": usd } }));
        usd
    }
}

/// "then open Excel", "after that ...", "next, ...", "and then ...": words meant for after the
/// running task, not a change to it. Returns the task without the lead-in.
pub fn queued_words(text: &str) -> Option<String> {
    let t = text.trim();
    let low = t.to_lowercase();
    for p in ["and then ", "after that, ", "after that ", "afterwards ", "then ", "next, ", "next ", "queue "] {
        if low.starts_with(p) {
            let rest = t[p.len()..].trim().to_string();
            return (!rest.is_empty()).then_some(rest);
        }
    }
    None
}
