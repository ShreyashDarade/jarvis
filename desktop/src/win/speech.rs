//! On-device speech with Windows' own engines (no network): text-to-speech through WinRT
//! `SpeechSynthesizer` and speech-to-text through the SAPI 5 in-process desktop recogniser.
use anyhow::{anyhow, bail, Context, Result};
use std::ffi::c_void;
use std::time::{Duration, Instant};
use windows::core::{Interface, GUID, HSTRING, IUnknown, PCWSTR, PWSTR};
use windows::Media::SpeechSynthesis::SpeechSynthesizer;
use windows::Storage::Streams::DataReader;
use windows::Win32::Media::Audio::WAVEFORMATEX;
use windows::Win32::Media::Speech::*;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED};

/// SPDFID_WaveFormatEx ({C31ADBAE-527F-4ff5-A230-F62BB61FF70C}); the crate does not export it.
const SPDFID_WAVEFORMATEX: GUID = GUID::from_u128(0xC31ADBAE_527F_4ff5_A230_F62BB61FF70C);

fn init_com() {
    // Ignore "already initialised" (S_FALSE) and "different mode" (RPC_E_CHANGED_MODE).
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
}

/// Names of the installed Windows voices (display names).
pub fn voices() -> Vec<String> {
    init_com();
    let Ok(all) = SpeechSynthesizer::AllVoices() else { return Vec::new() };
    all.into_iter().filter_map(|v| v.DisplayName().ok()).map(|n| n.to_string()).collect()
}

/// Speaks `text` into a complete RIFF WAV (PCM) with the named voice (substring match,
/// case-insensitive) or the default voice. Blocking.
pub fn synthesize(text: &str, voice: Option<&str>) -> Result<Vec<u8>> {
    init_com();
    let synth = SpeechSynthesizer::new().context("speech synthesizer unavailable")?;
    if let Some(want) = voice.map(|v| v.trim().to_lowercase()).filter(|v| !v.is_empty()) {
        let all = SpeechSynthesizer::AllVoices()?;
        if let Some(v) = all.into_iter().find(|v| v.DisplayName().map(|n| n.to_string().to_lowercase().contains(&want)).unwrap_or(false)) {
            synth.SetVoice(&v)?;
        }
    }
    let stream = synth.SynthesizeTextToStreamAsync(&HSTRING::from(text))?.get().context("synthesis failed")?;
    let size = stream.Size()? as u32;
    let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0)?)?;
    reader.LoadAsync(size)?.get()?;
    let mut bytes = vec![0u8; size as usize];
    reader.ReadBytes(&mut bytes)?;
    Ok(bytes)
}

/// Parsed PCM WAV: (channels, sample rate, 16-bit samples).
fn parse_wav(wav: &[u8]) -> Result<(u16, u32, Vec<i16>)> {
    if wav.len() < 12 || &wav[0..4] != b"RIFF" || &wav[8..12] != b"WAVE" {
        bail!("not a RIFF/WAVE file");
    }
    let (mut fmt, mut data) = (None, None);
    let mut i = 12;
    while i + 8 <= wav.len() {
        let size = u32::from_le_bytes(wav[i + 4..i + 8].try_into()?) as usize;
        let body = &wav[i + 8..wav.len().min(i + 8 + size)];
        match &wav[i..i + 4] {
            b"fmt " if body.len() >= 16 => fmt = Some((u16::from_le_bytes([body[0], body[1]]), u16::from_le_bytes([body[2], body[3]]), u32::from_le_bytes(body[4..8].try_into()?), u16::from_le_bytes([body[14], body[15]]))),
            b"data" => data = Some(body),
            _ => {}
        }
        i += 8 + size + (size & 1);
    }
    let (tag, ch, rate, bits) = fmt.ok_or_else(|| anyhow!("WAV has no fmt chunk"))?;
    if (tag != 1 && tag != 0xFFFE) || bits != 16 || ch == 0 {
        bail!("only 16-bit PCM WAV is supported (format {tag}, {bits} bits)");
    }
    let samples = data.ok_or_else(|| anyhow!("WAV has no data chunk"))?.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
    Ok((ch, rate, samples))
}

fn wav_bytes(rate: u32, samples: &[i16]) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&[1, 0, 1, 0]); // PCM, mono
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 2).to_le_bytes());
    out.extend_from_slice(&[2, 0, 16, 0]);
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

/// Converts any 16-bit PCM WAV to 16 kHz mono 16-bit (box-filtered resample), the format
/// `recognize_wav` expects.
pub fn to_16k_mono(wav: &[u8]) -> Result<Vec<u8>> {
    let (ch, rate, samples) = parse_wav(wav)?;
    let mono: Vec<f32> = samples.chunks_exact(ch as usize).map(|f| f.iter().map(|&s| s as f32).sum::<f32>() / ch as f32).collect();
    let out_len = (mono.len() as u64 * 16000 / rate as u64) as usize;
    let step = rate as f64 / 16000.0;
    let out: Vec<i16> = (0..out_len)
        .map(|n| {
            let (a, b) = (n as f64 * step, (n as f64 + 1.0) * step);
            let (i0, i1) = (a as usize, (b.ceil() as usize).min(mono.len()).max(a as usize + 1));
            let span = &mono[i0.min(mono.len() - 1)..i1.min(mono.len())];
            (span.iter().sum::<f32>() / span.len().max(1) as f32).round().clamp(-32768.0, 32767.0) as i16
        })
        .collect();
    Ok(wav_bytes(16000, &out))
}

fn create_recognizer() -> Result<ISpRecognizer> {
    init_com();
    unsafe { CoCreateInstance(&SpInprocRecognizer, None, CLSCTX_ALL) }.map_err(|e| anyhow!("the Windows speech recogniser is not available: {e}"))
}

/// True when an installed on-device recogniser can transcribe audio (no network).
pub fn recognizer_available() -> bool {
    let Ok(rec) = create_recognizer() else { return false };
    // Binding the recogniser to a token and reading the default one's name proves an engine is installed.
    unsafe { rec.GetRecognizer().is_ok() }
}

/// Deletes the temp WAV when dropped.
struct TempFile(std::path::PathBuf);
impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn mask(id: SPEVENTENUM) -> u64 {
    1u64 << id.0
}

/// Transcribes a 16 kHz mono 16-bit PCM WAV on this PC with the SAPI in-process recogniser and a
/// dictation grammar. Blocking; phrases are joined with spaces; empty when nothing was recognised.
pub fn recognize_wav(wav: &[u8]) -> Result<String> {
    let (ch, rate, samples) = parse_wav(wav)?;
    if ch != 1 || rate != 16000 {
        bail!("recognize_wav needs 16 kHz mono audio (got {ch} ch, {rate} Hz); use to_16k_mono first");
    }
    let secs = samples.len() as f64 / 16000.0;
    let tmp = TempFile(std::env::temp_dir().join(format!("jarvis-stt-{}-{}.wav", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0))));
    std::fs::write(&tmp.0, wav).context("cannot write the temporary WAV")?;

    let rec = create_recognizer()?;
    let fmt = WAVEFORMATEX { wFormatTag: 1, nChannels: 1, nSamplesPerSec: 16000, nAvgBytesPerSec: 32000, nBlockAlign: 2, wBitsPerSample: 16, cbSize: 0 };
    let stream: ISpStream = unsafe { CoCreateInstance(&SpStream, None, CLSCTX_ALL) }.map_err(|e| anyhow!("SAPI stream unavailable: {e}"))?;
    let path = HSTRING::from(tmp.0.as_os_str());
    unsafe {
        stream.BindToFile(PCWSTR(path.as_ptr()), SPFM_OPEN_READONLY, Some(&SPDFID_WAVEFORMATEX), Some(&fmt), 0).context("cannot open the audio for recognition")?;
        rec.SetInput(&stream, true).context("cannot feed audio to the recogniser")?;
    }
    let ctx = unsafe { rec.CreateRecoContext() }.context("cannot create a recognition context")?;
    let interest = mask(SPEI_RECOGNITION) | mask(SPEI_END_SR_STREAM) | mask(SPEI_RESERVED1) | mask(SPEI_RESERVED2);
    unsafe {
        ctx.SetNotifyWin32Event()?;
        ctx.SetInterest(interest, interest)?;
        let grammar = ctx.CreateGrammar(1)?;
        grammar.LoadDictation(PCWSTR::null(), SPLO_STATIC).context("the recogniser has no dictation language model")?;
        grammar.SetDictationState(SPRS_ACTIVE)?;
        rec.SetRecoState(SPRST_ACTIVE)?;
    }

    let deadline = Instant::now() + Duration::from_secs_f64(secs + 10.0);
    let mut phrases: Vec<String> = Vec::new();
    let mut done = false;
    while !done && Instant::now() < deadline {
        loop {
            let mut ev = SPEVENT::default();
            let mut fetched = 0u32;
            if unsafe { ctx.GetEvents(1, &mut ev, &mut fetched) }.is_err() || fetched == 0 {
                break;
            }
            let id = ev._bitfield & 0xFFFF;
            if id == SPEI_END_SR_STREAM.0 {
                done = true;
            }
            if id == SPEI_RECOGNITION.0 {
                if let Some(t) = unsafe { result_text(&ev) } {
                    phrases.push(t);
                }
            }
            unsafe { clear_event(&ev) };
        }
        if !done {
            let _ = unsafe { ctx.WaitForNotifyEvent(250) };
        }
    }
    if !done {
        bail!("speech recognition timed out");
    }
    unsafe { let _ = stream.Close(); }
    Ok(phrases.join(" ").trim().to_string())
}

/// Reads the whole recognised phrase from a recognition event's result object.
unsafe fn result_text(ev: &SPEVENT) -> Option<String> {
    if ev.lParam.0 == 0 {
        return None;
    }
    let raw = ev.lParam.0 as *mut c_void;
    let unk = IUnknown::from_raw_borrowed(&raw)?;
    let result = unk.cast::<ISpRecoResult>().ok()?;
    let mut text = PWSTR::null();
    result.GetText(u32::MAX, u32::MAX, true, &mut text, None).ok()?;
    let s = text.to_string().ok();
    CoTaskMemFree(Some(text.0 as *const c_void));
    s.filter(|s| !s.trim().is_empty())
}

/// SpClearEvent: release object/token lParams, free pointer/string lParams.
unsafe fn clear_event(ev: &SPEVENT) {
    if ev.lParam.0 == 0 {
        return;
    }
    let kind = ((ev._bitfield as u32) >> 16) as i32;
    if kind == SPET_LPARAM_IS_OBJECT.0 || kind == SPET_LPARAM_IS_TOKEN.0 {
        drop(IUnknown::from_raw(ev.lParam.0 as *mut c_void));
    } else if kind == SPET_LPARAM_IS_POINTER.0 || kind == SPET_LPARAM_IS_STRING.0 {
        CoTaskMemFree(Some(ev.lParam.0 as *const c_void));
    }
}
