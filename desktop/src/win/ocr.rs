//! Text recognition with the Windows built-in OCR engine (`Windows.Media.Ocr`). Offline; uses the
//! language packs the user already has installed.
use crate::win::sys::Rect;
use anyhow::{anyhow, Result};
use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Security::Cryptography::CryptographicBuffer;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};

pub struct Word {
    pub text: String,
    /// Pixels of the input image.
    pub rect: Rect,
}

pub struct Line {
    pub text: String,
    pub rect: Rect,
    pub words: Vec<Word>,
}

/// Makes sure WinRT is usable on this thread; "already initialised" (S_FALSE / mode change) is fine.
fn init_winrt() {
    unsafe {
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
    }
}

/// True when an OCR engine exists for the user's languages.
pub fn available() -> bool {
    init_winrt();
    OcrEngine::TryCreateFromUserProfileLanguages().is_ok()
}

/// Recognises text in a BGRA image (top-down rows, 4 bytes per pixel). Blocking; call from a worker thread.
/// Images larger than the engine's MaxImageDimension are scaled down first and rects scaled back.
pub fn recognize(bgra: &[u8], w: u32, h: u32) -> Result<Vec<Line>> {
    if w == 0 || h == 0 || bgra.len() < (w as usize) * (h as usize) * 4 {
        return Err(anyhow!("OCR input does not match a {w}x{h} BGRA image"));
    }
    init_winrt();
    let engine = OcrEngine::TryCreateFromUserProfileLanguages().map_err(|e| anyhow!("no OCR engine for the user's languages: {e}"))?;
    let max = OcrEngine::MaxImageDimension()?.max(1);

    let scaled;
    let (data, sw, sh) = if w.max(h) > max {
        let f = max as f64 / w.max(h) as f64;
        let (sw, sh) = (((w as f64 * f) as u32).max(1), ((h as f64 * f) as u32).max(1));
        scaled = downscale(bgra, w, h, sw, sh);
        (&scaled[..], sw, sh)
    } else {
        (bgra, w, h)
    };

    let buffer = CryptographicBuffer::CreateFromByteArray(&data[..(sw as usize * sh as usize * 4)])?;
    // Ignore alpha: screen captures often leave the alpha byte at 0.
    let bitmap = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(&buffer, BitmapPixelFormat::Bgra8, sw as i32, sh as i32, BitmapAlphaMode::Ignore)?;
    let result = engine.RecognizeAsync(&bitmap)?.get()?;

    let (kx, ky) = (w as f64 / sw as f64, h as f64 / sh as f64);
    let mut lines = Vec::new();
    for line in result.Lines()? {
        let mut words = Vec::new();
        for word in line.Words()? {
            let r = word.BoundingRect()?;
            let rect = Rect {
                left: (r.X as f64 * kx).floor() as i32,
                top: (r.Y as f64 * ky).floor() as i32,
                right: ((r.X + r.Width) as f64 * kx).ceil() as i32,
                bottom: ((r.Y + r.Height) as f64 * ky).ceil() as i32,
            };
            words.push(Word { text: word.Text()?.to_string(), rect });
        }
        let Some(first) = words.first() else { continue };
        let rect = words.iter().fold(first.rect, |a, w| Rect {
            left: a.left.min(w.rect.left),
            top: a.top.min(w.rect.top),
            right: a.right.max(w.rect.right),
            bottom: a.bottom.max(w.rect.bottom),
        });
        lines.push(Line { text: line.Text()?.to_string(), rect, words });
    }
    Ok(lines)
}

/// Box-filter downscale of a BGRA image (keeps thin text strokes readable, unlike nearest-neighbour).
fn downscale(src: &[u8], w: u32, h: u32, nw: u32, nh: u32) -> Vec<u8> {
    let mut out = vec![0u8; nw as usize * nh as usize * 4];
    for y in 0..nh {
        let (y0, y1) = (y as u64 * h as u64 / nh as u64, ((y as u64 + 1) * h as u64 / nh as u64).max(y as u64 * h as u64 / nh as u64 + 1));
        for x in 0..nw {
            let (x0, x1) = (x as u64 * w as u64 / nw as u64, ((x as u64 + 1) * w as u64 / nw as u64).max(x as u64 * w as u64 / nw as u64 + 1));
            let mut sum = [0u64; 4];
            for sy in y0..y1.min(h as u64) {
                for sx in x0..x1.min(w as u64) {
                    let i = (sy as usize * w as usize + sx as usize) * 4;
                    for c in 0..4 {
                        sum[c] += src[i + c] as u64;
                    }
                }
            }
            let n = ((y1.min(h as u64) - y0) * (x1.min(w as u64) - x0)).max(1);
            let o = (y as usize * nw as usize + x as usize) * 4;
            for c in 0..4 {
                out[o + c] = (sum[c] / n) as u8;
            }
        }
    }
    out
}
