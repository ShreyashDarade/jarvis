import { Microphone, RATE, Speaker } from "./audio.js";
import { Hud } from "./hud.js";
import { initMemory } from "./memory.js";
import { Gateway, kill } from "./socket.js";
import { ui } from "./ui.js";

const token = window.JARVIS_TOKEN;
let gateway, ctx, mic, speaker, state = "idle", appState = null, killed = false, retry = 0, taskRunning = false;
const current = { user: null, assistant: null };

const hud = new Hud(document.getElementById("hud"), () => Math.max(mic?.level() ?? 0, speaker?.level() ?? 0));
hud.start();

function setState(next, detail) {
  state = next;
  ui.setState(next, detail);
  hud.setState(next);
}
const toast = (text, kind = "") => ui.note(text, kind);
const memory = initMemory({ gateway: () => gateway, toast, onRun: () => {} });
const live = () => ["listening", "speaking", "working"].includes(state);
const sessionOpen = () => state !== "idle" && state !== "stopped";
const log = (event, target, detail) => gateway?.uiLog(event, target, detail);

function transcript({ role, delta }) {
  const other = role === "user" ? "assistant" : "user";
  current[other] = null; // the other speaker's next turn starts a new line
  current[role] ??= ui.addMessage(role);
  current[role].append(document.createTextNode(delta));
  ui.scrollLog();
}

function friendlyMicError(e) {
  if (e?.name === "NotAllowedError") return "Microphone access was blocked. Allow it in the address bar, then try again.";
  if (e?.name === "NotFoundError") return "No microphone was found. Plug one in and try again.";
  return `Could not start: ${e?.message ?? e}`;
}

function describe(tool, args) {
  const first = Object.values(args ?? {}).find((v) => typeof v === "string");
  const name = tool.replaceAll("_", " ");
  return first ? `${name} “${first.length > 40 ? first.slice(0, 40) + "…" : first}”` : name;
}

const inFlight = []; // descriptions of tool calls waiting for their result, oldest first
function takeDescription(tool) {
  const i = inFlight.findIndex((c) => c.tool === tool);
  return i >= 0 ? inFlight.splice(i, 1)[0].desc : tool.replaceAll("_", " ");
}

function endSession() {
  mic?.stop();
  ctx?.close();
  mic = speaker = null;
  inFlight.length = 0;
  ui.setSession(false);
  setState("idle");
  current.user = current.assistant = null;
}

// ---- the gateway socket: opened at page load, reopened after a session ends --------------------------------
const handlers = {
  state: (m) => {
    appState = m;
    ui.showPolicy(m.policy);
    ui.showModels(m);
    ui.setSandbox(m.sandbox?.available);
    ui.setWindowsUi(m.windows_ui);
    ui.showOptions(m.options);
    ui.showWork(m.work);
    ui.showResume(m.memory?.interrupted, m.work?.running);
    ui.setRequestEnabled(m.setup && !killed);
    memory.state(m);
    if (!m.setup) { log("setup", "shown", "first run"); ui.showSetup(m.policy, false); }
    else if (!rerunOpen) ui.hideSetup();
  },
  setup_required: () => ui.showSetup(appState?.policy, false),
  status: (m) => {
    if (m.state === "ready") { ui.setSession(true); setState("listening", "Go ahead, I'm listening."); }
    else if (m.state === "connecting") setState("connecting");
    else if (m.state === "closed" && sessionOpen()) gateway?.stop(); // the upstream model ended the session
  },
  audio: (m) => speaker?.play(m.data),
  interrupt: () => speaker?.stop(),
  transcript,
  tool_call: (m) => {
    const desc = describe(m.tool, m.args);
    inFlight.push({ tool: m.tool, desc });
    setState("working", desc);
  },
  tool_result: (m) => {
    const desc = takeDescription(m.tool);
    if (m.ok) ui.note(m.summary || `${desc}: done`, "done");
    else if (m.skipped) ui.note(`${desc}: ${(m.error || "skipped").replace(/\s*Do not retry.*$/i, "")}`, "warn skipped");
    else ui.note(`${m.summary || `${desc}: ${(m.error || "didn't work").replace(/[.\s]+$/, "")}`}. Jarvis may try another way.`, "warn");
    if (taskRunning) setState("working", "Working on your request…");
    else if (sessionOpen()) setState("listening", "Go ahead, I'm listening.");
  },
  // ---- typed requests, the queue, history ----
  task_start: (m) => {
    taskRunning = true;
    ui.addMessage("user").append(document.createTextNode(m.text));
    setState("working", "Working on your request…");
    ui.showWork({ running: { id: m.run }, queue: appState?.work?.queue ?? [] });
  },
  task_end: (m) => {
    taskRunning = false;
    if (m.status === "done") ui.addMessage("assistant").append(document.createTextNode(m.summary || "Done."));
    else ui.note(`${m.status === "stopped" ? "Stopped" : "Didn't finish"}: ${m.summary}`, "warn");
    setState(sessionOpen() ? "listening" : "idle", sessionOpen() ? "Go ahead, I'm listening." : "");
    ui.showWork({ running: null, queue: appState?.work?.queue ?? [] });
    memory.refreshHistory();
  },
  queue: (m) => { if (appState) appState.work = { ...appState.work, queue: m.queue }; ui.showWork(appState?.work ?? { queue: m.queue }); },
  notice: (m) => ui.note(m.message, m.tone === "done" ? "done" : m.tone === "warn" ? "warn" : ""),
  history: (m) => memory.history(m),
  result: (m) => {
    if (m.op === "submit" || m.op === "routine_run") {
      if (!m.ok) ui.note(m.error ?? "Could not start that.", m.busy ? "warn" : "error");
      else if (m.stopped !== undefined) ui.note(m.stopped ? "Stopped." : "Nothing was running.", m.stopped ? "done" : "");
      else if (m.queued) ui.note(`Queued: it runs after the current work (${m.queued} waiting).`, "done");
    } else if (m.op === "stop_task") ui.note(m.stopped ? "Stopped. The queue was cleared." : "Nothing was running.", m.stopped ? "done" : "");
    else if (m.op === "routine_save") ui.note(m.ok ? `Routine “${m.name}” saved (${m.steps} steps). Say or type its name to run it.` : m.error, m.ok ? "done" : "error");
    else if (m.op === "routine_delete" && !m.ok) ui.note(m.error, "error");
    else if (m.op === "resume" && !m.ok) ui.note(m.error, "error");
    else if (m.op === "memory_reset") memory.resetResult(m);
    else if (m.op === "tool_delete" && m.ok) ui.note("Tool deleted. It stays available in a session that is already open.", "done");
  },
  error: (m) => { ui.note(m.message, "error"); log("error-shown", "", m.message); ui.setBusy(false); if (state === "connecting") { endSession(); } },
  close: () => {
    log("socket", "closed");
    if (killed) return;
    if (sessionOpen()) endSession();
    const wait = Math.min(5000, 400 * 2 ** retry++);
    setTimeout(() => connect().catch(() => {}), wait);
  },
};
let rerunOpen = false; // the user pressed Run setup again and has not saved or cancelled yet

async function connect() {
  gateway = new Gateway(token, handlers);
  await gateway.opened;
  retry = 0;
  gateway.uiLog("socket", "open", location.pathname);
  gateway.hello();
  return gateway;
}

async function ensureGateway() {
  if (gateway?.open) return gateway;
  return connect();
}

// ---- starting and ending a session -------------------------------------------------------------------------
async function start() {
  if (!appState?.setup) { ui.showSetup(appState?.policy, false); return; }
  ui.setBusy(true);
  setState("connecting", "Setting up your microphone…");
  ctx = new AudioContext({ sampleRate: RATE });
  speaker = new Speaker(ctx, {
    onActive: () => state === "listening" && setState("speaking"),
    onIdle: () => state === "speaking" && setState("listening"),
  });
  mic = new Microphone(ctx, (b64) => live() && gateway?.audio(b64));
  await mic.start();

  setState("connecting", "Connecting to the assistant…");
  await ensureGateway();
  gateway.start();
}

ui.onStart(() => start().catch((e) => {
  ui.note(friendlyMicError(e), "error");
  log("start-failed", "", e?.name ?? e?.message);
  mic?.stop(); ctx?.close(); mic = speaker = null;
  ui.setBusy(false);
  setState("idle");
}));
ui.onEnd(() => gateway?.stop());
ui.onClear(() => ui.clearLog());

// ---- typed requests, queue, stop, resume, settings toggles -------------------------------------------------
ui.onRequest(async (text, queue) => { await ensureGateway(); log("request", queue ? "queued" : "sent", `${text.length} chars`); gateway.submit(text, queue); });
ui.onStop(async () => { await ensureGateway(); log("stop", "button"); gateway.stopTask(); });
ui.onQueueClear(() => gateway?.queueClear());
ui.onResume(() => gateway?.resume(), () => gateway?.resumeDismiss());
ui.onOptionChange((key, value) => gateway?.setOptions({ [key]: value }));

// ---- one-time setup (the only place permissions are decided) -----------------------------------------------
ui.onSetupSave(async (policy) => {
  await ensureGateway();
  log("setup", "saved", JSON.stringify(policy));
  gateway.setup(policy);
  rerunOpen = false;
  ui.hideSetup();
  ui.note("Setup saved. Jarvis will not ask again; anything you left off is skipped and logged.", "done");
});
ui.onSetupCancel(() => { log("setup", "cancelled"); rerunOpen = false; ui.hideSetup(); });
document.addEventListener("keydown", (e) => {
  if (e.key === "Escape" && ui.isSetupOpen() && rerunOpen) document.getElementById("setup-cancel").click();
});
ui.onRerunSetup(() => {
  if (sessionOpen()) gateway?.stop(); // a session must end before the policy can change
  rerunOpen = true;
  log("setup", "rerun-opened");
  ui.showSetup(appState?.policy, true);
});

// ---- models ----------------------------------------------------------------------------------------------
ui.onModelChange(async () => {
  await ensureGateway();
  gateway.setModels(ui.modelChoice());
});
ui.onRefreshModels(async () => { await ensureGateway(); gateway.refreshModels(); });

// ---- kill switch -----------------------------------------------------------------------------------------
ui.onKill(async () => {
  killed = true;
  state = "stopped"; // checked by the close handler so the stopped screen is not overwritten
  hud.setState("stopped");
  log("kill", "pressed");
  await kill(token);
  mic?.stop();
  ui.lockAfterKill();
  ui.note("Kill switch pressed. Jarvis and everything it was running have been stopped.");
});

// ---- every click is logged by the gateway and the AI service ---------------------------------------------
document.addEventListener("click", (e) => {
  const t = e.target.closest?.("button, a, input, select, label, summary");
  if (!t) return;
  const text = (t.id ? "" : t.textContent ?? "").trim().replace(/\s+/g, " ");
  log("click", t.id || t.name || t.tagName.toLowerCase(), text);
}, true);
document.addEventListener("change", (e) => {
  const t = e.target;
  log("change", t.id || t.name, t.type === "checkbox" ? String(t.checked) : t.value);
}, true);

connect().then(() => log("page", "loaded")).catch((e) => {
  ui.note(`Could not reach the Jarvis gateway: ${e.message}`, "error");
});
