//! A transparent, click-through, always-on-top window over the whole virtual desktop. It draws the
//! agent cursor, guide shapes and labels, and a status strip while a task runs. It never takes
//! focus and is excluded from Jarvis's own screenshots.
use super::sys::{virtual_rect, Rect};
use crate::util::now_ms;
use std::ffi::c_void;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;
use tiny_skia::{FillRule, Paint, PathBuilder, Pixmap, Stroke, Transform};
use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Debug)]
pub enum Shape {
    Point { x: i32, y: i32 },
    Box { r: Rect },
    Circle { x: i32, y: i32, r: i32 },
    Arrow { x1: i32, y1: i32, x2: i32, y2: i32 },
    Label { x: i32, y: i32 },
    Target { x: i32, y: i32 },
    Line { x1: i32, y1: i32, x2: i32, y2: i32 },
    /// A translucent filled area, like a marker over text.
    Highlight { r: Rect },
    /// A freehand pen stroke through these points.
    Pen { pts: Vec<(i32, i32)> },
    /// A note card: a title and wrapped body text in a panel.
    Card { x: i32, y: i32, title: String, body: String },
}

/// How guide drawings look; the model can restyle them ("style red 5").
#[derive(Clone, Copy, Debug)]
pub struct Style {
    pub color: (u8, u8, u8),
    pub width: f32,
}
impl Default for Style {
    fn default() -> Self {
        Style { color: ACCENT, width: 3.0 }
    }
}

pub enum Ov {
    Add(Shape, Option<String>, u64),
    Clear,
    Cursor(Option<(i32, i32)>),
    Status(Option<String>),
    /// New drawings use this style (existing ones keep theirs).
    Style(Style),
}

#[derive(Clone)]
pub struct Overlay {
    tx: Sender<Ov>,
}

impl Overlay {
    pub fn start() -> Self {
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new().name("jarvis-overlay".into()).spawn(move || run(rx)).expect("overlay thread");
        Self { tx }
    }
    pub fn send(&self, o: Ov) {
        let _ = self.tx.send(o);
    }
    pub fn cursor(&self, p: Option<(i32, i32)>) {
        self.send(Ov::Cursor(p));
    }
    pub fn shape(&self, s: Shape, label: Option<String>, ttl_ms: u64) {
        self.send(Ov::Add(s, label, ttl_ms));
    }
}

const ACCENT: (u8, u8, u8) = (25, 211, 197);
const INK: (u8, u8, u8) = (20, 20, 20);

unsafe extern "system" fn wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if m == WM_NCHITTEST {
        return LRESULT(-1); // HTTRANSPARENT
    }
    DefWindowProcW(h, m, w, l)
}

struct Item {
    shape: Shape,
    label: Option<String>,
    until: u64,
    style: Style,
}

struct Painter {
    font: Option<fontdue::Font>,
}

impl Painter {
    fn paint(c: (u8, u8, u8), a: u8) -> Paint<'static> {
        let mut p = Paint::default();
        p.set_color_rgba8(c.0, c.1, c.2, a);
        p.anti_alias = true;
        p
    }
    fn stroke(pm: &mut Pixmap, path: &tiny_skia::Path, st: Style) {
        let halo = Stroke { width: st.width + 3.0, line_cap: tiny_skia::LineCap::Round, line_join: tiny_skia::LineJoin::Round, ..Default::default() };
        pm.stroke_path(path, &Self::paint(INK, 150), &halo, Transform::identity(), None);
        let s = Stroke { width: st.width, line_cap: tiny_skia::LineCap::Round, line_join: tiny_skia::LineJoin::Round, ..Default::default() };
        pm.stroke_path(path, &Self::paint(st.color, 255), &s, Transform::identity(), None);
    }
    /// Splits text into lines no wider than `max` pixels.
    fn wrap(&self, t: &str, px: f32, max: f32) -> Vec<String> {
        let mut lines = Vec::new();
        let mut cur = String::new();
        for word in t.split_whitespace() {
            let next = if cur.is_empty() { word.to_string() } else { format!("{cur} {word}") };
            if self.text_width(&next, px) > max && !cur.is_empty() {
                lines.push(std::mem::replace(&mut cur, word.to_string()));
            } else {
                cur = next;
            }
        }
        if !cur.is_empty() {
            lines.push(cur);
        }
        lines
    }
    fn card(&self, pm: &mut Pixmap, x: f32, y: f32, title: &str, body: &str, st: Style) {
        let w = 340.0;
        let lines = self.wrap(body, 14.0, w - 28.0);
        let h = 46.0 + lines.len().min(12) as f32 * 20.0 + 10.0;
        let (x, y) = (x.min(pm.width() as f32 - w - 4.0).max(4.0), y.min(pm.height() as f32 - h - 4.0).max(4.0));
        if let Some(r) = tiny_skia::Rect::from_xywh(x, y, w, h) {
            pm.fill_path(&PathBuilder::from_rect(r), &Self::paint(INK, 238), FillRule::Winding, Transform::identity(), None);
        }
        if let Some(bar) = tiny_skia::Rect::from_xywh(x, y, w, 4.0) {
            pm.fill_rect(bar, &Self::paint(st.color, 255), Transform::identity(), None);
        }
        self.text(pm, x + 14.0, y + 30.0, &crate::util::clip(title, 40), 16.0, (255, 255, 255));
        for (i, l) in lines.iter().take(12).enumerate() {
            self.text(pm, x + 14.0, y + 54.0 + i as f32 * 20.0, l, 14.0, (214, 226, 230));
        }
    }
    fn text_width(&self, t: &str, px: f32) -> f32 {
        self.font.as_ref().map_or(t.len() as f32 * px * 0.55, |f| t.chars().map(|c| f.metrics(c, px).advance_width).sum())
    }
    fn text(&self, pm: &mut Pixmap, x: f32, baseline: f32, t: &str, px: f32, col: (u8, u8, u8)) {
        let Some(font) = &self.font else { return };
        let (w, h) = (pm.width() as i32, pm.height() as i32);
        let data = pm.data_mut();
        let mut pen = x;
        for ch in t.chars() {
            let (m, bmp) = font.rasterize(ch, px);
            let gx = pen.round() as i32 + m.xmin;
            let gy = baseline.round() as i32 - m.height as i32 - m.ymin;
            for yy in 0..m.height as i32 {
                for xx in 0..m.width as i32 {
                    let (px_, py_) = (gx + xx, gy + yy);
                    if px_ < 0 || py_ < 0 || px_ >= w || py_ >= h {
                        continue;
                    }
                    let cov = bmp[(yy as usize) * m.width + xx as usize] as u32;
                    if cov == 0 {
                        continue;
                    }
                    let i = ((py_ * w + px_) * 4) as usize;
                    let inv = 255 - cov;
                    data[i] = ((col.0 as u32 * cov + data[i] as u32 * inv) / 255) as u8;
                    data[i + 1] = ((col.1 as u32 * cov + data[i + 1] as u32 * inv) / 255) as u8;
                    data[i + 2] = ((col.2 as u32 * cov + data[i + 2] as u32 * inv) / 255) as u8;
                    data[i + 3] = (cov + data[i + 3] as u32 * inv / 255).min(255) as u8;
                }
            }
            pen += m.advance_width;
        }
    }
    fn chip(&self, pm: &mut Pixmap, x: f32, y: f32, t: &str, accent: bool) {
        let px = 14.0;
        let tw = self.text_width(t, px);
        let (w, h) = (tw + 20.0, 26.0);
        if let Some(r) = tiny_skia::Rect::from_xywh(x, y, w, h) {
            let pb = PathBuilder::from_rect(r);
            pm.fill_path(&pb, &Self::paint(INK, 232), FillRule::Winding, Transform::identity(), None);
            if accent {
                if let Some(bar) = tiny_skia::Rect::from_xywh(x, y, 3.0, h) {
                    pm.fill_rect(bar, &Self::paint(ACCENT, 255), Transform::identity(), None);
                }
            }
        }
        self.text(pm, x + 10.0, y + 18.0, t, px, (240, 246, 248));
    }
}

fn run(rx: Receiver<Ov>) {
    unsafe {
        let v = virtual_rect();
        let inst = GetModuleHandleW(None).ok().map(|m| HINSTANCE(m.0));
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: inst.unwrap_or_default(), lpszClassName: w!("JarvisOverlay"), ..Default::default() };
        RegisterClassW(&wc);
        let ex = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
        let Ok(h) = CreateWindowExW(ex, w!("JarvisOverlay"), w!(""), WS_POPUP, v.left, v.top, v.w(), v.h(), None, None, inst, None) else {
            crate::util::error("overlay", "overlay window could not be created");
            for _ in rx {}
            return;
        };
        let _ = SetWindowDisplayAffinity(h, WDA_EXCLUDEFROMCAPTURE);
        let _ = ShowWindow(h, SW_SHOWNOACTIVATE);

        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: v.w(),
                biHeight: -v.h(),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let Ok(dib) = CreateDIBSection(Some(mem), &bi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            crate::util::error("overlay", "overlay surface could not be created");
            for _ in rx {}
            return;
        };
        SelectObject(mem, dib.into());
        let n = (v.w() * v.h()) as usize;
        let font = ["C:\\Windows\\Fonts\\seguisb.ttf", "C:\\Windows\\Fonts\\segoeui.ttf", "C:\\Windows\\Fonts\\arial.ttf"]
            .iter()
            .find_map(|p| std::fs::read(p).ok())
            .and_then(|b| fontdue::Font::from_bytes(b, fontdue::FontSettings::default()).ok());
        let painter = Painter { font };
        let mut pm = Pixmap::new(v.w() as u32, v.h() as u32).expect("pixmap");
        let mut items: Vec<Item> = Vec::new();
        let mut style = Style::default();
        let mut cursor: Option<(i32, i32)> = None;
        let mut status: Option<String> = None;
        let mut dirty = true;
        let mut was_empty = false;

        loop {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            match rx.recv_timeout(Duration::from_millis(if items.is_empty() { 250 } else { 33 })) {
                Ok(o) => {
                    dirty = true;
                    let mut apply = |o: Ov| match o {
                        Ov::Add(s, l, ttl) => {
                            items.push(Item { shape: s, label: l, until: now_ms() + ttl, style });
                            if items.len() > 60 {
                                items.remove(0);
                            }
                        }
                        Ov::Clear => items.clear(),
                        Ov::Cursor(c) => cursor = c,
                        Ov::Status(s) => status = s,
                        Ov::Style(s) => style = s,
                    };
                    apply(o);
                    while let Ok(o) = rx.try_recv() {
                        apply(o);
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            let t = now_ms();
            let before = items.len();
            items.retain(|i| i.until > t);
            if items.len() != before {
                dirty = true;
            }
            if !dirty {
                continue;
            }
            dirty = false;
            let empty = items.is_empty() && cursor.is_none() && status.is_none();
            if empty && was_empty {
                continue;
            }
            was_empty = empty;
            pm.fill(tiny_skia::Color::TRANSPARENT);
            let off = |x: i32, y: i32| ((x - v.left) as f32, (y - v.top) as f32);
            for it in &items {
                let anchor: (f32, f32);
                match &it.shape {
                    Shape::Point { x, y } | Shape::Target { x, y } => {
                        let (cx, cy) = off(*x, *y);
                        let mut pb = PathBuilder::new();
                        pb.push_circle(cx, cy, 14.0);
                        if let Some(p) = pb.finish() {
                            Painter::stroke(&mut pm, &p, it.style);
                        }
                        let mut pb = PathBuilder::new();
                        pb.push_circle(cx, cy, 3.5);
                        if let Some(p) = pb.finish() {
                            pm.fill_path(&p, &Painter::paint(ACCENT, 255), FillRule::Winding, Transform::identity(), None);
                        }
                        anchor = (cx + 20.0, cy - 13.0);
                    }
                    Shape::Box { r } => {
                        let (x, y) = off(r.left, r.top);
                        if let Some(rr) = tiny_skia::Rect::from_xywh(x, y, r.w() as f32, r.h() as f32) {
                            let p = PathBuilder::from_rect(rr);
                            Painter::stroke(&mut pm, &p, it.style);
                        }
                        anchor = (x, y - 32.0);
                    }
                    Shape::Circle { x, y, r } => {
                        let (cx, cy) = off(*x, *y);
                        let mut pb = PathBuilder::new();
                        pb.push_circle(cx, cy, (*r).max(6) as f32);
                        if let Some(p) = pb.finish() {
                            Painter::stroke(&mut pm, &p, it.style);
                        }
                        anchor = (cx + *r as f32 + 8.0, cy - 13.0);
                    }
                    Shape::Arrow { x1, y1, x2, y2 } => {
                        let (ax, ay) = off(*x1, *y1);
                        let (bx, by) = off(*x2, *y2);
                        let mut pb = PathBuilder::new();
                        pb.move_to(ax, ay);
                        pb.line_to(bx, by);
                        let ang = (by - ay).atan2(bx - ax);
                        for d in [2.6f32, -2.6] {
                            pb.move_to(bx, by);
                            pb.line_to(bx + 16.0 * (ang + d).cos(), by + 16.0 * (ang + d).sin());
                        }
                        if let Some(p) = pb.finish() {
                            Painter::stroke(&mut pm, &p, it.style);
                        }
                        anchor = (ax + 6.0, ay - 32.0);
                    }
                    Shape::Label { x, y } => anchor = off(*x, *y),
                    Shape::Line { x1, y1, x2, y2 } => {
                        let (ax, ay) = off(*x1, *y1);
                        let (bx, by) = off(*x2, *y2);
                        let mut pb = PathBuilder::new();
                        pb.move_to(ax, ay);
                        pb.line_to(bx, by);
                        if let Some(p) = pb.finish() {
                            Painter::stroke(&mut pm, &p, it.style);
                        }
                        anchor = (ax + 6.0, ay - 32.0);
                    }
                    Shape::Highlight { r } => {
                        let (x, y) = off(r.left, r.top);
                        if let Some(rr) = tiny_skia::Rect::from_xywh(x, y, r.w().max(2) as f32, r.h().max(2) as f32) {
                            pm.fill_rect(rr, &Painter::paint(it.style.color, 70), Transform::identity(), None);
                        }
                        anchor = (x, y - 32.0);
                    }
                    Shape::Pen { pts } => {
                        let mut pb = PathBuilder::new();
                        for (k, (px, py)) in pts.iter().enumerate() {
                            let (sx, sy) = off(*px, *py);
                            if k == 0 { pb.move_to(sx, sy) } else { pb.line_to(sx, sy) }
                        }
                        if let Some(p) = pb.finish() {
                            Painter::stroke(&mut pm, &p, it.style);
                        }
                        let (fx, fy) = pts.first().map(|p| off(p.0, p.1)).unwrap_or((0.0, 0.0));
                        anchor = (fx + 6.0, fy - 32.0);
                    }
                    Shape::Card { x, y, title, body } => {
                        let (cx, cy) = off(*x, *y);
                        painter.card(&mut pm, cx, cy, title, body, it.style);
                        anchor = (cx, cy - 32.0);
                    }
                }
                if let Some(l) = &it.label {
                    painter.chip(&mut pm, anchor.0.max(4.0), anchor.1.max(4.0), &crate::util::clip(l, 90), true);
                }
            }
            if let Some((x, y)) = cursor {
                let (cx, cy) = off(x, y);
                let mut pb = PathBuilder::new();
                pb.move_to(cx, cy);
                pb.line_to(cx + 4.0, cy + 19.0);
                pb.line_to(cx + 8.5, cy + 12.5);
                pb.line_to(cx + 16.0, cy + 12.0);
                pb.close();
                if let Some(p) = pb.finish() {
                    pm.fill_path(&p, &Painter::paint(ACCENT, 255), FillRule::Winding, Transform::identity(), None);
                    pm.stroke_path(&p, &Painter::paint(INK, 220), &Stroke { width: 1.6, ..Default::default() }, Transform::identity(), None);
                }
                painter.chip(&mut pm, cx + 16.0, cy + 18.0, "Jarvis", false);
            }
            if let Some(s) = &status {
                let tw = painter.text_width(s, 14.0) + 20.0;
                let x = (v.w() as f32 - tw) / 2.0;
                painter.chip(&mut pm, x, v.h() as f32 - 92.0, s, true);
            }
            // tiny-skia is premultiplied RGBA; the DIB wants premultiplied BGRA.
            let src = pm.data();
            let dst = std::slice::from_raw_parts_mut(bits as *mut u8, n * 4);
            for i in (0..n * 4).step_by(4) {
                dst[i] = src[i + 2];
                dst[i + 1] = src[i + 1];
                dst[i + 2] = src[i];
                dst[i + 3] = src[i + 3];
            }
            let pos = POINT { x: v.left, y: v.top };
            let size = SIZE { cx: v.w(), cy: v.h() };
            let zero = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
            let _ = UpdateLayeredWindow(h, Some(screen), Some(&pos), Some(&size), Some(mem), Some(&zero), COLORREF(0), Some(&blend), ULW_ALPHA);
        }
    }
}
