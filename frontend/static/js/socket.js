// Typed wrapper over the gateway WebSocket. One socket per page view; it stays open between voice
// sessions so setup, models and UI-click logging work before and after a session.
export class Gateway {
  constructor(token, handlers) {
    this.handlers = handlers; // one handler per server event type, plus close
    this.queue = [];          // ui_log lines produced while the socket was still connecting
    this.ws = new WebSocket(`ws://${location.host}/ws?token=${encodeURIComponent(token)}`);
    this.opened = new Promise((resolve, reject) => {
      this.ws.onopen = () => { this.queue.splice(0).forEach((m) => this.send(m)); resolve(this); };
      this.ws.onerror = () => reject(new Error("could not reach the Jarvis gateway"));
    });
    this.opened.catch(() => {});
    this.ws.onmessage = (e) => {
      const m = JSON.parse(e.data);
      this.handlers[m.type]?.(m);
    };
    this.ws.onclose = () => this.handlers.close?.();
  }
  get open() { return this.ws.readyState === WebSocket.OPEN; }
  send(msg) { if (this.open) this.ws.send(JSON.stringify(msg)); }
  hello() { this.send({ type: "hello" }); }
  start() { this.send({ type: "start" }); }
  audio(data) { this.send({ type: "audio", data }); }
  stop() { this.send({ type: "stop" }); }
  setup(policy) { this.send({ type: "setup", policy }); }
  setModels(choice) { this.send({ type: "set_models", ...choice }); }
  refreshModels() { this.send({ type: "refresh_models" }); }
  setOptions(options) { this.send({ type: "set_options", ...options }); }
  // requests, queue and stopping (these run on the agent model; the voice session is separate)
  submit(text, queue = false) { this.send({ type: "submit", text, queue }); }
  stopTask() { this.send({ type: "stop_task" }); }
  queueClear() { this.send({ type: "queue_clear" }); }
  // memory
  history(q = "") { this.send({ type: "history", q }); }
  routineSave(from, name) { this.send({ type: "routine_save", from, name }); }
  routineRun(name, queue = false) { this.send({ type: "routine_run", name, queue }); }
  routineDelete(name) { this.send({ type: "routine_delete", name }); }
  notesDelete(app) { this.send({ type: "notes_delete", app }); }
  toolDelete(name) { this.send({ type: "tool_delete", name }); }
  memoryReset(expect) { this.send({ type: "memory_reset", expect }); }
  resume() { this.send({ type: "resume" }); }
  resumeDismiss() { this.send({ type: "resume_dismiss" }); }
  uiLog(event, target = "", detail = "") {
    const m = { type: "ui_log", event, target: String(target).slice(0, 80), detail: String(detail).slice(0, 120) };
    if (this.open) this.send(m); else if (this.queue.length < 100) this.queue.push(m);
  }
}

export async function kill(token) {
  try {
    await fetch("/api/kill", { method: "POST", headers: { "x-token": token } });
  } catch (_) { /* server is already gone */ }
}
