//! Voice through provider APIs. The app window records the microphone as 16 kHz WAV (only while
//! speech is heard), this module streams it to the chosen speech-to-text model, and partial text
//! is forwarded to the UI as it arrives. Spoken replies use a text-to-speech model when one is
//! available.
use super::{base_url, error_message, short_err, Kind, Spec};
use anyhow::{anyhow, Result};
use base64::Engine;
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::time::Duration;

/// Transcribes WAV audio. `on_delta` receives partial text when the model streams.
pub async fn transcribe(http: &reqwest::Client, s: &Spec, key: &str, model: &str, wav: Vec<u8>, on_delta: impl Fn(&str)) -> Result<String> {
    let base = base_url(s);
    match s.kind {
        Kind::Gemini => {
            let body = json!({
                "contents": [{ "role": "user", "parts": [
                    { "inlineData": { "mimeType": "audio/wav", "data": base64::engine::general_purpose::STANDARD.encode(&wav) } },
                    { "text": "Transcribe this speech exactly, in its own language. Reply with the words only." }
                ]}],
                "generationConfig": { "maxOutputTokens": 512 }
            });
            let resp = http
                .post(format!("{base}/models/{model}:streamGenerateContent?alt=sse"))
                .header("x-goog-api-key", key)
                .json(&body)
                .timeout(Duration::from_secs(60))
                .send()
                .await
                .map_err(|e| anyhow!(short_err(&e)))?;
            sse_text(resp, |v| {
                v.pointer("/candidates/0/content/parts").and_then(Value::as_array).map(|ps| ps.iter().filter_map(|p| p["text"].as_str()).collect::<String>())
            }, &on_delta)
            .await
        }
        _ => {
            let stream = s.id == "openai" && model.contains("transcribe");
            let part = reqwest::multipart::Part::bytes(wav).file_name("speech.wav").mime_str("audio/wav")?;
            let mut form = reqwest::multipart::Form::new().text("model", model.to_string()).part("file", part);
            if stream {
                form = form.text("stream", "true");
            } else {
                form = form.text("response_format", "json");
            }
            let resp = http
                .post(format!("{base}/audio/transcriptions"))
                .bearer_auth(key)
                .multipart(form)
                .timeout(Duration::from_secs(60))
                .send()
                .await
                .map_err(|e| anyhow!(short_err(&e)))?;
            if !resp.status().is_success() {
                let st = resp.status().as_u16();
                return Err(anyhow!("{} {st}: {}", s.name, error_message(&resp.text().await.unwrap_or_default())));
            }
            if stream {
                let mut done: Option<String> = None;
                let text = sse_text(resp, |v| match v["type"].as_str() {
                    Some("transcript.text.delta") => v["delta"].as_str().map(str::to_string),
                    _ => None,
                }, &on_delta)
                .await?;
                if done.is_none() {
                    done = Some(text);
                }
                Ok(done.unwrap_or_default())
            } else {
                let v: Value = resp.json().await?;
                let t = v["text"].as_str().unwrap_or("").trim().to_string();
                on_delta(&t);
                Ok(t)
            }
        }
    }
}

async fn sse_text(resp: reqwest::Response, pick: impl Fn(&Value) -> Option<String>, on_delta: &impl Fn(&str)) -> Result<String> {
    if !resp.status().is_success() {
        let st = resp.status().as_u16();
        return Err(anyhow!("{st}: {}", error_message(&resp.text().await.unwrap_or_default())));
    }
    let mut out = String::new();
    let mut buf: Vec<u8> = Vec::new();
    let mut bytes = resp.bytes_stream();
    while let Some(chunk) = bytes.next().await {
        buf.extend_from_slice(&chunk.map_err(|e| anyhow!(short_err(&e)))?);
        while let Some(pos) = buf.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = buf.drain(..=pos).collect();
            let line = String::from_utf8_lossy(&line);
            if let Some(d) = line.trim().strip_prefix("data:") {
                if let Ok(v) = serde_json::from_str::<Value>(d.trim()) {
                    if let Some(t) = pick(&v) {
                        out.push_str(&t);
                        on_delta(&out);
                    }
                }
            }
        }
    }
    Ok(out.trim().to_string())
}

/// Starts a text-to-speech request and returns the streaming response (MP3).
pub async fn speak(http: &reqwest::Client, s: &Spec, key: &str, model: &str, text: &str) -> Result<reqwest::Response> {
    let base = base_url(s);
    let resp = http
        .post(format!("{base}/audio/speech"))
        .bearer_auth(key)
        .json(&json!({ "model": model, "input": crate::util::clip(text, 1500), "voice": "alloy", "response_format": "mp3" }))
        .timeout(Duration::from_secs(60))
        .send()
        .await
        .map_err(|e| anyhow!(short_err(&e)))?;
    if !resp.status().is_success() {
        let st = resp.status().as_u16();
        return Err(anyhow!("{} {st}: {}", s.name, error_message(&resp.text().await.unwrap_or_default())));
    }
    Ok(resp)
}
