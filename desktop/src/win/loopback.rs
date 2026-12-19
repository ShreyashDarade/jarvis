//! Hears what the PC is playing: WASAPI loopback on the default output device, returned as a
//! 16 kHz mono 16-bit WAV ready for a speech-to-text API. Loopback sends no packets while nothing
//! plays, so gaps are filled with silence by elapsed time and the clip keeps its real length.
use anyhow::{anyhow, bail, Result};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Media::Audio::{eConsole, eRender, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, WAVEFORMATEX, WAVEFORMATEXTENSIBLE};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED};

const OUT_RATE: u32 = 16_000;
const SILENT: u32 = 2; // AUDCLNT_BUFFERFLAGS_SILENT

/// Records the default output device's sound for up to `secs` seconds (clamped 0.5..=30), or until `stop` becomes true.
/// Returns a 16 kHz mono 16-bit PCM WAV (complete RIFF header) and the peak level 0.0..=1.0 of what was heard.
/// Silence while nothing plays is kept as silence (WASAPI loopback sends no packets then; fill the gap by elapsed time).
/// Blocking; call from a worker thread.
pub fn record(secs: f32, stop: &AtomicBool) -> Result<(Vec<u8>, f32)> {
    let dur = Duration::from_secs_f32(secs.clamp(0.5, 30.0));
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let dev = en.GetDefaultAudioEndpoint(eRender, eConsole).map_err(|e| anyhow!("no output device: {e}"))?;
        let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
        let fmt = client.GetMixFormat()?;
        let r = capture(&client, fmt, dur, stop);
        CoTaskMemFree(Some(fmt as *const _));
        let (mono, rate, peak) = r?;
        Ok((wav(&resample(&mono, rate)), peak))
    }
}

/// Reads packets until the time is up; returns mono samples at the device rate, that rate and the peak.
unsafe fn capture(client: &IAudioClient, fmt: *mut WAVEFORMATEX, dur: Duration, stop: &AtomicBool) -> Result<(Vec<f32>, u32, f32)> {
    let f = fmt.read_unaligned();
    let (tag, ch, rate, bits) = (f.wFormatTag, f.nChannels as usize, f.nSamplesPerSec, f.wBitsPerSample);
    // WAVE_FORMAT_EXTENSIBLE (0xFFFE) carries the real format in the first word of its sub-format GUID.
    let kind = if tag == 0xFFFE { (fmt as *const WAVEFORMATEXTENSIBLE).read_unaligned().SubFormat.data1 as u16 } else { tag };
    let float = match (kind, bits) {
        (3, 32) => true,
        (1, 16) => false,
        _ => bail!("unsupported output format (tag {kind}, {bits} bit)"),
    };
    if ch == 0 || rate == 0 {
        bail!("output device reports no channels");
    }
    client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, 2_000_000, 0, fmt, None)?;
    let cap: IAudioCaptureClient = client.GetService()?;
    client.Start()?;
    let (mut mono, mut peak) = (Vec::<f32>::new(), 0f32);
    let start = Instant::now();
    let per_sec = rate as f64;
    while !stop.load(Ordering::Relaxed) && start.elapsed() < dur {
        std::thread::sleep(Duration::from_millis(20));
        while cap.GetNextPacketSize()? > 0 {
            let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0u32, 0u32);
            cap.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
            let n = frames as usize;
            // A gap of over 100 ms with no packets was silence: pad it so the clip keeps its timing.
            let due = (start.elapsed().as_secs_f64() * per_sec) as usize;
            if due > mono.len() + n + rate as usize / 10 {
                mono.resize(due - n, 0.0);
            }
            if flags & SILENT != 0 || data.is_null() {
                mono.resize(mono.len() + n, 0.0);
            } else if float {
                for fr in std::slice::from_raw_parts(data as *const f32, n * ch).chunks_exact(ch) {
                    peak = fr.iter().fold(peak, |p, s| p.max(s.abs()));
                    mono.push(fr.iter().sum::<f32>() / ch as f32);
                }
            } else {
                for fr in std::slice::from_raw_parts(data as *const i16, n * ch).chunks_exact(ch) {
                    let v: Vec<f32> = fr.iter().map(|&s| s as f32 / 32768.0).collect();
                    peak = v.iter().fold(peak, |p, s| p.max(s.abs()));
                    mono.push(v.iter().sum::<f32>() / ch as f32);
                }
            }
            cap.ReleaseBuffer(frames)?;
        }
    }
    let _ = client.Stop();
    // Pad trailing silence, or trim the last packet's overshoot, to the time actually recorded.
    mono.resize((start.elapsed().min(dur).as_secs_f64() * per_sec) as usize, 0.0);
    Ok((mono, rate, peak.min(1.0)))
}

/// Linear-interpolation resample to 16 kHz.
fn resample(mono: &[f32], rate: u32) -> Vec<i16> {
    let n = (mono.len() as u64 * OUT_RATE as u64 / rate as u64) as usize;
    let step = rate as f64 / OUT_RATE as f64;
    (0..n)
        .map(|i| {
            let p = i as f64 * step;
            let (a, frac) = (p as usize, (p - p.floor()) as f32);
            let (x, y) = (mono[a], *mono.get(a + 1).unwrap_or(&mono[a]));
            ((x + (y - x) * frac).clamp(-1.0, 1.0) * 32767.0) as i16
        })
        .collect()
}

fn wav(pcm: &[i16]) -> Vec<u8> {
    let bytes = (pcm.len() * 2) as u32;
    let mut w = Vec::with_capacity(44 + bytes as usize);
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(36 + bytes).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&16u32.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes()); // PCM
    w.extend_from_slice(&1u16.to_le_bytes()); // mono
    w.extend_from_slice(&OUT_RATE.to_le_bytes());
    w.extend_from_slice(&(OUT_RATE * 2).to_le_bytes());
    w.extend_from_slice(&2u16.to_le_bytes());
    w.extend_from_slice(&16u16.to_le_bytes());
    w.extend_from_slice(b"data");
    w.extend_from_slice(&bytes.to_le_bytes());
    pcm.iter().for_each(|s| w.extend_from_slice(&s.to_le_bytes()));
    w
}
