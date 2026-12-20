//! The to-do keeper: the one place that turns the owner's instructions into tasks.
//!
//! Every instruction, spoken or typed, arrives here as a message and is handled strictly in the
//! order it came, one at a time. This worker alone starts tasks and changes the to-do list, so two
//! tasks can never start at once, a slow decision cannot let a later instruction overtake an
//! earlier one, and nothing said while a task runs is lost.
//!
//! - Nothing running: the instruction is split into its tasks ("open Calculator, then open Paint,
//!   and also check the weather" is three); the first starts, the rest wait in order.
//! - A task running: "stop" stops it and clears the list; "skip" ends it and goes on; "skip that
//!   step" and "don't do this" change the running task; "then ..." / "also ..." / "after that ..."
//!   are added at the end; anything else is sorted by the checker model (add, do next, change the
//!   running task, stop it, cancel a waiting item) and checked again against the list as it is
//!   after the decision. When the sorting fails the words are added, never dropped.
//! - A task ended: words that changed it too late to be used become a follow-up task at the
//!   front; then the next item starts.
use crate::app::App;
use crate::settings::Mode;
use crate::util::{clip, info, warn};
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot};

pub enum Msg {
    /// An instruction. `reply` gets the run id when it started a task at once.
    Say { text: String, from: &'static str, mode: Option<Mode>, target: Option<String>, reply: Option<oneshot::Sender<Option<String>>> },
    /// Add to the end of the list without interpreting it (Shift+Enter, the MCP tool).
    Enqueue { text: String, reply: Option<oneshot::Sender<Option<String>>> },
    /// A task finished; `leftover` is what the owner said to change it that it never used.
    Ended { text: String, leftover: Vec<String> },
}

pub fn start(app: Arc<App>) -> mpsc::UnboundedSender<Msg> {
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(run(app, rx));
    tx
}

async fn run(app: Arc<App>, mut rx: mpsc::UnboundedReceiver<Msg>) {
    while let Some(m) = rx.recv().await {
        match m {
            Msg::Say { text, from, mode, target, reply } => {
                let started = say(&app, text, from, mode, target).await;
                if let Some(r) = reply {
                    let _ = r.send(started);
                }
            }
            Msg::Enqueue { text, reply } => {
                let parts = split_tasks(&text);
                info("todo", format!("added to the end: {}", parts.iter().map(|p| format!("\"{}\"", clip(p, 80))).collect::<Vec<_>>().join(", ")));
                app.queue.lock().extend(parts);
                let started = start_next(&app);
                if let Some(r) = reply {
                    let _ = r.send(started);
                }
            }
            Msg::Ended { text, leftover } => {
                if !leftover.is_empty() {
                    let follow = format!("Follow-up to \"{}\": {}", clip(&text, 120), leftover.join("; "));
                    info("todo", format!("words for the finished task came too late; they run next: \"{}\"", clip(&follow, 160)));
                    app.queue.lock().push_front(follow);
                }
                start_next(&app);
            }
        }
        app.queue_changed();
    }
}

/// Starts the next waiting item when nothing runs. Returns the run id it started.
fn start_next(app: &Arc<App>) -> Option<String> {
    if app.current.lock().is_some() {
        return None;
    }
    let next = app.queue.lock().pop_front();
    let t = next?;
    info("todo", format!("next from the list: \"{}\" ({} more waiting)", clip(&t, 100), app.queue.lock().len()));
    match app.launch(t, None, None) {
        Ok(id) => Some(id),
        Err(e) => {
            app.bus.emit("notice", json!({ "text": e }));
            None
        }
    }
}

fn notice(app: &App, text: String) {
    app.bus.emit("notice", json!({ "text": text }));
}

fn norm(s: &str) -> String {
    s.to_lowercase().trim().trim_end_matches(['.', '!', '?', ',']).trim().to_string()
}

const SKIP_TASK: &[&str] = &["skip", "skip it", "skip this", "skip that", "skip this one", "skip that one", "next one", "move on", "go to the next one"];
const SKIP_STEP: &[&str] = &["skip that step", "skip this step", "skip the step", "skip this part", "skip that part"];
const DONT: &[&str] = &["don't do this", "don't do that", "don't do it", "do not do this", "do not do that", "do not do it", "no don't", "no, don't", "stop doing that", "stop doing this", "not that"];

async fn say(app: &Arc<App>, text: String, from: &'static str, mode: Option<Mode>, target: Option<String>) -> Option<String> {
    let text = text.trim().to_string();
    if text.is_empty() {
        return None;
    }
    info("todo", format!("{from} instruction: \"{}\"", clip(&text, 160)));
    app.bus.emit("instruction", json!({ "text": text, "from": from }));
    if app.settings.read().setup.is_none() {
        notice(app, "Finish the one-time setup first.".into());
        return None;
    }
    // Stop: the running task and everything waiting.
    if crate::agent::instant::is_stop(&text) {
        let n = { let mut q = app.queue.lock(); let n = q.len(); q.clear(); n };
        let stopped = app.stop_task("stopped by the owner's words");
        info("todo", format!("stop: task {}, {n} waiting cleared", if stopped { "stopped" } else { "none running" }));
        notice(app, match (stopped, n) { (true, 0) => "Stopped.".into(), (true, n) => format!("Stopped, and cleared {n} waiting."), (false, 0) => "Nothing is running.".into(), (false, n) => format!("Cleared {n} waiting.") });
        return None;
    }
    let low = norm(&text);
    let running = app.current.lock().as_ref().map(|c| c.id.clone());
    // Nothing running: split into tasks; the first starts unless others are already waiting.
    let Some(run_id) = running else {
        let parts = split_tasks(&text);
        if parts.len() > 1 {
            info("todo", format!("to-do from one instruction: {}", parts.iter().map(|p| format!("\"{}\"", clip(p, 60))).collect::<Vec<_>>().join(", ")));
        }
        let waiting = !app.queue.lock().is_empty();
        let mut parts = parts.into_iter();
        let first = parts.next()?;
        app.queue.lock().extend(parts);
        if waiting {
            app.queue.lock().push_back(first);
            return start_next(app);
        }
        return match app.launch(first, mode, target) {
            Ok(id) => Some(id),
            Err(e) => {
                notice(app, e);
                None
            }
        };
    };
    // A task is running.
    if SKIP_TASK.contains(&low.as_str()) {
        app.stop_task("skipped by the owner");
        info("todo", "skip: the running task ends, the list goes on");
        notice(app, "Skipped; moving to the next.".into());
        return None;
    }
    if SKIP_STEP.contains(&low.as_str()) {
        steer(app, &run_id, format!("The owner said \"{text}\": skip the step you are on now and carry on with the rest of the task."));
        notice(app, "Skipping that step.".into());
        return None;
    }
    if DONT.iter().any(|d| low == *d || low.starts_with(&format!("{d} "))) {
        steer(app, &run_id, format!("The owner said \"{text}\": do not do what you are doing now. Stop that step, undo it if it already changed something, and carry on only with what they still want."));
        notice(app, "Not doing that; carrying on with the rest.".into());
        return None;
    }
    // "…and then search Google for the capital of Japan" went to the list a moment ago, and now
    // "And tell me the answer": the rest of that item's sentence, not a change to the running task.
    if low.starts_with("and ") && crate::app::queued_words(&text).is_none() {
        if let Some(item) = just_added() {
            let mut q = app.queue.lock();
            if let Some(slot) = q.iter_mut().rev().find(|i| **i == item) {
                let mut c = text.chars();
                let tail = match c.next() { Some(f) => f.to_lowercase().collect::<String>() + c.as_str(), None => String::new() };
                *slot = format!("{} {}", slot.trim_end_matches(['.', ' ']), tail);
                let now = slot.clone();
                drop(q);
                remember_added(Some(&now));
                info("todo", format!("joined to the waiting \"{}\"", clip(&now, 120)));
                notice(app, format!("Updated: {}", clip(&now, 90)));
                app.queue_changed();
                return None;
            }
        }
    }
    if let Some(rest) = crate::app::queued_words(&text) {
        // "Then make them bold" works on what the running task is making: the sorter decides
        // whether it changes that task (a separate task after it would redo or undo its work).
        if refers_back(&rest) {
            sort(app, &text, &run_id).await;
            return None;
        }
        let parts = split_tasks(&rest);
        info("todo", format!("added to the end: {}", parts.iter().map(|p| format!("\"{}\"", clip(p, 80))).collect::<Vec<_>>().join(", ")));
        notice(app, format!("Added: {}", clip(&parts.join("; "), 90)));
        remember_added(parts.last());
        app.queue.lock().extend(parts);
        return None;
    }
    sort(app, &text, &run_id).await;
    None
}

/// Changes the running task, when it is still the one the words were meant for.
fn steer(app: &App, run_id: &str, words: String) -> bool {
    if let Some(c) = app.current.lock().as_ref().filter(|c| c.id == run_id) {
        info("todo", format!("change to {}: \"{}\"", c.id, clip(&words, 140)));
        c.shared.steer(words.clone());
        app.bus.emit("steer", json!({ "run": c.id, "text": words }));
        return true;
    }
    false
}

/// The checker model decides what the words mean for the list; the decision is checked again
/// against the list as it is afterwards (the task may have ended while it decided).
async fn sort(app: &Arc<App>, text: &str, run_id: &str) {
    let current = app.current_text.lock().clone().unwrap_or_default();
    let snapshot: Vec<String> = app.queue.lock().iter().cloned().collect();
    let list = snapshot.iter().enumerate().map(|(i, t)| format!("{}. {}", i + 1, t)).collect::<Vec<_>>().join("\n");
    let system = "You keep the to-do list of an assistant that works a Windows PC. The owner just said something while a task is running. Decide what it means and reply with one line of JSON only: {\"action\": \"add\" | \"add_first\" | \"change_current\" | \"stop_current\" | \"remove\", \"index\": <number of the waiting item, for remove>, \"text\": \"<the task in the owner's words>\"}. add: a new task after the others. add_first: a new task to do next, before the others (they say first, next, before that, urgent, right after this). change_current: it corrects, narrows or adds detail to the running task (\"no, the other folder\", \"make it bigger\", \"use black\", \"and tell me the answer\"). stop_current: it says to stop, skip or cancel only the running task. remove: it cancels one waiting item (\"don't do the Paint one\", \"forget the email\").";
    let user = format!("Running task: {}\nWaiting:\n{}\nThe owner said: {}", if current.is_empty() { "(unknown)" } else { &current }, if list.is_empty() { "(nothing)".to_string() } else { list }, text);
    let checker = { let s = app.settings.read().clone(); app.resolve(&s.router).or_else(|| app.resolve(&s.actor)) };
    let t0 = std::time::Instant::now();
    let reply = match &checker {
        Some(m) => crate::agent::runner::ask(app, m, system, &user, &[], 200).await.map_err(|e| warn("todo", format!("sorting failed: {}", clip(&e.to_string(), 160)))).ok(),
        None => None,
    };
    let v: Value = reply.as_deref().and_then(|r| { let a = r.find('{')?; let b = r.rfind('}')?; serde_json::from_str(&r[a..=b]).ok() }).unwrap_or(Value::Null);
    let action = v["action"].as_str().unwrap_or("").to_string();
    let what = v["text"].as_str().map(str::trim).filter(|t| !t.is_empty()).unwrap_or(text).to_string();
    info("todo", format!("sorted in {} ms as {}: \"{}\"", t0.elapsed().as_millis(), if action.is_empty() { "(no answer)" } else { &action }, clip(&what, 100)));
    let still = app.current.lock().as_ref().map(|c| c.id.clone()).as_deref() == Some(run_id);
    match action.as_str() {
        "change_current" => {
            if !steer(app, run_id, text.to_string()) {
                // The task ended while this was decided: the change becomes a follow-up.
                app.queue.lock().push_front(format!("Follow-up to \"{}\": {}", clip(&current, 120), text));
                notice(app, format!("That task had just finished; doing this next: {}", clip(text, 80)));
                return;
            }
            notice(app, format!("Changing the current task: {}", clip(text, 80)));
        }
        "stop_current" => {
            if still {
                app.stop_task("skipped by the owner");
                notice(app, "Stopped the current task; moving to the next.".into());
            } else {
                notice(app, "That task had already finished.".into());
            }
        }
        "remove" => {
            // The item the model meant, found again by its words in case the list moved.
            let i = v["index"].as_u64().unwrap_or(0) as usize;
            let meant = (i >= 1).then(|| snapshot.get(i - 1).cloned()).flatten();
            let removed = meant.and_then(|m| { let mut q = app.queue.lock(); let at = q.iter().position(|x| *x == m)?; q.remove(at) });
            info("todo", format!("remove: {}", removed.as_deref().map(|r| format!("\"{}\"", clip(r, 80))).unwrap_or_else(|| "nothing matched".into())));
            notice(app, match removed { Some(r) => format!("Removed: {}", clip(&r, 80)), None => "Nothing like that is waiting.".into() });
        }
        "add_first" => {
            let parts = split_tasks(&what);
            {
                let mut q = app.queue.lock();
                for p in parts.iter().rev() {
                    q.push_front(p.clone());
                }
            }
            notice(app, format!("Next up: {}", clip(&parts.join("; "), 90)));
        }
        "add" => {
            let parts = split_tasks(&what);
            notice(app, format!("Added: {}", clip(&parts.join("; "), 90)));
            remember_added(parts.last());
            app.queue.lock().extend(parts);
        }
        _ => {
            // No usable answer: a correction goes to the running task, anything else is added.
            let low = norm(text);
            let correction = ["no", "not ", "don't", "do not", "instead", "actually", "wait"].iter().any(|w| low.starts_with(w));
            if correction && steer(app, run_id, text.to_string()) {
                notice(app, format!("Changing the current task: {}", clip(text, 80)));
            } else {
                app.queue.lock().push_back(text.to_string());
                notice(app, format!("Added: {}", clip(text, 80)));
            }
        }
    }
}

/// One instruction may hold several tasks: "open Calculator, then open Paint, and also check the
/// weather" is three. A single task with "and" in it ("open Paint and draw a chessboard") is not split.
/// The item last put at the end of the to-do list, and when.
fn last_added() -> &'static parking_lot::Mutex<Option<(std::time::Instant, String)>> {
    static L: std::sync::OnceLock<parking_lot::Mutex<Option<(std::time::Instant, String)>>> = std::sync::OnceLock::new();
    L.get_or_init(|| parking_lot::Mutex::new(None))
}

fn remember_added(item: Option<&String>) {
    *last_added().lock() = item.map(|i| (std::time::Instant::now(), i.clone()));
}

/// The item added in the last 5 seconds, if any: words right after it may finish its sentence.
fn just_added() -> Option<String> {
    last_added().lock().as_ref().filter(|(t, _)| t.elapsed() < std::time::Duration::from_secs(5)).map(|(_, i)| i.clone())
}

/// Words that point at what an earlier step made ("make them bold", "add a shadow to it").
pub fn refers_back(text: &str) -> bool {
    text.split(|c: char| !c.is_alphanumeric() && c != '\'' && c != '’')
        .any(|w| matches!(w.to_lowercase().as_str(), "it" | "them" | "its" | "their" | "these" | "those" | "it's"))
}

/// One instruction split into tasks; a part that refers back to the one before it stays with it
/// ("write ABCD, then make them bold" is one job: done apart, the second redoes the first).
pub fn split_tasks(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for p in split_parts(text) {
        match out.last_mut() {
            Some(prev) if refers_back(&p) => {
                let mut c = p.chars();
                let p = match c.next() { Some(f) => f.to_lowercase().collect::<String>() + c.as_str(), None => p };
                prev.push_str(", then ");
                prev.push_str(&p);
            }
            _ => out.push(p),
        }
    }
    out
}

fn split_parts(text: &str) -> Vec<String> {
    const SEPS: &[&str] = &[", and then ", ". and then ", " and then ", ", then ", ". then ", "; then ", ", after that ", ". after that ", " and after that ", ", and also ", ". also ", ", also ", " and also ", ". next, ", "; "];
    let mut parts = vec![text.trim().to_string()];
    for sep in SEPS {
        let mut out = Vec::new();
        for p in parts {
            let low = p.to_lowercase();
            // Byte offsets must match between the two (lower-casing can change them).
            if low.len() != p.len() {
                out.push(p);
                continue;
            }
            let mut start = 0;
            let mut pieces = Vec::new();
            let mut search = 0;
            while let Some(i) = low[search..].find(sep) {
                let at = search + i;
                pieces.push(p[start..at].to_string());
                start = at + sep.len();
                search = start;
            }
            pieces.push(p[start..].to_string());
            out.extend(pieces);
        }
        parts = out;
    }
    parts
        .into_iter()
        .map(|p| {
            let t = p.trim().trim_matches([',', ';', '.', ' ']).trim().to_string();
            let lower = t.to_lowercase();
            let lead = ["then ", "then, ", "also ", "and ", "after that ", "after that, ", "next, "].iter().find(|l| lower.starts_with(**l)).map(|l| l.len()).unwrap_or(0);
            let t = t[lead..].trim().to_string();
            let mut c = t.chars();
            match c.next() {
                Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                None => t,
            }
        })
        .filter(|p| p.split_whitespace().count() >= 1 && !p.is_empty())
        .collect()
}
