//! Event bus from the backend to every open UI connection.
use serde_json::{json, Value};
use tokio::sync::broadcast;

#[derive(Clone)]
pub struct Bus {
    tx: broadcast::Sender<String>,
}

impl Bus {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(1024);
        Self { tx }
    }
    pub fn emit(&self, kind: &str, data: Value) {
        let _ = self.tx.send(json!({ "type": kind, "data": data, "ts": crate::util::now_ms() }).to_string());
    }
    pub fn subscribe(&self) -> broadcast::Receiver<String> {
        self.tx.subscribe()
    }
}
