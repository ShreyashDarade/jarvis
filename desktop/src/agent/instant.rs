//! Instant commands: common requests handled with no model call. Anything that sounds like a real
//! task ("open Excel and make a chart") goes to the model instead.
use super::dsl::{Cmd, Sys};
use crate::win::control::{Vol, WinOp};
use regex::Regex;

fn re(p: &str) -> Regex {
    Regex::new(p).unwrap()
}

fn press(k: &str) -> Option<Vec<Cmd>> {
    Some(vec![Cmd::Press { keys: k.split('+').map(str::to_string).collect() }])
}

/// Commands for a phrase. `center` is the scroll target in screen coordinates.
pub fn parse(text: &str, center: (f64, f64)) -> Option<Vec<Cmd>> {
    // Questions are requests too ("Can you open Chrome?"): the polite opener and the question mark go.
    let lower = text.trim().trim_end_matches(['.', '!', '?']).to_lowercase();
    let t = re(r"^(hey |ok |okay )?(jarvis[, ]+)?(please |can you |could you |would you |will you |can you please |could you please |go ahead and |i want to |i'd like to )?(please )?").replace(&lower, "").to_string();
    let t = t.trim().trim_end_matches(" please").to_string();
    if t.is_empty() {
        return None;
    }
    let tasky = re(r"\b(and|then|after|before|until|if|so)\b|,").is_match(&t);
    if let Some(c) = re(r"^(open|launch|start) (.+)$").captures(&t) {
        if tasky {
            return None;
        }
        // Keep the original casing for app names and links: the same characters, taken from the
        // original text where the lower-case name sits.
        let orig = text.trim().trim_end_matches(['.', '!', '?']);
        let name = c[2].trim();
        let target = match lower.rfind(name) {
            Some(i) if orig.is_char_boundary(i) && orig.is_char_boundary(i + name.len()) && orig.len() == lower.len() => orig[i..i + name.len()].to_string(),
            _ => name.to_string(),
        };
        return Some(vec![Cmd::Open { target }]);
    }
    if tasky {
        return None;
    }
    if let Some(c) = re(r"^scroll (up|down)( (a bit|a little|a lot|(\d+)( times| notches)?|to the (top|bottom)))?$").captures(&t) {
        if c.get(6).is_some() {
            return press(if &c[1] == "up" { "ctrl+home" } else { "ctrl+end" });
        }
        let n = match c.get(3).map(|m| m.as_str()) {
            Some("a bit") | Some("a little") => 2,
            Some("a lot") => 15,
            _ => c.get(4).and_then(|m| m.as_str().parse().ok()).unwrap_or(5),
        };
        let dy = if &c[1] == "up" { -n } else { n };
        return Some(vec![Cmd::Scroll { x: center.0, y: center.1, dy, dx: 0 }]);
    }
    if let Some(c) = re(r"^(page|go) (up|down)$").captures(&t) {
        return press(if &c[2] == "up" { "pageup" } else { "pagedown" });
    }
    if let Some(c) = re(r"^(press|hit|tap) (.+)$").captures(&t) {
        let keys = c[2].replace(" plus ", "+").replace(' ', "+");
        let keys: Vec<String> = keys.split('+').filter(|k| !k.is_empty()).map(str::to_string).collect();
        if keys.iter().all(|k| crate::win::input::vk_named(k).is_some()) {
            return Some(vec![Cmd::Press { keys }]);
        }
        return None;
    }
    // "type hello world" or "type 'exact text'" types where the cursor is. Anything that names a
    // place or more ("type 'hi' in the search box", "type hi into Notepad") goes to the model,
    // which can find that place.
    // "write ..." usually means a file, a message or an email, so only "type" is taken here.
    if let Some(c) = re(r"(?i)^(type) (.+)$").captures(text.trim().trim_end_matches(['.', '!'])) {
        let body = c[2].trim();
        let quoted = re(r#"^(?:"([^"]*)"|'([^']*)'|“([^”]*)”|‘([^’]*)’)$"#).captures(body);
        let text = match quoted {
            Some(q) => (1..=4).find_map(|i| q.get(i)).map(|m| m.as_str().to_string()),
            None if re(r#"["'“”‘’\\/:]|\b(in|into|on|at|to|inside|under|below|above|field|box|window|app|file|folder|document|containing|then|and then)\b"#).is_match(&body.to_lowercase()) => None,
            None => Some(body.to_string()),
        };
        if let Some(text) = text.filter(|t| !t.is_empty() && t.split_whitespace().count() <= 40) {
            return Some(vec![Cmd::Type { text }]);
        }
        return None;
    }
    let map: &[(&str, &str)] = &[
        (r"^(next|switch) tab$", "ctrl+tab"),
        (r"^(previous|prev|last) tab$", "ctrl+shift+tab"),
        (r"^(new|open a new) tab$", "ctrl+t"),
        (r"^close (this |the )?tab$", "ctrl+w"),
        (r"^(reload|refresh)( the page| this page)?$", "f5"),
        (r"^(go )?back$", "alt+left"),
        (r"^(go )?forward$", "alt+right"),
        (r"^undo( that)?$", "ctrl+z"),
        (r"^redo( that)?$", "ctrl+y"),
        (r"^copy( that| this)?$", "ctrl+c"),
        (r"^paste( it| that)?$", "ctrl+v"),
        (r"^select all$", "ctrl+a"),
        (r"^save( it| this| the file)?$", "ctrl+s"),
        (r"^zoom in$", "ctrl+="),
        (r"^zoom out$", "ctrl+-"),
        (r"^(reset zoom|actual size)$", "ctrl+0"),
        (r"^(find|search) (on |in )?(this |the )?page$", "ctrl+f"),
        (r"^(mute|unmute)( the)?( sound| volume)?$", "mute"),
        (r"^(turn )?volume up$", "volumeup"),
        (r"^(turn )?volume down$", "volumedown"),
        (r"^(play|pause)( the)?( music| video)?$", "playpause"),
        (r"^full ?screen$", "f11"),
        (r"^show (the )?desktop$", "win+d"),
        (r"^minimi[sz]e( this| the window)?$", "win+down"),
    ];
    for (p, k) in map {
        if re(p).is_match(&t) {
            return press(k);
        }
    }
    // Windows by name. Jarvis checks the result itself, so none of these needs a model.
    let vague = |n: &str| matches!(n, "it" | "this" | "that" | "window" | "the window" | "this window" | "all" | "everything") || n.contains("tab");
    if let Some(c) = re(r"^snap (it |this |this window |the window )?(to )?(the )?(left|right)( half| side)?$").captures(&t) {
        return Some(vec![Cmd::Sys(Sys::WinSnap { dir: c[4].to_string(), title: None })]);
    }
    if let Some(c) = re(r"^snap (the )?(.+?)( window)? (to )?(the )?(left|right)( half| side)?$").captures(&t) {
        if !vague(&c[2]) {
            return Some(vec![Cmd::Sys(Sys::WinSnap { dir: c[6].to_string(), title: Some(c[2].to_string()) })]);
        }
    }
    if let Some(c) = re(r"^(maximi[sz]e|minimi[sz]e|restore|close) (the )?(.+?)( window| app)?$").captures(&t) {
        if !vague(&c[3]) {
            let op = match &c[1][..3] { "max" => WinOp::Maximize, "min" => WinOp::Minimize, "res" => WinOp::Restore, _ => WinOp::Close };
            return Some(vec![Cmd::Sys(Sys::WinState { op, title: Some(c[3].to_string()) })]);
        }
    }
    if let Some(c) = re(r"^(switch to|focus on|focus|bring up) (the )?(.+?)( window| app)?$").captures(&t) {
        if !vague(&c[3]) && !c[3].contains('.') {
            return Some(vec![Cmd::Sys(Sys::WinFocus { title: c[3].to_string() })]);
        }
    }
    if let Some(c) = re(r"^(set |turn |change )?(the )?(volume|sound) (to |at )?(\d{1,3})( ?%| percent)?$").captures(&t) {
        let n: f32 = c[5].parse().ok()?;
        return Some(vec![Cmd::Sys(Sys::Volume { v: Vol::Set(n.clamp(0.0, 100.0) / 100.0) })]);
    }
    if re(r"^(what('s| is) (the )?|check (the )?|get (the )?)?(current )?(volume|sound level|volume level)\??$").is_match(&t) {
        return Some(vec![Cmd::Sys(Sys::Volume { v: Vol::Get })]);
    }
    if re(r"^lock (the |my )?(pc|computer|screen|laptop|windows)$").is_match(&t) {
        return Some(vec![Cmd::Sys(Sys::Lock)]);
    }
    None
}

/// "click Save", "press the Equals button", "tap 'Sign in'": the label of one control. Jarvis
/// clicks it without a model when exactly one enabled control in the window has that name.
pub fn click_label(text: &str) -> Option<String> {
    let t = text.trim().trim_end_matches(['.', '!']);
    let t = re(r"(?i)^(hey |ok |okay )?(jarvis[, ]+)?(please |can you |could you )?").replace(t, "").to_string();
    let c = re(r#"(?i)^(?:click|press|tap|hit|select)(?: on)? (?:the )?["'“‘]?(.+?)["'”’]?(?: button| link| tab| option| item| menu)?$"#).captures(t.trim())?;
    let label = c[1].trim().to_string();
    let words = label.split_whitespace().count();
    if label.is_empty() || words > 6 || re(r"\b(and|then|after|before|if|until)\b|,").is_match(&label.to_lowercase()) {
        return None;
    }
    Some(label)
}

/// Words that stop the running task instead of starting or steering one ("stop", "cancel that",
/// "never mind"), typed or spoken.
pub fn is_stop(text: &str) -> bool {
    let t: String = text.to_lowercase().chars().filter(|c| c.is_alphanumeric() || c.is_whitespace()).collect();
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    matches!(
        t.as_str(),
        "stop" | "stop it" | "stop now" | "stop that" | "please stop" | "stop please" | "cancel" | "cancel that" | "cancel it" | "jarvis stop" | "stop jarvis"
            | "abort" | "halt" | "never mind" | "nevermind" | "forget it"
    )
}
