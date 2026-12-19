//! What Jarvis keeps between tasks, all in `%LOCALAPPDATA%\Jarvis`:
//! - `history.jsonl`: one line per finished task (words, outcome, steps, cost, a replayable recipe).
//! - `routines.json`: tasks the owner saved by name; replayed step by step without a model.
//! - `running.json`: the task in progress, so one cut off by a crash or restart can be resumed.
use crate::util::{data_dir, now_ms};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Entry {
    pub id: String,
    pub ts: u64,
    pub text: String,
    pub status: String,
    pub summary: String,
    pub turns: u32,
    pub seconds: f64,
    pub usd: f64,
    /// What ran, one line each with its result.
    pub steps: Vec<String>,
    /// Command lines that redo the task without a model, when every step can be replayed.
    pub recipe: Vec<String>,
}

fn history_path() -> std::path::PathBuf {
    data_dir().join("history.jsonl")
}

pub fn record(e: &Entry) {
    if let Ok(line) = serde_json::to_string(e) {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(history_path()) {
            let _ = writeln!(f, "{}", crate::util::scrub(&line));
        }
    }
}

/// Newest first; `q` filters by words in the task or summary.
pub fn history(q: &str, limit: usize) -> Vec<Entry> {
    let text = std::fs::read_to_string(history_path()).unwrap_or_default();
    let q = q.trim().to_lowercase();
    text.lines()
        .rev()
        .filter_map(|l| serde_json::from_str::<Entry>(l).ok())
        .filter(|e| q.is_empty() || e.text.to_lowercase().contains(&q) || e.summary.to_lowercase().contains(&q))
        .take(limit)
        .collect()
}

pub fn find(id: &str) -> Option<Entry> {
    history("", 2000).into_iter().find(|e| e.id == id)
}

pub fn history_count() -> usize {
    std::fs::read_to_string(history_path()).map(|t| t.lines().count()).unwrap_or(0)
}

pub fn clear_history() {
    let _ = std::fs::remove_file(history_path());
}

// ---------- routines ----------

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Routine {
    pub name: String,
    /// The words of the task it was saved from; the model gets them if a step no longer works.
    pub task: String,
    pub steps: Vec<String>,
    pub created: u64,
    #[serde(default)]
    pub runs: u32,
}

fn routines_path() -> std::path::PathBuf {
    data_dir().join("routines.json")
}

pub fn routines() -> Vec<Routine> {
    std::fs::read_to_string(routines_path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn save_routines(r: &[Routine]) {
    if let Ok(t) = serde_json::to_string_pretty(r) {
        let tmp = routines_path().with_extension("tmp");
        if std::fs::write(&tmp, t).is_ok() {
            let _ = std::fs::rename(tmp, routines_path());
        }
    }
}

fn norm(s: &str) -> String {
    s.to_lowercase().chars().filter(|c| c.is_alphanumeric() || *c == ' ').collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn save_routine(name: &str, task: &str, steps: Vec<String>) -> Result<Routine, String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 60 {
        return Err("give the routine a name of 1 to 60 characters".into());
    }
    if steps.is_empty() {
        return Err("that task has no steps that can be replayed".into());
    }
    let mut all = routines();
    all.retain(|r| norm(&r.name) != norm(name));
    let r = Routine { name: name.to_string(), task: task.to_string(), steps, created: now_ms(), runs: 0 };
    all.push(r.clone());
    save_routines(&all);
    Ok(r)
}

pub fn delete_routine(name: &str) -> bool {
    let mut all = routines();
    let before = all.len();
    all.retain(|r| norm(&r.name) != norm(name));
    save_routines(&all);
    all.len() != before
}

pub fn count_run(name: &str) {
    let mut all = routines();
    if let Some(r) = all.iter_mut().find(|r| norm(&r.name) == norm(name)) {
        r.runs += 1;
        save_routines(&all);
    }
}

/// "run morning setup", "routine morning setup" or just "morning setup" when that is a saved name.
pub fn match_routine(text: &str) -> Option<Routine> {
    let t = norm(text);
    let t = ["run routine ", "routine ", "run the ", "run ", "do "].iter().find_map(|p| t.strip_prefix(p)).unwrap_or(&t).to_string();
    let t = t.strip_suffix(" routine").unwrap_or(&t);
    routines().into_iter().find(|r| norm(&r.name) == t)
}

// ---------- checkpoint ----------

fn running_path() -> std::path::PathBuf {
    data_dir().join("running.json")
}

pub fn checkpoint(v: &Value) {
    let _ = std::fs::write(running_path(), crate::util::scrub(&v.to_string()).as_bytes());
}

pub fn clear_checkpoint() {
    let _ = std::fs::remove_file(running_path());
}

/// A task that was running when Jarvis last closed without finishing it.
pub fn interrupted() -> Option<Value> {
    std::fs::read_to_string(running_path()).ok().and_then(|t| serde_json::from_str(&t).ok())
}
