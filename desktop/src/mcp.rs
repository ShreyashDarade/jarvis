//! Other agents drive Jarvis over the Model Context Protocol.
//! - HTTP: `POST /mcp` on the local API (loopback, per-launch token as `Authorization: Bearer`).
//! - stdio: `Jarvis.exe --mcp` relays JSON-RPC lines from stdin to the running Jarvis, so MCP
//!   clients that start servers as programs (Claude Code, editors) can use it with no token setup.
//! Tasks run under the same one-time setup policy and safety gate as tasks typed by the owner.
use crate::app::App;
use serde_json::{json, Value};
use std::sync::Arc;

const PROTOCOL: &str = "2025-06-18";

fn tools() -> Value {
    json!([
        { "name": "jarvis_do", "description": "Ask Jarvis to do a task on this Windows PC (it sees the screen and uses apps, files and windows). Waits for the result unless wait_seconds is 0.",
          "inputSchema": { "type": "object", "properties": {
              "task": { "type": "string", "description": "What to do, in plain words" },
              "wait_seconds": { "type": "integer", "minimum": 0, "maximum": 600, "description": "How long to wait for the result (default 180)" } },
            "required": ["task"] } },
        { "name": "jarvis_status", "description": "What Jarvis is doing now: running task, queue, models, spend.", "inputSchema": { "type": "object", "properties": {} } },
        { "name": "jarvis_stop", "description": "Stop the running task.", "inputSchema": { "type": "object", "properties": {} } },
        { "name": "jarvis_history", "description": "Recent tasks with their outcomes.", "inputSchema": { "type": "object", "properties": { "query": { "type": "string" }, "limit": { "type": "integer" } } } }
    ])
}

fn text(t: impl Into<String>, error: bool) -> Value {
    json!({ "content": [ { "type": "text", "text": t.into() } ], "isError": error })
}

/// Handles one JSON-RPC message. None for notifications (no reply).
pub async fn handle(app: &Arc<App>, msg: Value) -> Option<Value> {
    let id = msg.get("id").cloned();
    let method = msg["method"].as_str().unwrap_or("");
    id.as_ref()?;
    crate::util::info("mcp", format!("{method}"));
    let result = match method {
        "initialize" => json!({
            "protocolVersion": msg["params"]["protocolVersion"].as_str().unwrap_or(PROTOCOL),
            "capabilities": { "tools": { "listChanged": false } },
            "serverInfo": { "name": "jarvis", "title": "Jarvis for Windows", "version": crate::app::VERSION },
            "instructions": "Jarvis operates this Windows PC for its owner. Use jarvis_do with a plain-language task; it answers with what it did."
        }),
        "ping" => json!({}),
        "tools/list" => json!({ "tools": tools() }),
        "tools/call" => call(app, &msg["params"]["name"], &msg["params"]["arguments"]).await,
        _ => return Some(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": format!("unknown method {method}") } })),
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

async fn call(app: &Arc<App>, name: &Value, args: &Value) -> Value {
    match name.as_str().unwrap_or("") {
        "jarvis_do" => {
            let task = args["task"].as_str().unwrap_or("").trim().to_string();
            if task.is_empty() {
                return text("task is empty", true);
            }
            let wait = args["wait_seconds"].as_u64().unwrap_or(180).min(600);
            let mut sub = app.bus.subscribe();
            let started = match app.enqueue(task.clone()).await {
                Ok(v) => v,
                Err(e) => return text(e, true),
            };
            let Some(run) = started["run"].as_str().map(String::from) else {
                return text(format!("Jarvis is busy; the task is queued ({}).", started), false);
            };
            if wait == 0 {
                return text(format!("started {run}"), false);
            }
            let mut said: Vec<String> = Vec::new();
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(wait);
            loop {
                let m = tokio::time::timeout_at(deadline, sub.recv()).await;
                let Ok(Ok(m)) = m else { return text(format!("{run} still running after {wait} s; ask jarvis_status later"), false) };
                let Ok(v) = serde_json::from_str::<Value>(&m) else { continue };
                if v["data"]["run"].as_str() != Some(run.as_str()) {
                    continue;
                }
                match v["type"].as_str() {
                    Some("say") => said.push(v["data"]["text"].as_str().unwrap_or("").to_string()),
                    Some("run_end") => {
                        let d = &v["data"];
                        let status = d["status"].as_str().unwrap_or("");
                        let mut out = format!("{status}: {}", d["summary"].as_str().unwrap_or(""));
                        if !said.is_empty() {
                            out.push_str(&format!("\nJarvis said: {}", said.join(" ")));
                        }
                        out.push_str(&format!("\n({:.1} s, {} turns)", d["seconds"].as_f64().unwrap_or(0.0), d["turns"]));
                        return text(out, status != "done");
                    }
                    _ => {}
                }
            }
        }
        "jarvis_status" => {
            let s = app.state_json();
            text(serde_json::to_string_pretty(&json!({
                "running": s["running"], "queue": s["queue"], "acting_model": s["role_labels"]["actor"]["model"],
                "session_usd": s["cost"]["session_usd"], "mode": s["settings"]["mode"], "setup_done": !s["setup"].is_null()
            })).unwrap_or_default(), false)
        }
        "jarvis_stop" => text(if app.stop_task("stopped over MCP") { "stopped" } else { "nothing was running" }, false),
        "jarvis_history" => {
            let h = crate::agent::memory::history(args["query"].as_str().unwrap_or(""), args["limit"].as_u64().unwrap_or(10).min(50) as usize);
            text(h.iter().map(|e| format!("{} [{}] {} -> {}", e.id, e.status, crate::util::clip(&e.text, 80), crate::util::clip(&e.summary, 120))).collect::<Vec<_>>().join("\n"), false)
        }
        other => text(format!("unknown tool {other}"), true),
    }
}

/// `Jarvis.exe --mcp`: relays stdin JSON-RPC lines to the running Jarvis and prints the replies.
pub fn stdio_bridge() {
    use std::io::{BufRead, Write};
    let rt_file = crate::util::data_dir().join("runtime.json");
    let info: Value = std::fs::read_to_string(&rt_file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    let (port, token) = (info["port"].as_u64().unwrap_or(0), info["token"].as_str().unwrap_or("").to_string());
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let http = reqwest::Client::new();
    let stdin = std::io::stdin();
    let mut out = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
        let id = msg.get("id").cloned();
        let reply = rt.block_on(async {
            if port == 0 {
                return Err("Jarvis is not running; start Jarvis first".to_string());
            }
            let r = http
                .post(format!("http://127.0.0.1:{port}/mcp"))
                .bearer_auth(&token)
                .json(&msg)
                .timeout(std::time::Duration::from_secs(660))
                .send()
                .await
                .map_err(|e| format!("could not reach Jarvis: {e}"))?;
            let t = r.text().await.map_err(|e| e.to_string())?;
            Ok(t)
        });
        match (reply, id) {
            (Ok(t), _) if !t.trim().is_empty() => {
                let _ = writeln!(out, "{}", t.trim());
            }
            (Err(e), Some(id)) => {
                let _ = writeln!(out, "{}", json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32000, "message": e } }));
            }
            _ => {}
        }
        let _ = out.flush();
    }
}
