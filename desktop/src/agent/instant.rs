//! Instant commands: common requests handled with no model call. Anything that sounds like a real
//! task ("open Excel and make a chart") goes to the model instead.
use super::dsl::Cmd;
use regex::Regex;

fn re(p: &str) -> Regex {
    Regex::new(p).unwrap()
}

fn press(k: &str) -> Option<Vec<Cmd>> {
    Some(vec![Cmd::Press { keys: k.split('+').map(str::to_string).collect() }])
}

/// Commands for a phrase. `center` is the scroll target in screen coordinates.
pub fn parse(text: &str, center: (f64, f64)) -> Option<Vec<Cmd>> {
    let lower = text.trim().trim_end_matches(['.', '!']).to_lowercase();
    let t = re(r"^(hey |ok |okay )?(jarvis[, ]+)?(please |can you |could you )?").replace(&lower, "").to_string();
    let t = t.trim().trim_end_matches(" please").to_string();
    if t.is_empty() {
        return None;
    }
    let tasky = re(r"\b(and|then|after|before|until|if|so)\b|,").is_match(&t);
    if let Some(c) = re(r"^(open|launch|start) (.+)$").captures(&t) {
        if tasky {
            return None;
        }
        // Keep the original casing for app names and links.
        let target = text.trim().splitn(2, ' ').nth(1).unwrap_or(&c[2]).trim().trim_end_matches(['.', '!']).to_string();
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
    if let Some(c) = re(r"(?i)^(type|write) (.+)$").captures(text.trim().trim_end_matches(['.', '!'])) {
        let body = c[2].trim();
        let quoted = re(r#"^(?:"([^"]*)"|'([^']*)'|“([^”]*)”|‘([^’]*)’)$"#).captures(body);
        let text = match quoted {
            Some(q) => (1..=4).find_map(|i| q.get(i)).map(|m| m.as_str().to_string()),
            None if re(r#"["'“”‘’]|\b(in|into|on|at|to|inside|under|below|above|field|box|window|app)\b"#).is_match(&body.to_lowercase()) => None,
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
    None
}
