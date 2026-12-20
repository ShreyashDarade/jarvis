//! Screen capture: GDI copy of a screen rectangle, downscaled JPEG for the model, a grey
//! thumbnail for change detection. Layered and capture-excluded windows (Jarvis's own) are not
//! in the picture.
use super::sys::Rect;
use anyhow::{anyhow, Result};
use base64::Engine;
use image::codecs::jpeg::JpegEncoder;
use image::{imageops, ExtendedColorType, RgbImage};
use windows::Win32::Graphics::Gdi::*;

pub struct Raw {
    pub bgra: Vec<u8>,
    pub w: u32,
    pub h: u32,
    pub src: Rect,
}

pub fn grab(r: Rect) -> Result<Raw> {
    let (w, h) = (r.w(), r.h());
    if w <= 0 || h <= 0 {
        return Err(anyhow!("empty capture area"));
    }
    unsafe {
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(mem, bmp.into());
        let blt = BitBlt(mem, 0, 0, w, h, Some(screen), r.left, r.top, SRCCOPY);
        let mut bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut buf = vec![0u8; (w * h * 4) as usize];
        let lines = GetDIBits(mem, bmp, 0, h as u32, Some(buf.as_mut_ptr() as *mut _), &mut bi, DIB_RGB_COLORS);
        SelectObject(mem, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        blt.map_err(|e| anyhow!("screen copy failed: {e}"))?;
        if lines == 0 {
            return Err(anyhow!("screen copy returned no lines"));
        }
        Ok(Raw { bgra: buf, w: w as u32, h: h as u32, src: r })
    }
}

/// Grey thumbnail of 64x36 blocks, each the mean of its block (every second pixel), so a small
/// change anywhere, such as a few digits in a display, moves its block's value.
pub fn thumb(raw: &Raw) -> Vec<u8> {
    let (tw, th) = (64u32, 36u32);
    let mut out = Vec::with_capacity((tw * th) as usize);
    for ty in 0..th {
        let (y0, y1) = (ty * raw.h / th, ((ty + 1) * raw.h / th).max(ty * raw.h / th + 1).min(raw.h));
        for tx in 0..tw {
            let (x0, x1) = (tx * raw.w / tw, ((tx + 1) * raw.w / tw).max(tx * raw.w / tw + 1).min(raw.w));
            let (mut sum, mut n) = (0u64, 0u64);
            let mut y = y0;
            while y < y1 {
                let mut x = x0;
                while x < x1 {
                    let i = ((y * raw.w + x) * 4) as usize;
                    sum += (raw.bgra[i + 2] as u64 * 30 + raw.bgra[i + 1] as u64 * 59 + raw.bgra[i] as u64 * 11) / 100;
                    n += 1;
                    x += 2;
                }
                y += 2;
            }
            out.push((sum / n.max(1)) as u8);
        }
    }
    out
}

/// True when any block of two thumbnails differs visibly. A text caret blinking moves a block
/// by a level or two; real changes move it much more.
pub fn changed(a: &[u8], b: &[u8]) -> bool {
    a.len() != b.len() || a.iter().zip(b).any(|(x, y)| (*x as i32 - *y as i32).abs() >= 6)
}

/// Share of thumbnail blocks (0..1) that differ visibly: a popup is a few percent, a new page most of it.
pub fn changed_frac(a: &[u8], b: &[u8]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 1.0;
    }
    a.iter().zip(b).filter(|(x, y)| (**x as i32 - **y as i32).abs() >= 6).count() as f32 / a.len() as f32
}

fn to_rgb(raw: &Raw, crop: Option<Rect>) -> RgbImage {
    let c = crop.unwrap_or(Rect { left: 0, top: 0, right: raw.w as i32, bottom: raw.h as i32 });
    let (cw, ch) = (c.w().max(1) as u32, c.h().max(1) as u32);
    let mut img = RgbImage::new(cw, ch);
    for y in 0..ch {
        let row = ((c.top as u32 + y) * raw.w + c.left as u32) as usize * 4;
        for x in 0..cw {
            let i = row + x as usize * 4;
            img.put_pixel(x, y, image::Rgb([raw.bgra[i + 2], raw.bgra[i + 1], raw.bgra[i]]));
        }
    }
    img
}

/// JPEG, long edge at most `max_edge`. Returns (base64, width, height).
/// The area that differs between two pictures of the same region (padded), in pixel
/// coordinates of the picture; None when they differ in size or barely at all.
pub fn changed_box(a: &Raw, b: &Raw) -> Option<Rect> {
    if a.w != b.w || a.h != b.h || a.bgra.len() != b.bgra.len() {
        return None;
    }
    let (w, h) = (a.w as usize, a.h as usize);
    let (mut l, mut t, mut r, mut btm, mut n) = (usize::MAX, usize::MAX, 0usize, 0usize, 0u32);
    for y in (0..h).step_by(2) {
        for x in (0..w).step_by(2) {
            let i = (y * w + x) * 4;
            let d = (0..3).map(|k| (a.bgra[i + k] as i32 - b.bgra[i + k] as i32).abs()).max().unwrap_or(0);
            if d > 40 {
                n += 1;
                l = l.min(x); t = t.min(y); r = r.max(x); btm = btm.max(y);
            }
        }
    }
    if n < 20 {
        return None;
    }
    let pad = 30i32;
    Some(Rect {
        left: (l as i32 - pad).max(0),
        top: (t as i32 - pad).max(0),
        right: (r as i32 + pad).min(w as i32),
        bottom: (btm as i32 + pad).min(h as i32),
    })
}

pub fn encode(raw: &Raw, crop: Option<Rect>, max_edge: u32, quality: u8) -> Result<(String, u32, u32)> {
    let mut img = to_rgb(raw, crop);
    let (w, h) = img.dimensions();
    let long = w.max(h);
    if long > max_edge {
        let s = max_edge as f32 / long as f32;
        img = imageops::resize(&img, ((w as f32 * s).round() as u32).max(1), ((h as f32 * s).round() as u32).max(1), imageops::FilterType::Triangle);
    }
    let (w, h) = img.dimensions();
    let mut out = Vec::with_capacity(200_000);
    JpegEncoder::new_with_quality(&mut out, quality).encode(img.as_raw(), w, h, ExtendedColorType::Rgb8)?;
    Ok((base64::engine::general_purpose::STANDARD.encode(&out), w, h))
}
