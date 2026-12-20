//! Streaming speech-to-text: the window sends microphone audio (24 kHz 16-bit mono PCM) over its
//! WebSocket while the owner talks; this relays it to OpenAI's realtime transcription session.
//! The server detects the end of each utterance, so the final words arrive about 0.4 s after the
//! owner stops talking, and the task starts at once. Partial words are shown as they come.
use crate::app::App;
use crate::util::{clip, info, warn};
use anyhow::{anyhow, Result};
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;

/// Models the realtime transcription session accepts.
pub fn supports(provider: &str, model: &str) -> bool {
    provider == "openai" && (model.contains("transcribe") || model == "whisper-1" || model.contains("realtime-whisper"))
}

/// The newest live models do not detect the end of speech themselves; Jarvis does it for them
/// and commits each utterance (speech, then a pause).
fn needs_local_endpoint(model: &str) -> bool {
    model.contains("live-transcribe") || model.contains("realtime-whisper")
}


/// Names the transcriber should know: the installed apps (at most 100, short names first) and
/// the sites people ask for most.
fn vocabulary(app: &App) -> Vec<String> {
    let mut names: Vec<String> = ["Jarvis", "Google", "YouTube", "Chrome", "Paint", "Calculator", "Notepad", "File Explorer", "Task Manager", "Settings"].iter().map(|s| s.to_string()).collect();
    let mut apps: Vec<String> = app.apps.read().iter().map(|a| a.name.trim().to_string())
        .filter(|n| (2..=28).contains(&n.chars().count()) && !n.to_lowercase().contains("uninstall") && !n.to_lowercase().contains("readme") && !n.to_lowercase().contains("help"))
        .collect();
    apps.sort_by_key(|n| n.len());
    for n in apps {
        if names.len() >= 100 { break; }
        if !names.iter().any(|m| m.eq_ignore_ascii_case(&n)) { names.push(n); }
    }
    names
}

/// Opens a session and returns the sender for audio frames. Dropping the sender ends it.
pub async fn start(app: Arc<App>, key: String, model: String) -> Result<mpsc::Sender<Vec<u8>>> {
    let t0 = std::time::Instant::now();
    let mut req = "wss://api.openai.com/v1/realtime?intent=transcription".into_client_request()?;
    req.headers_mut().insert("Authorization", format!("Bearer {key}").parse()?);
    let (ws, _) = tokio::time::timeout(std::time::Duration::from_secs(8), tokio_tungstenite::connect_async(req))
        .await
        .map_err(|_| anyhow!("speech service did not answer in 8 s"))?
        .map_err(|e| anyhow!("speech service: {e}"))?;
    let (mut up, mut down) = ws.split();
    let pause_ms: u64 = if app.settings.read().quick_endpoint { 300 } else { 450 };
    let local_end = match super::caps::get("openai", &model).server_vad { Some(v) => !v, None => needs_local_endpoint(&model) };
    super::caps::learn("openai", &model, |c| c.server_vad = Some(!local_end));
    let turn = if local_end { Value::Null } else { json!({ "type": "server_vad", "threshold": 0.5, "prefix_padding_ms": 300, "silence_duration_ms": pause_ms }) };
    // The words a command to this PC is likely to hold: the installed apps' names and a line on
    // what is being said, so names are heard as names ("Paint", not "paint" the verb's lookalikes).
    // gpt-live-transcribe takes both (checked against the service); other models get the model only.
    let mut transcription = json!({ "model": model });
    if model.contains("live-transcribe") {
        transcription["prompt"] = json!("Spoken commands to Jarvis, an assistant that controls a Windows PC: open apps and websites, search Google or YouTube, click, type, draw in Paint, calculate.");
        transcription["keywords"] = json!(vocabulary(&app));
    }
    let session = json!({ "type": "session.update", "session": { "type": "transcription", "audio": { "input": {
        "format": { "type": "audio/pcm", "rate": 24000 },
        "transcription": transcription,
        "turn_detection": turn,
        "noise_reduction": { "type": "near_field" }
    }}}});
    up.send(Message::Text(session.to_string().into())).await?;
    info("voice", format!("listening session open with openai/{model} in {} ms", t0.elapsed().as_millis()));
    app.bus.emit("listening", json!({ "on": true, "model": model }));

    let (tx, mut rx) = mpsc::channel::<Vec<u8>>(256);
    tokio::spawn(async move {
        let mut partial = String::new();
        // Each utterance's words so far, by its item id: clauses start from these while the
        // owner is still talking (agent/early.rs).
        let mut heard_so_far: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        let mut bytes_sent: u64 = 0;
        let mut speech_at: Option<std::time::Instant> = None;
        let (mut in_speech, mut quiet_since): (bool, Option<std::time::Instant>) = (false, None);
        // Jarvis ends each utterance itself: only speech goes to the service, with the last
        // ~0.3 s before it (so the first word is not clipped). Silence is never sent, so a command
        // after a long quiet is not a long clip, and listening is billed for speech only.
        let mut preroll: std::collections::VecDeque<Vec<u8>> = std::collections::VecDeque::new();
        let mut preroll_bytes = 0usize;
        let mut speech_started = std::time::Instant::now();
        // When the microphone goes off: the last utterance is committed and its words awaited.
        let mut closing: Option<tokio::time::Instant> = None;
        let mut uncommitted = false;
        loop {
            tokio::select! {
                frame = rx.recv(), if closing.is_none() => match frame {
                    Some(pcm) => {
                        if !local_end {
                            bytes_sent += pcm.len() as u64;
                        }
                        // Models without their own end-of-speech detection: speech is a run of
                        // louder frames; a pause of `pause_ms` after it ends the utterance.
                        if local_end {
                            let n = (pcm.len() / 2).max(1);
                            let sum: f64 = pcm.chunks_exact(2).map(|b| { let v = i16::from_le_bytes([b[0], b[1]]) as f64 / 32768.0; v * v }).sum();
                            let rms = (sum / n as f64).sqrt();
                            if rms > 0.012 {
                                if !in_speech {
                                    in_speech = true;
                                    speech_started = std::time::Instant::now();
                                    // The lead-in first, then this frame.
                                    for f in preroll.drain(..) {
                                        bytes_sent += f.len() as u64;
                                        let _ = up.send(Message::Text(json!({ "type": "input_audio_buffer.append", "audio": base64::engine::general_purpose::STANDARD.encode(&f) }).to_string().into())).await;
                                    }
                                    preroll_bytes = 0;
                                    app.speaking.store(true, std::sync::atomic::Ordering::SeqCst);
                                    app.prepare_for_words();
                                    speech_at = Some(std::time::Instant::now());
                                    partial.clear();
                                    app.bus.emit("listening", json!({ "on": true, "speaking": true }));
                                }
                                quiet_since = None;
                            } else if in_speech {
                                let q = *quiet_since.get_or_insert_with(std::time::Instant::now);
                                // A pause ends it; so does 30 s of speech (steady noise must not hold it open).
                                if q.elapsed().as_millis() as u64 >= pause_ms || speech_started.elapsed() > std::time::Duration::from_secs(30) {
                                    in_speech = false;
                                    app.speaking.store(false, std::sync::atomic::Ordering::SeqCst);
                                    quiet_since = None;
                                    app.bus.emit("listening", json!({ "on": true, "speaking": false }));
                                    bytes_sent += pcm.len() as u64;
                                    let _ = up.send(Message::Text(json!({ "type": "input_audio_buffer.append", "audio": base64::engine::general_purpose::STANDARD.encode(&pcm) }).to_string().into())).await;
                                    if up.send(Message::Text(json!({ "type": "input_audio_buffer.commit" }).to_string().into())).await.is_err() {
                                        break;
                                    }
                                    uncommitted = false;
                                    continue;
                                }
                            }
                            if !in_speech {
                                // Not speech: kept only as the next utterance's lead-in.
                                preroll_bytes += pcm.len();
                                preroll.push_back(pcm);
                                while preroll_bytes > 14_400 {
                                    if let Some(f) = preroll.pop_front() { preroll_bytes -= f.len(); } else { break }
                                }
                                continue;
                            }
                            uncommitted = true;
                        }
                        if local_end {
                            bytes_sent += pcm.len() as u64;
                        }
                        let ev = json!({ "type": "input_audio_buffer.append", "audio": base64::engine::general_purpose::STANDARD.encode(&pcm) });
                        if up.send(Message::Text(ev.to_string().into())).await.is_err() {
                            warn("voice", "speech service closed the session");
                            break;
                        }
                    }
                    None => {
                        // Microphone off: what was said last is committed and its words awaited,
                        // so a command spoken just before muting is not lost.
                        app.speaking.store(false, std::sync::atomic::Ordering::SeqCst);
                        if local_end && (in_speech || uncommitted) {
                            in_speech = false;
                            let _ = up.send(Message::Text(json!({ "type": "input_audio_buffer.commit" }).to_string().into())).await;
                            closing = Some(tokio::time::Instant::now() + std::time::Duration::from_millis(2500));
                            continue;
                        }
                        break;
                    }
                },
                _ = async { match closing { Some(d) => tokio::time::sleep_until(d).await, None => std::future::pending().await } } => break,
                msg = down.next() => {
                    let Some(Ok(msg)) = msg else { warn("voice", "speech service connection ended"); break };
                    let Message::Text(t) = msg else { continue };
                    let Ok(v) = serde_json::from_str::<Value>(&t) else { continue };
                    match v["type"].as_str().unwrap_or("") {
                        "input_audio_buffer.speech_started" => {
                            app.speaking.store(true, std::sync::atomic::Ordering::SeqCst);
                            speech_at = Some(std::time::Instant::now());
                            app.prepare_for_words();
                            partial.clear();
                            app.bus.emit("listening", json!({ "on": true, "speaking": true }));
                        }
                        "input_audio_buffer.speech_stopped" => {
                            app.speaking.store(false, std::sync::atomic::Ordering::SeqCst);
                            app.bus.emit("listening", json!({ "on": true, "speaking": false }));
                        }
                        k if k.ends_with("input_audio_transcription.delta") => {
                            let d = v["delta"].as_str().unwrap_or("");
                            partial.push_str(d);
                            app.bus.emit("transcript", json!({ "partial": partial }));
                            if let Some(item) = v["item_id"].as_str() {
                                let so_far = heard_so_far.entry(item.to_string()).or_default();
                                so_far.push_str(d);
                                crate::agent::early::on_partial(&app, item, so_far.trim_start());
                            }
                        }
                        k if k.ends_with("input_audio_transcription.completed") => {
                            let text = v["transcript"].as_str().unwrap_or("").trim().to_string();
                            let item = v["item_id"].as_str().unwrap_or("").to_string();
                            heard_so_far.remove(&item);
                            partial.clear();
                            let spoke = speech_at.take().map(|t| t.elapsed().as_millis() as u64).unwrap_or(0);
                            charge(&app, &model, bytes_sent);
                            bytes_sent = 0;
                            if text.is_empty() {
                                crate::agent::early::forget(&item);
                                // Sound but no words: say so, so the owner knows to try again.
                                if spoke > 600 {
                                    app.bus.emit("notice", json!({ "text": "Didn't catch that. Say it again." }));
                                }
                                continue;
                            }
                            info("voice", format!("heard {} characters ({} ms after speech began)", text.chars().count(), spoke));
                            app.bus.emit("transcript", json!({ "final": text, "model": model }));
                            // Every sentence is an instruction: it starts, or goes into the to-do list
                            // (a fragment first waits for the rest of its sentence).
                            // Clauses that already started while the owner talked are not passed on again.
                            let rest = crate::agent::early::on_final(&item, &text);
                            if !rest.is_empty() {
                                app.spoken(rest);
                            }
                            if closing.is_some() {
                                break;
                            }
                        }
                        "error" => {
                            let m = v["error"]["message"].as_str().unwrap_or("unknown error").to_string();
                            if m.to_lowercase().contains("turn detection is not supported") {
                                // Learned: this model needs Jarvis to end each utterance. The next session does.
                                super::caps::learn("openai", &model, |c| c.server_vad = Some(false));
                                app.bus.emit("notice", json!({ "text": format!("{model} needs Jarvis to detect the end of speech; press the microphone again.") }));
                                break;
                            }
                            warn("voice", format!("speech service error: {}", clip(&m, 200)));
                            app.bus.emit("notice", json!({ "text": format!("Speech: {}", clip(&m, 120)) }));
                        }
                        _ => {}
                    }
                }
            }
        }
        charge(&app, &model, bytes_sent);
        app.speaking.store(false, std::sync::atomic::Ordering::SeqCst);
        let _ = up.close().await;
        info("voice", "listening session closed");
        app.bus.emit("listening", json!({ "on": false }));
    });
    Ok(tx)
}

/// Listening is billed by audio time sent, speech or not.
fn charge(app: &App, model: &str, bytes: u64) {
    if bytes == 0 {
        return;
    }
    let seconds = bytes as f64 / 48_000.0;
    let mut c = app.cost.lock();
    c.audio_s += seconds;
    if let Some(p) = super::stt_price_per_min(model) {
        c.session_usd += p * seconds / 60.0;
    }
}
