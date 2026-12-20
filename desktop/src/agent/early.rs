//! Acting while the owner is still talking.
//!
//! The transcription stream sends the words of an utterance as they are spoken; the final
//! transcript only comes after a pause. A long instruction ("Open Paint, draw ABCD in a line,
//! then make it bold, add a shadow") would wait for its last word. Here each clause starts as
//! soon as it is complete and stable:
//!
//! - a clause is a run of words that begins with a command verb and ends at a boundary: a
//!   comma, semicolon or full stop followed by another command verb, or "then", "and then",
//!   "after that", "next";
//! - it is stable when at least four more words have arrived after the boundary and the text
//!   before it has not changed (OpenAI's docs allow later deltas to correct earlier text);
//! - a correction right after it ("no", "wait", "actually", "I mean", "sorry", "instead") holds
//!   back everything else in that utterance until the final transcript;
//! - only steps that can be undone start early: anything that sends, deletes, closes, buys,
//!   saves or shuts down waits for the final transcript.
//!
//! A started clause goes to the to-do keeper like any instruction (it starts now, or waits its
//! turn). When the final transcript arrives, the clauses already started are cut off its front
//! and only the rest is passed on; if the final words differ from what started, the whole
//! sentence goes on, so the keeper can change or stop the running task.

use crate::app::App;
use crate::util::{clip, debug, info};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

/// Words that begin a command a clause can carry out.
const VERBS: &[&str] = &[
    "open", "launch", "start", "go", "search", "google", "find", "look", "show", "draw", "paint", "type", "write", "make", "add", "click",
    "press", "select", "switch", "maximize", "maximise", "minimize", "minimise", "scroll", "zoom", "check", "play", "pause", "turn", "set",
    "put", "create", "color", "colour", "fill", "bold", "underline", "italicize", "change", "increase", "decrease", "navigate", "visit",
    "tell", "read", "calculate", "copy", "paste", "insert", "resize", "rotate", "flip", "use", "pick", "choose", "enter", "give",
];
/// Joining words between clauses ("…, and then draw").
const LINKS: &[&str] = &["and", "then", "after", "that", "next", "also", "finally", "afterwards", "please"];
/// Words right after a clause that may take it back.
const CORRECTIONS: &[&str] = &["no", "wait", "actually", "sorry", "instead", "scratch", "mean", "not", "don't", "dont", "cancel", "stop", "nope", "rather"];
/// Steps that cannot simply be undone wait for the whole sentence.
const UNSAFE: &[&str] = &[
    "send", "delete", "remove", "erase", "close", "quit", "exit", "buy", "pay", "purchase", "order", "submit", "post", "publish", "shut",
    "shutdown", "restart", "reboot", "uninstall", "format", "empty", "clear", "overwrite", "save", "email", "mail", "message", "call",
    "reply", "forward", "move", "rename", "kill", "end", "log", "sign", "lock", "install", "download", "upload", "share", "tweet",
];
/// At most this many clauses start early from one utterance.
const MAX_EARLY: usize = 3;
/// Words that must follow a boundary before the clause before it counts as settled.
const SETTLE_WORDS: usize = 4;

#[derive(Default)]
struct State {
    /// Byte offset in the utterance's words where the next clause begins.
    consumed: usize,
    /// The words up to `consumed` when they were taken: a later change there stops early starts.
    taken: String,
    /// The clauses started, in order.
    started: Vec<String>,
    /// Held back (a correction, a changed prefix, or the limit reached): the final decides.
    off: bool,
}

fn states() -> &'static Mutex<HashMap<String, State>> {
    static S: OnceLock<Mutex<HashMap<String, State>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(HashMap::new()))
}

/// A word without punctuation, lower case.
fn bare(w: &str) -> String {
    w.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'').to_lowercase().replace('’', "'")
}

/// Words with their byte ranges.
fn words(s: &str) -> Vec<(usize, usize, &str)> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in s.char_indices() {
        if c.is_whitespace() {
            if let Some(b) = start.take() {
                out.push((b, i, &s[b..i]));
            }
        } else if start.is_none() {
            start = Some(i);
        }
    }
    if let Some(b) = start {
        out.push((b, s.len(), &s[b..]));
    }
    out
}

/// Leading politeness and address ("hey Jarvis, please", "can you") before the command verb.
fn skip_lead(ws: &[(usize, usize, &str)]) -> usize {
    let mut i = 0;
    while i < ws.len() && i < 4 {
        let b = bare(ws[i].2);
        if matches!(b.as_str(), "hey" | "jarvis" | "please" | "can" | "could" | "would" | "you" | "ok" | "okay" | "so" | "now" | "first" | "firstly" | "and" | "then") {
            i += 1;
        } else {
            break;
        }
    }
    i
}

fn safe(clause: &str) -> bool {
    !words(clause).iter().any(|(_, _, w)| {
        let b = bare(w);
        UNSAFE.contains(&b.as_str())
    })
}

/// New words of an utterance arrived (`text` is everything heard of it so far).
pub fn on_partial(app: &Arc<App>, item: &str, text: &str) {
    if item.is_empty() || app.settings.read().setup.is_none() {
        return;
    }
    let mut map = states().lock();
    let st = map.entry(item.to_string()).or_default();
    if st.off {
        return;
    }
    // The words already taken must still read the same.
    if !text.starts_with(&st.taken) {
        st.off = true;
        info("early", format!("the words before \"{}\" changed; the rest waits for the whole sentence", clip(&st.taken, 60)));
        return;
    }
    loop {
        if st.started.len() >= MAX_EARLY {
            st.off = true;
            return;
        }
        let rest = &text[st.consumed..];
        let ws = words(rest);
        let lead = skip_lead(&ws);
        // A clause must open with a command verb.
        let Some(first) = ws.get(lead) else { return };
        if !VERBS.contains(&bare(first.2).as_str()) {
            return;
        }
        // Find the first boundary after the verb.
        let mut boundary: Option<(usize, usize)> = None; // (last word of the clause, first word after the links)
        let mut i = lead;
        while i + 1 < ws.len() {
            let w = ws[i].2;
            let punct = w.ends_with(',') || w.ends_with(';') || w.ends_with('.');
            // Skip linking words after word i.
            let mut j = i + 1;
            let mut linked = false;
            while j < ws.len() && LINKS.contains(&bare(ws[j].2).as_str()) && j - i <= 3 {
                if bare(ws[j].2) == "then" || (bare(ws[j].2) == "that" && j > i + 1 && bare(ws[j - 1].2) == "after") || bare(ws[j].2) == "next" {
                    linked = true;
                }
                j += 1;
            }
            if j < ws.len() && (punct || linked) && VERBS.contains(&bare(ws[j].2).as_str()) && i > lead {
                boundary = Some((i, j));
                break;
            }
            i += 1;
        }
        let Some((last, next)) = boundary else { return };
        // Settled: enough words after the boundary.
        if ws.len() - (last + 1) < SETTLE_WORDS {
            return;
        }
        // A correction right after the clause holds everything back.
        if ws[last + 1..(last + 4).min(ws.len())].iter().any(|(_, _, w)| CORRECTIONS.contains(&bare(w).as_str())) {
            st.off = true;
            info("early", format!("a correction follows \"{}\"; waiting for the whole sentence", clip(&rest[ws[lead].0..ws[last].1], 60)));
            return;
        }
        let clause = rest[ws[lead].0..ws[last].1].trim_end_matches([',', ';', '.', ' ']).to_string();
        if !safe(&clause) {
            st.off = true;
            info("early", format!("\"{}\" cannot be undone; it waits for the whole sentence", clip(&clause, 60)));
            return;
        }
        st.consumed += ws[next].0;
        st.taken = text[..st.consumed].to_string();
        st.started.push(clause.clone());
        let busy = app.current.lock().is_some() || !app.queue.lock().is_empty();
        info("early", format!("starting \"{}\" while the owner is still talking{}", clip(&clause, 80), if busy { " (after what is running)" } else { "" }));
        app.bus.emit("notice", serde_json::json!({ "text": format!("Starting: {}", clip(&clause, 80)) }));
        // "then …" puts it behind anything running or waiting; on its own it starts at once.
        app.instruction(if busy { format!("then {clause}") } else { clause }, "spoken");
    }
}

/// The final transcript of an utterance: what is left to pass on after the clauses that
/// already started. Empty when everything was started.
pub fn on_final(item: &str, text: &str) -> String {
    let Some(st) = states().lock().remove(item) else { return text.to_string() };
    if st.started.is_empty() {
        return text.to_string();
    }
    let key = |w: &str| bare(w);
    let started: Vec<String> = st.started.iter().flat_map(|c| words(c).into_iter().map(|(_, _, w)| key(w)).collect::<Vec<_>>()).filter(|w| !w.is_empty() && !LINKS.contains(&w.as_str())).collect();
    let fw = words(text);
    let lead = skip_lead(&fw);
    // Walk the final words (links skipped) alongside the started ones.
    let mut k = 0;
    let mut miss = 0;
    let mut cut = None;
    for (b, e, w) in fw.iter().skip(lead) {
        let _ = b;
        let kw = key(w);
        if kw.is_empty() || LINKS.contains(&kw.as_str()) {
            continue;
        }
        if kw != started[k] {
            miss += 1;
        }
        k += 1;
        if k == started.len() {
            cut = Some(*e);
            break;
        }
    }
    let allowed = (started.len() / 5).max(1);
    let Some(cut) = cut.filter(|_| miss <= allowed) else {
        info("early", format!("the final words differ from what started ({}); passing all of \"{}\" on", st.started.join(" / "), clip(text, 80)));
        return text.to_string();
    };
    // What follows, without its joining words.
    let mut rest = text[cut..].trim_start_matches([',', ';', '.', ' ']).to_string();
    loop {
        let ws = words(&rest);
        match ws.first() {
            Some((_, e, w)) if LINKS.contains(&bare(w).as_str()) => rest = rest[*e..].trim_start_matches([',', ';', '.', ' ']).to_string(),
            _ => break,
        }
    }
    let rest = rest.trim().to_string();
    debug("early", format!("final \"{}\": started {:?}, passing on \"{}\"", clip(text, 80), st.started, clip(&rest, 80)));
    if rest.trim_matches(['.', '?', '!', ' ']).is_empty() {
        String::new()
    } else {
        format!("then {rest}")
    }
}

/// An utterance ended without a final transcript (closed session): forget it.
pub fn forget(item: &str) {
    states().lock().remove(item);
}
