//! UI Automation on its own COM thread: a numbered table of on-screen controls, actions on a
//! control without moving the pointer, and the control under a point (for the safety gate).
//! Password fields are listed by role only; their names and values are never read.
use super::sys::{hwnd, Rect};
use serde::Serialize;
use std::sync::mpsc;
use tokio::sync::oneshot;
use windows::core::{Interface, BSTR};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::Foundation::POINT;
use windows::Win32::System::Com::*;
use windows::Win32::UI::Accessibility::*;

pub const MAX_ELEMENTS: usize = 150;

#[derive(Clone, Debug, Serialize)]
pub struct El {
    pub n: usize,
    pub role: String,
    pub name: String,
    pub rect: Rect,
    pub enabled: bool,
    pub password: bool,
}

pub enum ElAction {
    Invoke,
    Focus,
    /// Replace the whole value (fields, editable combo boxes).
    SetValue(String),
    /// Scroll a scrollable control by notches (positive is down).
    Scroll(i32),
}

enum Req {
    Snapshot { hwnd: isize, clip: Rect, reply: oneshot::Sender<Vec<El>> },
    Act { n: usize, action: ElAction, reply: oneshot::Sender<Result<&'static str, String>> },
    AtPoint { x: i32, y: i32, reply: oneshot::Sender<Option<(String, String)>> },
    Read { n: usize, reply: oneshot::Sender<Result<String, String>> },
}

#[derive(Clone)]
pub struct Uia {
    tx: mpsc::Sender<Req>,
}

fn role(ct: i32) -> Option<&'static str> {
    Some(match ct {
        50000 | 50031 => "button",
        50002 => "checkbox",
        50003 => "combobox",
        50004 => "field",
        50005 => "link",
        50006 => "image",
        50007 => "item",
        50011 => "menuitem",
        50013 => "radio",
        50015 => "slider",
        50016 => "spinner",
        50019 => "tab",
        50020 => "text",
        50024 => "treeitem",
        50029 => "row",
        50030 => "document",
        50035 => "header",
        _ => return None,
    })
}

fn interactive(r: &str) -> bool {
    !matches!(r, "text" | "image" | "document" | "header")
}

struct Worker {
    auto: IUIAutomation,
    cache: IUIAutomationCacheRequest,
    cond: IUIAutomationCondition,
    current: Vec<IUIAutomationElement>,
}

impl Worker {
    unsafe fn new() -> windows::core::Result<Self> {
        let auto: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
        let cache = auto.CreateCacheRequest()?;
        for p in [UIA_NamePropertyId, UIA_ControlTypePropertyId, UIA_BoundingRectanglePropertyId, UIA_IsEnabledPropertyId, UIA_IsPasswordPropertyId] {
            cache.AddProperty(p)?;
        }
        let onscreen = auto.CreatePropertyCondition(UIA_IsOffscreenPropertyId, &VARIANT::from(false))?;
        let cond = auto.CreateAndCondition(&auto.ControlViewCondition()?, &onscreen)?;
        Ok(Self { auto, cache, cond, current: Vec::new() })
    }

    unsafe fn snapshot(&mut self, h: isize, clip: Rect) -> Vec<El> {
        self.current.clear();
        let Ok(root) = self.auto.ElementFromHandle(hwnd(h)) else { return Vec::new() };
        let Ok(arr) = root.FindAllBuildCache(TreeScope_Descendants, &self.cond, &self.cache) else { return Vec::new() };
        let len = arr.Length().unwrap_or(0).min(4000);
        let mut rows: Vec<(u8, El, IUIAutomationElement)> = Vec::new();
        for i in 0..len {
            let Ok(e) = arr.GetElement(i) else { continue };
            let ct = e.CachedControlType().map(|c| c.0).unwrap_or(0);
            let Some(r) = role(ct) else { continue };
            let Ok(rc) = e.CachedBoundingRectangle() else { continue };
            let rect = Rect { left: rc.left, top: rc.top, right: rc.right, bottom: rc.bottom };
            if rect.w() < 2 || rect.h() < 2 || rect.intersect(&clip).is_none() {
                continue;
            }
            let password = e.CachedIsPassword().map(|b| b.as_bool()).unwrap_or(false);
            let name = if password { String::new() } else { e.CachedName().map(|b: BSTR| b.to_string()).unwrap_or_default() };
            let name: String = name.split_whitespace().collect::<Vec<_>>().join(" ");
            let enabled = e.CachedIsEnabled().map(|b| b.as_bool()).unwrap_or(true);
            if !interactive(r) && name.is_empty() {
                continue;
            }
            let rank = if interactive(r) && enabled { 0 } else if interactive(r) { 1 } else { 2 };
            rows.push((rank, El { n: 0, role: r.into(), name: crate::util::clip(&name, 80), rect, enabled, password }, e));
        }
        rows.sort_by_key(|(rank, el, _)| (*rank, el.rect.top / 8, el.rect.left));
        rows.truncate(MAX_ELEMENTS);
        let mut out = Vec::with_capacity(rows.len());
        for (i, (_, mut el, e)) in rows.into_iter().enumerate() {
            el.n = i + 1;
            out.push(el);
            self.current.push(e);
        }
        out
    }

    unsafe fn act(&self, n: usize, action: ElAction) -> Result<&'static str, String> {
        let e = self.current.get(n.wrapping_sub(1)).ok_or_else(|| format!("no element #{n} in the current table"))?;
        match action {
            ElAction::Focus => e.SetFocus().map(|_| "focus").map_err(|x| x.to_string()),
            ElAction::SetValue(text) => {
                if e.CurrentIsPassword().map(|b| b.as_bool()).unwrap_or(false) {
                    return Err("password fields are never set".into());
                }
                let p = e.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId).map_err(|_| "the control takes no value".to_string())?;
                if p.CurrentIsReadOnly().map(|b| b.as_bool()).unwrap_or(false) {
                    return Err("the control is read-only".into());
                }
                p.SetValue(&BSTR::from(text.as_str())).map(|_| "set value").map_err(|x| x.to_string())
            }
            ElAction::Scroll(dy) => {
                // The control itself, or the nearest scrollable ancestor (a list item's list).
                let walker = self.auto.ControlViewWalker().map_err(|x| x.to_string())?;
                let mut cur = Some(e.clone());
                for _ in 0..6 {
                    let Some(el) = cur.take() else { break };
                    if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationScrollPattern>(UIA_ScrollPatternId) {
                        if p.CurrentVerticallyScrollable().map(|b| b.as_bool()).unwrap_or(false) {
                            let amount = if dy >= 0 { ScrollAmount_SmallIncrement } else { ScrollAmount_SmallDecrement };
                            for _ in 0..dy.unsigned_abs().clamp(1, 50) {
                                p.Scroll(ScrollAmount_NoAmount, amount).map_err(|x| x.to_string())?;
                            }
                            return Ok("scroll");
                        }
                    }
                    cur = walker.GetParentElement(&el).ok();
                }
                Err("nothing scrollable there".into())
            }
            ElAction::Invoke => {
                if let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) {
                    if p.Invoke().is_ok() {
                        return Ok("invoke");
                    }
                }
                if let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId) {
                    if p.Toggle().is_ok() {
                        return Ok("toggle");
                    }
                }
                if let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId) {
                    if p.Select().is_ok() {
                        return Ok("select");
                    }
                }
                if let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId) {
                    if p.Expand().is_ok() {
                        return Ok("expand");
                    }
                }
                if let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(UIA_LegacyIAccessiblePatternId) {
                    if p.DoDefaultAction().is_ok() {
                        return Ok("default action");
                    }
                }
                Err("the control has no action Windows can run without the pointer".into())
            }
        }
    }

    /// What a control shows right now: its value (fields, displays) or else its name.
    unsafe fn read(&self, n: usize) -> Result<String, String> {
        let e = self.current.get(n.wrapping_sub(1)).ok_or_else(|| format!("no element #{n} in the current table"))?;
        if e.CurrentIsPassword().map(|b| b.as_bool()).unwrap_or(false) {
            return Err("password fields are never read".into());
        }
        if let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) {
            if let Ok(v) = p.CurrentValue() {
                let v = v.to_string();
                if !v.trim().is_empty() {
                    return Ok(crate::util::clip(v.trim(), 400));
                }
            }
        }
        let name = e.CurrentName().map(|b| b.to_string()).map_err(|x| x.to_string())?;
        Ok(crate::util::clip(&name.split_whitespace().collect::<Vec<_>>().join(" "), 400))
    }

    unsafe fn at_point(&self, x: i32, y: i32) -> Option<(String, String)> {
        let e = self.auto.ElementFromPoint(POINT { x, y }).ok()?;
        if e.CurrentIsPassword().map(|b| b.as_bool()).unwrap_or(false) {
            return Some(("field".into(), "(password)".into()));
        }
        let ct = e.CurrentControlType().ok()?.0;
        let name = e.CurrentName().map(|b| b.to_string()).unwrap_or_default();
        let _ = e.cast::<IUIAutomationElement>();
        Some((role(ct).unwrap_or("other").to_string(), name))
    }
}

impl Uia {
    pub fn start() -> Self {
        let (tx, rx) = mpsc::channel::<Req>();
        std::thread::Builder::new()
            .name("jarvis-uia".into())
            .spawn(move || unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                let mut w = match Worker::new() {
                    Ok(w) => w,
                    Err(e) => {
                        crate::util::error("controls", format!("UI Automation unavailable: {e}"));
                        for r in rx {
                            match r {
                                Req::Snapshot { reply, .. } => drop(reply.send(Vec::new())),
                                Req::Act { reply, .. } => drop(reply.send(Err("UI Automation unavailable".into()))),
                                Req::AtPoint { reply, .. } => drop(reply.send(None)),
                                Req::Read { reply, .. } => drop(reply.send(Err("UI Automation unavailable".into()))),
                            }
                        }
                        return;
                    }
                };
                for r in rx {
                    match r {
                        Req::Snapshot { hwnd, clip, reply } => {
                            let t = std::time::Instant::now();
                            let els = w.snapshot(hwnd, clip);
                            crate::util::debug("controls", format!("read {} controls from window {hwnd:#x} in {} ms", els.len(), t.elapsed().as_millis()));
                            let _ = reply.send(els);
                        }
                        Req::Act { n, action, reply } => {
                            let r = w.act(n, action);
                            crate::util::debug("controls", format!("act on #{n}: {r:?}"));
                            let _ = reply.send(r);
                        }
                        Req::AtPoint { x, y, reply } => {
                            let _ = reply.send(w.at_point(x, y));
                        }
                        Req::Read { n, reply } => {
                            let _ = reply.send(w.read(n));
                        }
                    }
                }
            })
            .expect("uia thread");
        Self { tx }
    }

    pub async fn snapshot(&self, hwnd: isize, clip: Rect) -> Vec<El> {
        let (reply, rx) = oneshot::channel();
        if self.tx.send(Req::Snapshot { hwnd, clip, reply }).is_err() {
            return Vec::new();
        }
        tokio::time::timeout(std::time::Duration::from_millis(1500), rx).await.ok().and_then(|r| r.ok()).unwrap_or_default()
    }
    pub async fn act(&self, n: usize, action: ElAction) -> Result<&'static str, String> {
        let (reply, rx) = oneshot::channel();
        self.tx.send(Req::Act { n, action, reply }).map_err(|_| "UI Automation stopped".to_string())?;
        tokio::time::timeout(std::time::Duration::from_millis(3000), rx).await.map_err(|_| "UI Automation timed out".to_string())?.map_err(|_| "UI Automation stopped".to_string())?
    }
    pub async fn read(&self, n: usize) -> Result<String, String> {
        let (reply, rx) = oneshot::channel();
        self.tx.send(Req::Read { n, reply }).map_err(|_| "UI Automation stopped".to_string())?;
        tokio::time::timeout(std::time::Duration::from_millis(800), rx).await.map_err(|_| "UI Automation timed out".to_string())?.map_err(|_| "UI Automation stopped".to_string())?
    }
    pub async fn at_point(&self, x: i32, y: i32) -> Option<(String, String)> {
        let (reply, rx) = oneshot::channel();
        self.tx.send(Req::AtPoint { x, y, reply }).ok()?;
        tokio::time::timeout(std::time::Duration::from_millis(600), rx).await.ok()?.ok()?
    }
}
