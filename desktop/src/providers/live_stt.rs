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

use crate::agent::instant::is_stop;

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
    let session = json!({ "type": "session.update", "session": { "type": "transcription", "audio": { "input": {
        "format": { "type": "audio/pcm", "rate": 24000 },
        "transcription": { "model": model },
        "turn_detection": turn,
        "noise_reduction": { "type": "near_field" }
    }}}});
    up.send(Message::Text(session.to_string().into())).await?;
    info("voice", format!("listening session open with openai/{model} in {} ms", t0.elapsed().as_millis()));
    app.bus.emit("listening", json!({ "on": true, "model": model }));

    let (tx, mut rx) = mpsc::channel::<Vec<u8>>(256);
    tokio::spawn(async move {
        let mut partial = String::new();
        let mut bytes_sent: u64 = 0;
        let mut speech_at: Option<std::time::Instant> = None;
        let (mut in_speech, mut quiet_since): (bool, Option<std::time::Instant>) = (false, None);
        // Early start: when speech stops and the words heard so far already make a task, it starts
        // then instead of after the final transcript (a few hundred ms sooner). The final words
        // then either match (nothing more to do) or steer the task with the correction.
        let mut early: Option<String> = None;
        loop {
            tokio::select! {
                frame = rx.recv() => match frame {
                    Some(pcm) => {
                        bytes_sent += pcm.len() as u64;
                        // Models without their own end-of-speech detection: speech is a run of
                        // louder frames; a pause of `pause_ms` after it ends the utterance.
                        if local_end {
                            let n = (pcm.len() / 2).max(1);
                            let sum: f64 = pcm.chunks_exact(2).map(|b| { let v = i16::from_le_bytes([b[0], b[1]]) as f64 / 32768.0; v * v }).sum();
                            let rms = (sum / n as f64).sqrt();
                            if rms > 0.012 {
                                if !in_speech {
                                    in_speech = true;
                                    app.speaking.store(true, std::sync::atomic::Ordering::SeqCst);
                                    speech_at = Some(std::time::Instant::now());
                                    partial.clear();
                                    app.bus.emit("listening", json!({ "on": true, "speaking": true }));
                                }
                                quiet_since = None;
                            } else if in_speech {
                                let q = *quiet_since.get_or_insert_with(std::time::Instant::now);
                                if q.elapsed().as_millis() as u64 >= pause_ms {
                                    in_speech = false;
                                    app.speaking.store(false, std::sync::atomic::Ordering::SeqCst);
                                    quiet_since = None;
                                    app.bus.emit("listening", json!({ "on": true, "speaking": false }));
                                    let _ = up.send(Message::Text(json!({ "type": "input_audio_buffer.append", "audio": base64::engine::general_purpose::STANDARD.encode(&pcm) }).to_string().into())).await;
                                    if up.send(Message::Text(json!({ "type": "input_audio_buffer.commit" }).to_string().into())).await.is_err() {
                                        break;
                                    }
                                    continue;
                                }
                            }
                        }
                        let ev = json!({ "type": "input_audio_buffer.append", "audio": base64::engine::general_purpose::STANDARD.encode(&pcm) });
                        if up.send(Message::Text(ev.to_string().into())).await.is_err() {
                            warn("voice", "speech service closed the session");
                            break;
                        }
                    }
                    None => break, // microphone off
                },
                msg = down.next() => {
                    let Some(Ok(msg)) = msg else { warn("voice", "speech service connection ended"); break };
                    let Message::Text(t) = msg else { continue };
                    let Ok(v) = serde_json::from_str::<Value>(&t) else { continue };
                    match v["type"].as_str().unwrap_or("") {
                        "input_audio_buffer.speech_started" => {
                            app.speaking.store(true, std::sync::atomic::Ordering::SeqCst);
                            speech_at = Some(std::time::Instant::now());
                            early = None;
                            app.warm();
                            partial.clear();
                            app.bus.emit("listening", json!({ "on": true, "speaking": true }));
                        }
                        "input_audio_buffer.speech_stopped" => {
                            app.speaking.store(false, std::sync::atomic::Ordering::SeqCst);
                            app.bus.emit("listening", json!({ "on": true, "speaking": false }));
                            let words = partial.trim().to_string();
                            if words.split_whitespace().count() >= 3 && !is_stop(&words) && app.current.lock().is_none() {
                                info("voice", format!("starting early on {} characters heard so far", words.chars().count()));
                                match app.start_task(words.clone(), None, None) {
                                    Ok(_) => early = Some(words),
                                    Err(e) => app.bus.emit("notice", json!({ "text": e })),
                                }
                            }
                        }
                        k if k.ends_with("input_audio_transcription.delta") => {
                            partial.push_str(v["delta"].as_str().unwrap_or(""));
                            app.bus.emit("transcript", json!({ "partial": partial }));
                        }
                        k if k.ends_with("input_audio_transcription.completed") => {
                            let text = v["transcript"].as_str().unwrap_or("").trim().to_string();
                            partial.clear();
                            let spoke = speech_at.take().map(|t| t.elapsed().as_millis() as u64).unwrap_or(0);
                            charge(&app, &model, bytes_sent);
                            bytes_sent = 0;
                            if text.is_empty() {
                                // Sound but no words: say so, so the owner knows to try again.
                                if spoke > 600 {
                                    app.bus.emit("notice", json!({ "text": "Didn't catch that. Say it again." }));
                                }
                                continue;
                            }
                            info("voice", format!("heard {} characters ({} ms after speech began)", text.chars().count(), spoke));
                            app.bus.emit("transcript", json!({ "final": text, "model": model }));
                            if let Some(e) = early.take() {
                                let n = |s: &str| s.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect::<String>();
                                if n(&e) == n(&text) {
                                    info("voice", "final words match the early start");
                                    continue;
                                }
                                if !is_stop(&text) && app.current.lock().is_some() {
                                    info("voice", "final words differ from the early start: steering the task");
                                    if let Some(c) = app.current.lock().as_ref() {
                                        c.shared.steer(format!("Correction, the owner actually said: {text}"));
                                    }
                                    continue;
                                }
                            }
                            // Every sentence is an instruction: it starts, or goes into the to-do list
                            // (a fragment first waits for the rest of its sentence).
                            app.spoken(text);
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
