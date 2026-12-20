//! The command language the model writes: one command per line, executed as soon as the line is
//! complete. Prose, bullets, numbering and code fences are tolerated; unknown lines are ignored.
//! Coordinates are pixels in the attached screenshot (0..1000 for models that prefer a grid).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Left,
    Right,
    Middle,
}

#[derive(Debug, Clone)]
pub enum Cmd {
    Click { x: f64, y: f64, button: Button, count: u8 },
    ClickEl { n: usize, button: Button, count: u8 },
    Move { x: f64, y: f64 },
    Drag { x1: f64, y1: f64, x2: f64, y2: f64 },
    Scroll { x: f64, y: f64, dy: i32, dx: i32 },
    Type { text: String },
    TypeEl { n: usize, text: String },
    FocusEl { n: usize },
    Press { keys: Vec<String> },
    Release,
    Open { target: String },
    Run { command: String },
    Wait { ms: u64 },
    Inspect { x: f64, y: f64, w: f64, h: f64 },
    Say { text: String },
    Note { text: String },
    Point { x: f64, y: f64, label: Option<String> },
    PointEl { n: usize, label: Option<String> },
    Box { x: f64, y: f64, w: f64, h: f64, label: Option<String> },
    Circle { x: f64, y: f64, r: f64, label: Option<String> },
    Arrow { x1: f64, y1: f64, x2: f64, y2: f64, label: Option<String> },
    Label { x: f64, y: f64, text: String },
    Line { x1: f64, y1: f64, x2: f64, y2: f64, label: Option<String> },
    /// Translucent marker over an area.
    Highlight { x: f64, y: f64, w: f64, h: f64, label: Option<String> },
    /// Freehand stroke through the points.
    Pen { pts: Vec<(f64, f64)> },
    Card { x: f64, y: f64, title: String, body: String },
    /// Colour and line width for the drawings that follow.
    Style { color: Option<(u8, u8, u8)>, width: Option<f32>, reset: bool },
    /// Run code in the sandbox (python or powershell); output arrives in Results.
    Code { lang: String, source: String },
    /// Save a named sandbox script as a tool for later.
    ToolMake { name: String, lang: String, source: String, description: String },
    /// Run a saved tool with arguments.
    ToolRun { name: String, args: Vec<String> },
    ToolList,
    /// Hear what the computer is playing for N seconds; the words arrive in Results.
    Listen { secs: f32 },
    /// Read the text on screen (or in an area) with Windows text recognition.
    Ocr { area: Option<(f64, f64, f64, f64)> },
    /// See every display in one picture (all) or just the working one.
    Look { all: bool },
    /// Start a read-only helper agent working on this in parallel.
    Delegate { goal: String },
    /// A note that is only shown when working in this app (the target window's program).
    NoteApp { text: String },
    /// Click the control with this visible name, found again at click time.
    ClickLabel { label: String, button: Button, count: u8 },
    Clear,
    Done { summary: String },
    /// Replace a field's whole value through UI Automation, no pointer or keystrokes.
    SetEl { n: usize, text: String },
    /// Scroll a list or page by its element, without the pointer.
    ScrollEl { n: usize, dy: i32 },
    /// What element #N shows now (arrives with the next turn's results).
    ReadEl { n: usize },
    KeyDown { key: String },
    KeyUp { key: String },
    Hold { keys: Vec<String>, ms: u64 },
    /// Paste text through the clipboard: instant for long text; the old clipboard is put back.
    Paste { text: String },
    Sys(Sys),
}

/// Direct Windows control: no pointer, no shell. Titles pick a window by app or title words;
/// without one the current window is meant.
#[derive(Debug, Clone)]
pub enum Sys {
    WinList,
    WinFocus { title: String },
    WinState { op: crate::win::control::WinOp, title: Option<String> },
    WinPlace { pos: Option<(i32, i32)>, size: Option<(i32, i32)>, title: Option<String> },
    WinSnap { dir: String, title: Option<String> },
    ShowDesktop,
    ClipGet,
    ClipSet { text: String },
    FileList { path: String },
    FileRead { path: String },
    FileWrite { path: String, text: String, append: bool },
    FileMkdir { path: String },
    FileCopy { from: String, to: String },
    FileMove { from: String, to: String },
    FileDelete { path: String },
    FileFind { root: String, pattern: String },
    FileReveal { path: String },
    Volume { v: crate::win::control::Vol },
    Processes,
    Kill { name: String },
    Lock,
    Info,
}

impl Sys {
    /// Only reads: its text goes back to the model as a result.
    pub fn reads(&self) -> bool {
        matches!(self, Sys::WinList | Sys::ClipGet | Sys::FileList { .. } | Sys::FileRead { .. } | Sys::FileFind { .. } | Sys::Processes | Sys::Info)
            || matches!(self, Sys::Volume { v: crate::win::control::Vol::Get })
    }
}

impl Cmd {
    /// Changes something on the computer (as opposed to looking, drawing or talking).
    pub fn acts(&self) -> bool {
        matches!(
            self,
            Cmd::Click { .. } | Cmd::ClickEl { .. } | Cmd::ClickLabel { .. } | Cmd::Code { .. } | Cmd::ToolMake { .. } | Cmd::ToolRun { .. } | Cmd::Drag { .. } | Cmd::Scroll { .. } | Cmd::Type { .. } | Cmd::TypeEl { .. } | Cmd::FocusEl { .. } | Cmd::Press { .. } | Cmd::Open { .. } | Cmd::Run { .. } | Cmd::Move { .. }
            | Cmd::SetEl { .. } | Cmd::ScrollEl { .. } | Cmd::KeyDown { .. } | Cmd::KeyUp { .. } | Cmd::Hold { .. } | Cmd::Paste { .. }
        ) || matches!(self, Cmd::Sys(s) if !s.reads())
    }
    /// Changes the screen enough that the rest of this turn's plan is probably stale. Maximising,
    /// restoring or snapping the bound window keeps its controls, and Jarvis checks the result
    /// itself, so those do not end the turn.
    pub fn big_change(&self) -> bool {
        matches!(self, Cmd::Open { .. } | Cmd::Run { .. })
            || matches!(self, Cmd::Sys(Sys::WinFocus { .. } | Sys::ShowDesktop | Sys::FileReveal { .. } | Sys::Lock))
            || matches!(self, Cmd::Sys(Sys::WinState { op: crate::win::control::WinOp::Close | crate::win::control::WinOp::Minimize, .. }))
    }
    /// Aims at a place on the last screenshot: an element number or coordinates. After the screen
    /// changes, such a line may hit the wrong thing.
    pub fn positional(&self) -> bool {
        matches!(self, Cmd::Click { .. } | Cmd::ClickEl { .. } | Cmd::Move { .. } | Cmd::Drag { .. } | Cmd::Scroll { .. } | Cmd::TypeEl { .. }
            | Cmd::FocusEl { .. } | Cmd::SetEl { .. } | Cmd::ScrollEl { .. } | Cmd::ReadEl { .. } | Cmd::PointEl { .. })
    }
    /// Changes what is on screen enough that element numbers and coordinates from before may now
    /// point elsewhere: a big change, or a key that closes, switches, submits or reloads
    /// (anything with Ctrl, Alt or Win; Enter, Esc, Tab, F5).
    pub fn reshapes(&self) -> bool {
        self.big_change()
            || match self {
                Cmd::Press { keys } => keys.iter().any(|k| {
                    let k = k.to_lowercase();
                    k.contains("ctrl") || k.contains("control") || k.contains("alt") || k.contains("win") || k.contains("cmd")
                        || matches!(k.as_str(), "enter" | "return" | "esc" | "escape" | "tab" | "f5")
                }),
                _ => false,
            }
    }
    /// Acts on what is on screen, so the next turn needs a fresh look. File, clipboard and volume
    /// commands change nothing visible: after them the screen need not be watched or re-sent.
    pub fn on_screen(&self) -> bool {
        self.acts()
            && !matches!(self, Cmd::Code { .. } | Cmd::ToolMake { .. } | Cmd::ToolRun { .. })
            && !matches!(self, Cmd::Sys(Sys::ClipSet { .. } | Sys::FileWrite { .. } | Sys::FileMkdir { .. } | Sys::FileCopy { .. } | Sys::FileMove { .. } | Sys::FileDelete { .. } | Sys::Volume { .. }))
    }
}

fn tokens(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            Some(q) => {
                // Windows paths are full of backslashes, so only \" and \\ are escapes here;
                // \n and \t become line breaks and tabs later, only in text being typed or written.
                if c == '\\' && matches!(chars.peek(), Some('"') | Some('\\')) {
                    cur.push(chars.next().unwrap());
                } else if c == q || (q == '“' && c == '”') {
                    out.push(std::mem::take(&mut cur));
                    quote = None;
                } else {
                    cur.push(c);
                }
            }
            None => match c {
                '"' | '“' => {
                    if !cur.is_empty() {
                        out.push(std::mem::take(&mut cur));
                    }
                    quote = Some(c);
                }
                ' ' | '\t' | ',' | '(' | ')' => {
                    if !cur.is_empty() {
                        out.push(std::mem::take(&mut cur));
                    }
                }
                _ => cur.push(c),
            },
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn num(t: Option<&String>) -> Result<f64, String> {
    let t = t.ok_or("missing number")?;
    let t = t.trim_start_matches(|c: char| c.is_alphabetic() || c == '=').trim_end_matches("px");
    t.parse::<f64>().map_err(|_| format!("not a number: {t}"))
}

fn el(t: Option<&String>) -> Option<usize> {
    t.and_then(|s| s.strip_prefix('#')).and_then(|n| n.parse().ok())
}

fn button(t: Option<&String>) -> Button {
    match t.map(|s| s.to_lowercase()).as_deref() {
        Some("right") => Button::Right,
        Some("middle") => Button::Middle,
        _ => Button::Left,
    }
}

fn rest_label(t: &[String], from: usize) -> Option<String> {
    let s = t.get(from..).map(|v| v.join(" ")).unwrap_or_default();
    let s = s.trim().to_string();
    (!s.is_empty()).then_some(s)
}

const VERBS: &[&str] = &[
    "click", "rightclick", "right_click", "double", "doubleclick", "double_click", "triple", "move", "hover", "drag", "scroll", "type", "press", "key", "hotkey",
    "release", "open", "launch", "run", "wait", "sleep", "inspect", "zoom", "say", "note", "point", "box", "highlight", "circle", "arrow", "label", "clear", "done", "focus",
    "line", "pen", "draw", "card", "style", "delegate", "helper", "code", "python", "powershell", "tool", "tools", "listen", "hear", "ocr", "look",
    "set", "read", "keydown", "keyup", "hold", "paste", "window", "win", "clip", "clipboard", "file", "files", "volume", "processes", "kill", "lock", "sysinfo", "system",
];

fn title_at(a: &[String], from: usize) -> Option<String> {
    rest_label(a, from)
}

fn need(a: &[String], i: usize, what: &str) -> Result<String, String> {
    a.get(i).filter(|s| !s.trim().is_empty()).cloned().ok_or_else(|| format!("needs {what}"))
}

fn parse_window(a: &[String]) -> Result<Cmd, String> {
    use crate::win::control::WinOp;
    let sub = a.first().map(|s| s.to_lowercase()).unwrap_or_default();
    let s = match sub.as_str() {
        "list" | "" => Sys::WinList,
        "focus" | "front" | "activate" | "switch" => Sys::WinFocus { title: title_at(a, 1).ok_or("window focus needs a title or app name")? },
        "min" | "minimize" | "minimise" => Sys::WinState { op: WinOp::Minimize, title: title_at(a, 1) },
        "max" | "maximize" | "maximise" => Sys::WinState { op: WinOp::Maximize, title: title_at(a, 1) },
        "restore" => Sys::WinState { op: WinOp::Restore, title: title_at(a, 1) },
        "close" => Sys::WinState { op: WinOp::Close, title: title_at(a, 1) },
        "move" => Sys::WinPlace { pos: Some((num(a.get(1))? as i32, num(a.get(2))? as i32)), size: None, title: title_at(a, 3) },
        "size" | "resize" => Sys::WinPlace { pos: None, size: Some((num(a.get(1))? as i32, num(a.get(2))? as i32)), title: title_at(a, 3) },
        "place" => Sys::WinPlace { pos: Some((num(a.get(1))? as i32, num(a.get(2))? as i32)), size: Some((num(a.get(3))? as i32, num(a.get(4))? as i32)), title: title_at(a, 5) },
        "snap" => {
            let dir = need(a, 1, "a direction: left, right, up or down")?.to_lowercase();
            if !matches!(dir.as_str(), "left" | "right" | "up" | "down") {
                return Err("snap direction is left, right, up or down".into());
            }
            Sys::WinSnap { dir, title: title_at(a, 2) }
        }
        "desktop" | "showdesktop" => Sys::ShowDesktop,
        other => return Err(format!("unknown window action \"{other}\"")),
    };
    Ok(Cmd::Sys(s))
}

fn parse_file(a: &[String]) -> Result<Cmd, String> {
    let sub = a.first().map(|s| s.to_lowercase()).unwrap_or_default();
    let s = match sub.as_str() {
        "list" | "ls" | "dir" => Sys::FileList { path: a.get(1).cloned().unwrap_or_else(|| "~".into()) },
        "read" | "cat" | "show" => Sys::FileRead { path: need(a, 1, "a path")? },
        "write" | "save" => Sys::FileWrite { path: need(a, 1, "a path")?, text: a.get(2..).map(|v| v.join(" ")).unwrap_or_default(), append: false },
        "append" | "add" => Sys::FileWrite { path: need(a, 1, "a path")?, text: a.get(2..).map(|v| v.join(" ")).unwrap_or_default(), append: true },
        "mkdir" | "newfolder" | "folder" => Sys::FileMkdir { path: need(a, 1, "a path")? },
        "copy" | "cp" => Sys::FileCopy { from: need(a, 1, "a source")?, to: need(a, 2, "a destination")? },
        "move" | "mv" | "rename" => Sys::FileMove { from: need(a, 1, "a source")?, to: need(a, 2, "a destination")? },
        "delete" | "del" | "remove" | "recycle" | "rm" => Sys::FileDelete { path: need(a, 1, "a path")? },
        "find" | "search" => {
            if a.len() >= 3 {
                Sys::FileFind { root: a[1].clone(), pattern: a[2..].join(" ") }
            } else {
                Sys::FileFind { root: "~".into(), pattern: need(a, 1, "a name or pattern")? }
            }
        }
        "reveal" | "locate" => Sys::FileReveal { path: need(a, 1, "a path")? },
        other => return Err(format!("unknown file action \"{other}\"")),
    };
    Ok(Cmd::Sys(s))
}

fn parse_volume(a: &[String]) -> Result<Cmd, String> {
    use crate::win::control::Vol;
    let w = a.first().map(|s| s.to_lowercase().trim_end_matches('%').to_string()).unwrap_or_default();
    let step = a.get(1).and_then(|s| s.trim_end_matches('%').parse::<f32>().ok()).unwrap_or(10.0) / 100.0;
    let v = match w.as_str() {
        "" | "get" | "level" => Vol::Get,
        "up" | "louder" => Vol::Step(step),
        "down" | "quieter" | "lower" => Vol::Step(-step),
        "mute" | "off" => Vol::Mute(true),
        "unmute" | "on" => Vol::Mute(false),
        n => Vol::Set(n.parse::<f32>().map_err(|_| "volume takes 0-100, up, down, mute or unmute")?.clamp(0.0, 100.0) / 100.0),
    };
    Ok(Cmd::Sys(Sys::Volume { v }))
}

fn named_color(t: &str) -> Option<(u8, u8, u8)> {
    let t = t.trim_start_matches("color=").trim_start_matches("colour=");
    if let Some(h) = t.strip_prefix('#').filter(|h| h.len() == 6) {
        let v = u32::from_str_radix(h, 16).ok()?;
        return Some(((v >> 16) as u8, (v >> 8) as u8, v as u8));
    }
    Some(match t {
        "red" => (235, 64, 52),
        "orange" => (245, 140, 30),
        "yellow" => (245, 205, 40),
        "green" => (60, 190, 90),
        "teal" | "cyan" => (25, 211, 197),
        "blue" => (50, 130, 240),
        "pink" | "magenta" => (230, 70, 160),
        "white" => (245, 245, 245),
        "black" => (20, 20, 20),
        _ => return None,
    })
}

/// "\n" and "\t" written by the model inside text meant for typing, pasting or a file.
fn text_escapes(s: String) -> String {
    s.replace("\\r\\n", "\n").replace("\\n", "\n").replace("\\t", "\t")
}

/// None: not a command (prose, blank). Some(Err): a command with bad arguments.
pub fn parse(raw: &str) -> Option<Result<Cmd, String>> {
    let mut line = raw.trim().trim_matches('`').trim();
    line = line.trim_start_matches(|c: char| c == '-' || c == '*' || c == '•' || c == '>').trim();
    if let Some(i) = line.find(|c: char| !(c.is_ascii_digit())) {
        if i > 0 && (line[i..].starts_with(". ") || line[i..].starts_with(") ")) {
            line = line[i + 1..].trim();
        }
    }
    let line = line.trim_end_matches(';').trim();
    if line.is_empty() || line.starts_with("```") || line.starts_with('#') && !line.starts_with("#!") {
        return None;
    }
    let t = tokens(line);
    let verb = t.first()?.to_lowercase();
    if !VERBS.contains(&verb.as_str()) {
        return None;
    }
    let a = &t[1..];
    let r = (|| -> Result<Cmd, String> {
        Ok(match verb.as_str() {
            "click" | "rightclick" | "right_click" | "double" | "doubleclick" | "double_click" | "triple" => {
                let count = match verb.as_str() {
                    "double" | "doubleclick" | "double_click" => 2,
                    "triple" => 3,
                    _ => 1,
                };
                let forced = matches!(verb.as_str(), "rightclick" | "right_click").then_some(Button::Right);
                // click "Save": a label, not coordinates (the first token is not a number or #N).
                if let Some(first) = a.first().filter(|f| !f.starts_with('#') && f.chars().any(char::is_alphabetic) && !f.contains('=') && !f.ends_with("px") && f.parse::<f64>().is_err()) {
                    let (label, b) = match a.last().map(|s| s.to_lowercase()) {
                        Some(l) if a.len() > 1 && (l == "right" || l == "middle") => (a[..a.len() - 1].join(" "), button(a.last())),
                        _ => (a.join(" "), Button::Left),
                    };
                    let _ = first;
                    let label = label.trim().to_string();
                    if label.is_empty() || label.chars().count() > 80 {
                        return Err("click needs X Y, #N or a short control name".into());
                    }
                    return Ok(Cmd::ClickLabel { label, button: forced.unwrap_or(b), count });
                }
                if let Some(n) = el(a.first()) {
                    Cmd::ClickEl { n, button: forced.unwrap_or(button(a.get(1))), count }
                } else {
                    Cmd::Click { x: num(a.first())?, y: num(a.get(1))?, button: forced.unwrap_or(button(a.get(2))), count }
                }
            }
            "move" | "hover" => Cmd::Move { x: num(a.first())?, y: num(a.get(1))? },
            "drag" => Cmd::Drag { x1: num(a.first())?, y1: num(a.get(1))?, x2: num(a.get(2))?, y2: num(a.get(3))? },
            "scroll" => {
                if let Some(n) = el(a.first()) {
                    return Ok(Cmd::ScrollEl { n, dy: (num(a.get(1)).unwrap_or(3.0) as i32).clamp(-50, 50) });
                }
                let (x, y) = (num(a.first())?, num(a.get(1))?);
                let dy = num(a.get(2)).unwrap_or(3.0) as i32;
                let dx = num(a.get(3)).unwrap_or(0.0) as i32;
                Cmd::Scroll { x, y, dy: dy.clamp(-50, 50), dx: dx.clamp(-50, 50) }
            }
            "type" => {
                if let Some(n) = el(a.first()) {
                    Cmd::TypeEl { n, text: a.get(1..).map(|v| v.join(" ")).filter(|s| !s.is_empty()).ok_or("type needs text")? }
                } else {
                    let text = a.join(" ");
                    if text.is_empty() {
                        return Err("type needs text in quotes".into());
                    }
                    if text.chars().count() > 4000 {
                        return Err("text over 4000 characters".into());
                    }
                    Cmd::Type { text }
                }
            }
            "focus" => Cmd::FocusEl { n: el(a.first()).ok_or("focus needs #N")? },
            "press" | "key" | "hotkey" => {
                if let Some(n) = el(a.first()) {
                    return Ok(Cmd::ClickEl { n, button: Button::Left, count: 1 });
                }
                let combo = a.join("+");
                let keys: Vec<String> = combo.split('+').map(|k| k.trim().to_lowercase()).filter(|k| !k.is_empty()).collect();
                if keys.is_empty() {
                    return Err("press needs a key".into());
                }
                Cmd::Press { keys }
            }
            "release" => Cmd::Release,
            "open" | "launch" => Cmd::Open { target: a.join(" ").trim().to_string() }.validate_open()?,
            "run" => Cmd::Run { command: a.join(" ") },
            "wait" | "sleep" => Cmd::Wait { ms: (num(a.first()).unwrap_or(500.0) as u64).clamp(50, 10_000) },
            "inspect" | "zoom" => Cmd::Inspect { x: num(a.first())?, y: num(a.get(1))?, w: num(a.get(2))?, h: num(a.get(3))? },
            "say" => Cmd::Say { text: a.join(" ") },
            "note" => match a.first().map(|s| s.to_lowercase()).as_deref() {
                Some("app") if a.len() > 1 => Cmd::NoteApp { text: a[1..].join(" ") },
                _ => Cmd::Note { text: a.join(" ") },
            },
            "code" => Cmd::Code { lang: need(a, 0, "a language: python or powershell")?.to_lowercase(), source: need(a, 1, "code in quotes")? },
            "python" | "powershell" => Cmd::Code { lang: verb.clone(), source: need(a, 0, "code in quotes")? },
            "tool" | "tools" => match a.first().map(|s| s.to_lowercase()).as_deref() {
                None | Some("list") => Cmd::ToolList,
                Some("make") | Some("new") | Some("save") => Cmd::ToolMake {
                    name: need(a, 1, "a name")?,
                    lang: need(a, 2, "python or powershell")?.to_lowercase(),
                    source: need(a, 3, "the code in quotes")?,
                    description: a.get(4..).map(|v| v.join(" ")).unwrap_or_default(),
                },
                Some(_) => Cmd::ToolRun { name: a[0].clone(), args: a[1..].to_vec() },
            },
            "listen" | "hear" => Cmd::Listen { secs: num(a.first()).unwrap_or(5.0).clamp(1.0, 30.0) as f32 },
            "ocr" => Cmd::Ocr { area: if a.len() >= 4 { Some((num(a.first())?, num(a.get(1))?, num(a.get(2))?, num(a.get(3))?)) } else { None } },
            "look" => Cmd::Look { all: matches!(a.first().map(|s| s.to_lowercase()).as_deref(), Some("all") | Some("everything") | Some("screens") | Some("displays")) },
            "delegate" | "helper" => Cmd::Delegate { goal: need(a, 0, "a goal in quotes")? },
            "point" => {
                if let Some(n) = el(a.first()) {
                    Cmd::PointEl { n, label: rest_label(a, 1) }
                } else {
                    Cmd::Point { x: num(a.first())?, y: num(a.get(1))?, label: rest_label(a, 2) }
                }
            }
            "highlight" => Cmd::Highlight { x: num(a.first())?, y: num(a.get(1))?, w: num(a.get(2))?, h: num(a.get(3))?, label: rest_label(a, 4) },
            "line" => Cmd::Line { x1: num(a.first())?, y1: num(a.get(1))?, x2: num(a.get(2))?, y2: num(a.get(3))?, label: rest_label(a, 4) },
            "pen" | "draw" => {
                let nums: Vec<f64> = a.iter().map(|t| num(Some(t))).collect::<Result<_, _>>()?;
                if nums.len() < 4 || nums.len() % 2 != 0 {
                    return Err("pen needs at least two X Y points".into());
                }
                Cmd::Pen { pts: nums.chunks(2).take(200).map(|c| (c[0], c[1])).collect() }
            }
            "card" => Cmd::Card { x: num(a.first())?, y: num(a.get(1))?, title: need(a, 2, "a title")?, body: a.get(3..).map(|v| v.join(" ")).unwrap_or_default() },
            "style" => {
                let mut color = None;
                let mut width = None;
                let mut reset = false;
                for t in a {
                    let t = t.to_lowercase();
                    if t == "reset" || t == "default" {
                        reset = true;
                    } else if let Some(c) = named_color(&t) {
                        color = Some(c);
                    } else if let Ok(w) = t.trim_start_matches("width=").parse::<f32>() {
                        width = Some(w.clamp(1.0, 12.0));
                    } else {
                        return Err(format!("style takes a colour (red, #ff8800...), a width 1-12 or reset, not {t}"));
                    }
                }
                Cmd::Style { color, width, reset }
            }
            "box" => Cmd::Box { x: num(a.first())?, y: num(a.get(1))?, w: num(a.get(2))?, h: num(a.get(3))?, label: rest_label(a, 4) },
            "circle" => Cmd::Circle { x: num(a.first())?, y: num(a.get(1))?, r: num(a.get(2)).unwrap_or(40.0), label: rest_label(a, 3) },
            "arrow" => Cmd::Arrow { x1: num(a.first())?, y1: num(a.get(1))?, x2: num(a.get(2))?, y2: num(a.get(3))?, label: rest_label(a, 4) },
            "label" => Cmd::Label { x: num(a.first())?, y: num(a.get(1))?, text: rest_label(a, 2).ok_or("label needs text")? },
            "clear" => Cmd::Clear,
            "done" => Cmd::Done { summary: a.join(" ") },
            "set" => Cmd::SetEl { n: el(a.first()).ok_or("set needs #N")?, text: a.get(1..).map(|v| v.join(" ")).unwrap_or_default() },
            "read" => Cmd::ReadEl { n: el(a.first()).ok_or("read needs #N")? },
            "keydown" => Cmd::KeyDown { key: need(a, 0, "a key")?.to_lowercase() },
            "keyup" => Cmd::KeyUp { key: need(a, 0, "a key")?.to_lowercase() },
            "hold" => {
                let keys: Vec<String> = need(a, 0, "a key")?.split('+').map(|k| k.trim().to_lowercase()).filter(|k| !k.is_empty()).collect();
                Cmd::Hold { keys, ms: (num(a.get(1)).unwrap_or(500.0) as u64).clamp(50, 10_000) }
            }
            "paste" => {
                let text = a.join(" ");
                if text.is_empty() {
                    return Err("paste needs text in quotes".into());
                }
                Cmd::Paste { text }
            }
            "window" | "win" => parse_window(a)?,
            "file" | "files" => parse_file(a)?,
            "clip" | "clipboard" => match a.first().map(|s| s.to_lowercase()).as_deref() {
                None | Some("get") | Some("read") => Cmd::Sys(Sys::ClipGet),
                Some("set") | Some("copy") => Cmd::Sys(Sys::ClipSet { text: a.get(1..).map(|v| v.join(" ")).unwrap_or_default() }),
                Some(o) => return Err(format!("clip takes get or set, not {o}")),
            },
            "volume" => parse_volume(a)?,
            "processes" => Cmd::Sys(Sys::Processes),
            "kill" => Cmd::Sys(Sys::Kill { name: need(a, 0, "a program name")? }),
            "lock" => Cmd::Sys(Sys::Lock),
            "sysinfo" | "system" => Cmd::Sys(Sys::Info),
            _ => return Err("unknown command".into()),
        })
    })();
    Some(r.map(|c| match c {
        Cmd::Type { text } => Cmd::Type { text: text_escapes(text) },
        Cmd::TypeEl { n, text } => Cmd::TypeEl { n, text: text_escapes(text) },
        Cmd::SetEl { n, text } => Cmd::SetEl { n, text: text_escapes(text) },
        Cmd::Paste { text } => Cmd::Paste { text: text_escapes(text) },
        Cmd::Sys(Sys::FileWrite { path, text, append }) => Cmd::Sys(Sys::FileWrite { path, text: text_escapes(text), append }),
        Cmd::Sys(Sys::ClipSet { text }) => Cmd::Sys(Sys::ClipSet { text: text_escapes(text) }),
        other => other,
    }))
}

impl Cmd {
    fn validate_open(self) -> Result<Cmd, String> {
        if let Cmd::Open { target } = &self {
            if target.is_empty() {
                return Err("open needs an app name or a link".into());
            }
        }
        Ok(self)
    }
}

/// Splits streamed text into complete lines.
#[derive(Default)]
pub struct Lines {
    buf: String,
}
impl Lines {
    pub fn push(&mut self, text: &str) -> Vec<String> {
        self.buf.push_str(text);
        let mut out = Vec::new();
        while let Some(i) = self.buf.find('\n') {
            let line: String = self.buf.drain(..=i).collect();
            out.push(line.trim_end().to_string());
        }
        out
    }
    pub fn flush(&mut self) -> Option<String> {
        let s = std::mem::take(&mut self.buf);
        (!s.trim().is_empty()).then_some(s)
    }
}
